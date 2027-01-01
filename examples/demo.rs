//! Shows the free list changing. Run with: cargo run --example demo

use heapstash::FreeList;
use std::alloc::Layout;

#[repr(align(16))]
struct Arena([u8; 1024]);

fn show(step: &str, list: &FreeList, base: usize) {
    let blocks: Vec<String> = list
        .free_blocks()
        .map(|(addr, size)| format!("[{}..{}]", addr - base, addr - base + size))
        .collect();
    println!("{step:<14} free: {}", blocks.join(" -> "));
}

fn main() {
    let mut arena = Arena([0; 1024]);
    let start: *mut u8 = (&raw mut arena.0).cast();
    let base = start.addr();
    let mut list = FreeList::empty();
    // SAFETY: `arena` outlives `list` and is not touched directly again.
    unsafe { list.init(start, 1024) };
    show("start", &list, base);

    let layout = Layout::from_size_align(100, 8).unwrap();
    let a = list.alloc(layout).unwrap();
    show("alloc A (100)", &list, base);
    let b = list.alloc(layout).unwrap();
    show("alloc B (100)", &list, base);
    let c = list.alloc(layout).unwrap();
    show("alloc C (100)", &list, base);

    // SAFETY: each block is freed once, with the layout it was allocated with.
    unsafe {
        list.dealloc(a, layout);
        show("free A", &list, base);
        list.dealloc(c, layout);
        show("free C", &list, base);
        list.dealloc(b, layout);
        show("free B", &list, base);
    }
}
