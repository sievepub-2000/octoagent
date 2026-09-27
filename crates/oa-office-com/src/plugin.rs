//! Kernel plugins (roadmap K2) for the Windows COM drivers.
//!
//! [`foreground`] and [`background`] build an [`OfficeDriverPlugin`] around a [`ComDriver`]:
//! loading one opens the driver, unloading it releases the driver. The work-mode switch in the
//! app is `dispose` of one and `plugin` of the other. Released like the app did before K2:
//!
//! - foreground: nothing to quit — the Office windows are the user's; the STA workers end when
//!   the last reference to the driver is dropped;
//! - background: [`ComDriver::shutdown`] quits the hidden instances, on its own thread because
//!   it waits on the STA workers.
//!
//! Off Windows both plugins fail to load (`Unsupported`) and provide nothing.
//!
//! [`ComDriver`]: crate::ComDriver
//! [`ComDriver::shutdown`]: crate::ComDriver::shutdown

use oa_office::kernel_plugin::{OfficeDriverPlugin, OfficeMode};

/// The driver for the user's visible Office (`office.com_timeout_s` in ms, `preferred_suite`).
pub fn foreground(com_timeout_ms: u32, prefer_wps: bool) -> OfficeDriverPlugin {
    OfficeDriverPlugin::named("office-com:foreground", OfficeMode::Foreground, move || {
        open(com_timeout_ms, prefer_wps, OfficeMode::Foreground)
    })
}

/// The driver for private hidden instances (§11.3).
pub fn background(com_timeout_ms: u32) -> OfficeDriverPlugin {
    OfficeDriverPlugin::named("office-com:background", OfficeMode::Background, move || {
        open(com_timeout_ms, false, OfficeMode::Background)
    })
}

#[cfg(windows)]
fn open(
    com_timeout_ms: u32,
    prefer_wps: bool,
    mode: OfficeMode,
) -> Result<oa_office::kernel_plugin::OpenedDriver, oa_office::OfficeError> {
    use std::sync::Arc;

    use oa_office::kernel_plugin::OpenedDriver;

    use crate::ComDriver;

    Ok(match mode {
        OfficeMode::Foreground => OpenedDriver::new(Arc::new(ComDriver::new(com_timeout_ms, prefer_wps))),
        OfficeMode::Background => {
            let driver = Arc::new(ComDriver::background(com_timeout_ms));
            let quit = Arc::clone(&driver);
            OpenedDriver::new(driver).with_release(move || {
                let spawned = std::thread::Builder::new()
                    .name("oa-office-quit".into())
                    .spawn(move || quit.shutdown());
                if let Err(e) = spawned {
                    tracing::warn!(error = %e, "cannot start the thread that quits hidden Office instances");
                }
            })
        }
    })
}

#[cfg(not(windows))]
fn open(
    _com_timeout_ms: u32,
    _prefer_wps: bool,
    mode: OfficeMode,
) -> Result<oa_office::kernel_plugin::OpenedDriver, oa_office::OfficeError> {
    Err(oa_office::OfficeError::Unsupported(format!(
        "the COM Office driver ({}) needs Windows",
        mode.as_str()
    )))
}

#[cfg(test)]
mod tests {
    use oa_kernel::{Kernel, PluginState};
    use oa_office::OfficeDriver;

    use super::*;

    #[test]
    fn plugins_are_named_by_mode() {
        assert_eq!(foreground(1000, false).mode(), OfficeMode::Foreground);
        assert_eq!(background(1000).mode(), OfficeMode::Background);
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let fg = ctx.plugin(foreground(1000, false)).unwrap();
        assert_eq!(fg.name(), "office-com:foreground");
        let bg = ctx.plugin(background(1000)).unwrap();
        assert_eq!(bg.name(), "office-com:background");
    }

    #[cfg(not(windows))]
    #[test]
    fn off_windows_nothing_is_provided() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        assert_eq!(ctx.plugin(background(1000)).unwrap().state(), PluginState::Failed);
        assert!(ctx.get::<dyn OfficeDriver>().is_none());
    }

    /// Loads and unloads a background driver without touching Office: no document was created,
    /// so no hidden instance exists and the release has nothing to quit.
    #[cfg(windows)]
    #[test]
    fn on_windows_the_driver_is_provided_and_released() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let bg = ctx.plugin(background(1000)).unwrap();
        assert_eq!(bg.state(), PluginState::Active);
        assert_eq!(*ctx.get::<OfficeMode>().unwrap(), OfficeMode::Background);
        assert!(ctx.get::<dyn OfficeDriver>().is_some());
        bg.dispose();
        assert!(ctx.get::<dyn OfficeDriver>().is_none());
    }
}
