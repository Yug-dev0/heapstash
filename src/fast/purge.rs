//! Returning the memory of pages that stay empty.
//!
//! A heap keeps its empty pages, since it is likely to need some again soon. With many
//! threads, those that are not needed add up to a lot of memory. So every now and then
//! a heap returns the memory of pages that have been empty for a while. Heaps check the
//! time whenever they take or release a page.
//!
//! Threads that sleep or have exited cannot do this, so running ones look after their
//! heaps too. When nothing runs at all, only the optional cleaner thread can.

use core::ptr;
use core::sync::atomic::{
    AtomicBool, AtomicPtr, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed},
};
use core::time::Duration;
use std::{io, thread};

use super::cache;
use super::heap::{ALL, FIRST_MEDIUM, RETIRED, ThreadHeap};
use super::os;
use super::segment::Segment;
use super::size::CLASSES;

/// Pages are kept for between one and two intervals.
const INTERVAL_MS: u64 = 20;

/// The least time between cleaning up after all exited threads at once.
const SWEEP_MS: u64 = 1000;

/// When memory that belongs to no running thread was last looked after.
static LAST_SHARED: AtomicU64 = AtomicU64::new(0);

/// When [`sweep`] last ran.
static LAST_SWEEP: AtomicU64 = AtomicU64::new(0);

/// The most threads that have used the allocator at once, and the processor's cores.
static HEAPS: AtomicUsize = AtomicUsize::new(0);
static CORES: AtomicUsize = AtomicUsize::new(0);

/// Whether the cleaner thread runs.
static CLEANER: AtomicBool = AtomicBool::new(false);

/// Threads that have a heap now.
static THREADS: AtomicUsize = AtomicUsize::new(0);

/// Called for every new heap.
pub fn count_heap() {
    if HEAPS.fetch_add(1, Relaxed) == 0 {
        CORES.store(os::cpu_count(), Relaxed);
    }
}

/// Called when a thread is about to get a heap.
pub fn thread_came() {
    THREADS.fetch_add(1, Relaxed);
}

/// Called when a thread has given up its heap. If that leaves one thread at most, the
/// program may well go idle, and then nobody cleans up later.
pub fn thread_left() {
    if THREADS.fetch_sub(1, Relaxed) <= 2 && is_due(&LAST_SWEEP, SWEEP_MS) {
        for _ in 0..HEAPS.load(Relaxed).min(1000) {
            purge_retired();
        }
        cache::clear();
    }
}

/// Whether there have been more threads than cores, not counting the main thread.
///
/// Linux can back memory with huge pages of 2 MiB. They make addresses faster to look
/// up, but also fill any gaps. With a thread per core, each uses enough memory to gain
/// from them. With many more, as in a server with one per connection, they made it use
/// a third more memory.
pub fn many_threads() -> bool {
    HEAPS.load(Relaxed) > CORES.load(Relaxed) + 1
}

/// Whether `interval` has passed since `last`. Then updates it, so that only one of
/// several threads is told so.
fn is_due(last: &AtomicU64, interval: u64) -> bool {
    let (now, before) = (os::now_ms(), last.load(Relaxed));
    now.saturating_sub(before) >= interval
        && last.compare_exchange(before, now, Relaxed, Relaxed).is_ok()
}

/// SAFETY, for every `unsafe fn` here: `this` must be a valid heap that belongs to the
/// calling thread, unless it says that any thread may call it.
impl ThreadHeap {
    /// Does whatever purging is due.
    pub unsafe fn tick(this: *mut ThreadHeap) {
        let now = os::now_ms();
        // SAFETY: guaranteed by the caller.
        unsafe {
            if now.saturating_sub((*this).last_purge.load(Relaxed)) < INTERVAL_MS {
                return;
            }
            (*this).last_purge.store(now, Relaxed);
            Self::release_empty(this);
            if CLEANER.load(Relaxed) {
                return; // It does the rest, so that this thread need not wait for it.
            }
            Self::purge_stale(this);
        }
        if is_due(&LAST_SHARED, INTERVAL_MS) {
            purge_sleeping();
            purge_retired();
            cache::release_expired();
        }
    }

    /// Releases the medium pages that are empty, but were kept for reuse.
    unsafe fn release_empty(this: *mut ThreadHeap) {
        // SAFETY: a heap owns the pages in its bins.
        unsafe {
            for class in FIRST_MEDIUM as usize..CLASSES {
                let page = (*this).bins[class].head;
                if !page.is_null() && (*page).used == 0 {
                    Self::release_page(this, page);
                }
            }
        }
    }

    /// Chooses the pages that were empty at the last call and still are.
    ///
    /// # Safety
    /// The caller must hold the lock, but need not own the heap.
    unsafe fn choose_pages_to_purge(this: *mut ThreadHeap) {
        // SAFETY: the lists hold all segments with unused pages.
        unsafe {
            for mut segment in (*this).segments {
                while !segment.is_null() {
                    Segment::choose_pages_to_purge(segment);
                    segment = (*segment).next;
                }
            }
        }
    }

    /// Purges a few chosen pages. False if none are left. Any thread may call this.
    unsafe fn purge_some(this: *mut ThreadHeap) -> bool {
        // SAFETY: the lock keeps the owner from changing the lists meanwhile.
        (unsafe { &(*this).lock }).with(|_| unsafe {
            for mut segment in (*this).segments {
                while !segment.is_null() {
                    if Segment::purge_some(segment) {
                        return true;
                    }
                    segment = (*segment).next;
                }
            }
            false
        })
    }

    /// Purges the pages that were empty at the last call and still are. Any thread may
    /// call this.
    unsafe fn purge_stale(this: *mut ThreadHeap) {
        // SAFETY: guaranteed by the caller.
        unsafe {
            (*this).lock.with(|_| Self::choose_pages_to_purge(this));
            // The lock is free in between, so the owner never waits for long.
            while Self::purge_some(this) {}
        }
    }

    /// Purges every empty page. Any thread may call this.
    unsafe fn purge_empty(this: *mut ThreadHeap) {
        // SAFETY: guaranteed by the caller.
        unsafe {
            (*this).lock.with(|_| Self::choose_pages_to_purge(this));
            Self::purge_stale(this);
        }
    }

    /// Purges the empty pages of any heap whose thread has not done so for a while. Any
    /// thread may call this.
    unsafe fn purge_if_idle(this: *mut ThreadHeap) {
        // SAFETY: heaps are never destroyed.
        unsafe {
            let last = (*this).last_purge.load(Relaxed);
            if os::now_ms().saturating_sub(last) >= 2 * INTERVAL_MS
                && is_due(&(*this).last_purge, INTERVAL_MS)
            {
                Self::purge_empty(this);
            }
        }
    }

    /// Releases everything unused, and purges all empty pages.
    pub unsafe fn purge_all(this: *mut ThreadHeap) {
        // SAFETY: guaranteed by the caller.
        unsafe {
            Self::collect(this);
            Self::purge_empty(this);
        }
    }
}

/// Looks after the next few heaps whose threads may be asleep.
fn purge_sleeping() {
    static NEXT: AtomicPtr<ThreadHeap> = AtomicPtr::new(ptr::null_mut());
    let mut heap = NEXT.load(Acquire);
    let returns = os::returns();
    for _ in 0..16 {
        if heap.is_null() {
            heap = ALL.load(Acquire);
            if heap.is_null() {
                return;
            }
        }
        // SAFETY: heaps are never destroyed, and their place in the list never changes.
        unsafe {
            ThreadHeap::purge_if_idle(heap);
            heap = (*heap).next_heap;
        }
        if os::returns() != returns {
            break; // Enough work for one thread at a time.
        }
    }
    NEXT.store(heap, core::sync::atomic::Ordering::Release);
}

/// Collects what other threads have freed in the heap that was retired for longest.
fn purge_retired() {
    let heap = RETIRED.with(|retired| {
        let mut link = &raw mut retired.0;
        // SAFETY: heaps on the list are valid, and the lock protects their links.
        unsafe {
            if (*link).is_null() {
                return ptr::null_mut();
            }
            while !(**link).next_retired.is_null() {
                link = &raw mut (**link).next_retired;
            }
            link.replace(ptr::null_mut())
        }
    });
    if !heap.is_null() {
        // SAFETY: off the list, the heap is ours. This puts it back at the front, so
        // that the others get their turn.
        unsafe {
            (*heap).last_purge.store(os::now_ms(), Relaxed); // So collecting does not tick.
            ThreadHeap::purge_all(heap);
            ThreadHeap::set_aside(heap);
        }
    }
}

/// Starts the thread that cleans up when all others sleep, unless it already runs.
pub fn start_cleaner() -> io::Result<()> {
    if CLEANER.swap(true, Relaxed) {
        return Ok(());
    }
    let result = thread::Builder::new().name("heapstash".into()).stack_size(64 * 1024).spawn(clean);
    if result.is_err() {
        CLEANER.store(false, Relaxed);
    }
    result.map(drop)
}

fn clean() {
    let mut pause = INTERVAL_MS;
    loop {
        thread::sleep(Duration::from_millis(pause));
        let before = os::returns();
        let mut heap = ALL.load(Acquire);
        while !heap.is_null() {
            // SAFETY: heaps are never destroyed, and their place in the list never changes.
            unsafe {
                ThreadHeap::purge_stale(heap);
                heap = (*heap).next_heap;
            }
        }
        for _ in 0..HEAPS.load(Relaxed).min(32) {
            purge_retired();
        }
        cache::release_expired();
        // Less often while there is nothing to do.
        let busy = os::returns() != before || !cache::is_empty();
        pause = if busy { INTERVAL_MS } else { (pause * 2).min(1000) };
    }
}
