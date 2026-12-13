//! Back-to-back JPEG frames on stdin -> the v4l2loopback "MeshDrop camera" (YUYV).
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

pub(crate) fn parse(args: &[String]) -> Result<(String, Look)> {
    let mut device = None;
    let mut look = Look::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--device" => device = args.next().cloned(),
            "--mirror" => look.mirror = true,
            "--rotate" => {
                look.rotate = args.next().and_then(|v| v.parse().ok()).filter(|r| [0, 90, 180, 270].contains(r)).context("--rotate takes 0, 90, 180 or 270")?
            }
            other => bail!("unknown argument {other}"),
        }
    }
    Ok((device.context("--device is required")?, look))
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

/// RGB to packed YUYV (BT.601, limited range).
pub(crate) fn yuyv(rgb: &[u8], width: usize, out: &mut Vec<u8>) {
    out.clear();
    for row in rgb.chunks_exact(width * 3) {
        for pair in row.chunks_exact(6) {
            let (r0, g0, b0) = (pair[0] as i32, pair[1] as i32, pair[2] as i32);
            let (r1, g1, b1) = (pair[3] as i32, pair[4] as i32, pair[5] as i32);
            let y = |r: i32, g: i32, b: i32| (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8;
            let (r, g, b) = ((r0 + r1) / 2, (g0 + g1) / 2, (b0 + b1) / 2);
            let u = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            let v = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            out.extend_from_slice(&[y(r0, g0, b0), u, y(r1, g1, b1), v]);
        }
    }
}

/// Scales `rgb` to fit `width`x`height` with its shape kept, centred on black.
pub(crate) fn fit(rgb: &image::RgbImage, width: u32, height: u32) -> image::RgbImage {
    if rgb.dimensions() == (width, height) {
        return rgb.clone();
    }
    let scale = (width as f64 / rgb.width() as f64).min(height as f64 / rgb.height() as f64);
    let (w, h) = (((rgb.width() as f64 * scale).round() as u32).clamp(1, width), ((rgb.height() as f64 * scale).round() as u32).clamp(1, height));
    let scaled = image::imageops::resize(rgb, w, h, image::imageops::FilterType::Triangle);
    let mut canvas = image::RgbImage::new(width, height);
    image::imageops::replace(&mut canvas, &scaled, ((width - w) / 2) as i64, ((height - h) / 2) as i64);
    canvas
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
    let (path, look) = parse(args)?;
    take_over(&path);
    let mut device = OpenOptions::new().write(true).open(&path).with_context(|| format!("open {path}"))?;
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
    // the size the device takes our frames in (it may be locked while an app watches)
    let mut size: Option<(u32, u32)> = None;
    let mut wanted = (0, 0);
    let mut out = Vec::new();
    loop {
        let frame = {
            let (lock, ready) = &*latest;
            let mut slot = ready.wait_while(lock.lock().unwrap(), |s| s.0.is_none() && !s.1).unwrap();
            match slot.0.take() {
                Some(frame) => frame,
                None => return Ok(()),
            }
        };
        let Ok(image) = image::load_from_memory_with_format(&frame, image::ImageFormat::Jpeg) else { continue };
        let mut image = match look.rotate {
            90 => image.rotate90(),
            180 => image.rotate180(),
            270 => image.rotate270(),
            _ => image,
        };
        if look.mirror {
            image = image.fliph();
        }
        let mut rgb = image.to_rgb8();
        if rgb.width() % 2 == 1 {
            rgb = image::imageops::crop_imm(&rgb, 0, 0, rgb.width() - 1, rgb.height()).to_image();
        }
        if (rgb.width(), rgb.height()) != wanted {
            wanted = (rgb.width(), rgb.height());
            let fd = device.as_raw_fd();
            // the last writer may still be letting go: try for a moment, then keep the size the
            // device has (an app watching the camera locks it) and fit the picture into it
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            size = loop {
                if set_format(fd, wanted.0, wanted.1) {
                    break Some(wanted);
                }
                if std::time::Instant::now() >= deadline {
                    break current_format(fd);
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            };
            ensure!(size.is_some(), "the camera device refused {}x{}: {}", wanted.0, wanted.1, std::io::Error::last_os_error());
        }
        let (width, height) = size.unwrap_or(wanted);
        let rgb = fit(&rgb, width, height);
        yuyv(rgb.as_raw(), width as usize, &mut out);
        // nobody watching is not an error: the frame is skipped
        let _ = device.write(&out);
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
    fn yuyv_and_layout() {
        let mut out = Vec::new();
        yuyv(&[255, 255, 255, 0, 0, 0], 2, &mut out);
        assert_eq!(out, vec![235, 128, 16, 128]);
        assert_eq!(std::mem::size_of::<Format>(), 208);
    }

    #[test]
    fn fits_into_a_locked_size() {
        let tall = image::RgbImage::from_pixel(720, 1280, image::Rgb([255, 255, 255]));
        let wide = fit(&tall, 1280, 720);
        assert_eq!(wide.dimensions(), (1280, 720));
        assert_eq!(wide.get_pixel(0, 360).0, [0, 0, 0]); // black bar
        assert_eq!(wide.get_pixel(640, 360).0, [255, 255, 255]); // the picture
    }

    #[test]
    fn parses_look() {
        let args: Vec<String> = ["--device", "/dev/video0", "--mirror", "--rotate", "90"].map(String::from).to_vec();
        assert_eq!(parse(&args).unwrap(), ("/dev/video0".into(), Look { mirror: true, rotate: 90 }));
    }
}
