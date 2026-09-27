//! Binds the Slint `I18n` global (ADR-0001) to a translator.
//!
//! `oa-ui` does not depend on `oa-i18n`; the application implements [`Translator`] for its
//! catalog. Every root component instance (each panel window, the tray) has its own globals,
//! so [`bind`] must be called once per instance, and [`refresh`] after a language change.

use std::rc::Rc;

use slint::{ComponentHandle, Global, SharedString};

use crate::I18n;

/// Source of translated strings. msgids are the English source strings used in `.slint`.
pub trait Translator {
    /// Translate without context; fall back to `msgid`.
    fn tr(&self, msgid: &str) -> String;
    /// Translate with `msgctxt`.
    fn trc(&self, ctx: &str, msgid: &str) -> String;
    /// Plural form for `n`.
    fn trn(&self, singular: &str, plural: &str, n: u64) -> String;
    /// Current BCP 47 locale.
    fn locale(&self) -> String;
    /// Monotonic revision, bumped on every language switch / pack change.
    fn revision(&self) -> u32;
}

/// Replace `{0}` / `{1}` / `{n}` placeholders.
pub fn format(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = template.to_owned();
    for (k, v) in args {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

/// Install the translation callbacks on one component instance.
pub fn bind<C>(component: &C, t: Rc<dyn Translator>)
where
    C: ComponentHandle,
    for<'a> I18n<'a>: Global<'a, C>,
{
    bind_global(&component.global::<I18n>(), t);
}

/// Same as [`bind`], for component types that are not `ComponentHandle` (the tray icon):
/// `oa_ui::i18n::bind_global(&tray.global::<oa_ui::I18n>(), translator)`.
pub fn bind_global(g: &I18n<'_>, t: Rc<dyn Translator>) {
    let t1 = t.clone();
    g.on_tr(move |msgid, _| SharedString::from(t1.tr(&msgid)));
    let t2 = t.clone();
    g.on_trc(move |ctx, msgid, _| SharedString::from(t2.trc(&ctx, &msgid)));
    let t3 = t.clone();
    g.on_trf(move |msgid, a0, _| SharedString::from(format(&t3.tr(&msgid), &[("0", &a0)])));
    let t4 = t.clone();
    g.on_trf2(move |msgid, a0, a1, _| SharedString::from(format(&t4.tr(&msgid), &[("0", &a0), ("1", &a1)])));
    let t5 = t.clone();
    g.on_trn(move |singular, plural, n, _| {
        let n = u64::try_from(n).unwrap_or(0);
        SharedString::from(format(&t5.trn(&singular, &plural, n), &[("n", &n.to_string())]))
    });
    refresh_global(g, t.as_ref());
}

/// Push locale + revision so every `I18n.tr(…, I18n.rev)` binding re-evaluates.
pub fn refresh<C>(component: &C, t: &dyn Translator)
where
    C: ComponentHandle,
    for<'a> I18n<'a>: Global<'a, C>,
{
    refresh_global(&component.global::<I18n>(), t);
}

/// [`refresh`] for component types that are not `ComponentHandle` (the tray icon).
pub fn refresh_global(g: &I18n<'_>, t: &dyn Translator) {
    g.set_locale(SharedString::from(t.locale()));
    g.set_rev(i32::try_from(t.revision()).unwrap_or(i32::MAX));
}

#[cfg(test)]
mod tests {
    use super::format;

    #[test]
    fn placeholders_are_replaced() {
        assert_eq!(
            format("Docked: {0} · {1}", &[("0", "Word"), ("1", "a.docx")]),
            "Docked: Word · a.docx"
        );
        assert_eq!(format("{n} pages", &[("n", "3")]), "3 pages");
        assert_eq!(format("no placeholder", &[("0", "x")]), "no placeholder");
    }
}
