//! Files written by real programs, read and checked by `oa_tools::files`.
//!
//! Put a `.docx`, `.rtf` and `.pdf` saved by Word (or WPS) into a folder, then
//! `$env:OA_FILES_SAMPLES='<folder>'; cargo test -p oa-tools --test files_live -- --ignored --nocapture`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use oa_tools::files;

#[test]
#[ignore = "needs files saved by Word in OA_FILES_SAMPLES"]
fn files_saved_by_word_read_and_check_out() {
    let dir = std::path::PathBuf::from(std::env::var("OA_FILES_SAMPLES").expect("OA_FILES_SAMPLES"));
    let mut seen = 0;
    for entry in std::fs::read_dir(&dir).expect("dir").flatten() {
        let p = entry.path();
        let v = files::verify_output(&p).unwrap_or_else(|e| panic!("{e}"));
        println!("{}: {v:?}", p.display());
        let bytes = std::fs::read(&p).expect("read");
        match files::kind_of(&p) {
            files::FileKind::Rtf => {
                let text = files::rtf::to_text(&bytes).expect("rtf");
                println!("rtf text: {text:?}");
                assert!(text.contains("第二页内容"), "{text}");
                seen += 1;
            }
            files::FileKind::Pdf => {
                let pages = files::pdf::page_texts(&bytes).expect("pdf");
                println!("pdf pages: {pages:?}");
                assert!(pages.iter().any(|t| t.contains("第二页内容")), "{pages:?}");
                let (out, left) = files::pdf::edit(
                    &bytes,
                    &[files::pdf::PdfOp::Rotate {
                        pages: vec![],
                        degrees: 90,
                    }],
                )
                .expect("rotate");
                assert_eq!(left, pages.len());
                assert!(out.starts_with(b"%PDF-"));
                seen += 1;
            }
            _ => {}
        }
    }
    assert!(seen >= 2, "an .rtf and a .pdf are needed");
}
