//! Segments and pages, the containers that blocks are carved from.
//!
//! A segment is 4 MiB, aligned to 4 MiB, so masking any block's address finds its
//! segment. It is divided into equal pages, and each page holds blocks of one size
//! class with its own free list. All bookkeeping sits at the start of the segment.

use core::ptr;

use super::cache;
use super::heap::ThreadHeap;
use super::os;
use super::purge::many_threads;
use super::size::{MAX_SMALL, block_size};

pub const SEGMENT: usize = 4 * 1024 * 1024;

const SMALL_SHIFT: u32 = 15;
const MAX_PAGES: usize = SEGMENT >> SMALL_SHIFT;
pub const MAX_IN_SMALL_PAGE: usize = 4 * 1024;

/// The kinds of page: the largest block in each, and the page size as a power of two.
/// Every segment has pages of one kind. Smaller pages become empty sooner, and larger
/// ones are set up less often.
const PAGES: [(usize, u32); KINDS] =
    [(MAX_IN_SMALL_PAGE, SMALL_SHIFT), (32 * 1024, 17), (MAX_SMALL, 19)];
pub const KINDS: usize = 3;

/// How much of a page to add to its free list at a time. Doing it gradually avoids
/// touching memory that is never used.
const EXTEND_BYTES: usize = 8 * 1024;

/// The most memory to return to the system at a time.
const PURGE_BYTES: usize = 512 * 1024;

/// A free block. Its first word links to the next one.
pub struct Block {
    pub next: *mut Block,
}

#[repr(C, align(64))]
pub struct Page {
    pub free: *mut Block,
    /// Blocks handed out, including any on their way back from other threads.
    pub used: u32,
    /// Blocks that have ever been on the free list.
    capacity: u32,
    /// Blocks that fit in the page.
    reserved: u32,
    block_size: u32,
    pub start: *mut u8,
    pub next: *mut Page,
    pub prev: *mut Page,
    pub class: u32,
    /// Whether the page is in its heap's bin. Full pages are taken out.
    pub queued: bool,
}

#[repr(C)]
pub struct Segment {
    /// The owner. It never changes while the segment holds live blocks.
    pub heap: *mut ThreadHeap,
    pub next: *mut Segment,
    pub prev: *mut Segment,
    /// One bit per unused page.
    pub unused: u128,
    /// The unused pages that may still have memory behind them.
    dirty: u128,
    /// The dirty pages that already were when pages to purge were last chosen.
    stale: u128,
    /// The dirty pages that were chosen to be purged.
    due: u128,
    /// The unused pages whose memory went back to the system.
    purged: u128,
    page_shift: u32,
    /// Whether huge pages are turned off.
    sparse: bool,
    pages: [Page; MAX_PAGES],
}

/// Which kind of page holds blocks of `class`.
pub fn kind_of(class: usize) -> usize {
    PAGES.iter().take_while(|(max_block, _)| block_size(class) > *max_block).count()
}

impl Segment {
    /// The segment containing `block`.
    #[inline(always)]
    pub fn of(block: *mut u8) -> *mut Segment {
        block.map_addr(|a| a & !(SEGMENT - 1)).cast()
    }

    /// Null when out of memory. A `sparse` segment gets no huge pages, because it is
    /// likely to stay partly empty.
    pub fn create(heap: *mut ThreadHeap, kind: usize, sparse: bool) -> *mut Segment {
        let (segment, fresh) = cache::take(SEGMENT, SEGMENT);
        let segment: *mut Segment = segment.cast();
        if !segment.is_null() {
            let page_shift = PAGES[kind].1;
            // SAFETY: we own the mapping. `pages` stays uninitialised until used.
            unsafe {
                if sparse {
                    // Before the first write, which could already get a huge page.
                    os::no_huge_pages(segment.cast(), SEGMENT);
                }
                (*segment).sparse = sparse;
                (*segment).heap = heap;
                (*segment).next = ptr::null_mut();
                (*segment).prev = ptr::null_mut();
                (*segment).page_shift = page_shift;
                (*segment).unused = Self::all_pages(page_shift);
                (*segment).dirty = if fresh { 0 } else { Self::all_pages(page_shift) };
                (*segment).stale = 0;
                (*segment).due = 0;
                (*segment).purged = 0;
            }
        }
        segment
    }

    fn all_pages(page_shift: u32) -> u128 {
        u128::MAX >> (128 - (SEGMENT >> page_shift))
    }

    /// # Safety
    /// `this` must be a valid segment owned by the caller.
    pub unsafe fn is_empty(this: *mut Segment) -> bool {
        // SAFETY: guaranteed by the caller.
        unsafe { (*this).unused == Self::all_pages((*this).page_shift) }
    }

    /// The bookkeeping for the page containing `block`.
    ///
    /// # Safety
    /// `block` must point into a page in use of the valid segment `this`.
    #[inline(always)]
    pub unsafe fn page_of(this: *mut Segment, block: *mut u8) -> *mut Page {
        // SAFETY: a masked offset is below SEGMENT, so the index is in bounds.
        unsafe {
            let index = (block.addr() & (SEGMENT - 1)) >> (*this).page_shift;
            (&raw mut (*this).pages).cast::<Page>().add(index)
        }
    }

    /// Sets up an unused page for `class`.
    ///
    /// # Safety
    /// The caller must own `this`, which must have an unused page.
    pub unsafe fn take_page(this: *mut Segment, class: usize) -> *mut Page {
        // SAFETY: guaranteed by the caller. `start` stays within the segment.
        unsafe {
            // Pages that still have their memory are ready for use.
            let ready = (*this).unused & (*this).dirty;
            let choice = if ready != 0 { ready } else { (*this).unused };
            let index = choice.trailing_zeros() as usize;
            let bit = 1 << index;
            if (*this).purged & bit != 0 {
                Self::each_run(this, bit, |p, len| os::reuse(p, len));
            }
            (*this).unused &= !bit;
            (*this).dirty &= !bit;
            (*this).stale &= !bit;
            (*this).due &= !bit;
            (*this).purged &= !bit;

            let size = block_size(class);
            let page_size = 1usize << (*this).page_shift;
            // Page 0 shares its space with the bookkeeping. Starting at a multiple
            // of the block size's lowest set bit keeps every block aligned to it.
            let natural_align = 1usize << size.trailing_zeros();
            let skip =
                if index == 0 { size_of::<Segment>().next_multiple_of(natural_align) } else { 0 };

            let page = (&raw mut (*this).pages).cast::<Page>().add(index);
            page.write(Page {
                free: ptr::null_mut(),
                used: 0,
                capacity: 0,
                reserved: ((page_size - skip) / size) as u32,
                block_size: size as u32,
                start: this.cast::<u8>().add(index * page_size + skip),
                next: ptr::null_mut(),
                prev: ptr::null_mut(),
                class: class as u32,
                queued: false,
            });
            page
        }
    }

    /// # Safety
    /// The caller must own `page`, and it must have no blocks in use.
    pub unsafe fn return_page(this: *mut Segment, page: *mut Page) {
        // SAFETY: guaranteed by the caller.
        unsafe {
            let first = (&raw mut (*this).pages).cast::<Page>();
            let bit = 1 << page.offset_from(first);
            (*this).unused |= bit;
            (*this).dirty |= bit;
        }
    }

    /// Decides that the pages which were unused at the last call and still are should be
    /// purged. Calling this twice chooses every unused page.
    ///
    /// # Safety
    /// The caller must own `this`, or hold the lock of the heap that does.
    pub unsafe fn choose_pages_to_purge(this: *mut Segment) {
        // SAFETY: guaranteed by the caller.
        unsafe {
            (*this).due |= (*this).stale;
            (*this).stale = (*this).dirty & !(*this).due;
        }
    }

    /// Returns the memory of a few chosen pages to the system. False if none are left.
    /// Returning all at once would make a thread wait for too long. This never touches
    /// pages in use, so it is fine while the owner allocates from them.
    ///
    /// # Safety
    /// The caller must own `this`, or hold the lock of the heap that does.
    pub unsafe fn purge_some(this: *mut Segment) -> bool {
        // SAFETY: guaranteed by the caller. Chosen pages are unused.
        unsafe {
            if (*this).due == 0 {
                return false;
            }
            if os::HUGE_PAGES && !(*this).sparse {
                // Or Linux would fill the purged pages again.
                os::no_huge_pages(this.cast(), SEGMENT);
                (*this).sparse = true;
            }
            let first = (*this).due.trailing_zeros();
            let limit = (PURGE_BYTES >> (*this).page_shift) as u32;
            let count = ((*this).due >> first).trailing_ones().min(limit);
            let pages = (u128::MAX >> (128 - count)) << first;
            Self::each_run(this, pages, |p, len| os::purge(p, len));
            (*this).purged |= pages;
            (*this).dirty &= !pages;
            (*this).due &= !pages;
            true
        }
    }

    /// Gives back a segment without blocks in use.
    ///
    /// # Safety
    /// The caller must own `this`, and not use it afterwards.
    pub unsafe fn destroy(this: *mut Segment) {
        // SAFETY: guaranteed by the caller.
        unsafe {
            Self::each_run(this, (*this).purged, |p, len| os::reuse(p, len));
            if (*this).sparse && !many_threads() {
                // The next user of this memory should get huge pages.
                os::unmap(this.cast(), SEGMENT);
            } else {
                cache::give(this.cast(), SEGMENT);
            }
        }
    }

    /// Calls `f` with the address and length of each run of neighbouring `pages`,
    /// leaving out the bookkeeping.
    unsafe fn each_run(this: *mut Segment, mut pages: u128, f: impl Fn(*mut u8, usize)) {
        while pages != 0 {
            // SAFETY: the pages are inside the segment.
            unsafe {
                let first = pages.trailing_zeros();
                let count = (pages >> first).trailing_ones();
                pages &= !((u128::MAX >> (128 - count)) << first);
                let shift = (*this).page_shift;
                let start = ((first as usize) << shift).max(size_of::<Segment>());
                let end = ((first + count) as usize) << shift;
                f(this.cast::<u8>().add(start), end - start);
            }
        }
    }
}

impl Page {
    /// Whether the page has blocks that were never on the free list.
    ///
    /// # Safety
    /// `this` must be a page in use, owned by the caller.
    pub unsafe fn can_extend(this: *mut Page) -> bool {
        // SAFETY: guaranteed by the caller.
        unsafe { (*this).capacity < (*this).reserved }
    }

    /// Puts more never-used blocks on the empty free list. False if none are left.
    ///
    /// # Safety
    /// The caller must own `this`, and its free list must be empty.
    pub unsafe fn extend(this: *mut Page) -> bool {
        // SAFETY: indices stay below `reserved`, so all blocks are inside the page.
        unsafe {
            let size = (*this).block_size as usize;
            let left = (*this).reserved - (*this).capacity;
            if left == 0 {
                return false;
            }
            let count = left.min((EXTEND_BYTES / size).max(1) as u32) as usize;
            let first = (*this).start.add((*this).capacity as usize * size);
            for i in 0..count {
                let next = if i + 1 < count { first.add((i + 1) * size) } else { ptr::null_mut() };
                first.add(i * size).cast::<Block>().write(Block { next: next.cast() });
            }
            (*this).free = first.cast();
            (*this).capacity += count as u32;
            true
        }
    }

    /// Whether `block` is the start of a block in this page.
    ///
    /// # Safety
    /// `this` must be a page in use.
    pub unsafe fn has_block_at(this: *mut Page, block: *mut u8) -> bool {
        // SAFETY: guaranteed by the caller. These fields are constant while in use.
        unsafe {
            let offset = block.addr().wrapping_sub((*this).start.addr());
            let size = (*this).block_size as usize;
            offset.is_multiple_of(size) && offset / size < (*this).reserved as usize
        }
    }
}
