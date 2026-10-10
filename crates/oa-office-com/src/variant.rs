//! Owned VARIANT and conversions to/from JSON (§8.4).
//!
//! windows-rs 0.62 exposes the raw C union: no `Drop`, a shallow `Clone`.
//! `OwnedVariant` owns exactly one VARIANT and frees it with `VariantClear`.

use std::mem::ManuallyDrop;

use serde_json::{Number, Value, json};
use windows::Win32::Foundation::{DECIMAL, VARIANT_BOOL};
use windows::Win32::System::Com::{IDispatch, SAFEARRAY, SAFEARRAYBOUND};
use windows::Win32::System::Ole::{
    SafeArrayCreate, SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayPutElement,
};
use windows::Win32::System::Variant::{
    VARENUM, VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_BYREF, VT_CY, VT_DATE, VT_DECIMAL, VT_DISPATCH,
    VT_EMPTY, VT_ERROR, VT_I1, VT_I2, VT_I4, VT_I8, VT_INT, VT_NULL, VT_R4, VT_R8, VT_UI1, VT_UI2, VT_UI4,
    VT_UI8, VT_UINT, VT_UNKNOWN, VT_VARIANT, VariantClear,
};
use windows_core::{BSTR, Interface};

use crate::hresult::DISP_E_PARAMNOTFOUND;

/// One VARIANT owned by Rust; cleared on drop. `Default` is the zeroed VT_EMPTY.
#[repr(transparent)]
#[derive(Default)]
pub(crate) struct OwnedVariant(pub(crate) VARIANT);

impl Drop for OwnedVariant {
    fn drop(&mut self) {
        // SAFETY: self.0 is a valid, initialised VARIANT that we own exclusively; VariantClear
        // releases BSTR / interface / SAFEARRAY payloads and resets it to VT_EMPTY.
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

impl OwnedVariant {
    fn with(vt: VARENUM, set: impl FnOnce(&mut windows::Win32::System::Variant::VARIANT_0_0_0)) -> Self {
        let mut v = VARIANT::default();
        // SAFETY: a zeroed VARIANT is VT_EMPTY; we write the tag and the matching union member only.
        unsafe {
            let inner = &mut *v.Anonymous.Anonymous;
            inner.vt = vt;
            set(&mut inner.Anonymous);
        }
        Self(v)
    }

    pub(crate) fn empty() -> Self {
        Self::default()
    }

    /// "Parameter omitted" marker for optional COM arguments.
    pub(crate) fn missing() -> Self {
        Self::with(VT_ERROR, |u| u.scode = DISP_E_PARAMNOTFOUND)
    }

    pub(crate) fn from_bool(b: bool) -> Self {
        Self::with(VT_BOOL, |u| u.boolVal = VARIANT_BOOL(if b { -1 } else { 0 }))
    }

    pub(crate) fn from_i32(n: i32) -> Self {
        Self::with(VT_I4, |u| u.lVal = n)
    }

    /// `VT_BYREF | VT_I4` pointing at `p`, for out-parameters. `p` must outlive the call the
    /// VARIANT is passed to; clearing a by-reference VARIANT never touches the pointee.
    pub(crate) fn byref_i32(p: *mut i32) -> Self {
        Self::with(VARENUM(VT_I4.0 | VT_BYREF.0), |u| u.plVal = p)
    }

    /// `VT_BYREF | VT_BSTR` pointing at `p`, for string out-parameters (OneNote `GetHierarchy`).
    /// `p` must outlive the call. The callee stores a new BSTR there, which the owner of `p`
    /// frees; `VariantClear` never touches by-reference payloads.
    pub(crate) fn byref_bstr(p: *mut BSTR) -> Self {
        Self::with(VARENUM(VT_BSTR.0 | VT_BYREF.0), |u| u.pbstrVal = p)
    }

    pub(crate) fn from_f64(f: f64) -> Self {
        Self::with(VT_R8, |u| u.dblVal = f)
    }

    pub(crate) fn from_str(s: &str) -> Self {
        Self::with(VT_BSTR, |u| u.bstrVal = ManuallyDrop::new(BSTR::from(s)))
    }

    pub(crate) fn from_dispatch(d: &IDispatch) -> Self {
        Self::with(VT_DISPATCH, |u| u.pdispVal = ManuallyDrop::new(Some(d.clone())))
    }

    /// JSON scalar → VARIANT. Integers that fit i32 become VT_I4, other numbers VT_R8.
    /// A 2-D JSON array (array of arrays) becomes a 1-based VT_ARRAY|VT_VARIANT SAFEARRAY (Excel `Value2`).
    pub(crate) fn from_json(v: &Value) -> Result<Self, String> {
        Ok(match v {
            Value::Null => Self::empty(),
            Value::Bool(b) => Self::from_bool(*b),
            Value::Number(n) => match n.as_i64().and_then(|i| i32::try_from(i).ok()) {
                Some(i) => Self::from_i32(i),
                None => Self::from_f64(n.as_f64().ok_or("number out of range")?),
            },
            Value::String(s) => Self::from_str(s),
            Value::Array(rows) if rows.iter().all(Value::is_array) && !rows.is_empty() => {
                Self::from_2d(rows)?
            }
            Value::Array(items) => Self::from_2d(&[Value::Array(items.clone())])?,
            Value::Object(_) => return Err("objects cannot be passed to Office".into()),
        })
    }

    /// A 0-based one-dimensional VT_ARRAY|VT_VARIANT SAFEARRAY of `items` (VBA's `Array(…)`).
    pub(crate) fn from_json_1d(items: &[Value]) -> Result<Self, String> {
        let bounds = [SAFEARRAYBOUND {
            cElements: u32::try_from(items.len()).map_err(|_| "too many items")?,
            lLbound: 0,
        }];
        // SAFETY: bounds points to 1 valid SAFEARRAYBOUND entry for a 1-D array.
        let psa = unsafe { SafeArrayCreate(VT_VARIANT, 1, bounds.as_ptr()) };
        if psa.is_null() {
            return Err("SafeArrayCreate failed".into());
        }
        // `out` owns psa from here on: any early return below frees it through VariantClear.
        let out = Self::with(VARENUM(VT_ARRAY.0 | VT_VARIANT.0), |u| u.parray = psa);
        for (i, item) in items.iter().enumerate() {
            let cell = Self::from_json(item)?;
            let idx = [i32::try_from(i).unwrap_or(i32::MAX)];
            // SAFETY: psa is a live 1-D VT_VARIANT array and idx is inside its bounds;
            // SafeArrayPutElement copies (VariantCopy) the element, `cell` is cleared on drop.
            unsafe { SafeArrayPutElement(psa, idx.as_ptr(), std::ptr::from_ref(&cell.0).cast()) }
                .map_err(|e| format!("SafeArrayPutElement: {e}"))?;
        }
        Ok(out)
    }

    fn from_2d(rows: &[Value]) -> Result<Self, String> {
        let nrows = rows.len();
        let ncols = rows
            .iter()
            .filter_map(Value::as_array)
            .map(Vec::len)
            .max()
            .unwrap_or(0);
        if nrows == 0 || ncols == 0 {
            return Ok(Self::empty());
        }
        let bounds = [
            SAFEARRAYBOUND {
                cElements: u32::try_from(nrows).map_err(|_| "too many rows")?,
                lLbound: 1,
            },
            SAFEARRAYBOUND {
                cElements: u32::try_from(ncols).map_err(|_| "too many columns")?,
                lLbound: 1,
            },
        ];
        // SAFETY: bounds points to 2 valid SAFEARRAYBOUND entries for a 2-D array.
        let psa = unsafe { SafeArrayCreate(VT_VARIANT, 2, bounds.as_ptr()) };
        if psa.is_null() {
            return Err("SafeArrayCreate failed".into());
        }
        // `out` owns psa from here on: any early return below frees it through VariantClear.
        let out = Self::with(VARENUM(VT_ARRAY.0 | VT_VARIANT.0), |u| u.parray = psa);
        for (r, row) in rows.iter().enumerate() {
            let cells = row.as_array().map(Vec::as_slice).unwrap_or(&[]);
            for c in 0..ncols {
                let cell = Self::from_json(cells.get(c).unwrap_or(&Value::Null))?;
                let idx = [
                    i32::try_from(r + 1).unwrap_or(i32::MAX),
                    i32::try_from(c + 1).unwrap_or(i32::MAX),
                ];
                // SAFETY: psa is a live 2-D VT_VARIANT array and idx is inside its bounds;
                // SafeArrayPutElement copies (VariantCopy) the element, `cell` is cleared on drop.
                unsafe { SafeArrayPutElement(psa, idx.as_ptr(), std::ptr::from_ref(&cell.0).cast()) }
                    .map_err(|e| format!("SafeArrayPutElement: {e}"))?;
            }
        }
        Ok(out)
    }

    pub(crate) fn vt(&self) -> u16 {
        // SAFETY: reading the tag of an initialised VARIANT.
        unsafe { self.0.Anonymous.Anonymous.vt.0 }
    }

    /// If the value is an object, take its IDispatch.
    pub(crate) fn as_dispatch(&self) -> Option<IDispatch> {
        // SAFETY: the union is read only for the member matching the tag.
        unsafe {
            let inner = &self.0.Anonymous.Anonymous;
            match inner.vt {
                VT_DISPATCH => (*inner.Anonymous.pdispVal).clone(),
                VT_UNKNOWN => (*inner.Anonymous.punkVal)
                    .as_ref()
                    .and_then(|u| u.cast::<IDispatch>().ok()),
                _ => None,
            }
        }
    }

    /// Convert to JSON. Objects become `{"$object": "<type>"}`; use `as_dispatch` to keep them.
    pub(crate) fn to_json(&self) -> Value {
        variant_to_json(&self.0)
    }
}

/// Excel CVErr codes carried in VT_ERROR (`0x800A0000 | code`).
fn excel_error_text(scode: i32) -> Option<&'static str> {
    let code = (scode as u32) & 0xFFFF;
    if (scode as u32) & 0xFFFF_0000 != 0x800A_0000 {
        return None;
    }
    Some(match code {
        2000 => "#NULL!",
        2007 => "#DIV/0!",
        2015 => "#VALUE!",
        2023 => "#REF!",
        2029 => "#NAME?",
        2036 => "#NUM!",
        2042 => "#N/A",
        2043 => "#GETTING_DATA",
        2045 => "#SPILL!",
        2046 => "#CONNECT!",
        2047 => "#BLOCKED!",
        2048 => "#UNKNOWN!",
        2049 => "#FIELD!",
        2050 => "#CALC!",
        _ => "#ERROR!",
    })
}

fn decimal_to_f64(d: &DECIMAL) -> f64 {
    // SAFETY: DECIMAL's anonymous unions are plain integers; reading them is always defined.
    let (scale, sign, hi, lo) = unsafe {
        (
            d.Anonymous1.Anonymous.scale,
            d.Anonymous1.Anonymous.sign,
            d.Hi32,
            d.Anonymous2.Lo64,
        )
    };
    let mantissa = (f64::from(hi) * 18_446_744_073_709_551_616.0) + lo as f64;
    let v = mantissa / 10f64.powi(i32::from(scale));
    if sign & 0x80 != 0 { -v } else { v }
}

/// Office returns every number as a double (Excel `Value2`); integral values are emitted as JSON
/// integers so the model sees `1`, not `1.0`.
fn num(f: f64) -> Value {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15 {
        #[allow(clippy::cast_possible_truncation)] // guarded: integral and within the exact i64/f64 range
        return Value::from(f as i64);
    }
    Number::from_f64(f).map_or(Value::Null, Value::Number)
}

pub(crate) fn variant_to_json(v: &VARIANT) -> Value {
    // SAFETY: each arm reads only the union member that matches the VARIANT's type tag.
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        let vt = inner.vt;
        if vt.0 & VT_BYREF.0 != 0 {
            return json!({"$unsupported": "byref"});
        }
        if vt.0 & VT_ARRAY.0 != 0 {
            return safearray_to_json(inner.Anonymous.parray);
        }
        let u = &inner.Anonymous;
        match vt {
            VT_EMPTY | VT_NULL => Value::Null,
            VT_BOOL => Value::Bool(u.boolVal.0 != 0),
            VT_I1 => json!(u.cVal),
            VT_UI1 => json!(u.bVal),
            VT_I2 => json!(u.iVal),
            VT_UI2 => json!(u.uiVal),
            VT_I4 | VT_INT => json!(u.lVal),
            VT_UI4 | VT_UINT => json!(u.ulVal),
            VT_I8 => json!(u.llVal),
            VT_UI8 => json!(u.ullVal),
            VT_R4 => num(f64::from(u.fltVal)),
            VT_R8 | VT_DATE => num(u.dblVal),
            VT_CY => num(u.cyVal.int64 as f64 / 10_000.0),
            VT_BSTR => Value::String(u.bstrVal.to_string()),
            VT_ERROR => excel_error_text(u.scode)
                .map_or_else(|| json!({"$error": u.scode}), |t| Value::String(t.to_owned())),
            VT_DECIMAL => num(decimal_to_f64(&v.Anonymous.decVal)),
            VT_DISPATCH | VT_UNKNOWN => json!({"$object": true}),
            other => json!({"$unsupported": other.0}),
        }
    }
}

/// 1-D → JSON array; 2-D → array of rows (Excel Range.Value2 is 1-based [row, col]).
fn safearray_to_json(psa: *mut SAFEARRAY) -> Value {
    if psa.is_null() {
        return Value::Null;
    }
    // SAFETY: psa comes from a live VARIANT; bounds queries and element copies stay inside the
    // reported bounds, and every copied element is cleared by OwnedVariant's Drop.
    unsafe {
        let dims = SafeArrayGetDim(psa);
        let bound = |d: u32| -> Option<(i32, i32)> {
            Some((SafeArrayGetLBound(psa, d).ok()?, SafeArrayGetUBound(psa, d).ok()?))
        };
        let get = |idx: &[i32]| -> Value {
            let mut cell = OwnedVariant::default();
            match SafeArrayGetElement(psa, idx.as_ptr(), std::ptr::from_mut(&mut cell.0).cast()) {
                Ok(()) => cell.to_json(),
                Err(_) => Value::Null,
            }
        };
        match dims {
            1 => {
                let Some((lo, hi)) = bound(1) else {
                    return Value::Null;
                };
                Value::Array((lo..=hi).map(|i| get(&[i])).collect())
            }
            2 => {
                let (Some((rlo, rhi)), Some((clo, chi))) = (bound(1), bound(2)) else {
                    return Value::Null;
                };
                Value::Array(
                    (rlo..=rhi)
                        .map(|r| Value::Array((clo..=chi).map(|c| get(&[r, c])).collect()))
                        .collect(),
                )
            }
            _ => json!({"$unsupported": "array dims"}),
        }
    }
}
