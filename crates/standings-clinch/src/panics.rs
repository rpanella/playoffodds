//! What a panic said and where, for the fault or the error it becomes.
//!
//! A panic in the work on one list or on one team's statuses is caught there and is a fault of that list or team; a
//! panic anywhere else ends the run. What is reported of either should say where the panic was, and only the panic
//! hook is told that. A program calls `keep_places` once: from then on a panic prints nothing, and its place and
//! what it said are kept for the thread it happened on until whoever catches it there asks (`said`). A panic that
//! ends its thread goes on where the thread is joined (`join`), and what was kept for it goes with it. Without the
//! call a panic is printed as usual and is reported without its place.

use std::any::Any;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::{self, ScopedJoinHandle, ThreadId};

/// The panics no one has asked for yet, in the order they happened: the thread each is on its way through, and its
/// place with what it said.
static KEPT: Mutex<Vec<(ThreadId, String)>> = Mutex::new(Vec::new());

fn kept() -> MutexGuard<'static, Vec<(ThreadId, String)>> {
    KEPT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// From here on a panic prints nothing, and its place and what it said are kept until they are asked for.
pub fn keep_places() {
    std::panic::set_hook(Box::new(|info| {
        let place = info.location().map(|at| format!(" at {}:{}", at.file(), at.line())).unwrap_or_default();
        kept().push((thread::current().id(), format!("{place}: {}", text(info.payload()))));
    }));
}

/// What the panic that the calling thread has just caught said, to follow the word "panicked" or "panic": its
/// place when places are kept, a colon and its message. It is the latest panic on this thread that no one has asked
/// for, whether it happened here or came here through `join`.
pub fn said(panic: &(dyn Any + Send)) -> String {
    let here = thread::current().id();
    let mut kept = kept();
    match kept.iter().rposition(|(thread, _)| *thread == here) {
        Some(at) => kept.remove(at).1,
        None => format!(": {}", text(panic)),
    }
}

/// Waits for a thread of a scope and gives what it returned. A panic that the thread ended with goes on here, on
/// the thread that waited, and takes along what was kept for it: whoever catches it further up is told the place
/// of this panic and not of another thread's that happened to come later.
pub fn join<T>(thread: ScopedJoinHandle<'_, T>) -> T {
    let from = thread.thread().id();
    match thread.join() {
        Ok(value) => value,
        Err(panic) => {
            let here = thread::current().id();
            for entry in kept().iter_mut().filter(|(thread, _)| *thread == from) {
                entry.0 = here;
            }
            std::panic::resume_unwind(panic)
        }
    }
}

fn text(panic: &(dyn Any + Send)) -> String {
    if let Some(text) = panic.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = panic.downcast_ref::<String>() {
        text.clone()
    } else {
        "no message".to_string()
    }
}
