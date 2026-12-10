//! Blocking work that async code reaches without a hop to another thread.

/// Run `work` on this thread, after handing this worker's other tasks to
/// another one when this thread is a worker of a multi-thread tokio runtime.
///
/// `tokio::task::block_in_place` rather than `spawn_blocking`: the hop to a
/// pool thread and back costs tens of microseconds on every call, which is
/// what a read of a fraction of a millisecond cannot carry, while this costs
/// only the work itself on a call that turns out not to block. A
/// current-thread runtime, which the CLI's one-connection reads and the
/// in-process daemon of the TUI's tests run on, has no other worker to
/// protect and refuses `block_in_place`, and a thread outside any runtime or
/// on its blocking pool holds no worker; on all of them `work` runs as is.
pub fn in_place<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(work),
        _ => work(),
    }
}
