//! Groups, which count the memory of a part of the program.
//!
//! What a group counts is in one of a fixed number of slots, so that counting never
//! allocates. Blocks can outlive their `Group`, so a slot is only used again when its
//! last block is gone as well.

use core::fmt;
use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};
use core::task::{Context, Poll};
use std::boxed::Box;
use std::string::String;
use std::sync::{Mutex, PoisonError};
use std::vec::Vec;

use super::LOCAL;
use super::report::GroupUse;

const SLOTS: usize = 16 * 1024;

#[repr(align(128))]
struct Slot {
    /// Bytes in blocks of the group, and the most there have been.
    used: AtomicUsize,
    peak: AtomicUsize,
    limit: AtomicUsize,
    /// Blocks of the group, plus `Group`s that refer to it. The slot is free at 0.
    references: AtomicUsize,
    name: Mutex<String>,
}

static GROUPS: [Slot; SLOTS] = [const {
    Slot {
        used: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
        limit: AtomicUsize::new(0),
        references: AtomicUsize::new(0),
        name: Mutex::new(String::new()),
    }
}; SLOTS];

/// Where to look for a free slot next. Slot 0 is never used, as it means "no group".
static NEXT: AtomicU32 = AtomicU32::new(1);

/// Counts the memory of a part of a program, optionally with a limit.
///
/// Memory counts towards the group in whose [`scope`](Self::scope) it was allocated, and
/// does so until it is freed, no matter where. Only the innermost scope counts. Threads
/// started in a scope are not in it.
///
/// Clones refer to the same group. There can be 16,383 groups at a time, including those
/// dropped while some of their memory is still in use.
///
/// Groups only count with [`TrackedAlloc`](crate::TrackedAlloc) as the global allocator.
pub struct Group(u32);

impl Group {
    /// A group without a limit. Reports add up groups of the same name.
    ///
    /// # Panics
    /// If there are too many groups.
    pub fn new(name: impl Into<String>) -> Self {
        Self::with_limit(name, usize::MAX)
    }

    /// A group that should use at most `limit` bytes.
    ///
    /// Allocations beyond the limit still succeed, because Rust programs abort if one
    /// fails. Instead, [`check`](Self::check) then returns an error, and
    /// [`watch`](Self::watch) stops its task.
    ///
    /// # Panics
    /// If there are too many groups.
    pub fn with_limit(name: impl Into<String>, limit: usize) -> Self {
        let name = name.into();
        for _ in 1..SLOTS {
            let index = NEXT.fetch_add(1, Relaxed) as usize % SLOTS;
            let slot = &GROUPS[index];
            if index != 0 && slot.references.compare_exchange(0, 1, Acquire, Relaxed).is_ok() {
                slot.peak.store(0, Relaxed);
                slot.limit.store(limit, Relaxed);
                *slot.name.lock().unwrap_or_else(PoisonError::into_inner) = name;
                return Self(index as u32);
            }
        }
        panic!("heapstash: too many groups");
    }

    /// Runs `f`. What it allocates belongs to this group.
    pub fn scope<R>(&self, f: impl FnOnce() -> R) -> R {
        struct Restore(u32);
        impl Drop for Restore {
            fn drop(&mut self) {
                LOCAL.with(|local| local.group.set(self.0));
            }
        }
        let _restore = Restore(LOCAL.with(|local| local.group.replace(self.0)));
        f()
    }

    /// Runs an async task in this group, and drops it when it goes over the limit, which
    /// frees its memory. That happens where the task waits for something: one that never
    /// does should call [`check`](Self::check) now and then.
    pub fn watch<F: Future>(&self, task: F) -> Watch<F> {
        Watch { task: Some(self.scope(|| Box::pin(task))), group: self.clone() }
    }

    /// Bytes in use. Like all sizes here, this is what the program asked for, without
    /// what the allocator adds.
    pub fn used(&self) -> usize {
        self.slot().used.load(Relaxed)
    }

    /// The most bytes that were in use at once.
    pub fn peak(&self) -> usize {
        self.slot().peak.load(Relaxed)
    }

    /// Returns an error if the group uses more than its limit now.
    pub fn check(&self) -> Result<(), OverLimit> {
        let (used, limit) = (self.used(), self.slot().limit.load(Relaxed));
        if used <= limit { Ok(()) } else { Err(OverLimit { used, limit }) }
    }

    fn slot(&self) -> &'static Slot {
        &GROUPS[self.0 as usize]
    }
}

impl Clone for Group {
    fn clone(&self) -> Self {
        self.slot().references.fetch_add(1, Relaxed);
        Self(self.0)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        // Release, and Acquire when the slot is used again: whoever does that then sees
        // everything that happened in this group.
        self.slot().references.fetch_sub(1, Release);
    }
}

impl fmt::Debug for Group {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let name = self.slot().name.lock().unwrap_or_else(PoisonError::into_inner).clone();
        f.debug_struct("Group").field("name", &name).field("used", &self.used()).finish()
    }
}

#[inline]
pub fn add(group: u32, size: usize) {
    let slot = &GROUPS[group as usize];
    slot.references.fetch_add(1, Relaxed);
    let used = slot.used.fetch_add(size, Relaxed) + size;
    if used > slot.peak.load(Relaxed) {
        slot.peak.fetch_max(used, Relaxed);
    }
}

#[inline]
pub fn subtract(group: u32, size: usize) {
    let slot = &GROUPS[group as usize];
    slot.used.fetch_sub(size, Relaxed);
    slot.references.fetch_sub(1, Release);
}

/// What every group uses, with those of the same name added up.
pub fn all() -> Vec<GroupUse> {
    let mut found: Vec<GroupUse> = Vec::new();
    for slot in &GROUPS[1..] {
        if slot.references.load(Acquire) == 0 {
            continue;
        }
        let name = slot.name.lock().unwrap_or_else(PoisonError::into_inner).clone();
        found.push(GroupUse {
            name,
            groups: 1,
            bytes: slot.used.load(Relaxed),
            peak: slot.peak.load(Relaxed),
        });
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found.dedup_by(|next, sum| {
        let same = next.name == sum.name;
        if same {
            sum.groups += next.groups;
            sum.bytes += next.bytes;
            sum.peak = sum.peak.max(next.peak);
        }
        same
    });
    found.sort_by_key(|group| core::cmp::Reverse(group.bytes));
    found
}

/// A [`Group`] uses more memory than its limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct OverLimit {
    /// Bytes in use when this was noticed.
    pub used: usize,
    pub limit: usize,
}

impl fmt::Display for OverLimit {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "over the memory limit: {} of {} bytes used", self.used, self.limit)
    }
}

impl std::error::Error for OverLimit {}

/// The task of [`Group::watch`]. Returns what the task does, or an error if that was
/// stopped.
#[must_use = "futures do nothing unless awaited"]
pub struct Watch<F> {
    /// `None` when done.
    task: Option<Pin<Box<F>>>,
    group: Group,
}

impl<F: Future> Future for Watch<F> {
    type Output = Result<F::Output, OverLimit>;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context) -> Poll<Self::Output> {
        let this = &mut *self;
        let task = this.task.as_mut().expect("polled again after it was done");
        let result = this.group.scope(|| task.as_mut().poll(context));
        let result = match (result, this.group.check()) {
            (Poll::Ready(output), _) => Ok(output),
            (Poll::Pending, Err(error)) => Err(error),
            (Poll::Pending, Ok(())) => return Poll::Pending,
        };
        this.group.scope(|| this.task = None);
        Poll::Ready(result)
    }
}
