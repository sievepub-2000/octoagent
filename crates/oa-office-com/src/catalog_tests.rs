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
