#![cfg(all(unix, feature = "std"))]
//! `TrackedAlloc` as the global allocator. Groups count exactly, so tests can run at the
//! same time, but what a report says about the whole process is only checked roughly.

use heapstash::{Group, TrackedAlloc};
use std::future::{Future, poll_fn};
use std::hint::black_box;
use std::pin::pin;
use std::sync::mpsc;
use std::task::{Context, Poll, Waker};
use std::thread;

#[global_allocator]
static ALLOC: TrackedAlloc = TrackedAlloc;

const MIB: usize = 1 << 20;

#[test]
fn groups_count_exactly() {
    let (outer, inner) = (Group::new("outer"), Group::new("inner"));
    let mut a = outer.scope(|| vec![1u8; 1000]);
    assert_eq!((outer.used(), outer.peak()), (1000, 1000));

    // It stays in its group when it grows elsewhere, in any way that is possible.
    for size in [1001, 1100, 50_000, 300_000, 5 * MIB, 70 * MIB, 2 * MIB, 10_000, 10] {
        inner.scope(|| a.resize(size, 1));
        a.shrink_to_fit();
        assert_eq!(outer.used(), size);
        assert!(a.iter().all(|&byte| byte == 1));
    }
    assert!(outer.peak() >= 70 * MIB);

    // Only the innermost group counts, and the outer one again afterwards.
    let (b, c) = outer.scope(|| (inner.scope(|| vec![0u64; 100]), Box::new([0u128; 2])));
    assert_eq!((outer.used(), inner.used()), (10 + 32, 800));

    // Freed by a thread that is in another group, or none.
    thread::scope(|s| {
        s.spawn(|| inner.scope(|| drop((a, c))));
        s.spawn(|| drop(b));
    });
    assert_eq!((outer.used(), inner.used()), (0, 0));
}

#[test]
fn a_panic_leaves_the_scope() {
    let group = Group::new("panics");
    assert!(
        std::panic::catch_unwind(|| group.scope(|| std::panic::resume_unwind(Box::new(()))))
            .is_err()
    );
    let before = group.used();
    let _block = black_box(vec![0u8; 500]);
    assert_eq!(group.used(), before);
}

#[test]
fn groups_are_reused_only_when_their_memory_is_gone() {
    let kept = Group::new("kept").scope(|| vec![0u8; 12_345]);
    for _ in 0..50_000 {
        let group = Group::new(String::new());
        assert_eq!((group.used(), group.peak()), (0, 0));
        drop(group.clone());
        drop(group.scope(|| Box::new(1u8)));
    }
    let find = || ALLOC.report().groups.into_iter().find(|group| group.name == "kept");
    assert_eq!(find().unwrap().bytes, 12_345);
    drop(kept);
    assert!(find().is_none());
}

#[test]
fn watch_stops_a_task_over_its_limit() {
    /// Allocates 1 MiB at a time, and waits in between.
    async fn hungry(times: usize) -> usize {
        let mut all = Vec::new();
        for _ in 0..times {
            all.push(vec![1u8; MIB]);
            let mut waited = false;
            poll_fn(|_| {
                if std::mem::replace(&mut waited, true) { Poll::Ready(()) } else { Poll::Pending }
            })
            .await;
        }
        all.len()
    }
    fn run<F: Future>(task: F) -> F::Output {
        let mut task = pin!(task);
        loop {
            if let Poll::Ready(output) = task.as_mut().poll(&mut Context::from_waker(Waker::noop()))
            {
                return output;
            }
        }
    }
    let group = Group::with_limit("request", 10 * MIB);
    assert_eq!(run(group.watch(hungry(5))), Ok(5));
    assert_eq!(group.used(), 0);
    let error = run(group.watch(hungry(1000))).unwrap_err();
    assert!(error.used > 10 * MIB && error.used < 12 * MIB);
    assert_eq!(error.limit, 10 * MIB);
    assert_eq!(group.used(), 0, "stopping it frees its memory");
    assert!(group.check().is_ok());
    let _block = group.scope(|| vec![0u8; 11 * MIB]);
    assert!(group.check().is_err());
}

#[inline(never)]
fn a_large_cache() -> Vec<Vec<u8>> {
    // Without `black_box`, this function may be gone from the call stack.
    black_box((0..60_000).map(|i| vec![i as u8; 1000]).collect())
}

#[test]
fn reports_name_the_place() {
    let cache = a_large_cache();
    let report = ALLOC.report();
    let found = report
        .places
        .iter()
        .filter(|place| place.calls.iter().any(|c| c.contains("a_large_cache")));
    let found: usize = found.map(|place| place.bytes).sum();
    let real = 60_000 * 1024;
    assert!(report.total >= real);
    // All of it is still there, so only the first and the last sample can be off.
    assert!(found > real / 2 && found < real * 3 / 2, "estimated {found}, really {real}\n{report}");
    if cfg!(debug_assertions) {
        assert!(format!("{report:#}").contains("tests/track.rs:"), "{report:#}");
    }
    drop(cache);
    let report = ALLOC.report();
    assert!(
        report.places.iter().all(|place| !place.calls.iter().any(|c| c.contains("a_large_cache")))
    );
}

#[test]
fn threads_trade_blocks() {
    ALLOC.sample_every(10_000); // So that samples get added and removed all the time.
    let groups: Vec<_> = (0..4).map(|i| Group::new(format!("trader {i}"))).collect();
    let (senders, receivers): (Vec<_>, Vec<_>) =
        (0..4).map(|_| mpsc::channel::<(u8, Vec<u8>)>()).unzip();
    thread::scope(|s| {
        for (id, receiver) in receivers.into_iter().enumerate() {
            let (group, senders) = (&groups[id], senders.clone());
            s.spawn(move || {
                let mut random = id as u64 + 1;
                for i in 0..20_000 {
                    random =
                        random.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    let size =
                        1 + (random >> 40) as usize % if i % 100 == 0 { 400_000 } else { 2000 };
                    let block = group.scope(|| vec![i as u8; size]);
                    senders[(random >> 33) as usize % 4].send((i as u8, block)).unwrap();
                    if let Ok((tag, mut block)) = receiver.try_recv() {
                        block.extend_from_within(..block.len() / 2);
                        assert!(block.iter().all(|&byte| byte == tag));
                    }
                }
                drop(senders);
                receiver.iter().for_each(drop);
            });
        }
        drop(senders);
        for _ in 0..3 {
            assert!(ALLOC.report().total > 0);
        }
    });
    ALLOC.sample_every(2 * MIB);
    assert!(groups.iter().all(|group| group.used() == 0 && group.peak() > 0));
}

#[test]
fn impossible_sizes_fail() {
    let mut v: Vec<u8> = Vec::new();
    assert!(v.try_reserve_exact(isize::MAX as usize).is_err());
    v.extend([1, 2, 3]);
    assert!(v.try_reserve_exact(isize::MAX as usize - 3).is_err());
    assert_eq!(v, [1, 2, 3]);
}
