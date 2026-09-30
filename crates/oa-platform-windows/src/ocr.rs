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
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::HSTRING;

use oa_core::PhysRect;
use oa_platform::{Ocr, OcrLine, PResult, PlatformError};

use crate::ocr_text::join_words;

/// Tried in order when the caller names no language: Chinese, then the user's languages.
const PREFERRED: &[&str] = &["zh-Hans-CN", "zh-CN", "zh-Hans"];

const NO_LANGUAGE: &str = "Windows has no OCR language installed; add Chinese (Simplified) or English in \
                           Settings → Time & language → Language (with its optical character recognition feature)";

type Job = Box<dyn FnOnce() + Send>;

/// Runs `f` on the OCR thread and waits for it.
///
/// One thread, in the MTA for the life of the process. `windows` caches WinRT activation
/// factories process-wide, so tearing the MTA down after a call (a thread per call with
/// `CoUninitialize`) left the cache pointing into a dead apartment, and the second OCR call
/// crashed the whole program (STATUS_ACCESS_VIOLATION, measured 2026-09-27: `languages()` then
/// `ocr_png()`).
fn on_mta<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    static WORKER: std::sync::OnceLock<std::sync::Mutex<std::sync::mpsc::Sender<Job>>> =
        std::sync::OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let spawned = std::thread::Builder::new().name("oa-ocr".into()).spawn(move || {
            // SAFETY: joins the MTA for this thread; it is never left (see above).
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            for job in rx {
                // A panic in one recognition must not end the thread for good: every later call
                // would then fail with "the OCR thread is not running". The caller of the lost job
                // sees its reply channel close.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "cannot start the OCR thread");
        }
        std::sync::Mutex::new(tx)
    });
    let (reply, result) = std::sync::mpsc::channel();
    let job: Job = Box::new(move || {
        let _ = reply.send(f());
    });
    worker
        .lock()
        .map_err(|_| "the OCR thread failed".to_owned())?
        .send(job)
        .map_err(|_| "the OCR thread is not running".to_owned())?;
    result.recv().map_err(|_| "the OCR thread failed".to_owned())?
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
