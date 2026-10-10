//! The support matrix of `oa_office::catalog` against the drivers (callpaths "Per-app tool
//! schemas"): the per-program tool schemas and `document.capabilities` are generated from the
//! matrix, so it must name exactly the operations each driver carries out. The drivers' own
//! refusal predicates are pure functions, so this needs no Office.
#![allow(clippy::panic)]

use oa_core::DocKind;
use oa_office::EditOp;
use oa_office::catalog::{OP_EXAMPLES, OPS};

/// One parsed example of every operation.
fn one_of_each() -> Vec<EditOp> {
    OPS.iter()
        .map(|entry| {
            let (_, text) = OP_EXAMPLES
                .iter()
                .find(|(n, _)| *n == entry.name)
                .unwrap_or_else(|| panic!("{} has no example", entry.name));
            serde_json::from_str(text).unwrap_or_else(|e| panic!("{text}: {e}"))
        })
        .collect()
}

fn listed(op: &EditOp, kind: DocKind) -> bool {
    OPS.iter()
        .find(|e| e.name == op.tag())
        .is_some_and(|e| e.programs.contains(&kind))
}

#[test]
fn the_catalog_lists_exactly_the_operations_word_carries_out() {
    for op in one_of_each() {
        assert_eq!(
            crate::word_edit::word_supports(&op),
            listed(&op, DocKind::Word),
            "{}",
            op.tag()
        );
    }
}

#[test]
fn the_catalog_lists_exactly_the_operations_excel_carries_out() {
    for op in one_of_each() {
        assert_eq!(
            crate::excel_edit::excel_lacks(&op).is_none(),
            listed(&op, DocKind::Excel),
            "{}",
            op.tag()
        );
    }
}

/// The catalog's Excel targets are exactly the ones the Excel driver lets through.
#[test]
fn the_catalog_lists_exactly_the_targets_excel_resolves() {
    let samples = [
        serde_json::json!({ "target": "selection" }),
        serde_json::json!({ "target": "paragraphs", "from": 1, "to": 2 }),
        serde_json::json!({ "target": "document" }),
        serde_json::json!({ "target": "find", "text": "合计" }),
        serde_json::json!({ "target": "range", "address": "A1:B2" }),
        serde_json::json!({ "target": "shape", "slide": 1, "shape": 1 }),
        serde_json::json!({ "target": "slide", "index": 1 }),
        serde_json::json!({ "target": "text", "in": { "target": "range", "address": "B3" }, "find": { "text": "x" } }),
    ];
    let listed = oa_office::catalog::targets_for(Some(DocKind::Excel));
    let mut kinds = Vec::new();
    for sample in samples {
        let target: oa_office::Target =
            serde_json::from_value(sample.clone()).unwrap_or_else(|e| panic!("{sample}: {e}"));
        kinds.push(target.kind());
        assert_eq!(
            crate::excel_format::check_target(&target).is_ok(),
            listed.contains(&target.kind()),
            "{sample}"
        );
    }
    for name in oa_office::catalog::targets_for(None) {
        assert!(kinds.contains(&name), "no sample of the {name} target");
    }
}

#[test]
fn the_catalog_lists_exactly_the_operations_powerpoint_carries_out() {
    for op in one_of_each() {
        assert_eq!(
            crate::ppt_batch::unsupported(&op).is_none(),
            listed(&op, DocKind::PowerPoint),
            "{}",
            op.tag()
        );
    }
}
