//! `onenote.*`: OneNote (desktop) through its XML API (`OneNote.Application`, 2013 schema).
//!
//! Modelled on the COM-based OneNote MCP servers (professorchaman/onenote-mcp, swax/OneNoteMCP):
//! the hierarchy (notebooks → section groups → sections → pages) comes back as XML from
//! `GetHierarchy`, page content from `GetPageContent`, and changes go in as XML through
//! `UpdatePageContent`. OneNote for Windows 10 / the Store app has no such API; only the desktop
//! OneNote (2016, Microsoft 365, 2021+) does.

use std::cell::RefCell;

use oa_office::OfficeError;
use serde::Deserialize;
use serde_json::{Value, json};
use windows_core::BSTR;

use super::{Done, Spec, args, cap, check_of, check_path, edit, ok, read, save, schema_of};
use crate::dispatch::{Arg, Dispatch};

/// XML namespace of the 2013 schema (OneNote 2013 and later).
const NS: &str = "http://schemas.microsoft.com/office/onenote/2013/onenote";
/// `XMLSchema.xs2013`
const XS_2013: i32 = 2;
/// `HierarchyScope`: hsNotebooks, hsSections, hsPages.
const HS_NOTEBOOKS: i32 = 2;
const HS_SECTIONS: i32 = 3;
const HS_PAGES: i32 = 4;
/// `SpecialLocation.slUnfiledNotesSection`
const SL_UNFILED_NOTES: i32 = 1;
/// `PublishFormat`: pfMHTML, pfPDF, pfXPS, pfWord.
const PF_MHTML: i32 = 2;
const PF_PDF: i32 = 3;
const PF_XPS: i32 = 4;
const PF_WORD: i32 = 5;
/// Nodes returned by one listing.
const MAX_NODES: usize = 800;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListArgs {
    /// "notebooks", "sections" or "pages" (default): how deep to list.
    #[serde(default)]
    scope: Option<String>,
    /// Start below this notebook / section id (from an earlier listing); default: all notebooks.
    #[serde(default)]
    start_id: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageArgs {
    /// Page id from onenote.list or onenote.search.
    page_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchArgs {
    /// Words to find (OneNote's own search index).
    query: String,
    /// Search only below this notebook / section id.
    #[serde(default)]
    start_id: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateArgs {
    /// Section id to add the page to; default: the Quick Notes (unfiled) section.
    #[serde(default)]
    section_id: Option<String>,
    /// Page title.
    title: String,
    /// Body text; each line becomes a paragraph.
    #[serde(default)]
    text: Option<String>,
    /// Show the new page in OneNote (default true).
    #[serde(default)]
    show: Option<bool>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AppendArgs {
    /// Page id from onenote.list or onenote.search.
    page_id: String,
    /// Text to add at the end of the page; each line becomes a paragraph.
    text: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Replacement {
    /// Text to find (as the page shows it).
    find: String,
    /// What it becomes ("" deletes it).
    with: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditArgs {
    /// Page id from onenote.list or onenote.search.
    page_id: String,
    /// New page title.
    #[serde(default)]
    title: Option<String>,
    /// Replacements in order; each changes every occurrence on the page.
    #[serde(default)]
    replace: Vec<Replacement>,
    /// Delete every paragraph containing this text.
    #[serde(default)]
    delete_paragraphs_with: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenArgs {
    /// Notebook, section or page id to show in OneNote.
    id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportArgs {
    /// Page or section id.
    id: String,
    /// Absolute path of the file to write; the extension picks the format (.pdf, .docx, .xps, .mht).
    path: String,
}

pub(crate) static SPECS: &[Spec] = &[
    Spec {
        name: "onenote.list",
        description: "List OneNote notebooks, sections and pages with their ids (scope notebooks / sections / pages; start_id narrows to one notebook or section). Example: {\"scope\":\"pages\",\"start_id\":\"{section id}\"}",
        schema: schema_of::<ListArgs>,
        check: check_of::<ListArgs>,
        risk: read,
        title: "Listing OneNote notebooks",
        run: list,
        untrusted: false,
    },
    Spec {
        name: "onenote.read_page",
        description: "Read the title and text of one OneNote page (paragraphs in order, tables flattened). Example: {\"page_id\":\"{page id}\"}",
        schema: schema_of::<PageArgs>,
        check: check_of::<PageArgs>,
        risk: read,
        title: "Reading a OneNote page",
        run: read_page,
        untrusted: true,
    },
    Spec {
        name: "onenote.search",
        description: "Find OneNote pages containing some words, using OneNote's own search index. Example: {\"query\":\"budget 2026\"}",
        schema: schema_of::<SearchArgs>,
        check: check_of::<SearchArgs>,
        risk: read,
        title: "Searching OneNote",
        run: search,
        // Page titles of shared notebooks are other people's words.
        untrusted: true,
    },
    Spec {
        name: "onenote.create_page",
        description: "Create a OneNote page with a title and optional text (one paragraph per line) in a section (default: Quick Notes) and show it. Example: {\"title\":\"Meeting 10-01\",\"text\":\"Agenda\\nDecisions\"}",
        schema: schema_of::<CreateArgs>,
        check: check_of::<CreateArgs>,
        risk: edit,
        title: "Creating a OneNote page",
        run: create_page,
        untrusted: false,
    },
    Spec {
        name: "onenote.append",
        description: "Add text at the end of a OneNote page, one paragraph per line. Example: {\"page_id\":\"{page id}\",\"text\":\"Follow-up: send the report\"}",
        schema: schema_of::<AppendArgs>,
        check: check_of::<AppendArgs>,
        risk: edit,
        title: "Writing to a OneNote page",
        run: append,
        untrusted: false,
    },
    Spec {
        name: "onenote.edit_page",
        description: "Change an existing OneNote page in place: a new title, find-and-replace of text (every occurrence), and deleting paragraphs that contain some text; the rest of the page and its formatting stay. Example: {\"page_id\":\"{page id}\",\"title\":\"周会 10-17\",\"replace\":[{\"find\":\"待定\",\"with\":\"已确认\"}]}",
        schema: schema_of::<EditArgs>,
        check: check_of::<EditArgs>,
        risk: edit,
        title: "Editing a OneNote page",
        run: edit_page,
        untrusted: false,
    },
    Spec {
        name: "onenote.open",
        description: "Show a notebook, section or page in the OneNote window. Example: {\"id\":\"{page id}\"}",
        schema: schema_of::<OpenArgs>,
        check: check_of::<OpenArgs>,
        risk: read,
        title: "Showing a OneNote page",
        run: open,
        untrusted: false,
    },
    Spec {
        name: "onenote.export",
        description: "Export a OneNote page or section to a file: .pdf, .docx, .xps or .mht (by the path's extension). Example: {\"id\":\"{page id}\",\"path\":\"C:\\\\Users\\\\me\\\\Documents\\\\notes.pdf\"}",
        schema: schema_of::<ExportArgs>,
        check: check_of::<ExportArgs>,
        risk: save,
        title: "Exporting from OneNote",
        run: export,
        untrusted: false,
    },
];

/// Calls `method` with a string out-parameter inserted at position `at` and returns what the
/// program wrote there.
pub(super) fn out_str(
    app: &Dispatch,
    method: &str,
    args: Vec<Arg<'_>>,
    at: usize,
) -> Result<String, OfficeError> {
    let cell = RefCell::new(BSTR::new());
    {
        let mut a = args;
        a.insert(at.min(a.len()), Arg::OutStr(&cell));
        app.call(method, &a)?;
    }
    Ok(cell.into_inner().to_string())
}

fn hierarchy(app: &Dispatch, start: &str, scope: i32) -> Result<String, OfficeError> {
    out_str(
        app,
        "GetHierarchy",
        vec![Arg::Str(start), Arg::I32(scope), Arg::I32(XS_2013)],
        2,
    )
}

/// One node of the hierarchy for the model.
fn node_json(n: roxmltree::Node<'_, '_>) -> Value {
    let kind = match n.tag_name().name() {
        "Notebook" => "notebook",
        "SectionGroup" => "section_group",
        "Section" => "section",
        "Page" => "page",
        other => other,
    };
    let mut v = json!({
        "kind": kind,
        "name": n.attribute("name").unwrap_or_default(),
        "id": n.attribute("ID").unwrap_or_default(),
    });
    if let Some(t) = n.attribute("lastModifiedTime") {
        v["modified"] = json!(t);
    }
    if kind == "page" {
        if let Some(level) = n.attribute("pageLevel").filter(|l| *l != "1") {
            v["level"] = json!(level);
        }
    }
    v
}

/// Flattens the hierarchy XML into `(depth, node)` rows, skipping the recycle bin.
pub(crate) fn parse_hierarchy(xml: &str) -> Result<(Vec<Value>, bool), OfficeError> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| OfficeError::Com(format!("OneNote hierarchy XML: {e}")))?;
    let mut out = Vec::new();
    let mut truncated = false;
    fn walk(n: roxmltree::Node<'_, '_>, depth: usize, out: &mut Vec<Value>, truncated: &mut bool) {
        for c in n.children().filter(roxmltree::Node::is_element) {
            if c.tag_name().namespace() != Some(NS) {
                continue;
            }
            let name = c.tag_name().name();
            if !matches!(name, "Notebook" | "SectionGroup" | "Section" | "Page") {
                continue;
            }
            if c.attribute("isRecycleBin") == Some("true") || c.attribute("isInRecycleBin") == Some("true") {
                continue;
            }
            if out.len() >= MAX_NODES {
                *truncated = true;
                return;
            }
            let mut v = node_json(c);
            v["depth"] = json!(depth);
            out.push(v);
            walk(c, depth + 1, out, truncated);
        }
    }
    walk(doc.root_element(), 0, &mut out, &mut truncated);
    // A listing that starts at a section or notebook has that node as the root element.
    if out.is_empty() {
        let root = doc.root_element();
        if matches!(
            root.tag_name().name(),
            "Notebook" | "SectionGroup" | "Section" | "Page"
        ) {
            let mut v = node_json(root);
            v["depth"] = json!(0);
            out.push(v);
        }
    }
    Ok((out, truncated))
}

fn list(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ListArgs = args(v)?;
    let scope = match a.scope.as_deref().unwrap_or("pages") {
        "notebooks" => HS_NOTEBOOKS,
        "sections" => HS_SECTIONS,
        "pages" => HS_PAGES,
        other => {
            return Err(OfficeError::InvalidArgument(format!(
                "scope '{other}' must be notebooks, sections or pages"
            )));
        }
    };
    let xml = hierarchy(app, a.start_id.as_deref().unwrap_or(""), scope)?;
    let (nodes, truncated) = parse_hierarchy(&xml)?;
    let n = nodes.len();
    Ok(Done::counted(json!({"nodes": nodes, "truncated": truncated}), n))
}

/// Text of a `one:T` run: OneNote stores a small HTML fragment (spans, links, entities).
pub(crate) fn plain(fragment: &str) -> String {
    let mut out = String::with_capacity(fragment.len());
    let mut in_tag = false;
    for c in fragment.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Title and paragraphs of a page from `GetPageContent`.
pub(crate) fn page_text(xml: &str) -> Result<(String, Vec<String>), OfficeError> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| OfficeError::Com(format!("OneNote page XML: {e}")))?;
    let is = |n: &roxmltree::Node<'_, '_>, name: &str| {
        n.is_element() && n.tag_name().name() == name && n.tag_name().namespace() == Some(NS)
    };
    let root = doc.root_element();
    let title = root
        .children()
        .find(|n| is(n, "Title"))
        .map(|t| {
            t.descendants()
                .filter(|n| is(n, "T"))
                .map(|n| plain(n.text().unwrap_or_default()))
                .collect::<String>()
        })
        .unwrap_or_else(|| root.attribute("name").unwrap_or_default().to_owned());
    let mut paragraphs = Vec::new();
    for outline in root.children().filter(|n| is(n, "Outline")) {
        // Every OE (outline element) with text is one paragraph; nested OEs follow in order.
        for oe in outline.descendants().filter(|n| is(n, "OE")) {
            let text: String = oe
                .children()
                .filter(|n| is(n, "T"))
                .map(|n| plain(n.text().unwrap_or_default()))
                .collect();
            if !text.trim().is_empty() {
                paragraphs.push(text);
            }
        }
    }
    Ok((title, paragraphs))
}

pub(super) fn read_page(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: PageArgs = args(v)?;
    // GetPageContent(pageId, out xml, piBasic = 0, xsSchema)
    let xml = out_str(
        app,
        "GetPageContent",
        vec![Arg::Str(&a.page_id), Arg::I32(0), Arg::I32(XS_2013)],
        1,
    )?;
    let (title, paragraphs) = page_text(&xml)?;
    let (text, truncated) = cap(&paragraphs.join("\n"), 30_000);
    Ok(Done::new(
        json!({"title": title, "text": text, "truncated": truncated}),
    ))
}

fn search(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: SearchArgs = args(v)?;
    if a.query.trim().is_empty() {
        return Err(OfficeError::InvalidArgument("query is empty".into()));
    }
    let xml = out_str(
        app,
        "FindPages",
        vec![
            Arg::Str(a.start_id.as_deref().unwrap_or("")),
            Arg::Str(&a.query),
            Arg::Bool(false), // fIncludeUnindexedPages
            Arg::Bool(false), // fDisplay
            Arg::I32(XS_2013),
        ],
        2,
    )?;
    let (nodes, truncated) = parse_hierarchy(&xml)?;
    let pages: Vec<Value> = nodes.into_iter().filter(|n| n["kind"] == "page").collect();
    let n = pages.len();
    Ok(Done::counted(json!({"pages": pages, "truncated": truncated}), n))
}

/// Text for a `one:T` element: HTML-escaped (OneNote reads it as an HTML fragment) inside CDATA.
/// Escaping `>` also means the text can never contain the `]]>` that would end the section.
pub(crate) fn t_element(text: &str) -> String {
    let escaped = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!("<one:T><![CDATA[{escaped}]]></one:T>")
}

fn xml_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// `UpdatePageContent` XML that sets the title and/or adds an outline with one OE per line.
pub(crate) fn update_xml(page_id: &str, title: Option<&str>, text: Option<&str>) -> String {
    let mut xml = format!(
        "<?xml version=\"1.0\"?><one:Page xmlns:one=\"{NS}\" ID=\"{}\">",
        xml_attr(page_id)
    );
    if let Some(title) = title {
        xml.push_str("<one:Title><one:OE>");
        xml.push_str(&t_element(title));
        xml.push_str("</one:OE></one:Title>");
    }
    if let Some(text) = text.filter(|t| !t.trim().is_empty()) {
        xml.push_str("<one:Outline><one:OEChildren>");
        for line in text.lines() {
            xml.push_str("<one:OE>");
            xml.push_str(&t_element(line));
            xml.push_str("</one:OE>");
        }
        xml.push_str("</one:OEChildren></one:Outline>");
    }
    xml.push_str("</one:Page>");
    xml
}

fn update(app: &Dispatch, xml: &str) -> Result<(), OfficeError> {
    // UpdatePageContent(xml, dateExpectedLastModified = none, xsSchema)
    app.call(
        "UpdatePageContent",
        &[Arg::Str(xml), Arg::Missing, Arg::I32(XS_2013)],
    )?;
    Ok(())
}

fn unfiled_section(app: &Dispatch) -> Result<String, OfficeError> {
    let path = out_str(app, "GetSpecialLocation", vec![Arg::I32(SL_UNFILED_NOTES)], 1)?;
    // OpenHierarchy(path, relativeTo, out id, cftNone) opens (or finds) that section file.
    out_str(
        app,
        "OpenHierarchy",
        vec![Arg::Str(&path), Arg::Str(""), Arg::I32(0)],
        2,
    )
}

fn new_page(app: &Dispatch, section: &str) -> Result<String, OfficeError> {
    // CreateNewPage(sectionId, out pageId, npsDefault)
    out_str(app, "CreateNewPage", vec![Arg::Str(section), Arg::I32(0)], 1)
}

pub(super) fn create_page(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: CreateArgs = args(v)?;
    let section = match a.section_id.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(s) => s.to_owned(),
        None => unfiled_section(app)?,
    };
    let page = new_page(app, &section)?;
    update(app, &update_xml(&page, Some(&a.title), a.text.as_deref()))?;
    if a.show.unwrap_or(true) {
        let _ = app.call("NavigateTo", &[Arg::Str(&page), Arg::Str(""), Arg::Bool(false)]);
    }
    Ok(Done::new(ok(&[
        ("page_id", json!(page)),
        ("section_id", json!(section)),
    ])))
}

pub(super) fn append(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: AppendArgs = args(v)?;
    if a.text.trim().is_empty() {
        return Err(OfficeError::InvalidArgument("text is empty".into()));
    }
    update(app, &update_xml(&a.page_id, None, Some(&a.text)))?;
    Ok(Done::new(ok(&[("paragraphs", json!(a.text.lines().count()))])))
}

fn open(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: OpenArgs = args(v)?;
    app.call("NavigateTo", &[Arg::Str(&a.id), Arg::Str(""), Arg::Bool(false)])?;
    Ok(Done::new(ok(&[])))
}

pub(super) fn export(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ExportArgs = args(v)?;
    let path = check_path(&a.path, &["pdf", "docx", "xps", "mht", "mhtml"])?;
    let lower = path.to_ascii_lowercase();
    let format = if lower.ends_with(".pdf") {
        PF_PDF
    } else if lower.ends_with(".docx") {
        PF_WORD
    } else if lower.ends_with(".xps") {
        PF_XPS
    } else {
        PF_MHTML
    };
    // Publish(id, path, format, exporterClsid)
    app.call(
        "Publish",
        &[Arg::Str(&a.id), Arg::Str(&path), Arg::I32(format), Arg::Str("")],
    )?;
    Ok(Done::new(ok(&[("path", json!(path))])))
}

fn page_xml(app: &Dispatch, page_id: &str) -> Result<String, OfficeError> {
    // GetPageContent(pageId, out xml, piBasic = 0, xsSchema)
    out_str(
        app,
        "GetPageContent",
        vec![Arg::Str(page_id), Arg::I32(0), Arg::I32(XS_2013)],
        1,
    )
}

/// What `edit_page` changed.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct PageEdit {
    pub(crate) xml: String,
    pub(crate) replaced: usize,
    pub(crate) deleted: usize,
    pub(crate) retitled: bool,
}

/// The page XML with the edits applied: every `one:T` run whose text holds a `find` gets it
/// replaced (inside its markup when the run is one plain piece of text, as plain text otherwise),
/// OEs whose text holds `delete_with` go, and the title becomes `title`. Text is spliced into the
/// original XML, so ids, styles and everything else on the page stay as they are.
pub(crate) fn edit_xml(
    xml: &str,
    title: Option<&str>,
    replace: &[(String, String)],
    delete_with: Option<&str>,
) -> Result<PageEdit, OfficeError> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| OfficeError::Com(format!("OneNote page XML: {e}")))?;
    let is = |n: &roxmltree::Node<'_, '_>, name: &str| {
        n.is_element() && n.tag_name().name() == name && n.tag_name().namespace() == Some(NS)
    };
    let root = doc.root_element();
    let in_title = |n: &roxmltree::Node<'_, '_>| n.ancestors().any(|a| is(&a, "Title"));
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let mut out = PageEdit::default();
    // Paragraphs to delete: whole OEs outside the title.
    let mut deleted_ranges: Vec<std::ops::Range<usize>> = Vec::new();
    if let Some(d) = delete_with.filter(|d| !d.is_empty()) {
        for oe in root.descendants().filter(|n| is(n, "OE") && !in_title(n)) {
            let own: String = oe
                .children()
                .filter(|n| is(n, "T"))
                .map(|n| plain(n.text().unwrap_or_default()))
                .collect();
            if own.contains(d) && !deleted_ranges.iter().any(|r| r.contains(&oe.range().start)) {
                deleted_ranges.push(oe.range());
                edits.push((oe.range(), String::new()));
                out.deleted += 1;
            }
        }
    }
    let mut first_title = true;
    for t in root.descendants().filter(|n| is(n, "T")) {
        let r = t.range();
        if deleted_ranges.iter().any(|d| d.contains(&r.start)) {
            continue;
        }
        let fragment = t.text().unwrap_or_default();
        let source = &xml[r.clone()];
        let open_end = source.find('>').map_or(0, |i| i + 1);
        if source[..open_end].ends_with("/>") {
            continue;
        }
        let open = &source[..open_end];
        let new_fragment = if in_title(&t) && title.is_some() {
            let new = if first_title {
                escape_text(title.unwrap_or_default())
            } else {
                String::new()
            };
            first_title = false;
            out.retitled = true;
            Some(new)
        } else {
            let mut text = plain(fragment);
            let mut frag = fragment.to_owned();
            let mut hit = false;
            for (find, with) in replace {
                if find.is_empty() || !text.contains(find.as_str()) {
                    continue;
                }
                let count = text.matches(find.as_str()).count();
                out.replaced += count;
                hit = true;
                text = text.replace(find.as_str(), with);
                let (ef, ew) = (escape_text(find), escape_text(with));
                frag = if frag.matches(&ef).count() == count {
                    frag.replace(&ef, &ew)
                } else {
                    escape_text(&text)
                };
            }
            hit.then_some(frag)
        };
        if let Some(f) = new_fragment {
            edits.push((r, format!("{open}<![CDATA[{f}]]></one:T>")));
        }
    }
    if title.is_some() && !out.retitled {
        return Err(OfficeError::InvalidArgument(
            "this page has no title to change".into(),
        ));
    }
    edits.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
    let mut s = xml.to_owned();
    for (r, with) in edits {
        s.replace_range(r, &with);
    }
    out.xml = s;
    Ok(out)
}

/// Text as a `one:T` fragment: HTML-escaped (`>` too, so it can never end the CDATA).
fn escape_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(super) fn edit_page(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: EditArgs = args(v)?;
    if a.title.is_none() && a.replace.is_empty() && a.delete_paragraphs_with.is_none() {
        return Err(OfficeError::InvalidArgument(
            "give title, replace or delete_paragraphs_with".into(),
        ));
    }
    if a.replace.iter().any(|r| r.find.is_empty()) {
        return Err(OfficeError::InvalidArgument(
            "a replacement's find is empty".into(),
        ));
    }
    let xml = page_xml(app, &a.page_id)?;
    let pairs: Vec<(String, String)> = a
        .replace
        .iter()
        .map(|r| (r.find.clone(), r.with.clone()))
        .collect();
    let edit = edit_xml(
        &xml,
        a.title.as_deref(),
        &pairs,
        a.delete_paragraphs_with.as_deref(),
    )?;
    if edit.replaced == 0 && edit.deleted == 0 && !edit.retitled {
        return Err(OfficeError::InvalidArgument(
            "nothing on the page matched; onenote.read_page shows its text".into(),
        ));
    }
    update(app, &edit.xml)?;
    Ok(Done::new(ok(&[
        ("replaced", json!(edit.replaced)),
        ("deleted_paragraphs", json!(edit.deleted)),
        ("retitled", json!(edit.retitled)),
    ])))
}

/// OneNote's `IApplication` and its type library.
const IAPPLICATION: windows_core::GUID =
    windows_core::GUID::from_u128(0x452ac71a_b655_4967_a208_a4cc39dd7949);
const TYPELIB: &str = "{0EA692EE-BB50-4E3C-AEF0-356D91732725}";

/// A string value under HKEY_CLASSES_ROOT.
fn classes_root_string(subkey: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, RRF_RT_REG_SZ, RegGetValueW};
    let key = windows_core::HSTRING::from(subkey);
    let mut buf = vec![0u16; 1024];
    let mut size = u32::try_from(buf.len() * 2).unwrap_or(0);
    // SAFETY: `buf` holds `size` bytes and outlives the call; the strings are NUL-terminated.
    let status = unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            windows_core::PCWSTR(key.as_ptr()),
            windows_core::PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len])).filter(|s| !s.is_empty())
}

/// Where OneNote's type library is: the registered path (64- or 32-bit entry), else the usual
/// Click-to-Run place.
fn typelib_path() -> Option<String> {
    for version in ["1.1", "1.0"] {
        for platform in ["win64", "win32"] {
            if let Some(p) = classes_root_string(&format!("TypeLib\\{TYPELIB}\\{version}\\0\\{platform}")) {
                return Some(p);
            }
        }
    }
    let program_files = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
    let exe = format!(r"{program_files}\Microsoft Office\root\Office16\ONENOTE.EXE");
    std::path::Path::new(&exe).is_file().then(|| format!("{exe}\\3"))
}

/// OneNote's `Application`, called through its type library: with 64-bit Office the library is
/// often registered for Win32 only, and then OneNote's own `IDispatch` refuses every call
/// (TYPE_E_LIBNOTREGISTERED, seen on Office 2021 here). Falls back to the plain object.
pub(crate) fn typed(app: &Dispatch) -> Dispatch {
    typelib_path()
        .and_then(|path| app.typed(&path, IAPPLICATION).ok())
        .unwrap_or_else(|| app.clone())
}

/// A new page in Quick Notes, shown in OneNote (tile).
pub(crate) fn create_blank(app: &Dispatch) -> Result<String, OfficeError> {
    let section = unfiled_section(app)?;
    let page = new_page(app, &section)?;
    app.call("NavigateTo", &[Arg::Str(&page), Arg::Str(""), Arg::Bool(false)])?;
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HIERARCHY: &str = r#"<?xml version="1.0"?>
<one:Notebooks xmlns:one="http://schemas.microsoft.com/office/onenote/2013/onenote">
  <one:Notebook name="Work" ID="{NB1}" path="C:\n" lastModifiedTime="2026-09-30T08:00:00.000Z">
    <one:Section name="Meetings" ID="{S1}">
      <one:Page ID="{P1}" name="Kickoff" pageLevel="1" lastModifiedTime="2026-09-29T08:00:00.000Z"/>
      <one:Page ID="{P2}" name="Notes" pageLevel="2"/>
    </one:Section>
    <one:SectionGroup name="OneNote_RecycleBin" ID="{RB}" isRecycleBin="true">
      <one:Section name="Deleted Pages" ID="{S9}"/>
    </one:SectionGroup>
  </one:Notebook>
</one:Notebooks>"#;

    #[test]
    fn hierarchy_flattens_with_depth_and_skips_the_recycle_bin() {
        let (nodes, truncated) = parse_hierarchy(HIERARCHY).unwrap_or_default();
        assert!(!truncated);
        let names: Vec<&str> = nodes.iter().map(|n| n["name"].as_str().unwrap_or("")).collect();
        assert_eq!(names, ["Work", "Meetings", "Kickoff", "Notes"]);
        assert_eq!(nodes[2]["depth"], 2);
        assert_eq!(nodes[2]["kind"], "page");
        assert_eq!(nodes[3]["level"], "2", "sub-pages keep their level");
        assert!(nodes[2].get("level").is_none());
        assert_eq!(nodes[0]["id"], "{NB1}");
    }

    #[test]
    fn a_listing_rooted_at_a_section_still_shows_it() {
        let xml = r#"<one:Section xmlns:one="http://schemas.microsoft.com/office/onenote/2013/onenote" name="Solo" ID="{S}"/>"#;
        let (nodes, _) = parse_hierarchy(xml).unwrap_or_default();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["kind"], "section");
    }

    #[test]
    fn page_text_reads_title_and_paragraphs_as_plain_text() {
        let xml = r#"<one:Page xmlns:one="http://schemas.microsoft.com/office/onenote/2013/onenote" ID="{P}" name="T">
  <one:Title><one:OE><one:T><![CDATA[Q3 <span style='font-weight:bold'>plan</span>]]></one:T></one:OE></one:Title>
  <one:Outline><one:OEChildren>
    <one:OE><one:T><![CDATA[Budget &amp; staffing]]></one:T>
      <one:OEChildren><one:OE><one:T><![CDATA[hire 2]]></one:T></one:OE></one:OEChildren>
    </one:OE>
    <one:OE><one:T><![CDATA[]]></one:T></one:OE>
  </one:OEChildren></one:Outline>
</one:Page>"#;
        let (title, paragraphs) = page_text(xml).unwrap_or_default();
        assert_eq!(title, "Q3 plan");
        assert_eq!(paragraphs, ["Budget & staffing", "hire 2"]);
    }

    #[test]
    fn update_xml_escapes_text_so_cdata_cannot_end_early() {
        let xml = update_xml("{P\"1}", Some("a < b"), Some("x ]]> y\n& z"));
        assert!(xml.contains("ID=\"{P&quot;1}\""));
        assert!(xml.contains("<![CDATA[a &lt; b]]>"));
        assert!(xml.contains("<![CDATA[x ]]&gt; y]]>"), "{xml}");
        assert!(xml.contains("<![CDATA[&amp; z]]>"));
        assert_eq!(xml.matches("<one:OE>").count(), 3, "title + two lines");
        assert!(roxmltree::Document::parse(&xml).is_ok(), "well-formed: {xml}");
        // Round trip through the reader gives the original text back.
        let (title, paragraphs) = page_text(&xml).unwrap_or_default();
        assert_eq!(title, "a < b");
        assert_eq!(paragraphs, ["x ]]> y", "& z"]);
    }

    #[test]
    fn page_edits_splice_text_and_keep_the_rest() {
        let xml = r#"<?xml version="1.0"?><one:Page xmlns:one="http://schemas.microsoft.com/office/onenote/2013/onenote" ID="{P}" name="T">
<one:Title><one:OE objectID="t1"><one:T><![CDATA[旧标题]]></one:T></one:OE></one:Title>
<one:Outline objectID="o1"><one:OEChildren>
<one:OE objectID="a"><one:T lang="zh-CN"><![CDATA[方案<span style='font-weight:bold'>待定</span>，下周待定]]></one:T></one:OE>
<one:OE objectID="b"><one:T><![CDATA[删掉这一段 A&amp;B]]></one:T></one:OE>
<one:OE objectID="c"><one:T><![CDATA[保留 待定]]></one:T></one:OE>
</one:OEChildren></one:Outline></one:Page>"#;
        let e = edit_xml(
            xml,
            Some("新 <标题>"),
            &[("待定".into(), "已确认".into())],
            Some("删掉"),
        )
        .expect("edit");
        assert_eq!((e.replaced, e.deleted, e.retitled), (3, 1, true));
        let (title, paragraphs) = page_text(&e.xml).expect("parse");
        assert_eq!(title, "新 <标题>");
        assert_eq!(paragraphs, ["方案已确认，下周已确认", "保留 已确认"]);
        assert!(
            e.xml.contains("objectID=\"c\"") && e.xml.contains("lang=\"zh-CN\""),
            "ids and attributes stay"
        );
        assert!(!e.xml.contains("objectID=\"b\""), "the paragraph went");
        let none = edit_xml(xml, None, &[("不存在".into(), "x".into())], None).expect("edit");
        assert_eq!(none.replaced, 0);
    }

    #[test]
    fn empty_text_adds_no_outline() {
        let xml = update_xml("{P}", Some("t"), Some("  "));
        assert!(!xml.contains("Outline"));
    }
}
