//! `FastAlloc`, the thread-caching global allocator.
//!
//! Layers, from the bottom up: `os` maps memory, `cache` keeps some unused mappings
//! around, `segment` carves mappings into pages of equal blocks, and `heap` gives
//! each thread its own pages. `size` decides which block size serves a request.

mod cache;
mod heap;
mod lists;
mod lock;
mod os;
mod purge;
mod segment;
mod size;

use core::alloc::{GlobalAlloc, Layout};
use core::cell::Cell;
use core::ffi::c_void;
use core::ptr;

use heap::ThreadHeap;
use lock::SpinLock;
use segment::Segment;

/// A fast general-purpose allocator for multi-threaded programs.
///
/// ```
/// #[global_allocator]
/// static ALLOC: heapstash::FastAlloc = heapstash::FastAlloc;
///
/// let numbers: Vec<u64> = (0..1000).collect();
/// assert_eq!(numbers.len(), 1000);
/// ```
///
/// Allocating, and freeing on the thread that allocated, take no locks or atomic
/// operations in the common case. Freeing from another thread is lock-free, and the
/// freeing thread can reuse small blocks itself.
/// Requests over 256 KiB get their own memory mapping.
///
/// A thread keeps up to 1.5 MiB of small blocks it freed for other threads, until it
/// reuses them, exits or calls [`trim`](Self::trim). As with most allocators, a forked child of a multi-threaded process should
/// only call `exec`, because another thread might have held an internal lock.
#[derive(Clone, Copy, Debug, Default)]
pub struct FastAlloc;

impl FastAlloc {
    /// Address space currently mapped from the OS, including cached memory. Physical
    /// use is lower, because untouched pages have no memory behind them.
    pub fn mapped_bytes(&self) -> usize {
        os::mapped_bytes()
    }

    /// Returns the calling thread's unused memory, and the shared cache, to the OS.
    pub fn trim(&self) {
        let heap = HEAP.get();
        if !heap.is_null() {
            // SAFETY: the heap in thread-local storage belongs to this thread.
            unsafe { ThreadHeap::purge_all(heap) };
        }
        cache::clear();
    }

    /// Starts a thread that returns unused memory to the OS. Calling this again does
    /// nothing.
    ///
    /// Without it, threads do so now and then when they allocate, also for threads that
    /// sleep. That makes some allocations slower, and when *all* threads go quiet, the
    /// last unused memory stays. The cleaner looks 50 times a second while there is
    /// something to clean up, and once a second otherwise.
    ///
    /// ```
    /// heapstash::FastAlloc.clean_in_background()?;
    /// # Ok::<(), std::io::Error>(())
    /// ```
    pub fn clean_in_background(&self) -> std::io::Result<()> {
        purge::start_cleaner()
    }
}

std::thread_local! {
    /// This thread's heap, or null if it has none yet.
    static HEAP: Cell<*mut ThreadHeap> = const { Cell::new(ptr::null_mut()) };
}

/// The pthread key whose destructor retires a heap when its thread exits. Rust's own
/// thread-local destructors are avoided because registering one may allocate.
static EXIT_KEY: SpinLock<Option<libc::pthread_key_t>> = SpinLock::new(None);

extern "C" fn on_thread_exit(heap: *mut c_void) {
    // Later destructors may still allocate, and then acquire a heap again.
    HEAP.set(ptr::null_mut());
    // SAFETY: the key's value is always the exiting thread's own heap.
    unsafe { ThreadHeap::retire(heap.cast()) };
}

/// Gives this thread a heap on its first allocation. Null when out of memory.
#[cold]
#[inline(never)]
fn init_thread() -> *mut ThreadHeap {
    let key = EXIT_KEY.with(|key| {
        if key.is_none() {
            let mut new = 0;
            // SAFETY: `new` is valid for writes, and the destructor's type matches.
            if unsafe { libc::pthread_key_create(&mut new, Some(on_thread_exit)) } == 0 {
                *key = Some(new);
            }
        }
        *key
    });
    let Some(key) = key else {
        return ptr::null_mut();
    };

    // During thread exit `HEAP` may be reset before the key's destructor has run, in
    // which case the thread still has its heap.
    // SAFETY: the key is valid, and its value is only ever this thread's heap.
    let mut heap: *mut ThreadHeap = unsafe { libc::pthread_getspecific(key) }.cast();
    if heap.is_null() {
        heap = ThreadHeap::acquire();
        // SAFETY: the key is valid. If registering fails, the heap is given back.
        unsafe {
            if !heap.is_null() && libc::pthread_setspecific(key, heap.cast()) != 0 {
                ThreadHeap::retire(heap);
                return ptr::null_mut();
            }
        }
    }
    HEAP.set(heap);
    heap
}

/// Maps a large allocation. Also returns whether its memory is known to be zero.
#[cold]
fn alloc_large(layout: Layout) -> (*mut u8, bool) {
    match size::large_len(layout) {
        Some(len) => cache::take(len, layout.align()),
        None => (ptr::null_mut(), false),
    }
}

/// Frees a large allocation. Separate, because with less code in `dealloc` the compiler
/// builds it right into the places that use it.
///
/// # Safety
/// `ptr` must come from [`alloc_large`] with the same layout, and not be used again.
#[cold]
#[inline(never)]
unsafe fn dealloc_large(ptr: *mut u8, layout: Layout) {
    if let Some(len) = size::large_len(layout) {
        // SAFETY: guaranteed by the caller.
        unsafe { cache::give(ptr, len) };
    }
}

// SAFETY: blocks never overlap, and `size` picks one that satisfies the layout.
unsafe impl GlobalAlloc for FastAlloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let Some(class) = size::small_class(layout) else {
            return alloc_large(layout).0;
        };
        let mut heap = HEAP.get();
        if heap.is_null() {
            heap = init_thread();
            if heap.is_null() {
                return heap.cast();
            }
        }
        // SAFETY: the heap belongs to this thread.
        unsafe { ThreadHeap::alloc(heap, class) }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller guarantees that `ptr` came from `alloc` with `layout`,
        // so it is a block in a segment, or a mapping of the length computed here.
        unsafe {
            if !size::is_small(layout) {
                return dealloc_large(ptr, layout);
            }
            let segment = Segment::of(ptr);
            let owner = (*segment).heap;
            let heap = HEAP.get();
            if owner == heap {
                ThreadHeap::free_local(heap, segment, ptr);
            } else {
                ThreadHeap::free_remote(heap, segment, ptr, layout);
            }
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the memory returned is valid for `layout.size()` bytes.
        unsafe {
            let (p, zeroed) = if !size::is_small(layout) {
                alloc_large(layout)
            } else {
                (self.alloc(layout), false)
            };
            if !p.is_null() && !zeroed {
                p.write_bytes(0, layout.size());
            }
            p
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller guarantees `ptr` matches `layout`, and that `new_size`
        // is valid for the alignment.
        unsafe {
            let new_layout = Layout::from_size_align_unchecked(new_size, layout.align());
            match (size::small_class(layout), size::small_class(new_layout)) {
                // A block must always match the class of its layout, since that is
                // how `dealloc` finds the class. So only stay put within one class.
                (Some(old), Some(new)) if old == new => return ptr,
                (None, None) => {
                    let resized = resize_large(ptr, layout, new_layout);
                    if !resized.is_null() {
                        return resized;
                    }
                }
                (Some(_), None) if new_size > layout.size() => {
                    let Some(len) = size::large_len(new_layout) else { return ptr::null_mut() };
                    let (new, _) = cache::take_growing(len, layout.align());
                    if !new.is_null() {
                        ptr::copy_nonoverlapping(ptr, new, layout.size());
                        self.dealloc(ptr, layout);
                    }
                    return new;
                }
                _ => {}
            }
            let new = self.alloc(new_layout);
            if !new.is_null() {
                ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
                self.dealloc(ptr, layout);
            }
            new
        }
    }
}

/// Growing may move a mapping to an address aligned only to this, the smallest page
/// size of any supported system.
const MIN_PAGE: usize = 4096;

/// Above this size, a growing allocation is remapped rather than copied.
const MAX_COPY: usize = 4 * 1024 * 1024;

/// Tries to resize a large allocation without mapping new memory. Returns null,
/// leaving the allocation as it was, if that is not possible or not worthwhile.
///
/// # Safety
/// `ptr` must be a large allocation made with `old`. If the result is not null, it
/// replaces `ptr`.
unsafe fn resize_large(ptr: *mut u8, old: Layout, new: Layout) -> *mut u8 {
    let align = old.align();
    let (Some(old), Some(new)) = (size::large_len(old), size::large_len(new)) else {
        return ptr::null_mut();
    };
    // SAFETY: the mapping is `old` bytes long, and a shrunk tail is no longer used.
    unsafe {
        if new > old {
            if cache::extend(ptr, old, new) {
                return ptr;
            }
            // Copying to memory that is ready for use beats remapping, unless there is
            // a lot to copy: the kernel makes threads that change mappings wait.
            if new <= MAX_COPY {
                let moved = cache::take_growing_cached(new, align);
                if !moved.is_null() {
                    ptr::copy_nonoverlapping(ptr, moved, old);
                    cache::give(ptr, old);
                    return moved;
                }
            }
            return if align <= MIN_PAGE { os::grow(ptr, old, new) } else { ptr::null_mut() };
        }
        if new < old {
            cache::give(ptr.add(new), old - new);
        }
    }
    ptr
}
