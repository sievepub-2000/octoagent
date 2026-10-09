//! `office.describe` — ask Office itself what an object offers or what an enumeration's values
//! are, from its type library, before writing a macro or an object-model call (F2).
//!
//! Answers are cached on disk per application and Office version (`<cache>/office-types/`): the
//! first answer of a run confirms the version live, later ones for the same question are read
//! from the cache while that version holds, and a different version replaces the file.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use oa_core::AppKind;
use oa_office::{OfficeRequest, OfficeResponse, OmTypeDoc};
use serde::{Deserialize, Serialize};

use crate::document::{current, parse_args, schema_of, submit};

/// Members listed at most, so a big object (Word's `Document` has ~400) stays readable.
const MAX_MEMBERS: usize = 160;

/// `office.describe`
pub struct OfficeDescribe;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct DescribeArgs {
    /// Object path from the attached document, e.g. "Slides(1).TimeLine.MainSequence",
    /// "Paragraphs(1).Range", "Application". Empty = the document itself.
    #[serde(default)]
    object: Option<String>,
    /// Enumeration name, e.g. "MsoAnimEffect", "PpEntryEffect", "WdColorIndex", "XlChartType".
    /// Given instead of `object`.
    #[serde(default)]
    r#enum: Option<String>,
    /// Only members whose name contains this text (case-insensitive), e.g. "Fade".
    #[serde(default)]
    filter: Option<String>,
}

/// The cache for one application: its Office version and the answers keyed by question.
#[derive(Debug, Default, Serialize, Deserialize)]
struct CacheFile {
    version: String,
    entries: BTreeMap<String, OmTypeDoc>,
}

/// Versions confirmed live in this run, per application: a cached answer is used only for these.
static CONFIRMED: Mutex<Option<HashMap<AppKind, String>>> = Mutex::new(None);

fn confirmed(app: AppKind) -> Option<String> {
    CONFIRMED.lock().ok()?.as_ref()?.get(&app).cloned()
}

fn confirm(app: AppKind, version: &str) {
    if let Ok(mut g) = CONFIRMED.lock() {
        g.get_or_insert_with(HashMap::new).insert(app, version.to_owned());
    }
}

fn cache_path(dir: &Path, app: AppKind) -> PathBuf {
    let name = serde_json::to_value(app)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "office".into());
    dir.join(format!("{name}.json"))
}

fn cache_dir() -> Option<PathBuf> {
    oa_config::Paths::resolve()
        .ok()
        .map(|p| p.cache_dir.join("office-types"))
}

fn read_cache(file: &Path) -> CacheFile {
    std::fs::read(file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// A cached answer to `key`, when the cache holds the version confirmed this run.
fn lookup(file: &Path, version: Option<&str>, key: &str) -> Option<OmTypeDoc> {
    let version = version?;
    let cache = read_cache(file);
    (cache.version == version)
        .then(|| cache.entries.get(key).cloned())
        .flatten()
}

/// Stores `doc` under `key`; a different version starts the file over.
fn store(file: &Path, key: &str, doc: &OmTypeDoc) {
    let mut cache = read_cache(file);
    if cache.version != doc.version {
        cache = CacheFile {
            version: doc.version.clone(),
            entries: BTreeMap::new(),
        };
    }
    cache.entries.insert(key.to_owned(), doc.clone());
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(bytes) = serde_json::to_vec(&cache) {
        let _ = std::fs::write(file, bytes);
    }
}

/// The question as the driver takes it: `enum:<Name>` or an object path.
fn question(args: &DescribeArgs) -> Result<String, ToolError> {
    match (
        args.r#enum.as_deref().map(str::trim),
        args.object.as_deref().map(str::trim),
    ) {
        (Some(e), None) if !e.is_empty() => Ok(format!("enum:{e}")),
        (None, o) => Ok(o.unwrap_or_default().to_owned()),
        (Some(_), Some(_)) => Err(ToolError::Retryable(
            "Give either `object` or `enum`, not both.".into(),
        )),
        (Some(_), None) => Err(ToolError::Retryable(
            "`enum` is empty; name the enumeration.".into(),
        )),
    }
}

/// Plain text for the model: one line per member.
fn render(doc: &OmTypeDoc, filter: Option<&str>) -> String {
    let needle = filter.map(str::to_lowercase).filter(|f| !f.is_empty());
    let hits: Vec<_> = doc
        .members
        .iter()
        .filter(|m| needle.as_ref().is_none_or(|n| m.name.to_lowercase().contains(n)))
        .collect();
    let mut out = format!("{} (Office {})", doc.type_name, doc.version);
    if let Some(n) = &needle {
        out.push_str(&format!(" — members matching \"{n}\""));
    }
    out.push('\n');
    for m in hits.iter().take(MAX_MEMBERS) {
        let line = if m.kind == "const" {
            format!("{} = {}", m.name, m.returns)
        } else {
            let params = if m.kind == "method" || !m.params.is_empty() {
                format!("({})", m.params.join(", "))
            } else {
                String::new()
            };
            let returns = if m.returns.is_empty() {
                String::new()
            } else {
                format!(" As {}", m.returns)
            };
            format!("{} {}{params}{returns}", m.kind, m.name)
        };
        out.push_str(&line);
        if !m.doc.is_empty() {
            out.push_str(" — ");
            out.push_str(&m.doc);
        }
        out.push('\n');
    }
    if hits.len() > MAX_MEMBERS {
        out.push_str(&format!(
            "… {} more; narrow with `filter`.\n",
            hits.len() - MAX_MEMBERS
        ));
    }
    if hits.is_empty() {
        out.push_str("(no members match)\n");
    }
    out
}

impl Tool for OfficeDescribe {
    fn name(&self) -> &'static str {
        "office.describe"
    }

    fn description(&self) -> &'static str {
        "Look up, in the attached Office application's own type library, what an object offers \
         (methods and properties with parameters and types; optional parameters in brackets) or \
         the numeric values of an enumeration. Use it before writing a macro or an office.invoke \
         call instead of guessing member names or constants. Read-only. Examples: \
         {\"enum\":\"MsoAnimEffect\",\"filter\":\"fade\"}, \
         {\"object\":\"Slides(1).TimeLine.MainSequence\"}, {\"object\":\"\",\"filter\":\"save\"}"
    }

    fn schema(&self) -> serde_json::Value {
        schema_of::<DescribeArgs>()
    }

    fn check(&self, args: &serde_json::Value) -> Result<(), ToolError> {
        question(&parse_args::<DescribeArgs>(args.clone())?).map(drop)
    }

    fn apps(&self) -> AppMask {
        AppMask::WORD.or(AppMask::EXCEL).or(AppMask::PPT)
    }

    fn risk(&self, _args: &serde_json::Value) -> Risk {
        Risk::Read
    }

    fn title(&self, args: &serde_json::Value) -> String {
        match args.get("enum").and_then(|v| v.as_str()) {
            Some(e) => oa_i18n::tf("Looking up the enumeration {}", &[e]),
            None => oa_i18n::t("Looking up an object's members"),
        }
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolContext,
        args: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let args = parse_args::<DescribeArgs>(args)?;
            let key = question(&args)?;
            let doc = current(ctx)?;
            let file = cache_dir().map(|d| cache_path(&d, doc.app));
            let cached = file
                .as_deref()
                .and_then(|f| lookup(f, confirmed(doc.app).as_deref(), &key));
            let described = match cached {
                Some(d) => d,
                None => {
                    let reply = submit(
                        ctx,
                        OfficeRequest::Describe {
                            session: doc.session,
                            type_name: key.clone(),
                        },
                    )
                    .await?;
                    let OfficeResponse::Described(d) = reply else {
                        return Err(ToolError::Fatal("unexpected reply from the Office driver".into()));
                    };
                    confirm(doc.app, &d.version);
                    if let Some(f) = &file {
                        store(f, &key, &d);
                    }
                    d
                }
            };
            Ok(ToolOutput {
                content: render(&described, args.filter.as_deref()),
                summary: oa_i18n::tf(
                    "{}: {} members",
                    &[&described.type_name, &described.members.len().to_string()],
                ),
                undo: None,
                snapshot: None,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oa_office::OmMemberDoc;

    fn member(name: &str, kind: &str, returns: &str) -> OmMemberDoc {
        OmMemberDoc {
            name: name.into(),
            kind: kind.into(),
            params: Vec::new(),
            returns: returns.into(),
            doc: String::new(),
        }
    }

    fn doc(version: &str) -> OmTypeDoc {
        OmTypeDoc {
            type_name: "MsoAnimEffect".into(),
            members: vec![
                member("msoAnimEffectFade", "const", "10"),
                member("msoAnimEffectFly", "const", "2"),
            ],
            version: version.into(),
        }
    }

    #[test]
    fn question_takes_one_of_object_or_enum() {
        let q = |o: Option<&str>, e: Option<&str>| {
            question(&DescribeArgs {
                object: o.map(Into::into),
                r#enum: e.map(Into::into),
                filter: None,
            })
        };
        assert_eq!(q(None, Some(" MsoAnimEffect ")).unwrap(), "enum:MsoAnimEffect");
        assert_eq!(q(Some("Slides(1)"), None).unwrap(), "Slides(1)");
        assert_eq!(q(None, None).unwrap(), "");
        assert!(q(Some("x"), Some("y")).is_err());
        assert!(q(None, Some("  ")).is_err());
    }

    #[test]
    fn render_lists_constants_and_filters() {
        let text = render(&doc("16.0"), Some("FADE"));
        assert!(text.contains("msoAnimEffectFade = 10"), "{text}");
        assert!(!text.contains("Fly"), "{text}");
        let mut obj = doc("16.0");
        obj.members = vec![OmMemberDoc {
            name: "AddEffect".into(),
            kind: "method".into(),
            params: vec!["Shape As Shape".into(), "[effectId As MsoAnimEffect]".into()],
            returns: "Effect".into(),
            doc: String::new(),
        }];
        assert!(
            render(&obj, None)
                .contains("method AddEffect(Shape As Shape, [effectId As MsoAnimEffect]) As Effect")
        );
    }

    #[test]
    fn cache_holds_only_the_confirmed_version() {
        let dir = tempfile::tempdir().unwrap();
        let file = cache_path(dir.path(), AppKind::PowerPoint);
        assert!(file.ends_with("power_point.json"));
        store(&file, "enum:MsoAnimEffect", &doc("16.0"));
        assert!(
            lookup(&file, None, "enum:MsoAnimEffect").is_none(),
            "unconfirmed version"
        );
        assert_eq!(
            lookup(&file, Some("16.0"), "enum:MsoAnimEffect").unwrap(),
            doc("16.0")
        );
        assert!(lookup(&file, Some("17.0"), "enum:MsoAnimEffect").is_none());
        store(&file, "Slides(1)", &doc("17.0"));
        assert!(
            lookup(&file, Some("17.0"), "enum:MsoAnimEffect").is_none(),
            "old version dropped"
        );
        assert!(lookup(&file, Some("17.0"), "Slides(1)").is_some());
    }
}
