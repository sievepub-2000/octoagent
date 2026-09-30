//! `m365.*`, `sharepoint.*` and `planner.*` agent tools.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use oa_agent::{AppMask, Risk, Tool, ToolContext, ToolError, ToolOutput};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::{M365, M365Error, SignInState, path_segments, segment};

type ToolFuture<'a> = Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>>;

/// Largest file sharepoint.download fetches / sharepoint.upload sends in one request.
const MAX_DOWNLOAD: u64 = 200 * 1_048_576;
const MAX_UPLOAD: u64 = 100 * 1_048_576;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    SignIn,
    Status,
    SignOut,
    SearchSites,
    ListFiles,
    Download,
    Upload,
    ListLists,
    ListItems,
    ListPlans,
    ListTasks,
    MyTasks,
    CreateTask,
    UpdateTask,
}

struct Def {
    kind: Kind,
    name: &'static str,
    description: &'static str,
    title: &'static str,
    risk: Risk,
    schema: fn() -> Value,
    untrusted: bool,
}

fn schema_of<T: schemars::JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or_default()
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchSitesArgs {
    /// Words in the site's name or description.
    query: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListFilesArgs {
    /// Site id from sharepoint.search_sites.
    site_id: String,
    /// Folder inside the site's document library, e.g. "Reports/2026" (default: the top).
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct DownloadArgs {
    /// drive_id and item_id from sharepoint.list_files.
    drive_id: String,
    item_id: String,
    /// File name to save as (default: the name in SharePoint).
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct UploadArgs {
    /// Site id from sharepoint.search_sites.
    site_id: String,
    /// Absolute path of the local file to upload.
    local_path: String,
    /// Folder inside the site's document library (default: the top). An existing file with the
    /// same name is never overwritten.
    #[serde(default)]
    folder: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SiteArgs {
    /// Site id from sharepoint.search_sites.
    site_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListItemsArgs {
    site_id: String,
    /// List id from sharepoint.list_lists.
    list_id: String,
    /// Most items (default 50, at most 500).
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct PlanArgs {
    /// Plan id from planner.list_plans.
    plan_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateTaskArgs {
    /// Plan id from planner.list_plans.
    plan_id: String,
    title: String,
    /// Bucket id from planner.list_tasks (default: the plan's first bucket).
    #[serde(default)]
    bucket_id: Option<String>,
    /// Due date, e.g. 2026-10-15.
    #[serde(default)]
    due: Option<String>,
    /// Assign the task to the signed-in user.
    #[serde(default)]
    assign_to_me: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateTaskArgs {
    /// Task id from planner.list_tasks or planner.my_tasks.
    task_id: String,
    #[serde(default)]
    title: Option<String>,
    /// 0 = not started, 50 = in progress, 100 = done.
    #[serde(default)]
    percent_complete: Option<u32>,
    /// Due date, e.g. 2026-10-15.
    #[serde(default)]
    due: Option<String>,
}

const DEFS: &[Def] = &[
    Def {
        kind: Kind::SignIn,
        name: "m365.sign_in",
        description: "Start signing in to Microsoft 365 (work or school account) for the sharepoint.* and planner.* tools. Returns a short code and a web address: tell the user to open the address and enter the code; sign-in completes in the background (check with m365.status). Example: {}",
        title: "Signing in to Microsoft 365",
        risk: Risk::Network,
        schema: schema_of::<NoArgs>,
        untrusted: false,
    },
    Def {
        kind: Kind::Status,
        name: "m365.status",
        description: "Whether the user is signed in to Microsoft 365, waiting for the code to be entered, or signed out. Example: {}",
        title: "Checking the Microsoft 365 sign-in",
        risk: Risk::Read,
        schema: schema_of::<NoArgs>,
        untrusted: false,
    },
    Def {
        kind: Kind::SignOut,
        name: "m365.sign_out",
        description: "Sign out of Microsoft 365 and forget the saved sign-in on this computer. Example: {}",
        title: "Signing out of Microsoft 365",
        risk: Risk::EditDoc,
        schema: schema_of::<NoArgs>,
        untrusted: false,
    },
    Def {
        kind: Kind::SearchSites,
        name: "sharepoint.search_sites",
        description: "Find SharePoint sites the user can open, by words in their name; returns site ids. Example: {\"query\":\"marketing\"}",
        title: "Searching SharePoint sites",
        risk: Risk::Network,
        schema: schema_of::<SearchSitesArgs>,
        untrusted: true,
    },
    Def {
        kind: Kind::ListFiles,
        name: "sharepoint.list_files",
        description: "List the files and folders of a SharePoint site's document library (optionally inside a folder path): name, size, modified, drive_id and item_id. Example: {\"site_id\":\"contoso.sharepoint.com,…\",\"path\":\"Reports/2026\"}",
        title: "Listing SharePoint files",
        risk: Risk::Network,
        schema: schema_of::<ListFilesArgs>,
        untrusted: true,
    },
    Def {
        kind: Kind::Download,
        name: "sharepoint.download",
        description: "Download a SharePoint file into the app's output folder and return its local path (open or read it with the document tools). At most 200 MB. Example: {\"drive_id\":\"b!…\",\"item_id\":\"01AB…\"}",
        title: "Downloading from SharePoint",
        risk: Risk::Network,
        schema: schema_of::<DownloadArgs>,
        untrusted: false,
    },
    Def {
        kind: Kind::Upload,
        name: "sharepoint.upload",
        description: "Upload a local file to a folder of a SharePoint site's document library; an existing file with the same name is never overwritten. The user is asked first. At most 100 MB. Example: {\"site_id\":\"contoso.sharepoint.com,…\",\"local_path\":\"C:\\\\Users\\\\me\\\\Documents\\\\report.docx\",\"folder\":\"Reports\"}",
        title: "Uploading to SharePoint",
        risk: Risk::External,
        schema: schema_of::<UploadArgs>,
        untrusted: false,
    },
    Def {
        kind: Kind::ListLists,
        name: "sharepoint.list_lists",
        description: "List the SharePoint lists of a site (not document libraries): name, id, web address. Example: {\"site_id\":\"contoso.sharepoint.com,…\"}",
        title: "Listing SharePoint lists",
        risk: Risk::Network,
        schema: schema_of::<SiteArgs>,
        untrusted: true,
    },
    Def {
        kind: Kind::ListItems,
        name: "sharepoint.list_items",
        description: "Read the items of a SharePoint list with their column values. Example: {\"site_id\":\"contoso.sharepoint.com,…\",\"list_id\":\"5f1c…\",\"limit\":50}",
        title: "Reading a SharePoint list",
        risk: Risk::Network,
        schema: schema_of::<ListItemsArgs>,
        untrusted: true,
    },
    Def {
        kind: Kind::ListPlans,
        name: "planner.list_plans",
        description: "List the Planner plans the signed-in user belongs to: id and title. Example: {}",
        title: "Listing Planner plans",
        risk: Risk::Network,
        schema: schema_of::<NoArgs>,
        untrusted: true,
    },
    Def {
        kind: Kind::ListTasks,
        name: "planner.list_tasks",
        description: "List the tasks of a Planner plan with their bucket, progress, due date and assignees, and the plan's buckets. Example: {\"plan_id\":\"xqQg…\"}",
        title: "Reading Planner tasks",
        risk: Risk::Network,
        schema: schema_of::<PlanArgs>,
        untrusted: true,
    },
    Def {
        kind: Kind::MyTasks,
        name: "planner.my_tasks",
        description: "List the Planner tasks assigned to the signed-in user across all plans. Example: {}",
        title: "Reading my Planner tasks",
        risk: Risk::Network,
        schema: schema_of::<NoArgs>,
        untrusted: true,
    },
    Def {
        kind: Kind::CreateTask,
        name: "planner.create_task",
        description: "Create a task in a Planner plan (shared with the plan's members), optionally with a bucket, a due date and assigned to the user. Example: {\"plan_id\":\"xqQg…\",\"title\":\"Draft the Q4 budget\",\"due\":\"2026-10-15\",\"assign_to_me\":true}",
        title: "Creating a Planner task",
        risk: Risk::External,
        schema: schema_of::<CreateTaskArgs>,
        untrusted: false,
    },
    Def {
        kind: Kind::UpdateTask,
        name: "planner.update_task",
        description: "Change a Planner task: title, progress (0 / 50 / 100) or due date. Example: {\"task_id\":\"pXq…\",\"percent_complete\":100}",
        title: "Updating a Planner task",
        risk: Risk::External,
        schema: schema_of::<UpdateTaskArgs>,
        untrusted: false,
    },
];

/// Every tool, sharing one client.
pub fn tools(m365: &Arc<M365>) -> Vec<Arc<dyn Tool>> {
    DEFS.iter()
        .map(|def| {
            Arc::new(GraphTool {
                def,
                m365: Arc::clone(m365),
            }) as Arc<dyn Tool>
        })
        .collect()
}

/// Every step-card title msgid (translation completeness test).
pub fn title_msgids() -> Vec<&'static str> {
    DEFS.iter().map(|d| d.title).collect()
}

struct GraphTool {
    def: &'static Def,
    m365: Arc<M365>,
}

fn parse<T: DeserializeOwned>(v: Value) -> Result<T, ToolError> {
    serde_json::from_value(v)
        .map_err(|e| ToolError::InvalidArgs(format!("{e}. Check field names and values against the schema.")))
}

fn tool_error(e: M365Error) -> ToolError {
    match e {
        M365Error::Invalid(m) => ToolError::InvalidArgs(m),
        M365Error::Graph { status, .. } if status == 400 || status == 404 => {
            ToolError::InvalidArgs(e.to_string())
        }
        M365Error::Network(_) | M365Error::Graph { .. } => ToolError::Retryable(e.to_string()),
        M365Error::NotSignedIn | M365Error::NotConfigured | M365Error::SignIn(_) => {
            ToolError::Fatal(e.to_string())
        }
    }
}

/// `YYYY-MM-DD` → Graph's `YYYY-MM-DDT00:00:00Z` (Planner keeps due dates as UTC midnights).
pub(crate) fn due_date(s: &str) -> Result<String, M365Error> {
    let d = s.trim();
    let d = d.get(..10).unwrap_or(d);
    let ok = d.len() == 10
        && d.as_bytes()[4] == b'-'
        && d.as_bytes()[7] == b'-'
        && d.chars()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if !ok {
        return Err(M365Error::Invalid(format!(
            "due date '{s}' must look like 2026-10-15"
        )));
    }
    Ok(format!("{d}T00:00:00Z"))
}

fn pick(v: &Value, keys: &[&str]) -> Value {
    let mut out = serde_json::Map::new();
    for k in keys {
        if let Some(x) = v.get(*k).filter(|x| !x.is_null()) {
            out.insert((*k).to_owned(), x.clone());
        }
    }
    Value::Object(out)
}

/// A file name that is safe on Windows and does not overwrite what is there.
pub(crate) fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').trim().to_owned();
    if cleaned.is_empty() {
        return "download".into();
    }
    // `CON.docx`, `nul.txt`, ... name devices on Windows, in any folder.
    let stem = cleaned.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit() && c != '0'));
    if reserved { format!("_{cleaned}") } else { cleaned }
}

fn unique_path(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_owned(), format!(".{e}")),
        _ => (name.to_owned(), String::new()),
    };
    (2..10_000)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

impl GraphTool {
    async fn exec(&self, ctx: &ToolContext, args: Value) -> Result<(Value, Option<usize>), ToolError> {
        let m = &self.m365;
        let e = tool_error;
        Ok(match self.def.kind {
            Kind::SignIn => {
                let _: NoArgs = parse(args)?;
                if m.state() == SignInState::SignedIn {
                    return Ok((json!({"signed_in": true, "note": "already signed in"}), None));
                }
                let (code, url, message) = m.sign_in().await.map_err(e)?;
                (
                    json!({
                        "code": code,
                        "url": url,
                        "message": message,
                        "next": "Tell the user to open the url, enter the code and approve; then check m365.status.",
                    }),
                    None,
                )
            }
            Kind::Status => {
                let _: NoArgs = parse(args)?;
                let v = match m.state() {
                    SignInState::SignedIn => json!({"state": "signed_in"}),
                    SignInState::SignedOut => json!({"state": "signed_out"}),
                    SignInState::Waiting { code, url } => {
                        json!({"state": "waiting", "code": code, "url": url})
                    }
                    SignInState::Failed(why) => json!({"state": "failed", "reason": why}),
                };
                (v, None)
            }
            Kind::SignOut => {
                let _: NoArgs = parse(args)?;
                m.sign_out().await;
                (json!({"ok": true}), None)
            }
            Kind::SearchSites => {
                let a: SearchSitesArgs = parse(args)?;
                let q = a.query.trim();
                if q.is_empty() {
                    return Err(ToolError::InvalidArgs("query is empty".into()));
                }
                let sites = m
                    .get_all(&format!("/sites?search={}", segment(q)), 50)
                    .await
                    .map_err(e)?;
                let rows: Vec<Value> = sites
                    .iter()
                    .map(|s| pick(s, &["id", "displayName", "name", "webUrl", "description"]))
                    .collect();
                let n = rows.len();
                (json!({"sites": rows}), Some(n))
            }
            Kind::ListFiles => {
                let a: ListFilesArgs = parse(args)?;
                let site = segment(&a.site_id);
                let path = match a.path.as_deref().map(path_segments).filter(|p| !p.is_empty()) {
                    Some(p) => format!("/sites/{site}/drive/root:/{p}:/children"),
                    None => format!("/sites/{site}/drive/root/children"),
                };
                let items = m.get_all(&format!("{path}?$top=200"), 500).await.map_err(e)?;
                let rows: Vec<Value> = items
                    .iter()
                    .map(|i| {
                        json!({
                            "name": i["name"],
                            "item_id": i["id"],
                            "drive_id": i["parentReference"]["driveId"],
                            "folder": i.get("folder").is_some(),
                            "size": i["size"],
                            "modified": i["lastModifiedDateTime"],
                            "modified_by": i["lastModifiedBy"]["user"]["displayName"],
                            "url": i["webUrl"],
                        })
                    })
                    .collect();
                let n = rows.len();
                (json!({"items": rows}), Some(n))
            }
            Kind::Download => {
                let a: DownloadArgs = parse(args)?;
                let base = format!("/drives/{}/items/{}", segment(&a.drive_id), segment(&a.item_id));
                let meta = m
                    .get(&format!("{base}?$select=name,size,file"))
                    .await
                    .map_err(e)?;
                if meta.get("file").is_none() {
                    return Err(ToolError::InvalidArgs("that item is a folder, not a file".into()));
                }
                let name = safe_name(a.name.as_deref().or(meta["name"].as_str()).unwrap_or("download"));
                let bytes = m
                    .get_bytes(&format!("{base}/content"), MAX_DOWNLOAD)
                    .await
                    .map_err(e)?;
                let dir = ctx
                    .output_dir
                    .as_deref()
                    .cloned()
                    .unwrap_or_else(|| m.config().download_dir.clone());
                tokio::fs::create_dir_all(&dir)
                    .await
                    .map_err(|err| ToolError::Fatal(format!("cannot create {}: {err}", dir.display())))?;
                let path = unique_path(&dir, &name);
                tokio::fs::write(&path, &bytes)
                    .await
                    .map_err(|err| ToolError::Fatal(format!("cannot write {}: {err}", path.display())))?;
                (
                    json!({"path": path.display().to_string(), "bytes": bytes.len()}),
                    None,
                )
            }
            Kind::Upload => {
                let a: UploadArgs = parse(args)?;
                let local = std::path::PathBuf::from(a.local_path.trim());
                if !local.is_absolute() {
                    return Err(ToolError::InvalidArgs("local_path must be absolute".into()));
                }
                let meta = tokio::fs::metadata(&local).await.map_err(|err| {
                    ToolError::InvalidArgs(format!("cannot read {}: {err}", local.display()))
                })?;
                if !meta.is_file() || meta.len() > MAX_UPLOAD {
                    return Err(ToolError::InvalidArgs(format!(
                        "{} is not a file of at most 100 MB",
                        local.display()
                    )));
                }
                let name = local
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .ok_or_else(|| ToolError::InvalidArgs("local_path has no file name".into()))?;
                let bytes = tokio::fs::read(&local)
                    .await
                    .map_err(|err| ToolError::Fatal(format!("cannot read {}: {err}", local.display())))?;
                let folder = a.folder.as_deref().map(path_segments).unwrap_or_default();
                let target = if folder.is_empty() {
                    segment(&name)
                } else {
                    format!("{folder}/{}", segment(&name))
                };
                let path = format!(
                    "/sites/{}/drive/root:/{target}:/content?@microsoft.graph.conflictBehavior=fail",
                    segment(&a.site_id)
                );
                let item = m.put_bytes(&path, &bytes).await.map_err(|err| match err {
                    M365Error::Graph { status: 409, .. } => ToolError::InvalidArgs(format!(
                        "{name} already exists in that folder; nothing was overwritten"
                    )),
                    other => tool_error(other),
                })?;
                (
                    json!({"ok": true, "name": item["name"], "url": item["webUrl"], "item_id": item["id"]}),
                    None,
                )
            }
            Kind::ListLists => {
                let a: SiteArgs = parse(args)?;
                let lists = m
                    .get_all(
                        &format!(
                            "/sites/{}/lists?$select=id,displayName,webUrl,list",
                            segment(&a.site_id)
                        ),
                        200,
                    )
                    .await
                    .map_err(e)?;
                let rows: Vec<Value> = lists
                    .iter()
                    // Document libraries are reached with list_files; hidden lists are system ones.
                    .filter(|l| l["list"]["template"] != "documentLibrary" && l["list"]["hidden"] != true)
                    .map(|l| pick(l, &["id", "displayName", "webUrl"]))
                    .collect();
                let n = rows.len();
                (json!({"lists": rows}), Some(n))
            }
            Kind::ListItems => {
                let a: ListItemsArgs = parse(args)?;
                let limit = a.limit.unwrap_or(50).clamp(1, 500) as usize;
                let items = m
                    .get_all(
                        &format!(
                            "/sites/{}/lists/{}/items?expand=fields&$top={}",
                            segment(&a.site_id),
                            segment(&a.list_id),
                            limit.min(200)
                        ),
                        limit,
                    )
                    .await
                    .map_err(e)?;
                let rows: Vec<Value> = items
                    .iter()
                    .map(|i| {
                        // Drop the bookkeeping columns every item has.
                        let mut fields = i["fields"].clone();
                        if let Value::Object(map) = &mut fields {
                            map.retain(|k, _| {
                                !k.starts_with('@')
                                    && !k.starts_with('_')
                                    && !matches!(
                                        k.as_str(),
                                        "ContentType"
                                            | "Edit"
                                            | "LinkTitle"
                                            | "LinkTitleNoMenu"
                                            | "ItemChildCount"
                                            | "FolderChildCount"
                                            | "AppAuthor"
                                            | "AppEditor"
                                            | "Attachments"
                                    )
                            });
                        }
                        json!({"id": i["id"], "fields": fields})
                    })
                    .collect();
                let n = rows.len();
                (json!({"items": rows}), Some(n))
            }
            Kind::ListPlans => {
                let _: NoArgs = parse(args)?;
                let plans = m.get_all("/me/planner/plans", 200).await.map_err(e)?;
                let rows: Vec<Value> = plans.iter().map(|p| pick(p, &["id", "title", "owner"])).collect();
                let n = rows.len();
                (json!({"plans": rows}), Some(n))
            }
            Kind::ListTasks => {
                let a: PlanArgs = parse(args)?;
                let plan = segment(&a.plan_id);
                let buckets = m
                    .get_all(&format!("/planner/plans/{plan}/buckets"), 200)
                    .await
                    .map_err(e)?;
                let tasks = m
                    .get_all(&format!("/planner/plans/{plan}/tasks"), 1000)
                    .await
                    .map_err(e)?;
                let rows: Vec<Value> = tasks.iter().map(task_row).collect();
                let n = rows.len();
                (
                    json!({
                        "buckets": buckets.iter().map(|b| pick(b, &["id", "name"])).collect::<Vec<_>>(),
                        "tasks": rows,
                    }),
                    Some(n),
                )
            }
            Kind::MyTasks => {
                let _: NoArgs = parse(args)?;
                let tasks = m.get_all("/me/planner/tasks", 500).await.map_err(e)?;
                let rows: Vec<Value> = tasks.iter().map(task_row).collect();
                let n = rows.len();
                (json!({"tasks": rows}), Some(n))
            }
            Kind::CreateTask => {
                let a: CreateTaskArgs = parse(args)?;
                if a.title.trim().is_empty() {
                    return Err(ToolError::InvalidArgs("title is empty".into()));
                }
                let mut body = json!({"planId": a.plan_id, "title": a.title});
                if let Some(b) = a.bucket_id.as_deref() {
                    body["bucketId"] = json!(b);
                }
                if let Some(d) = a.due.as_deref() {
                    body["dueDateTime"] = json!(due_date(d).map_err(e)?);
                }
                if a.assign_to_me {
                    let me = m.get("/me?$select=id").await.map_err(e)?;
                    let id = me["id"].as_str().unwrap_or_default().to_owned();
                    if !id.is_empty() {
                        body["assignments"] = json!({ id: {"@odata.type": "#microsoft.graph.plannerAssignment", "orderHint": " !"} });
                    }
                }
                let t = m.post("/planner/tasks", &body).await.map_err(e)?;
                (json!({"ok": true, "task": task_row(&t)}), None)
            }
            Kind::UpdateTask => {
                let a: UpdateTaskArgs = parse(args)?;
                let mut body = json!({});
                if let Some(t) = a.title.as_deref() {
                    body["title"] = json!(t);
                }
                if let Some(p) = a.percent_complete {
                    if p > 100 {
                        return Err(ToolError::InvalidArgs("percent_complete must be 0–100".into()));
                    }
                    body["percentComplete"] = json!(p);
                }
                if let Some(d) = a.due.as_deref() {
                    body["dueDateTime"] = json!(due_date(d).map_err(e)?);
                }
                if body.as_object().is_some_and(serde_json::Map::is_empty) {
                    return Err(ToolError::InvalidArgs("nothing to change".into()));
                }
                let path = format!("/planner/tasks/{}", segment(&a.task_id));
                // Planner only accepts a change that names the version it applies to.
                let current = m.get(&path).await.map_err(e)?;
                let etag = current["@odata.etag"].as_str().unwrap_or("*").to_owned();
                m.patch(&path, &body, &etag).await.map_err(e)?;
                (json!({"ok": true, "task_id": a.task_id}), None)
            }
        })
    }
}

fn task_row(t: &Value) -> Value {
    let assignees: Vec<&String> = t["assignments"]
        .as_object()
        .map(|m| m.keys().collect())
        .unwrap_or_default();
    json!({
        "id": t["id"],
        "title": t["title"],
        "bucket_id": t["bucketId"],
        "plan_id": t["planId"],
        "percent_complete": t["percentComplete"],
        "due": t["dueDateTime"],
        "assignee_ids": assignees,
    })
}

impl Tool for GraphTool {
    fn name(&self) -> &'static str {
        self.def.name
    }

    fn description(&self) -> &'static str {
        self.def.description
    }

    fn schema(&self) -> Value {
        (self.def.schema)()
    }

    fn apps(&self) -> AppMask {
        AppMask::ALWAYS
    }

    fn risk(&self, _args: &Value) -> Risk {
        self.def.risk
    }

    fn title(&self, _args: &Value) -> String {
        oa_i18n::t(self.def.title)
    }

    fn untrusted(&self) -> bool {
        self.def.untrusted
    }

    fn run<'a>(&'a self, ctx: &'a ToolContext, args: Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let (content, count) = self.exec(ctx, args).await?;
            let title = oa_i18n::t(self.def.title);
            Ok(ToolOutput {
                content: content.to_string(),
                summary: match count {
                    Some(n) => format!("{title} · {n}"),
                    None => title,
                },
                undo: None,
                snapshot: None,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_are_unique_and_namespaced() {
        let mut names: Vec<&str> = DEFS.iter().map(|d| d.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), DEFS.len());
        assert!(DEFS.iter().all(|d| {
            ["m365.", "sharepoint.", "planner."]
                .iter()
                .any(|p| d.name.starts_with(p))
        }));
        for d in DEFS {
            assert_eq!((d.schema)()["type"], "object", "{}", d.name);
        }
    }

    #[test]
    fn writing_to_shared_places_always_asks() {
        for d in DEFS {
            let writes = matches!(d.kind, Kind::Upload | Kind::CreateTask | Kind::UpdateTask);
            assert_eq!(writes, d.risk == Risk::External, "{}", d.name);
        }
    }

    #[test]
    fn every_title_is_translated_in_every_built_in_language() {
        for (locale, _, _, text) in oa_i18n::BUILTINS {
            let po = oa_i18n::po::parse_po(text).unwrap_or_else(|e| panic!("{locale}: {e}"));
            let lang = oa_i18n::Catalog::from_po(&po);
            let missing: Vec<&str> = title_msgids()
                .into_iter()
                .filter(|t| lang.get(None, t).is_none())
                .collect();
            assert!(missing.is_empty(), "{locale} lacks: {missing:?}");
        }
    }

    #[test]
    fn due_dates_become_utc_midnights() {
        assert_eq!(
            due_date("2026-10-15").ok().as_deref(),
            Some("2026-10-15T00:00:00Z")
        );
        assert_eq!(
            due_date("2026-10-15T08:00").ok().as_deref(),
            Some("2026-10-15T00:00:00Z")
        );
        assert!(due_date("15/10/2026").is_err());
        assert!(due_date("tomorrow").is_err());
    }

    #[test]
    fn downloaded_names_are_safe_and_never_overwrite() {
        assert_eq!(safe_name("a/b:c?.docx"), "a_b_c_.docx");
        assert_eq!(safe_name("  ..  "), "download");
        assert_eq!(safe_name("CON.docx"), "_CON.docx");
        assert_eq!(safe_name("com1"), "_com1");
        assert_eq!(safe_name("console.docx"), "console.docx");
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let first = unique_path(dir.path(), "r.docx");
        std::fs::write(&first, b"x").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            unique_path(dir.path(), "r.docx")
                .file_name()
                .and_then(|n| n.to_str()),
            Some("r (2).docx")
        );
    }
}
