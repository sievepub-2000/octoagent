//! Pure background-workflow policy (§11.3).
//!
//! The background driver must never reuse the Office instance the user is working in, must keep
//! every window hidden and must never raise a modal dialog. Those decisions are encoded here as
//! plain functions over `DocKind` so they can be unit-tested without COM: the driver in
//! `crate::driver` only feeds the resulting constants into the object model.
//!
//! Constants follow Microsoft's VBA references:
//! * Word `WdAlertLevel`: `wdAlertsNone = 0`.
//! * Excel `XlAlertResponse`/`XlAutomationSecurity`: `DisplayAlerts` takes `False`.
//! * PowerPoint `PpAlertLevel`: `ppAlertsNone = 1`.
//! * Word `WdSaveOptions`: `wdDoNotSaveChanges = 0`, `wdSaveChanges = -1`.
//! * PowerPoint `Presentations.Add(WithWindow)`: `msoFalse = 0` means "no document window".

use oa_core::DocKind;

/// `wdAlertsNone` / `False` / `ppAlertsNone`: the value each application needs on its
/// `DisplayAlerts` property so that a hidden instance can never pop a modal dialog.
pub(crate) fn alerts_value(kind: DocKind) -> i32 {
    match kind {
        DocKind::Word => 0,
        // Excel's `DisplayAlerts` is an `msoTriState`-like boolean: false is 0.
        DocKind::Excel => 0,
        DocKind::PowerPoint => 1,
    }
}

/// Word's `Documents.Add` takes `Visible` as its 4th argument (`False` = the document window is
/// hidden); foreground keeps Word's default (a visible window), so nothing is passed.
pub(crate) fn word_documents_add_visible_arg(visible: bool) -> Option<i32> {
    (!visible).then_some(0)
}

/// `Presentations.Add(WithWindow)`: with no window the deck is invisible, which is exactly what
/// the background workflow wants. Foreground keeps PowerPoint's own default (a window).
pub(crate) fn ppt_with_window_arg(visible: bool) -> Option<i32> {
    (!visible).then_some(0)
}

/// Word `Document.Close(SaveChanges)`: `wdDoNotSaveChanges = 0`, `wdSaveChanges = -1`.
pub(crate) fn word_close_save_changes(save: bool) -> i32 {
    if save { -1 } else { 0 }
}

/// Word `Application.Quit(SaveChanges)` for a hidden instance we own: never save on the way out,
/// so a forgotten document cannot block shutdown with a dialog.
pub(crate) const WORD_QUIT_SAVE_CHANGES: i32 = 0;

/// Whether the driver may call `Quit` on a cached background instance of `kind`.
///
/// Word and Excel run one process per automation server, so an instance we started is ours to
/// quit. PowerPoint is a single-instance program: quitting it would also close whatever the user
/// has open, so we only quit it when no presentation is left (`Presentations.Count == 0`), which
/// is the documented signal that the process holds nothing of the user's.
pub(crate) fn may_quit_background_app(kind: DocKind, presentations_count: i64) -> bool {
    match kind {
        DocKind::Word | DocKind::Excel => true,
        DocKind::PowerPoint => presentations_count == 0,
    }
}

/// How `Create` should obtain the application object (§11.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Acquisition {
    /// Foreground: reuse the running instance (`GetActiveObject`), starting one only if none runs.
    ReuseRunning,
    /// Background: always a fresh out-of-process instance, never the user's.
    NewHiddenInstance,
}

/// Foreground reuses; background starts its own. This is the whole "don't touch the user's
/// Office" rule in one line.
pub(crate) fn acquisition(background: bool) -> Acquisition {
    if background {
        Acquisition::NewHiddenInstance
    } else {
        Acquisition::ReuseRunning
    }
}

/// Properties to force onto a freshly created background application, in the order they are set.
/// `ScreenUpdating = False` is allowed only where it is documented and only for the two families
/// that benefit from it; PowerPoint has no such property on `Application`.
pub(crate) fn background_app_properties(kind: DocKind) -> Vec<(&'static str, ArgSpec)> {
    let mut out = vec![
        ("Visible", ArgSpec::Bool(false)),
        ("DisplayAlerts", ArgSpec::Int(alerts_value(kind))),
    ];
    match kind {
        DocKind::Word | DocKind::Excel => out.push(("ScreenUpdating", ArgSpec::Bool(false))),
        DocKind::PowerPoint => {}
    }
    out
}

/// The shape of a property value the driver writes into the object model. Kept separate from
/// `crate::dispatch::Arg` so this module stays free of COM types and testable everywhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArgSpec {
    Bool(bool),
    Int(i32),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alerts_constants_match_the_object_models() {
        assert_eq!(alerts_value(DocKind::Word), 0, "wdAlertsNone");
        assert_eq!(alerts_value(DocKind::Excel), 0, "False");
        assert_eq!(alerts_value(DocKind::PowerPoint), 1, "ppAlertsNone");
    }

    #[test]
    fn background_never_reuses_the_running_instance() {
        assert_eq!(acquisition(false), Acquisition::ReuseRunning);
        assert_eq!(acquisition(true), Acquisition::NewHiddenInstance);
    }

    #[test]
    fn word_close_encodes_save_changes() {
        assert_eq!(word_close_save_changes(false), 0, "wdDoNotSaveChanges");
        assert_eq!(word_close_save_changes(true), -1, "wdSaveChanges");
        assert_eq!(
            WORD_QUIT_SAVE_CHANGES, 0,
            "quitting a hidden instance never saves"
        );
    }

    #[test]
    fn powerpoint_quits_only_when_it_holds_nothing() {
        assert!(may_quit_background_app(DocKind::Word, 9), "Word is ours");
        assert!(may_quit_background_app(DocKind::Excel, 9), "Excel is ours");
        assert!(
            may_quit_background_app(DocKind::PowerPoint, 0),
            "empty deck: safe to quit"
        );
        assert!(
            !may_quit_background_app(DocKind::PowerPoint, 1),
            "a live deck may be the user's"
        );
        assert!(
            !may_quit_background_app(DocKind::PowerPoint, -1),
            "an unreadable count is not zero"
        );
    }

    #[test]
    fn word_documents_add_carries_visible_last() {
        assert_eq!(word_documents_add_visible_arg(false), Some(0), "Visible:=False");
        assert_eq!(
            word_documents_add_visible_arg(true),
            None,
            "foreground keeps Word's default"
        );
    }

    #[test]
    fn powerpoint_creates_windowless_decks_in_background_only() {
        assert_eq!(ppt_with_window_arg(false), Some(0), "msoFalse: no DocumentWindow");
        assert_eq!(
            ppt_with_window_arg(true),
            None,
            "foreground keeps PowerPoint's default"
        );
    }

    #[test]
    fn background_apps_are_hidden_and_silent() {
        let word = background_app_properties(DocKind::Word);
        assert_eq!(word[0], ("Visible", ArgSpec::Bool(false)));
        assert_eq!(word[1], ("DisplayAlerts", ArgSpec::Int(0)));
        assert!(word.contains(&("ScreenUpdating", ArgSpec::Bool(false))));

        let excel = background_app_properties(DocKind::Excel);
        assert!(excel.contains(&("ScreenUpdating", ArgSpec::Bool(false))));
        assert!(excel.contains(&("DisplayAlerts", ArgSpec::Int(0))));

        let ppt = background_app_properties(DocKind::PowerPoint);
        assert!(ppt.contains(&("DisplayAlerts", ArgSpec::Int(1))));
        assert!(
            !ppt.iter().any(|(name, _)| *name == "ScreenUpdating"),
            "PowerPoint has no ScreenUpdating"
        );
    }
}
