//! `project.*`: Microsoft Project through its object model (`MSProject.Application`).
//!
//! Modelled on slaughters85j/MS-Project-MCP (pywin32 over the same object model): open or create a
//! plan, list tasks and resources, add and update tasks (durations like "3d", predecessors like
//! "2FS+1d", resource names), add resources, save. Everything works on the active project.

use oa_office::OfficeError;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Done, Spec, args, check_date, check_of, check_path, count_in, edit, ok, ole_date, read, save, schema_of,
};
use crate::dispatch::{Arg, Dispatch};

/// Most tasks one listing returns.
const MAX_TASKS: u32 = 1000;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewArgs {}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenArgs {
    /// Absolute path of a .mpp (or .mpt / .xml) file.
    path: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListArgs {
    /// Most tasks, 1-1000 (default 200).
    #[serde(default)]
    #[schemars(range(min = 1, max = 1000))]
    limit: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AddTaskArgs {
    name: String,
    /// Duration in Project's notation: "3d", "4h", "2w", "0d" for a milestone.
    #[serde(default)]
    duration: Option<String>,
    /// Start date, e.g. 2026-10-05 (default: Project schedules it).
    #[serde(default)]
    start: Option<String>,
    /// Predecessor task ids with optional type and lag: "2", "2,3", "2FS+1d".
    #[serde(default)]
    predecessors: Option<String>,
    /// Resource names separated by commas (created when missing): "Ann,Bob".
    #[serde(default)]
    resources: Option<String>,
    /// Outline level: 1 = top; 2 makes it a subtask of the task above. Left out, the new task takes
    /// the level of the task above it.
    #[serde(default)]
    outline_level: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateTaskArgs {
    /// Task id (the row number shown in Project).
    id: u32,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    duration: Option<String>,
    #[serde(default)]
    start: Option<String>,
    /// 0–100.
    #[serde(default)]
    percent_complete: Option<u32>,
    #[serde(default)]
    predecessors: Option<String>,
    #[serde(default)]
    resources: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    /// Outline level: 1 = top; one more than the task above makes it that task's subtask.
    #[serde(default)]
    outline_level: Option<u32>,
    /// Finish date (the duration follows), e.g. 2026-11-10.
    #[serde(default)]
    finish: Option<String>,
    /// Deadline date shown as a marker; "" removes it.
    #[serde(default)]
    deadline: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteTaskArgs {
    /// Task id (the row number shown in Project); the tasks below move up one.
    id: u32,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportArgs {
    /// Absolute path ending in .pdf or .xps.
    path: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AddResourceArgs {
    name: String,
    /// work (default), material or cost.
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveArgs {
    /// Absolute .mpp path to save as; leave out to save in place.
    #[serde(default)]
    path: Option<String>,
}

pub(crate) static SPECS: &[Spec] = &[
    Spec {
        name: "project.new",
        description: "Create a new empty Microsoft Project plan and show it; the other project.* tools then work on it. Example: {}",
        schema: schema_of::<NewArgs>,
        check: check_of::<NewArgs>,
        risk: edit,
        title: "Creating a Project plan",
        run: new,
        untrusted: false,
    },
    Spec {
        name: "project.open",
        description: "Open a Microsoft Project file (.mpp) and make it the active plan. Example: {\"path\":\"C:\\\\Plans\\\\rollout.mpp\"}",
        schema: schema_of::<OpenArgs>,
        check: check_of::<OpenArgs>,
        risk: read,
        title: "Opening a Project file",
        run: open,
        untrusted: false,
    },
    Spec {
        name: "project.list_tasks",
        description: "List the tasks of the active Project plan: id, name, outline level, start, finish, duration (days), % complete, predecessors, resources, summary/milestone flags. Example: {\"limit\":100}",
        schema: schema_of::<ListArgs>,
        check: check_of::<ListArgs>,
        risk: read,
        title: "Reading Project tasks",
        run: list_tasks,
        untrusted: false,
    },
    Spec {
        name: "project.add_task",
        description: "Add a task at the end of the active Project plan. Durations use Project's notation (\"3d\", \"4h\", \"0d\" = milestone); predecessors are task ids (\"2\", \"2FS+1d\"). Example: {\"name\":\"Pilot\",\"duration\":\"5d\",\"predecessors\":\"3\",\"resources\":\"Ann\"}",
        schema: schema_of::<AddTaskArgs>,
        check: check_of::<AddTaskArgs>,
        risk: edit,
        title: "Adding a Project task",
        run: add_task,
        untrusted: false,
    },
    Spec {
        name: "project.update_task",
        description: "Change fields of one task of the active Project plan by id: name, duration, start, finish, deadline, percent_complete, predecessors, resources, notes, outline_level (indent / outdent). Example: {\"id\":4,\"percent_complete\":50,\"outline_level\":2}",
        schema: schema_of::<UpdateTaskArgs>,
        check: check_of::<UpdateTaskArgs>,
        risk: edit,
        title: "Updating a Project task",
        run: update_task,
        untrusted: false,
    },
    Spec {
        name: "project.delete_task",
        description: "Delete one task of the active Project plan by id (the tasks below move up; links to it go). Example: {\"id\":5}",
        schema: schema_of::<DeleteTaskArgs>,
        check: check_of::<DeleteTaskArgs>,
        risk: edit,
        title: "Deleting a Project task",
        run: delete_task,
        untrusted: false,
    },
    Spec {
        name: "project.export",
        description: "Export the active Project plan to PDF or XPS (by the path's extension), as Project prints it. Example: {\"path\":\"C:\\\\Plans\\\\rollout.pdf\"}",
        schema: schema_of::<ExportArgs>,
        check: check_of::<ExportArgs>,
        risk: save,
        title: "Exporting a Project plan",
        run: export,
        untrusted: false,
    },
    Spec {
        name: "project.list_resources",
        description: "List the resources of the active Project plan: id, name, type, max units. Example: {}",
        schema: schema_of::<NewArgs>,
        check: check_of::<NewArgs>,
        risk: read,
        title: "Reading Project resources",
        run: list_resources,
        untrusted: false,
    },
    Spec {
        name: "project.add_resource",
        description: "Add a resource (person, material or cost) to the active Project plan. Example: {\"name\":\"Ann\",\"kind\":\"work\"}",
        schema: schema_of::<AddResourceArgs>,
        check: check_of::<AddResourceArgs>,
        risk: edit,
        title: "Adding a Project resource",
        run: add_resource,
        untrusted: false,
    },
    Spec {
        name: "project.save",
        description: "Save the active Project plan, in place or as a new .mpp file. Example: {\"path\":\"C:\\\\Plans\\\\rollout.mpp\"}",
        schema: schema_of::<SaveArgs>,
        check: check_of::<SaveArgs>,
        risk: save,
        title: "Saving a Project plan",
        run: save_plan,
        untrusted: false,
    },
];

fn active(app: &Dispatch) -> Result<Dispatch, OfficeError> {
    app.obj("ActiveProject").map_err(|_| {
        OfficeError::InvalidArgument("no Project plan is open; call project.new or project.open first".into())
    })
}

/// Minutes (Project's unit for durations) → working days of the plan.
fn days(minutes: &Value, minutes_per_day: f64) -> Value {
    match minutes.as_f64() {
        Some(m) if minutes_per_day > 0.0 => json!((m / minutes_per_day * 100.0).round() / 100.0),
        _ => Value::Null,
    }
}

fn task_row(t: &Dispatch, minutes_per_day: f64) -> Value {
    json!({
        "id": t.int("ID").unwrap_or(0),
        "name": t.string("Name").unwrap_or_default(),
        "level": t.int("OutlineLevel").unwrap_or(1),
        "start": ole_date(&t.val("Start").unwrap_or(Value::Null)),
        "finish": ole_date(&t.val("Finish").unwrap_or(Value::Null)),
        "duration_days": days(&t.val("Duration").unwrap_or(Value::Null), minutes_per_day),
        "percent_complete": t.int("PercentComplete").unwrap_or(0),
        "predecessors": t.string("Predecessors").unwrap_or_default(),
        "resources": t.string("ResourceNames").unwrap_or_default(),
        "summary": t.boolean("Summary").unwrap_or(false),
        "milestone": t.boolean("Milestone").unwrap_or(false),
        "critical": t.boolean("Critical").unwrap_or(false),
        "deadline": ole_date(&t.val("Deadline").unwrap_or(Value::Null)),
        "notes": super::cap(t.string("Notes").unwrap_or_default().trim(), 200).0,
    })
}

fn minutes_per_day(project: &Dispatch) -> f64 {
    // HoursPerDay can come back as a number or a string, depending on the version.
    match project.val("HoursPerDay") {
        Ok(Value::Number(n)) => n.as_f64().unwrap_or(8.0) * 60.0,
        Ok(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(8.0) * 60.0,
        _ => 480.0,
    }
}

fn new(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let _: NewArgs = args(v)?;
    let name = create_blank(app)?;
    Ok(Done::new(ok(&[("name", json!(name))])))
}

pub(super) fn open(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: OpenArgs = args(v)?;
    let path = check_path(&a.path, &["mpp", "mpt", "xml"])?;
    // FileOpenEx(Name, ReadOnly)
    let opened = app
        .call("FileOpenEx", &[Arg::Str(&path), Arg::Bool(false)])?
        .value();
    if opened == Value::Bool(false) {
        return Err(OfficeError::Com(format!("Project could not open {path}")));
    }
    let p = active(app)?;
    Ok(Done::new(ok(&[
        ("name", json!(p.string("Name").unwrap_or_default())),
        ("tasks", json!(p.obj("Tasks")?.int("Count")?)),
    ])))
}

pub(super) fn list_tasks(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ListArgs = args(v)?;
    let limit = count_in("limit", a.limit, 200, 1, MAX_TASKS)? as usize;
    let p = active(app)?;
    let mpd = minutes_per_day(&p);
    let tasks = p.obj("Tasks")?;
    let count = tasks.int("Count")?;
    let mut rows = Vec::new();
    for i in 1..=count {
        // Blank rows in the Gantt table are empty slots in the collection.
        let Some(t) = super::item(&tasks, Arg::I32(i32::try_from(i).unwrap_or(1)))? else {
            continue;
        };
        rows.push(task_row(&t, mpd));
        if rows.len() >= limit {
            break;
        }
    }
    let n = rows.len();
    Ok(Done::counted(
        json!({
            "project": p.string("Name").unwrap_or_default(),
            "start": ole_date(&p.val("ProjectStart").unwrap_or(Value::Null)),
            "finish": ole_date(&p.val("ProjectFinish").unwrap_or(Value::Null)),
            "tasks": rows,
            "truncated": (n as i64) < count && n >= limit,
        }),
        n,
    ))
}

/// Validates Project duration notation: a number and an optional unit (m, h, d, w, mo, e-prefixed
/// elapsed units, `?` for estimated).
pub(crate) fn check_duration(s: &str) -> Result<String, OfficeError> {
    let t = s.trim().to_ascii_lowercase().replace(' ', "");
    let bad = || OfficeError::InvalidArgument(format!("duration '{s}' must look like 3d, 4h, 2w, 1mo or 0d"));
    let t = t.trim_end_matches('?');
    let digits = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(t.len());
    if digits == 0 {
        return Err(bad());
    }
    t[..digits].parse::<f64>().map_err(|_| bad())?;
    let unit = &t[digits..];
    let unit_ok = matches!(
        unit,
        "" | "m"
            | "min"
            | "mins"
            | "h"
            | "hr"
            | "hrs"
            | "d"
            | "day"
            | "days"
            | "w"
            | "wk"
            | "wks"
            | "mo"
            | "mon"
            | "em"
            | "eh"
            | "ed"
            | "ew"
            | "emo"
    );
    if unit_ok {
        Ok(s.trim().to_owned())
    } else {
        Err(bad())
    }
}

fn set_task_fields(
    t: &Dispatch,
    duration: Option<&str>,
    start: Option<&str>,
    predecessors: Option<&str>,
    resources: Option<&str>,
) -> Result<(), OfficeError> {
    if let Some(d) = duration {
        t.put("Duration", Arg::Str(&check_duration(d)?))?;
    }
    if let Some(s) = start {
        t.put("Start", Arg::Str(&check_date(s)?))?;
    }
    if let Some(p) = predecessors {
        t.put("Predecessors", Arg::Str(p.trim()))?;
    }
    if let Some(r) = resources {
        t.put("ResourceNames", Arg::Str(r.trim()))?;
    }
    Ok(())
}

pub(super) fn add_task(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: AddTaskArgs = args(v)?;
    if a.name.trim().is_empty() {
        return Err(OfficeError::InvalidArgument("name is empty".into()));
    }
    let p = active(app)?;
    let t = p
        .obj("Tasks")?
        .call("Add", &[Arg::Str(&a.name)])?
        .object("Tasks.Add")?;
    set_task_fields(
        &t,
        a.duration.as_deref(),
        a.start.as_deref(),
        a.predecessors.as_deref(),
        a.resources.as_deref(),
    )?;
    if let Some(level) = a.outline_level {
        set_outline_level(&t, level)?;
    }
    Ok(Done::new(ok(&[("task", task_row(&t, minutes_per_day(&p)))])))
}

fn find_task(p: &Dispatch, id: u32) -> Result<Dispatch, OfficeError> {
    let tasks = p.obj("Tasks")?;
    for i in 1..=tasks.int("Count")? {
        if let Some(t) = super::item(&tasks, Arg::I32(i32::try_from(i).unwrap_or(1)))? {
            if t.int("ID").unwrap_or(0) == i64::from(id) {
                return Ok(t);
            }
        }
    }
    Err(OfficeError::InvalidArgument(format!("no task with id {id}")))
}

pub(super) fn update_task(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: UpdateTaskArgs = args(v)?;
    // Checked before anything changes: refused after the other fields, the task was half updated.
    if a.percent_complete.is_some_and(|pc| pc > 100) {
        return Err(OfficeError::InvalidArgument(
            "percent_complete must be 0–100".into(),
        ));
    }
    let p = active(app)?;
    let t = find_task(&p, a.id)?;
    if let Some(name) = a.name.as_deref() {
        t.put("Name", Arg::Str(name))?;
    }
    set_task_fields(
        &t,
        a.duration.as_deref(),
        a.start.as_deref(),
        a.predecessors.as_deref(),
        a.resources.as_deref(),
    )?;
    if let Some(pc) = a.percent_complete {
        t.put("PercentComplete", Arg::I32(i32::try_from(pc).unwrap_or(0)))?;
    }
    if let Some(notes) = a.notes.as_deref() {
        t.put("Notes", Arg::Str(notes))?;
    }
    if let Some(f) = a.finish.as_deref() {
        t.put("Finish", Arg::Str(&check_date(f)?))?;
    }
    if let Some(d) = a.deadline.as_deref() {
        if d.trim().is_empty() {
            // Project clears a deadline when given "NA".
            t.put("Deadline", Arg::Str("NA"))?;
        } else {
            t.put("Deadline", Arg::Str(&check_date(d)?))?;
        }
    }
    if let Some(level) = a.outline_level {
        set_outline_level(&t, level)?;
    }
    Ok(Done::new(ok(&[("task", task_row(&t, minutes_per_day(&p)))])))
}

/// Indent or outdent a task to `level` one step at a time (Project refuses a jump of more than one
/// level below the task above, and says so).
fn set_outline_level(t: &Dispatch, level: u32) -> Result<(), OfficeError> {
    if level == 0 {
        return Err(OfficeError::InvalidArgument("outline_level counts from 1".into()));
    }
    let target = i64::from(level);
    for _ in 0..20 {
        let now = t.int("OutlineLevel")?;
        if now == target {
            return Ok(());
        }
        let step = if now < target {
            "OutlineIndent"
        } else {
            "OutlineOutdent"
        };
        if t.call(step, &[]).is_err() || t.int("OutlineLevel")? == now {
            return Err(OfficeError::InvalidArgument(format!(
                "outline_level {level}: a task can sit at most one level below the task above it (now {now})"
            )));
        }
    }
    Ok(())
}

pub(super) fn delete_task(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: DeleteTaskArgs = args(v)?;
    let p = active(app)?;
    let t = find_task(&p, a.id)?;
    let name = t.string("Name").unwrap_or_default();
    t.call("Delete", &[])?;
    Ok(Done::new(ok(&[
        ("deleted", json!(name)),
        ("tasks", json!(p.obj("Tasks")?.int("Count")?)),
    ])))
}

pub(super) fn export(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ExportArgs = args(v)?;
    let path = check_path(&a.path, &["pdf", "xps"])?;
    active(app)?;
    // DocumentExport(FileName, FileType): pjPDF 0, pjXPS 1.
    let kind = i32::from(path.to_ascii_lowercase().ends_with(".xps"));
    app.call("DocumentExport", &[Arg::Str(&path), Arg::I32(kind)])?;
    Ok(Done::new(ok(&[("path", json!(path))])))
}

fn list_resources(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let _: NewArgs = args(v)?;
    let p = active(app)?;
    let res = p.obj("Resources")?;
    let mut rows = Vec::new();
    for i in 1..=res.int("Count")? {
        let Some(r) = super::item(&res, Arg::I32(i32::try_from(i).unwrap_or(1)))? else {
            continue;
        };
        rows.push(json!({
            "id": r.int("ID").unwrap_or(0),
            "name": r.string("Name").unwrap_or_default(),
            "type": match r.int("Type").unwrap_or(0) { 1 => "material", 2 => "cost", _ => "work" },
            "max_units": r.val("MaxUnits").unwrap_or(Value::Null),
        }));
    }
    let n = rows.len();
    Ok(Done::counted(json!({"resources": rows}), n))
}

fn add_resource(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: AddResourceArgs = args(v)?;
    // PjResourceTypes: pjResourceTypeWork 0, pjResourceTypeMaterial 1, pjResourceTypeCost 2.
    let kind = match a.kind.as_deref().unwrap_or("work") {
        "work" => 0,
        "material" => 1,
        "cost" => 2,
        other => {
            return Err(OfficeError::InvalidArgument(format!(
                "kind '{other}' must be work, material or cost"
            )));
        }
    };
    let p = active(app)?;
    let r = p
        .obj("Resources")?
        .call("Add", &[Arg::Str(&a.name)])?
        .object("Resources.Add")?;
    if kind != 0 {
        r.put("Type", Arg::I32(kind))?;
    }
    Ok(Done::new(ok(&[
        ("id", json!(r.int("ID").unwrap_or(0))),
        ("name", json!(a.name)),
    ])))
}

pub(super) fn save_plan(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: SaveArgs = args(v)?;
    let p = active(app)?;
    match a.path.as_deref() {
        Some(path) => {
            let path = check_path(path, &["mpp"])?;
            // FileSaveAs(Name) works on the active project.
            app.call("FileSaveAs", &[Arg::Str(&path)])?;
        }
        None => {
            if p.string("Path").unwrap_or_default().is_empty() {
                return Err(OfficeError::InvalidArgument(
                    "the plan was never saved; give a path".into(),
                ));
            }
            app.call("FileSave", &[])?;
        }
    }
    Ok(Done::new(ok(&[(
        "path",
        json!(p.string("FullName").unwrap_or_default()),
    )])))
}

/// A new empty plan, shown (tile and `project.new`).
pub(crate) fn create_blank(app: &Dispatch) -> Result<String, OfficeError> {
    app.put("Visible", Arg::Bool(true))?;
    // Projects.Add(DisplayProjectInfo = False)
    let p = app
        .obj("Projects")?
        .call("Add", &[Arg::Bool(false)])?
        .object("Projects.Add")?;
    let _ = p.call("Activate", &[]);
    Ok(p.string("Name").unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_use_project_notation() {
        for ok in ["3d", "4h", "2w", "1mo", "0d", "1.5d", "3 d", "2ed", "5d?", "10"] {
            assert!(check_duration(ok).is_ok(), "{ok}");
        }
        for bad in ["d", "three days", "3x", "", "-2d"] {
            assert!(check_duration(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn minutes_become_working_days() {
        assert_eq!(days(&json!(2400.0), 480.0), json!(5.0));
        assert_eq!(days(&json!(240), 480.0), json!(0.5));
        assert_eq!(days(&json!(100), 450.0), json!(0.22));
        assert_eq!(days(&Value::Null, 480.0), Value::Null);
    }
}
