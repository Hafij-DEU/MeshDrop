//! "Phone as scanner": one JPEG photo as a one-page PDF (the JPEG is embedded as it is, DCTDecode), sized
//! to A4 width with the photo's aspect. Same bytes as the Java JpegPdf it replaces.

/// (width, height) from the JPEG's SOF marker.
pub fn jpeg_size(j: &[u8]) -> Result<(u32, u32), &'static str> {
    if j.len() < 4 || j[0] != 0xff || j[1] != 0xd8 {
        return Err("not a JPEG");
    }
    let mut i = 2;
    while i + 9 < j.len() {
        if j[i] != 0xff {
            return Err("bad JPEG");
        }
        let marker = j[i + 1];
        let len = ((j[i + 2] as usize) << 8) | j[i + 3] as usize;
        if (0xc0..=0xcf).contains(&marker) && marker != 0xc4 && marker != 0xc8 && marker != 0xcc {
            let h = ((j[i + 5] as u32) << 8) | j[i + 6] as u32;
            let w = ((j[i + 7] as u32) << 8) | j[i + 8] as u32;
            return Ok((w, h));
        }
        i += 2 + len;
    }
    Err("no image size in the JPEG")
}

pub fn from_jpeg(jpeg: &[u8]) -> Result<Vec<u8>, &'static str> {
    let (iw, ih) = jpeg_size(jpeg)?;
    if iw == 0 {
        return Err("no image size in the JPEG");
    }
    let page_w = 595.28_f64; // A4 width in points
    let page_h = page_w * ih as f64 / iw as f64;
    let (w, h) = (format!("{page_w:.2}"), format!("{page_h:.2}"));
    let mut out: Vec<u8> = Vec::with_capacity(jpeg.len() + 1024);
    let mut offsets: Vec<usize> = Vec::new();
    // ISO-8859-1 header line: the four high bytes after "%" are written as they are
    out.extend_from_slice(b"%PDF-1.4\n%");
    out.extend_from_slice(&[0xe2, 0xe3, 0xcf, 0xd3]);
    out.push(b'\n');
    let put = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, s: &str| {
        offsets.push(out.len());
        out.extend_from_slice(s.as_bytes());
    };
    put(&mut out, &mut offsets, "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    put(&mut out, &mut offsets, "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    put(&mut out, &mut offsets, &format!("3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>\nendobj\n"));
    put(&mut out, &mut offsets, &format!("4 0 obj\n<< /Type /XObject /Subtype /Image /Width {iw} /Height {ih} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n", jpeg.len()));
    out.extend_from_slice(jpeg);
    out.extend_from_slice(b"\nendstream\nendobj\n");
    let content = format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q");
    put(&mut out, &mut offsets, &format!("5 0 obj\n<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n", content.len()));
    let xref = out.len();
    let mut x = String::from("xref\n0 6\n0000000000 65535 f \n");
    for o in &offsets {
        x.push_str(&format!("{o:010} 00000 n \n"));
    }
    x.push_str(&format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"));
    out.extend_from_slice(x.as_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal JPEG head: SOI, an APP0 segment, then SOF0 with a height of 1000 and a width of 800.
    fn jpeg() -> Vec<u8> {
        let mut j = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0, 0];
        j.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 8, 0x03, 0xe8, 0x03, 0x20, 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        j.extend_from_slice(&[0xff, 0xd9]);
        j
    }

    #[test]
    fn size_and_pdf() {
        let j = jpeg();
        assert_eq!(jpeg_size(&j), Ok((800, 1000)));
        assert!(jpeg_size(b"nope").is_err());
        let pdf = from_jpeg(&j).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.starts_with("%PDF-1.4\n%"));
        assert!(text.contains("/MediaBox [0 0 595.28 744.10]"), "A4 width, the photo's aspect");
        assert!(text.contains("/Width 800 /Height 1000"));
        assert!(text.ends_with("%%EOF\n"));
        // every xref entry points at its object
        let at = |n: &str| pdf.windows(n.len()).position(|w| w == n.as_bytes()).unwrap();
        let xref = text.find("xref\n").unwrap();
        let entries: Vec<usize> = text[xref..].lines().skip(3).take(5).map(|l| l[..10].parse().unwrap()).collect();
        for (i, off) in entries.iter().enumerate() {
            assert_eq!(*off, at(&format!("{} 0 obj", i + 1)));
        }
    }
}
