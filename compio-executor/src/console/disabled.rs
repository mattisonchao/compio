//! No-op stand-ins used when the `console` feature is disabled.

use std::marker::PhantomData;

/// Metadata of a spawned task, reported to the console.
///
/// Zero-sized and inert unless the `console` feature is enabled.
#[cfg(not(compio_sim))]
#[derive(Debug, Clone, Copy)]
pub struct SpawnMeta;

/// Metadata of a spawned task, reported to the console.
///
/// Inert unless the `console` feature is enabled, except for the location of
/// the spawn, which a simulation build keeps for its
/// [`Scheduler`](crate::Scheduler).
#[cfg(compio_sim)]
#[derive(Debug, Clone, Copy)]
pub struct SpawnMeta(Option<&'static std::panic::Location<'static>>);

impl SpawnMeta {
    /// Capture the location of the caller.
    ///
    /// Discards it. The spawns that call this stay `#[track_caller]` either
    /// way: a feature of this crate cannot reach the wrappers in the crates
    /// that depend on it, so gating them on one of their own would attribute
    /// every task to compio itself in a build that enables only this one. The
    /// implicit argument is dead here, and mostly optimised away.
    #[cfg(not(compio_sim))]
    #[inline(always)]
    pub fn capture() -> Self {
        Self
    }

    /// Capture the location of the caller.
    ///
    /// A simulation build keeps it, for [`location`](Self::location).
    #[cfg(compio_sim)]
    #[inline(always)]
    #[track_caller]
    pub fn capture() -> Self {
        Self(Some(std::panic::Location::caller()))
    }

    /// Name the task, which the console displays in a column of its own.
    #[inline(always)]
    pub fn named(self, _name: &'static str) -> Self {
        self
    }

    /// Do not report the task to the console at all.
    #[cfg(not(compio_sim))]
    #[inline(always)]
    pub fn untracked() -> Self {
        Self
    }

    /// Do not report the task to the console at all.
    #[cfg(compio_sim)]
    #[inline(always)]
    pub fn untracked() -> Self {
        Self(None)
    }

    /// Where the task was spawned, when it is known: it is not for an
    /// [untracked](Self::untracked) task.
    #[cfg(compio_sim)]
    #[inline(always)]
    pub fn location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.0
    }
}

/// The guard returned by [`TaskSpan::enter`].
///
/// The enabled variant measures the busy time of a task as the time its guard
/// is alive, so dropping it right away is a bug that this makes visible in both
/// configurations. It borrows the span for the same reason: the enabled guard
/// does, and code that compiles without the feature has to compile with it.
#[must_use = "the task span is exited as soon as this is dropped"]
pub(crate) struct Entered<'a>(PhantomData<&'a TaskSpan>);

/// The guard [`TaskSpan::enter`] returns, named the same in both variants so
/// that the parity assertions can reach it.
pub(crate) type EnterGuard<'a> = Entered<'a>;

/// The `runtime.spawn` span of a task.
#[derive(Debug)]
pub(crate) struct TaskSpan;

impl TaskSpan {
    #[inline(always)]
    #[expect(
        clippy::extra_unused_type_parameters,
        reason = "mirrors the enabled variant, which records the future's size"
    )]
    pub(crate) fn new<F>(_meta: SpawnMeta) -> Self {
        Self
    }

    #[inline(always)]
    pub(crate) fn enter(&self) -> EnterGuard<'_> {
        Entered(PhantomData)
    }

    #[inline(always)]
    pub(crate) fn waker_op(&self, _op: super::WakerOp) {}
}

/// Instrument a closure about to be handed to the blocking pool, so that it
/// shows up as a blocking task in the console.
///
/// This is a no-op unless the `console` feature is enabled.
///
/// Plumbing for `compio-runtime`, not covered by this crate's semver.
#[doc(hidden)]
#[inline(always)]
pub fn instrument_blocking<T, F: FnOnce() -> T>(_meta: SpawnMeta, f: F) -> impl FnOnce() -> T {
    f
}

/// Instrument a future blocked on by the runtime, so that it shows up as a
/// task in the console.
///
/// This is a no-op unless the `console` feature is enabled.
///
/// Plumbing for `compio-runtime`, not covered by this crate's semver.
#[doc(hidden)]
#[inline(always)]
pub fn instrument_block_on<F: Future>(_meta: SpawnMeta, fut: F) -> impl Future<Output = F::Output> {
    fut
}

/// Instrument a future executed by a compatibility layer, so that it shows up
/// as a task in the console.
///
/// This is a no-op unless the `console` feature is enabled.
///
/// Plumbing for `compio-compat`, not covered by this crate's semver.
#[doc(hidden)]
#[inline(always)]
pub fn instrument_execute<F: Future>(_meta: SpawnMeta, fut: F) -> impl Future<Output = F::Output> {
    fut
}
