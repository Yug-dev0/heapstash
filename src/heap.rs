//! A thread-safe, fixed-size heap usable as Rust's `#[global_allocator]`.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::FreeList;

#[repr(C, align(16))]
struct Arena<const N: usize>([u8; N]);

struct State {
    list: FreeList,
    ready: bool,
}

/// `N` bytes of memory managed by a [`FreeList`] behind a spin lock.
///
/// It must live in a `static`: moving it would invalidate its allocations.
pub struct Heap<const N: usize> {
    locked: AtomicBool,
    state: UnsafeCell<State>,
    arena: UnsafeCell<Arena<N>>,
}

// SAFETY: `state` is only touched while `locked` is held, and each part of the
// arena belongs either to the free list or to exactly one allocation.
unsafe impl<const N: usize> Sync for Heap<N> {}

impl<const N: usize> Heap<N> {
    #[allow(clippy::new_without_default)] // meant for `static`s, which need `const`
    pub const fn new() -> Self {
        Self {
            locked: AtomicBool::new(false),
            state: UnsafeCell::new(State { list: FreeList::empty(), ready: false }),
            arena: UnsafeCell::new(Arena([0; N])),
        }
    }

    fn with_list<R>(&self, f: impl FnOnce(&mut FreeList) -> R) -> R {
        // A std `Mutex` could itself allocate, so spin on an atomic flag instead.
        while self.locked.swap(true, Ordering::Acquire) {
            spin_loop();
        }
        // SAFETY: we hold the lock, so this is the only reference to the state.
        let state = unsafe { &mut *self.state.get() };
        if !state.ready {
            // SAFETY: `ready` makes this run once, before any allocation exists.
            unsafe { state.list.init(self.arena.get().cast(), N) };
            state.ready = true;
        }
        let result = f(&mut state.list);
        self.locked.store(false, Ordering::Release);
        result
    }
}

// SAFETY: `FreeList` returns non-overlapping blocks that satisfy the layout.
unsafe impl<const N: usize> GlobalAlloc for Heap<N> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.with_list(|list| list.alloc(layout))
            .map_or(ptr::null_mut(), NonNull::as_ptr)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if let Some(ptr) = NonNull::new(ptr) {
            // SAFETY: the caller upholds the same contract.
            self.with_list(|list| unsafe { list.dealloc(ptr, layout) });
        }
    }
}
