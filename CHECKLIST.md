# Checklist

## Done

### Basic allocator (`FreeList`, `Heap`)
- [x] First-fit free list with splitting and merging
- [x] Any alignment, with the skipped gap kept usable
- [x] `no_std` fixed-size heap usable as a global allocator

### Fast allocator (`FastAlloc`)
- [x] One heap per thread, so common allocations need no locks
- [x] Size classes, with a separate free list per page
- [x] Lock-free frees between threads
- [x] Reuse of small blocks freed for other threads
- [x] Heaps of exited threads adopted by new threads
- [x] Separate mappings for requests over 256 KiB, with a cache for reuse
- [x] Growing large buffers on Linux without copying (`mremap`)
- [x] Growing large buffers into cached memory that follows them
- [x] Unused cached memory returned to the OS after about 20 ms
- [x] Empty pages give their memory back after 20 to 40 ms
- [x] Running threads clean up after threads that have exited
- [x] Running threads clean up for sleeping ones, and the last one to exit for all
- [x] Optional background thread that cleans up, also when the program is idle
- [x] Growing buffers get room to grow in place, also with many threads
- [x] Huge pages on Linux only where they do not waste memory
- [x] `trim()` to return unused memory to the OS
- [x] `hardened` feature: invalid pointer and many double free checks in release builds

### Memory reports (`TrackedAlloc`)
- [x] Exact memory use of each group
- [x] The places in the code that use the most memory
- [x] Memory limits that stop an async task

### Testing
- [x] Automatic tests on GitHub for every change
- [x] Linux on Intel/AMD and ARM, and macOS on ARM
- [x] Windows, for `Heap` and `FreeList`
- [x] Rust 1.88, the oldest supported version
- [x] Miri on `FreeList` (it cannot run `FastAlloc`)
- [x] Tests pass in debug, release, `hardened` and `no_std` builds
- [x] Multi-threaded stress tests that check for corrupted memory
- [x] ThreadSanitizer: no data races, and it catches ones added on purpose
- [x] AddressSanitizer (Linux): no memory errors
- [x] Clippy: no warnings
- [x] Benchmarks against mimalloc, jemalloc and the system malloc (`cargo bench`)
- [x] Real programs: Typst, Tokei and ripgrep, with identical output
- [x] A test server: 960,000 requests in a minute per allocator

### Release
- [x] License: MIT or Apache-2.0
- [x] README with diagrams and benchmark charts
- [x] Published on GitHub

## Not done
- [ ] Benchmarks on an Intel/AMD machine
- [ ] Independent benchmarks (mimalloc-bench), including tcmalloc
- [ ] Faster counting when many threads share a group
- [ ] Windows support for `FastAlloc`
- [ ] Publish on crates.io
- [ ] Try it in a real server for days
