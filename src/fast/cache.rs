//! A bounded, process-wide cache of unused mappings, which avoids repeated `mmap`
//! calls and page faults. Holds both segments and large allocations.

use core::ptr;

use super::lock::SpinLock;
use super::os;

const SLOTS: usize = 64;
const MAX_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy)]
struct Mapping {
    ptr: *mut u8,
    len: usize,
}

const EMPTY: Mapping = Mapping { ptr: ptr::null_mut(), len: 0 };

struct Cache {
    slots: [Mapping; SLOTS],
    bytes: usize,
    /// The slot to evict next when all are taken.
    oldest: usize,
}

// SAFETY: the cache exclusively owns the mappings it holds.
unsafe impl Send for Cache {}

static CACHE: SpinLock<Cache> =
    SpinLock::new(Cache { slots: [EMPTY; SLOTS], bytes: 0, oldest: 0 });

/// Returns `len` bytes aligned to `align`, and whether they are known to be zero.
/// The pointer is null when the OS is out of memory.
pub fn take(len: usize, align: usize) -> (*mut u8, bool) {
    let cached = CACHE.with(|cache| {
        let fits = |m: &&mut Mapping| m.len == len && m.ptr.addr() & (align - 1) == 0;
        let found = core::mem::replace(cache.slots.iter_mut().find(fits)?, EMPTY);
        cache.bytes -= len;
        Some(found.ptr)
    });
    match cached {
        Some(p) => (p, false),
        None => (os::map(len, align), true),
    }
}

/// Gives back a mapping, keeping it for reuse if there is room.
///
/// # Safety
/// The range must be a whole mapping obtained from [`take`] and no longer in use.
pub unsafe fn give(ptr: *mut u8, len: usize) {
    let unwanted = CACHE.with(|cache| {
        let new = Mapping { ptr, len };
        if cache.bytes + len > MAX_BYTES {
            return new;
        }
        cache.bytes += len;
        if let Some(slot) = cache.slots.iter_mut().find(|m| m.ptr.is_null()) {
            *slot = new;
            return EMPTY;
        }
        let evicted = core::mem::replace(&mut cache.slots[cache.oldest], new);
        cache.oldest = (cache.oldest + 1) % SLOTS;
        cache.bytes -= evicted.len;
        evicted
    });
    if !unwanted.ptr.is_null() {
        // SAFETY: owned by us, and no longer in the cache.
        unsafe { os::unmap(unwanted.ptr, unwanted.len) };
    }
}

/// Returns every cached mapping to the OS.
pub fn clear() {
    let slots = CACHE.with(|cache| {
        cache.bytes = 0;
        core::mem::replace(&mut cache.slots, [EMPTY; SLOTS])
    });
    for m in slots.iter().filter(|m| !m.ptr.is_null()) {
        // SAFETY: owned by us, and no longer in the cache.
        unsafe { os::unmap(m.ptr, m.len) };
    }
}
