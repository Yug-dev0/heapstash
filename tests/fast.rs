#![cfg(all(unix, feature = "std"))]
//! Exercises `FastAlloc` directly. The test harness itself uses the system allocator.

use heapstash::FastAlloc;
use std::alloc::{GlobalAlloc, Layout};
use std::sync::{Barrier, Mutex, mpsc};
use std::thread;

const A: FastAlloc = FastAlloc;

fn layout(size: usize, align: usize) -> Layout {
    Layout::from_size_align(size, align).unwrap()
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    /// Mostly small, sometimes medium, rarely large, sometimes over-aligned.
    fn layout(&mut self) -> Layout {
        let size = match self.below(100) {
            0..70 => 1 + self.below(512),
            70..92 => 1 + self.below(16 * 1024),
            92..99 => 1 + self.below(140 * 1024),
            _ => 1 + self.below(1024 * 1024),
        };
        let align = if self.below(10) == 0 { 1 << self.below(16) } else { 1 << self.below(5) };
        layout(size, align)
    }
}

/// An allocation filled with a pattern, so overlaps show up as changed bytes.
struct Buf {
    ptr: *mut u8,
    layout: Layout,
    tag: u8,
}
unsafe impl Send for Buf {}

impl Buf {
    fn new(layout: Layout, tag: u8) -> Self {
        let ptr = unsafe { A.alloc(layout) };
        assert!(!ptr.is_null());
        assert_eq!(ptr.addr() % layout.align(), 0);
        unsafe { ptr.write_bytes(tag, layout.size()) };
        Self { ptr, layout, tag }
    }

    fn check(&self, len: usize) {
        let bytes = unsafe { std::slice::from_raw_parts(self.ptr, len) };
        assert!(bytes.iter().all(|&b| b == self.tag), "memory was corrupted");
    }

    fn resize(&mut self, size: usize) {
        let p = unsafe { A.realloc(self.ptr, self.layout, size) };
        assert!(!p.is_null());
        assert_eq!(p.addr() % self.layout.align(), 0);
        let kept = size.min(self.layout.size());
        self.ptr = p;
        self.layout = layout(size, self.layout.align());
        self.check(kept);
        unsafe { p.write_bytes(self.tag, size) };
    }
}

impl Drop for Buf {
    fn drop(&mut self) {
        self.check(self.layout.size());
        unsafe { A.dealloc(self.ptr, self.layout) };
    }
}

fn churn(seed: u64, steps: usize, shared: Option<&Mutex<Vec<Buf>>>) {
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut live: Vec<Buf> = Vec::new();
    for step in 0..steps {
        match random.below(100) {
            0..45 => live.push(Buf::new(random.layout(), step as u8)),
            45..55 if !live.is_empty() => {
                let i = random.below(live.len());
                live[i].resize(random.layout().size());
            }
            55..70 if shared.is_some() && !live.is_empty() => {
                // Swap with a random buffer that another thread allocated.
                let mine = live.swap_remove(random.below(live.len()));
                let mut pool = shared.unwrap().lock().unwrap();
                pool.push(mine);
                let i = random.below(pool.len());
                live.push(pool.swap_remove(i));
            }
            _ if !live.is_empty() => drop(live.swap_remove(random.below(live.len()))),
            _ => {}
        }
    }
}

#[test]
fn single_thread_churn() {
    churn(1, 60_000, None);
}

#[test]
fn threads_freeing_each_others_memory() {
    let pool = Mutex::new(Vec::new());
    thread::scope(|s| {
        for seed in 1..=8 {
            let pool = &pool;
            s.spawn(move || churn(seed, 20_000, Some(pool)));
        }
    });
}

#[test]
fn producer_consumer_memory_stays_bounded() {
    let (send, receive) = mpsc::sync_channel::<Buf>(256);
    let peak = thread::scope(|s| {
        s.spawn(move || {
            for i in 0..200_000 {
                send.send(Buf::new(layout(1000, 8), i as u8)).unwrap();
            }
        });
        let mut peak = 0;
        for buf in receive {
            drop(buf);
            peak = peak.max(A.mapped_bytes());
        }
        peak
    });
    // 200 MB passes through. Other tests may run alongside in this process.
    assert!(peak < 1 << 30, "mapped {peak} bytes");
}

#[test]
fn heaps_of_exited_threads_are_reused() {
    let run = |rounds| {
        for i in 0..rounds {
            // Freed here, after the thread that allocated them is gone.
            let bufs = thread::spawn(move || {
                (0..500).map(|_| Buf::new(layout(256, 8), i as u8)).collect::<Vec<_>>()
            });
            drop(bufs.join().unwrap());
        }
    };
    run(400); // Without reuse this would map at least 4 MiB per thread.
    assert!(A.mapped_bytes() < 1 << 30);
}

#[test]
fn many_threads_starting_and_exiting_at_once() {
    for _ in 0..20 {
        let barrier = Barrier::new(32);
        thread::scope(|s| {
            for seed in 0..32 {
                let barrier = &barrier;
                s.spawn(move || {
                    barrier.wait();
                    churn(seed + 100, 200, None);
                });
            }
        });
    }
}

#[test]
fn every_size_and_alignment() {
    for shift in 0..=22 {
        for size in [0, 1, 7, 8, 9, 100, 4096, 65_537, 131_072, 131_073, 5_000_000] {
            drop([1, 2, 3].map(|tag| Buf::new(layout(size, 1 << shift), tag)));
        }
    }
}

#[test]
fn zeroed_memory_is_zero_even_when_reused() {
    for size in [1, 24, 1000, 9000, 100_000, 200_000, 3_000_000] {
        for _ in 0..4 {
            let l = layout(size, 8);
            let p = unsafe { A.alloc_zeroed(l) };
            let bytes = unsafe { std::slice::from_raw_parts_mut(p, size) };
            assert!(bytes.iter().all(|&b| b == 0));
            bytes.fill(0xFF);
            unsafe { A.dealloc(p, l) };
        }
    }
}

#[test]
fn growing_and_shrinking_keeps_contents() {
    let mut buf = Buf::new(layout(1, 8), 42);
    let mut size = 1;
    while size < 64 << 20 {
        size = size * 3 / 2 + 1;
        buf.resize(size);
    }
    while size > 1 {
        size /= 3;
        buf.resize(size.max(1));
    }
}

#[test]
fn impossible_requests_return_null() {
    for size in [isize::MAX as usize - 7, 1 << 60] {
        assert!(unsafe { A.alloc(layout(size, 8)) }.is_null());
        assert!(unsafe { A.alloc_zeroed(layout(size, 8)) }.is_null());
    }
    let mut buf = Buf::new(layout(100, 8), 7);
    assert!(unsafe { A.realloc(buf.ptr, buf.layout, 1 << 60) }.is_null());
    buf.resize(200); // The original is untouched by the failure.
}

#[test]
fn a_thread_reuses_blocks_it_freed_for_others() {
    let l = layout(300, 8);
    let theirs: Vec<Buf> = thread::spawn(move || (0..10).map(|i| Buf::new(l, i)).collect())
        .join()
        .unwrap();
    thread::spawn(move || {
        drop(Buf::new(layout(8, 8), 0)); // Gives this thread a heap.
        let mut freed: Vec<_> = theirs.iter().map(|b| b.ptr.addr()).collect();
        drop(theirs);
        let mine: Vec<Buf> = (0..10).map(|i| Buf::new(l, i)).collect();
        let mut reused: Vec<_> = mine.iter().map(|b| b.ptr.addr()).collect();
        freed.sort();
        reused.sort();
        assert_eq!(freed, reused);
    })
    .join()
    .unwrap();
}

#[test]
fn shrunk_blocks_do_not_break_alignment() {
    // A block shrunk in place into a class with stricter alignment must not be
    // handed out as if it had that alignment.
    let blocks: Vec<Buf> = (0..200)
        .map(|i| {
            let mut b = Buf::new(layout(1100, 8), i as u8);
            b.resize(1000);
            b
        })
        .collect();
    thread::spawn(move || {
        drop(Buf::new(layout(8, 8), 0));
        drop(blocks);
        let _aligned: Vec<Buf> = (0..200).map(|i| Buf::new(layout(1024, 1024), i as u8)).collect();
    })
    .join()
    .unwrap();
}

/// Large buffers of many threads are cut from, grown into and joined up in the same
/// cached memory. `Buf` notices if any two ever overlap.
#[test]
fn threads_resizing_large_buffers() {
    thread::scope(|s| {
        for id in 1..=6u64 {
            s.spawn(move || {
                let mut random = Random(id * 0x9E37_79B9);
                let mut live: Vec<Buf> = Vec::new();
                for step in 0..400 {
                    let size = (200 + random.below(1800)) * 1024;
                    match random.below(4) {
                        0 | 1 if live.len() < 6 => live.push(Buf::new(layout(size, 8), step as u8)),
                        2 if !live.is_empty() => drop(live.swap_remove(random.below(live.len()))),
                        _ if !live.is_empty() => {
                            let i = random.below(live.len());
                            live[i].resize(size);
                        }
                        _ => {}
                    }
                }
            });
        }
    });
}
