//! `sound-sink`: a phone's sound (raw s16le PCM on stdin) played on this PC through PipeWire, with a
//! jitter buffer (was `pw-cat --latency 20ms`). Sound over Wi-Fi arrives in bursts. pw-cat played
//! whatever had arrived, so every late packet was a gap (an underrun). Here playback starts once
//! the target is buffered and refills to it after a gap. The target adapts: each gap raises it by
//! STEP_MS (up to CEIL_MS), and every CALM_S seconds without a gap it comes down by STEP_MS (to
//! FLOOR_MS). Sound beyond the target + SLACK_MS is dropped (oldest first), so the delay stays short.
//! Every 2 s one line of numbers goes to $XDG_RUNTIME_DIR/meshdrop-sound.stats.
//!
//! `sound-sink --node NAME --name "MEDIA NAME" [--rate 48000] [--channels 2] [--target NODE]`

use anyhow::{anyhow, Context, Result};
use pipewire as pw;
use pw::spa;
use pw::spa::pod::Pod;
use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Mutex};

const FLOOR_MS: usize = 60;
const START_MS: usize = 120;
const CEIL_MS: usize = 400;
const STEP_MS: usize = 40;
const SLACK_MS: usize = 200;
const CALM_S: u64 = 20;

/// The buffered sound and whether it is playing (false: filling up to the target first).
#[derive(Default)]
pub(crate) struct Jitter {
    queue: VecDeque<u8>,
    playing: bool,
    target: usize,
    ms: usize,
    frame: usize,
    /// bytes pulled since the last gap or the last lowering
    calm: usize,
    pub(crate) gaps: u64,
    pub(crate) dropped: usize,
    pub(crate) received: usize,
}

impl Jitter {
    pub(crate) fn new(rate: usize, channels: usize) -> Self {
        let frame = 2 * channels;
        let ms = rate / 1000 * frame;
        Jitter { queue: VecDeque::new(), playing: false, target: START_MS * ms, ms, frame, calm: 0, gaps: 0, dropped: 0, received: 0 }
    }

    pub(crate) fn target_ms(&self) -> usize {
        self.target / self.ms
    }

    pub(crate) fn buffered_ms(&self) -> usize {
        self.queue.len() / self.ms
    }

    pub(crate) fn push(&mut self, data: &[u8]) {
        self.received += data.len();
        self.queue.extend(data);
        if self.queue.len() > self.target + SLACK_MS * self.ms {
            // too far behind: keep only the newest target (whole frames)
            let drop = (self.queue.len() - self.target) / self.frame * self.frame;
            self.queue.drain(..drop);
            self.dropped += drop;
        }
    }

    /// Fills `out` (whole frames): sound when there is enough, silence while filling up.
    pub(crate) fn pull(&mut self, out: &mut [u8]) {
        if !self.playing && self.queue.len() >= self.target {
            self.playing = true;
        }
        let mut n = 0;
        if self.playing {
            n = (self.queue.len().min(out.len()) / self.frame) * self.frame;
            for (o, b) in out[..n].iter_mut().zip(self.queue.drain(..n)) {
                *o = b;
            }
            if n < out.len() {
                // ran dry: a bigger cushion, and wait for it rather than stutter packet by packet
                self.playing = false;
                self.gaps += 1;
                self.calm = 0;
                self.target = (self.target + STEP_MS * self.ms).min(CEIL_MS * self.ms);
            } else {
                self.calm += n;
                if self.calm >= CALM_S as usize * 1000 * self.ms && self.target > FLOOR_MS * self.ms {
                    self.calm = 0;
                    self.target = (self.target - STEP_MS * self.ms).max(FLOOR_MS * self.ms);
                }
            }
        }
        out[n..].fill(0);
    }
}

pub fn run(args: &[String]) -> Result<()> {
    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let node = value("--node").unwrap_or_else(|| "meshdrop-sound".into());
    let name = value("--name").unwrap_or_else(|| "MeshDrop sound".into());
    let rate: u32 = value("--rate").map(|v| v.parse()).transpose().context("--rate")?.unwrap_or(48_000);
    let channels: u32 = value("--channels").map(|v| v.parse()).transpose().context("--channels")?.unwrap_or(2);
    anyhow::ensure!((8_000..=192_000).contains(&rate) && (1..=2).contains(&channels), "unsupported format");
    let target = value("--target");

    let jitter = Arc::new(Mutex::new(Jitter::new(rate as usize, channels as usize)));
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let mut props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Music",
        *pw::keys::NODE_NAME => node.as_str(),
        *pw::keys::MEDIA_NAME => name.as_str(),
        *pw::keys::AUDIO_CHANNELS => channels.to_string(),
        // a whole quantum is ~21 ms here; the jitter buffer, not the graph, absorbs Wi-Fi delays
        *pw::keys::NODE_LATENCY => format!("1024/{rate}"),
    };
    if let Some(t) = &target {
        props.insert("target.object", t.as_str());
    }
    let stream = pw::stream::StreamRc::new(core, &node, props)?;
    let frame = 2 * channels as usize;
    let _listener = stream
        .add_local_listener_with_user_data(Arc::clone(&jitter))
        .process(move |stream, jitter| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let requested = buffer.requested() as usize;
            let data = &mut buffer.datas_mut()[0];
            let n = if let Some(slice) = data.data() {
                let mut n = slice.len() / frame;
                if requested > 0 {
                    n = n.min(requested);
                }
                if let Ok(mut j) = jitter.lock() {
                    j.pull(&mut slice[..n * frame]);
                } else {
                    slice[..n * frame].fill(0);
                }
                n
            } else {
                0
            };
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = frame as _;
            *chunk.size_mut() = (n * frame) as _;
        })
        .register()?;

    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::S16LE);
    info.set_rate(rate);
    info.set_channels(channels);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    if channels == 2 {
        position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
        position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    } else {
        position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    }
    info.set_position(position);
    let bytes = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(spa::pod::Object { type_: spa::sys::SPA_TYPE_OBJECT_Format, id: spa::sys::SPA_PARAM_EnumFormat, properties: info.into() }),
    )
    .map_err(|e| anyhow!("format: {e:?}"))?
    .0
    .into_inner();
    let mut params = [Pod::from_bytes(&bytes).ok_or_else(|| anyhow!("format"))?];
    stream.connect(
        spa::utils::Direction::Output,
        None,
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;

    // stdin on its own thread; its end (the sender closed) quits the loop
    let (quit_tx, quit_rx) = pw::channel::channel::<()>();
    let feed = Arc::clone(&jitter);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = vec![0u8; 8192];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(mut j) = feed.lock() {
                        j.push(&buf[..n]);
                    }
                }
            }
        }
        let _ = quit_tx.send(());
    });
    // numbers for checking it: target, buffered, gaps, dropped, received (ms)
    let stats_path = std::env::var_os("XDG_RUNTIME_DIR").map(|d| std::path::PathBuf::from(d).join("meshdrop-sound.stats"));
    let watch = Arc::clone(&jitter);
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(2));
        let Some(path) = &stats_path else { break };
        let line = match watch.lock() {
            Ok(j) => format!("target_ms={} buffered_ms={} gaps={} dropped_ms={} received_ms={}\n", j.target_ms(), j.buffered_ms(), j.gaps, j.dropped / j.ms, j.received / j.ms),
            Err(_) => break,
        };
        let _ = std::fs::write(path, line);
    });
    let ml = mainloop.clone();
    let _attached = quit_rx.attach(mainloop.loop_(), move |()| ml.quit());
    mainloop.run();
    let gaps = jitter.lock().map(|j| j.gaps).unwrap_or(0);
    eprintln!("sound-sink: done, {gaps} refills");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Jitter;

    #[test]
    fn fills_then_plays_then_refills_bigger() {
        // 1000 Hz mono: 2 bytes a frame, 1 ms = 2 bytes; target starts at 120 ms = 240 bytes
        let mut j = Jitter::new(1000, 1);
        let mut out = vec![9u8; 40];
        j.push(&[1; 200]);
        j.pull(&mut out);
        assert!(out.iter().all(|&b| b == 0), "silence until the target is buffered");
        j.push(&[1; 100]);
        j.pull(&mut out);
        assert!(out.iter().all(|&b| b == 1));
        let mut big = vec![9u8; 400];
        j.pull(&mut big);
        assert_eq!(&big[..260], &[1; 260][..]);
        assert!(big[260..].iter().all(|&b| b == 0));
        assert_eq!((j.gaps, j.target_ms()), (1, 160), "a gap raises the target");
    }

    #[test]
    fn keeps_delay_short_and_settles() {
        let mut j = Jitter::new(1000, 1);
        j.push(&[1; 1000]);
        assert_eq!(j.buffered_ms(), 120, "dropped down to the target");
        // 20 s without a gap: the target comes down a step
        let mut out = vec![0u8; 200];
        for _ in 0..200 {
            j.push(&[1; 200]);
            j.pull(&mut out);
        }
        assert_eq!((j.gaps, j.target_ms()), (0, 80));
    }
}
