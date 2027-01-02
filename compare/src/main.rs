//! Compares `FastAlloc` with the system allocator, mimalloc and jemalloc.
//! Run with `cargo bench` in the main package.
//!
//! Each workload alternates between the allocators and reports the median run, with how
//! far the middle half of the runs is from it. Small differences within that are noise.
//! The order changes every round, so that none always runs after the same one. Peak
//! memory is measured in a child process per allocator, so runs cannot affect it.

use heapstash::FastAlloc;
use mimalloc::MiMalloc;
use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::process::Command;
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::Instant;
use tikv_jemallocator::Jemalloc;

const RUNS: usize = 16;

struct Random(u64);
impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// An owned block whose first and last bytes are written, as real use would.
struct Block<A: GlobalAlloc + 'static>(*mut u8, Layout, &'static A);
unsafe impl<A: GlobalAlloc + Sync> Send for Block<A> {}
impl<A: GlobalAlloc> Block<A> {
    #[inline(always)]
    fn new(a: &'static A, size: usize) -> Self {
        let layout = Layout::from_size_align(size, 8).unwrap();
        unsafe {
            let p = black_box(a.alloc(black_box(layout)));
            assert!(!p.is_null());
            p.write(1);
            p.add(size - 1).write(1);
            Self(p, layout, a)
        }
    }
}
impl<A: GlobalAlloc> Drop for Block<A> {
    #[inline(always)]
    fn drop(&mut self) {
        unsafe { self.2.dealloc(self.0, self.1) }
    }
}

fn threads(n: usize, f: impl Fn(u64) + Sync) {
    thread::scope(|s| {
        for id in 0..n {
            let f = &f;
            s.spawn(move || f(id as u64 + 1));
        }
    });
}

// Every workload returns how many allocations it made.

fn same_size<A: GlobalAlloc>(a: &'static A) -> usize {
    for _ in 0..2_000_000 {
        drop(Block::new(a, 64));
    }
    2_000_000
}

fn build_and_drop<A: GlobalAlloc>(a: &'static A) -> usize {
    for _ in 0..10 {
        drop((0..100_000).map(|_| Block::new(a, 48)).collect::<Vec<_>>());
    }
    1_000_000
}

/// Replaces random members of a large live set: the usual server pattern.
fn replace<A: GlobalAlloc>(a: &'static A, seed: u64, live: usize, steps: usize, max: usize) {
    let mut random = Random(seed * 0x9E37_79B9);
    let mut size = || {
        let limit = 16 << random.below(max.ilog2() as usize - 3);
        (1 + random.below(limit), random.below(live))
    };
    let mut set: Vec<_> = (0..live).map(|_| Block::new(a, size().0)).collect();
    for _ in 0..steps {
        let (size, slot) = size();
        set[slot] = Block::new(a, size);
    }
}

fn random_small<A: GlobalAlloc>(a: &'static A) -> usize {
    replace(a, 1, 50_000, 1_000_000, 1024);
    1_050_000
}

fn random_wide<A: GlobalAlloc>(a: &'static A) -> usize {
    replace(a, 1, 2_000, 500_000, 64 * 1024);
    502_000
}

fn eight_threads<A: GlobalAlloc + Sync>(a: &'static A) -> usize {
    threads(8, |id| replace(a, id, 10_000, 500_000, 1024));
    8 * 510_000
}

/// One thread allocates and another frees, in batches.
fn handoff<A: GlobalAlloc + Sync>(a: &'static A) -> usize {
    threads(4, |_| {
        let (send, receive) = mpsc::sync_channel::<Vec<Block<A>>>(8);
        thread::scope(|s| {
            s.spawn(move || receive.into_iter().for_each(drop));
            for _ in 0..2_000 {
                send.send((0..100).map(|_| Block::new(a, 128)).collect()).unwrap();
            }
            drop(send); // Ends the consumer's loop.
        });
    });
    800_000
}

/// Threads trade buffers through a shared pool, so most frees are remote.
fn trading<A: GlobalAlloc + Sync>(a: &'static A) -> usize {
    let pool: Vec<Mutex<Vec<Block<A>>>> = (0..64).map(|_| Mutex::new(Vec::new())).collect();
    threads(8, |id| {
        let mut random = Random(id * 0x9E37_79B9);
        for _ in 0..2_000 {
            let mine = (0..100).map(|_| Block::new(a, 16 + random.below(500))).collect();
            let theirs = std::mem::replace(&mut *pool[random.below(64)].lock().unwrap(), mine);
            drop(theirs);
        }
    });
    1_600_000
}

fn large<A: GlobalAlloc>(a: &'static A) -> usize {
    replace(a, 1, 16, 20_000, 4 * 1024 * 1024);
    20_016
}

fn growing<A: GlobalAlloc>(a: &'static A) -> usize {
    const TARGET: usize = 16 << 20;
    for _ in 0..20 {
        let mut layout = Layout::from_size_align(64, 8).unwrap();
        unsafe {
            // `black_box` stops the compiler from leaving out the writes, which it would do
            // for the system allocator only.
            let mut p = black_box(a.alloc(layout));
            while layout.size() < TARGET {
                let size = layout.size() * 2;
                p = black_box(a.realloc(p, layout, size));
                p.add(layout.size()).write_bytes(1, size - layout.size());
                black_box(p);
                layout = Layout::from_size_align(size, 8).unwrap();
            }
            a.dealloc(p, layout);
        }
    }
    20 * 18
}

fn time(work: impl Fn() -> usize) -> f64 {
    let start = Instant::now();
    let count = work();
    start.elapsed().as_nanos() as f64 / count as f64
}

/// The median, and half the range of the middle half in percent of it.
fn summary(mut times: Vec<f64>) -> String {
    times.sort_by(f64::total_cmp);
    let at = |share: f64| times[(times.len() as f64 * share) as usize];
    let spread = (at(0.75) - at(0.25)) / 2.0 / at(0.5) * 100.0;
    format!("{:.1} ±{spread:.0}%", at(0.5))
}

const NAMES: [&str; 4] = ["FastAlloc", "mimalloc", "jemalloc", "system"];

fn row(title: &str, cells: [String; 4]) {
    print!("{title:<32}");
    cells.iter().for_each(|c| print!("{c:>14}"));
    println!();
}

macro_rules! compare {
    ($($title:literal => $work:ident),* $(,)?) => {{
        let filter = std::env::args().nth(1).unwrap_or_default();
        row("ns per allocation (lower wins)", NAMES.map(String::from));
        $(if $title.contains(&filter) {
            let mut times = [const { Vec::new() }; 4];
            for run in 0..RUNS * 4 {
                // Shifts by one after each round of four.
                let which = (run + run / 4) % 4;
                times[which].push(match which {
                    0 => time(|| $work(&FastAlloc)),
                    1 => time(|| $work(&MiMalloc)),
                    2 => time(|| $work(&Jemalloc)),
                    _ => time(|| $work(&System)),
                });
            }
            row($title, times.map(summary));
        })*
    }};
}

fn peak_memory() -> f64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let unit = if cfg!(target_vendor = "apple") { 1 } else { 1024 };
    (usage.ru_maxrss as usize * unit) as f64 / f64::from(1 << 20)
}

fn child(which: &str) -> f64 {
    let out = Command::new(std::env::current_exe().unwrap()).env("PEAK", which).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().parse().unwrap()
}

fn main() {
    if let Ok(which) = std::env::var("PEAK") {
        threads(8, |id| match which.as_str() {
            "FastAlloc" => replace(&FastAlloc, id, 50_000, 500_000, 4096),
            "mimalloc" => replace(&MiMalloc, id, 50_000, 500_000, 4096),
            "jemalloc" => replace(&Jemalloc, id, 50_000, 500_000, 4096),
            _ => replace(&System, id, 50_000, 500_000, 4096),
        });
        return println!("{}", peak_memory());
    }
    // Measured first, because on Linux a child starts with its parent's peak.
    let all = std::env::args().nth(1).is_none();
    let peaks =
        if all { NAMES.map(|name| format!("{:.0}", child(name))) } else { Default::default() };
    compare! {
        "alloc + free, 64 B" => same_size,
        "build then drop 100k, 48 B" => build_and_drop,
        "random replace, up to 1 KiB" => random_small,
        "random replace, up to 64 KiB" => random_wide,
        "8 threads, random replace" => eight_threads,
        "4 producer/consumer pairs" => handoff,
        "8 threads trading buffers" => trading,
        "large buffers, up to 4 MiB" => large,
        "growing a buffer to 16 MiB" => growing,
    };
    if all {
        row("peak MiB, 8 threads", peaks);
    }
}
