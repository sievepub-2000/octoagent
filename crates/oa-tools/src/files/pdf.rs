//! PDF without a PDF program: the text of each page (pdf-extract), the page count and document
//! information, and page-level edits — rotate, delete, keep only some pages (lopdf, which
//! pdf-extract re-exports). Reflowing a PDF into editable text is Word's job (`document.open`).

use pdf_extract::{Document, Object};
use serde::{Deserialize, Serialize};

/// Facts about a PDF.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PdfInfo {
    pub pages: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub encrypted: bool,
}

fn load(bytes: &[u8]) -> Result<Document, String> {
    std::panic::catch_unwind(|| Document::load_mem(bytes))
        .map_err(|_| "the PDF is damaged (reading it crashed)".to_owned())?
        .map_err(|e| format!("not a readable PDF: {e}"))
}

/// Number of pages, `None` when the file cannot be read.
pub fn count_pages(bytes: &[u8]) -> Option<usize> {
    load(bytes).ok().map(|d| d.get_pages().len())
}

fn info_text(doc: &Document, key: &[u8]) -> Option<String> {
    let info = doc.trailer.get(b"Info").ok()?;
    let dict = match info {
        Object::Reference(id) => doc.get_dictionary(*id).ok()?,
        Object::Dictionary(d) => d,
        _ => return None,
    };
    let Object::String(raw, _) = dict.get(key).ok()? else {
        return None;
    };
    let s = if let Some(utf16) = raw.strip_prefix(&[0xFE, 0xFF]) {
        encoding_rs::UTF_16BE
            .decode_without_bom_handling(utf16)
            .0
            .into_owned()
    } else {
        String::from_utf8_lossy(raw).into_owned()
    };
    Some(s.trim().to_owned()).filter(|s| !s.is_empty())
}

pub fn info(bytes: &[u8]) -> Result<PdfInfo, String> {
    let doc = load(bytes)?;
    Ok(PdfInfo {
        pages: doc.get_pages().len(),
        title: info_text(&doc, b"Title"),
        author: info_text(&doc, b"Author"),
        encrypted: doc.is_encrypted(),
    })
}

/// The text of every page, in order. A page without a text layer (a scan) comes back empty.
pub fn page_texts(bytes: &[u8]) -> Result<Vec<String>, String> {
    std::panic::catch_unwind(|| pdf_extract::extract_text_from_mem_by_pages(bytes))
        .map_err(|_| "the PDF is damaged (text extraction crashed)".to_owned())?
        .map_err(|e| format!("pdf text extraction failed: {e}"))
}

/// One change of `pdf.edit`. Pages count from 1 and always mean the pages of the file as it was
/// before the edit, whatever the order of the operations.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum PdfOp {
    /// Turn pages clockwise by 90, 180 or 270 degrees (empty `pages`: every page).
    Rotate {
        /// Pages to turn, from 1 (empty: all).
        #[serde(default)]
        pages: Vec<u32>,
        /// 90, 180 or 270 (clockwise).
        degrees: i64,
    },
    /// Remove these pages.
    DeletePages {
        /// Pages to remove, from 1.
        pages: Vec<u32>,
    },
    /// Keep only these pages (the rest are removed), e.g. to save pages 3-5 as their own file.
    KeepPages {
        /// Pages to keep, from 1.
        pages: Vec<u32>,
    },
}

fn check_pages(pages: &[u32], total: usize) -> Result<(), String> {
    if let Some(p) = pages.iter().find(|&&p| p == 0 || p as usize > total) {
        return Err(format!("page {p} does not exist; the PDF has pages 1-{total}"));
    }
    Ok(())
}

/// Apply `ops` and return the new file's bytes and its page count.
pub fn edit(bytes: &[u8], ops: &[PdfOp]) -> Result<(Vec<u8>, usize), String> {
    let mut doc = load(bytes)?;
    if doc.is_encrypted() {
        return Err("the PDF is encrypted; it cannot be changed here".into());
    }
    let pages = doc.get_pages();
    let total = pages.len();
    let mut remove: Vec<u32> = Vec::new();
    for op in ops {
        match op {
            PdfOp::Rotate {
                pages: which,
                degrees,
            } => {
                if ![90, 180, 270, -90].contains(degrees) {
                    return Err(format!("rotate by 90, 180 or 270 degrees, not {degrees}"));
                }
                check_pages(which, total)?;
                let targets: Vec<u32> = if which.is_empty() {
                    pages.keys().copied().collect()
                } else {
                    which.clone()
                };
                for n in targets {
                    let id = pages[&n];
                    let dict = doc.get_dictionary_mut(id).map_err(|e| format!("page {n}: {e}"))?;
                    let now = dict
                        .get(b"Rotate")
                        .ok()
                        .and_then(|o| o.as_i64().ok())
                        .unwrap_or(0);
                    dict.set("Rotate", Object::Integer((now + degrees).rem_euclid(360)));
                }
            }
            PdfOp::DeletePages { pages: which } => {
                check_pages(which, total)?;
                remove.extend(which);
            }
            PdfOp::KeepPages { pages: which } => {
                check_pages(which, total)?;
                remove.extend(pages.keys().filter(|p| !which.contains(p)));
            }
        }
    }
    remove.sort_unstable();
    remove.dedup();
    if remove.len() >= total {
        return Err("that would remove every page".into());
    }
    if !remove.is_empty() {
        doc.delete_pages(&remove);
        doc.prune_objects();
    }
    let left = doc.get_pages().len();
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|e| format!("writing the PDF: {e}"))?;
    Ok((out, left))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use pdf_extract::{Dictionary, Stream};

    /// A small PDF with one line of text on each of `n` pages.
    pub(crate) fn sample(n: usize) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let mut font = Dictionary::new();
        font.set("Type", Object::Name(b"Font".to_vec()));
        font.set("Subtype", Object::Name(b"Type1".to_vec()));
        font.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
        let font_id = doc.add_object(font);
        let mut kids = Vec::new();
        for i in 1..=n {
            let content = format!("BT /F1 24 Tf 72 720 Td (Page {i} text) Tj ET");
            let stream_id = doc.add_object(Stream::new(Dictionary::new(), content.into_bytes()));
            let mut fonts = Dictionary::new();
            fonts.set("F1", Object::Reference(font_id));
            let mut resources = Dictionary::new();
            resources.set("Font", Object::Dictionary(fonts));
            let mut page = Dictionary::new();
            page.set("Type", Object::Name(b"Page".to_vec()));
            page.set("Parent", Object::Reference(pages_id));
            page.set("Contents", Object::Reference(stream_id));
            page.set("Resources", Object::Dictionary(resources));
            page.set(
                "MediaBox",
                Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()]),
            );
            kids.push(Object::Reference(doc.add_object(page)));
        }
        let mut pages = Dictionary::new();
        pages.set("Type", Object::Name(b"Pages".to_vec()));
        pages.set("Count", Object::Integer(n as i64));
        pages.set("Kids", Object::Array(kids));
        doc.objects.insert(pages_id, Object::Dictionary(pages));
        let mut catalog = Dictionary::new();
        catalog.set("Type", Object::Name(b"Catalog".to_vec()));
        catalog.set("Pages", Object::Reference(pages_id));
        let catalog_id = doc.add_object(catalog);
        doc.trailer.set("Root", Object::Reference(catalog_id));
        let mut info = Dictionary::new();
        info.set("Title", Object::string_literal("Sample"));
        let info_id = doc.add_object(info);
        doc.trailer.set("Info", Object::Reference(info_id));
        let mut out = Vec::new();
        doc.save_to(&mut out).expect("save");
        out
    }

    #[test]
    fn pages_are_counted_read_and_edited() {
        let pdf = sample(3);
        let i = info(&pdf).expect("info");
        assert_eq!((i.pages, i.title.as_deref()), (3, Some("Sample")));
        let texts = page_texts(&pdf).expect("text");
        assert_eq!(texts.len(), 3);
        assert!(texts[1].contains("Page 2"), "{texts:?}");

        let (out, left) = edit(
            &pdf,
            &[
                PdfOp::Rotate {
                    pages: vec![1],
                    degrees: 90,
                },
                PdfOp::DeletePages { pages: vec![2] },
            ],
        )
        .expect("edit");
        assert_eq!(left, 2);
        let texts = page_texts(&out).expect("text");
        assert!(texts[1].contains("Page 3"), "{texts:?}");
        let doc = load(&out).expect("load");
        let first = doc.get_pages()[&1];
        let rot = doc
            .get_dictionary(first)
            .expect("page")
            .get(b"Rotate")
            .expect("rotate")
            .as_i64()
            .expect("int");
        assert_eq!(rot, 90);

        let (only, left) = edit(&pdf, &[PdfOp::KeepPages { pages: vec![3] }]).expect("keep");
        assert_eq!(left, 1);
        assert!(page_texts(&only).expect("text")[0].contains("Page 3"));
        assert!(
            edit(&pdf, &[PdfOp::DeletePages { pages: vec![4] }])
                .expect_err("range")
                .contains("1-3")
        );
        assert!(
            edit(&pdf, &[PdfOp::KeepPages { pages: vec![] }]).is_err(),
            "nothing left"
        );
        assert!(
            edit(
                &pdf,
                &[PdfOp::Rotate {
                    pages: vec![],
                    degrees: 45
                }]
            )
            .is_err()
        );
        assert!(info(b"%PDF-1.4 garbage").is_err());
    }
}
