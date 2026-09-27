//! HRESULT → `OfficeError` mapping (§8.7).

use oa_office::OfficeError;

pub(crate) const RPC_E_CALL_REJECTED: i32 = 0x8001_0001_u32 as i32;
pub(crate) const RPC_E_SERVERCALL_RETRYLATER: i32 = 0x8001_010A_u32 as i32;
pub(crate) const RPC_E_DISCONNECTED: i32 = 0x8001_0108_u32 as i32;
pub(crate) const RPC_S_SERVER_UNAVAILABLE: i32 = 0x8007_06BA_u32 as i32;
pub(crate) const RPC_E_SERVER_DIED: i32 = 0x8001_0007_u32 as i32;
pub(crate) const RPC_E_SERVER_DIED_DNE: i32 = 0x8001_0012_u32 as i32;
pub(crate) const CO_E_OBJNOTCONNECTED: i32 = 0x8004_01FD_u32 as i32;
pub(crate) const DISP_E_UNKNOWNNAME: i32 = 0x8002_0006_u32 as i32;
pub(crate) const DISP_E_MEMBERNOTFOUND: i32 = 0x8002_0003_u32 as i32;
pub(crate) const DISP_E_EXCEPTION: i32 = 0x8002_0009_u32 as i32;
pub(crate) const DISP_E_TYPEMISMATCH: i32 = 0x8002_0005_u32 as i32;
pub(crate) const DISP_E_BADPARAMCOUNT: i32 = 0x8002_000E_u32 as i32;
pub(crate) const DISP_E_PARAMNOTFOUND: i32 = 0x8002_0004_u32 as i32;
/// Excel: the call was refused because a cell is being edited (or a modal state is active).
pub(crate) const VBA_E_IGNORE: i32 = 0x800A_C472_u32 as i32;

/// Classify a failed HRESULT. `detail` is the EXCEPINFO description when Office supplied one.
pub(crate) fn classify(hr: i32, member: &str, detail: Option<String>) -> OfficeError {
    match hr {
        RPC_E_CALL_REJECTED | RPC_E_SERVERCALL_RETRYLATER | VBA_E_IGNORE => OfficeError::Busy(0),
        RPC_E_DISCONNECTED
        | RPC_S_SERVER_UNAVAILABLE
        | RPC_E_SERVER_DIED
        | RPC_E_SERVER_DIED_DNE
        | CO_E_OBJNOTCONNECTED => OfficeError::Disconnected,
        DISP_E_UNKNOWNNAME | DISP_E_MEMBERNOTFOUND => OfficeError::UnknownMember(member.to_owned()),
        DISP_E_TYPEMISMATCH | DISP_E_BADPARAMCOUNT | DISP_E_PARAMNOTFOUND => {
            OfficeError::InvalidArgument(format!(
                "{member}: {}",
                detail.unwrap_or_else(|| format!("0x{:08X}", hr as u32))
            ))
        }
        _ => OfficeError::Com(format!(
            "{member}: {} (0x{:08X})",
            detail.unwrap_or_else(|| "call failed".to_owned()),
            hr as u32
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_and_disconnect_are_recognised() {
        assert!(matches!(
            classify(RPC_E_CALL_REJECTED, "x", None),
            OfficeError::Busy(_)
        ));
        assert!(
            matches!(classify(VBA_E_IGNORE, "Value2", None), OfficeError::Busy(_)),
            "cell edit mode is busy, not an error"
        );
        assert!(matches!(
            classify(RPC_E_DISCONNECTED, "x", None),
            OfficeError::Disconnected
        ));
        assert!(
            matches!(classify(DISP_E_UNKNOWNNAME, "Foo", None), OfficeError::UnknownMember(m) if m == "Foo")
        );
    }

    #[test]
    fn excel_generic_error_keeps_description() {
        let e = classify(
            0x800A_03EC_u32 as i32,
            "Range",
            Some("Unable to set the Value property".into()),
        );
        assert!(e.to_string().contains("Unable to set the Value property"));
        assert!(e.to_string().contains("800A03EC"));
    }
}
