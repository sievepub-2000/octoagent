//! Channels whose messages wake the UI thread (0.1.22, S1).
//!
//! Worker threads report to the panel through channels. The UI used to find their messages
//! by polling every 250 ms even when nothing happened; with these channels each message asks
//! the event loop to drain once, so an idle panel only needs a slow safety-net timer.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};

/// A drain is already queued on the event loop; further messages ride along with it.
static PENDING: AtomicBool = AtomicBool::new(false);

thread_local! {
    static DRAIN: RefCell<Option<Rc<dyn Fn()>>> = RefCell::new(None);
}

/// What runs on the UI thread when a message arrives (call on the UI thread).
pub fn set_drain(drain: Rc<dyn Fn()>) {
    DRAIN.with(|d| *d.borrow_mut() = Some(drain));
}

/// The drain has started reading the channels: later messages need a new wake.
pub fn drained() {
    PENDING.store(false, Ordering::SeqCst);
}

/// Like `std::sync::mpsc::channel`, but every message also wakes the UI thread. A small relay
/// thread waits on the sending side, so senders need no change; it ends with the last sender.
#[must_use]
pub fn channel<T: Send + 'static>(name: &str) -> (Sender<T>, Receiver<T>) {
    let (tx, relay_rx) = std::sync::mpsc::channel::<T>();
    let (out_tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name(format!("oa-wake-{name}"))
        .spawn(move || {
            for msg in relay_rx {
                if out_tx.send(msg).is_err() {
                    break;
                }
                wake();
            }
        });
    if let Err(e) = spawned {
        tracing::warn!("could not start the {name} relay ({e}); the UI timer still drains it");
        return std::sync::mpsc::channel();
    }
    (tx, rx)
}

fn wake() {
    if PENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    let queued = slint::invoke_from_event_loop(|| {
        let drain = DRAIN.with(|d| d.borrow().clone());
        match drain {
            Some(drain) => drain(),
            None => drained(),
        }
    });
    // No event loop yet (or any more): let the next message try again.
    if queued.is_err() {
        drained();
    }
}
