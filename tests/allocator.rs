use heapstash::{FreeList, GRANULE};
use std::alloc::Layout;
use std::ptr::NonNull;

const SIZE: usize = 64 * 1024;

#[repr(align(4096))]
struct Arena([u8; SIZE]);

/// Runs `test` with a fresh allocator over `size` bytes.
fn with_arena(size: usize, test: impl FnOnce(&mut FreeList)) {
    let mut arena = Box::new(Arena([0; SIZE]));
    let mut list = FreeList::empty();
    unsafe { list.init((&raw mut arena.0).cast(), size) };
    test(&mut list);
}

fn layout(size: usize, align: usize) -> Layout {
    Layout::from_size_align(size, align).unwrap()
}

fn sizes(list: &FreeList) -> Vec<usize> {
    list.free_blocks().map(|(_, size)| size).collect()
}

#[test]
fn splits_a_block_and_reuses_freed_memory() {
    with_arena(1024, |list| {
        let l = layout(100, 8);
        let a = list.alloc(l).unwrap();
        assert_eq!(sizes(list), [1024 - 112]); // 100 rounded up to a multiple of 16
        unsafe { list.dealloc(a, l) };
        assert_eq!(list.alloc(l), Some(a));
    });
}

#[test]
fn coalesces_in_every_free_order() {
    for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
        with_arena(1024, |list| {
            let l = layout(64, 8);
            let blocks = [(); 3].map(|_| list.alloc(l).unwrap());
            for i in order {
                unsafe { list.dealloc(blocks[i], l) };
            }
            assert_eq!(sizes(list), [1024], "order {order:?}");
        });
    }
}

#[test]
fn large_alignment_keeps_the_gap_usable() {
    with_arena(4096, |list| {
        let small = layout(16, 8);
        let a = list.alloc(small).unwrap();
        let big = layout(100, 1024);
        let b = list.alloc(big).unwrap();
        assert_eq!(b.addr().get() % 1024, 0);
        assert_eq!(sizes(list), [1024 - 16, 4096 - 1024 - 112]);
        unsafe {
            list.dealloc(b, big);
            list.dealloc(a, small);
        }
        assert_eq!(sizes(list), [4096]);
    });
}

#[test]
fn exhaustion_and_impossible_requests_return_none() {
    with_arena(256, |list| {
        assert!(list.alloc(layout(257, 1)).is_none());
        assert!(list.alloc(layout(isize::MAX as usize, 1)).is_none());
        let all = layout(256, 16);
        let a = list.alloc(all).unwrap();
        assert!(list.alloc(layout(1, 1)).is_none());
        unsafe { list.dealloc(a, all) };
        assert!(list.alloc(all).is_some());
    });
}

#[test]
fn unusable_regions_are_handled() {
    with_arena(GRANULE - 1, |list| assert!(list.alloc(layout(1, 1)).is_none()));

    let mut arena = Box::new(Arena([0; SIZE]));
    let mut list = FreeList::empty();
    // Misaligned start and odd length: both ends are trimmed.
    unsafe { list.init((&raw mut arena.0).cast::<u8>().add(1), 100) };
    assert_eq!(sizes(&list), [80]);
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "double free")]
fn double_free_is_caught_in_debug_builds() {
    with_arena(1024, |list| {
        let l = layout(32, 8);
        let a = list.alloc(l).unwrap();
        unsafe {
            list.dealloc(a, l);
            list.dealloc(a, l);
        }
    });
}

struct Live {
    ptr: NonNull<u8>,
    layout: Layout,
    tag: u8,
}

impl Live {
    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.layout.size()) }
    }
}

/// Fills each allocation with its own byte. Any overlap, or list node written into
/// live memory, shows up as a changed byte when the allocation is freed.
fn stress(seed: u64) {
    with_arena(SIZE, |list| {
        let mut state = seed;
        let mut random = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        let mut live: Vec<Live> = Vec::new();
        let mut failures = 0;

        // Miri is thousands of times slower than normal code.
        let steps = if cfg!(miri) { 500 } else { 20_000 };
        for step in 0..steps {
            if live.is_empty() || random(100) < 55 {
                let l = layout(random(1500), 1 << random(11));
                match list.alloc(l) {
                    Some(ptr) => {
                        assert_eq!(ptr.addr().get() % l.align(), 0);
                        let tag = step as u8;
                        unsafe { ptr.write_bytes(tag, l.size()) };
                        live.push(Live { ptr, layout: l, tag });
                    }
                    None => failures += 1,
                }
            } else {
                let a = live.swap_remove(random(live.len()));
                assert!(a.bytes().iter().all(|&b| b == a.tag), "corrupted at {step}");
                unsafe { list.dealloc(a.ptr, a.layout) };
            }

            // Sorted, non-overlapping, never touching, and no byte lost.
            let blocks: Vec<_> = list.free_blocks().collect();
            assert!(blocks.windows(2).all(|w| w[0].0 + w[0].1 < w[1].0));
            let free: usize = blocks.iter().map(|b| b.1).sum();
            let used: usize = live
                .iter()
                .map(|a| a.layout.size().max(1).next_multiple_of(GRANULE))
                .sum();
            assert_eq!(free + used, SIZE);
        }

        // The shorter Miri run is over before memory fills up.
        assert!(failures > 0 || cfg!(miri), "the test should also reach out-of-memory");
        for a in live {
            assert!(a.bytes().iter().all(|&b| b == a.tag));
            unsafe { list.dealloc(a.ptr, a.layout) };
        }
        assert_eq!(sizes(list), [SIZE]);
    });
}

#[test]
fn randomized_stress() {
    for seed in 1..=if cfg!(miri) { 2 } else { 10 } {
        stress(seed * 0x9E37_79B9);
    }
}
