//! Returning the memory of pages that stay empty.
//!
//! A heap keeps its empty pages, since it is likely to need some again soon. With many
//! threads, those that are not needed add up to a lot of memory. So every now and then
//! a heap returns the memory of pages that have been empty for a while. There is no
//! timer thread: heaps check the time whenever they take or release a page.
//!
//! Exited threads cannot do this, so running ones look after their heaps too.

use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::cache;
use super::heap::{RETIRED, ThreadHeap};
use super::os;
use super::segment::Segment;

/// Pages are kept for between one and two intervals.
const INTERVAL_MS: u64 = 20;

/// When memory that belongs to no running thread was last looked after.
static LAST_SHARED: AtomicU64 = AtomicU64::new(0);

/// SAFETY, for every `unsafe fn` here: `this` must be a valid heap that belongs to the
/// calling thread.
impl ThreadHeap {
    /// Does whatever purging is due.
    pub unsafe fn tick(this: *mut ThreadHeap) {
        let now = os::now_ms();
        // SAFETY: guaranteed by the caller.
        unsafe {
            if now.saturating_sub((*this).last_purge) < INTERVAL_MS {
                return;
            }
            (*this).last_purge = now;
            Self::purge_stale(this);
        }
        let last = LAST_SHARED.load(Relaxed);
        if now.saturating_sub(last) >= INTERVAL_MS
            && LAST_SHARED.compare_exchange(last, now, Relaxed, Relaxed).is_ok()
        {
            purge_retired();
            cache::release_expired();
        }
    }

    /// Purges the pages that were empty at the last call and still are.
    unsafe fn purge_stale(this: *mut ThreadHeap) {
        // SAFETY: a heap owns the segments in its lists, which hold all those with
        // unused pages.
        unsafe {
            for mut segment in (*this).segments {
                while !segment.is_null() {
                    Segment::purge(segment);
                    segment = (*segment).next;
                }
            }
        }
    }

    /// Releases everything unused, and purges all empty pages.
    pub unsafe fn purge_all(this: *mut ThreadHeap) {
        // SAFETY: guaranteed by the caller.
        unsafe {
            Self::collect(this);
            Self::purge_stale(this); // Every empty page is stale after this.
            Self::purge_stale(this);
        }
    }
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
        // SAFETY: off the list, the heap is ours. Retiring puts it back at the front,
        // so that the others get their turn.
        unsafe {
            (*heap).last_purge = os::now_ms(); // So that collecting does not tick.
            ThreadHeap::purge_all(heap);
            ThreadHeap::retire(heap);
        }
    }
}
