#![cfg(all(any(target_os = "linux", target_vendor = "apple"), feature = "std"))]
//! Checks that unused memory returns to the system. One test, in a process of its own,
//! because it measures the whole process.

use heapstash::FastAlloc;
use std::alloc::{GlobalAlloc, Layout};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const MIB: usize = 1 << 20;

struct Buf(*mut u8, Layout, u8);
unsafe impl Send for Buf {}

impl Buf {
    fn new(size: usize, tag: u8) -> Self {
        let layout = Layout::from_size_align(size, 8).unwrap();
        unsafe {
            let p = FastAlloc.alloc(layout);
            assert!(!p.is_null());
            p.write_bytes(tag, size);
            Self(p, layout, tag)
        }
    }

    fn check(&self) {
        let bytes = unsafe { std::slice::from_raw_parts(self.0, self.1.size()) };
        assert!(bytes.iter().all(|&b| b == self.2), "memory was lost");
    }
}

impl Drop for Buf {
    fn drop(&mut self) {
        unsafe { FastAlloc.dealloc(self.0, self.1) }
    }
}

/// Physical memory used by this process, in bytes.
fn memory_used() -> usize {
    #[cfg(target_vendor = "apple")]
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        let id = std::process::id() as i32;
        let result = libc::proc_pid_rusage(id, libc::RUSAGE_INFO_V4, (&raw mut info).cast());
        assert_eq!(result, 0);
        info.ri_phys_footprint as usize
    }
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find(|line| line.starts_with("VmRSS:")).unwrap();
        line.split_whitespace().nth(1).unwrap().parse::<usize>().unwrap() * 1024
    }
}

/// Uses the allocator a little until `done`, as a running program would. No other block
/// has this size, so each one takes a page, which is when purging happens.
fn run_until(done: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while !done() {
        if start.elapsed() > Duration::from_secs(20) {
            return false;
        }
        drop(Buf::new(250_000, 1));
        thread::sleep(Duration::from_millis(5));
    }
    true
}

#[test]
fn unused_memory_is_returned() {
    // Blocks for each kind of page. Keeping one page's worth in every few keeps all
    // segments in use, and puts purged pages right next to live data.
    for (size, per_page) in [(1000, 32), (20_000, 6), (100_000, 5)] {
        let count = 64 * MIB / size;
        let all: Vec<_> = (0..count).map(|i| Buf::new(size, i as u8)).collect();
        let full = memory_used();
        let keep = |i: usize| (i / per_page).is_multiple_of(5);
        let mut kept: Vec<_> =
            all.into_iter().enumerate().filter(|(i, _)| keep(*i)).map(|(_, buf)| buf).collect();
        let less = full - 32 * MIB;
        assert!(run_until(|| memory_used() < less), "{size}: still using {}", memory_used() / MIB);
        kept.iter().for_each(Buf::check);

        // The purged pages must work again.
        kept.extend((0..count).map(|i| Buf::new(size, i as u8 ^ 0xFF)));
        kept.iter().for_each(Buf::check);
    }

    // Blocks of a thread that exited, freed while no thread owns its heap.
    let blocks = (0..64 * MIB / 20_000).map(|i| Buf::new(20_000, i as u8));
    let blocks: Vec<_> = thread::scope(|s| s.spawn(|| blocks.collect()).join().unwrap());
    let full = memory_used();
    drop(blocks);
    assert!(run_until(|| memory_used() < full - 48 * MIB), "the exited thread's memory stayed");

    // A sleeping thread cannot clean up, so the running one does it.
    let (sleeper, wake) = sleeping_thread();
    let full = memory_used();
    assert!(run_until(|| memory_used() < full - 48 * MIB), "the sleeping thread's memory stayed");
    drop(wake);
    sleeper.join().unwrap();

    // The last thread to exit cleans up, since nothing may run afterwards.
    thread::sleep(Duration::from_millis(1100)); // It does so once a second at most.
    FastAlloc.trim();
    let before = memory_used();
    thread::scope(|s| {
        s.spawn(|| {
            // The small block gives the thread a heap, as any real one has.
            let blocks: Vec<_> = (0..8).map(|_| Buf::new(8 * MIB, 1)).collect();
            drop((Buf::new(100, 1), blocks));
        });
    });
    thread::sleep(Duration::from_millis(50)); // The scope may end before the thread has exited.
    assert!(memory_used() < before + 16 * MIB, "the last thread left {}", memory_used() / MIB);

    // With all threads asleep, only the cleaner is left. It runs from here on.
    FastAlloc.clean_in_background().unwrap();
    FastAlloc.clean_in_background().unwrap();
    let (sleeper, wake) = sleeping_thread();
    let full = memory_used();
    let start = Instant::now();
    while memory_used() > full - 48 * MIB {
        assert!(start.elapsed() < Duration::from_secs(20), "the cleaner did nothing");
        thread::sleep(Duration::from_millis(20));
    }
    drop(wake);
    sleeper.join().unwrap();
}

/// A thread that has freed 64 MiB and then sleeps until the sender is dropped. It keeps
/// a few blocks, and checks them when it wakes up.
fn sleeping_thread() -> (thread::JoinHandle<()>, mpsc::Sender<()>) {
    let (wake, until_woken) = mpsc::channel::<()>();
    let (ready, until_ready) = mpsc::channel();
    let thread = thread::spawn(move || {
        let all: Vec<_> = (0..64 * MIB / 20_000).map(|i| Buf::new(20_000, i as u8)).collect();
        let kept: Vec<_> = all.into_iter().step_by(200).collect();
        ready.send(()).unwrap();
        assert!(until_woken.recv().is_err());
        kept.iter().for_each(Buf::check);
        let again: Vec<_> = (0..1000).map(|i| Buf::new(20_000, i as u8)).collect();
        again.iter().chain(&kept).for_each(Buf::check);
    });
    until_ready.recv().unwrap();
    (thread, wake)
}
