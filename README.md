<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/banner-dark.svg">
  <img src="docs/images/banner-light.svg" alt="heapstash: a fast memory allocator for Rust, built from scratch" width="880">
</picture>

[![Tests](https://github.com/Yug-dev0/heapstash/actions/workflows/test.yml/badge.svg)](https://github.com/Yug-dev0/heapstash/actions/workflows/test.yml)
![License: MIT or Apache-2.0](https://img.shields.io/badge/license-MIT%20or%20Apache--2.0-257de0)
![Rust 1.88 or newer](https://img.shields.io/badge/rust-1.88%2B-257de0)
![Platforms: macOS and Linux](https://img.shields.io/badge/platforms-macOS%20%7C%20Linux-257de0)

[Quick start](#quick-start) · [Memory reports](#find-out-what-uses-your-memory) · [Benchmarks](#benchmarks) · [How it works](#how-it-works) · [Limits](#limits) · [Contributing](#contributing)

</div>

Every `Vec`, `String` and `Box` asks a **memory allocator** for space and gives it back later. Programs do this millions of times, so a faster allocator can speed up a whole program without changing the rest of its code. How much depends on the program: in [three real ones](#in-real-programs), the time changed by 4% at most compared with the macOS allocator.

`heapstash` is an allocator for Rust with no C code. It comes in four kinds:

| Type | What it is for | Needs |
|---|---|---|
| **`FastAlloc`** | Multi-threaded programs such as servers | macOS or Linux |
| **`TrackedAlloc`** | The same, plus [finding out what uses your memory](#find-out-what-uses-your-memory) | macOS or Linux |
| **`Heap`** | Embedded programs and kernels with a fixed amount of memory | Nothing (`no_std`) |
| **`FreeList`** | Learning, or managing your own block of memory | Nothing (`no_std`) |

## Quick start

Add it to your `Cargo.toml`. It is not on crates.io yet, so Cargo downloads it from GitHub:

```toml
[dependencies]
heapstash = { git = "https://github.com/Yug-dev0/heapstash" }
```

Then add two lines to `main.rs`. Your whole program now uses it:

```rust
#[global_allocator]
static ALLOC: heapstash::FastAlloc = heapstash::FastAlloc;

fn main() {
    let words: Vec<String> = (0..1000).map(|i| format!("word {i}")).collect();
    println!("{} words", words.len());
}
```

<details>
<summary><b>Without an operating system (<code>no_std</code>)</b></summary>

Turn off the default features:

```toml
[dependencies]
heapstash = { git = "https://github.com/Yug-dev0/heapstash", default-features = false }
```

`Heap` serves every allocation from a fixed block of memory inside your program. This one has 64 KiB:

```rust
#[global_allocator]
static HEAP: heapstash::Heap<{ 64 * 1024 }> = heapstash::Heap::new();
```

It is protected by a spin lock, so do not allocate inside an interrupt handler.

</details>

<details>
<summary><b>Managing your own block of memory</b></summary>

```rust
use heapstash::FreeList;
use std::alloc::Layout;

#[repr(align(16))]
struct Arena([u8; 1024]);

let mut arena = Arena([0; 1024]);
let mut list = FreeList::empty();
// SAFETY: `arena` outlives `list`, and nothing else uses it.
unsafe { list.init((&raw mut arena.0).cast(), 1024) };

let layout = Layout::from_size_align(100, 8).unwrap();
let block = list.alloc(layout).expect("out of memory");
// SAFETY: `block` came from this list with the same layout, and is freed once.
unsafe { list.dealloc(block, layout) };

// Everything merged back into one free block.
assert_eq!(list.free_blocks().count(), 1);
```

</details>

## Find out what uses your memory

Use `TrackedAlloc` instead of `FastAlloc`, and your program can tell you where its memory goes:

```rust
use heapstash::{Group, TrackedAlloc};

#[global_allocator]
static ALLOC: TrackedAlloc = TrackedAlloc;

fn main() {
    // Optional: count a part of the program separately.
    let images = Group::new("images");
    let pixels = images.scope(|| vec![0u8; 20_000_000]);

    println!("{}", ALLOC.report());
    drop(pixels);
}
```

The report shows the total, each group, and the places in your code that use the most. This one is from a small shop that loads images and products:

```text
93.1 MiB in use

By group:
    57.2 MiB  images (at most 57.2 MiB)

By place (estimated):
    55.5 MiB  {closure#0} (./src/main.rs:11)
              called by load_images (./src/main.rs:11)
              called by main (./src/main.rs:16)
    23.8 MiB  {closure#0} (./src/main.rs:7)
              called by load_products (./src/main.rs:7)
              called by main (./src/main.rs:17)
    10.9 MiB  load_products (./src/main.rs:7)
              called by main (./src/main.rs:17)
```

It finds these places by noting the call stack once per 2 MiB allocated, so their sizes are estimates. Totals and groups are exact. To also see line numbers in release builds, add this to `Cargo.toml`:

```toml
[profile.release]
debug = "line-tables-only"
```

**Memory limits.** A group can have a limit, for example one group for each request. `watch` runs an async task, and stops it when it uses too much. That frees its memory, and the rest of the program goes on:

```rust
use heapstash::Group;

async fn serve(request: impl Future<Output = String>) -> String {
    let group = Group::with_limit("request", 50 * 1024 * 1024);
    match group.watch(request).await {
        Ok(response) => response,
        Err(error) => format!("stopped: {error}"),
    }
}
```

It works with any async runtime. The limit is checked each time the task waits for something, so a task can go over it in between. In code that is not async, use `group.scope(...)` and call `group.check()` now and then.

**What it costs.** Each allocation takes about twice as long as with `FastAlloc`, and uses 4 to 7 more bytes. When many threads allocate in the same group at once, it is much slower, because they share a counter.

## Benchmarks

### In real programs

Three well-known Rust programs, each built with four different allocators. Times are in milliseconds, and lower is better:

| Program | FastAlloc | mimalloc | jemalloc | macOS malloc |
|---|--:|--:|--:|--:|
| [Typst](https://github.com/typst/typst), making a 244-page PDF | **1,525** | 1,555 | 1,568 | 1,580 |
| [Tokei](https://github.com/XAMPPRocky/tokei), counting lines of code | 939 | 939 | 961 | **920** |
| [ripgrep](https://github.com/BurntSushi/ripgrep), search with many matches | **762** | 772 | 781 | 766 |
| ripgrep, search with few matches | 767 | **751** | 762 | 760 |

Peak memory in MiB, where lower is also better:

| Program | FastAlloc | mimalloc | jemalloc | macOS malloc |
|---|--:|--:|--:|--:|
| Typst | **626** | 683 | 636 | 635 |
| Tokei | **105** | 158 | 137 | 110 |
| ripgrep, many matches | 38.6 | 40.7 | 37.5 | **31.1** |
| ripgrep, few matches | 26.8 | 27.6 | 25.4 | **21.6** |

- **Typst** ran 4% faster than with the macOS allocator.
- **Tokei and ripgrep** showed no real difference. The gaps of up to 2% are smaller than those between runs.
- **Memory use was the lowest of all four in Typst and Tokei.** In ripgrep, which uses little memory, it was 24% higher than with the macOS allocator.
- **The output was identical** with all four allocators.

<details>
<summary><b>How this was measured</b></summary>

Each time is the median of 15 runs on an Apple M1 Pro with macOS, switching between allocators after every run. These programs were measured with an earlier version of `FastAlloc`. The versions were Typst 0.15.1, Tokei 15.0.0 and ripgrep 16.0.0. Tokei and ripgrep read the source code of several hundred Rust packages, with more than 22,000 Rust files. Typst compiled a generated document of text, tables and equations.

</details>

### In a busy server

A small web server that keeps 128 MiB of items in memory, with 32 connections and one thread for each. It answered 960,000 requests in a minute with each allocator, while the sizes of the items kept changing. Memory in MiB, where lower is better:

| | FastAlloc | mimalloc | jemalloc | system malloc |
|---|--:|--:|--:|--:|
| macOS, average | **248** | 294 | 249 | 335 |
| macOS, highest | **331** | 446 | 335 | 456 |
| macOS, 5 s after the load | 278 | 308 | **231** | 456 |
| Linux, average | **232** | 319 | 302 | 252 |
| Linux, highest | **308** | 454 | 378 | 329 |
| Linux, 5 s after the load | **257** | 296 | 270 | 320 |

- **It used the least memory while busy**, on average and at its highest. On macOS, jemalloc is practically level with it, and uses less once the load has stopped.
- **Typical response times were about the same** with every allocator. The slowest 1% depended far more on what else the computer was doing.
- **On Linux it took about 5% more processor time** per request than mimalloc.
- **No item was damaged.** The test checks every one that comes back.

<details>
<summary><b>How this was measured</b></summary>

The load was 16,000 requests per second: 55% read an item, 40% store one, and 5% list 50 of them. Every connection is replaced after 5,000 requests, and with it the server's thread. The average is of ten moments spread over the run. Processor time is the median of three runs of 8 seconds. The server was written for this project, and `FastAlloc` was improved using it. To run it yourself, for 60 seconds with each allocator:

```bash
cargo run --release --manifest-path compare/Cargo.toml --bin server -- 60
```

</details>

### In small tests

These tests do almost nothing except allocate, so the differences are much larger than in a real program. `FastAlloc` is compared with [mimalloc](https://github.com/microsoft/mimalloc), [jemalloc](https://github.com/jemalloc/jemalloc) and the allocator built into each system.

**On macOS** it is the fastest or level with the fastest in eight of the nine tests. In the other one, mimalloc takes about 11% less time. A shorter bar is faster:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/bench-macos-dark.svg">
  <img src="docs/images/bench-macos-light.svg" alt="Bar charts of nine benchmarks on macOS. The same numbers are in the table below." width="880">
</picture>

**On Linux** it is also the fastest or level in eight of the nine. Again, a shorter bar is faster:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/bench-linux-dark.svg">
  <img src="docs/images/bench-linux-light.svg" alt="Bar charts of nine benchmarks on Linux. The same numbers are in the table below." width="880">
</picture>

Where it loses on Linux:

- **Producer/consumer:** mimalloc takes about 15% less time.
- **Peak memory:** it uses about 8% more than glibc.

<details>
<summary><b>All the numbers, including peak memory</b></summary>

Times are nanoseconds per allocation, or microseconds where marked. Lower is better.

**macOS**

| Test | FastAlloc | mimalloc | jemalloc | macOS malloc |
|---|--:|--:|--:|--:|
| Allocate + free, 64 B | 6.3 | **5.6** | 9.4 | 21.5 |
| Build, then drop 100k blocks | **6.6** | 11.0 | 20.4 | 20.2 |
| Random replace, up to 1 KiB | **15.2** | 15.3 | 20.9 | 88.1 |
| Random replace, up to 64 KiB | **17.7** | 27.4 | 49.7 | 71.0 |
| 8 threads, random replace | **3.5** | 3.6 | 4.5 | 31.1 |
| Producer / consumer | **10.0** | 13.6 | 15.7 | 14.2 |
| 8 threads trading buffers | **5.4** | 23.7 | **5.4** | 31.8 |
| Large buffers, up to 4 MiB | **84.4** | 543 | 241 | 115 |
| Growing a buffer to 16 MiB (µs) | **25.9** | 49.7 | 95.4 | 100.7 |
| Peak memory, 8 threads (MiB) | **221** | 226 | **221** | 484 |

**Linux**

| Test | FastAlloc | mimalloc | jemalloc | glibc malloc |
|---|--:|--:|--:|--:|
| Allocate + free, 64 B | **5.3** | 10.3 | 7.5 | 8.7 |
| Build, then drop 100k blocks | **8.2** | 16.2 | 17.0 | 33.4 |
| Random replace, up to 1 KiB | **17.3** | 21.8 | 21.7 | 39.0 |
| Random replace, up to 64 KiB | **22.3** | 35.1 | 70.6 | 74.6 |
| 8 threads, random replace | **4.1** | 4.5 | **4.1** | 7.0 |
| Producer / consumer | 21.4 | **18.2** | 35.1 | 46.9 |
| 8 threads trading buffers | 7.7 | 24.7 | **7.6** | 49.2 |
| Large buffers, up to 4 MiB | **88.4** | 300 | 219 | 260 |
| Growing a buffer to 16 MiB (µs) | **26.4** | 224.9 | 237.5 | 29.4 |
| Peak memory, 8 threads (MiB) | 228 | 234 | 242 | **211** |

</details>

**Read these with care.** The small tests were written for this project, and `FastAlloc` was tuned using them. Each number is the middle result of three benchmark runs on one Apple M1 Pro, with Linux running in Docker. The Mac was in use meanwhile, so differences of a few percent mean little. `cargo bench` shows how much each result varies. Part of the lead on large buffers comes from keeping freed memory ready for reuse for a short time. Measure your own program before you choose.

To run them yourself (this also builds mimalloc and jemalloc, so you need a C compiler):

```bash
cargo bench
```

To run only the tests with "threads" in their name:

```bash
cargo bench -- threads
```

## How it works

### The idea: a free list

An allocator has to remember which parts of memory are free. A free list does it by linking the free parts together, and the links are stored **inside the free memory itself**, so they take no extra space.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/free-list-dark.svg">
  <img src="docs/images/free-list-light.svg" alt="A 1,024-byte region as blocks A, B and C are allocated and freed. Free neighbours merge until one free block remains." width="880">
</picture>

`FreeList` and `Heap` work exactly like this. To print these steps yourself:

```bash
cargo run --example demo
```

It is simple and wastes little memory, but it has to search the list, and all threads share one lock. `FastAlloc` removes both problems.

### Making it fast: no searching, no waiting

`FastAlloc` gives **each thread its own free lists**, one for each block size. Getting memory usually means taking the first block off a list, with no search and no lock.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/request-dark.svg">
  <img src="docs/images/request-light.svg" alt="A request first tries the thread's own free list, then blocks already freed, then a new page from the shared cache or the operating system." width="880">
</picture>

Requests are rounded up to one of 97 block sizes. Above 128 bytes, rounding wastes at most 12.5% of a block.

### Finding the owner of a block

Memory comes from the operating system in 4 MiB **segments**, each divided into **pages**. Segments always start at a multiple of 4 MiB, so clearing the low bits of any block's address leads straight to its segment and its owner. Blocks need no header.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/segment-dark.svg">
  <img src="docs/images/segment-light.svg" alt="A 4 MiB segment divided into pages. One page is divided into equal blocks, and its free blocks are linked into a list." width="880">
</picture>

### Freeing another thread's memory

This is where many allocators slow down. Instead of sending each block straight back, a thread keeps small ones in a **stash** and reuses them, because they are already in its processor cache.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/threads-dark.svg">
  <img src="docs/images/threads-light.svg" alt="Thread B stashes blocks it freed for thread A and reuses them. A full stash goes back to A through a lock-free stack." width="880">
</picture>

When a thread exits, its memory is passed on to a later thread.

<details>
<summary><b>Where to find each part in the code</b></summary>

| File | What it does |
|---|---|
| [`src/lib.rs`](src/lib.rs) | `FreeList`: splitting and merging |
| [`src/heap.rs`](src/heap.rs) | `Heap`: a `FreeList` with fixed memory and a lock |
| [`src/fast/mod.rs`](src/fast/mod.rs) | `FastAlloc`: the entry point, and setting up each thread |
| [`src/fast/heap.rs`](src/fast/heap.rs) | Each thread's free lists, stashes and returned blocks |
| [`src/fast/lists.rs`](src/fast/lists.rs) | The lists of pages and segments of a thread |
| [`src/fast/segment.rs`](src/fast/segment.rs) | Segments, pages and blocks |
| [`src/fast/size.rs`](src/fast/size.rs) | Block sizes |
| [`src/fast/cache.rs`](src/fast/cache.rs) | Freed memory kept for reuse |
| [`src/fast/purge.rs`](src/fast/purge.rs) | Returning unused memory to the system |
| [`src/fast/os.rs`](src/fast/os.rs) | Calls to the operating system |
| [`src/track/`](src/track) | `TrackedAlloc`: groups, limits and reports |

</details>

## Options

**Extra safety checks.** The `hardened` feature stops the program when it catches an invalid pointer or a double free. It catches many of these mistakes, not all. Debug builds always have these checks.

```toml
[dependencies]
heapstash = { git = "https://github.com/Yug-dev0/heapstash", features = ["hardened"] }
```

**Giving memory back.** `FastAlloc` keeps freed memory so it can reuse it quickly. After a busy period, you can return it to the operating system:

```rust
let alloc = heapstash::FastAlloc;
alloc.trim(); // Returns the shared cache and this thread's unused memory.
println!("{} bytes of address space in use", alloc.mapped_bytes());
```

**Cleaning up in the background.** Normally, threads return unused memory now and then while they allocate. This starts a thread that does it for them. It also works while the program is idle, and makes the rare slow allocations faster:

```rust
heapstash::FastAlloc.clean_in_background().expect("could not start a thread");
```

## Limits

This is a young project, and it has not been used in production yet. If you need something proven today, use mimalloc or jemalloc.

- **Several threads growing small buffers at once is slower on Linux.** In an extra test with 8 threads growing buffers to 1 MiB, jemalloc was about 4 times faster and glibc about 6 times. Much of that is copying, which was unusually slow in this Linux setup (Docker on a Mac). On macOS, `FastAlloc` was the fastest in the same test.
- **Speed is measured only on an Apple M1 Pro.** The tests also pass on Intel/AMD Linux, but its speed there has not been measured.
- **No Windows support** for `FastAlloc`. `Heap` and `FreeList` do not depend on the operating system.
- **A program that goes quiet all at once can hold on to unused memory.** Running threads also clean up for sleeping ones, and the last thread to exit does so too. But if all threads go to sleep together, their last unused memory stays, unless you call `clean_in_background()` at the start. Each thread can also hold up to 1.5 MiB of other threads' blocks.
- **After `fork()` in a multi-threaded program**, the child should only call `exec`. Most allocators have this limit.

[`CHECKLIST.md`](CHECKLIST.md) lists what is done and what is left.

## How it is tested

Every change is tested on GitHub, on Linux (Intel/AMD and ARM), macOS (ARM) and Windows (without `FastAlloc`), and with Rust 1.88, the oldest supported version.

- **Stress tests** fill memory with known patterns across many threads and check that nothing is overwritten.
- **ThreadSanitizer** found no data races in the allocator. It does find them in a copy that was broken on purpose.
- **AddressSanitizer** found no memory errors on Linux.
- **Miri**, which checks for undefined behavior, found none in `FreeList`. It cannot run `FastAlloc`.
- **The examples in this README** are compiled and run with the tests.

## Contributing

Bug reports, test results from other machines and pull requests are welcome. Before sending a change, run:

```bash
cargo test
```

```bash
cargo test --release --features hardened
```

```bash
cargo clippy --all-targets -- -D warnings
```

The pictures are drawn by a script. If you change the benchmark numbers in it, redraw them with `node scripts/images.mjs`.

## License

Use it under either the [MIT license](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE), whichever you prefer. Unless you say otherwise, anything you contribute is offered under both.
