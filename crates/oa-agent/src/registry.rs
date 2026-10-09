//! Tool registry (§10.4): name index + per-app filtering.
//!
//! The model only sees the tools relevant to the currently attached app so
//! that small models stay focused and the prompt prefix stays cacheable.

use std::sync::Arc;

use crate::{AppMask, Tool};

/// Map an [`oa_core::AppKind`] to the [`AppMask`] bit used to filter tools.
///
/// Word/WpsWriter → WORD, Excel/WpsSheets → EXCEL,
/// PowerPoint/WpsPresentation → PPT, anything else (or no attachment) → OTHER.
pub fn mask_for(app: Option<oa_core::AppKind>) -> AppMask {
    match app {
        Some(oa_core::AppKind::Word) | Some(oa_core::AppKind::WpsWriter) => AppMask::WORD,
        Some(oa_core::AppKind::Excel) | Some(oa_core::AppKind::WpsSheets) => AppMask::EXCEL,
        Some(oa_core::AppKind::PowerPoint) | Some(oa_core::AppKind::WpsPresentation) => AppMask::PPT,
        _ => AppMask::OTHER,
    }
}

/// Registry of all known tools, indexed by name.
#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: Vec<Arc<dyn Tool>>,
}

impl ToolRegistry {
    /// Empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a tool. A later registration with the same name replaces the
    /// earlier one (with a warning).
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        let name = tool.name();
        if let Some(existing) = self.tools.iter().position(|t| t.name() == name) {
            tracing::warn!(
                tool = name,
                "tool name collision: replacing previous registration"
            );
            self.tools[existing] = tool;
        } else {
            self.tools.push(tool);
        }
    }

    /// Every registered tool, in registration order, regardless of app.
    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn Tool>> {
        self.tools.iter()
    }

    /// Look up a tool by exact name.
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.iter().find(|t| t.name() == name).cloned()
    }

    /// Tools offered to the model for the attached app (§10.4: filtered to
    /// keep small models focused). A tool is available when its app mask
    /// intersects the attached app's mask, or when it is `ALWAYS` offered.
    ///
    /// Results are sorted by name so the prompt prefix stays stable for
    /// server-side prefix caching (§10.6).
    pub fn available(&self, app: Option<oa_core::AppKind>) -> Vec<Arc<dyn Tool>> {
        let mask = mask_for(app);
        let mut out: Vec<Arc<dyn Tool>> = self
            .tools
            .iter()
            .filter(|t| t.apps() == AppMask::ALWAYS || t.apps().intersects(mask))
            .cloned()
            .collect();
        out.sort_by_key(|t| t.name());
        out
    }

    /// Tool specs (name/description/schema) for the model, in the same order
    /// as [`Self::available`]; each schema is the one for the attached app
    /// ([`Tool::schema_for`]).
    pub fn specs(&self, app: Option<oa_core::AppKind>) -> Vec<oa_llm::ToolSpec> {
        self.available(app)
            .into_iter()
            .map(|t| oa_llm::ToolSpec {
                name: t.name().to_string(),
                description: t.description().to_string(),
                parameters: t.schema_for(app),
            })
            .collect()
    }

    /// Names of the available tools, in the same order as [`Self::available`].
    pub fn names(&self, app: Option<oa_core::AppKind>) -> Vec<&'static str> {
        self.available(app).into_iter().map(|t| t.name()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Risk, ToolContext, ToolError, ToolOutput};
    use std::pin::Pin;
    use std::sync::Arc;

    /// Minimal fake tool for registry tests.
    struct FakeTool {
        name: &'static str,
        apps: AppMask,
    }

    impl FakeTool {
        fn new(name: &'static str, apps: AppMask) -> Arc<Self> {
            Arc::new(Self { name, apps })
        }
    }

    impl Tool for FakeTool {
        fn name(&self) -> &'static str {
            self.name
        }
        fn description(&self) -> &'static str {
            "fake tool for tests"
        }
        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }
        fn apps(&self) -> AppMask {
            self.apps
        }
        fn risk(&self, _args: &serde_json::Value) -> Risk {
            Risk::Read
        }
        fn title(&self, _args: &serde_json::Value) -> String {
            self.name.to_string()
        }
        fn run<'a>(
            &'a self,
            _ctx: &'a ToolContext,
            _args: serde_json::Value,
        ) -> Pin<Box<dyn std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
            Box::pin(async {
                Ok(ToolOutput {
                    content: "ok".into(),
                    summary: "ok".into(),
                    undo: None,
                    snapshot: None,
                })
            })
        }
    }

    fn registry_with(tools: &[(&'static str, AppMask)]) -> ToolRegistry {
        let mut r = ToolRegistry::new();
        for &(name, apps) in tools {
            r.register(FakeTool::new(name, apps));
        }
        r
    }

    #[test]
    fn mask_for_app_kinds() {
        assert_eq!(mask_for(Some(oa_core::AppKind::Word)), AppMask::WORD);
        assert_eq!(mask_for(Some(oa_core::AppKind::WpsWriter)), AppMask::WORD);
        assert_eq!(mask_for(Some(oa_core::AppKind::Excel)), AppMask::EXCEL);
        assert_eq!(mask_for(Some(oa_core::AppKind::WpsSheets)), AppMask::EXCEL);
        assert_eq!(mask_for(Some(oa_core::AppKind::PowerPoint)), AppMask::PPT);
        assert_eq!(mask_for(Some(oa_core::AppKind::WpsPresentation)), AppMask::PPT);
        assert_eq!(mask_for(Some(oa_core::AppKind::Browser)), AppMask::OTHER);
        assert_eq!(mask_for(Some(oa_core::AppKind::Other)), AppMask::OTHER);
        assert_eq!(mask_for(None), AppMask::OTHER);
    }

    #[test]
    fn available_filters_by_attached_app() {
        let r = registry_with(&[
            ("word.write_text", AppMask::WORD),
            ("excel.write_range", AppMask::EXCEL),
            ("context.get", AppMask::ALWAYS),
        ]);
        let names = r.names(Some(oa_core::AppKind::Word));
        assert_eq!(names, vec!["context.get", "word.write_text"]);
    }

    #[test]
    fn available_unattached_shows_always_and_other() {
        let r = registry_with(&[
            ("word.write_text", AppMask::WORD),
            ("pdf.read_pages", AppMask::OTHER),
            ("context.get", AppMask::ALWAYS),
        ]);
        let names = r.names(None);
        assert_eq!(names, vec!["context.get", "pdf.read_pages"]);
    }

    #[test]
    fn available_multi_app_tool_matches_either() {
        let mask = AppMask::WORD.or(AppMask::EXCEL);
        let r = registry_with(&[("office.describe", mask)]);
        assert_eq!(r.names(Some(oa_core::AppKind::Word)), vec!["office.describe"]);
        assert_eq!(r.names(Some(oa_core::AppKind::Excel)), vec!["office.describe"]);
        assert!(r.names(Some(oa_core::AppKind::PowerPoint)).is_empty());
    }

    #[test]
    fn available_sorted_by_name() {
        let r = registry_with(&[
            ("word.zeta", AppMask::WORD),
            ("word.alpha", AppMask::WORD),
            ("word.mid", AppMask::WORD),
        ]);
        assert_eq!(
            r.names(Some(oa_core::AppKind::Word)),
            vec!["word.alpha", "word.mid", "word.zeta"]
        );
    }

    #[test]
    fn register_replaces_same_name() {
        let mut r = ToolRegistry::new();
        r.register(FakeTool::new("word.write_text", AppMask::WORD));
        r.register(FakeTool::new("word.write_text", AppMask::WORD.or(AppMask::EXCEL)));
        assert_eq!(r.available(Some(oa_core::AppKind::Word)).len(), 1);
        // The later registration wins: now visible for Excel too.
        assert_eq!(r.available(Some(oa_core::AppKind::Excel)).len(), 1);
        assert_eq!(
            r.get("word.write_text").expect("present").apps(),
            AppMask::WORD.or(AppMask::EXCEL)
        );
    }

    #[test]
    fn get_unknown_returns_none() {
        let r = ToolRegistry::new();
        assert!(r.get("nope").is_none());
    }

    #[test]
    fn specs_match_available() {
        let r = registry_with(&[
            ("word.write_text", AppMask::WORD),
            ("excel.write_range", AppMask::EXCEL),
        ]);
        let specs = r.specs(Some(oa_core::AppKind::Word));
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "word.write_text");
        assert_eq!(specs[0].description, "fake tool for tests");
        assert_eq!(
            specs[0].parameters,
            serde_json::json!({"type": "object", "properties": {}})
        );
    }
}
