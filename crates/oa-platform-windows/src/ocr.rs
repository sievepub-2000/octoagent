//! OCR with the engine Windows itself ships (`Windows.Media.Ocr`), and scanned PDF pages
//! rendered by `Windows.Data.Pdf` for it (E2). No other component is installed: the recognition
//! languages are the OCR language packs Windows already has (Chinese comes with a Chinese
//! Windows; others are added in Settings → Time & language → Language).
//!
//! Every call runs on a thread of its own in the multi-threaded apartment, so it can be made
//! from any thread (the UI's STA included) and blocks only its caller.

use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapDecoder, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::HSTRING;

use oa_core::PhysRect;
use oa_platform::{Ocr, OcrLine, PResult, PlatformError};

use crate::ocr_text::join_words;

/// Tried in order when the caller names no language: Chinese, then the user's languages.
const PREFERRED: &[&str] = &["zh-Hans-CN", "zh-CN", "zh-Hans"];

const NO_LANGUAGE: &str = "Windows has no OCR language installed; add Chinese (Simplified) or English in \
                           Settings → Time & language → Language (with its optical character recognition feature)";

/// Runs `f` on a new MTA thread and waits for it.
fn on_mta<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    std::thread::spawn(move || {
        // SAFETY: initialises COM for this new thread only; balanced by CoUninitialize below.
        let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let result = f();
        if init.is_ok() {
            // SAFETY: pairs the successful CoInitializeEx above on the same thread.
            unsafe { CoUninitialize() };
        }
        result
    })
    .join()
    .map_err(|_| "the OCR thread failed".to_owned())?
}

fn err(e: windows::core::Error) -> String {
    e.message()
}

fn engine(langs: &[String]) -> Result<OcrEngine, String> {
    let wanted: Vec<&str> = if langs.is_empty() {
        PREFERRED.to_vec()
    } else {
        langs.iter().map(String::as_str).collect()
    };
    for tag in wanted {
        let Ok(language) = Language::CreateLanguage(&HSTRING::from(tag)) else {
            continue;
        };
        if OcrEngine::IsLanguageSupported(&language).unwrap_or(false) {
            if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&language) {
                return Ok(engine);
            }
        }
    }
    OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| NO_LANGUAGE.to_owned())
}

/// An in-memory stream holding `bytes`, positioned at the start.
fn stream_of(bytes: &[u8]) -> windows::core::Result<InMemoryRandomAccessStream> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(bytes)?;
    let buffer = writer.DetachBuffer()?;
    let stream = InMemoryRandomAccessStream::new()?;
    stream.WriteAsync(&buffer)?.join()?;
    stream.FlushAsync()?.join()?;
    stream.Seek(0)?;
    Ok(stream)
}

fn decode(stream: &InMemoryRandomAccessStream) -> windows::core::Result<SoftwareBitmap> {
    let decoder = BitmapDecoder::CreateAsync(stream)?.join()?;
    let bitmap = decoder.GetSoftwareBitmapAsync()?.join()?;
    SoftwareBitmap::Convert(&bitmap, BitmapPixelFormat::Bgra8)
}

fn recognize(engine: &OcrEngine, bitmap: &SoftwareBitmap) -> Result<OcrResult, String> {
    let max = OcrEngine::MaxImageDimension().unwrap_or(10_000);
    let (w, h) = (
        bitmap.PixelWidth().map_err(err)?,
        bitmap.PixelHeight().map_err(err)?,
    );
    if u32::try_from(w.max(h)).unwrap_or(u32::MAX) > max {
        return Err(format!(
            "the picture is {w}×{h}; Windows OCR reads at most {max} pixels per side"
        ));
    }
    engine.RecognizeAsync(bitmap).map_err(err)?.join().map_err(err)
}

/// Lines of text with their rectangles (pixels of the picture).
fn lines(result: &OcrResult) -> Result<Vec<OcrLine>, String> {
    let mut out = Vec::new();
    for line in result.Lines().map_err(err)? {
        let mut texts = Vec::new();
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, 0f32, 0f32);
        for word in line.Words().map_err(err)? {
            texts.push(word.Text().map_err(err)?.to_string());
            if let Ok(r) = word.BoundingRect() {
                x0 = x0.min(r.X);
                y0 = y0.min(r.Y);
                x1 = x1.max(r.X + r.Width);
                y1 = y1.max(r.Y + r.Height);
            }
        }
        let text = join_words(texts.iter().map(String::as_str));
        if text.is_empty() {
            continue;
        }
        let rect = if x0 <= x1 {
            PhysRect {
                x: x0 as i32,
                y: y0 as i32,
                w: (x1 - x0) as i32,
                h: (y1 - y0) as i32,
            }
        } else {
            PhysRect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            }
        };
        out.push(OcrLine { text, rect });
    }
    Ok(out)
}

fn text_of(lines: &[OcrLine]) -> String {
    lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text in a PNG (or JPEG / BMP / GIF / TIFF) picture, one line per line.
pub fn ocr_png(png: &[u8]) -> Result<String, String> {
    let bytes = png.to_vec();
    on_mta(move || {
        let bitmap = decode(&stream_of(&bytes).map_err(err)?).map_err(err)?;
        let result = recognize(&engine(&[])?, &bitmap)?;
        Ok(text_of(&lines(&result)?))
    })
}

/// The text of the given pages (0-based) of a PDF, rendered at up to twice their size.
pub fn ocr_pdf_pages(pdf: &[u8], pages: &[usize]) -> Result<Vec<String>, String> {
    let (bytes, pages) = (pdf.to_vec(), pages.to_vec());
    on_mta(move || {
        let engine = engine(&[])?;
        let doc = PdfDocument::LoadFromStreamAsync(&stream_of(&bytes).map_err(err)?)
            .map_err(err)?
            .join()
            .map_err(err)?;
        let count = doc.PageCount().map_err(err)? as usize;
        let max = OcrEngine::MaxImageDimension().unwrap_or(2_600) as f32;
        let mut out = Vec::with_capacity(pages.len());
        for &i in &pages {
            if i >= count {
                out.push(String::new());
                continue;
            }
            let page = doc.GetPage(i as u32).map_err(err)?;
            let size = page.Size().map_err(err)?;
            let scale = (max / size.Width.max(size.Height).max(1.0)).min(2.0);
            let options = PdfPageRenderOptions::new().map_err(err)?;
            options
                .SetDestinationWidth((size.Width * scale) as u32)
                .map_err(err)?;
            let image = InMemoryRandomAccessStream::new().map_err(err)?;
            page.RenderWithOptionsToStreamAsync(&image, &options)
                .map_err(err)?
                .join()
                .map_err(err)?;
            image.Seek(0).map_err(err)?;
            let bitmap = decode(&image).map_err(err)?;
            out.push(text_of(&lines(&recognize(&engine, &bitmap)?)?));
        }
        Ok(out)
    })
}

/// OCR languages Windows has (BCP-47 tags).
pub fn languages() -> Vec<String> {
    on_mta(|| {
        let mut out = Vec::new();
        for lang in OcrEngine::AvailableRecognizerLanguages().map_err(err)? {
            out.push(lang.LanguageTag().map_err(err)?.to_string());
        }
        Ok(out)
    })
    .unwrap_or_default()
}

/// [`Ocr`] for the platform layer, over the same engine.
#[derive(Clone, Copy, Debug, Default)]
pub struct WinOcr;

impl Ocr for WinOcr {
    fn recognize(&self, width: u32, height: u32, rgba: &[u8], langs: &[String]) -> PResult<Vec<OcrLine>> {
        if rgba.len() != (width as usize) * (height as usize) * 4 {
            return Err(PlatformError::Os(
                "OCR: the pixel buffer does not match its size".into(),
            ));
        }
        // SoftwareBitmap wants BGRA.
        let mut bgra = rgba.to_vec();
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let langs = langs.to_vec();
        on_mta(move || {
            let writer = DataWriter::new().map_err(err)?;
            writer.WriteBytes(&bgra).map_err(err)?;
            let buffer = writer.DetachBuffer().map_err(err)?;
            let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
                &buffer,
                BitmapPixelFormat::Bgra8,
                i32::try_from(width).unwrap_or(i32::MAX),
                i32::try_from(height).unwrap_or(i32::MAX),
            )
            .map_err(err)?;
            lines(&recognize(&engine(&langs)?, &bitmap)?)
        })
        .map_err(PlatformError::Os)
    }

    fn languages(&self) -> Vec<String> {
        languages()
    }
}
