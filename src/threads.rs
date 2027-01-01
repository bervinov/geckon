//! Common to all threads: a small stack and a lock that survives a panic in another thread.

use std::{
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
};

use crate::text::note;

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// There may be many threads, so the stack is small.
pub fn try_spawn(work: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    thread::Builder::new().stack_size(128 * 1024).spawn(work).map(drop)
}

/// Does this with each of them at the same time. Whoever gets no thread waits for its turn here: when there are too many of them
/// in the whole system, somebody still has to wake the projects. None: this one has failed.
pub fn together<T: Sync, R: Send>(list: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<Option<R>> {
    let work = &work;
    thread::scope(|scope| {
        let calls: Vec<_> = list.iter().map(|one| (one, thread::Builder::new().spawn_scoped(scope, move || work(one)))).collect();
        calls.into_iter().map(|(one, call)| call.map_or_else(|_| Some(work(one)), |call| call.join().ok())).collect()
    })
}

/// Without a thread somebody's connection gets no answer. Nothing can be done about it here, but the log must show why.
pub fn spawn(work: impl FnOnce() + Send + 'static) {
    static TOLD: AtomicBool = AtomicBool::new(false);
    if let Err(error) = try_spawn(work)
        && !TOLD.swap(true, Relaxed)
    {
        note(&format!("cannot start a thread, some connections get no answer: {error}"));
    }
}
