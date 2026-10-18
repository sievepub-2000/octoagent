//! UI Automation for the installer window's buttons (2026-10-18): screen readers and automation
//! saw "安装", "取消" and "浏览" as plain panes without Invoke. Each button answers UI Automation
//! itself as a button that can be invoked; everything else (name, position, focus) still comes
//! from the window, through the host provider.

#![allow(unsafe_code)] // Subclassing and the UI Automation calls are FFI; each block says why it is sound.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IInvokeProvider, IInvokeProvider_Impl, IRawElementProviderSimple, IRawElementProviderSimple_Impl,
    ProviderOptions, ProviderOptions_ServerSideProvider, UIA_ButtonControlTypeId, UIA_ControlTypePropertyId,
    UIA_InvokePatternId, UIA_PATTERN_ID, UIA_PROPERTY_ID, UiaHostProviderFromHwnd,
    UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_GETOBJECT};
use windows_core::{IUnknown, IUnknownImpl, Interface, implement};

/// `BM_CLICK`: the button clicks itself, so its parent gets the usual `WM_COMMAND`.
const BM_CLICK: u32 = 0x00F5;
const SUBCLASS_ID: usize = 0x0A11;

/// Make `button` a button with Invoke for UI Automation.
pub fn expose_button(button: HWND) {
    // SAFETY: `button` is a live window of this thread; the subclass procedure needs no data.
    unsafe {
        let _ = SetWindowSubclass(button, Some(subclass), SUBCLASS_ID, 0);
    }
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    // UI Automation asks with the object id in the low 32 bits of lParam.
    #[allow(clippy::cast_possible_truncation)]
    if msg == WM_GETOBJECT && lparam.0 as i32 == UiaRootObjectId {
        let provider: IRawElementProviderSimple = Button { hwnd }.into();
        // SAFETY: answering WM_GETOBJECT for this window with a provider for it.
        return unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &provider) };
    }
    // SAFETY: every other message goes on to the button's own procedure.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

#[implement(IRawElementProviderSimple, IInvokeProvider)]
struct Button {
    hwnd: HWND,
}

impl IRawElementProviderSimple_Impl for Button_Impl {
    fn ProviderOptions(&self) -> windows_core::Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> windows_core::Result<IUnknown> {
        if pattern == UIA_InvokePatternId {
            let invoke: IInvokeProvider = self.to_interface();
            return invoke.cast();
        }
        // No such pattern: a null result, as UI Automation expects.
        Err(windows_core::Error::empty())
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> windows_core::Result<VARIANT> {
        if property == UIA_ControlTypePropertyId {
            return Ok(VARIANT::from(UIA_ButtonControlTypeId.0));
        }
        // Empty: the host provider answers (name from the window text, bounds, focus, enabled).
        Ok(VARIANT::default())
    }

    fn HostRawElementProvider(&self) -> windows_core::Result<IRawElementProviderSimple> {
        // SAFETY: the window this provider was made for.
        unsafe { UiaHostProviderFromHwnd(self.hwnd) }
    }
}

impl IInvokeProvider_Impl for Button_Impl {
    fn Invoke(&self) -> windows_core::Result<()> {
        // Posted, not sent: UI Automation calls in from its own thread and must not wait for the
        // dialog the click may open (the folder picker).
        // SAFETY: a message to the button's own window.
        unsafe { PostMessageW(Some(self.hwnd), BM_CLICK, WPARAM(0), LPARAM(0)) }
    }
}
