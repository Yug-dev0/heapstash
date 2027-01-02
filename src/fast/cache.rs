//! A bounded, process-wide cache of unused mappings, which avoids repeated `mmap`
//! calls and page faults. Holds both segments and large allocations.
//!
//! Mappings that go unused for a while are returned to the OS. There is no timer
//! thread: each use of the cache also checks for expired ones, and so does `purge`.

use core::ptr;

use super::lock::SpinLock;
use super::os;

const SLOTS: usize = 64;
const MAX_BYTES: usize = 128 * 1024 * 1024;
/// How long a mapping may go unused.
const MAX_AGE_MS: u64 = 20;
/// Mappings are only split at multiples of this.
const STEP: usize = 64 * 1024;

#[derive(Clone, Copy)]
struct Mapping {
    ptr: *mut u8,
    len: usize,
    /// When it was cached.
    since: u64,
    /// Whether it follows memory that was cut off from it, and may be in use.
    cut: bool,
}

const EMPTY: Mapping = Mapping { ptr: ptr::null_mut(), len: 0, since: 0, cut: false };

struct Cache {
    slots: [Mapping; SLOTS],
    bytes: usize,
}

// SAFETY: the cache exclusively owns the mappings it holds.
unsafe impl Send for Cache {}

static CACHE: SpinLock<Cache> = SpinLock::new(Cache { slots: [EMPTY; SLOTS], bytes: 0 });

/// The age of the larger mapping, which two joined ones then share.
fn larger(a: &Mapping, b: &Mapping) -> u64 {
    if a.len > b.len { a.since } else { b.since }
}

impl Cache {
    fn remove(&mut self, slot: usize) -> Mapping {
        let mapping = core::mem::replace(&mut self.slots[slot], EMPTY);
        self.bytes -= mapping.len;
        mapping
    }

    /// Removes the mapping cached for the longest time, if it has expired.
    fn expire(&mut self, now: u64) -> Mapping {
        let mut oldest = None;
        for (i, m) in self.slots.iter().enumerate() {
            if !m.ptr.is_null() && oldest.is_none_or(|o: usize| m.since < self.slots[o].since) {
                oldest = Some(i);
            }
        }
        match oldest {
            Some(i) if now.saturating_sub(self.slots[i].since) > MAX_AGE_MS => self.remove(i),
            _ => EMPTY,
        }
    }
}

/// Returns `len` bytes aligned to `align`, and whether they are known to be zero.
/// The pointer is null when the OS is out of memory.
pub fn take(len: usize, align: usize) -> (*mut u8, bool) {
    let cached = take_cached(len, align);
    if cached.is_null() { (os::map(len, align), true) } else { (cached, false) }
}

/// Like [`take`], but null if the cache has no suitable mapping.
pub fn take_cached(len: usize, align: usize) -> *mut u8 {
    take_at(len, align, false)
}

/// Like [`take`], for a buffer that is growing, and so will probably grow again.
pub fn take_growing(len: usize, align: usize) -> (*mut u8, bool) {
    let cached = take_growing_cached(len, align);
    if cached.is_null() { (os::map(len, align), true) } else { (cached, false) }
}

/// Like [`take_growing`], but null if the cache has no suitable mapping.
pub fn take_growing_cached(len: usize, align: usize) -> *mut u8 {
    take_at(len, align, true)
}

/// Takes from the smallest mapping that is large enough, or the largest when `growing`.
/// If that one follows memory in use, a growing buffer goes in its middle: then both
/// have room to grow in place.
fn take_at(len: usize, align: usize, growing: bool) -> *mut u8 {
    let now = os::now_ms();
    let (found, expired) = CACHE.with(|cache| {
        let mut best: Option<usize> = None;
        for (i, m) in cache.slots.iter().enumerate() {
            if m.len >= len
                && m.ptr.addr() & (align - 1) == 0
                && best.is_none_or(|b| (m.len < cache.slots[b].len) != growing)
            {
                best = Some(i);
                if m.len == len && !growing {
                    break;
                }
            }
        }
        let found = match best {
            Some(i) => {
                let m = cache.slots[i];
                let empty = cache.slots.iter().position(|m| m.ptr.is_null());
                let mut before = 0;
                if let Some(empty) = empty
                    && growing
                    && m.cut
                    && m.len / 2 >= len
                {
                    before = (m.len / 2).next_multiple_of(align.max(STEP));
                    if before + len <= m.len {
                        cache.slots[empty] = Mapping { len: before, ..m };
                    } else {
                        before = 0;
                    }
                }
                let found = m.ptr.wrapping_add(before);
                let rest = m.len - before - len;
                cache.bytes -= len;
                cache.slots[i] = if rest == 0 {
                    EMPTY
                } else {
                    Mapping { ptr: found.wrapping_add(len), len: rest, since: m.since, cut: true }
                };
                found
            }
            None => ptr::null_mut(),
        };
        (found, cache.expire(now))
    });
    release(expired);
    found
}

/// Grows an allocation into cached memory that happens to follow it. Returns false,
/// changing nothing, if there is not enough.
pub fn extend(ptr: *mut u8, old: usize, new: usize) -> bool {
    let end = ptr.addr() + old;
    let more = new - old;
    CACHE.with(|cache| {
        let next = cache.slots.iter_mut().find(|m| m.ptr.addr() == end && m.len >= more);
        let Some(m) = next else { return false };
        if m.len == more {
            *m = EMPTY;
        } else {
            m.ptr = m.ptr.wrapping_add(more);
            m.len -= more;
        }
        cache.bytes -= more;
        true
    })
}

/// Gives back a mapping, keeping it for reuse if there is room.
///
/// # Safety
/// The range must be a whole mapping obtained from [`take`] and no longer in use.
pub unsafe fn give(ptr: *mut u8, len: usize) {
    debug_assert!(len.is_multiple_of(STEP));
    let now = os::now_ms();
    let (unwanted, expired) = CACHE.with(|cache| {
        let mut new = Mapping { ptr, len, since: now, cut: false };
        for i in 0..SLOTS {
            let m = cache.slots[i];
            if !m.ptr.is_null() && m.ptr.addr() + m.len == new.ptr.addr() {
                let since = larger(&m, &new);
                new = Mapping { ptr: m.ptr, len: m.len + new.len, since, cut: m.cut };
                cache.remove(i);
            } else if !m.ptr.is_null() && new.ptr.addr() + new.len == m.ptr.addr() {
                let since = larger(&m, &new);
                new = Mapping { ptr: new.ptr, len: m.len + new.len, since, cut: new.cut };
                cache.remove(i);
            }
        }
        let len = new.len;
        if len > MAX_BYTES {
            return (new, cache.expire(now));
        }
        let mut evicted = EMPTY;
        let slot = match cache.slots.iter().position(|m| m.ptr.is_null()) {
            Some(slot) if cache.bytes + len <= MAX_BYTES => slot,
            Some(_) => return (new, cache.expire(now)),
            None => {
                let slot = (0..SLOTS).min_by_key(|&i| cache.slots[i].since).unwrap_or(0);
                evicted = cache.remove(slot);
                slot
            }
        };
        if cache.bytes + len > MAX_BYTES {
            return (new, evicted);
        }
        cache.slots[slot] = new;
        cache.bytes += len;
        (evicted, cache.expire(now))
    });
    release(unwanted);
    release(expired);
}

fn release(m: Mapping) {
    if !m.ptr.is_null() {
        // SAFETY: owned by us, and no longer in the cache.
        unsafe { os::unmap(m.ptr, m.len) };
    }
}

/// Returns all mappings that have gone unused for too long to the OS.
pub fn release_expired() {
    let now = os::now_ms();
    loop {
        // One at a time, so that other threads never wait for a system call.
        let expired = CACHE.with(|cache| cache.expire(now));
        if expired.ptr.is_null() {
            return;
        }
        release(expired);
    }
}

/// Whether nothing is cached.
pub fn is_empty() -> bool {
    CACHE.with(|cache| cache.bytes == 0)
}

/// Returns every cached mapping to the OS.
pub fn clear() {
    let slots = CACHE.with(|cache| {
        cache.bytes = 0;
        core::mem::replace(&mut cache.slots, [EMPTY; SLOTS])
    });
    slots.into_iter().for_each(release);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test, because the cache is shared by the whole process.
    #[test]
    fn splits_extends_joins_and_expires() {
        const MIB: usize = 1 << 20;
        clear();
        let (p, zeroed) = take(8 * MIB, STEP);
        assert!(zeroed && !p.is_null());
        // SAFETY: each range given back is owned here, and not used afterwards.
        unsafe {
            give(p, 8 * MIB);
            assert_eq!(take(MIB, STEP), (p, false), "cut from the front");
            assert!(extend(p, MIB, 3 * MIB), "the rest follows it");
            assert!(!extend(p, 3 * MIB, 9 * MIB), "too little is left");
            give(p, 3 * MIB);
            assert_eq!(take(8 * MIB, STEP), (p, false), "joined up again");
            give(p, 8 * MIB);

            // The next use of the cache after a while returns unused memory.
            let before = os::mapped_bytes();
            std::thread::sleep(std::time::Duration::from_millis(3 * MAX_AGE_MS));
            assert!(!extend(p, 8 * MIB, 9 * MIB));
            let (q, _) = take(STEP, 2 * 4 * MIB);
            assert!(os::mapped_bytes() < before);
            give(q, STEP);
        }
        clear();
    }
}
