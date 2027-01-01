//! Per-thread heaps.
//!
//! Only a heap's own thread touches its pages, so the common paths need no atomics.
//! Other threads return its blocks through the heap's `remote` stack, the single
//! shared field, and the owner collects that stack when it next runs low.
//!
//! A thread that frees another heap's small block first keeps it in a stash, from
//! which it serves its own allocations. The block is in this CPU's cache, whereas
//! sending it home costs an atomic operation here and a cache miss there. Only when
//! a stash fills up are its blocks sent back.
//!
//! Heaps are never destroyed. When a thread exits, its heap is retired, and a later
//! thread adopts it with everything in it. Ownership of pages thus never moves.

use core::alloc::Layout;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use super::lock::SpinLock;
use super::os;
use super::purge::{count_heap, many_threads};
use super::segment::{Block, KINDS, MAX_IN_SMALL_PAGE, Page, Segment, kind_of};
use super::size::{CLASSES, block_size, class_for, small_class};

/// Pages of one size class that may have free blocks, tried from the head.
#[derive(Clone, Copy)]
pub struct Bin {
    pub head: *mut Page,
    tail: *mut Page,
}

/// Blocks freed by other threads. On its own cache lines, so that their writes do
/// not slow down the owner.
#[repr(align(128))]
struct Remote(AtomicPtr<Block>);

/// Larger blocks go straight back to their owner.
const MAX_STASHED_SIZE: usize = 1024;
const STASHES: usize = class_for(MAX_STASHED_SIZE) + 1;

/// How many blocks of a class to stash. A thread can hold back at most 64 KiB per
/// class from the owners, 1.5 MiB in all. A quarter of this measured twice as slow
/// when threads trade buffers, and more gained nothing.
fn stash_limit(class: usize) -> u32 {
    (64 * 1024 / block_size(class)).min(256) as u32
}

/// How many pages to choose from when the current one has no free blocks left. Pages
/// of small blocks hold little memory each, so for those the search is not worth it.
fn candidates(class: usize) -> usize {
    if block_size(class) >= 1024 { 4 } else { 1 }
}

#[repr(C)]
pub struct ThreadHeap {
    pub bins: [Bin; CLASSES],
    /// Segments with unused pages, by kind.
    pub segments: [*mut Segment; KINDS],
    pub next_retired: *mut ThreadHeap,
    /// When empty pages were last purged.
    pub last_purge: u64,
    /// Whether the heap has had a segment. The first one is always sparse.
    started: bool,
    /// Other heaps' blocks, by class. Each stash is a `Page` with no memory of its
    /// own, so that once in a bin it can be allocated from like any other page. Its
    /// `used` counts the room left, which allocating a block does increase.
    stashes: [Page; STASHES],
    remote: Remote,
}

const HEAP_MAPPING: usize = 64 * 1024;
const _: () = assert!(size_of::<ThreadHeap>() <= HEAP_MAPPING);

pub struct Retired(pub *mut ThreadHeap);
// SAFETY: retired heaps belong to whoever pops them.
unsafe impl Send for Retired {}
pub static RETIRED: SpinLock<Retired> = SpinLock::new(Retired(ptr::null_mut()));

/// Classes from here on use medium pages. An empty one is only kept until the next
/// [`tick`](ThreadHeap::tick), since one per class adds up to a lot of memory.
pub const FIRST_MEDIUM: u32 = class_for(MAX_IN_SMALL_PAGE) as u32 + 1;

/// Checks for misuse in debug builds and with the `hardened` feature.
const CHECKED: bool = cfg!(any(debug_assertions, feature = "hardened"));

/// SAFETY, for every `unsafe fn` here: `this` must be a valid heap, and except in
/// [`push_remote`](Self::push_remote) it must belong to the calling thread. Raw
/// pointers are used throughout because other threads access `remote` meanwhile.
impl ThreadHeap {
    /// Adopts a retired heap or creates a new one. Null when out of memory.
    pub fn acquire() -> *mut ThreadHeap {
        let adopted = RETIRED.with(|retired| {
            let heap = retired.0;
            if !heap.is_null() {
                // SAFETY: heaps on the retired list are valid and unowned.
                retired.0 = unsafe { (*heap).next_retired };
            }
            heap
        });
        if !adopted.is_null() {
            return adopted;
        }
        // Fresh mappings are zeroed, which is an empty heap except for the stashes.
        let heap: *mut ThreadHeap = os::map(HEAP_MAPPING, align_of::<ThreadHeap>()).cast();
        if !heap.is_null() {
            count_heap();
            for class in 0..STASHES {
                // SAFETY: the new heap is ours, and large enough.
                unsafe {
                    let stash = &raw mut (*heap).stashes[class];
                    (*stash).class = class as u32;
                    (*stash).used = stash_limit(class);
                }
            }
        }
        heap
    }

    /// Gives up ownership, after returning whatever memory is unused.
    pub unsafe fn retire(this: *mut ThreadHeap) {
        unsafe {
            Self::collect(this);
            RETIRED.with(|retired| {
                (*this).next_retired = retired.0;
                retired.0 = this;
            });
        }
    }

    #[inline(always)]
    pub unsafe fn alloc(this: *mut ThreadHeap, class: usize) -> *mut u8 {
        unsafe {
            let page = (&raw const (*this).bins).cast::<Bin>().add(class).read().head;
            if !page.is_null() && !(*page).free.is_null() {
                return Self::pop(page);
            }
            Self::alloc_slow(this, class)
        }
    }

    /// Takes the first block of a non-empty free list.
    #[inline(always)]
    unsafe fn pop(page: *mut Page) -> *mut u8 {
        unsafe {
            let block = (*page).free;
            (*page).free = (*block).next;
            (*page).used += 1;
            block.cast()
        }
    }

    #[cold]
    #[inline(never)]
    unsafe fn alloc_slow(this: *mut ThreadHeap, class: usize) -> *mut u8 {
        unsafe {
            if class < STASHES {
                let stash = &raw mut (*this).stashes[class];
                if !(*stash).queued && !(*stash).free.is_null() {
                    Self::enqueue_first(this, stash);
                    return Self::pop(stash);
                }
            }
            Self::collect_remote(this);
            let mut page = Self::fullest_page(this, class);
            if page.is_null() {
                Self::tick(this);
                page = Self::new_page(this, class);
                if page.is_null() {
                    return ptr::null_mut();
                }
                Self::enqueue_first(this, page);
            }
            if (*page).free.is_null() {
                Page::extend(page);
            }
            Self::pop(page)
        }
    }

    /// Picks the page to allocate from next, and puts it first in its bin. Null if all
    /// pages are full. Using the fullest of a few pages gives the others time to become
    /// empty, so that their memory can serve other sizes.
    unsafe fn fullest_page(this: *mut ThreadHeap, class: usize) -> *mut Page {
        unsafe {
            let mut best: *mut Page = ptr::null_mut();
            let mut page = (*this).bins[class].head;
            let mut left = candidates(class);
            while !page.is_null() && left > 0 {
                let next = (*page).next;
                if !(*page).free.is_null() || Page::can_extend(page) {
                    // Blocks that were used before come first: their memory is in use.
                    let rank = |p: *mut Page| (!(*p).free.is_null(), (*p).used);
                    if best.is_null() || rank(page) > rank(best) {
                        best = page;
                    }
                    left -= 1;
                } else {
                    // Full. The next block freed in it puts it back in the bin.
                    Self::dequeue(this, page);
                }
                page = next;
            }
            if !best.is_null() && (*this).bins[class].head != best {
                Self::dequeue(this, best);
                Self::enqueue_first(this, best);
            }
            best
        }
    }

    /// Frees a block belonging to this heap.
    #[inline(always)]
    pub unsafe fn free_local(this: *mut ThreadHeap, segment: *mut Segment, block: *mut u8) {
        unsafe {
            let page = Segment::page_of(segment, block);
            if CHECKED {
                check_block(page, block);
            }
            let block = block.cast::<Block>();
            (*block).next = (*page).free;
            (*page).free = block;
            (*page).used -= 1;
            // Nested because testing everything up front measured 50% slower.
            if (*page).used == 0 || !(*page).queued {
                // A bin's only page is kept when empty, as it is likely to be needed again
                // right away. (Links mean nothing on unqueued pages.) Medium ones tick.
                let alone = (*page).next.is_null() && (*page).prev.is_null();
                if !(*page).queued || !alone || (*page).class >= FIRST_MEDIUM {
                    Self::free_slow(this, page);
                }
            }
        }
    }

    /// Handles a page that just became empty, or just stopped being full.
    #[inline(never)]
    unsafe fn free_slow(this: *mut ThreadHeap, page: *mut Page) {
        unsafe {
            if !(*page).queued {
                Self::enqueue(this, page);
            }
            let bin = (*this).bins[(*page).class as usize];
            if (*page).used == 0 {
                if bin.head != bin.tail {
                    Self::release_page(this, page);
                }
                Self::tick(this);
            }
        }
    }

    /// Frees a block belonging to another heap. `this` may be null, if the calling
    /// thread has no heap. This avoids reading the block's page, because the owner
    /// keeps writing to it, making every read a cache miss.
    pub unsafe fn free_remote(
        this: *mut ThreadHeap,
        segment: *mut Segment,
        block: *mut u8,
        layout: Layout,
    ) {
        unsafe {
            if CHECKED && !Page::has_block_at(Segment::page_of(segment, block), block) {
                os::fatal("heapstash: freed an invalid pointer\n");
            }
            let block = block.cast::<Block>();
            let class = small_class(layout).unwrap_or(CLASSES);
            if this.is_null() || class >= STASHES {
                return Self::push_remote((*segment).heap, block, block);
            }
            let stash = &raw mut (*this).stashes[class];
            if CHECKED && (*stash).free == block {
                os::fatal("heapstash: double free\n");
            }
            (*block).next = (*stash).free;
            (*stash).free = block;
            (*stash).used -= 1;
            if (*stash).used == 0 {
                Self::empty_stash(stash);
            }
        }
    }

    /// Sends a stash's blocks back to their owners.
    #[inline(never)]
    unsafe fn empty_stash(stash: *mut Page) {
        unsafe {
            let mut first = (*stash).free;
            (*stash).free = ptr::null_mut();
            (*stash).used = stash_limit((*stash).class as usize);
            while !first.is_null() {
                // Neighbours with the same owner travel together.
                let owner = (*Segment::of(first.cast())).heap;
                let mut last = first;
                let mut next = (*last).next;
                while !next.is_null() && (*Segment::of(next.cast())).heap == owner {
                    last = next;
                    next = (*last).next;
                }
                Self::push_remote(owner, first, last);
                first = next;
            }
        }
    }

    /// Pushes a chain of blocks on their owner's stack. Callable from any thread.
    unsafe fn push_remote(this: *mut ThreadHeap, first: *mut Block, last: *mut Block) {
        unsafe {
            let remote = &(*this).remote.0;
            let mut head = remote.load(Ordering::Relaxed);
            loop {
                (*last).next = head;
                // Release publishes this thread's last writes to the blocks. There is
                // no ABA problem, since the owner only ever takes the whole stack.
                match remote.compare_exchange_weak(
                    head,
                    first,
                    Ordering::Release,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => return,
                    Err(current) => head = current,
                }
            }
        }
    }

    unsafe fn collect_remote(this: *mut ThreadHeap) {
        unsafe {
            let remote = &(*this).remote.0;
            if remote.load(Ordering::Relaxed).is_null() {
                return;
            }
            let mut block = remote.swap(ptr::null_mut(), Ordering::Acquire);
            while !block.is_null() {
                let next = (*block).next;
                Self::free_local(this, Segment::of(block.cast()), block.cast());
                block = next;
            }
        }
    }

    /// Releases every empty page and segment.
    pub unsafe fn collect(this: *mut ThreadHeap) {
        unsafe {
            for class in 0..STASHES {
                Self::empty_stash(&raw mut (*this).stashes[class]);
            }
            Self::collect_remote(this);
            for class in 0..CLASSES {
                let mut page = (*this).bins[class].head;
                while !page.is_null() {
                    let next = (*page).next;
                    if (*page).used == 0 {
                        Self::release_page(this, page);
                    }
                    page = next;
                }
            }
            for kind in 0..KINDS {
                let mut segment = (*this).segments[kind];
                while !segment.is_null() {
                    let next = (*segment).next;
                    if Segment::is_empty(segment) {
                        Self::unlink(this, segment, kind);
                        Segment::destroy(segment);
                    }
                    segment = next;
                }
            }
        }
    }

    unsafe fn new_page(this: *mut ThreadHeap, class: usize) -> *mut Page {
        unsafe {
            let kind = kind_of(class);
            let mut segment = (*this).segments[kind];
            if segment.is_null() {
                let sparse = os::HUGE_PAGES && (many_threads() || !(*this).started);
                (*this).started = true;
                segment = Segment::create(this, kind, sparse);
                if segment.is_null() {
                    return ptr::null_mut();
                }
                Self::link(this, segment, kind);
            }
            let page = Segment::take_page(segment, class);
            if (*segment).unused == 0 {
                Self::unlink(this, segment, kind);
            }
            page
        }
    }

    pub unsafe fn release_page(this: *mut ThreadHeap, page: *mut Page) {
        unsafe {
            Self::dequeue(this, page);
            let segment = Segment::of(page.cast());
            let kind = kind_of((*page).class as usize);
            if (*segment).unused == 0 {
                Self::link(this, segment, kind);
            }
            Segment::return_page(segment, page);
            // Keep the last segment, for the same reason as a bin's last page.
            let alone = (*segment).next.is_null() && (*segment).prev.is_null();
            if Segment::is_empty(segment) && !alone {
                Self::unlink(this, segment, kind);
                Segment::destroy(segment);
            }
        }
    }

    /// Adds a page at the end of its bin, so nearly full pages have time to collect
    /// more free blocks before they are used again.
    unsafe fn enqueue(this: *mut ThreadHeap, page: *mut Page) {
        unsafe {
            let bin = &mut (*this).bins[(*page).class as usize];
            (*page).next = ptr::null_mut();
            (*page).prev = bin.tail;
            if bin.tail.is_null() {
                bin.head = page;
            } else {
                (*bin.tail).next = page;
            }
            bin.tail = page;
            (*page).queued = true;
        }
    }

    /// Adds a page at the front of its bin, to be allocated from next.
    unsafe fn enqueue_first(this: *mut ThreadHeap, page: *mut Page) {
        unsafe {
            let bin = &mut (*this).bins[(*page).class as usize];
            (*page).next = bin.head;
            (*page).prev = ptr::null_mut();
            if bin.head.is_null() {
                bin.tail = page;
            } else {
                (*bin.head).prev = page;
            }
            bin.head = page;
            (*page).queued = true;
        }
    }

    unsafe fn dequeue(this: *mut ThreadHeap, page: *mut Page) {
        unsafe {
            let bin = &mut (*this).bins[(*page).class as usize];
            let (prev, next) = ((*page).prev, (*page).next);
            if prev.is_null() {
                bin.head = next;
            } else {
                (*prev).next = next;
            }
            if next.is_null() {
                bin.tail = prev;
            } else {
                (*next).prev = prev;
            }
            (*page).queued = false;
        }
    }

    unsafe fn link(this: *mut ThreadHeap, segment: *mut Segment, kind: usize) {
        unsafe {
            let head = (*this).segments[kind];
            (*segment).prev = ptr::null_mut();
            (*segment).next = head;
            if !head.is_null() {
                (*head).prev = segment;
            }
            (*this).segments[kind] = segment;
        }
    }

    unsafe fn unlink(this: *mut ThreadHeap, segment: *mut Segment, kind: usize) {
        unsafe {
            let (prev, next) = ((*segment).prev, (*segment).next);
            if prev.is_null() {
                (*this).segments[kind] = next;
            } else {
                (*prev).next = next;
            }
            if !next.is_null() {
                (*next).prev = prev;
            }
        }
    }
}

/// Aborts on frees that are certainly wrong.
unsafe fn check_block(page: *mut Page, block: *mut u8) {
    unsafe {
        if !Page::has_block_at(page, block) {
            os::fatal("heapstash: freed an invalid pointer\n");
        }
        if (*page).used == 0 || (*page).free.cast() == block {
            os::fatal("heapstash: double free\n");
        }
    }
}
