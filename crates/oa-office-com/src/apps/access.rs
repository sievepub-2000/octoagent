//! `access.*`: Access databases through DAO (`Application.DBEngine`).
//!
//! Modelled on the Access MCP servers (brickly26/MS-Access-mcp, jcolozzi/MCP-Access): list the
//! tables and saved queries, describe a table, run a read-only query, run an action query, create
//! a database. The engine is taken from a private hidden Access instance rather than instantiated
//! in-process, so it works whether Office is 32- or 64-bit; each call opens the database file and
//! closes it again, so no lock is held between calls.

use oa_office::OfficeError;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Done, Spec, args, cap, check_of, check_path, count_in, destructive, ok, read, save, schema_of};
use crate::dispatch::{Arg, Dispatch};

/// DAO `dbOpenForwardOnly` (RecordsetTypeEnum).
const DB_OPEN_FORWARD_ONLY: i32 = 8;
/// DAO `dbFailOnError` (RecordsetOptionEnum): roll back and raise on any error.
const DB_FAIL_ON_ERROR: i32 = 128;
/// DAO `dbSystemObject` table attribute.
const DB_SYSTEM_OBJECT: i64 = 0x8000_0002;
/// DAO `dbLangGeneral`: locale of a new database.
const DB_LANG_GENERAL: &str = ";LANGID=0x0409;CP=1252;COUNTRY=0";
/// DAO `dbVersion120`: the .accdb format (Access 2007 and later).
const DB_VERSION_120: i32 = 128;
/// DAO `dbVersion40`: the .mdb format (Jet 4).
const DB_VERSION_40: i32 = 64;

const EXTENSIONS: &[&str] = &["accdb", "mdb"];

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PathArgs {
    /// Absolute path of the database file (.accdb or .mdb).
    path: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TableArgs {
    /// Absolute path of the database file (.accdb or .mdb).
    path: String,
    /// Table name as listed by access.list_tables.
    table: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct QueryArgs {
    /// Absolute path of the database file (.accdb or .mdb).
    path: String,
    /// One Access SQL SELECT statement (TRANSFORM crosstabs too).
    sql: String,
    /// Most rows to return, 1-1000 (default 100).
    #[serde(default)]
    #[schemars(range(min = 1, max = 1000))]
    limit: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecuteArgs {
    /// Absolute path of the database file (.accdb or .mdb).
    path: String,
    /// One Access SQL action statement: INSERT, UPDATE, DELETE, SELECT … INTO, CREATE / ALTER / DROP.
    sql: String,
}

pub(crate) static SPECS: &[Spec] = &[
    Spec {
        name: "access.list_tables",
        description: "List the tables (with row counts; linked tables flagged) and saved queries of an Access database. Example: {\"path\":\"C:\\\\Data\\\\sales.accdb\"}",
        schema: schema_of::<PathArgs>,
        check: check_of::<PathArgs>,
        risk: read,
        title: "Listing Access tables",
        run: list_tables,
        untrusted: false,
    },
    Spec {
        name: "access.describe_table",
        description: "Columns of one Access table: name, type, size, required. Example: {\"path\":\"C:\\\\Data\\\\sales.accdb\",\"table\":\"Orders\"}",
        schema: schema_of::<TableArgs>,
        check: check_of::<TableArgs>,
        risk: read,
        title: "Reading an Access table's columns",
        run: describe_table,
        untrusted: false,
    },
    Spec {
        name: "access.query",
        description: "Run one read-only Access SQL SELECT and get columns and rows (at most 1000). Changes are refused here; use access.execute. Example: {\"path\":\"C:\\\\Data\\\\sales.accdb\",\"sql\":\"SELECT TOP 10 * FROM Orders ORDER BY OrderDate DESC\"}",
        schema: schema_of::<QueryArgs>,
        check: check_of::<QueryArgs>,
        risk: read,
        title: "Querying an Access database",
        run: query,
        untrusted: false,
    },
    Spec {
        name: "access.execute",
        description: "Run one Access SQL action statement (INSERT, UPDATE, DELETE, SELECT INTO, CREATE/ALTER/DROP TABLE) and get the number of affected records. It cannot be undone and the user is asked first. Example: {\"path\":\"C:\\\\Data\\\\sales.accdb\",\"sql\":\"UPDATE Orders SET Status='Shipped' WHERE ID=42\"}",
        schema: schema_of::<ExecuteArgs>,
        check: check_of::<ExecuteArgs>,
        risk: destructive,
        title: "Changing an Access database",
        run: execute,
        untrusted: false,
    },
    Spec {
        name: "access.create_database",
        description: "Create a new empty Access database file (.accdb, or .mdb for the old format); fails if the file exists. Create tables afterwards with access.execute (CREATE TABLE …). Example: {\"path\":\"C:\\\\Users\\\\me\\\\Documents\\\\inventory.accdb\"}",
        schema: schema_of::<PathArgs>,
        check: check_of::<PathArgs>,
        risk: save,
        title: "Creating an Access database",
        run: create_database,
        untrusted: false,
    },
];

/// Opens `path` with the engine of `app` (a hidden Access), runs `f`, closes the database.
fn with_db<T>(
    app: &Dispatch,
    path: &str,
    read_only: bool,
    f: impl FnOnce(&Dispatch) -> Result<T, OfficeError>,
) -> Result<T, OfficeError> {
    let path = check_path(path, EXTENSIONS)?;
    if !std::path::Path::new(&path).is_file() {
        return Err(OfficeError::InvalidArgument(format!("no database at {path}")));
    }
    let engine = app.obj("DBEngine")?;
    // OpenDatabase(Name, Options = exclusive?, ReadOnly)
    let db = engine
        .call(
            "OpenDatabase",
            &[Arg::Str(&path), Arg::Bool(false), Arg::Bool(read_only)],
        )?
        .object("OpenDatabase")?;
    let result = f(&db);
    let _ = db.call("Close", &[]);
    result
}

/// Tables users care about: no `MSys*` / `~TMP` / system objects.
fn user_table(name: &str, attributes: i64) -> bool {
    !(name.starts_with("MSys")
        || name.starts_with('~')
        || name.starts_with("USys")
        || attributes & DB_SYSTEM_OBJECT != 0)
}

pub(super) fn list_tables(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: PathArgs = args(v)?;
    with_db(app, &a.path, true, |db| {
        let defs = db.obj("TableDefs")?;
        let mut tables = Vec::new();
        for i in 0..defs.int("Count")? {
            let Some(td) = super::item(&defs, Arg::I32(i32::try_from(i).unwrap_or(0)))? else {
                continue;
            };
            let name = td.string("Name")?;
            let attributes = td.int("Attributes").unwrap_or(0);
            if !user_table(&name, attributes) {
                continue;
            }
            let connect = td.string("Connect").unwrap_or_default();
            // RecordCount is exact for local tables and -1 for linked ones.
            let rows = td.int("RecordCount").unwrap_or(-1);
            tables.push(json!({
                "name": name,
                "rows": if connect.is_empty() { json!(rows) } else { Value::Null },
                "linked": !connect.is_empty(),
            }));
        }
        let defs = db.obj("QueryDefs")?;
        let mut queries = Vec::new();
        for i in 0..defs.int("Count")? {
            let Some(q) = super::item(&defs, Arg::I32(i32::try_from(i).unwrap_or(0)))? else {
                continue;
            };
            let name = q.string("Name")?;
            // Hidden queries behind forms and reports start with "~sq_".
            if name.starts_with('~') {
                continue;
            }
            let (sql, _) = cap(&q.string("SQL").unwrap_or_default(), 400);
            queries.push(json!({"name": name, "sql": sql}));
        }
        let n = tables.len();
        Ok(Done::counted(json!({"tables": tables, "queries": queries}), n))
    })
}

/// DAO `DataTypeEnum` → name.
fn type_name(t: i64) -> &'static str {
    match t {
        1 => "Yes/No",
        2 => "Byte",
        3 => "Integer",
        4 => "Long Integer",
        5 => "Currency",
        6 => "Single",
        7 => "Double",
        8 => "Date/Time",
        9 => "Binary",
        10 => "Short Text",
        11 => "OLE Object",
        12 => "Long Text",
        15 => "Replication ID",
        16 => "Large Number",
        17 => "VarBinary",
        18 => "Char",
        19 => "Numeric",
        20 => "Decimal",
        21 => "Float",
        22 => "Time",
        23 => "Timestamp",
        101 => "Attachment",
        102..=109 => "Multi-value",
        _ => "Other",
    }
}

pub(super) fn describe_table(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: TableArgs = args(v)?;
    with_db(app, &a.path, true, |db| {
        let td = db
            .obj("TableDefs")?
            .call("Item", &[Arg::Str(&a.table)])
            .map_err(|_| OfficeError::InvalidArgument(format!("no table named '{}'", a.table)))?
            .object("TableDef")?;
        let fields = td.obj("Fields")?;
        let mut cols = Vec::new();
        for i in 0..fields.int("Count")? {
            let Some(f) = super::item(&fields, Arg::I32(i32::try_from(i).unwrap_or(0)))? else {
                continue;
            };
            let t = f.int("Type").unwrap_or(0);
            cols.push(json!({
                "name": f.string("Name")?,
                "type": type_name(t),
                "size": f.int("Size").unwrap_or(0),
                "required": f.boolean("Required").unwrap_or(false),
            }));
        }
        let n = cols.len();
        Ok(Done::counted(json!({"table": a.table, "columns": cols}), n))
    })
}

/// The statement with comments and string literals blanked out, upper-cased, for keyword checks.
fn code_only(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                // Skip to the closing quote; a doubled quote is an escaped one.
                let quote = c;
                loop {
                    match chars.next() {
                        None => break,
                        Some(x) if x == quote => {
                            if chars.peek() == Some(&quote) {
                                chars.next();
                            } else {
                                break;
                            }
                        }
                        Some(_) => {}
                    }
                }
                out.push_str(" '' ");
            }
            '[' => {
                // Bracketed names may hold any keyword: [Select Into].
                for x in chars.by_ref() {
                    if x == ']' {
                        break;
                    }
                }
                out.push_str(" [] ");
            }
            '-' if chars.peek() == Some(&'-') => {
                for x in chars.by_ref() {
                    if x == '\n' {
                        break;
                    }
                }
                out.push(' ');
            }
            other => out.extend(other.to_uppercase()),
        }
    }
    out
}

/// Why a statement is not a plain read, or `None` when it is.
fn not_read_only(sql: &str) -> Option<String> {
    let code = code_only(sql);
    let words: Vec<&str> = code
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    match words.first().copied() {
        Some("SELECT" | "TRANSFORM") => {}
        Some(other) => return Some(format!("{other} changes the database; use access.execute")),
        None => return Some("the statement is empty".into()),
    }
    if words.contains(&"INTO") {
        return Some("SELECT … INTO creates a table; use access.execute".into());
    }
    let body = code.trim_end().trim_end_matches(';');
    if body.contains(';') {
        return Some("send one statement at a time".into());
    }
    None
}

/// A cell for the model: dates as text, long text capped.
fn cell(v: Value) -> Value {
    match v {
        Value::String(s) => {
            let (s, cut) = cap(&s, 500);
            if cut { json!(format!("{s}…")) } else { json!(s) }
        }
        Value::Object(_) => json!("<object>"),
        other => other,
    }
}

pub(super) fn query(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: QueryArgs = args(v)?;
    if let Some(why) = not_read_only(&a.sql) {
        return Err(OfficeError::InvalidArgument(why));
    }
    let limit = count_in("limit", a.limit, 100, 1, 1000)? as usize;
    with_db(app, &a.path, true, |db| {
        let rs = db
            .call(
                "OpenRecordset",
                &[Arg::Str(&a.sql), Arg::I32(DB_OPEN_FORWARD_ONLY)],
            )?
            .object("OpenRecordset")?;
        let fields = rs.obj("Fields")?;
        let n_fields = fields.int("Count")?;
        let mut columns = Vec::new();
        let mut types = Vec::new();
        for i in 0..n_fields {
            let f = fields
                .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(0))])?
                .object("Field")?;
            columns.push(f.string("Name")?);
            types.push(f.int("Type").unwrap_or(0));
        }
        let mut rows = Vec::new();
        let mut truncated = false;
        while !rs.boolean("EOF")? {
            if rows.len() == limit {
                truncated = true;
                break;
            }
            let mut row = Vec::with_capacity(columns.len());
            for (i, t) in types.iter().enumerate() {
                let f = fields
                    .call("Item", &[Arg::I32(i32::try_from(i).unwrap_or(0))])?
                    .object("Field")?;
                let value = f.val("Value").unwrap_or(Value::Null);
                row.push(if *t == 8 {
                    json!(super::ole_date(&value))
                } else {
                    cell(value)
                });
            }
            rows.push(Value::Array(row));
            rs.call("MoveNext", &[])?;
        }
        let _ = rs.call("Close", &[]);
        let n = rows.len();
        Ok(Done::counted(
            json!({"columns": columns, "rows": rows, "truncated": truncated}),
            n,
        ))
    })
}

pub(super) fn execute(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: ExecuteArgs = args(v)?;
    let code = code_only(&a.sql);
    if code.trim_end().trim_end_matches(';').contains(';') {
        return Err(OfficeError::InvalidArgument(
            "send one statement at a time".into(),
        ));
    }
    with_db(app, &a.path, false, |db| {
        db.call("Execute", &[Arg::Str(&a.sql), Arg::I32(DB_FAIL_ON_ERROR)])?;
        let affected = db.int("RecordsAffected").unwrap_or(0);
        Ok(Done::new(ok(&[("records_affected", json!(affected))])))
    })
}

pub(super) fn create_database(app: &Dispatch, v: &Value) -> Result<Done, OfficeError> {
    let a: PathArgs = args(v)?;
    let path = check_path(&a.path, EXTENSIONS)?;
    if std::path::Path::new(&path).exists() {
        return Err(OfficeError::InvalidArgument(format!("{path} already exists")));
    }
    let version = if path.to_ascii_lowercase().ends_with(".mdb") {
        DB_VERSION_40
    } else {
        DB_VERSION_120
    };
    let engine = app.obj("DBEngine")?;
    let db = engine
        .call(
            "CreateDatabase",
            &[Arg::Str(&path), Arg::Str(DB_LANG_GENERAL), Arg::I32(version)],
        )?
        .object("CreateDatabase")?;
    let _ = db.call("Close", &[]);
    Ok(Done::new(ok(&[("path", json!(path))])))
}

/// A new database in the user's Documents folder, open in a visible Access of its own (tile).
pub(crate) fn create_blank() -> Result<String, OfficeError> {
    let docs = std::env::var("USERPROFILE")
        .map(|p| std::path::PathBuf::from(p).join("Documents"))
        .map_err(|_| OfficeError::Com("no user profile folder".into()))?;
    let path = (1..1000)
        .map(|n| docs.join(format!("Database{n}.accdb")))
        .find(|p| !p.exists())
        .ok_or_else(|| OfficeError::Com("no free DatabaseN.accdb name in Documents".into()))?;
    let path = path.display().to_string();
    let app = crate::attach::new_instance("Access.Application")?;
    app.call("NewCurrentDatabase", &[Arg::Str(&path)])?;
    app.put("Visible", Arg::Bool(true))?;
    // Leave it to the user: it stays open when our reference goes.
    let _ = app.put("UserControl", Arg::Bool(true));
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_selects_count_as_reads() {
        assert_eq!(not_read_only("SELECT * FROM Orders"), None);
        assert_eq!(not_read_only("  select top 5 [Name] from [Select Into] ;"), None);
        assert_eq!(
            not_read_only("TRANSFORM Sum(x) SELECT y FROM t GROUP BY y PIVOT z"),
            None
        );
        assert_eq!(
            not_read_only("SELECT 'a;b', \"INTO\" FROM t"),
            None,
            "quoted text is data"
        );
        assert_eq!(
            not_read_only("SELECT 'it''s' FROM t -- INTO later\n"),
            None,
            "doubled quotes and comments"
        );
        assert!(not_read_only("DELETE FROM Orders").is_some());
        assert!(not_read_only("SELECT * INTO Copy FROM Orders").is_some());
        assert!(not_read_only("SELECT 1; DROP TABLE t").is_some());
        assert!(not_read_only("   ").is_some());
    }

    #[test]
    fn system_tables_are_hidden() {
        assert!(!user_table("MSysObjects", 0));
        assert!(!user_table("~TMPCLP1", 0));
        assert!(!user_table("Hidden", 0x8000_0002));
        assert!(user_table("Orders", 0));
    }

    #[test]
    fn dao_types_have_names() {
        assert_eq!(type_name(10), "Short Text");
        assert_eq!(type_name(4), "Long Integer");
        assert_eq!(type_name(104), "Multi-value");
        assert_eq!(type_name(999), "Other");
    }
}
