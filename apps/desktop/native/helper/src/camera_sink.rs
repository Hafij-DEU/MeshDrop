//! Back-to-back JPEG frames on stdin -> the v4l2loopback "MeshDrop camera" and/or a PipeWire
//! camera node, in YUYV. JPEGs decode straight to YCbCr (SIMD) and are drawn on all cores.
//! Only the newest frame is decoded: frames that arrive while one is being converted are dropped,
//! so the phone's upload never waits on this PC (the gst pipeline's leaky queue did the same).

use anyhow::{bail, ensure, Context, Result};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::sync::{Arc, Condvar, Mutex};

const VIDIOC_S_FMT: libc::c_ulong = 0xc0d0_5605;
const VIDIOC_G_FMT: libc::c_ulong = 0xc0d0_5604;
const BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
const PIX_FMT_YUYV: u32 = u32::from_le_bytes(*b"YUYV");

#[repr(C)]
#[derive(Default)]
struct PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    private: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

/// struct v4l2_format: type, then a union aligned to 8 bytes, 208 bytes in all on 64-bit Linux.
#[repr(C)]
struct Format {
    kind: u32,
    _pad: u32,
    pix: PixFormat,
    _rest: [u8; 200 - std::mem::size_of::<PixFormat>()],
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) struct Look {
    pub mirror: bool,
    pub rotate: u16,
}

/// What to feed: the V4L2 loopback device and/or a PipeWire camera node (name, description).
#[derive(Default, PartialEq, Debug)]
pub(crate) struct Outputs {
    pub device: Option<String>,
    pub node: Option<(String, String)>,
}

pub(crate) fn parse(args: &[String]) -> Result<(Outputs, Look)> {
    let mut device = None;
    let mut node = None;
    let mut description = None;
    let mut look = Look::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--device" => device = args.next().cloned(),
            "--node" => node = args.next().cloned(),
            "--description" => description = args.next().cloned(),
            "--mirror" => look.mirror = true,
            "--rotate" => {
                look.rotate = args.next().and_then(|v| v.parse().ok()).filter(|r| [0, 90, 180, 270].contains(r)).context("--rotate takes 0, 90, 180 or 270")?
            }
            other => bail!("unknown argument {other}"),
        }
    }
    let node = node.map(|n| {
        let d = description.unwrap_or_else(|| n.clone());
        (n, d)
    });
    ensure!(device.is_some() || node.is_some(), "--device or --node is required");
    Ok((Outputs { device, node }, look))
}

/// Splits a JPEG stream into whole images. Marker segments are skipped by their length (so an
/// EXIF thumbnail's own end marker is not taken for the frame's), entropy-coded data is scanned
/// for the end-of-image marker.
#[derive(Default)]
pub(crate) struct Splitter {
    buffer: Vec<u8>,
}

impl Splitter {
    pub(crate) fn push(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.buffer.extend_from_slice(data);
        let mut frames = Vec::new();
        loop {
            // drop anything before a start-of-image marker
            match self.buffer.windows(2).position(|w| w == [0xFF, 0xD8]) {
                Some(0) => {}
                Some(start) => drop(self.buffer.drain(..start)),
                None => {
                    let keep = usize::from(self.buffer.last() == Some(&0xFF));
                    let cut = self.buffer.len() - keep;
                    self.buffer.drain(..cut);
                    return frames;
                }
            }
            match end_of_image(&self.buffer) {
                Some(end) => frames.push(self.buffer.drain(..end).collect()),
                None => {
                    // a damaged stream must not grow without bound
                    if self.buffer.len() > 32 * 1024 * 1024 {
                        self.buffer.drain(..2);
                        continue;
                    }
                    return frames;
                }
            }
        }
    }
}

fn end_of_image(data: &[u8]) -> Option<usize> {
    let mut i = 2;
    let mut in_scan = false;
    while i + 1 < data.len() {
        if in_scan {
            if data[i] == 0xFF {
                match data[i + 1] {
                    0x00 | 0xD0..=0xD7 | 0xFF => i += if data[i + 1] == 0xFF { 1 } else { 2 },
                    0xD9 => return Some(i + 2),
                    _ => in_scan = false,
                }
            } else {
                i += 1;
            }
            continue;
        }
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        match marker {
            0xD9 => return Some(i + 2),
            0xFF | 0x01 | 0xD0..=0xD7 => i += if marker == 0xFF { 1 } else { 2 },
            _ => {
                let length = u16::from_be_bytes([*data.get(i + 2)?, *data.get(i + 3)?]) as usize;
                i += 2 + length;
                in_scan = marker == 0xDA;
            }
        }
    }
    None
}

/// Full-range YCbCr (JPEG) to the limited range YUYV carries (BT.601).
#[inline]
fn luma(y: u8) -> u8 {
    (16 + (y as u32 * 219 + 127) / 255) as u8
}
#[inline]
fn chroma(c: u32) -> u8 {
    (128 + ((c as i32 - 128) * 224) / 255) as u8
}

/// Draws the decoded YCbCr picture (`sw`x`sh`, 3 bytes a pixel) turned and mirrored as `look` says,
/// scaled to fit `w`x`h` with its shape kept and centred on black, as packed YUYV into `out`.
/// Rows are drawn on all cores.
pub(crate) fn render(src: &[u8], sw: usize, sh: usize, look: Look, w: usize, h: usize, out: &mut [u8]) {
    use rayon::prelude::*;
    let (rw, rh) = if look.rotate % 180 == 90 { (sh, sw) } else { (sw, sh) };
    let scale = (w as f64 / rw as f64).min(h as f64 / rh as f64);
    let pw = ((rw as f64 * scale).round() as usize).clamp(1, w);
    let ph = ((rh as f64 * scale).round() as usize).clamp(1, h);
    let (ox, oy) = ((w - pw) / 2, (h - ph) / 2);
    // a source pixel's index is a column part plus a row part: both looked up from tables
    const BLACK: usize = usize::MAX;
    let col: Vec<usize> = (0..w)
        .map(|x| {
            if x < ox || x >= ox + pw {
                return BLACK;
            }
            let rx = (x - ox) * rw / pw;
            let rx = if look.mirror { rw - 1 - rx } else { rx };
            match look.rotate {
                90 => (sh - 1 - rx) * sw,
                180 => sw - 1 - rx,
                270 => rx * sw,
                _ => rx,
            }
        })
        .collect();
    let row_part = |ry: usize| match look.rotate {
        90 => ry,
        180 => (sh - 1 - ry) * sw,
        270 => sw - 1 - ry,
        _ => ry * sw,
    };
    // blocks of rows: a few threads with real work each (one per row costs more in handing out)
    let rows = 32;
    POOL.install(|| {
        out.par_chunks_mut(w * 2 * rows).enumerate().for_each(|(block, part)| {
            for (i, line) in part.chunks_exact_mut(w * 2).enumerate() {
                let y = block * rows + i;
                if y < oy || y >= oy + ph {
                    for px in line.chunks_exact_mut(4) {
                        px.copy_from_slice(&[16, 128, 16, 128]);
                    }
                    continue;
                }
                let base = row_part((y - oy) * rh / ph);
                for (pair, px) in line.chunks_exact_mut(4).enumerate() {
                    let (ca, cb) = (col[pair * 2], col[pair * 2 + 1]);
                    let a = if ca == BLACK { [0, 128, 128] } else { let i = (base + ca) * 3; [src[i], src[i + 1], src[i + 2]] };
                    let b = if cb == BLACK { [0, 128, 128] } else { let i = (base + cb) * 3; [src[i], src[i + 1], src[i + 2]] };
                    px.copy_from_slice(&[luma(a[0]), chroma((a[1] as u32 + b[1] as u32) / 2), luma(b[0]), chroma((a[2] as u32 + b[2] as u32) / 2)]);
                }
            }
        });
    });
}

static POOL: std::sync::LazyLock<rayon::ThreadPool> = std::sync::LazyLock::new(|| {
    let n = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4);
    rayon::ThreadPoolBuilder::new().num_threads(n).build().expect("thread pool")
});

/// A JPEG frame as full-range YCbCr, 3 bytes a pixel.
pub(crate) fn decode(jpeg: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::YCbCr);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
    let pixels = decoder.decode().ok()?;
    let info = decoder.info()?;
    let (w, h) = (info.width as usize, info.height as usize);
    (w > 0 && h > 0 && pixels.len() == w * h * 3).then_some((w, h, pixels))
}

fn set_format(fd: i32, width: u32, height: u32) -> bool {
    let mut format: Format = unsafe { std::mem::zeroed() };
    format.kind = BUF_TYPE_VIDEO_OUTPUT;
    format.pix = PixFormat {
        width,
        height,
        pixelformat: PIX_FMT_YUYV,
        field: 1,
        bytesperline: width * 2,
        sizeimage: width * height * 2,
        colorspace: 8,
        ..Default::default()
    };
    unsafe { libc::ioctl(fd, VIDIOC_S_FMT, &mut format) == 0 }
}

/// The size the device has now, when it already carries YUYV.
fn current_format(fd: i32) -> Option<(u32, u32)> {
    let mut format: Format = unsafe { std::mem::zeroed() };
    format.kind = BUF_TYPE_VIDEO_OUTPUT;
    let ok = unsafe { libc::ioctl(fd, VIDIOC_G_FMT, &mut format) == 0 };
    (ok && format.pix.pixelformat == PIX_FMT_YUYV && format.pix.width > 0 && format.pix.height > 0).then_some((format.pix.width, format.pix.height))
}

/// One writer per camera device: an older camera sink (a restart, a rotation) is stopped first.
fn take_over(device: &str) {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let name = std::path::Path::new(device).file_name().and_then(|n| n.to_str()).unwrap_or("video");
    let pid_file = dir.join(format!("meshdrop-camera-sink-{name}.pid"));
    let me = std::process::id();
    if let Some(old) = std::fs::read_to_string(&pid_file).ok().and_then(|s| s.trim().parse::<u32>().ok()).filter(|p| *p != me) {
        let cmdline = std::fs::read(format!("/proc/{old}/cmdline")).unwrap_or_default();
        let text = String::from_utf8_lossy(&cmdline);
        if text.contains("meshdrop-helper") && text.contains("camera-sink") {
            unsafe { libc::kill(old as i32, libc::SIGTERM) };
            for step in 0..40 {
                if !std::path::Path::new(&format!("/proc/{old}")).exists() {
                    break;
                }
                if step == 30 {
                    unsafe { libc::kill(old as i32, libc::SIGKILL) };
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    let _ = std::fs::write(&pid_file, me.to_string());
}

pub fn run(args: &[String]) -> Result<()> {
    let (outputs, look) = parse(args)?;
    let mut device = match &outputs.device {
        Some(path) => {
            take_over(path);
            Some(OpenOptions::new().write(true).open(path).with_context(|| format!("open {path}"))?)
        }
        None => None,
    };
    let latest: Arc<(Mutex<(Option<Vec<u8>>, bool)>, Condvar)> = Arc::default();
    {
        let latest = Arc::clone(&latest);
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut splitter = Splitter::default();
            let mut chunk = vec![0u8; 256 * 1024];
            loop {
                let n = stdin.read(&mut chunk).unwrap_or(0);
                let (lock, ready) = &*latest;
                let mut slot = lock.lock().unwrap();
                if n == 0 {
                    slot.1 = true;
                    ready.notify_all();
                    return;
                }
                if let Some(frame) = splitter.push(&chunk[..n]).pop() {
                    slot.0 = Some(frame);
                    ready.notify_all();
                }
            }
        });
    }
    // one output size, chosen at the first frame: a later frame of another shape (the other lens) is
    // fitted into it, so apps watching never see the camera change size (which stalls them)
    let mut size: Option<(usize, usize)> = None;
    let shared: crate::pw_camera::Latest = Arc::default();
    let mut wake = None;
    loop {
        let frame = {
            let (lock, ready) = &*latest;
            let mut slot = ready.wait_while(lock.lock().unwrap(), |s| s.0.is_none() && !s.1).unwrap();
            match slot.0.take() {
                Some(frame) => frame,
                None => return Ok(()),
            }
        };
        let Some((sw, sh, ycc)) = decode(&frame) else { continue };
        let (w, h) = match size {
            Some(size) => size,
            None => {
                let (rw, rh) = if look.rotate % 180 == 90 { (sh, sw) } else { (sw, sh) };
                let wanted = ((rw & !1) as u32, rh as u32);
                let chosen = match &device {
                    Some(file) => {
                        // the last writer may still be letting go: try for a moment, then keep the size
                        // the device has (an app watching the camera locks it)
                        let fd = file.as_raw_fd();
                        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                        let got = loop {
                            if set_format(fd, wanted.0, wanted.1) {
                                break Some(wanted);
                            }
                            if std::time::Instant::now() >= deadline {
                                break current_format(fd);
                            }
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        };
                        got.with_context(|| format!("the camera device refused {}x{}: {}", wanted.0, wanted.1, std::io::Error::last_os_error()))?
                    }
                    None => wanted,
                };
                if let Some((node, description)) = &outputs.node {
                    wake = Some(crate::pw_camera::spawn(node.clone(), description.clone(), chosen.0, chosen.1, Arc::clone(&shared)));
                }
                let chosen = (chosen.0 as usize, chosen.1 as usize);
                size = Some(chosen);
                chosen
            }
        };
        let mut out = vec![0u8; w * h * 2];
        render(&ycc, sw, sh, look, w, h, &mut out);
        // nobody watching is not an error: the frame is skipped
        if let Some(file) = device.as_mut() {
            let _ = file.write(&out);
        }
        if let Some(wake) = &wake {
            *shared.lock().unwrap() = Some(Arc::new(out));
            let _ = wake.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg(width: u32, color: [u8; 3]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let image = image::RgbImage::from_pixel(width, 8, image::Rgb(color));
        image::DynamicImage::ImageRgb8(image).write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Jpeg).unwrap();
        bytes
    }

    #[test]
    fn splits_frames_across_reads_and_ignores_thumbnail_markers() {
        let a = jpeg(16, [255, 0, 0]);
        // a frame whose APP1 segment holds a whole thumbnail JPEG, end marker included
        let thumb = jpeg(8, [0, 255, 0]);
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xE1];
        b.extend_from_slice(&((thumb.len() + 2) as u16).to_be_bytes());
        b.extend_from_slice(&thumb);
        b.extend_from_slice(&jpeg(24, [0, 0, 255])[2..]);
        let stream: Vec<u8> = [b"junk".as_slice(), &a, &b].concat();
        let mut splitter = Splitter::default();
        let mut frames = Vec::new();
        for piece in stream.chunks(7) {
            frames.extend(splitter.push(piece));
        }
        assert_eq!(frames, vec![a, b]);
    }

    #[test]
    fn layout_and_colours() {
        assert_eq!(std::mem::size_of::<Format>(), 208);
        // white then black, 2x1: Y 235 and 16, chroma neutral
        let mut out = vec![0; 4];
        render(&[255, 128, 128, 0, 128, 128], 2, 1, Look::default(), 2, 1, &mut out);
        assert_eq!(out, vec![235, 128, 16, 128]);
    }

    #[test]
    fn turns_mirrors_and_fits() {
        // 4x2 source, only its top-left pixel white
        let mut src = vec![0u8; 4 * 2 * 3];
        src[0] = 255;
        let white = |out: &[u8], w: usize| -> Vec<(usize, usize)> {
            (0..out.len() / 2).filter(|i| out[(i / 2) * 4 + (i % 2) * 2] == 235).map(|i| (i % w, i / w)).collect()
        };
        let mut out = vec![0; 2 * 4 * 2];
        render(&src, 4, 2, Look { rotate: 90, mirror: false }, 2, 4, &mut out);
        assert_eq!(white(&out, 2), vec![(1, 0)]); // clockwise: top-left goes top-right
        render(&src, 4, 2, Look { rotate: 270, mirror: false }, 2, 4, &mut out);
        assert_eq!(white(&out, 2), vec![(0, 3)]);
        render(&src, 4, 2, Look { rotate: 90, mirror: true }, 2, 4, &mut out);
        assert_eq!(white(&out, 2), vec![(0, 0)]);
        // a 4x2 picture fitted into 4x4: black bars above and below, picture in rows 1-2
        let mut out = vec![0; 4 * 4 * 2];
        render(&src, 4, 2, Look::default(), 4, 4, &mut out);
        assert_eq!(white(&out, 4), vec![(0, 1)]);
        assert_eq!(out[0], 16);
    }

    #[test]
    fn decodes_jpeg_to_ycbcr() {
        let (w, h, ycc) = decode(&jpeg(16, [255, 255, 255])).unwrap();
        assert_eq!((w, h, ycc.len()), (16, 8, 16 * 8 * 3));
        assert!(ycc[0] > 250 && (ycc[1] as i32 - 128).abs() < 3);
    }

    #[test]
    fn parses_look() {
        let args: Vec<String> = ["--device", "/dev/video0", "--mirror", "--rotate", "90"].map(String::from).to_vec();
        assert_eq!(parse(&args).unwrap(), (Outputs { device: Some("/dev/video0".into()), node: None }, Look { mirror: true, rotate: 90 }));
        let args: Vec<String> = ["--node", "meshdrop-camera", "--description", "Phone camera (Reefora Drop)"].map(String::from).to_vec();
        assert_eq!(parse(&args).unwrap().0.node, Some(("meshdrop-camera".into(), "Phone camera (Reefora Drop)".into())));
    }
}
