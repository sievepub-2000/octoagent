//! `diagram.render` as an agent tool.

use std::{future::Future, pin::Pin, sync::Arc};

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use serde::Deserialize;

use crate::{Diagram, DiagramError, Diagrams, Format};

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RenderArgs {
    /// The diagram to draw.
    pub(crate) spec: Diagram,
    /// Output format (default png).
    #[serde(default)]
    pub(crate) format: Format,
    /// File name without extension (default: the title).
    #[serde(default)]
    pub(crate) name: Option<String>,
}

/// `diagram.render`: draws a graph, sequence diagram or chart and saves it as an image file.
pub struct DiagramRender(pub Arc<Diagrams>);

fn repair_text(issues: &[crate::Issue]) -> String {
    let mut text = format!(
        "The diagram spec has {} problem(s). Fix all of them and call diagram.render again:",
        issues.len()
    );
    for issue in issues {
        text.push_str("\n- ");
        text.push_str(&issue.to_string());
    }
    text
}

fn kind_name(args: &serde_json::Value) -> &'static str {
    match args.pointer("/spec/kind").and_then(|v| v.as_str()) {
        Some("sequence") => "sequence diagram",
        Some("chart") => "chart",
        _ => "diagram",
    }
}

impl Tool for DiagramRender {
    fn name(&self) -> &'static str {
        "diagram.render"
    }

    fn description(&self) -> &'static str {
        "Draw a diagram or chart and save it as an image file (returns its path; insert it into the \
         document with the document tools). kind=graph for flowcharts, architecture and data flow \
         (nodes with shapes box/round/diamond/cylinder/ellipse, edges, optional groups; laid out \
         automatically), kind=sequence for interactions over time, kind=chart for bar/line/pie. \
         If the spec breaks a rule you get every problem with a fix; correct them all and call again. \
         Example: {\"spec\":{\"kind\":\"graph\",\"nodes\":[{\"id\":\"a\",\"label\":\"用户\",\"shape\":\"ellipse\"},\
         {\"id\":\"b\",\"label\":\"网站\"}],\"edges\":[{\"from\":\"a\",\"to\":\"b\",\"label\":\"访问\"}]}}"
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(RenderArgs)).unwrap_or_default()
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    /// Writes only a new file inside the app's own output folder; never touches user files.
    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }

    fn title(&self, args: &serde_json::Value) -> String {
        match args.pointer("/spec/title").and_then(|v| v.as_str()) {
            Some(title) => oa_i18n::tf(
                "Drawing a {}: {}",
                &[
                    &oa_i18n::t(kind_name(args)),
                    &title.chars().take(30).collect::<String>(),
                ],
            ),
            None => oa_i18n::tf("Drawing a {}", &[&oa_i18n::t(kind_name(args))]),
        }
    }

    fn run<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args: RenderArgs = serde_json::from_value(args).map_err(|e| {
                ToolError::InvalidArgs(format!("{e}. Check field names and values against the schema."))
            })?;
            let diagrams = self.0.clone();
            let saved = tokio::task::spawn_blocking(move || {
                diagrams.save(&args.spec, args.format, args.name.as_deref())
            })
            .await
            .map_err(|e| ToolError::Fatal(format!("diagram renderer stopped: {e}")))?
            .map_err(|e| match e {
                DiagramError::Invalid(issues) => ToolError::InvalidArgs(repair_text(&issues)),
                DiagramError::Io { .. } => ToolError::Retryable(e.to_string()),
                other => ToolError::Fatal(other.to_string()),
            })?;
            let file = saved
                .path
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok(ToolOutput {
                content: serde_json::json!({
                    "path": saved.path.display().to_string(),
                    "format": saved.format,
                    "width": saved.width,
                    "height": saved.height,
                })
                .to_string(),
                summary: oa_i18n::tf(
                    "Drew a {}×{} picture: {}",
                    &[
                        &saved.width.to_string(),
                        &saved.height.to_string(),
                        &file.to_string(),
                    ],
                ),
                undo: None,
                snapshot: None,
            })
        })
    }
}
