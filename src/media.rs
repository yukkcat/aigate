use anyhow::{anyhow, Result};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use bytes::{BufMut, Bytes, BytesMut};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageDimensions {
    pub width: u32,
    pub height: u32,
    pub is_vector: bool,
}

impl ImageDimensions {
    pub fn max_edge(&self) -> u32 {
        self.width.max(self.height)
    }

    pub fn pixel_area(&self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }
}

#[derive(Debug, Clone)]
pub struct MultipartPart {
    pub name: String,
    pub filename: Option<String>,
    pub content_type: String,
    pub bytes: Bytes,
}

pub fn ext_by_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "image/jpeg" | "image/jpg" | "image/pjpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/heic" => Some("heic"),
        "image/heif" => Some("heif"),
        "image/avif" => Some("avif"),
        "image/bmp" => Some("bmp"),
        "image/svg+xml" => Some("svg"),
        "video/mp4" => Some("mp4"),
        "video/quicktime" => Some("mov"),
        "video/webm" => Some("webm"),
        "video/x-msvideo" => Some("avi"),
        "video/mpeg" => Some("mpeg"),
        "video/3gpp" => Some("3gp"),
        "video/x-matroska" => Some("mkv"),
        "audio/mpeg" | "audio/mp3" => Some("mp3"),
        "audio/wav" | "audio/x-wav" | "audio/wave" => Some("wav"),
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => Some("m4a"),
        "audio/aac" => Some("aac"),
        "audio/ogg" => Some("ogg"),
        "audio/opus" => Some("opus"),
        "audio/webm" => Some("webm"),
        "audio/flac" => Some("flac"),
        "application/pdf" => Some("pdf"),
        "text/plain" => Some("txt"),
        "text/markdown" => Some("md"),
        "text/csv" => Some("csv"),
        "application/json" => Some("json"),
        _ => None,
    }
}

pub fn mime_by_ext(ext: &str) -> Option<&'static str> {
    match ext {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "heic" => Some("image/heic"),
        "heif" => Some("image/heif"),
        "avif" => Some("image/avif"),
        "bmp" => Some("image/bmp"),
        "svg" => Some("image/svg+xml"),
        "mp4" => Some("video/mp4"),
        "mov" => Some("video/quicktime"),
        "webm" => Some("video/webm"),
        "avi" => Some("video/x-msvideo"),
        "mpeg" | "mpg" => Some("video/mpeg"),
        "3gp" => Some("video/3gpp"),
        "mkv" => Some("video/x-matroska"),
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "m4a" => Some("audio/mp4"),
        "aac" => Some("audio/aac"),
        "ogg" => Some("audio/ogg"),
        "opus" => Some("audio/opus"),
        "flac" => Some("audio/flac"),
        "pdf" => Some("application/pdf"),
        "txt" => Some("text/plain"),
        "md" => Some("text/markdown"),
        "csv" => Some("text/csv"),
        "json" => Some("application/json"),
        _ => None,
    }
}

pub fn sniff_mime_from_bytes(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 4 {
        return None;
    }
    if bytes.starts_with(b"%PDF") {
        return Some("application/pdf");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        return Some("image/png");
    }
    if bytes.starts_with(b"GIF8") {
        return Some("image/gif");
    }
    if bytes.starts_with(b"BM") && bytes.len() >= 14 {
        return Some("image/bmp");
    }
    if bytes.starts_with(b"fLaC") {
        return Some("audio/flac");
    }
    if bytes.starts_with(b"OggS") {
        return Some("audio/ogg");
    }
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some("video/webm");
    }
    if bytes.starts_with(b"ID3") || (bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0) {
        return Some("audio/mpeg");
    }
    if bytes.len() >= 12 {
        if &bytes[0..4] == b"RIFF" {
            if &bytes[8..12] == b"WEBP" {
                return Some("image/webp");
            }
            if &bytes[8..12] == b"WAVE" {
                return Some("audio/wav");
            }
            if &bytes[8..12] == b"AVI " {
                return Some("video/x-msvideo");
            }
        }
        if &bytes[4..8] == b"ftyp" {
            let brand = std::str::from_utf8(&bytes[8..12]).unwrap_or("").to_ascii_lowercase();
            return Some(match brand.as_str() {
                "qt  " => "video/quicktime",
                "m4a " => "audio/mp4",
                "heic" | "heix" | "mif1" => "image/heic",
                "avif" => "image/avif",
                b if b.starts_with("3gp") => "video/3gpp",
                _ => "video/mp4",
            });
        }
    }
    let head_len = bytes.len().min(256);
    if let Ok(s) = std::str::from_utf8(&bytes[..head_len]) {
        let trimmed = s.trim_start();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("<svg ")
            || lower.starts_with("<svg>")
            || (lower.starts_with("<?xml") && lower.contains("<svg"))
        {
            return Some("image/svg+xml");
        }
    }
    None
}

pub fn resolve_mime_and_ext(raw_mime: &str, filename: &str, sample: &[u8]) -> (String, String) {
    let mut mime = raw_mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime == "image/jpg" || mime == "image/pjpeg" {
        mime = "image/jpeg".into();
    } else if mime == "audio/mp3" {
        mime = "audio/mpeg".into();
    } else if mime == "audio/x-wav" || mime == "audio/wave" {
        mime = "audio/wav".into();
    } else if mime == "audio/x-m4a" || mime == "audio/m4a" {
        mime = "audio/mp4".into();
    }

    let mut ext = ext_by_mime(&mime).unwrap_or("").to_string();
    if ext.is_empty() && !filename.trim().is_empty() {
        if let Some(dot_idx) = filename.trim().rfind('.') {
            let cand = filename.trim()[dot_idx + 1..].to_ascii_lowercase();
            if let Some(mapped_mime) = mime_by_ext(&cand) {
                ext = if cand == "jpeg" { "jpg".into() } else { cand };
                if mime.is_empty() || mime == "application/octet-stream" {
                    mime = mapped_mime.into();
                }
            }
        }
    }
    if (mime.is_empty() || mime == "application/octet-stream" || ext.is_empty()) && !sample.is_empty() {
        if let Some(sniffed) = sniff_mime_from_bytes(sample) {
            if mime.is_empty() || mime == "application/octet-stream" {
                mime = sniffed.into();
            }
            if ext.is_empty() {
                ext = ext_by_mime(sniffed).unwrap_or("").into();
            }
        }
    }
    if mime.is_empty() {
        mime = "application/octet-stream".into();
    }
    if ext.is_empty() {
        ext = "bin".into();
    }
    (mime, ext)
}

pub fn extract_image_dimensions(bytes: &[u8]) -> Option<ImageDimensions> {
    if bytes.len() < 10 {
        return None;
    }
    // PNG: 89 50 4E 47 0D 0A 1A 0A + len(4) + "IHDR"(4) + width(4) + height(4)
    if bytes.len() >= 24 && bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        if width > 0 && height > 0 {
            return Some(ImageDimensions { width, height, is_vector: false });
        }
    }
    // GIF
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let width = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let height = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        if width > 0 && height > 0 {
            return Some(ImageDimensions { width, height, is_vector: false });
        }
    }
    // BMP
    if bytes.len() >= 26 && bytes.starts_with(b"BM") {
        let width = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
        let height = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
        if width > 0 && height > 0 {
            return Some(ImageDimensions { width, height, is_vector: false });
        }
    }
    // WebP
    if bytes.len() >= 30 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let chunk = &bytes[12..16];
        if chunk == b"VP8 " && bytes[23] == 0x9D && bytes[24] == 0x01 && bytes[25] == 0x2A {
            let width = (u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF) as u32;
            let height = (u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF) as u32;
            if width > 0 && height > 0 {
                return Some(ImageDimensions { width, height, is_vector: false });
            }
        } else if chunk == b"VP8L" && bytes.len() >= 25 && bytes[20] == 0x2F {
            let b0 = bytes[21] as u32;
            let b1 = bytes[22] as u32;
            let b2 = bytes[23] as u32;
            let b3 = bytes[24] as u32;
            let width = 1 + (b0 | ((b1 & 0x3F) << 8));
            let height = 1 + ((b1 >> 6) | (b2 << 2) | ((b3 & 0x0F) << 10));
            return Some(ImageDimensions { width, height, is_vector: false });
        } else if chunk == b"VP8X" {
            let width = 1 + (bytes[24] as u32 | ((bytes[25] as u32) << 8) | ((bytes[26] as u32) << 16));
            let height = 1 + (bytes[27] as u32 | ((bytes[28] as u32) << 8) | ((bytes[29] as u32) << 16));
            return Some(ImageDimensions { width, height, is_vector: false });
        }
    }
    // JPEG SOF scanner
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        let mut i = 2usize;
        while i + 8 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < bytes.len() && bytes[i] == 0xFF {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let marker = bytes[i];
            i += 1;
            if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
                continue;
            }
            if i + 2 > bytes.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
            if seg_len < 2 {
                break;
            }
            if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
                if i + 7 <= bytes.len() {
                    let height = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
                    let width = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                    if width > 0 && height > 0 {
                        return Some(ImageDimensions { width, height, is_vector: false });
                    }
                }
                break;
            }
            i += seg_len;
        }
    }
    if sniff_mime_from_bytes(bytes) == Some("image/svg+xml") {
        return Some(ImageDimensions { width: 0, height: 0, is_vector: true });
    }
    None
}

pub fn decode_base64_flexible(b64: &str) -> Result<Vec<u8>> {
    let cleaned: String = b64.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let aligned_len = cleaned.len();
    STANDARD
        .decode(&cleaned)
        .or_else(|_| STANDARD_NO_PAD.decode(cleaned.trim_end_matches('=')))
        .or_else(|_| URL_SAFE.decode(&cleaned))
        .or_else(|_| URL_SAFE_NO_PAD.decode(cleaned.trim_end_matches('=')))
        .map_err(|e| anyhow!("Base64 decode failed (len={}): {}", aligned_len, e))
}

pub fn encode_base64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

pub fn extract_base64_prefix_dimensions(b64_prefix: &str) -> Option<ImageDimensions> {
    let cleaned: String = b64_prefix.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let aligned = (cleaned.len() / 4) * 4;
    if aligned < 32 {
        return None;
    }
    let bytes = decode_base64_flexible(&cleaned[..aligned]).ok()?;
    extract_image_dimensions(&bytes)
}

fn find_subslice(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from + needle.len() > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|idx| from + idx)
}

pub fn extract_multipart_boundary(content_type: &str) -> Result<String> {
    for seg in content_type.split(';').skip(1) {
        let s = seg.trim();
        if s.len() > 9 && s[..9].eq_ignore_ascii_case("boundary=") {
            let val = s[9..].trim().trim_matches('"');
            if !val.is_empty() {
                return Ok(val.to_string());
            }
        }
    }
    Err(anyhow!("Missing multipart boundary in Content-Type"))
}

/// Zero-copy multipart/form-data parser backed by `Bytes::slice` (zero buffer cloning for file parts).
pub fn parse_multipart_zero_copy(raw: Bytes, content_type: &str) -> Result<Vec<MultipartPart>> {
    let boundary = extract_multipart_boundary(content_type)?;
    let delim = format!("--{}", boundary).into_bytes();
    let crlfcrlf = b"\r\n\r\n";

    let mut pos = find_subslice(&raw, &delim, 0)
        .ok_or_else(|| anyhow!("Multipart boundary not found in request body"))?;
    let mut parts = Vec::new();

    loop {
        let mut after_delim = pos + delim.len();
        if after_delim + 2 <= raw.len() && &raw[after_delim..after_delim + 2] == b"--" {
            break;
        }
        if after_delim + 2 <= raw.len() && &raw[after_delim..after_delim + 2] == b"\r\n" {
            after_delim += 2;
        } else if after_delim < raw.len() && raw[after_delim] == b'\n' {
            after_delim += 1;
        }

        let Some(next_delim) = find_subslice(&raw, &delim, after_delim) else {
            break;
        };

        let Some(header_end) = find_subslice(&raw, crlfcrlf, after_delim) else {
            pos = next_delim;
            continue;
        };
        if header_end >= next_delim {
            pos = next_delim;
            continue;
        }

        let header_text = String::from_utf8_lossy(&raw[after_delim..header_end]);
        let mut body_end = next_delim;
        if body_end >= 2 && &raw[body_end - 2..body_end] == b"\r\n" {
            body_end -= 2;
        } else if body_end >= 1 && raw[body_end - 1] == b'\n' {
            body_end -= 1;
        }

        let body_slice = raw.slice(header_end + 4..body_end);
        let mut name = String::new();
        let mut filename = None;
        let mut part_ct = String::new();

        for line in header_text.lines() {
            let l = line.trim();
            if let Some((hk, hv)) = l.split_once(':') {
                if hk.trim().eq_ignore_ascii_case("content-disposition") {
                    for attr in hv.split(';') {
                        let a = attr.trim();
                        if a.len() >= 5 && a[..5].eq_ignore_ascii_case("name=") {
                            name = a[5..].trim().trim_matches('"').to_string();
                        } else if a.len() >= 9 && a[..9].eq_ignore_ascii_case("filename=") {
                            filename = Some(a[9..].trim().trim_matches('"').to_string());
                        }
                    }
                } else if hk.trim().eq_ignore_ascii_case("content-type") {
                    part_ct = hv.trim().to_string();
                }
            }
        }

        parts.push(MultipartPart {
            name,
            filename,
            content_type: part_ct,
            bytes: body_slice,
        });

        pos = next_delim;
    }

    Ok(parts)
}

pub fn build_multipart_body(fields: &[(String, String)], files: &[(String, String, String, Bytes)]) -> (String, Bytes) {
    let boundary = format!("----aigate{}", Uuid::new_v4().simple());
    let total_est: usize = fields.iter().map(|(k, v)| k.len() + v.len() + 96).sum::<usize>()
        + files.iter().map(|(_, _, _, b)| b.len() + 192).sum::<usize>()
        + 64;
    let mut buf = BytesMut::with_capacity(total_est);

    for (name, val) in fields {
        buf.put_slice(b"--");
        buf.put_slice(boundary.as_bytes());
        buf.put_slice(b"\r\nContent-Disposition: form-data; name=\"");
        buf.put_slice(name.as_bytes());
        buf.put_slice(b"\"\r\n\r\n");
        buf.put_slice(val.as_bytes());
        buf.put_slice(b"\r\n");
    }

    for (field_name, file_name, mime, data) in files {
        buf.put_slice(b"--");
        buf.put_slice(boundary.as_bytes());
        buf.put_slice(b"\r\nContent-Disposition: form-data; name=\"");
        buf.put_slice(field_name.as_bytes());
        buf.put_slice(b"\"; filename=\"");
        buf.put_slice(file_name.as_bytes());
        buf.put_slice(b"\"\r\nContent-Type: ");
        buf.put_slice(mime.as_bytes());
        buf.put_slice(b"\r\n\r\n");
        buf.put_slice(data);
        buf.put_slice(b"\r\n");
    }

    buf.put_slice(b"--");
    buf.put_slice(boundary.as_bytes());
    buf.put_slice(b"--\r\n");

    let ct = format!("multipart/form-data; boundary={}", boundary);
    (ct, buf.freeze())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_png_dimensions_and_mime_sniff() {
        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let bytes = decode_base64_flexible(png_b64).unwrap();
        assert_eq!(sniff_mime_from_bytes(&bytes), Some("image/png"));
        let dims = extract_image_dimensions(&bytes).unwrap();
        assert_eq!(dims.width, 1);
        assert_eq!(dims.height, 1);

        let pdf_bytes = b"%PDF-1.7\n1 0 obj";
        assert_eq!(resolve_mime_and_ext("", "doc.bin", pdf_bytes), ("application/pdf".into(), "pdf".into()));
    }

    #[test]
    fn test_zero_copy_multipart_roundtrip() {
        let fields = vec![
            ("model".to_string(), "image-alias-3".to_string()),
            ("prompt".to_string(), "hello rust".to_string()),
        ];
        let file_bytes = Bytes::from_static(b"\x89PNG\r\n\x1a\nfakebody");
        let files = vec![("image".to_string(), "ref.png".to_string(), "image/png".to_string(), file_bytes.clone())];
        let (ct, body) = build_multipart_body(&fields, &files);

        let parsed = parse_multipart_zero_copy(body, &ct).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].name, "model");
        assert_eq!(&parsed[0].bytes[..], b"image-alias-3");
        assert_eq!(parsed[2].name, "image");
        assert_eq!(parsed[2].filename.as_deref(), Some("ref.png"));
        assert_eq!(parsed[2].bytes, file_bytes);
    }
}
