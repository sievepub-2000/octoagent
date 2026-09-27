//! Contract tests for the five pillars: assembly, lifecycle, services, reload, events.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use oa_kernel::{
    Context, Deps, FnPlugin, Kernel, KernelError, KernelStats, PluginError, PluginState, PluginStateChanged,
};
use parking_lot::Mutex;

type Log = Arc<Mutex<Vec<String>>>;

trait Llm: Send + Sync {
    fn model(&self) -> String;
}

struct Model(&'static str);

impl Llm for Model {
    fn model(&self) -> String {
        self.0.to_owned()
    }
}

trait Kb: Send + Sync {}
struct LocalKb;
impl Kb for LocalKb {}

fn log() -> Log {
    Arc::default()
}

fn entries(log: &Log) -> Vec<String> {
    log.lock().clone()
}

/// A plugin that records its apply and cleanup in `log`.
fn traced(name: &'static str, log: &Log) -> FnPlugin<impl Fn(&Context) -> Result<(), PluginError> + use<>> {
    let log = log.clone();
    FnPlugin::new(name, move |ctx| {
        log.lock().push(format!("apply {name}"));
        let log = log.clone();
        ctx.on_dispose(move || log.lock().push(format!("dispose {name}")))?;
        Ok(())
    })
}

fn provider(
    name: &'static str,
    model: &'static str,
) -> FnPlugin<impl Fn(&Context) -> Result<(), PluginError> + use<>> {
    FnPlugin::new(name, move |ctx| {
        ctx.provide::<dyn Llm>(Arc::new(Model(model)))?;
        Ok(())
    })
}

// --- assembly & lifecycle ----------------------------------------------------------------

#[test]
fn a_plugin_without_deps_is_active_once_loaded() {
    let kernel = Kernel::new();
    let log = log();
    let handle = kernel.context().plugin(traced("a", &log)).unwrap();
    assert_eq!(handle.state(), PluginState::Active);
    assert_eq!(handle.name(), "a");
    assert_eq!(entries(&log), ["apply a"]);
}

#[test]
fn cleanups_run_in_reverse_order_exactly_once() {
    let kernel = Kernel::new();
    let log = log();
    let l = log.clone();
    let handle = kernel
        .context()
        .plugin(FnPlugin::new("p", move |ctx| {
            for i in 0..3 {
                let l = l.clone();
                ctx.on_dispose(move || l.lock().push(format!("cleanup {i}")))?;
            }
            Ok(())
        }))
        .unwrap();
    handle.dispose();
    handle.dispose();
    kernel.shutdown();
    assert_eq!(entries(&log), ["cleanup 2", "cleanup 1", "cleanup 0"]);
    assert_eq!(handle.state(), PluginState::Disposed);
}

#[test]
fn disposing_a_parent_cascades_to_children_newest_first() {
    let kernel = Kernel::new();
    let log = log();
    let (l, child_log) = (log.clone(), log.clone());
    let parent = kernel
        .context()
        .plugin(FnPlugin::new("parent", move |ctx| {
            ctx.plugin(traced("child-1", &child_log))?;
            ctx.plugin(traced("child-2", &child_log))?;
            let l = l.clone();
            ctx.on_dispose(move || l.lock().push("dispose parent".into()))?;
            Ok(())
        }))
        .unwrap();
    assert_eq!(entries(&log), ["apply child-1", "apply child-2"]);
    parent.dispose();
    assert_eq!(
        entries(&log),
        [
            "apply child-1",
            "apply child-2",
            "dispose parent",
            "dispose child-2",
            "dispose child-1"
        ]
    );
    assert_eq!(kernel.stats(), KernelStats::default());
}

#[test]
fn children_apply_after_their_parent_finishes() {
    let kernel = Kernel::new();
    let log = log();
    let (l, child_log) = (log.clone(), log.clone());
    kernel
        .context()
        .plugin(FnPlugin::new("parent", move |ctx| {
            let child = ctx.plugin(traced("child", &child_log))?;
            l.lock()
                .push(format!("child is {:?} during parent apply", child.state()));
            Ok(())
        }))
        .unwrap();
    assert_eq!(
        entries(&log),
        ["child is Pending during parent apply", "apply child"]
    );
}

#[test]
fn dropping_the_kernel_disposes_everything() {
    let log = log();
    {
        let kernel = Kernel::new();
        kernel.context().plugin(traced("a", &log)).unwrap();
        kernel.context().plugin(traced("b", &log)).unwrap();
    }
    assert_eq!(entries(&log), ["apply a", "apply b", "dispose b", "dispose a"]);
}

#[test]
fn after_shutdown_the_root_context_is_inactive() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    kernel.shutdown();
    let err = ctx.plugin(traced("late", &log())).unwrap_err();
    assert_eq!(err.code(), "OA-CORE-0101");
    assert!(!ctx.is_active());
}

#[test]
fn a_failed_apply_rolls_back_its_partial_effects() {
    let kernel = Kernel::new();
    let log = log();
    let l = log.clone();
    let handle = kernel
        .context()
        .plugin(FnPlugin::new("broken", move |ctx| {
            ctx.provide::<dyn Kb>(Arc::new(LocalKb))?;
            ctx.on::<u32>(|_| {})?;
            let l = l.clone();
            ctx.on_dispose(move || l.lock().push("rolled back".into()))?;
            Err("disk is full".into())
        }))
        .unwrap();
    assert_eq!(handle.state(), PluginState::Failed);
    assert_eq!(handle.error().as_deref(), Some("disk is full"));
    assert_eq!(entries(&log), ["rolled back"]);
    assert!(kernel.context().get::<dyn Kb>().is_none());
    assert_eq!(
        kernel.stats(),
        KernelStats {
            plugins: 1,
            effects: 1,
            ..KernelStats::default()
        }
    );
}

#[test]
fn reload_retries_a_failed_plugin() {
    let kernel = Kernel::new();
    let attempts = Arc::new(AtomicUsize::new(0));
    let a = attempts.clone();
    let handle = kernel
        .context()
        .plugin(FnPlugin::new("flaky", move |_| {
            if a.fetch_add(1, Ordering::SeqCst) == 0 {
                Err("first try fails".into())
            } else {
                Ok(())
            }
        }))
        .unwrap();
    assert_eq!(handle.state(), PluginState::Failed);
    handle.reload();
    assert_eq!(handle.state(), PluginState::Active);
    assert_eq!(handle.error(), None);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[test]
fn reload_rolls_back_and_reapplies_an_active_plugin() {
    let kernel = Kernel::new();
    let log = log();
    let handle = kernel.context().plugin(traced("a", &log)).unwrap();
    handle.reload();
    assert_eq!(entries(&log), ["apply a", "dispose a", "apply a"]);
    assert_eq!(handle.state(), PluginState::Active);
}

#[test]
fn a_plugin_may_dispose_itself_during_apply() {
    let kernel = Kernel::new();
    let log = log();
    let slot: Arc<Mutex<Option<oa_kernel::PluginHandle>>> = Arc::default();
    let (l, s) = (log.clone(), slot.clone());
    let parent = kernel
        .context()
        .plugin(FnPlugin::new("parent", move |ctx| {
            let (l, me) = (l.clone(), s.clone());
            let child = ctx.plugin(FnPlugin::new("suicidal", move |ctx| {
                let l = l.clone();
                ctx.on_dispose(move || l.lock().push("cleaned".into()))?;
                let me = me.lock().clone();
                if let Some(me) = me {
                    me.dispose();
                }
                Ok(())
            }))?;
            *s.lock() = Some(child);
            Ok(())
        }))
        .unwrap();
    let child = slot.lock().clone().unwrap();
    assert_eq!(child.state(), PluginState::Disposed);
    assert_eq!(entries(&log), ["cleaned"]);
    parent.dispose();
    assert_eq!(entries(&log), ["cleaned"]);
    assert_eq!(kernel.stats(), KernelStats::default());
}

// --- services ----------------------------------------------------------------------------

#[test]
fn services_are_typed_and_withdrawn_on_dispose() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    let handle = ctx.plugin(provider("gpt", "gpt")).unwrap();
    assert_eq!(ctx.get::<dyn Llm>().unwrap().model(), "gpt");
    assert!(ctx.get::<dyn Kb>().is_none());
    handle.dispose();
    assert!(ctx.get::<dyn Llm>().is_none());
    let err = ctx.require::<dyn Llm>().err().unwrap();
    assert_eq!(err.code(), "OA-CORE-0102");
    assert!(err.to_string().contains("Llm"));
}

#[test]
fn a_newer_provider_shadows_and_unloading_it_restores_the_previous_one() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    let _local = ctx.plugin(provider("local", "local")).unwrap();
    let remote = ctx.plugin(provider("remote", "remote")).unwrap();
    assert_eq!(ctx.get::<dyn Llm>().unwrap().model(), "remote");
    remote.dispose();
    assert_eq!(ctx.get::<dyn Llm>().unwrap().model(), "local");
}

// --- dependency-driven reload ------------------------------------------------------------

/// A plugin that requires `Llm` and records which model it saw on each apply.
fn consumer(log: &Log) -> FnPlugin<impl Fn(&Context) -> Result<(), PluginError> + use<>> {
    let log = log.clone();
    FnPlugin::new("consumer", move |ctx| {
        let model = ctx.require::<dyn Llm>()?.model();
        log.lock().push(format!("apply with {model}"));
        let log = log.clone();
        ctx.on_dispose(move || log.lock().push(format!("dispose with {model}")))?;
        Ok(())
    })
    .with_deps(Deps::new().require::<dyn Llm>())
}

#[test]
fn a_plugin_waits_for_its_required_service() {
    let kernel = Kernel::new();
    let log = log();
    let ctx = kernel.context();
    let consumer = ctx.plugin(consumer(&log)).unwrap();
    assert_eq!(consumer.state(), PluginState::Pending);
    assert!(entries(&log).is_empty());
    ctx.plugin(provider("gpt", "gpt")).unwrap();
    assert_eq!(consumer.state(), PluginState::Active);
    assert_eq!(entries(&log), ["apply with gpt"]);
}

#[test]
fn replacing_or_withdrawing_a_dependency_reloads_its_users() {
    let kernel = Kernel::new();
    let log = log();
    let ctx = kernel.context();
    let consumer = ctx.plugin(consumer(&log)).unwrap();
    let _local = ctx.plugin(provider("local", "local")).unwrap();
    let remote = ctx.plugin(provider("remote", "remote")).unwrap();
    remote.dispose();
    assert_eq!(consumer.state(), PluginState::Active);
    assert_eq!(
        entries(&log),
        [
            "apply with local",
            "dispose with local",
            "apply with remote",
            "dispose with remote",
            "apply with local",
        ]
    );
    kernel.shutdown();
    assert_eq!(
        entries(&log).last().map(String::as_str),
        Some("dispose with local")
    );
}

#[test]
fn losing_a_required_service_sends_the_plugin_back_to_pending() {
    let kernel = Kernel::new();
    let log = log();
    let ctx = kernel.context();
    let consumer = ctx.plugin(consumer(&log)).unwrap();
    let gpt = ctx.plugin(provider("gpt", "gpt")).unwrap();
    gpt.dispose();
    assert_eq!(consumer.state(), PluginState::Pending);
    assert_eq!(entries(&log), ["apply with gpt", "dispose with gpt"]);
    ctx.plugin(provider("claude", "claude")).unwrap();
    assert_eq!(consumer.state(), PluginState::Active);
}

#[test]
fn optional_dependencies_do_not_gate_but_do_reload() {
    let kernel = Kernel::new();
    let applies = Arc::new(AtomicUsize::new(0));
    let a = applies.clone();
    let ctx = kernel.context();
    let handle = ctx
        .plugin(
            FnPlugin::new("search", move |_| {
                a.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .with_deps(Deps::new().optional::<dyn Kb>()),
        )
        .unwrap();
    assert_eq!(handle.state(), PluginState::Active);
    let kb = ctx
        .plugin(FnPlugin::new("kb", |ctx| {
            ctx.provide::<dyn Kb>(Arc::new(LocalKb))?;
            Ok(())
        }))
        .unwrap();
    kb.dispose();
    assert_eq!(applies.load(Ordering::SeqCst), 3);
    assert_eq!(handle.state(), PluginState::Active);
}

#[test]
fn a_failed_plugin_is_retried_when_its_dependencies_change() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    let handle = ctx
        .plugin(
            FnPlugin::new("picky", |ctx| {
                let model = ctx.require::<dyn Llm>()?.model();
                if model == "bad" {
                    Err("unsupported model".into())
                } else {
                    Ok(())
                }
            })
            .with_deps(Deps::new().require::<dyn Llm>()),
        )
        .unwrap();
    let bad = ctx.plugin(provider("bad", "bad")).unwrap();
    assert_eq!(handle.state(), PluginState::Failed);
    bad.dispose();
    ctx.plugin(provider("good", "good")).unwrap();
    assert_eq!(handle.state(), PluginState::Active);
}

#[test]
fn contexts_from_an_earlier_activation_are_stale() {
    let kernel = Kernel::new();
    let kept: Arc<Mutex<Vec<Context>>> = Arc::default();
    let k = kept.clone();
    let handle = kernel
        .context()
        .plugin(FnPlugin::new("worker", move |ctx| {
            k.lock().push(ctx.clone());
            Ok(())
        }))
        .unwrap();
    handle.reload();
    let (old, new) = {
        let kept = kept.lock();
        (kept[0].clone(), kept[1].clone())
    };
    assert!(!old.is_active());
    assert!(matches!(old.on_dispose(|| {}), Err(KernelError::Inactive { .. })));
    assert!(old.provide::<dyn Kb>(Arc::new(LocalKb)).is_err());
    assert!(new.is_active());
    handle.dispose();
    assert!(new.on::<u8>(|_| {}).is_err());
    assert_eq!(kernel.stats(), KernelStats::default());
}

#[test]
fn a_plugin_that_provides_what_another_requires_can_be_loaded_in_any_order() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    let log = log();
    let consumer = ctx.plugin(consumer(&log)).unwrap();
    let gpt = ctx.plugin(provider("gpt", "gpt")).unwrap();
    assert_eq!(
        (consumer.state(), gpt.state()),
        (PluginState::Active, PluginState::Active)
    );
}

// --- events ------------------------------------------------------------------------------

#[derive(Debug)]
struct Saved(&'static str);
struct BeforeSave(&'static str);

#[test]
fn emit_reaches_listeners_in_order_until_their_plugin_unloads() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    let log = log();
    let make = |tag: &'static str| {
        let log = log.clone();
        FnPlugin::new(tag, move |ctx| {
            let log = log.clone();
            ctx.on::<Saved>(move |e| log.lock().push(format!("{tag} saw {}", e.0)))?;
            Ok(())
        })
    };
    let a = ctx.plugin(make("a")).unwrap();
    let _b = ctx.plugin(make("b")).unwrap();
    ctx.emit(&Saved("doc1"));
    a.dispose();
    ctx.emit(&Saved("doc2"));
    assert_eq!(entries(&log), ["a saw doc1", "b saw doc1", "b saw doc2"]);
}

#[test]
fn bail_returns_the_first_answer_and_collect_returns_all() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    ctx.plugin(FnPlugin::new("hooks", |ctx| {
        ctx.on_query::<BeforeSave, String>(|_| None)?;
        ctx.on_query::<BeforeSave, String>(|e| {
            e.0.ends_with(".docm").then(|| "macros need approval".into())
        })?;
        ctx.on_query::<BeforeSave, String>(|_| Some("backup first".into()))?;
        // Same event, different output type: a separate channel.
        ctx.on_query::<BeforeSave, u32>(|_| Some(7))?;
        Ok(())
    }))
    .unwrap();
    assert_eq!(
        ctx.bail::<_, String>(&BeforeSave("a.docx")).as_deref(),
        Some("backup first")
    );
    assert_eq!(
        ctx.bail::<_, String>(&BeforeSave("a.docm")).as_deref(),
        Some("macros need approval")
    );
    assert_eq!(
        ctx.collect::<_, String>(&BeforeSave("a.docm")),
        ["macros need approval", "backup first"]
    );
    assert_eq!(ctx.bail::<_, u32>(&BeforeSave("x")), Some(7));
    assert_eq!(ctx.bail::<_, i64>(&BeforeSave("x")), None);
}

#[test]
fn waterfall_threads_the_value_through_every_listener() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    let prompt = ctx
        .plugin(FnPlugin::new("prompt", |ctx| {
            ctx.on_waterfall::<String>(|s| s + " +style")?;
            ctx.on_waterfall::<String>(|s| s + " +memory")?;
            Ok(())
        }))
        .unwrap();
    assert_eq!(ctx.waterfall(String::from("base")), "base +style +memory");
    prompt.dispose();
    assert_eq!(ctx.waterfall(String::from("base")), "base");
}

#[test]
fn listeners_may_change_the_plugin_graph() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    let log = log();
    let l = log.clone();
    ctx.plugin(FnPlugin::new("loader", move |ctx| {
        let (inner, l) = (ctx.clone(), l.clone());
        ctx.on::<Saved>(move |_| drop(inner.plugin(traced("spawned", &l))))?;
        Ok(())
    }))
    .unwrap();
    ctx.emit(&Saved("x"));
    assert_eq!(entries(&log), ["apply spawned"]);
}

#[test]
fn a_plugin_can_reload_itself_from_a_listener() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    let applies = Arc::new(AtomicUsize::new(0));
    let a = applies.clone();
    let handle = ctx
        .plugin(FnPlugin::new("snapshotter", move |ctx| {
            a.fetch_add(1, Ordering::SeqCst);
            let me = ctx.handle();
            ctx.on::<Saved>(move |_| me.reload())?;
            Ok(())
        }))
        .unwrap();
    ctx.emit(&Saved("x"));
    ctx.emit(&Saved("y"));
    assert_eq!(applies.load(Ordering::SeqCst), 3);
    assert_eq!(handle.state(), PluginState::Active);
    assert_eq!(kernel.context().handle().name(), "root");
}

#[test]
fn state_changes_are_announced() {
    let kernel = Kernel::new();
    let ctx = kernel.context();
    let seen: Arc<Mutex<Vec<(String, PluginState)>>> = Arc::default();
    let s = seen.clone();
    ctx.plugin(FnPlugin::new("observer", move |ctx| {
        let s = s.clone();
        ctx.on::<PluginStateChanged>(move |e| s.lock().push((e.plugin.to_string(), e.state)))?;
        Ok(())
    }))
    .unwrap();
    ctx.plugin(provider("gpt", "gpt")).unwrap().dispose();
    let seen: Vec<_> = seen
        .lock()
        .iter()
        .filter(|(p, _)| p == "gpt")
        .map(|(_, s)| *s)
        .collect();
    assert_eq!(
        seen,
        [
            PluginState::Loading,
            PluginState::Active,
            PluginState::Unloading,
            PluginState::Disposed
        ]
    );
}

// --- threads -----------------------------------------------------------------------------

#[test]
fn handles_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Context>();
    assert_send_sync::<oa_kernel::PluginHandle>();
    assert_send_sync::<Kernel>();
}

#[test]
fn concurrent_loads_and_disposes_leave_no_residue() {
    let kernel = Kernel::new();
    let cleanups = Arc::new(AtomicUsize::new(0));
    std::thread::scope(|scope| {
        for t in 0..8 {
            let (ctx, cleanups) = (kernel.context(), cleanups.clone());
            scope.spawn(move || {
                for i in 0..50 {
                    let c = cleanups.clone();
                    let handle = ctx
                        .plugin(FnPlugin::new(format!("t{t}-{i}"), move |ctx| {
                            ctx.provide::<dyn Kb>(Arc::new(LocalKb))?;
                            ctx.on::<Saved>(|_| {})?;
                            let c = c.clone();
                            ctx.on_dispose(move || {
                                c.fetch_add(1, Ordering::SeqCst);
                            })?;
                            Ok(())
                        }))
                        .unwrap();
                    ctx.emit(&Saved("x"));
                    handle.dispose();
                }
            });
        }
    });
    assert_eq!(cleanups.load(Ordering::SeqCst), 400);
    assert_eq!(kernel.stats(), KernelStats::default());
}
