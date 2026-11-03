//! The one way background work reaches the UI.
//!
//! Slint's event loop and tokio are separate worlds. Work runs on
//! `dbengine::runtime()`; its result comes back through
//! `Weak::upgrade_in_event_loop`, which runs the closure on the UI thread with a
//! strong handle — or drops it if the window is already gone. `slint::spawn_local`
//! is deliberately not used: Slint's docs warn that tokio futures need a tokio
//! runtime context, which the UI thread does not have.

use std::future::Future;

/// Runs `work` on `dbengine::runtime()`; when it finishes, runs `apply` on the UI
/// thread with the component, if it still exists.
pub fn spawn<C, T, F, A>(ui: &slint::Weak<C>, work: F, apply: A)
where
    C: slint::ComponentHandle + 'static,
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    A: FnOnce(C, T) + Send + 'static,
{
    let ui = ui.clone();
    dbengine::runtime().spawn(async move {
        let result = work.await;
        // Err means the event loop has ended: nobody left to tell.
        let _ = ui.upgrade_in_event_loop(move |component| apply(component, result));
    });
}

/// Something in flight that the user can stop: what to call it, and how to stop it.
///
/// The stop is a closure taken out in advance, because by the time somebody presses Stop
/// the thing it must reach is borrowed by the work it is stopping — a cursor's fetch holds
/// the cursor. The closure must not take `Connection::lane()`: it exists to interrupt
/// whoever is holding it.
pub struct RunningTask {
    /// Shown next to the Stop button ("Loading rows").
    pub label: String,
    cancel: Box<dyn FnOnce() + Send>,
}

impl RunningTask {
    pub fn new(label: impl Into<String>, cancel: impl FnOnce() + Send + 'static) -> Self {
        RunningTask {
            label: label.into(),
            cancel: Box::new(cancel),
        }
    }

    /// Asks the work to stop. Returns at once; what actually happened shows up where the
    /// work reports its result, since a fetch that had already finished leaves nothing to stop.
    pub fn stop(self) {
        (self.cancel)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn stop_runs_the_cancel_closure_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let task = RunningTask::new("Loading rows", move || {
            seen.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(task.label, "Loading rows");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "creating a task stops nothing"
        );
        task.stop();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
