//! Reading the attached document (§6.4, FR-DOCK-08).
//!
//! Docking onto a window starts a read of everything it contains, because the next instruction the
//! user types is almost always *about* that document. The read runs on a worker thread — UI
//! Automation and the Office object model both block, and a large file takes seconds — and reports
//! progress back to the UI thread, which shows a bar and keeps the composer locked until it is
//! done. Sending an instruction mid-read would answer without the document the user is looking at.
//!
//! Which channel is used depends on the application, following §8 "object model first":
//!
//! | Application | Channel |
//! |---|---|
//! | Word / Excel / PowerPoint / WPS | the Office object model (COM), via `oa-office-com` |
//! | Notepad / WordPad / editors | UI Automation (`AccessibilityReader`) |
//! | PDF viewers | OCR, imported as a Word document (M6; reports `Unsupported` today) |

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oa_core::AppKind;
use oa_platform::AccessibilityReader;

/// Upper bound on what one read hands to the model. 200 k characters is far more than a context
/// window holds; the point is to stop a runaway document from exhausting memory.
pub const READ_LIMIT_CHARS: usize = 200_000;

/// What the worker reports back to the UI thread.
#[derive(Clone, Debug, PartialEq)]
pub enum ReadEvent {
    /// Fraction complete, 0..=1.
    Progress(f32),
    /// The document was read: full text plus whether it was cut at the limit.
    Done { text: String, truncated: bool },
    /// The document could not be read; the string is already translated for display.
    Failed(String),
}

/// Which channel a window's text comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    /// The Office object model over COM.
    ObjectModel,
    /// UI Automation — the standard way to read an application with no object model.
    Accessibility,
    /// Rasterised document: OCR, then imported as a Word file.
    Ocr,
}

/// The text of the PDF at `path`, its pages one after another, cut at `limit` characters.
fn pdf_file_text(path: &std::path::Path, limit: usize) -> Result<(String, bool), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let pages = oa_tools::files::pdf::page_texts(&bytes)?;
    Ok(join_pages(&pages, limit))
}

/// Pages separated by a blank line, at most `limit` characters; true when cut.
fn join_pages(pages: &[String], limit: usize) -> (String, bool) {
    let all = pages
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if all.chars().count() > limit {
        (all.chars().take(limit).collect(), true)
    } else {
        (all, false)
    }
}

/// Pick the reading channel for an application (§8.1: object model first, OCR last).
pub fn channel_for(app: AppKind) -> Channel {
    match app {
        AppKind::Word
        | AppKind::Excel
        | AppKind::PowerPoint
        | AppKind::WpsWriter
        | AppKind::WpsSheets
        | AppKind::WpsPresentation => Channel::ObjectModel,
        AppKind::PdfViewer => Channel::Ocr,
        _ => Channel::Accessibility,
    }
}

/// What the Office channel needs to reach a running application.
#[derive(Clone, Copy, Debug)]
pub struct OfficeAccess {
    /// How long one COM call may take before the driver gives up.
    pub timeout_ms: u32,
    /// Prefer WPS over Microsoft Office when both are installed.
    pub prefer_wps: bool,
}

/// Read an Office document through its object model: attach to the window, ask for a summary,
/// then let go of the session.
///
/// Returns the document text plus whether it was cut at the limit.
#[cfg(windows)]
fn read_office(
    target: &oa_core::WindowRef,
    access: OfficeAccess,
    emit: &impl Fn(ReadEvent),
) -> Result<(String, bool), String> {
    use oa_office::{OfficeDriver, OfficeRequest, OfficeResponse, ReadQuery};

    let driver = oa_office_com::ComDriver::new(access.timeout_ms, access.prefer_wps);
    let attached = driver
        .submit(OfficeRequest::Attach {
            window: target.clone(),
        })
        .blocking_recv()
        .map_err(|_| "the Office driver stopped answering".to_string())?
        .map_err(|e| e.to_string())?;
    let OfficeResponse::Attached { session, .. } = attached else {
        return Err("the Office driver answered something other than Attached".into());
    };
    emit(ReadEvent::Progress(0.6));

    let read = driver
        .submit(OfficeRequest::Read {
            session,
            query: ReadQuery::Summary,
        })
        .blocking_recv();
    // Let the application go whatever the read produced — a failed read included: a session left
    // open keeps the COM object alive and can stop the user from closing the document.
    match driver.submit(OfficeRequest::Detach { session }).blocking_recv() {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::warn!("detaching after the read: {e}"),
        Err(_) => tracing::warn!("detaching after the read: the Office driver stopped answering"),
    }
    let read = read
        .map_err(|_| "the Office driver stopped answering".to_string())?
        .map_err(|e| e.to_string())?;

    let OfficeResponse::Read(result) = read else {
        return Err("the Office driver answered something other than Read".into());
    };
    let text = result
        .data
        .get("text")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Ok((text, result.truncated))
}

#[cfg(not(windows))]
fn read_office(
    _target: &oa_core::WindowRef,
    _access: OfficeAccess,
    _emit: &impl Fn(ReadEvent),
) -> Result<(String, bool), String> {
    Err("the Office object model is only available on Windows".into())
}

/// Handle to a running read. Dropping it asks the worker to stop at its next checkpoint.
pub struct Reading {
    cancel: Arc<AtomicBool>,
}

impl Reading {
    /// Ask the worker to stop; it will not report again.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Start reading `target` on a worker thread.
///
/// Events arrive on the returned channel. The UI thread drains it from a timer rather than being
/// called back directly: the controller is an `Rc` and cannot cross a thread boundary, and a
/// channel keeps the worker completely ignorant of the UI.
pub fn start(
    reader: Arc<dyn AccessibilityReader>,
    target: oa_core::WindowRef,
    office: OfficeAccess,
    file: Option<std::path::PathBuf>,
) -> (Reading, std::sync::mpsc::Receiver<ReadEvent>) {
    let app = target.app;
    let cancel = Arc::new(AtomicBool::new(false));
    let handle = Reading {
        cancel: Arc::clone(&cancel),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    // Kept here: when the thread cannot start, the UI still gets its terminal event.
    let spawn_failed = tx.clone();

    std::thread::Builder::new()
        .name("oa-read".into())
        .spawn(move || {
            let emit = {
                let cancel = Arc::clone(&cancel);
                move |event: ReadEvent| {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    // A closed channel means the UI dropped the read; nothing to report to.
                    let _ = tx.send(event);
                }
            };
            // Connecting is the slow, unmeasurable part (COM activation, UIA bootstrap): show
            // movement so the bar is not frozen at zero while it happens.
            emit(ReadEvent::Progress(0.15));
            // A PDF OctoAgent opened itself: its file is known, so it is read, not the window
            // (a browser's window said "无标题, 39 字" for it, 0.1.25).
            if let Some(path) = file {
                match pdf_file_text(&path, READ_LIMIT_CHARS) {
                    Ok((text, truncated)) => {
                        emit(ReadEvent::Progress(1.0));
                        emit(ReadEvent::Done { text, truncated });
                    }
                    Err(why) => emit(ReadEvent::Failed(why)),
                }
                return;
            }
            match channel_for(app) {
                Channel::Accessibility => {
                    emit(ReadEvent::Progress(0.4));
                    match reader.document_text(target.id, READ_LIMIT_CHARS) {
                        Ok(Some(snapshot)) => {
                            emit(ReadEvent::Progress(1.0));
                            emit(ReadEvent::Done {
                                text: snapshot.text,
                                truncated: snapshot.truncated,
                            });
                        }
                        // An editor with nothing in it is a successful read of an empty document.
                        Ok(None) => {
                            emit(ReadEvent::Progress(1.0));
                            emit(ReadEvent::Done {
                                text: String::new(),
                                truncated: false,
                            });
                        }
                        Err(e) => emit(ReadEvent::Failed(e.to_string())),
                    }
                }
                Channel::ObjectModel => match read_office(&target, office, &emit) {
                    Ok((text, truncated)) => {
                        emit(ReadEvent::Progress(1.0));
                        emit(ReadEvent::Done { text, truncated });
                    }
                    Err(why) => emit(ReadEvent::Failed(why)),
                },
                Channel::Ocr => {
                    emit(ReadEvent::Failed("PDF reading (OCR) is not connected yet".into()));
                }
            }
        })
        .map_or_else(
            |e| {
                tracing::error!("could not start the reading thread: {e}");
                let _ = spawn_failed.send(ReadEvent::Failed(format!("could not start reading: {e}")));
            },
            |_| (),
        );
    (handle, rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn office_applications_use_the_object_model_and_editors_use_accessibility() {
        assert_eq!(channel_for(AppKind::Word), Channel::ObjectModel);
        assert_eq!(channel_for(AppKind::Excel), Channel::ObjectModel);
        assert_eq!(channel_for(AppKind::PowerPoint), Channel::ObjectModel);
        assert_eq!(channel_for(AppKind::WpsWriter), Channel::ObjectModel);
        assert_eq!(channel_for(AppKind::TextEditor), Channel::Accessibility);
        assert_eq!(channel_for(AppKind::Other), Channel::Accessibility);
        assert_eq!(channel_for(AppKind::PdfViewer), Channel::Ocr);
    }

    #[test]
    fn a_pdf_file_reads_as_its_pages() {
        let pages = vec!["第一页".to_owned(), "  ".to_owned(), "第二页\n".to_owned()];
        assert_eq!(join_pages(&pages, 100), ("第一页\n\n第二页".to_owned(), false));
        assert_eq!(join_pages(&pages, 4), ("第一页\n".to_owned(), true));
        assert!(pdf_file_text(std::path::Path::new("no-such.pdf"), 10).is_err());
    }

    #[test]
    fn a_cancelled_read_stops_reporting() {
        let reading = Reading {
            cancel: Arc::new(AtomicBool::new(false)),
        };
        assert!(!reading.cancel.load(Ordering::Relaxed));
        reading.cancel();
        assert!(reading.cancel.load(Ordering::Relaxed));
    }
}
