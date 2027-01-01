#![cfg(all(unix, feature = "std"))]
//! `FastAlloc` as the real global allocator, with one test so that nothing else in
//! the process disturbs the memory accounting. Also checks misuse detection.

use heapstash::FastAlloc;
use std::alloc::{Layout, alloc, dealloc};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::process::Command;
use std::thread;

#[global_allocator]
static ALLOC: FastAlloc = FastAlloc;

#[test]
fn whole_program() {
    if let Ok(misuse) = std::env::var("HEAPSTASH_MISUSE") {
        return commit(&misuse);
    }

    // Thread-local destructors that allocate and free while the thread is exiting.
    struct Noisy(Vec<String>);
    impl Drop for Noisy {
        fn drop(&mut self) {
            self.0.push(format!("{} items", self.0.len()));
            assert!(self.0.iter().map(String::len).sum::<usize>() > 0);
        }
    }
    thread_local!(static NOISY: RefCell<Noisy> = const { RefCell::new(Noisy(Vec::new())) });

    let round = || {
        let workers: Vec<_> = (0..8usize)
            .map(|id| {
                thread::spawn(move || {
                    NOISY.with_borrow_mut(|n| n.0.push(format!("thread {id}")));
                    let map: HashMap<usize, String> =
                        (0..5_000).map(|i| (i, format!("{id}-{i}"))).collect();
                    let tree: BTreeMap<_, _> = map.into_iter().collect();
                    assert!(tree.iter().all(|(i, s)| *s == format!("{id}-{i}")));
                    tree // Freed by the main thread.
                })
            })
            .collect();
        for w in workers {
            assert_eq!(w.join().unwrap().len(), 5_000);
        }
    };
    for _ in 0..5 {
        round();
    }
    let early = ALLOC.mapped_bytes();
    for _ in 0..50 {
        round();
    }
    let late = ALLOC.mapped_bytes();
    assert!(late <= early + (64 << 20), "leak: {early} -> {late} bytes mapped");

    let big = vec![1u8; 100 << 20];
    let with_big = ALLOC.mapped_bytes();
    drop(big);
    ALLOC.trim();
    assert!(ALLOC.mapped_bytes() + (100 << 20) <= with_big, "trim returns memory");

    if cfg!(any(debug_assertions, feature = "hardened")) {
        for (misuse, message) in [("double", "double free"), ("interior", "invalid pointer")] {
            let child = Command::new(std::env::current_exe().unwrap())
                .env("HEAPSTASH_MISUSE", misuse)
                .arg("--nocapture")
                .output()
                .unwrap();
            assert!(!child.status.success());
            let stderr = String::from_utf8_lossy(&child.stderr);
            assert!(stderr.contains(message), "{misuse}: {stderr}");
        }
    }
}

/// Misuses the heap on purpose. Must abort.
fn commit(misuse: &str) {
    let layout = Layout::from_size_align(48, 8).unwrap();
    unsafe {
        let p = std::hint::black_box(alloc(layout));
        if misuse == "double" {
            dealloc(p, layout);
            dealloc(p, layout);
        } else {
            dealloc(p.add(8), layout);
        }
    }
}
