//! The only code that talks to the operating system.

use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

static MAPPED: AtomicUsize = AtomicUsize::new(0);

pub fn mapped_bytes() -> usize {
    MAPPED.load(Relaxed)
}

fn mmap(hint: *mut u8, len: usize) -> *mut u8 {
    // SAFETY: a new private anonymous mapping. Without MAP_FIXED, `hint` can never
    // replace an existing one.
    let p = unsafe {
        libc::mmap(
            hint.cast(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return ptr::null_mut();
    }
    MAPPED.fetch_add(len, Relaxed);
    p.cast()
}

/// Maps `len` zeroed bytes aligned to `align`, or returns null. `len` and `align`
/// must be multiples of the page size, except that a smaller `align` is fine.
pub fn map(len: usize, align: usize) -> *mut u8 {
    let p = mmap(ptr::null_mut(), len);
    if p.is_null() || p.addr() & (align - 1) == 0 {
        return p;
    }
    // Misaligned: map enough extra to contain an aligned range, then trim the ends.
    // SAFETY: `p` was just mapped, and the trimmed ends lie inside the new mapping.
    unsafe {
        unmap(p, len);
        let Some(padded) = len.checked_add(align) else { return ptr::null_mut() };
        let p = mmap(ptr::null_mut(), padded);
        if p.is_null() {
            return p;
        }
        let before = p.addr().wrapping_neg() & (align - 1);
        let after = align - before;
        if before > 0 {
            unmap(p, before);
        }
        if after > 0 {
            unmap(p.add(before + len), after);
        }
        p.add(before)
    }
}

/// Grows a mapping from `old` to `new` bytes without copying it, or returns null and
/// leaves it as it was. It may move, and is then only aligned to a page.
///
/// # Safety
/// `p` must be a whole mapping of `old` bytes made by this module. If the result is
/// not null, `p` must no longer be used.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub unsafe fn grow(p: *mut u8, old: usize, new: usize) -> *mut u8 {
    // SAFETY: guaranteed by the caller. The kernel moves the pages themselves.
    let moved = unsafe { libc::mremap(p.cast(), old, new, libc::MREMAP_MAYMOVE) };
    if moved == libc::MAP_FAILED {
        return ptr::null_mut();
    }
    MAPPED.fetch_add(new - old, Relaxed);
    moved.cast()
}

/// Grows a mapping from `old` to `new` bytes without copying it, or returns null and
/// leaves it as it was. It never moves.
///
/// # Safety
/// `p` must be a whole mapping of `old` bytes made by this module.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub unsafe fn grow(p: *mut u8, old: usize, new: usize) -> *mut u8 {
    // Below this size, copying to a cached mapping is cheaper, because the pages of
    // a freshly grown one must first be faulted in.
    const GROW_IN_PLACE: usize = 32 * 1024 * 1024;
    if new < GROW_IN_PLACE {
        return ptr::null_mut();
    }
    // SAFETY: `p + old` is the end of the mapping, and a mapping the OS put anywhere
    // else is unused.
    unsafe {
        let end = p.add(old);
        let extra = mmap(end, new - old);
        if extra == end {
            return p;
        }
        if !extra.is_null() {
            unmap(extra, new - old);
        }
    }
    ptr::null_mut()
}

/// A clock in milliseconds that never goes back, and is cheap rather than precise.
pub fn now_ms() -> u64 {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC_COARSE;
    #[cfg(target_vendor = "apple")]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC_RAW_APPROX;
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `time` is valid for writes.
    unsafe { libc::clock_gettime(CLOCK, &mut time) };
    time.tv_sec as u64 * 1000 + time.tv_nsec as u64 / 1_000_000
}

/// # Safety
/// The page-aligned range must have been mapped by this module and be unused.
pub unsafe fn unmap(p: *mut u8, len: usize) {
    // SAFETY: guaranteed by the caller.
    if unsafe { libc::munmap(p.cast(), len) } == 0 {
        MAPPED.fetch_sub(len, Relaxed);
    }
}

/// Reports heap misuse and aborts. Panicking would allocate, and unwinding out of a
/// global allocator is undefined behaviour.
#[cold]
pub fn fatal(message: &str) -> ! {
    // SAFETY: writes a valid buffer to stderr, then ends the process.
    unsafe {
        libc::write(2, message.as_ptr().cast(), message.len());
        libc::abort()
    }
}
