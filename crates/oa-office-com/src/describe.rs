//! Type-library reflection (F2): what an Office object really offers — its methods and properties
//! with parameters and types — and the values of an enumeration (`MsoAnimEffect`,
//! `PpEntryEffect` …), read from the type library Office itself ships (`IDispatch::GetTypeInfo`,
//! `ITypeInfo`, `ITypeLib`). For checking a member or a constant before writing a macro or an
//! object-model call, instead of relying on memory (five wrong enumeration values so far).
//!
//! Enumerations often live in a library the application's own one only references (the Office
//! shared library, `mso.dll`, holds the `Mso…` enums), so the search follows the libraries that
//! the application's types refer to.

#![allow(unsafe_code)] // ITypeInfo / ITypeLib are FFI; each block says why it is sound.

use oa_office::{OfficeError, OmMemberDoc, OmTypeDoc};
use windows::Win32::System::Com::{
    FUNCFLAG_FHIDDEN, FUNCFLAG_FRESTRICTED, INVOKE_FUNC, INVOKE_PROPERTYGET, INVOKE_PROPERTYPUT,
    INVOKE_PROPERTYPUTREF, ITypeInfo, ITypeLib, TKIND_ENUM, TYPEDESC,
};
use windows::Win32::System::Ole::PARAMFLAG_FOPT;
use windows::Win32::System::Variant::{
    VARIANT, VT_BOOL, VT_BSTR, VT_CY, VT_DATE, VT_DISPATCH, VT_I1, VT_I2, VT_I4, VT_I8, VT_INT, VT_PTR,
    VT_R4, VT_R8, VT_SAFEARRAY, VT_UI1, VT_UI2, VT_UI4, VT_UINT, VT_UNKNOWN, VT_USERDEFINED, VT_VARIANT,
    VT_VOID,
};
use windows_core::BSTR;

use crate::dispatch::Dispatch;
use crate::session::Session;

/// `MEMBERID_NIL`: the type itself.
const MEMBERID_NIL: i32 = -1;
/// Libraries followed when looking for an enumeration.
const MAX_LIBRARIES: usize = 8;
/// Types of the application's library scanned for references to other libraries.
const MAX_SCANNED_TYPES: u32 = 400;
/// IDispatch / IUnknown plumbing, never useful to a caller.
const PLUMBING: &[&str] = &[
    "QueryInterface",
    "AddRef",
    "Release",
    "GetTypeInfoCount",
    "GetTypeInfo",
    "GetIDsOfNames",
    "Invoke",
];

fn com(e: windows_core::Error) -> OfficeError {
    OfficeError::Com(e.message())
}

/// `enum:<Name>` describes an enumeration; anything else is an object path from the document
/// (`""` = the document itself, `Application`, `Slides(1).TimeLine.MainSequence` …).
pub(crate) fn describe(s: &Session, type_name: &str) -> Result<OmTypeDoc, OfficeError> {
    let version = s.application.string("Version").unwrap_or_default();
    let mut doc = match type_name.trim().strip_prefix("enum:") {
        Some(name) => describe_enum(&s.application, name.trim())?,
        None => {
            let path = type_name.trim();
            let object = if path.is_empty() {
                s.document.clone()
            } else {
                s.document.walk(path)?
            };
            describe_object(&object)?
        }
    };
    doc.version = version;
    Ok(doc)
}

fn type_info(object: &Dispatch) -> Result<ITypeInfo, OfficeError> {
    // SAFETY: plain call on a live IDispatch; LOCALE_USER_DEFAULT.
    unsafe { object.raw().GetTypeInfo(0, 0x0400) }.map_err(|e| {
        OfficeError::Unsupported(format!("this object has no type information ({})", e.message()))
    })
}

fn doc_of(ti: &ITypeInfo, memid: i32) -> (String, String) {
    let (mut name, mut doc) = (BSTR::new(), BSTR::new());
    let mut ctx = 0u32;
    // SAFETY: out-parameters we own.
    let _ =
        unsafe { ti.GetDocumentation(memid, Some(&raw mut name), Some(&raw mut doc), &raw mut ctx, None) };
    (name.to_string(), doc.to_string())
}

/// A readable type name ("String", "Long", "Range", "MsoAnimEffect" …).
fn type_name(ti: &ITypeInfo, t: &TYPEDESC) -> String {
    let vt = t.vt;
    let base = match vt {
        v if v == VT_BSTR => "String",
        v if v == VT_I4 || v == VT_INT => "Long",
        v if v == VT_I2 => "Integer",
        v if v == VT_I1 || v == VT_UI1 => "Byte",
        v if v == VT_UI2 || v == VT_UI4 || v == VT_UINT => "Long",
        v if v == VT_I8 => "LongLong",
        v if v == VT_R4 => "Single",
        v if v == VT_R8 => "Double",
        v if v == VT_CY => "Currency",
        v if v == VT_DATE => "Date",
        v if v == VT_BOOL => "Boolean",
        v if v == VT_VARIANT => "Variant",
        v if v == VT_DISPATCH => "Object",
        v if v == VT_UNKNOWN => "Unknown",
        v if v == VT_VOID => "",
        v if v == VT_SAFEARRAY => "Array",
        v if v == VT_PTR => {
            // SAFETY: for VT_PTR the union holds the pointed-to type.
            let inner = unsafe { t.Anonymous.lptdesc };
            return if inner.is_null() {
                String::new()
            } else {
                // SAFETY: owned by the FUNCDESC being read, alive until it is released.
                type_name(ti, unsafe { &*inner })
            };
        }
        v if v == VT_USERDEFINED => {
            // SAFETY: for VT_USERDEFINED the union holds the referenced type.
            let href = unsafe { t.Anonymous.hreftype };
            // SAFETY: plain lookup on a live ITypeInfo.
            return match unsafe { ti.GetRefTypeInfo(href) } {
                Ok(r) => doc_of(&r, MEMBERID_NIL).0,
                Err(_) => "Object".into(),
            };
        }
        _ => "Variant",
    };
    base.to_owned()
}

fn describe_object(object: &Dispatch) -> Result<OmTypeDoc, OfficeError> {
    let ti = type_info(object)?;
    let (name, _) = doc_of(&ti, MEMBERID_NIL);
    // SAFETY: released below with ReleaseTypeAttr.
    let attr = unsafe { ti.GetTypeAttr() }.map_err(com)?;
    // SAFETY: valid until released.
    let funcs = unsafe { (*attr).cFuncs };
    // SAFETY: pairs GetTypeAttr.
    unsafe { ti.ReleaseTypeAttr(attr) };
    let mut members: Vec<OmMemberDoc> = Vec::new();
    for i in 0..u32::from(funcs) {
        // SAFETY: index < cFuncs; released below.
        let Ok(fd) = (unsafe { ti.GetFuncDesc(i) }) else {
            continue;
        };
        // SAFETY: valid until ReleaseFuncDesc.
        let f = unsafe { &*fd };
        let hidden = f.wFuncFlags.0 & (FUNCFLAG_FHIDDEN.0 | FUNCFLAG_FRESTRICTED.0) != 0;
        let params_n = usize::try_from(f.cParams).unwrap_or(0);
        let mut names = vec![BSTR::new(); params_n + 1];
        let mut got = 0u32;
        // SAFETY: the buffer holds cParams + 1 names.
        let _ = unsafe { ti.GetNames(f.memid, &mut names, &raw mut got) };
        let member = names.first().map(ToString::to_string).unwrap_or_default();
        if hidden || member.is_empty() || PLUMBING.contains(&member.as_str()) {
            // SAFETY: pairs GetFuncDesc.
            unsafe { ti.ReleaseFuncDesc(fd) };
            continue;
        }
        let optional_from = params_n.saturating_sub(usize::try_from(f.cParamsOpt).unwrap_or(0));
        let mut params = Vec::new();
        for p in 0..params_n {
            // SAFETY: lprgelemdescParam holds cParams entries.
            let e = unsafe { &*f.lprgelemdescParam.add(p) };
            let pname = names
                .get(p + 1)
                .map(ToString::to_string)
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| format!("arg{}", p + 1));
            // SAFETY: the parameter variant of the union, as for every function parameter.
            let flags = unsafe { e.Anonymous.paramdesc.wParamFlags };
            let optional = flags.0 & PARAMFLAG_FOPT.0 != 0 || p >= optional_from && f.cParamsOpt > 0;
            let ty = type_name(&ti, &e.tdesc);
            // A property put's last parameter is the value being set, not an argument.
            let is_value =
                (f.invkind == INVOKE_PROPERTYPUT || f.invkind == INVOKE_PROPERTYPUTREF) && p + 1 == params_n;
            if is_value {
                continue;
            }
            let text = format!("{pname} As {ty}");
            params.push(if optional { format!("[{text}]") } else { text });
        }
        let returns = type_name(&ti, &f.elemdescFunc.tdesc);
        let kind = match f.invkind {
            k if k == INVOKE_FUNC => "method",
            k if k == INVOKE_PROPERTYGET => "get",
            _ => "put",
        };
        let (_, help) = doc_of(&ti, f.memid);
        // SAFETY: pairs GetFuncDesc.
        unsafe { ti.ReleaseFuncDesc(fd) };
        // A property readable and writable is one member.
        if let Some(existing) = members
            .iter_mut()
            .find(|m| m.name == member && m.kind != "method")
        {
            if kind != "method" && existing.kind != kind {
                existing.kind = "property".into();
                if existing.returns.is_empty() {
                    existing.returns = returns;
                }
                continue;
            }
        }
        members.push(OmMemberDoc {
            name: member,
            kind: kind.into(),
            params,
            returns,
            doc: help,
        });
    }
    for m in &mut members {
        m.kind = match m.kind.as_str() {
            "get" => "property (read-only)".into(),
            "put" => "property (write-only)".into(),
            other => other.to_owned(),
        };
    }
    members.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
    Ok(OmTypeDoc {
        type_name: name,
        members,
        version: String::new(),
    })
}

fn library_of(ti: &ITypeInfo) -> Option<ITypeLib> {
    let mut lib: Option<ITypeLib> = None;
    let mut index = 0u32;
    // SAFETY: out-parameters we own.
    unsafe { ti.GetContainingTypeLib(&raw mut lib, &raw mut index) }.ok()?;
    lib
}

fn library_name(lib: &ITypeLib) -> String {
    let mut name = BSTR::new();
    let mut ctx = 0u32;
    // SAFETY: out-parameters we own; -1 = the library itself.
    let _ = unsafe { lib.GetDocumentation(-1, Some(&raw mut name), None, &raw mut ctx, None) };
    name.to_string()
}

/// The application's library and the libraries its types refer to (Office, stdole …).
fn libraries(application: &Dispatch) -> Result<Vec<ITypeLib>, OfficeError> {
    let main = library_of(&type_info(application)?)
        .ok_or_else(|| OfficeError::Unsupported("the application has no type library".into()))?;
    let mut libs = vec![main.clone()];
    let mut names = vec![library_name(&main)];
    // SAFETY: plain count.
    let count = unsafe { main.GetTypeInfoCount() }.min(MAX_SCANNED_TYPES);
    'types: for i in 0..count {
        // SAFETY: index < count.
        let Ok(ti) = (unsafe { main.GetTypeInfo(i) }) else {
            continue;
        };
        // SAFETY: released below.
        let Ok(attr) = (unsafe { ti.GetTypeAttr() }) else {
            continue;
        };
        // SAFETY: valid until released.
        let funcs = unsafe { (*attr).cFuncs };
        // SAFETY: pairs GetTypeAttr.
        unsafe { ti.ReleaseTypeAttr(attr) };
        for f in 0..u32::from(funcs) {
            // SAFETY: index < cFuncs; released below.
            let Ok(fd) = (unsafe { ti.GetFuncDesc(f) }) else {
                continue;
            };
            // SAFETY: valid until ReleaseFuncDesc.
            let fdesc = unsafe { &*fd };
            let n = usize::try_from(fdesc.cParams).unwrap_or(0);
            for p in 0..n {
                // SAFETY: cParams entries.
                let mut t = unsafe { &(*fdesc.lprgelemdescParam.add(p)).tdesc };
                // SAFETY: follows pointer types to what they point at, all owned by `fdesc`.
                while t.vt == VT_PTR && !unsafe { t.Anonymous.lptdesc }.is_null() {
                    // SAFETY: checked non-null just above; owned by `fdesc` like the outer type.
                    t = unsafe { &*t.Anonymous.lptdesc };
                }
                if t.vt != VT_USERDEFINED {
                    continue;
                }
                // SAFETY: VT_USERDEFINED holds a reference; plain lookups.
                let Some(lib) = (unsafe { ti.GetRefTypeInfo(t.Anonymous.hreftype) })
                    .ok()
                    .and_then(|r| library_of(&r))
                else {
                    continue;
                };
                let name = library_name(&lib);
                if !names.contains(&name) {
                    names.push(name);
                    libs.push(lib);
                }
            }
            // SAFETY: pairs GetFuncDesc.
            unsafe { ti.ReleaseFuncDesc(fd) };
            if libs.len() >= MAX_LIBRARIES {
                break 'types;
            }
        }
    }
    Ok(libs)
}

fn variant_i64(v: &VARIANT) -> Option<i64> {
    i64::try_from(v)
        .ok()
        .or_else(|| i32::try_from(v).ok().map(i64::from))
}

fn describe_enum(application: &Dispatch, wanted: &str) -> Result<OmTypeDoc, OfficeError> {
    if wanted.is_empty() {
        return Err(OfficeError::InvalidArgument(
            "name the enumeration, e.g. enum:MsoAnimEffect".into(),
        ));
    }
    let mut similar = Vec::new();
    for lib in libraries(application)? {
        // SAFETY: plain count.
        let count = unsafe { lib.GetTypeInfoCount() };
        for i in 0..count {
            // SAFETY: index < count.
            if unsafe { lib.GetTypeInfoType(i) }.ok() != Some(TKIND_ENUM) {
                continue;
            }
            // SAFETY: index < count.
            let Ok(ti) = (unsafe { lib.GetTypeInfo(i) }) else {
                continue;
            };
            let (name, _) = doc_of(&ti, MEMBERID_NIL);
            if !name.eq_ignore_ascii_case(wanted) {
                if name.to_ascii_lowercase().contains(&wanted.to_ascii_lowercase()) && similar.len() < 10 {
                    similar.push(name);
                }
                continue;
            }
            // SAFETY: released below.
            let attr = unsafe { ti.GetTypeAttr() }.map_err(com)?;
            // SAFETY: valid until released.
            let vars = unsafe { (*attr).cVars };
            // SAFETY: pairs GetTypeAttr.
            unsafe { ti.ReleaseTypeAttr(attr) };
            let mut members = Vec::new();
            for j in 0..u32::from(vars) {
                // SAFETY: index < cVars; released below.
                let Ok(vd) = (unsafe { ti.GetVarDesc(j) }) else {
                    continue;
                };
                // SAFETY: valid until ReleaseVarDesc; constants carry their value.
                let value = unsafe {
                    let ptr = (*vd).Anonymous.lpvarValue;
                    if ptr.is_null() { None } else { variant_i64(&*ptr) }
                };
                // SAFETY: valid until ReleaseVarDesc.
                let (member, help) = doc_of(&ti, unsafe { (*vd).memid });
                // SAFETY: pairs GetVarDesc.
                unsafe { ti.ReleaseVarDesc(vd) };
                members.push(OmMemberDoc {
                    name: member,
                    kind: "const".into(),
                    params: Vec::new(),
                    returns: value.map(|v| v.to_string()).unwrap_or_default(),
                    doc: help,
                });
            }
            return Ok(OmTypeDoc {
                type_name: name,
                members,
                version: String::new(),
            });
        }
    }
    Err(OfficeError::InvalidArgument(if similar.is_empty() {
        format!("no enumeration called {wanted} in the application's type libraries")
    } else {
        format!("no enumeration called {wanted}; similar: {}", similar.join(", "))
    }))
}
