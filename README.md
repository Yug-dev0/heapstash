<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/banner-dark.svg">
  <img src="docs/images/banner-light.svg" alt="heapstash: a fast memory allocator for Rust, built from scratch" width="880">
</picture>

[![Tests](https://github.com/Yug-dev0/heapstash/actions/workflows/test.yml/badge.svg)](https://github.com/Yug-dev0/heapstash/actions/workflows/test.yml)
![License: MIT or Apache-2.0](https://img.shields.io/badge/license-MIT%20or%20Apache--2.0-257de0)
![Rust 1.88 or newer](https://img.shields.io/badge/rust-1.88%2B-257de0)
![Platforms: macOS and Linux](https://img.shields.io/badge/platforms-macOS%20%7C%20Linux-257de0)

[Quick start](#quick-start) · [Benchmarks](#benchmarks) · [How it works](#how-it-works) · [Limits](#limits) · [Contributing](#contributing)

</div>

Every `Vec`, `String` and `Box` asks a **memory allocator** for space and gives it back later. Programs do this millions of times, so a faster allocator can speed up a whole program without changing the rest of its code. How much depends on the program: [three real ones](#in-real-programs) ran 0–6% faster than with the macOS allocator.

`heapstash` is an allocator for Rust with no C code. It comes in three sizes:

| Type | What it is for | Needs |
|---|---|---|
| **`FastAlloc`** | Multi-threaded programs such as servers | macOS or Linux |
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

## Benchmarks

### In real programs

Three well-known Rust programs, each built with four different allocators. Times are in milliseconds, and lower is better:

| Program | FastAlloc | mimalloc | jemalloc | macOS malloc |
|---|--:|--:|--:|--:|
| [Typst](https://github.com/typst/typst), making a 244-page PDF | **1,926** | 1,986 | 2,004 | 2,049 |
| [Tokei](https://github.com/XAMPPRocky/tokei), counting lines of code | 1,053 | **1,050** | 1,079 | 1,114 |
| [ripgrep](https://github.com/BurntSushi/ripgrep), search with many matches | 890 | 893 | 886 | **882** |
| ripgrep, search with few matches | 824 | 825 | 824 | **819** |

Peak memory in MiB, where lower is also better:

| Program | FastAlloc | mimalloc | jemalloc | macOS malloc |
|---|--:|--:|--:|--:|
| Typst | 690 | 683 | 636 | **635** |
| Tokei | 130 | 157 | 137 | **110** |
| ripgrep, many matches | 39 | 41 | 37 | **31** |
| ripgrep, few matches | 27 | 28 | 26 | **21** |

- **Typst** ran 6% faster than with the macOS allocator, and **Tokei** about 5% faster, though Tokei's times varied a lot between runs.
- **ripgrep** showed no real difference. It spends little of its time allocating.
- **Memory use was 9–26% higher** than with the macOS allocator.
- **The output was identical** with all four allocators.

<details>
<summary><b>How this was measured</b></summary>

Each time is the median of 15 runs on an Apple M1 Pro with macOS, switching between allocators after every run. The versions were Typst 0.15.1, Tokei 15.0.0 and ripgrep 16.0.0. Tokei and ripgrep read the source code of several hundred Rust packages, with more than 22,000 Rust files. Typst compiled a generated document of text, tables and equations. No long-running server has been tested yet.

</details>

### In small tests

These tests do almost nothing except allocate, so the differences are much larger than in a real program. `FastAlloc` is compared with [mimalloc](https://github.com/microsoft/mimalloc), [jemalloc](https://github.com/jemalloc/jemalloc) and the allocator built into each system.

**On macOS** it is the fastest, or within 2% of the fastest, in all nine tests:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/bench-macos-dark.svg">
  <img src="docs/images/bench-macos-light.svg" alt="Bar charts of nine benchmarks on macOS. The same numbers are in the table below." width="880">
</picture>

**On Linux** it is the fastest or tied in five of the nine:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/bench-linux-dark.svg">
  <img src="docs/images/bench-linux-light.svg" alt="Bar charts of nine benchmarks on Linux. The same numbers are in the table below." width="880">
</picture>

Where it loses on Linux:

- **Producer/consumer:** mimalloc takes about 30% less time.
- **Growing one buffer to 16 MiB:** glibc is about 5 times faster.
- **Peak memory:** it uses about 15% more than glibc.
- **Two other tests:** jemalloc is slightly faster at 64-byte blocks and at trading buffers.

<details>
<summary><b>All the numbers, including peak memory</b></summary>

Times are nanoseconds per allocation, or microseconds where marked. Lower is better.

**macOS**

| Test | FastAlloc | mimalloc | jemalloc | macOS malloc |
|---|--:|--:|--:|--:|
| Allocate + free, 64 B | 7.1 | **7.0** | 11.7 | 31.6 |
| Build, then drop 100k blocks | **8.3** | 13.7 | 25.4 | 25.0 |
| Random replace, up to 1 KiB | **21.9** | **21.9** | 27.0 | 103.5 |
| Random replace, up to 64 KiB | **21.4** | 39.0 | 67.1 | 84.9 |
| 8 threads, random replace | **4.5** | 4.7 | 5.0 | 26.0 |
| Producer / consumer | **9.2** | 10.4 | 15.7 | 13.9 |
| 8 threads trading buffers | **5.5** | 24.4 | 5.7 | 31.5 |
| Large buffers, up to 4 MiB | **82.1** | 467 | 249 | 133 |
| Growing a buffer to 16 MiB (µs) | **46.3** | 46.6 | 95.5 | 48.6 |
| Peak memory, 8 threads (MiB) | 228 | 226 | **221** | 493 |

**Linux**

| Test | FastAlloc | mimalloc | jemalloc | glibc malloc |
|---|--:|--:|--:|--:|
| Allocate + free, 64 B | 9.6 | 12.8 | **9.5** | 10.8 |
| Build, then drop 100k blocks | **12.8** | 18.6 | 18.2 | 39.7 |
| Random replace, up to 1 KiB | **22.9** | **22.9** | 26.9 | 39.1 |
| Random replace, up to 64 KiB | **28.6** | 45.0 | 91.8 | 92.7 |
| 8 threads, random replace | **4.4** | 4.8 | 5.1 | 7.2 |
| Producer / consumer | 19.1 | **13.1** | 42.0 | 65.0 |
| 8 threads trading buffers | 7.9 | 25.7 | **7.2** | 48.8 |
| Large buffers, up to 4 MiB | **98.8** | 330 | 288 | 315 |
| Growing a buffer to 16 MiB (µs) | 94.8 | 280.9 | 277.1 | **19.3** |
| Peak memory, 8 threads (MiB) | 243 | 234 | 243 | **211** |

</details>

**Read these with care.** The small tests were written for this project, and `FastAlloc` was tuned using them. Each of their numbers is the median of 7 runs on one Apple M1 Pro, with Linux running in Docker. Part of the lead on large buffers comes from keeping up to 128 MiB of freed memory ready for reuse. Measure your own program before you choose.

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

Requests are rounded up to one of 89 block sizes. Above 128 bytes, rounding wastes at most 12.5% of a block.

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
| [`src/fast/segment.rs`](src/fast/segment.rs) | Segments, pages and blocks |
| [`src/fast/size.rs`](src/fast/size.rs) | Block sizes |
| [`src/fast/cache.rs`](src/fast/cache.rs) | Freed memory kept for reuse |
| [`src/fast/os.rs`](src/fast/os.rs) | Calls to the operating system |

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

## Limits

This is a young project, and it has not been used in production yet. If you need something proven today, use mimalloc or jemalloc.

- **It uses more memory than the system allocator** in most of the tests above.
- **Speed is measured only on an Apple M1 Pro.** The tests also pass on Intel/AMD Linux, but its speed there has not been measured.
- **No Windows support** for `FastAlloc`. `Heap` and `FreeList` do not depend on the operating system.
- **Unused memory is not returned on a timer.** Up to 128 MiB stays cached until you call `trim()`, and each thread can hold up to 1.5 MiB of other threads' blocks.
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
