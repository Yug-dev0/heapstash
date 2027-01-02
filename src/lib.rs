//! Free list allocators.
//!
//! * `FastAlloc`: a thread-caching global allocator for servers and other heavy,
//!   multi-threaded programs (Unix, `std` feature, on by default).
//! * `TrackedAlloc`: the same, with reports on what uses the memory, and memory limits
//!   for parts of a program.
//! * [`Heap`]: a fixed-size global allocator for `no_std` programs.
//! * [`FreeList`]: the allocator core inside `Heap`: first-fit, address-ordered,
//!   with splitting and coalescing.
#![no_std]

#[cfg(all(unix, feature = "std"))]
extern crate std;

#[cfg(all(unix, feature = "std"))]
mod fast;
mod heap;
#[cfg(all(unix, feature = "std"))]
mod track;

#[cfg(all(unix, feature = "std"))]
pub use fast::FastAlloc;
pub use heap::Heap;
#[cfg(all(unix, feature = "std"))]
pub use track::{Group, GroupUse, OverLimit, Place, Report, TrackedAlloc, Watch};

use core::alloc::Layout;
use core::ptr::{self, NonNull};

/// Compiles and runs the README's examples as tests.
#[cfg(all(doctest, unix, feature = "std"))]
#[doc = include_str!("../README.md")]
struct Readme;

/// Written *inside* each free block, so tracking free memory costs no extra memory.
#[repr(C)]
struct Node {
    size: usize,
    next: *mut Node,
}

/// Every block's address and size is a multiple of this. Any leftover piece is
/// therefore either empty or big enough to hold a `Node`.
pub const GRANULE: usize = size_of::<Node>();

const _: () = assert!(GRANULE.is_power_of_two() && GRANULE >= align_of::<Node>());

/// The allocator core. Single-threaded; see [`Heap`] for a thread-safe wrapper.
pub struct FreeList {
    /// Lowest-addressed free block, or null when memory is exhausted.
    head: *mut Node,
}

// SAFETY: a `FreeList` exclusively owns the free memory its pointers refer to.
unsafe impl Send for FreeList {}

impl FreeList {
    /// An allocator with no memory. Call [`init`](Self::init) to give it some.
    pub const fn empty() -> Self {
        Self { head: ptr::null_mut() }
    }

    /// Hands the allocator its memory, as one big free block.
    ///
    /// # Safety
    /// `start..start + size` must be valid for reads and writes, unused by anything
    /// else for as long as the allocator or its allocations are in use, and this
    /// must be called at most once.
    pub unsafe fn init(&mut self, start: *mut u8, size: usize) {
        let gap = padding(start, GRANULE);
        let usable = size.saturating_sub(gap) & !(GRANULE - 1);
        if usable > 0 {
            // SAFETY: the aligned block lies inside the caller's region.
            self.head = unsafe { write_node(start.add(gap), usable, ptr::null_mut()) };
        }
    }

    /// Returns memory for `layout`, or `None` if no free block is big enough.
    pub fn alloc(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        let size = block_size(layout)?;
        let align = layout.align().max(GRANULE);

        // `link` is the pointer that points at the current node: first `head`, then
        // each node's `next`. Writing through it unlinks or replaces that node.
        let mut link: *mut *mut Node = &mut self.head;

        // SAFETY: every node in the list is a valid free block that we own.
        unsafe {
            while !(*link).is_null() {
                let node = *link;
                let block = node.cast::<u8>();
                let gap = padding(block, align);

                if let Some(used) = gap.checked_add(size)
                    && used <= (*node).size
                {
                    // Split:  [ gap (free) | allocation | rest (free) ]
                    let rest = (*node).size - used;
                    let mut after = (*node).next;
                    if rest > 0 {
                        after = write_node(block.add(used), rest, after);
                    }
                    if gap > 0 {
                        (*node).size = gap;
                        (*node).next = after;
                    } else {
                        *link = after;
                    }
                    return NonNull::new(block.add(gap));
                }
                link = &raw mut (*node).next;
            }
        }
        None
    }

    /// Returns a block to the free list, merging it with any free neighbours.
    ///
    /// # Safety
    /// `ptr` must have come from [`alloc`](Self::alloc) on this allocator with the
    /// same `layout`, and must not have been freed already.
    pub unsafe fn dealloc(&mut self, ptr: NonNull<u8>, layout: Layout) {
        let block = ptr.as_ptr();
        let Some(size) = block_size(layout) else { return };

        // SAFETY: list nodes are valid, and the caller gives `block` back to us.
        unsafe {
            // Find the free blocks on either side of this one.
            let mut prev: *mut Node = ptr::null_mut();
            let mut next = self.head;
            while !next.is_null() && next.addr() < block.addr() {
                prev = next;
                next = (*next).next;
            }

            debug_assert!(
                next.is_null() || block.addr() + size <= next.addr(),
                "double free or wrong layout"
            );
            debug_assert!(
                prev.is_null() || prev.addr() + (*prev).size <= block.addr(),
                "double free or wrong layout"
            );

            let node = write_node(block, size, next);
            if prev.is_null() {
                self.head = node;
            } else {
                (*prev).next = node;
            }

            // Next first: `prev` then absorbs the already merged block.
            merge_with_next(node);
            if !prev.is_null() {
                merge_with_next(prev);
            }
        }
    }

    /// The `(address, size)` of each free block, in address order.
    pub fn free_blocks(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        let mut node = self.head;
        core::iter::from_fn(move || {
            // SAFETY: nodes are valid, and `&self` stops the list from changing.
            let current = unsafe { node.as_ref()? };
            let block = (node.addr(), current.size);
            node = current.next;
            Some(block)
        })
    }
}

/// The real size used for a request: at least one granule, rounded up to a multiple.
fn block_size(layout: Layout) -> Option<usize> {
    layout.size().max(1).checked_next_multiple_of(GRANULE)
}

/// Bytes to skip from `ptr` to reach a multiple of `align` (a power of two).
fn padding(ptr: *mut u8, align: usize) -> usize {
    ptr.addr().wrapping_neg() & (align - 1)
}

/// # Safety
/// `at` must be granule-aligned and start `size >= GRANULE` bytes of free memory.
unsafe fn write_node(at: *mut u8, size: usize, next: *mut Node) -> *mut Node {
    let node = at.cast::<Node>();
    // SAFETY: guaranteed by the caller.
    unsafe { node.write(Node { size, next }) };
    node
}

/// Joins `node` with the following free block if they touch in memory.
///
/// # Safety
/// `node` must be a valid node in the list.
unsafe fn merge_with_next(node: *mut Node) {
    // SAFETY: `node` is valid, and so is its `next` when non-null.
    unsafe {
        let next = (*node).next;
        if !next.is_null() && node.addr() + (*node).size == next.addr() {
            (*node).size += (*next).size;
            (*node).next = (*next).next;
        }
    }
}
