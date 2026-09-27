//! Adapts `oa_i18n::I18n` to the UI's [`oa_ui::i18n::Translator`] (ADR-0001).

use std::sync::Arc;

use oa_i18n::I18n;

/// Shared translator handed to every panel and to the tray.
#[derive(Clone)]
pub struct Tr(pub Arc<I18n>);

impl oa_ui::i18n::Translator for Tr {
    fn tr(&self, msgid: &str) -> String {
        self.0.tr(msgid)
    }

    fn trc(&self, ctx: &str, msgid: &str) -> String {
        self.0.trc(ctx, msgid)
    }

    fn trn(&self, singular: &str, plural: &str, n: u64) -> String {
        self.0.trn(singular, plural, n)
    }

    fn locale(&self) -> String {
        self.0.locale()
    }

    fn revision(&self) -> u32 {
        self.0.revision()
    }
}

/// Resolve `general.language` (`"system"` or a locale) onto the catalog, falling back to the
/// system locale when the configured language is not installed. Returns the locale in effect.
pub fn apply_language(i18n: &I18n, configured: &str) -> String {
    if i18n.set_locale(configured).is_err() {
        tracing::warn!(
            configured,
            "configured language is not installed; using the system locale"
        );
        let _ = i18n.set_locale("system");
    }
    i18n.locale()
}
