//! Downloading, checking and saving generated images.

use std::{io::Cursor, path::Path};

use crate::{ImageError, SavedImage, openai::error_message};

/// Largest image accepted from a service.
const MAX_BYTES: usize = 32 * 1024 * 1024;

/// Standard or URL-safe base64, padding and whitespace tolerated.
pub(crate) fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let clean: Vec<u8> = text
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        if chunk.len() == 1 {
            return None;
        }
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= value(c)? << (18 - 6 * i);
        }
        let bytes = n.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    Some(out)
}

/// A safe file name stem from the prompt or a given name: letters (any script), digits, `-`, `_`.
pub(crate) fn file_stem(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let mut stem = String::new();
    for part in cleaned.split('-').filter(|s| !s.is_empty()) {
        if !stem.is_empty() {
            stem.push('-');
        }
        stem.push_str(part);
    }
    let stem: String = stem.chars().take(24).collect();
    if stem.is_empty() { "image".to_owned() } else { stem }
}

pub(crate) async fn download(
    http: &reqwest::Client,
    provider: &str,
    url: &str,
) -> Result<Vec<u8>, ImageError> {
    let net = |e: reqwest::Error| ImageError::Network {
        provider: provider.to_owned(),
        detail: e.to_string(),
    };
    let resp = http.get(url).send().await.map_err(net)?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(ImageError::Status {
            provider: provider.to_owned(),
            status: status.as_u16(),
            message: error_message(&body),
        });
    }
    if resp.content_length().is_some_and(|len| len > MAX_BYTES as u64) {
        return Err(ImageError::NotAnImage {
            provider: provider.to_owned(),
        });
    }
    let bytes = resp.bytes().await.map_err(net)?;
    if bytes.len() > MAX_BYTES {
        return Err(ImageError::NotAnImage {
            provider: provider.to_owned(),
        });
    }
    Ok(bytes.to_vec())
}

/// Checks the bytes are a PNG / JPEG / WebP / GIF image and writes them as a new file.
pub(crate) async fn write(
    dir: &Path,
    stem: &str,
    provider: &str,
    bytes: Vec<u8>,
) -> Result<SavedImage, ImageError> {
    let not_image = || ImageError::NotAnImage {
        provider: provider.to_owned(),
    };
    let format = image::guess_format(&bytes).map_err(|_| not_image())?;
    let ext = match format {
        image::ImageFormat::Png => "png",
        image::ImageFormat::Jpeg => "jpg",
        image::ImageFormat::WebP => "webp",
        image::ImageFormat::Gif => "gif",
        _ => return Err(not_image()),
    };
    let (width, height) = image::ImageReader::with_format(Cursor::new(&bytes), format)
        .into_dimensions()
        .map_err(|_| not_image())?;
    let io = |path: &Path| {
        let path = path.display().to_string();
        move |source| ImageError::Io { path, source }
    };
    tokio::fs::create_dir_all(dir).await.map_err(io(dir))?;
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let path = dir.join(format!("{stem}-{}.{ext}", &unique[..8]));
    tokio::fs::write(&path, bytes).await.map_err(io(&path))?;
    tracing::info!(path = %path.display(), width, height, "image saved");
    Ok(SavedImage { path, width, height })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_known_vectors() {
        assert_eq!(decode_base64("aGVsbG8=").as_deref(), Some(&b"hello"[..]));
        assert_eq!(decode_base64("aGVsbG8").as_deref(), Some(&b"hello"[..]));
        assert_eq!(decode_base64("aGk=\n").as_deref(), Some(&b"hi"[..]));
        assert_eq!(decode_base64("-_8=").as_deref(), Some(&[0xfb, 0xff][..]));
        assert_eq!(decode_base64("").as_deref(), Some(&b""[..]));
        assert!(decode_base64("a").is_none());
        assert!(decode_base64("a*bc").is_none());
    }

    #[test]
    fn stems_are_short_and_safe() {
        assert_eq!(file_stem("A cat, sitting on a mat!"), "A-cat-sitting-on-a-mat");
        assert_eq!(file_stem("../../x"), "x");
        assert_eq!(
            file_stem("一只在草地上奔跑的小狗，阳光明媚，高清摄影风格"),
            "一只在草地上奔跑的小狗-阳光明媚-高清摄影风格"
        );
        assert_eq!(file_stem("!!!"), "image");
    }
}
