//! Converter tests (HTML / text / registry with external injection).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use oa_kb::convert::{Converters, SourceHint};
use oa_kb::{ConvertedDoc, KbError};

fn html_hint(url: Option<&str>, ctype: Option<&str>) -> SourceHint {
    SourceHint {
        url: url.map(Into::into),
        file_name: None,
        content_type: ctype.map(Into::into),
    }
}

#[test]
fn html_converter_extracts_title_paragraph_and_table() {
    let html = r#"<!DOCTYPE html><html><head><title>公文格式说明 — 站点名</title></head>
<body><nav><a href="/">首页</a><a href="/a">关于</a></nav>
<article>
<h1>公文格式说明</h1>
<p>公文正文应当使用三号仿宋字体，每页排 22 行，每行 28 字，这是国家标准明确规定的格式要求，适用于所有正式文件的排版与印制环节。</p>
<p>第二个段落继续说明行距与页边距的具体数值，确保打印输出符合规范，避免装订后正文被裁切的问题发生。</p>
<table><thead><tr><th>要素</th><th>规格</th></tr></thead>
<tbody><tr><td>字体</td><td>仿宋</td></tr><tr><td>字号</td><td>三号</td></tr></tbody></table>
</article>
<footer>版权所有</footer></body></html>"#;
    let conv = Converters::builtin();
    let doc = conv
        .convert_bytes(
            html.as_bytes(),
            &html_hint(None, Some("text/html; charset=utf-8")),
        )
        .unwrap();
    assert!(doc.title.contains("公文格式说明"), "title {}", doc.title);
    assert!(doc.markdown.contains("三号仿宋"), "md {}", doc.markdown);
    assert!(
        doc.markdown.contains('|'),
        "expected pipe table in {}",
        doc.markdown
    );
    assert!(doc.markdown.contains("仿宋"));
    assert_eq!(doc.attachments, vec![]);
}

#[test]
fn html_converter_handles_gbk_page() {
    let page = r#"<!DOCTYPE html><html><head><meta charset="gbk"><title>公文写作指南</title></head>
<body><div id="content"><h1>公文写作指南</h1>
<p>公文写作需要准确、简洁、庄重，这是机关工作人员必须掌握的基本功，也是提高公文质量的关键环节所在。</p>
<p>另一个段落进一步解释为什么行文要控制篇幅，避免空话套话，让读者能够快速抓住重点并执行落实。</p>
</div></body></html>"#;
    let bytes = common::gbk_bytes(page);
    let conv = Converters::builtin();
    // No charset in Content-Type: must be found via <meta charset> / detection.
    let doc = conv
        .convert_bytes(&bytes, &html_hint(None, Some("text/html")))
        .unwrap();
    assert!(doc.title.contains("公文写作指南"), "title {}", doc.title);
    assert!(doc.markdown.contains("公文写作需要准确"), "md {}", doc.markdown);
    assert!(!doc.markdown.contains('\u{FFFD}'));
}

#[test]
fn html_converter_rejects_non_html_via_bytes_api() {
    let conv = Converters::builtin();
    let hint = html_hint(None, Some("application/octet-stream"));
    match conv.convert_bytes(b"whatever", &hint) {
        Err(KbError::Unsupported(_)) => {}
        other => panic!("expected Unsupported, got {:?}", other.map(|d| d.title)),
    }
}

#[test]
fn text_converter_csv_and_json() {
    let conv = Converters::builtin();
    let csv = "名称,数量,备注\n表格,3,含|竖线\n普通,1,ok\n";
    let hint = SourceHint {
        url: None,
        file_name: Some("清单.csv".into()),
        content_type: Some("text/csv".into()),
    };
    let doc = conv.convert_bytes(csv.as_bytes(), &hint).unwrap();
    assert_eq!(doc.title, "清单");
    assert!(
        doc.markdown.starts_with("| 名称 | 数量 | 备注 |"),
        "{}",
        doc.markdown
    );
    assert!(doc.markdown.contains("含\\|竖线"), "{}", doc.markdown);
    assert!(doc.markdown.contains("| --- | --- | --- |"));

    let json = "{\"a\":1,\"b\":[1,2]}";
    let hint = SourceHint {
        url: None,
        file_name: Some("data.json".into()),
        content_type: Some("application/json".into()),
    };
    let doc = conv.convert_bytes(json.as_bytes(), &hint).unwrap();
    assert!(doc.markdown.starts_with("```json"));
    assert!(doc.markdown.ends_with("```\n"));
    assert!(doc.markdown.contains("\"a\": 1"));

    // txt: BOM removed, CRLF normalized
    let txt = "\u{FEFF}第一行\r\n第二行\r\n";
    let hint = SourceHint {
        url: None,
        file_name: Some("note.txt".into()),
        content_type: Some("text/plain".into()),
    };
    let doc = conv.convert_bytes(txt.as_bytes(), &hint).unwrap();
    assert_eq!(doc.markdown, "第一行\n第二行\n");
    assert_eq!(doc.title, "note");
}

#[test]
fn external_converter_is_used_for_its_extensions() {
    let dir = tempfile::tempdir().unwrap();
    let path = common::temp_file(dir.path(), "报告.docx", b"fake docx bytes");
    let conv = Converters::builtin().with_external(
        &["docx", "doc", "xlsx", "pptx", "png", "jpg"],
        Arc::new(|p: &std::path::Path| -> Result<ConvertedDoc, KbError> {
            Ok(ConvertedDoc {
                title: p.file_stem().unwrap().to_string_lossy().into_owned(),
                markdown: "外部转换结果".into(),
                attachments: vec![],
            })
        }),
    );
    let doc = conv.convert_file(&path).unwrap();
    assert_eq!(doc.title, "报告");
    assert_eq!(doc.markdown, "外部转换结果");
}

#[test]
fn pdf_converter_pages_and_scanned_detection() {
    use common::make_pdf;
    let conv = Converters::builtin();
    let pdf = make_pdf(&["Hello page one", "Second page text"]);
    let hint = SourceHint {
        url: None,
        file_name: Some("test.pdf".into()),
        content_type: Some("application/pdf".into()),
    };
    let doc = conv.convert_bytes(&pdf, &hint).unwrap();
    assert_eq!(doc.title, "test");
    assert!(doc.markdown.contains("## 第 1 页"), "{}", doc.markdown);
    assert!(doc.markdown.contains("## 第 2 页"));
    assert!(doc.markdown.contains("Hello page one"));
    assert!(doc.markdown.contains("Second page text"));

    // A PDF with no text at all → scanned → Unsupported.
    let blank = make_pdf(&[""]);
    match conv.convert_bytes(&blank, &hint) {
        Err(KbError::Unsupported(m)) => assert!(m.contains("OCR")),
        other => panic!("expected Unsupported, got {:?}", other.map(|d| d.markdown)),
    }
}
