//! Safe late-bound IDispatch wrapper (§8.4). STA-thread only (`IDispatch` is !Send).

use std::cell::RefCell;
use std::collections::HashMap;

use oa_office::OfficeError;
use serde_json::Value;
use windows::Win32::System::Com::{
    DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT, DISPATCH_PROPERTYPUTREF,
    DISPPARAMS, EXCEPINFO, IDispatch, ITypeInfo,
};
use windows::Win32::System::Variant::VARIANT;
use windows_core::{GUID, HSTRING, PCWSTR};

use crate::hresult::{DISP_E_EXCEPTION, VBA_E_IGNORE, classify};
use crate::variant::OwnedVariant;

/// DISPID_PROPERTYPUT: the named argument that carries the value of a property put.
const DISPID_PROPERTYPUT: i32 = -3;
/// LOCALE_USER_DEFAULT
const LCID: u32 = 0x0400;

/// A late-bound Office object.
#[derive(Clone)]
pub(crate) struct Dispatch {
    inner: IDispatch,
    ids: std::rc::Rc<RefCell<HashMap<String, i32>>>,
    /// Calls through the type library instead of the object's own `IDispatch` (see
    /// [`Dispatch::typed`]).
    typed: Option<std::rc::Rc<Typed>>,
}

/// An interface and its type information, for [`Dispatch::typed`].
struct Typed {
    info: ITypeInfo,
    iface: windows_core::IUnknown,
}

/// A value returned from Office: plain data or another object.
pub(crate) enum Out {
    Value(Value),
    Object(Dispatch),
}

impl Out {
    /// Expect an object (e.g. `Range`), failing with a clear message otherwise.
    pub(crate) fn object(self, what: &str) -> Result<Dispatch, OfficeError> {
        match self {
            Self::Object(d) => Ok(d),
            Self::Value(v) => Err(OfficeError::Com(format!("{what}: expected an object, got {v}"))),
        }
    }
    /// Expect data; objects become `{"$object": true}`.
    pub(crate) fn value(self) -> Value {
        match self {
            Self::Value(v) => v,
            Self::Object(_) => serde_json::json!({"$object": true}),
        }
    }
}

/// An argument for a call.
pub(crate) enum Arg<'a> {
    Json(&'a Value),
    Str(&'a str),
    I32(i32),
    F64(f64),
    Bool(bool),
    Obj(&'a Dispatch),
    Missing,
    /// A by-reference `Long` the method writes back (e.g. Word `Window.GetPoint`).
    OutI32(&'a std::cell::Cell<i32>),
    /// A by-reference `String` the method writes back (OneNote `GetHierarchy`, `CreateNewPage`).
    OutStr(&'a std::cell::RefCell<windows_core::BSTR>),
    /// A one-dimensional array (VBA `Array(…)`, 0-based): AutoFilter value lists, pivot grouping
    /// periods. [`Arg::Json`] turns every JSON array into the two-dimensional block `Value2` takes.
    Array1(&'a [Value]),
}

impl Arg<'_> {
    fn to_variant(&self) -> Result<OwnedVariant, OfficeError> {
        Ok(match self {
            Arg::Json(v) => OwnedVariant::from_json(v).map_err(OfficeError::InvalidArgument)?,
            Arg::Str(s) => OwnedVariant::from_str(s),
            Arg::I32(n) => OwnedVariant::from_i32(*n),
            Arg::F64(f) => OwnedVariant::from_f64(*f),
            Arg::Bool(b) => OwnedVariant::from_bool(*b),
            Arg::Obj(d) => OwnedVariant::from_dispatch(&d.inner),
            Arg::Missing => OwnedVariant::missing(),
            Arg::OutI32(c) => OwnedVariant::byref_i32(c.as_ptr()),
            Arg::OutStr(c) => OwnedVariant::byref_bstr(c.as_ptr()),
            Arg::Array1(items) => OwnedVariant::from_json_1d(items).map_err(OfficeError::InvalidArgument)?,
        })
    }
}

impl Dispatch {
    pub(crate) fn new(inner: IDispatch) -> Self {
        Self {
            inner,
            ids: std::rc::Rc::default(),
            typed: None,
        }
    }

    /// The same object, called through `ITypeInfo::Invoke` on its dual interface `iid` with the
    /// type library loaded from `tlb` (a file, or `exe\n` for a resource). For programs whose own
    /// `IDispatch` cannot find their type library — OneNote in 64-bit Office registers it for
    /// Win32 only, so every late-bound call fails with TYPE_E_LIBNOTREGISTERED.
    pub(crate) fn typed(&self, tlb: &str, iid: GUID) -> Result<Self, OfficeError> {
        use windows::Win32::System::Ole::{LoadTypeLibEx, REGKIND_NONE};
        use windows_core::Interface;
        let wide = HSTRING::from(tlb);
        // SAFETY: `wide` is a valid NUL-terminated path for the duration of the call.
        let lib = unsafe { LoadTypeLibEx(PCWSTR(wide.as_ptr()), REGKIND_NONE) }
            .map_err(|e| OfficeError::Com(format!("cannot load the type library {tlb}: {e}")))?;
        let com = |e: windows_core::Error| OfficeError::Com(format!("type library {tlb}: {e}"));
        // SAFETY: plain COM calls on a live type library.
        let info = unsafe {
            let dispatch_side = lib.GetTypeInfoOfGuid(&iid).map_err(com)?;
            // A dual interface: index -1 is its vtable side, which ITypeInfo::Invoke needs.
            match dispatch_side.GetRefTypeOfImplType(u32::MAX) {
                Ok(href) => dispatch_side.GetRefTypeInfo(href).map_err(com)?,
                Err(_) => dispatch_side,
            }
        };
        let mut raw = std::ptr::null_mut();
        // SAFETY: `raw` receives an AddRef'ed interface pointer on success, owned by `from_raw`.
        let iface = unsafe {
            self.inner.query(&iid, &mut raw).ok().map_err(com)?;
            windows_core::IUnknown::from_raw(raw)
        };
        Ok(Self {
            inner: self.inner.clone(),
            ids: std::rc::Rc::default(),
            typed: Some(std::rc::Rc::new(Typed { info, iface })),
        })
    }

    pub(crate) fn raw(&self) -> &IDispatch {
        &self.inner
    }

    fn dispid(&self, name: &str) -> Result<i32, OfficeError> {
        let key = name.to_ascii_lowercase();
        if let Some(id) = self.ids.borrow().get(&key) {
            return Ok(*id);
        }
        let wide = HSTRING::from(name);
        let names = [PCWSTR(wide.as_ptr())];
        let mut id = 0i32;
        match &self.typed {
            // SAFETY: `names` holds one valid NUL-terminated wide string that outlives the call; `id` receives one MEMBERID.
            Some(t) => unsafe { t.info.GetIDsOfNames(names.as_ptr(), 1, &mut id) },
            // SAFETY: `names` holds one valid NUL-terminated wide string that outlives the call; `id` receives one DISPID.
            None => unsafe {
                self.inner
                    .GetIDsOfNames(&GUID::zeroed(), names.as_ptr(), 1, LCID, &mut id)
            },
        }
        .map_err(|e| classify(e.code().0, name, None))?;
        self.ids.borrow_mut().insert(key, id);
        Ok(id)
    }

    fn invoke(
        &self,
        name: &str,
        flags: DISPATCH_FLAGS,
        args: &[Arg<'_>],
        put: bool,
    ) -> Result<Out, OfficeError> {
        let id = self.dispid(name)?;
        // COM wants arguments in reverse order.
        let mut vars: Vec<OwnedVariant> = args.iter().rev().map(Arg::to_variant).collect::<Result<_, _>>()?;
        let mut put_id = DISPID_PROPERTYPUT;
        let params = DISPPARAMS {
            rgvarg: if vars.is_empty() {
                std::ptr::null_mut()
            } else {
                vars.as_mut_ptr().cast::<VARIANT>()
            },
            rgdispidNamedArgs: if put { &mut put_id } else { std::ptr::null_mut() },
            cArgs: u32::try_from(vars.len()).unwrap_or(u32::MAX),
            cNamedArgs: u32::from(put),
        };
        // Excel refuses automation with VBA_E_IGNORE while the user is typing in a cell; that
        // error comes back directly, not through the message filter, so it is retried here with
        // the same patience (the user may be editing the workbook at the same time as the agent).
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_millis(u64::from(crate::filter::timeout_ms()));
        let mut pause_ms = 100;
        let mut result: OwnedVariant;
        loop {
            result = OwnedVariant::default();
            let mut excep = EXCEPINFO::default();
            let mut arg_err = 0u32;
            let hr = match &self.typed {
                // SAFETY: as for the plain call below; `iface` is the interface the type information
                // describes, alive while `self` is.
                Some(t) => unsafe {
                    t.info.Invoke(
                        windows_core::Interface::as_raw(&t.iface),
                        id,
                        flags,
                        std::ptr::from_ref(&params).cast_mut(),
                        std::ptr::from_mut(&mut result.0),
                        std::ptr::from_mut(&mut excep),
                        std::ptr::from_mut(&mut arg_err),
                    )
                },
                // SAFETY: `params` points at `vars` (OwnedVariant is repr(transparent) over VARIANT)
                // and at `put_id`, all alive for the duration of the call; out-params point at
                // locals we own.
                None => unsafe {
                    self.inner.Invoke(
                        id,
                        &GUID::zeroed(),
                        LCID,
                        flags,
                        &params,
                        Some(std::ptr::from_mut(&mut result.0)),
                        Some(std::ptr::from_mut(&mut excep)),
                        Some(std::ptr::from_mut(&mut arg_err)),
                    )
                },
            };
            let Err(e) = hr else { break };
            let code = e.code().0;
            let effective = if code == DISP_E_EXCEPTION && excep.scode != 0 {
                excep.scode
            } else {
                code
            };
            if effective == VBA_E_IGNORE && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(pause_ms));
                pause_ms = (pause_ms * 2).min(500);
                continue;
            }
            let detail = if code == DISP_E_EXCEPTION {
                Some(excep.bstrDescription.to_string()).filter(|s| !s.is_empty())
            } else {
                None
            };
            // EXCEPINFO owns BSTRs; windows-rs drops them with the struct.
            return Err(classify(effective, name, detail));
        }
        drop(vars);
        Ok(match result.as_dispatch() {
            Some(d) => Out::Object(Dispatch::new(d)),
            None => Out::Value(result.to_json()),
        })
    }

    /// Property get (with optional index arguments, e.g. `Paragraphs(3)` → `get("Paragraphs", [3])` then `Item`).
    pub(crate) fn get(&self, name: &str, args: &[Arg<'_>]) -> Result<Out, OfficeError> {
        // Collections are both callable and indexable; METHOD|PROPERTYGET matches VBA semantics.
        self.invoke(
            name,
            DISPATCH_FLAGS(DISPATCH_METHOD.0 | DISPATCH_PROPERTYGET.0),
            args,
            false,
        )
    }

    /// Property put.
    pub(crate) fn put(&self, name: &str, value: Arg<'_>) -> Result<(), OfficeError> {
        self.invoke(name, DISPATCH_PROPERTYPUT, &[value], true)
            .map(|_| ())
    }

    /// Property put of an indexed property (`Adjustments.Item(2) = 0.3`): the index arguments, then
    /// the value last.
    pub(crate) fn put_with(&self, name: &str, args: &[Arg<'_>]) -> Result<(), OfficeError> {
        self.invoke(name, DISPATCH_PROPERTYPUT, args, true).map(|_| ())
    }

    /// Property put by reference: an object assigned to an object property (VBA `Set x.P = obj`,
    /// e.g. Publisher's `NextLinkedTextFrame`).
    pub(crate) fn put_ref(&self, name: &str, value: &Dispatch) -> Result<(), OfficeError> {
        self.invoke(name, DISPATCH_PROPERTYPUTREF, &[Arg::Obj(value)], true)
            .map(|_| ())
    }

    /// Method call.
    pub(crate) fn call(&self, name: &str, args: &[Arg<'_>]) -> Result<Out, OfficeError> {
        self.invoke(
            name,
            DISPATCH_FLAGS(DISPATCH_METHOD.0 | DISPATCH_PROPERTYGET.0),
            args,
            false,
        )
    }

    /// Shorthand: get an object property.
    pub(crate) fn obj(&self, name: &str) -> Result<Dispatch, OfficeError> {
        self.get(name, &[])?.object(name)
    }

    /// Shorthand: get a data property.
    pub(crate) fn val(&self, name: &str) -> Result<Value, OfficeError> {
        Ok(self.get(name, &[])?.value())
    }

    /// Shorthand: get a string property ("" when not a string).
    pub(crate) fn string(&self, name: &str) -> Result<String, OfficeError> {
        Ok(self.val(name)?.as_str().unwrap_or_default().to_owned())
    }

    /// Shorthand: get an integer property (0 when not numeric).
    pub(crate) fn int(&self, name: &str) -> Result<i64, OfficeError> {
        let v = self.val(name)?;
        Ok(v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).unwrap_or(0))
    }

    /// Shorthand: get a boolean property.
    pub(crate) fn boolean(&self, name: &str) -> Result<bool, OfficeError> {
        Ok(self.val(name)?.as_bool().unwrap_or(false))
    }

    /// Walk a dotted object path such as `Paragraphs(3).Range` or `Worksheets("Data").Range("A1:B2")`.
    pub(crate) fn walk(&self, path: &str) -> Result<Dispatch, OfficeError> {
        let mut cur = self.clone();
        for seg in crate::path::parse(path).map_err(OfficeError::InvalidArgument)? {
            let args: Vec<Arg<'_>> = seg.args.iter().map(Arg::Json).collect();
            cur = cur.get(&seg.name, &args)?.object(&seg.name)?;
        }
        Ok(cur)
    }
}
