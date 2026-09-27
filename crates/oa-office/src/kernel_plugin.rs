//! Kernel plugin (roadmap K2): an Office driver as an `oa-kernel` service.
//!
//! [`OfficeDriverPlugin`] opens a driver when it loads, provides it as `dyn OfficeDriver`
//! together with the [`OfficeMode`] it runs in, and releases it when it unloads. Switching the
//! work mode is disposing one plugin and loading the other; plugins that require
//! `dyn OfficeDriver` or [`OfficeMode`] reload with the new driver.
//!
//! This file is platform-neutral: the Windows COM drivers are built by `oa-office-com`'s
//! plugin, and tests can load a fake driver through [`OfficeDriverPlugin::new`].

use std::sync::Arc;

use oa_kernel::{Context, Plugin, PluginError};

use crate::{OfficeDriver, OfficeError};

/// Which Office windows a driver works in (design §11.0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfficeMode {
    /// The user's visible Office: attach to their documents, create visible ones.
    Foreground,
    /// Private hidden instances; attaching is refused and nothing is docked.
    Background,
}

impl OfficeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            OfficeMode::Foreground => "foreground",
            OfficeMode::Background => "background",
        }
    }
}

/// A driver that has just been opened, and how to let it go.
pub struct OpenedDriver {
    pub driver: Arc<dyn OfficeDriver>,
    /// Runs once when the plugin unloads (e.g. quit the hidden instances). Must not block for
    /// long: it runs on whatever thread disposes the plugin.
    pub release: Option<Box<dyn FnOnce() + Send>>,
}

impl OpenedDriver {
    /// A driver with nothing to release.
    pub fn new(driver: Arc<dyn OfficeDriver>) -> Self {
        Self {
            driver,
            release: None,
        }
    }

    #[must_use]
    pub fn with_release(mut self, release: impl FnOnce() + Send + 'static) -> Self {
        self.release = Some(Box::new(release));
        self
    }
}

type Open = dyn Fn() -> Result<OpenedDriver, OfficeError> + Send + Sync;

/// Provides `dyn OfficeDriver` and [`OfficeMode`]. The driver is opened anew each time the
/// plugin loads (or reloads), so a reload never reuses a released driver.
pub struct OfficeDriverPlugin {
    name: String,
    mode: OfficeMode,
    open: Box<Open>,
}

impl OfficeDriverPlugin {
    /// `open` builds the driver; an error leaves the plugin `Failed` with nothing provided.
    pub fn new(
        mode: OfficeMode,
        open: impl Fn() -> Result<OpenedDriver, OfficeError> + Send + Sync + 'static,
    ) -> Self {
        Self::named(format!("office:{}", mode.as_str()), mode, open)
    }

    /// Like [`new`](Self::new) with an explicit plugin name (e.g. `office-com:background`).
    pub fn named(
        name: impl Into<String>,
        mode: OfficeMode,
        open: impl Fn() -> Result<OpenedDriver, OfficeError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            mode,
            open: Box::new(open),
        }
    }

    pub fn mode(&self) -> OfficeMode {
        self.mode
    }
}

impl Plugin for OfficeDriverPlugin {
    fn name(&self) -> &str {
        &self.name
    }

    fn apply(&self, ctx: &Context) -> Result<(), PluginError> {
        let OpenedDriver { driver, release } = (self.open)()?;
        if let Some(release) = release {
            ctx.on_dispose(release)?;
        }
        ctx.provide::<dyn OfficeDriver>(driver)?;
        ctx.provide(Arc::new(self.mode))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use oa_core::AppKind;
    use oa_kernel::{Deps, FnPlugin, Kernel, PluginState};

    use super::*;
    use crate::{OfficeRequest, Reply};

    struct Fake(&'static str);

    impl OfficeDriver for Fake {
        fn submit(&self, _: OfficeRequest) -> Reply {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let _ = tx.send(Err(OfficeError::Unsupported(self.0.into())));
            rx
        }
        fn supported_apps(&self) -> Vec<AppKind> {
            Vec::new()
        }
    }

    fn fake(mode: OfficeMode, tag: &'static str, released: &Arc<AtomicUsize>) -> OfficeDriverPlugin {
        let released = released.clone();
        OfficeDriverPlugin::new(mode, move || {
            let released = released.clone();
            Ok(OpenedDriver::new(Arc::new(Fake(tag))).with_release(move || {
                released.fetch_add(1, Ordering::SeqCst);
            }))
        })
    }

    #[test]
    fn switching_modes_swaps_the_driver_and_releases_the_old_one_once() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let released = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let s = seen.clone();
        let user = ctx
            .plugin(
                FnPlugin::new("user", move |ctx| {
                    s.lock().push(*ctx.require::<OfficeMode>()?);
                    Ok(())
                })
                .with_deps(Deps::new().require::<dyn OfficeDriver>().require::<OfficeMode>()),
            )
            .unwrap();
        assert_eq!(user.state(), PluginState::Pending);
        let fg = ctx.plugin(fake(OfficeMode::Foreground, "fg", &released)).unwrap();
        assert_eq!(fg.name(), "office:foreground");
        assert_eq!(user.state(), PluginState::Active);
        fg.dispose();
        assert_eq!(released.load(Ordering::SeqCst), 1);
        assert_eq!(user.state(), PluginState::Pending);
        assert!(ctx.get::<dyn OfficeDriver>().is_none());
        let _bg = ctx.plugin(fake(OfficeMode::Background, "bg", &released)).unwrap();
        assert_eq!(*seen.lock(), [OfficeMode::Foreground, OfficeMode::Background]);
        assert_eq!(released.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_provided_driver_is_the_one_opened() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let released = Arc::new(AtomicUsize::new(0));
        ctx.plugin(fake(OfficeMode::Background, "bg", &released)).unwrap();
        let driver = ctx.get::<dyn OfficeDriver>().unwrap();
        let reply = driver
            .submit(OfficeRequest::Close {
                session: crate::DocSession(1),
                save: false,
            })
            .await
            .unwrap();
        assert!(matches!(reply, Err(OfficeError::Unsupported(tag)) if tag == "bg"));
    }

    #[test]
    fn a_driver_that_cannot_open_leaves_nothing_behind() {
        let kernel = Kernel::new();
        let ctx = kernel.context();
        let handle = ctx
            .plugin(OfficeDriverPlugin::new(OfficeMode::Foreground, || {
                Err(OfficeError::Unsupported("no Office installed".into()))
            }))
            .unwrap();
        assert_eq!(handle.state(), PluginState::Failed);
        assert!(ctx.get::<dyn OfficeDriver>().is_none());
        assert!(ctx.get::<OfficeMode>().is_none());
    }
}
