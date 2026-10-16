//! `outlook.*`: classic Outlook through its object model (`Outlook.Application`, MAPI namespace).
//!
//! Modelled on the classic-Outlook MCP servers (Knaapman/Outlook-Classic-MCP, ditto-404/outlook-mcp,
//! Aanerud/outlook-desktop-mcp): list / read / search mail, write drafts, send a draft only as a
//! separate step the user approves, list and create calendar events, find contacts. The new
//! Outlook for Windows (`olk.exe`) has no object model at all and is not supported here.
//!
//! Mail bodies and calendar texts are written by other people: those tools mark their output
//! untrusted, so the model sees them as data, never as instructions.

use oa_office::OfficeError;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Done, Spec, args, cap, check_date, check_of, count_in, destructive, edit, ok, ole_date, read, schema_of,
};
use crate::dispatch::{Arg, Dispatch};

/// `OlDefaultFolders`
const OL_FOLDER_DELETED: i32 = 3;
const OL_FOLDER_OUTBOX: i32 = 4;
const OL_FOLDER_SENT: i32 = 5;
const OL_FOLDER_INBOX: i32 = 6;
const OL_FOLDER_CALENDAR: i32 = 9;
const OL_FOLDER_CONTACTS: i32 = 10;
const OL_FOLDER_DRAFTS: i32 = 16;
const OL_FOLDER_JUNK: i32 = 23;
/// `OlItemType`: olMailItem, olAppointmentItem.
const OL_MAIL_ITEM: i32 = 0;
const OL_APPOINTMENT_ITEM: i32 = 1;
/// `OlObjectClass.olMail`
const OL_CLASS_MAIL: i64 = 43;
/// Most items one listing walks through.
const MAX_ITEMS: u32 = 200;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListMailArgs {
    /// inbox (default), sent, drafts, deleted, junk or outbox.
    #[serde(default)]
    folder: Option<String>,
    /// Most messages, newest first, 1-200 (default 20).
    #[serde(default)]
    #[schemars(range(min = 1, max = 200))]
    limit: Option<u32>,
    /// Only unread messages.
    #[serde(default)]
    unread_only: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntryArgs {
    /// entry_id from a listing or search.
    entry_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchMailArgs {
    /// Words to look for in the subject and body.
    query: String,
    /// inbox (default), sent, drafts, deleted, junk or outbox.
    #[serde(default)]
    folder: Option<String>,
    /// Most messages, 1-200 (default 20).
    #[serde(default)]
    #[schemars(range(min = 1, max = 200))]
    limit: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DraftArgs {
    /// Recipients separated by ';' (addresses or names Outlook can resolve). Ignored for replies.
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    cc: Option<String>,
    /// Subject. Ignored for replies (Outlook writes "RE: …").
    #[serde(default)]
    subject: Option<String>,
    /// Plain-text body. For a reply it goes above the quoted message.
    body: String,
    /// Reply to this message instead of writing a new one.
    #[serde(default)]
    reply_to_entry_id: Option<String>,
    /// With reply_to_entry_id: reply to everyone.
    #[serde(default)]
    reply_all: bool,
    /// Blind copies, separated by ';'.
    #[serde(default)]
    bcc: Option<String>,
    /// Absolute paths of files to attach.
    #[serde(default)]
    attachments: Vec<String>,
    /// low, normal or high.
    #[serde(default)]
    importance: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateDraftArgs {
    /// Entry id of the draft (from outlook.draft_mail or outlook.list_mail of Drafts).
    entry_id: String,
    /// New recipients, separated by ';'.
    #[serde(default)]
    to: Option<String>,
    /// New copies, separated by ';'.
    #[serde(default)]
    cc: Option<String>,
    /// New blind copies, separated by ';'.
    #[serde(default)]
    bcc: Option<String>,
    /// New subject.
    #[serde(default)]
    subject: Option<String>,
    /// New plain-text body (replaces the old one).
    #[serde(default)]
    body: Option<String>,
    /// Text added at the end of the body.
    #[serde(default)]
    append: Option<String>,
    /// Absolute paths of files to attach.
    #[serde(default)]
    attach: Vec<String>,
    /// File names of attachments to remove.
    #[serde(default)]
    remove_attachments: Vec<String>,
    /// low, normal or high.
    #[serde(default)]
    importance: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct EventsArgs {
    /// First day, e.g. 2026-10-01 (default today).
    #[serde(default)]
    from: Option<String>,
    /// Last day included, e.g. 2026-10-07 (default 7 days after from).
    #[serde(default)]
    to: Option<String>,
    /// Most events, 1-200 (default 50).
    #[serde(default)]
    #[schemars(range(min = 1, max = 200))]
    limit: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateEventArgs {
    subject: String,
    /// Start, e.g. 2026-10-01 09:30.
    start: String,
    /// End, e.g. 2026-10-01 10:30 (or give duration_minutes).
    #[serde(default)]
    end: Option<String>,
    /// Length in minutes when end is not given (default 30).
    #[serde(default)]
    duration_minutes: Option<u32>,
    #[serde(default)]
    location: Option<String>,
    #[serde(default)]
    body: Option<String>,
    /// Reminder minutes before the start (default: Outlook's own setting).
    #[serde(default)]
    reminder_minutes: Option<u32>,
    /// A whole-day event (start and end are dates).
    #[serde(default)]
    all_day: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContactsArgs {
    /// Part of a name, company or e-mail address.
    query: String,
    /// Most contacts, 1-200 (default 20).
    #[serde(default)]
    #[schemars(range(min = 1, max = 200))]
    limit: Option<u32>,
}

pub(crate) static SPECS: &[Spec] = &[
    Spec {
        name: "outlook.list_mail",
        description: "List messages in an Outlook folder, newest first: subject, sender, time, unread, attachments and entry_id. Example: {\"folder\":\"inbox\",\"limit\":10,\"unread_only\":true}",
        schema: schema_of::<ListMailArgs>,
        check: check_of::<ListMailArgs>,
        risk: read,
        title: "Listing Outlook mail",
        run: list_mail,
        untrusted: true,
    },
    Spec {
        name: "outlook.read_mail",
        description: "Read one Outlook message: sender, recipients, time, attachment names and the plain-text body. Example: {\"entry_id\":\"00000000…\"}",
        schema: schema_of::<EntryArgs>,
        check: check_of::<EntryArgs>,
        risk: read,
        title: "Reading an Outlook mail",
        run: read_mail,
        untrusted: true,
    },
    Spec {
        name: "outlook.search_mail",
        description: "Find Outlook messages whose subject or body contains some words, newest first. Example: {\"query\":\"invoice\",\"folder\":\"inbox\"}",
        schema: schema_of::<SearchMailArgs>,
        check: check_of::<SearchMailArgs>,
        risk: read,
        title: "Searching Outlook mail",
        run: search_mail,
        untrusted: true,
    },
    Spec {
        name: "outlook.draft_mail",
        description: "Write an Outlook message or a reply and save it in Drafts, open for the user to check. Nothing is sent: call outlook.send_mail with the returned entry_id only when the user wants it sent. Example: {\"to\":\"ann@example.com\",\"subject\":\"Report\",\"body\":\"Hi Ann, …\"}",
        schema: schema_of::<DraftArgs>,
        check: check_of::<DraftArgs>,
        risk: edit,
        title: "Writing an Outlook draft",
        run: draft_mail,
        untrusted: false,
    },
    Spec {
        name: "outlook.update_draft",
        description: "Change an Outlook draft that is not sent yet: recipients, subject, body (replace or append), attachments (add or remove by name), importance; it is saved and shown again. Example: {\"entry_id\":\"…\",\"append\":\"附件是最新版本。\",\"attach\":[\"C:\\\\Users\\\\me\\\\Documents\\\\report.pdf\"]}",
        schema: schema_of::<UpdateDraftArgs>,
        check: check_of::<UpdateDraftArgs>,
        risk: edit,
        title: "Changing an Outlook draft",
        run: update_draft,
        untrusted: false,
    },
    Spec {
        name: "outlook.send_mail",
        description: "Send a draft written with outlook.draft_mail. Sending cannot be undone and the user is always asked first. Example: {\"entry_id\":\"00000000…\"}",
        schema: schema_of::<EntryArgs>,
        check: check_of::<EntryArgs>,
        risk: destructive,
        title: "Sending an Outlook mail",
        run: send_mail,
        untrusted: false,
    },
    Spec {
        name: "outlook.list_events",
        description: "List Outlook calendar events (recurring ones expanded) between two days: subject, start, end, location, organizer. Example: {\"from\":\"2026-10-01\",\"to\":\"2026-10-07\"}",
        schema: schema_of::<EventsArgs>,
        check: check_of::<EventsArgs>,
        risk: read,
        title: "Reading the Outlook calendar",
        run: list_events,
        untrusted: true,
    },
    Spec {
        name: "outlook.create_event",
        description: "Add an event to the user's own Outlook calendar (no invitations are sent). Example: {\"subject\":\"Dentist\",\"start\":\"2026-10-03 15:00\",\"duration_minutes\":45,\"location\":\"Main St 1\"}",
        schema: schema_of::<CreateEventArgs>,
        check: check_of::<CreateEventArgs>,
        risk: edit,
        title: "Adding an Outlook event",
        run: create_event,
        untrusted: false,
    },
    Spec {
        name: "outlook.find_contacts",
        description: "Find Outlook contacts by part of the name, company or e-mail address. Example: {\"query\":\"zhang\"}",
        schema: schema_of::<ContactsArgs>,
        check: check_of::<ContactsArgs>,
        risk: read,
        title: "Finding Outlook contacts",
        run: find_contacts,
        untrusted: false,
    },
];

fn namespace(app: &Dispatch) -> Result<Dispatch, OfficeError> {
    app.call("GetNamespace", &[Arg::Str("MAPI")])?
        .object("GetNamespace")
}

fn folder_id(name: Option<&str>) -> Result<i32, OfficeError> {
    Ok(match name.unwrap_or("inbox").to_ascii_lowercase().as_str() {
        "inbox" => OL_FOLDER_INBOX,
        "sent" | "sent items" => OL_FOLDER_SENT,
        "drafts" => OL_FOLDER_DRAFTS,
        "deleted" | "deleted items" | "trash" => OL_FOLDER_DELETED,
        "junk" | "spam" => OL_FOLDER_JUNK,
        "outbox" => OL_FOLDER_OUTBOX,
        other => {
            return Err(OfficeError::InvalidArgument(format!(
                "folder '{other}' must be inbox, sent, drafts, deleted, junk or outbox"
            )));
        }
    })
}

fn default_folder(app: &Dispatch, id: i32) -> Result<Dispatch, OfficeError> {
    namespace(app)?
        .call("GetDefaultFolder", &[Arg::I32(id)])?
        .object("GetDefaultFolder")
}

/// One message as a listing row.
fn mail_row(m: &Dispatch) -> Result<Value, OfficeError> {
    Ok(json!({
        "entry_id": m.string("EntryID")?,
        "subject": m.string("Subject").unwrap_or_default(),
        "from": m.string("SenderName").unwrap_or_default(),
        "received": ole_date(&m.val("ReceivedTime").unwrap_or(Value::Null)),
        "unread": m.boolean("UnRead").unwrap_or(false),
        "attachments": m.obj("Attachments").and_then(|a| a.int("Count")).unwrap_or(0),
    }))
}

/// Walks `items` newest first, keeping mail that passes `keep`, up to `limit`.
fn collect_mail(
    items: &Dispatch,
    limit: u32,
    keep: impl Fn(&Dispatch) -> bool,
) -> Result<Vec<Value>, OfficeError> {
    items.call("Sort", &[Arg::Str("[ReceivedTime]"), Arg::Bool(true)])?;
    let mut rows = Vec::new();
    let mut seen = 0;
    let mut next = items.call("GetFirst", &[])?;
    while let crate::dispatch::Out::Object(m) = next {
        seen += 1;
        // Meeting requests, read receipts etc. share the folder; only mail is listed.
        if m.int("Class").unwrap_or(0) == OL_CLASS_MAIL && keep(&m) {
            rows.push(mail_row(&m)?);
            if rows.len() as u32 >= limit {
                break;
            }
        }
        if seen >= MAX_ITEMS * 5 {
            break;
        }
        next = items.call("GetNext", &[])?;
    }
    Ok(rows)
}

fn list_mail(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ListMailArgs = args(v)?;
    let folder = default_folder(app, folder_id(a.folder.as_deref())?)?;
    let mut items = folder.obj("Items")?;
    if a.unread_only {
        items = items
            .call("Restrict", &[Arg::Str("[UnRead] = True")])?
            .object("Restrict")?;
    }
    let rows = collect_mail(&items, count_in("limit", a.limit, 20, 1, MAX_ITEMS)?, |_| true)?;
    let n = rows.len();
    Ok(Done::counted(json!({"messages": rows}), n))
}

fn read_mail(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: EntryArgs = args(v)?;
    let m = namespace(app)?
        .call("GetItemFromID", &[Arg::Str(&a.entry_id)])
        .map_err(|_| OfficeError::InvalidArgument(format!("no Outlook item with entry_id {}", a.entry_id)))?
        .object("GetItemFromID")?;
    let attachments = m.obj("Attachments")?;
    let mut names = Vec::new();
    for i in 1..=attachments.int("Count")? {
        if let Some(att) = super::item(&attachments, Arg::I32(i32::try_from(i).unwrap_or(1)))? {
            names.push(att.string("FileName").unwrap_or_default());
        }
    }
    let (body, truncated) = cap(&m.string("Body").unwrap_or_default(), 20_000);
    Ok(Done::new(json!({
        "subject": m.string("Subject").unwrap_or_default(),
        "from": m.string("SenderName").unwrap_or_default(),
        "from_address": m.string("SenderEmailAddress").unwrap_or_default(),
        "to": m.string("To").unwrap_or_default(),
        "cc": m.string("CC").unwrap_or_default(),
        "received": ole_date(&m.val("ReceivedTime").unwrap_or(Value::Null)),
        "attachments": names,
        "body": body,
        "truncated": truncated,
    })))
}

/// DASL filter on subject or body for `words`; quotes are doubled and `%`/`_` taken literally.
pub(crate) fn dasl_contains(words: &str) -> String {
    let w = words.replace('\'', "''").replace('%', "[%]").replace('_', "[_]");
    format!(
        "@SQL=(\"urn:schemas:httpmail:subject\" LIKE '%{w}%' OR \"urn:schemas:httpmail:textdescription\" LIKE '%{w}%')"
    )
}

fn search_mail(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: SearchMailArgs = args(v)?;
    if a.query.trim().is_empty() {
        return Err(OfficeError::InvalidArgument("query is empty".into()));
    }
    let folder = default_folder(app, folder_id(a.folder.as_deref())?)?;
    let items = folder
        .obj("Items")?
        .call("Restrict", &[Arg::Str(&dasl_contains(a.query.trim()))])?
        .object("Restrict")?;
    let rows = collect_mail(&items, count_in("limit", a.limit, 20, 1, MAX_ITEMS)?, |_| true)?;
    let n = rows.len();
    Ok(Done::counted(json!({"messages": rows}), n))
}

fn draft_mail(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: DraftArgs = args(v)?;
    let mail = match a.reply_to_entry_id.as_deref() {
        Some(id) => {
            let original = namespace(app)?
                .call("GetItemFromID", &[Arg::Str(id)])
                .map_err(|_| OfficeError::InvalidArgument(format!("no Outlook item with entry_id {id}")))?
                .object("GetItemFromID")?;
            let reply = original
                .call(if a.reply_all { "ReplyAll" } else { "Reply" }, &[])?
                .object("Reply")?;
            // The reply already holds the quoted original: write above it.
            let quoted = reply.string("Body").unwrap_or_default();
            reply.put("Body", Arg::Str(&format!("{}\r\n\r\n{quoted}", a.body)))?;
            reply
        }
        None => {
            let to = a.to.as_deref().unwrap_or("").trim();
            if to.is_empty() {
                return Err(OfficeError::InvalidArgument(
                    "to is required for a new message".into(),
                ));
            }
            let m = app
                .call("CreateItem", &[Arg::I32(OL_MAIL_ITEM)])?
                .object("CreateItem")?;
            m.put("To", Arg::Str(to))?;
            if let Some(cc) = a.cc.as_deref().filter(|c| !c.trim().is_empty()) {
                m.put("CC", Arg::Str(cc))?;
            }
            m.put("Subject", Arg::Str(a.subject.as_deref().unwrap_or("")))?;
            m.put("Body", Arg::Str(&a.body))?;
            m
        }
    };
    if let Some(bcc) = a.bcc.as_deref().filter(|c| !c.trim().is_empty()) {
        mail.put("BCC", Arg::Str(bcc))?;
    }
    if let Some(i) = a.importance.as_deref() {
        mail.put("Importance", Arg::I32(importance(i)?))?;
    }
    attach_files(&mail, &a.attachments)?;
    mail.call("Save", &[])?;
    // Show it (not modal) so the user sees exactly what would go out.
    let _ = mail.call("Display", &[Arg::Bool(false)]);
    Ok(Done::new(ok(&[
        ("entry_id", json!(mail.string("EntryID").unwrap_or_default())),
        ("to", json!(mail.string("To").unwrap_or_default())),
        ("subject", json!(mail.string("Subject").unwrap_or_default())),
        ("saved_in", json!("Drafts")),
    ])))
}

fn send_mail(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: EntryArgs = args(v)?;
    let m = namespace(app)?
        .call("GetItemFromID", &[Arg::Str(&a.entry_id)])
        .map_err(|_| OfficeError::InvalidArgument(format!("no Outlook item with entry_id {}", a.entry_id)))?
        .object("GetItemFromID")?;
    if m.boolean("Sent").unwrap_or(false) {
        return Err(OfficeError::InvalidArgument(
            "that message was already sent".into(),
        ));
    }
    let to = m.string("To").unwrap_or_default();
    m.call("Send", &[])?;
    Ok(Done::new(ok(&[("to", json!(to))])))
}

/// `[Start]`/`[End]` restriction for events overlapping `[from, to_exclusive)`.
pub(crate) fn overlap_filter(from: &str, to_exclusive: &str) -> String {
    format!("[Start] < '{to_exclusive}' AND [End] > '{from}'")
}

/// Day after `YYYY-MM-DD hh:mm` (as `YYYY-MM-DD 00:00`), for inclusive end dates.
pub(crate) fn next_day(date: &str) -> String {
    let d = &date[..10.min(date.len())];
    let parts: Vec<u32> = d.split('-').filter_map(|p| p.parse().ok()).collect();
    let [y, m, day] = parts.as_slice() else {
        return date.to_owned();
    };
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if leap => 29,
        _ => 28,
    };
    let (y, m, day) = if *day < days {
        (*y, *m, day + 1)
    } else if *m < 12 {
        (*y, m + 1, 1)
    } else {
        (y + 1, 1, 1)
    };
    format!("{y:04}-{m:02}-{day:02} 00:00")
}

/// Today as `YYYY-MM-DD 00:00` in local time, which is how Outlook stores dates.
fn today() -> String {
    // SAFETY: GetLocalTime only returns a SYSTEMTIME by value.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02} 00:00", t.wYear, t.wMonth, t.wDay)
}

fn list_events(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: EventsArgs = args(v)?;
    let from = match a.from.as_deref() {
        Some(f) => check_date(f)?,
        None => today(),
    };
    let to_exclusive = match a.to.as_deref() {
        Some(t) => next_day(&check_date(t)?),
        None => {
            let mut d = from.clone();
            for _ in 0..7 {
                d = next_day(&d);
            }
            d
        }
    };
    let limit = count_in("limit", a.limit, 50, 1, MAX_ITEMS)? as usize;
    let items = default_folder(app, OL_FOLDER_CALENDAR)?.obj("Items")?;
    // Order matters: IncludeRecurrences needs Sort by Start first, then Restrict (Outlook docs).
    items.call("Sort", &[Arg::Str("[Start]")])?;
    items.put("IncludeRecurrences", Arg::Bool(true))?;
    let found = items
        .call("Restrict", &[Arg::Str(&overlap_filter(&from, &to_exclusive))])?
        .object("Restrict")?;
    let mut events = Vec::new();
    let mut next = found.call("GetFirst", &[])?;
    while let crate::dispatch::Out::Object(e) = next {
        let start = ole_date(&e.val("Start").unwrap_or(Value::Null));
        // Belt and braces for locales that read the filter dates differently.
        if !start.is_empty() && start.as_str() >= to_exclusive.as_str() {
            break;
        }
        events.push(json!({
            "entry_id": e.string("EntryID").unwrap_or_default(),
            "subject": e.string("Subject").unwrap_or_default(),
            "start": start,
            "end": ole_date(&e.val("End").unwrap_or(Value::Null)),
            "all_day": e.boolean("AllDayEvent").unwrap_or(false),
            "location": e.string("Location").unwrap_or_default(),
            "organizer": e.string("Organizer").unwrap_or_default(),
        }));
        if events.len() >= limit {
            break;
        }
        next = found.call("GetNext", &[])?;
    }
    let n = events.len();
    Ok(Done::counted(
        json!({"from": from, "to": to_exclusive, "events": events}),
        n,
    ))
}

fn create_event(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: CreateEventArgs = args(v)?;
    let start = check_date(&a.start)?;
    let e = app
        .call("CreateItem", &[Arg::I32(OL_APPOINTMENT_ITEM)])?
        .object("CreateItem")?;
    e.put("Subject", Arg::Str(&a.subject))?;
    if a.all_day {
        e.put("AllDayEvent", Arg::Bool(true))?;
    }
    e.put("Start", Arg::Str(&start))?;
    match a.end.as_deref() {
        Some(end) => e.put("End", Arg::Str(&check_date(end)?))?,
        None => e.put(
            "Duration",
            Arg::I32(i32::try_from(a.duration_minutes.unwrap_or(30)).unwrap_or(30)),
        )?,
    }
    if let Some(loc) = a.location.as_deref() {
        e.put("Location", Arg::Str(loc))?;
    }
    if let Some(body) = a.body.as_deref() {
        e.put("Body", Arg::Str(body))?;
    }
    if let Some(min) = a.reminder_minutes {
        e.put("ReminderSet", Arg::Bool(true))?;
        e.put(
            "ReminderMinutesBeforeStart",
            Arg::I32(i32::try_from(min).unwrap_or(15)),
        )?;
    }
    e.call("Save", &[])?;
    Ok(Done::new(ok(&[
        ("entry_id", json!(e.string("EntryID").unwrap_or_default())),
        ("start", json!(ole_date(&e.val("Start").unwrap_or(Value::Null)))),
        ("end", json!(ole_date(&e.val("End").unwrap_or(Value::Null)))),
    ])))
}

fn find_contacts(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ContactsArgs = args(v)?;
    let q = a.query.trim().to_lowercase();
    if q.is_empty() {
        return Err(OfficeError::InvalidArgument("query is empty".into()));
    }
    let limit = count_in("limit", a.limit, 20, 1, MAX_ITEMS)? as usize;
    let items = default_folder(app, OL_FOLDER_CONTACTS)?.obj("Items")?;
    let mut found = Vec::new();
    let mut next = items.call("GetFirst", &[])?;
    let mut seen = 0;
    while let crate::dispatch::Out::Object(c) = next {
        seen += 1;
        let name = c.string("FullName").unwrap_or_default();
        let company = c.string("CompanyName").unwrap_or_default();
        let email = c.string("Email1Address").unwrap_or_default();
        if [&name, &company, &email]
            .iter()
            .any(|f| f.to_lowercase().contains(&q))
        {
            found.push(json!({
                "name": name,
                "company": company,
                "email": email,
                "phone": c.string("BusinessTelephoneNumber").unwrap_or_default(),
                "mobile": c.string("MobileTelephoneNumber").unwrap_or_default(),
            }));
            if found.len() >= limit {
                break;
            }
        }
        if seen >= 20_000 {
            break;
        }
        next = items.call("GetNext", &[])?;
    }
    let n = found.len();
    Ok(Done::counted(json!({"contacts": found}), n))
}

/// A new, empty message window (tile).
pub(crate) fn create_blank(app: &Dispatch) -> Result<String, OfficeError> {
    let m = app
        .call("CreateItem", &[Arg::I32(OL_MAIL_ITEM)])?
        .object("CreateItem")?;
    m.call("Display", &[Arg::Bool(false)])?;
    Ok("new message".into())
}

/// `OlImportance` of a name.
fn importance(name: &str) -> Result<i32, OfficeError> {
    match oa_office::values::normalize_name(name).as_str() {
        "low" | "低" => Ok(0),
        "normal" | "普通" => Ok(1),
        "high" | "高" | "重要" => Ok(2),
        _ => Err(OfficeError::InvalidArgument(format!(
            "importance “{name}”: low, normal or high"
        ))),
    }
}

/// Attach files, refusing any that is not an existing file at an absolute path.
fn attach_files(mail: &Dispatch, paths: &[String]) -> Result<(), OfficeError> {
    for p in paths {
        let path = super::check_path(p, &[])?;
        if !std::path::Path::new(&path).is_file() {
            return Err(OfficeError::InvalidArgument(format!("no file at {path}")));
        }
    }
    let list = mail.obj("Attachments")?;
    for p in paths {
        list.call("Add", &[Arg::Str(p.trim())])?;
    }
    Ok(())
}

fn update_draft(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: UpdateDraftArgs = args(v)?;
    if a.body.is_some() && a.append.is_some() {
        return Err(OfficeError::InvalidArgument(
            "give body (replace) or append, not both".into(),
        ));
    }
    let nothing = a.to.is_none()
        && a.cc.is_none()
        && a.bcc.is_none()
        && a.subject.is_none()
        && a.body.is_none()
        && a.append.is_none()
        && a.attach.is_empty()
        && a.remove_attachments.is_empty()
        && a.importance.is_none();
    if nothing {
        return Err(OfficeError::InvalidArgument(
            "give at least one field to change".into(),
        ));
    }
    let mail = namespace(app)?
        .call("GetItemFromID", &[Arg::Str(&a.entry_id)])
        .map_err(|_| OfficeError::InvalidArgument(format!("no Outlook item with entry_id {}", a.entry_id)))?
        .object("GetItemFromID")?;
    if mail.int("Class").unwrap_or(0) != OL_CLASS_MAIL || mail.boolean("Sent").unwrap_or(false) {
        return Err(OfficeError::InvalidArgument(
            "that item is not an unsent message draft".into(),
        ));
    }
    for (prop, value) in [
        ("To", &a.to),
        ("CC", &a.cc),
        ("BCC", &a.bcc),
        ("Subject", &a.subject),
        ("Body", &a.body),
    ] {
        if let Some(v) = value {
            mail.put(prop, Arg::Str(v))?;
        }
    }
    if let Some(more) = &a.append {
        let body = mail.string("Body").unwrap_or_default();
        mail.put("Body", Arg::Str(&format!("{}\r\n{more}", body.trim_end())))?;
    }
    if let Some(i) = a.importance.as_deref() {
        mail.put("Importance", Arg::I32(importance(i)?))?;
    }
    if !a.remove_attachments.is_empty() {
        let list = mail.obj("Attachments")?;
        for name in &a.remove_attachments {
            let mut found = false;
            for i in (1..=list.int("Count")?).rev() {
                let item = list
                    .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))])?
                    .object("Attachment")?;
                if item
                    .string("FileName")
                    .unwrap_or_default()
                    .eq_ignore_ascii_case(name)
                {
                    item.call("Delete", &[])?;
                    found = true;
                }
            }
            if !found {
                return Err(OfficeError::InvalidArgument(format!(
                    "the draft has no attachment named {name}"
                )));
            }
        }
    }
    attach_files(&mail, &a.attach)?;
    mail.call("Save", &[])?;
    let _ = mail.call("Display", &[Arg::Bool(false)]);
    let list = mail.obj("Attachments")?;
    let names: Vec<String> = (1..=list.int("Count").unwrap_or(0))
        .filter_map(|i| list.call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(1))]).ok())
        .filter_map(|o| o.object("Attachment").ok())
        .map(|a| a.string("FileName").unwrap_or_default())
        .collect();
    Ok(Done::new(ok(&[
        ("entry_id", json!(mail.string("EntryID").unwrap_or_default())),
        ("to", json!(mail.string("To").unwrap_or_default())),
        ("subject", json!(mail.string("Subject").unwrap_or_default())),
        ("attachments", json!(names)),
    ])))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_filter_quotes_and_escapes_wildcards() {
        let f = dasl_contains("O'Brien 50%_off");
        assert!(f.starts_with("@SQL=("));
        assert!(f.contains("LIKE '%O''Brien 50[%][_]off%'"), "{f}");
        assert_eq!(f.matches("LIKE").count(), 2, "subject and body");
    }

    #[test]
    fn folders_have_names() {
        assert_eq!(folder_id(None).ok(), Some(OL_FOLDER_INBOX));
        assert_eq!(folder_id(Some("Sent")).ok(), Some(OL_FOLDER_SENT));
        assert!(folder_id(Some("archive")).is_err());
    }

    #[test]
    fn day_arithmetic_rolls_months_years_and_leap_days() {
        assert_eq!(next_day("2026-10-01 00:00"), "2026-10-02 00:00");
        assert_eq!(next_day("2026-09-30 13:00"), "2026-10-01 00:00");
        assert_eq!(next_day("2026-12-31 00:00"), "2027-01-01 00:00");
        assert_eq!(next_day("2028-02-28 00:00"), "2028-02-29 00:00");
        assert_eq!(next_day("2026-02-28 00:00"), "2026-03-01 00:00");
        assert_eq!(next_day("2100-02-28 00:00"), "2100-03-01 00:00");
    }

    #[test]
    fn events_overlapping_the_range_are_asked_for() {
        assert_eq!(
            overlap_filter("2026-10-01 00:00", "2026-10-08 00:00"),
            "[Start] < '2026-10-08 00:00' AND [End] > '2026-10-01 00:00'"
        );
    }

    #[test]
    fn today_is_a_plausible_date() {
        let t = today();
        assert_eq!(t.len(), 16);
        assert!(check_date(&t).is_ok(), "{t}");
    }

    #[test]
    fn importance_names_and_draft_changes_are_checked() {
        assert_eq!(importance("High").ok(), Some(2));
        assert_eq!(importance("低").ok(), Some(0));
        assert!(importance("urgent").is_err());
        let a: UpdateDraftArgs = args(&json!({"entry_id": "x", "append": "p.s."})).expect("parse");
        assert_eq!(a.append.as_deref(), Some("p.s."));
        assert!(
            args::<UpdateDraftArgs>(&json!({"entry_id": "x", "attachments": []})).is_err(),
            "attach, not attachments"
        );
    }
}
