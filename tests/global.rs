//! This whole test program, including the test harness, runs on our allocator.

use heapstash::Heap;
use std::collections::HashMap;
use std::thread;

#[global_allocator]
static HEAP: Heap<{ 16 * 1024 * 1024 }> = Heap::new();

#[test]
fn std_collections_work() {
    let map: HashMap<u32, String> = (0..2_000).map(|i| (i, format!("value {i}"))).collect();
    assert!((0..2_000).all(|i| map[&i] == format!("value {i}")));
}

#[test]
fn threads_share_the_heap() {
    let workers: Vec<_> = (0..8u64)
        .map(|id| {
            thread::spawn(move || {
                for round in 0..500 {
                    let v: Vec<u64> = (0..200).map(|i| id * 1_000_000 + round + i).collect();
                    assert!(v.iter().zip(0..).all(|(&x, i)| x == id * 1_000_000 + round + i));
                }
            })
        })
        .collect();
    for w in workers {
        w.join().unwrap();
    }
}
