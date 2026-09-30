//! Office Open XML (docx / pptx / xlsx and their macro / template variants) without Office:
//!
//! * [`OoxmlConverter`] turns the text of a document into Markdown (headings, lists of slides,
//!   tables of cells) — for attachments and the knowledge base;
//! * [`style_facts`] reads what makes a file a *template* — page, theme fonts and colours, the
//!   paragraph styles in use, heading outline, slide layouts, sheet headers and number formats —
//!   for "extract a template from this document" (2026-09-26).
//!
//! Pure Rust (zip + roxmltree), read-only, bounded: parts over [`MAX_PART`] are refused, output
//! is capped, so a hostile or huge file cannot exhaust memory.

use std::collections::HashMap;
use std::io::Read;

use roxmltree::{Document, Node};

use super::{ConvertedDoc, Converter, SourceHint};
use crate::error::KbError;

/// Largest XML part read (uncompressed).
const MAX_PART: u64 = 64 * 1024 * 1024;
/// Markdown produced is cut after this many characters.
const MAX_MARKDOWN: usize = 400_000;
/// Rows / columns of a sheet rendered as a table.
const MAX_ROWS: usize = 200;
const MAX_COLS: usize = 30;

const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const S: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

/// The document family of an OOXML file, from its extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Word,
    PowerPoint,
    Excel,
}

impl Family {
    /// Family for a lowercase extension without the dot.
    pub fn of_ext(ext: &str) -> Option<Family> {
        match ext {
            "docx" | "docm" | "dotx" | "dotm" => Some(Family::Word),
            "pptx" | "pptm" | "potx" | "potm" | "ppsx" => Some(Family::PowerPoint),
            "xlsx" | "xlsm" | "xltx" | "xltm" => Some(Family::Excel),
            _ => None,
        }
    }
}

struct Package {
    zip: zip::ZipArchive<std::io::Cursor<Vec<u8>>>,
}

impl Package {
    fn open(bytes: &[u8]) -> Result<Package, KbError> {
        let zip = zip::ZipArchive::new(std::io::Cursor::new(bytes.to_vec()))
            .map_err(|e| KbError::Convert(format!("not an Office Open XML file: {e}")))?;
        Ok(Package { zip })
    }

    fn part(&mut self, name: &str) -> Option<String> {
        let f = self.zip.by_name(name).ok()?;
        if f.size() > MAX_PART {
            return None;
        }
        let mut s = String::new();
        f.take(MAX_PART).read_to_string(&mut s).ok()?;
        Some(s)
    }

    fn names(&self) -> Vec<String> {
        self.zip.file_names().map(str::to_owned).collect()
    }

    /// Relationship id → target (resolved against `base_dir`) of a `.rels` part.
    fn rels(&mut self, rels_part: &str, base_dir: &str) -> HashMap<String, String> {
        let mut out = HashMap::new();
        let Some(xml) = self.part(rels_part) else {
            return out;
        };
        let Ok(doc) = Document::parse(&xml) else {
            return out;
        };
        for r in doc
            .descendants()
            .filter(|n| n.has_tag_name((REL, "Relationship")))
        {
            if let (Some(id), Some(target)) = (r.attribute("Id"), r.attribute("Target")) {
                out.insert(id.to_owned(), resolve(base_dir, target));
            }
        }
        out
    }
}

/// `ppt/slides` + `../slideLayouts/x.xml` → `ppt/slideLayouts/x.xml`.
fn resolve(base_dir: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_owned();
    }
    let mut parts: Vec<&str> = base_dir.split('/').filter(|p| !p.is_empty()).collect();
    for seg in target.split('/') {
        match seg {
            ".." => {
                parts.pop();
            }
            "." | "" => {}
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn attr<'a>(n: Node<'a, '_>, ns: &str, name: &str) -> Option<&'a str> {
    n.attribute((ns, name))
}

fn child<'a, 'i>(n: Node<'a, 'i>, ns: &str, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.has_tag_name((ns, name)))
}

fn cap(mut s: String) -> String {
    if s.chars().count() > MAX_MARKDOWN {
        s = s.chars().take(MAX_MARKDOWN).collect();
        s.push_str("\n\n…(truncated)");
    }
    s
}

// ── text → Markdown ────────────────────────────────────────────────────────────────────────

/// Built-in converter for docx / pptx / xlsx (and macro / template variants).
pub struct OoxmlConverter;

impl Converter for OoxmlConverter {
    fn name(&self) -> &'static str {
        "ooxml"
    }

    fn accepts(&self, _mime: &str, ext: &str) -> bool {
        Family::of_ext(ext).is_some()
    }

    fn convert(&self, bytes: &[u8], hint: &SourceHint) -> Result<ConvertedDoc, KbError> {
        let ext = hint
            .file_name
            .as_deref()
            .and_then(|n| std::path::Path::new(n).extension())
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let family = Family::of_ext(&ext)
            .ok_or_else(|| KbError::Unsupported(format!("not an Office file: .{ext}")))?;
        let mut pkg = Package::open(bytes)?;
        let (title, markdown) = match family {
            Family::Word => word_markdown(&mut pkg)?,
            Family::PowerPoint => ppt_markdown(&mut pkg)?,
            Family::Excel => excel_markdown(&mut pkg)?,
        };
        let title = if title.is_empty() {
            hint.file_name.clone().unwrap_or_default()
        } else {
            title
        };
        Ok(ConvertedDoc {
            title,
            markdown: cap(markdown),
            attachments: Vec::new(),
        })
    }
}

/// styleId → heading level (1..=9) from styles.xml ("heading 1", "Title" → 1, built-in ids).
fn word_heading_levels(pkg: &mut Package) -> HashMap<String, u8> {
    let mut out = HashMap::new();
    let Some(xml) = pkg.part("word/styles.xml") else {
        return out;
    };
    let Ok(doc) = Document::parse(&xml) else {
        return out;
    };
    for st in doc.descendants().filter(|n| n.has_tag_name((W, "style"))) {
        let Some(id) = attr(st, W, "styleId") else {
            continue;
        };
        let name = child(st, W, "name")
            .and_then(|n| attr(n, W, "val"))
            .unwrap_or("")
            .to_lowercase();
        let outline = child(st, W, "pPr")
            .and_then(|p| child(p, W, "outlineLvl"))
            .and_then(|o| attr(o, W, "val"))
            .and_then(|v| v.parse::<u8>().ok());
        let level = if name == "title" {
            Some(1)
        } else if let Some(n) = name.strip_prefix("heading ") {
            n.trim().parse::<u8>().ok()
        } else {
            outline.map(|o| o + 1)
        };
        if let Some(l) = level.filter(|l| (1..=9).contains(l)) {
            out.insert(id.to_owned(), l);
        }
    }
    out
}

fn run_text(n: Node<'_, '_>) -> String {
    let mut s = String::new();
    for d in n.descendants() {
        if d.has_tag_name((W, "t")) {
            s.push_str(d.text().unwrap_or(""));
        } else if d.has_tag_name((W, "tab")) {
            s.push('\t');
        } else if d.has_tag_name((W, "br")) || d.has_tag_name((W, "cr")) {
            s.push(' ');
        }
    }
    s
}

fn word_markdown(pkg: &mut Package) -> Result<(String, String), KbError> {
    let levels = word_heading_levels(pkg);
    let xml = pkg
        .part("word/document.xml")
        .ok_or_else(|| KbError::Convert("word/document.xml missing".into()))?;
    let doc = Document::parse(&xml).map_err(|e| KbError::Convert(e.to_string()))?;
    let body = doc
        .descendants()
        .find(|n| n.has_tag_name((W, "body")))
        .ok_or_else(|| KbError::Convert("document body missing".into()))?;
    let mut md = String::new();
    let mut title = String::new();
    for block in body.children().filter(Node::is_element) {
        if block.has_tag_name((W, "p")) {
            let text = run_text(block).trim().to_owned();
            if text.is_empty() {
                continue;
            }
            let style = child(block, W, "pPr")
                .and_then(|p| child(p, W, "pStyle"))
                .and_then(|s| attr(s, W, "val"));
            let level = style.and_then(|s| levels.get(s).copied());
            let listed = child(block, W, "pPr")
                .and_then(|p| child(p, W, "numPr"))
                .is_some();
            match level {
                Some(l) => {
                    if title.is_empty() {
                        title.clone_from(&text);
                    }
                    md.push_str(&"#".repeat(usize::from(l.min(6))));
                    md.push(' ');
                    md.push_str(&text);
                }
                None if listed => {
                    md.push_str("- ");
                    md.push_str(&text);
                }
                None => md.push_str(&text),
            }
            md.push_str("\n\n");
        } else if block.has_tag_name((W, "tbl")) {
            let rows: Vec<Vec<String>> = block
                .children()
                .filter(|r| r.has_tag_name((W, "tr")))
                .map(|r| {
                    r.children()
                        .filter(|c| c.has_tag_name((W, "tc")))
                        .map(|c| run_text(c).trim().replace('|', "\\|").replace('\n', " "))
                        .collect()
                })
                .collect();
            md.push_str(&markdown_table(&rows));
            md.push('\n');
        }
    }
    Ok((title, md))
}

fn markdown_table(rows: &[Vec<String>]) -> String {
    let width = rows.iter().map(Vec::len).max().unwrap_or(0).min(MAX_COLS);
    if width == 0 {
        return String::new();
    }
    let mut s = String::new();
    for (i, row) in rows.iter().take(MAX_ROWS).enumerate() {
        s.push('|');
        for c in 0..width {
            s.push(' ');
            s.push_str(row.get(c).map_or("", String::as_str));
            s.push_str(" |");
        }
        s.push('\n');
        if i == 0 {
            s.push('|');
            s.push_str(&" --- |".repeat(width));
            s.push('\n');
        }
    }
    if rows.len() > MAX_ROWS {
        s.push_str(&format!("\n…({} more rows)\n", rows.len() - MAX_ROWS));
    }
    s
}

/// Slide part names in presentation order.
fn slide_parts(pkg: &mut Package) -> Vec<String> {
    let rels = pkg.rels("ppt/_rels/presentation.xml.rels", "ppt");
    let Some(xml) = pkg.part("ppt/presentation.xml") else {
        return Vec::new();
    };
    let Ok(doc) = Document::parse(&xml) else {
        return Vec::new();
    };
    doc.descendants()
        .filter(|n| n.has_tag_name((P, "sldId")))
        .filter_map(|n| attr(n, R, "id").and_then(|id| rels.get(id).cloned()))
        .collect()
}

fn ppt_markdown(pkg: &mut Package) -> Result<(String, String), KbError> {
    let mut md = String::new();
    let mut deck_title = String::new();
    for (i, part) in slide_parts(pkg).iter().enumerate() {
        let Some(xml) = pkg.part(part) else { continue };
        let Ok(doc) = Document::parse(&xml) else { continue };
        let mut title = String::new();
        let mut body = Vec::new();
        for sp in doc.descendants().filter(|n| n.has_tag_name((P, "sp"))) {
            let is_title = sp
                .descendants()
                .find(|n| n.has_tag_name((P, "ph")))
                .and_then(|ph| ph.attribute("type"))
                .is_some_and(|t| t == "title" || t == "ctrTitle");
            let paras: Vec<String> = sp
                .descendants()
                .filter(|n| n.has_tag_name((A, "p")))
                .map(|p| {
                    p.descendants()
                        .filter(|t| t.has_tag_name((A, "t")))
                        .filter_map(|t| t.text())
                        .collect::<String>()
                })
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .collect();
            if is_title && title.is_empty() {
                title = paras.join(" ");
            } else {
                body.extend(paras);
            }
        }
        if deck_title.is_empty() && !title.is_empty() {
            deck_title.clone_from(&title);
        }
        md.push_str(&format!(
            "## Slide {}{}\n\n",
            i + 1,
            if title.is_empty() {
                String::new()
            } else {
                format!(": {title}")
            }
        ));
        for b in body {
            md.push_str("- ");
            md.push_str(&b);
            md.push('\n');
        }
        md.push('\n');
    }
    Ok((deck_title, md))
}

fn shared_strings(pkg: &mut Package) -> Vec<String> {
    let Some(xml) = pkg.part("xl/sharedStrings.xml") else {
        return Vec::new();
    };
    let Ok(doc) = Document::parse(&xml) else {
        return Vec::new();
    };
    doc.descendants()
        .filter(|n| n.has_tag_name((S, "si")))
        .map(|si| {
            si.descendants()
                .filter(|t| t.has_tag_name((S, "t")))
                .filter_map(|t| t.text())
                .collect()
        })
        .collect()
}

/// (sheet name, part name) in workbook order.
fn sheet_parts(pkg: &mut Package) -> Vec<(String, String)> {
    let rels = pkg.rels("xl/_rels/workbook.xml.rels", "xl");
    let Some(xml) = pkg.part("xl/workbook.xml") else {
        return Vec::new();
    };
    let Ok(doc) = Document::parse(&xml) else {
        return Vec::new();
    };
    doc.descendants()
        .filter(|n| n.has_tag_name((S, "sheet")))
        .filter_map(|n| {
            let name = n.attribute("name")?.to_owned();
            let part = rels.get(attr(n, R, "id")?)?.clone();
            Some((name, part))
        })
        .collect()
}

/// Column index (0-based) of a cell reference like "BC12".
fn col_of(r: &str) -> usize {
    r.chars()
        .take_while(char::is_ascii_alphabetic)
        .fold(0usize, |acc, c| {
            // Saturating: a hostile cell reference of 30 letters must not overflow.
            acc.saturating_mul(26).saturating_add(c.to_ascii_uppercase() as usize - 'A' as usize + 1)
        })
        .saturating_sub(1)
}

fn sheet_rows(pkg: &mut Package, part: &str, strings: &[String]) -> Vec<Vec<String>> {
    let Some(xml) = pkg.part(part) else {
        return Vec::new();
    };
    let Ok(doc) = Document::parse(&xml) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for row in doc
        .descendants()
        .filter(|n| n.has_tag_name((S, "row")))
        .take(MAX_ROWS + 1)
    {
        let mut cells: Vec<String> = Vec::new();
        for c in row.children().filter(|c| c.has_tag_name((S, "c"))) {
            let col = c.attribute("r").map_or(cells.len(), col_of);
            if col >= MAX_COLS {
                continue;
            }
            let t = c.attribute("t").unwrap_or("");
            let v = child(c, S, "v").and_then(|v| v.text()).unwrap_or("");
            let formula = child(c, S, "f").and_then(|f| f.text());
            let text = match t {
                "s" => v
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| strings.get(i).cloned())
                    .unwrap_or_default(),
                "inlineStr" => c
                    .descendants()
                    .filter(|n| n.has_tag_name((S, "t")))
                    .filter_map(|n| n.text())
                    .collect(),
                _ => match formula {
                    Some(f) if v.is_empty() => format!("={f}"),
                    _ => v.to_owned(),
                },
            };
            if cells.len() <= col {
                cells.resize(col + 1, String::new());
            }
            cells[col] = text.replace('|', "\\|").replace('\n', " ");
        }
        rows.push(cells);
    }
    rows
}

fn excel_markdown(pkg: &mut Package) -> Result<(String, String), KbError> {
    let strings = shared_strings(pkg);
    let mut md = String::new();
    for (name, part) in sheet_parts(pkg) {
        let rows = sheet_rows(pkg, &part, &strings);
        md.push_str(&format!("## {name}\n\n"));
        md.push_str(&markdown_table(&rows));
        md.push('\n');
    }
    Ok((String::new(), md))
}

// ── template facts ─────────────────────────────────────────────────────────────────────────

/// One paragraph / character style as it is defined (inherited values are not resolved).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StyleFact {
    pub name: String,
    pub font: Option<String>,
    pub size_pt: Option<f32>,
    pub bold: bool,
    pub color: Option<String>,
    pub align: Option<String>,
    pub space_before_pt: Option<f32>,
    pub space_after_pt: Option<f32>,
    pub line_spacing: Option<String>,
    /// How many paragraphs of the document use it.
    pub used: usize,
}

/// A sheet's shape: name, header row, used size, number formats seen.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SheetFact {
    pub name: String,
    pub header: Vec<String>,
    pub rows: usize,
    pub formulas: usize,
}

/// What makes a file a template.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StyleFacts {
    pub family: Family,
    /// Page / slide size and margins, in centimetres.
    pub page: Option<String>,
    /// Theme fonts: (role, typeface), e.g. ("major latin", "Calibri Light").
    pub theme_fonts: Vec<(String, String)>,
    /// Theme colours: (slot, #hex).
    pub theme_colors: Vec<(String, String)>,
    /// Styles used by the document, most used first (Word).
    pub styles: Vec<StyleFact>,
    /// Heading outline: (level, text) (Word) or slide titles (PowerPoint).
    pub outline: Vec<(u8, String)>,
    /// Slide layouts in use (PowerPoint): (layout name, slides using it).
    pub layouts: Vec<(String, usize)>,
    /// Sheets (Excel).
    pub sheets: Vec<SheetFact>,
    /// Number formats defined (Excel).
    pub number_formats: Vec<String>,
    /// Paragraph / slide / sheet counts, for a sense of length.
    pub size: String,
}

/// Read the template facts of an OOXML file.
pub fn style_facts(bytes: &[u8], family: Family) -> Result<StyleFacts, KbError> {
    let mut pkg = Package::open(bytes)?;
    let mut f = StyleFacts {
        family,
        page: None,
        theme_fonts: Vec::new(),
        theme_colors: Vec::new(),
        styles: Vec::new(),
        outline: Vec::new(),
        layouts: Vec::new(),
        sheets: Vec::new(),
        number_formats: Vec::new(),
        size: String::new(),
    };
    let theme = pkg
        .names()
        .into_iter()
        .find(|n| n.contains("theme/theme") && n.ends_with(".xml"));
    if let Some(theme) = theme {
        theme_facts(&mut pkg, &theme, &mut f);
    }
    match family {
        Family::Word => word_facts(&mut pkg, &mut f)?,
        Family::PowerPoint => ppt_facts(&mut pkg, &mut f),
        Family::Excel => excel_facts(&mut pkg, &mut f),
    }
    Ok(f)
}

fn theme_facts(pkg: &mut Package, part: &str, f: &mut StyleFacts) {
    let Some(xml) = pkg.part(part) else { return };
    let Ok(doc) = Document::parse(&xml) else { return };
    if let Some(scheme) = doc.descendants().find(|n| n.has_tag_name((A, "clrScheme"))) {
        for slot in scheme.children().filter(Node::is_element) {
            let hex = slot.descendants().find_map(|n| {
                if n.has_tag_name((A, "srgbClr")) {
                    n.attribute("val")
                } else if n.has_tag_name((A, "sysClr")) {
                    n.attribute("lastClr")
                } else {
                    None
                }
            });
            if let Some(hex) = hex {
                f.theme_colors
                    .push((slot.tag_name().name().to_owned(), format!("#{hex}")));
            }
        }
    }
    for (role, tag) in [("major", "majorFont"), ("minor", "minorFont")] {
        if let Some(font) = doc.descendants().find(|n| n.has_tag_name((A, tag))) {
            for (script, t) in [("latin", "latin"), ("east asian", "ea")] {
                if let Some(face) = child(font, A, t)
                    .and_then(|n| n.attribute("typeface"))
                    .filter(|s| !s.is_empty())
                {
                    f.theme_fonts.push((format!("{role} {script}"), face.to_owned()));
                }
            }
            // The Chinese face lives in <a:font script="Hans" typeface="…"/> when `ea` is empty.
            if let Some(face) = font
                .children()
                .find(|n| n.has_tag_name((A, "font")) && n.attribute("script") == Some("Hans"))
                .and_then(|n| n.attribute("typeface"))
            {
                f.theme_fonts.push((format!("{role} Hans"), face.to_owned()));
            }
        }
    }
}

fn twips_cm(v: &str) -> Option<f32> {
    #[allow(clippy::cast_precision_loss)]
    v.parse::<i64>()
        .ok()
        .map(|t| (t as f32 / 1440.0 * 2.54 * 10.0).round() / 10.0)
}

fn half_points(v: &str) -> Option<f32> {
    v.parse::<f32>().ok().map(|h| h / 2.0)
}

fn word_style_fact(st: Node<'_, '_>) -> StyleFact {
    let name = child(st, W, "name")
        .and_then(|n| attr(n, W, "val"))
        .unwrap_or("")
        .to_owned();
    let rpr = child(st, W, "rPr");
    let ppr = child(st, W, "pPr");
    let font = rpr.and_then(|r| child(r, W, "rFonts")).and_then(|f| {
        attr(f, W, "eastAsia")
            .or_else(|| attr(f, W, "ascii"))
            .or_else(|| attr(f, W, "hAnsi"))
            .map(str::to_owned)
    });
    let size_pt = rpr
        .and_then(|r| child(r, W, "sz"))
        .and_then(|s| attr(s, W, "val"))
        .and_then(half_points);
    let bold = rpr
        .and_then(|r| child(r, W, "b"))
        .is_some_and(|b| attr(b, W, "val").is_none_or(|v| v != "0" && v != "false"));
    let color = rpr
        .and_then(|r| child(r, W, "color"))
        .and_then(|c| attr(c, W, "val"))
        .filter(|v| *v != "auto")
        .map(|v| format!("#{v}"));
    let align = ppr
        .and_then(|p| child(p, W, "jc"))
        .and_then(|j| attr(j, W, "val"))
        .map(str::to_owned);
    let spacing = ppr.and_then(|p| child(p, W, "spacing"));
    let twentieths = |v: &str| v.parse::<f32>().ok().map(|t| t / 20.0);
    let space_before_pt = spacing.and_then(|s| attr(s, W, "before")).and_then(twentieths);
    let space_after_pt = spacing.and_then(|s| attr(s, W, "after")).and_then(twentieths);
    let line_spacing = spacing.and_then(|s| {
        let line = attr(s, W, "line")?.parse::<f32>().ok()?;
        Some(match attr(s, W, "lineRule").unwrap_or("auto") {
            "auto" => format!("{:.2} lines", line / 240.0),
            rule => format!("{:.1} pt ({rule})", line / 20.0),
        })
    });
    StyleFact {
        name,
        font,
        size_pt,
        bold,
        color,
        align,
        space_before_pt,
        space_after_pt,
        line_spacing,
        used: 0,
    }
}

fn word_facts(pkg: &mut Package, f: &mut StyleFacts) -> Result<(), KbError> {
    let levels = word_heading_levels(pkg);
    let mut defs: HashMap<String, StyleFact> = HashMap::new();
    let mut default_para: Option<String> = None;
    if let Some(xml) = pkg.part("word/styles.xml") {
        if let Ok(doc) = Document::parse(&xml) {
            for st in doc.descendants().filter(|n| n.has_tag_name((W, "style"))) {
                if let Some(id) = attr(st, W, "styleId") {
                    if attr(st, W, "type") == Some("paragraph") && attr(st, W, "default") == Some("1") {
                        default_para = Some(id.to_owned());
                    }
                    defs.insert(id.to_owned(), word_style_fact(st));
                }
            }
        }
    }
    let xml = pkg
        .part("word/document.xml")
        .ok_or_else(|| KbError::Convert("word/document.xml missing".into()))?;
    let doc = Document::parse(&xml).map_err(|e| KbError::Convert(e.to_string()))?;
    let mut used: HashMap<String, usize> = HashMap::new();
    let mut paragraphs = 0usize;
    let mut tables = 0usize;
    for p in doc.descendants().filter(|n| n.has_tag_name((W, "p"))) {
        paragraphs += 1;
        let style = child(p, W, "pPr")
            .and_then(|pp| child(pp, W, "pStyle"))
            .and_then(|s| attr(s, W, "val"))
            .map(str::to_owned)
            .or_else(|| default_para.clone())
            .unwrap_or_else(|| "Normal".into());
        *used.entry(style.clone()).or_default() += 1;
        if let Some(l) = levels.get(&style) {
            let text = run_text(p).trim().to_owned();
            if !text.is_empty() && f.outline.len() < 80 {
                f.outline.push((*l, text.chars().take(80).collect()));
            }
        }
    }
    tables += doc.descendants().filter(|n| n.has_tag_name((W, "tbl"))).count();
    let mut styles: Vec<StyleFact> = used
        .into_iter()
        .map(|(id, n)| {
            let mut s = defs.get(&id).cloned().unwrap_or_else(|| StyleFact {
                name: id.clone(),
                ..StyleFact::default()
            });
            if s.name.is_empty() {
                s.name = id;
            }
            s.used = n;
            s
        })
        .collect();
    styles.sort_by(|a, b| b.used.cmp(&a.used).then_with(|| a.name.cmp(&b.name)));
    styles.truncate(24);
    f.styles = styles;
    // Page: the last section properties of the body.
    if let Some(sect) = doc.descendants().rfind(|n| n.has_tag_name((W, "sectPr"))) {
        let size = child(sect, W, "pgSz");
        let mar = child(sect, W, "pgMar");
        let w = size.and_then(|s| attr(s, W, "w")).and_then(twips_cm);
        let h = size.and_then(|s| attr(s, W, "h")).and_then(twips_cm);
        let m = |k: &str| mar.and_then(|m| attr(m, W, k)).and_then(twips_cm);
        if let (Some(w), Some(h)) = (w, h) {
            f.page = Some(format!(
                "{w} × {h} cm; margins top {} / bottom {} / left {} / right {} cm",
                m("top").unwrap_or(0.0),
                m("bottom").unwrap_or(0.0),
                m("left").unwrap_or(0.0),
                m("right").unwrap_or(0.0)
            ));
        }
    }
    f.size = format!(
        "{paragraphs} paragraphs, {tables} tables, {} headings",
        f.outline.len()
    );
    Ok(())
}

fn ppt_facts(pkg: &mut Package, f: &mut StyleFacts) {
    if let Some(xml) = pkg.part("ppt/presentation.xml") {
        if let Ok(doc) = Document::parse(&xml) {
            if let Some(sz) = doc.descendants().find(|n| n.has_tag_name((P, "sldSz"))) {
                let emu_cm = |v: Option<&str>| {
                    v.and_then(|v| v.parse::<f64>().ok())
                        .map(|e| (e / 360_000.0 * 10.0).round() / 10.0)
                };
                if let (Some(w), Some(h)) = (emu_cm(sz.attribute("cx")), emu_cm(sz.attribute("cy"))) {
                    let ratio = if (w / h - 16.0 / 9.0).abs() < 0.05 {
                        " (16:9)"
                    } else if (w / h - 4.0 / 3.0).abs() < 0.05 {
                        " (4:3)"
                    } else {
                        ""
                    };
                    f.page = Some(format!("slides {w} × {h} cm{ratio}"));
                }
            }
        }
    }
    let slides = slide_parts(pkg);
    let mut layout_use: HashMap<String, usize> = HashMap::new();
    for (i, part) in slides.iter().enumerate() {
        let dir = part.rsplit_once('/').map_or("", |(d, _)| d).to_owned();
        let file = part.rsplit_once('/').map_or(part.as_str(), |(_, f)| f).to_owned();
        let rels = pkg.rels(&format!("{dir}/_rels/{file}.rels"), &dir);
        if let Some(layout) = rels.values().find(|t| t.contains("slideLayouts/")) {
            let name = pkg
                .part(layout)
                .and_then(|x| {
                    Document::parse(&x).ok().and_then(|d| {
                        d.descendants()
                            .find(|n| n.has_tag_name((P, "cSld")))
                            .and_then(|c| c.attribute("name"))
                            .map(str::to_owned)
                    })
                })
                .unwrap_or_else(|| layout.clone());
            *layout_use.entry(name).or_default() += 1;
        }
        if let Some(xml) = pkg.part(part) {
            if let Ok(doc) = Document::parse(&xml) {
                let title = doc
                    .descendants()
                    .filter(|n| n.has_tag_name((P, "sp")))
                    .find(|sp| {
                        sp.descendants()
                            .find(|n| n.has_tag_name((P, "ph")))
                            .and_then(|ph| ph.attribute("type"))
                            .is_some_and(|t| t == "title" || t == "ctrTitle")
                    })
                    .map(|sp| {
                        sp.descendants()
                            .filter(|t| t.has_tag_name((A, "t")))
                            .filter_map(|t| t.text())
                            .collect::<String>()
                    })
                    .unwrap_or_default();
                if !title.trim().is_empty() {
                    f.outline.push((1, format!("{}. {}", i + 1, title.trim())));
                }
            }
        }
    }
    let mut layouts: Vec<(String, usize)> = layout_use.into_iter().collect();
    layouts.sort_by_key(|l| std::cmp::Reverse(l.1));
    f.layouts = layouts;
    f.size = format!("{} slides", slides.len());
}

fn excel_facts(pkg: &mut Package, f: &mut StyleFacts) {
    let strings = shared_strings(pkg);
    for (name, part) in sheet_parts(pkg) {
        let rows = sheet_rows(pkg, &part, &strings);
        let formulas = pkg
            .part(&part)
            .map(|x| x.matches("<f>").count() + x.matches("<f ").count())
            .unwrap_or(0);
        f.sheets.push(SheetFact {
            name,
            header: rows
                .first()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|h| !h.is_empty())
                .take(MAX_COLS)
                .collect(),
            rows: rows.len(),
            formulas,
        });
    }
    if let Some(xml) = pkg.part("xl/styles.xml") {
        if let Ok(doc) = Document::parse(&xml) {
            f.number_formats = doc
                .descendants()
                .filter(|n| n.has_tag_name((S, "numFmt")))
                .filter_map(|n| n.attribute("formatCode").map(str::to_owned))
                .take(20)
                .collect();
        }
    }
    f.size = format!("{} sheets", f.sheets.len());
}

impl StyleFacts {
    /// The facts as Markdown, for the template description and for the model.
    pub fn to_markdown(&self) -> String {
        let mut s = String::new();
        if let Some(p) = &self.page {
            s.push_str(&format!("- Page: {p}\n"));
        }
        s.push_str(&format!("- Size: {}\n", self.size));
        if !self.theme_fonts.is_empty() {
            let fonts: Vec<String> = self
                .theme_fonts
                .iter()
                .map(|(r, f)| format!("{r}: {f}"))
                .collect();
            s.push_str(&format!("- Theme fonts: {}\n", fonts.join("; ")));
        }
        if !self.theme_colors.is_empty() {
            let colors: Vec<String> = self
                .theme_colors
                .iter()
                .map(|(k, v)| format!("{k} {v}"))
                .collect();
            s.push_str(&format!("- Theme colours: {}\n", colors.join(", ")));
        }
        if !self.styles.is_empty() {
            s.push_str("\n### Styles in use\n\n| Style | Font | Size | Bold | Colour | Align | Before/After | Line | Used |\n| --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
            for st in &self.styles {
                let o = |v: &Option<f32>| v.map_or(String::new(), |x| format!("{x}"));
                s.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} | {}/{} | {} | {} |\n",
                    st.name,
                    st.font.clone().unwrap_or_default(),
                    o(&st.size_pt),
                    if st.bold { "yes" } else { "" },
                    st.color.clone().unwrap_or_default(),
                    st.align.clone().unwrap_or_default(),
                    o(&st.space_before_pt),
                    o(&st.space_after_pt),
                    st.line_spacing.clone().unwrap_or_default(),
                    st.used
                ));
            }
        }
        if !self.layouts.is_empty() {
            let l: Vec<String> = self.layouts.iter().map(|(n, c)| format!("{n} ×{c}")).collect();
            s.push_str(&format!("\n- Slide layouts: {}\n", l.join(", ")));
        }
        if !self.sheets.is_empty() {
            s.push_str("\n### Sheets\n\n");
            for sh in &self.sheets {
                s.push_str(&format!(
                    "- **{}**: {} rows, {} formulas; columns: {}\n",
                    sh.name,
                    sh.rows,
                    sh.formulas,
                    sh.header.join(" | ")
                ));
            }
        }
        if !self.number_formats.is_empty() {
            s.push_str(&format!(
                "- Number formats: {}\n",
                self.number_formats.join("  ·  ")
            ));
        }
        if !self.outline.is_empty() {
            s.push_str("\n### Outline\n\n");
            for (l, t) in &self.outline {
                s.push_str(&format!(
                    "{}- {t}\n",
                    "  ".repeat(usize::from(l.saturating_sub(1)))
                ));
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn package(parts: &[(&str, &str)]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            for (name, body) in parts {
                z.start_file(*name, opts).expect("start");
                z.write_all(body.as_bytes()).expect("write");
            }
            z.finish().expect("finish");
        }
        buf.into_inner()
    }

    const STYLES: &str = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:rPr><w:rFonts w:eastAsia="宋体"/><w:sz w:val="24"/></w:rPr><w:pPr><w:spacing w:line="360" w:lineRule="auto"/></w:pPr></w:style>
<w:style w:type="paragraph" w:styleId="1"><w:name w:val="heading 1"/><w:rPr><w:b/><w:sz w:val="32"/></w:rPr><w:pPr><w:jc w:val="center"/></w:pPr></w:style>
</w:styles>"#;

    const DOC: &str = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:pPr><w:pStyle w:val="1"/></w:pPr><w:r><w:t>第一章 绪论</w:t></w:r></w:p>
<w:p><w:r><w:t>正文一段。</w:t></w:r></w:p>
<w:tbl><w:tr><w:tc><w:p><w:r><w:t>季度</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>完成率</w:t></w:r></w:p></w:tc></w:tr>
<w:tr><w:tc><w:p><w:r><w:t>Q1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>90%</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:bottom="1440" w:left="1800" w:right="1800"/></w:sectPr>
</w:body></w:document>"#;

    #[test]
    fn a_docx_becomes_markdown_with_headings_and_tables() {
        let bytes = package(&[("word/document.xml", DOC), ("word/styles.xml", STYLES)]);
        let hint = SourceHint {
            file_name: Some("论文.docx".into()),
            ..SourceHint::default()
        };
        let out = OoxmlConverter.convert(&bytes, &hint).expect("convert");
        assert_eq!(out.title, "第一章 绪论");
        assert!(
            out.markdown.starts_with("# 第一章 绪论\n\n正文一段。"),
            "{}",
            out.markdown
        );
        assert!(
            out.markdown
                .contains("| 季度 | 完成率 |\n| --- | --- |\n| Q1 | 90% |"),
            "{}",
            out.markdown
        );
    }

    #[test]
    fn word_template_facts_cover_page_styles_and_outline() {
        let bytes = package(&[("word/document.xml", DOC), ("word/styles.xml", STYLES)]);
        let f = style_facts(&bytes, Family::Word).expect("facts");
        assert_eq!(
            f.page.as_deref(),
            Some("21 × 29.7 cm; margins top 2.5 / bottom 2.5 / left 3.2 / right 3.2 cm")
        );
        assert_eq!(f.outline, vec![(1, "第一章 绪论".to_owned())]);
        let h1 = f
            .styles
            .iter()
            .find(|s| s.name == "heading 1")
            .expect("heading style");
        assert!(h1.bold);
        assert_eq!(h1.size_pt, Some(16.0));
        assert_eq!(h1.align.as_deref(), Some("center"));
        let normal = f.styles.iter().find(|s| s.name == "Normal").expect("normal");
        assert_eq!(normal.font.as_deref(), Some("宋体"));
        assert_eq!(normal.line_spacing.as_deref(), Some("1.50 lines"));
        assert!(f.to_markdown().contains("| heading 1 |"));
    }

    #[test]
    fn a_pptx_lists_slides_in_order() {
        let pres = r#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="257" r:id="rId3"/><p:sldId id="256" r:id="rId2"/></p:sldIdLst><p:sldSz cx="12192000" cy="6858000"/></p:presentation>"#;
        let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId2" Target="slides/slide1.xml"/><Relationship Id="rId3" Target="slides/slide2.xml"/></Relationships>"#;
        let slide = |title: &str, body: &str| {
            format!(
                r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>{title}</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:txBody><a:p><a:r><a:t>{body}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
            )
        };
        let s1 = slide("第二页", "要点 B");
        let s2 = slide("封面", "要点 A");
        let bytes = package(&[
            ("ppt/presentation.xml", pres),
            ("ppt/_rels/presentation.xml.rels", rels),
            ("ppt/slides/slide1.xml", &s1),
            ("ppt/slides/slide2.xml", &s2),
        ]);
        let hint = SourceHint {
            file_name: Some("deck.pptx".into()),
            ..SourceHint::default()
        };
        let out = OoxmlConverter.convert(&bytes, &hint).expect("convert");
        assert!(
            out.markdown.starts_with("## Slide 1: 封面\n\n- 要点 A"),
            "{}",
            out.markdown
        );
        let f = style_facts(&bytes, Family::PowerPoint).expect("facts");
        assert_eq!(f.page.as_deref(), Some("slides 33.9 × 19.1 cm (16:9)"));
        assert_eq!(f.outline.len(), 2);
    }

    #[test]
    fn an_xlsx_renders_its_sheets() {
        let wb = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="销售" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#;
        let ss = r#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>月份</t></si><si><t>金额</t></si></sst>"#;
        let sheet = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row><row r="2"><c r="A2"><v>1</v></c><c r="C2"><f>SUM(A2:B2)</f></c></row></sheetData></worksheet>"#;
        let bytes = package(&[
            ("xl/workbook.xml", wb),
            ("xl/_rels/workbook.xml.rels", rels),
            ("xl/sharedStrings.xml", ss),
            ("xl/worksheets/sheet1.xml", sheet),
        ]);
        let hint = SourceHint {
            file_name: Some("t.xlsx".into()),
            ..SourceHint::default()
        };
        let out = OoxmlConverter.convert(&bytes, &hint).expect("convert");
        assert!(out.markdown.contains("## 销售"), "{}", out.markdown);
        assert!(out.markdown.contains("| 月份 | 金额 |  |"), "{}", out.markdown);
        assert!(
            out.markdown.contains("| 1 |  | =SUM(A2:B2) |"),
            "{}",
            out.markdown
        );
        let f = style_facts(&bytes, Family::Excel).expect("facts");
        assert_eq!(f.sheets[0].header, vec!["月份", "金额"]);
        assert_eq!(f.sheets[0].formulas, 1);
    }

    #[test]
    fn column_letters_map_to_indices() {
        assert_eq!(col_of("A1"), 0);
        assert_eq!(col_of("Z9"), 25);
        assert_eq!(col_of("AA3"), 26);
    }
}
