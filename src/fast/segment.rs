//! Segments and pages, the containers that blocks are carved from.
//!
//! A segment is 4 MiB, aligned to 4 MiB, so masking any block's address finds its
//! segment. It is divided into equal pages, and each page holds blocks of one size
//! class with its own free list. All bookkeeping sits at the start of the segment.

use core::ptr;

use super::cache;
use super::heap::ThreadHeap;
use super::size::block_size;

pub const SEGMENT: usize = 4 * 1024 * 1024;

// Linux may back memory with 2 MiB pages, and then even the unused end of each of our
// pages takes up memory. Halving the small ones cut peak memory by 4%.
const SMALL_SHIFT: u32 = 15; // 128 pages of 32 KiB
const MEDIUM_SHIFT: u32 = 19; // 8 pages of 512 KiB
const MAX_PAGES: usize = SEGMENT >> SMALL_SHIFT;
pub const MAX_IN_SMALL_PAGE: usize = 4 * 1024;

/// How much of a page to add to its free list at a time. Doing it gradually avoids
/// touching memory that is never used.
const EXTEND_BYTES: usize = 8 * 1024;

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
    page_shift: u32,
    pages: [Page; MAX_PAGES],
}

/// Which kind of segment serves `class`: 0 for small pages, 1 for medium ones.
pub fn kind_of(class: usize) -> usize {
    (block_size(class) > MAX_IN_SMALL_PAGE) as usize
}

impl Segment {
    /// The segment containing `block`.
    #[inline(always)]
    pub fn of(block: *mut u8) -> *mut Segment {
        block.map_addr(|a| a & !(SEGMENT - 1)).cast()
    }

    pub fn create(heap: *mut ThreadHeap, kind: usize) -> *mut Segment {
        let segment: *mut Segment = cache::take(SEGMENT, SEGMENT).0.cast();
        if !segment.is_null() {
            let page_shift = [SMALL_SHIFT, MEDIUM_SHIFT][kind];
            // SAFETY: we own the mapping. `pages` stays uninitialised until used.
            unsafe {
                (*segment).heap = heap;
                (*segment).next = ptr::null_mut();
                (*segment).prev = ptr::null_mut();
                (*segment).page_shift = page_shift;
                (*segment).unused = Self::all_pages(page_shift);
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
            let index = (*this).unused.trailing_zeros() as usize;
            (*this).unused &= !(1 << index);

            let size = block_size(class);
            let page_size = 1usize << (*this).page_shift;
            // Page 0 shares its space with the bookkeeping. Starting at a multiple
            // of the block size's lowest set bit keeps every block aligned to it.
            let natural_align = 1usize << size.trailing_zeros();
            let skip = if index == 0 {
                size_of::<Segment>().next_multiple_of(natural_align)
            } else {
                0
            };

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
            (*this).unused |= 1 << page.offset_from(first);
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
