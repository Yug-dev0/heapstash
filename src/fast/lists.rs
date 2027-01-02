//! The linked lists of a heap: a bin of pages for each size class, and its segments.

use core::ptr;

use super::heap::ThreadHeap;
use super::segment::{Page, Segment};

/// SAFETY, for every `unsafe fn` here: `this` must be a valid heap that belongs to the
/// calling thread, and so must the page or segment. Changing the list of segments also
/// takes the heap's lock.
impl ThreadHeap {
    /// Adds a page at the end of its bin, so nearly full pages have time to collect
    /// more free blocks before they are used again.
    pub unsafe fn enqueue(this: *mut ThreadHeap, page: *mut Page) {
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
    pub unsafe fn enqueue_first(this: *mut ThreadHeap, page: *mut Page) {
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

    pub unsafe fn dequeue(this: *mut ThreadHeap, page: *mut Page) {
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

    pub unsafe fn link(this: *mut ThreadHeap, segment: *mut Segment, kind: usize) {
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

    pub unsafe fn unlink(this: *mut ThreadHeap, segment: *mut Segment, kind: usize) {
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
