//! Property: whatever sequence of loads, disposes, reloads and service changes happens, every
//! apply's cleanup runs exactly once and shutdown leaves nothing behind.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use oa_kernel::{Context, Deps, FnPlugin, Kernel, KernelStats, Plugin, PluginError, PluginHandle};
use proptest::prelude::*;

trait Kb: Send + Sync {}
struct LocalKb;
impl Kb for LocalKb {}

#[derive(Default)]
struct Counters {
    applies: AtomicUsize,
    cleanups: AtomicUsize,
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    Plain,
    Provider,
    Consumer,
    OptionalUser,
    AlwaysFails,
    WithChild,
}

#[derive(Debug, Clone)]
enum Op {
    /// Load a plugin into the root (`None`) or into a previously loaded plugin's latest context.
    Load(Option<usize>, Kind),
    Dispose(usize),
    Reload(usize),
    Emit,
}

fn kind() -> impl Strategy<Value = Kind> {
    prop_oneof![
        Just(Kind::Plain),
        Just(Kind::Provider),
        Just(Kind::Consumer),
        Just(Kind::OptionalUser),
        Just(Kind::AlwaysFails),
        Just(Kind::WithChild),
    ]
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (proptest::option::of(0..16usize), kind()).prop_map(|(p, k)| Op::Load(p, k)),
        2 => (0..16usize).prop_map(Op::Dispose),
        1 => (0..16usize).prop_map(Op::Reload),
        1 => Just(Op::Emit),
    ]
}

struct Ping;

fn make(
    kind: Kind,
    counters: &Arc<Counters>,
    contexts: &Arc<parking_lot::Mutex<Vec<Context>>>,
) -> Arc<dyn Plugin> {
    let (counters, contexts) = (counters.clone(), contexts.clone());
    let apply = move |ctx: &Context| -> Result<(), PluginError> {
        counters.applies.fetch_add(1, Ordering::SeqCst);
        let c = counters.clone();
        ctx.on_dispose(move || {
            c.cleanups.fetch_add(1, Ordering::SeqCst);
        })?;
        ctx.on::<Ping>(|_| {})?;
        contexts.lock().push(ctx.clone());
        match kind {
            Kind::Provider => ctx.provide::<dyn Kb>(Arc::new(LocalKb))?,
            Kind::AlwaysFails => return Err("fails".into()),
            Kind::WithChild => {
                let c = counters.clone();
                ctx.plugin(FnPlugin::new("child", move |ctx| {
                    c.applies.fetch_add(1, Ordering::SeqCst);
                    let c = c.clone();
                    ctx.on_dispose(move || {
                        c.cleanups.fetch_add(1, Ordering::SeqCst);
                    })?;
                    Ok(())
                }))?;
            }
            Kind::Plain | Kind::Consumer | Kind::OptionalUser => {}
        }
        Ok(())
    };
    let deps = match kind {
        Kind::Consumer => Deps::new().require::<dyn Kb>(),
        Kind::OptionalUser => Deps::new().optional::<dyn Kb>(),
        _ => Deps::new(),
    };
    Arc::new(FnPlugin::new(format!("{kind:?}"), apply).with_deps(deps))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn no_residue_and_exactly_once_cleanup(ops in proptest::collection::vec(op(), 1..40)) {
        let counters = Arc::new(Counters::default());
        let contexts = Arc::new(parking_lot::Mutex::new(Vec::<Context>::new()));
        let kernel = Kernel::new();
        let mut handles: Vec<PluginHandle> = Vec::new();

        for op in ops {
            match op {
                Op::Load(parent, kind) => {
                    let parent = match parent {
                        Some(i) => contexts.lock().get(i).cloned(),
                        None => Some(kernel.context()),
                    };
                    // Loading into a stale context must fail cleanly rather than leak.
                    if let Some(Ok(handle)) = parent.map(|p| p.plugin_arc(make(kind, &counters, &contexts))) {
                        handles.push(handle);
                    }
                }
                Op::Dispose(i) => { if let Some(h) = handles.get(i) { h.dispose(); } }
                Op::Reload(i) => { if let Some(h) = handles.get(i) { h.reload(); } }
                Op::Emit => kernel.context().emit(&Ping),
            }
            let (applies, cleanups) =
                (counters.applies.load(Ordering::SeqCst), counters.cleanups.load(Ordering::SeqCst));
            prop_assert!(cleanups <= applies, "a cleanup ran more than once");
        }

        kernel.shutdown();
        prop_assert_eq!(counters.applies.load(Ordering::SeqCst), counters.cleanups.load(Ordering::SeqCst));
        prop_assert_eq!(kernel.stats(), KernelStats::default());
        prop_assert!(contexts.lock().iter().all(|c| !c.is_active()));
    }
}
