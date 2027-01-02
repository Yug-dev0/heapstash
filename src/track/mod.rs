//! `TrackedAlloc`, which also knows who uses how much memory.
//!
//! Every block gets a 4-byte tag behind its contents, which says what to do when it is
//! freed: the group it counts towards, and whether `sample` noted where it came from.
//! Since Rust passes the size when freeing, no header is needed to find the tag.

mod group;
mod report;
mod sample;

use core::alloc::{GlobalAlloc, Layout};
use core::cell::Cell;
use core::sync::atomic::{AtomicIsize, AtomicUsize, Ordering::Relaxed};

use crate::FastAlloc;
pub use group::{Group, OverLimit, Watch};
pub use report::{GroupUse, Place, Report};

/// [`FastAlloc`], with reports on what uses the memory, and limits for parts of a program.
///
/// ```
/// use heapstash::{Group, TrackedAlloc};
///
/// #[global_allocator]
/// static ALLOC: TrackedAlloc = TrackedAlloc;
///
/// let images = Group::new("images");
/// let pixels = images.scope(|| vec![0u8; 1_000_000]);
/// assert_eq!(images.used(), 1_000_000);
/// println!("{}", ALLOC.report());
/// drop(pixels);
/// assert_eq!(images.used(), 0);
/// ```
///
/// To find the places in the code that use the most memory, it notes the call stack about
/// once per 2 MiB allocated by a thread. Reports name functions, and also lines if the
/// program has debug information (`debug = "line-tables-only"` in the Cargo profile).
///
/// Each allocation takes 4 to 7 more bytes than with `FastAlloc`, and about twice the time.
/// Groups that many threads use at once cost more, since these share a counter.
#[derive(Clone, Copy, Debug, Default)]
pub struct TrackedAlloc;

impl TrackedAlloc {
    /// What uses memory now. Looking up the names of functions can take a while, but
    /// other threads can go on meanwhile.
    pub fn report(&self) -> Report {
        without_samples(report::make)
    }

    /// Sets how many bytes a thread allocates, on average, between two notes of its call
    /// stack. Less is more precise, but slower. 0 stops taking notes. Each thread heeds
    /// this from its next note on.
    pub fn sample_every(&self, bytes: usize) {
        sample::INTERVAL.store(bytes, Relaxed);
    }

    /// The same as [`FastAlloc::trim`].
    pub fn trim(&self) {
        FastAlloc.trim();
    }

    /// The same as [`FastAlloc::clean_in_background`].
    pub fn clean_in_background(&self) -> std::io::Result<()> {
        FastAlloc.clean_in_background()
    }

    /// The same as [`FastAlloc::mapped_bytes`].
    pub fn mapped_bytes(&self) -> usize {
        FastAlloc.mapped_bytes()
    }
}

/// The group a block belongs to, or 0. The top bit says whether the block was sampled.
type Tag = u32;
const SAMPLED: Tag = 1 << 31;
const TAG: usize = size_of::<Tag>();

/// What a thread needs to know. It has no destructor, so it always stays usable.
struct Local {
    /// The group that new blocks belong to, or 0.
    group: Cell<u32>,
    /// Bytes left to allocate until the next sample.
    left: Cell<isize>,
    /// The bytes between the last sample and the next.
    step: Cell<isize>,
    /// Where to count blocks without a group. 0 until the first sample is planned.
    shard: Cell<usize>,
    random: Cell<u64>,
}

std::thread_local! {
    static LOCAL: Local = const {
        Local {
            group: Cell::new(0),
            left: Cell::new(0),
            step: Cell::new(0),
            shard: Cell::new(0),
            random: Cell::new(0),
        }
    };
}

/// Runs `f` without taking samples of what it allocates, or counting that towards the
/// current group.
fn without_samples<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(isize, u32);
    impl Drop for Restore {
        fn drop(&mut self) {
            LOCAL.with(|local| {
                local.left.set(self.0);
                local.group.set(self.1);
            });
        }
    }
    // Nobody allocates so much that the next sample is due.
    let _restore =
        LOCAL.with(|local| Restore(local.left.replace(isize::MAX), local.group.replace(0)));
    f()
}

/// Bytes in blocks without a group. Split up, so that threads do not slow each other
/// down. A block may be freed by another thread, so only the sum means something.
#[repr(align(128))]
struct Shard(AtomicIsize);
static UNGROUPED: [Shard; 64] = [const { Shard(AtomicIsize::new(0)) }; 64];

fn ungrouped() -> usize {
    UNGROUPED.iter().map(|shard| shard.0.load(Relaxed)).sum::<isize>().max(0) as usize
}

impl Local {
    /// Counts a new block of `size` bytes at `p`, and returns its tag.
    #[inline]
    fn count(&self, p: *mut u8, size: usize, group: u32) -> Tag {
        let left = self.left.get() - size as isize;
        self.left.set(left);
        let sampled = left < 0 && self.sample(p, size);
        self.add(group, size);
        group | if sampled { SAMPLED } else { 0 }
    }

    #[inline]
    fn add(&self, group: u32, size: usize) {
        if group == 0 {
            UNGROUPED[self.shard.get()].0.fetch_add(size as isize, Relaxed);
        } else {
            group::add(group, size);
        }
    }

    #[inline]
    fn subtract(&self, group: u32, size: usize) {
        if group == 0 {
            UNGROUPED[self.shard.get()].0.fetch_sub(size as isize, Relaxed);
        } else {
            group::subtract(group, size);
        }
    }

    /// Takes a sample that stands for all bytes since the last one, and plans the next.
    #[cold]
    #[inline(never)]
    fn sample(&self, p: *mut u8, size: usize) -> bool {
        let first = self.random.get() == 0;
        if first {
            static THREADS: AtomicUsize = AtomicUsize::new(1);
            let id = THREADS.fetch_add(1, Relaxed);
            self.shard.set(id % UNGROUPED.len());
            self.random.set((id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        }
        let passed = (self.step.get() - self.left.get()).max(0) as usize;
        let interval = sample::INTERVAL.load(Relaxed).min(1 << 60) as u64;
        // A random distance, so that regular patterns do not hide anything.
        let mut x = self.random.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.random.set(x);
        let step = if interval == 0 { 1 << 20 } else { 1 + x % (2 * interval) } as isize;
        self.step.set(step);
        self.left.set(step);
        // A thread's first block tells little about what it allocates, unless it is big.
        if interval == 0 || (first && (size as u64) < interval) {
            return false;
        }
        without_samples(|| sample::take(p, passed.max(size)));
        true
    }
}

/// The layout with room for the tag, and where that is.
#[inline(always)]
fn with_tag(layout: Layout) -> Option<(Layout, usize)> {
    let at = layout.size().checked_next_multiple_of(TAG)?;
    let layout = Layout::from_size_align(at.checked_add(TAG)?, layout.align().max(TAG)).ok()?;
    Some((layout, at))
}

/// Like [`with_tag`], for a layout that was allocated with one.
///
/// # Safety
/// `with_tag(layout)` must have succeeded before.
#[inline(always)]
unsafe fn tagged(layout: Layout) -> (Layout, usize) {
    let at = layout.size().next_multiple_of(TAG);
    // SAFETY: guaranteed by the caller.
    (unsafe { Layout::from_size_align_unchecked(at + TAG, layout.align().max(TAG)) }, at)
}

/// Counts a new block, unless it is null, and writes its tag at offset `at`.
///
/// # Safety
/// `p` must be null or valid for writes, up to and including the tag.
#[inline(always)]
unsafe fn finish(p: *mut u8, size: usize, at: usize) -> *mut u8 {
    if !p.is_null() {
        let tag = LOCAL.with(|local| local.count(p, size, local.group.get()));
        // SAFETY: guaranteed by the caller. The block is at least aligned for a tag.
        unsafe { p.add(at).cast::<Tag>().write(tag) };
    }
    p
}

// SAFETY: `FastAlloc` does the work, with a layout that is a little larger.
unsafe impl GlobalAlloc for TrackedAlloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let Some((full, at)) = with_tag(layout) else { return core::ptr::null_mut() };
        // SAFETY: the larger layout has room for the tag.
        unsafe { finish(FastAlloc.alloc(full), layout.size(), at) }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let Some((full, at)) = with_tag(layout) else { return core::ptr::null_mut() };
        // SAFETY: the larger layout has room for the tag.
        unsafe { finish(FastAlloc.alloc_zeroed(full), layout.size(), at) }
    }

    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        // SAFETY: the caller guarantees that the block came from here with `layout`.
        unsafe {
            let (full, at) = tagged(layout);
            let tag = p.add(at).cast::<Tag>().read();
            if tag & SAMPLED != 0 {
                // Before freeing, since another thread may then get the same address.
                drop(sample::remove(p));
            }
            LOCAL.with(|local| local.subtract(tag & !SAMPLED, layout.size()));
            FastAlloc.dealloc(p, full);
        }
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller guarantees that the block came from here with `layout`, and
        // that `new_size` is valid for the alignment.
        unsafe {
            let new_layout = Layout::from_size_align_unchecked(new_size, layout.align());
            let Some((new_full, new_at)) = with_tag(new_layout) else {
                return core::ptr::null_mut();
            };
            let (full, at) = tagged(layout);
            let tag = p.add(at).cast::<Tag>().read();
            let sample = if tag & SAMPLED != 0 { sample::remove(p) } else { None };
            let new = FastAlloc.realloc(p, full, new_full.size());
            if new.is_null() {
                if let Some(sample) = sample {
                    sample::put(p, sample);
                }
                return new;
            }
            drop(sample);
            // It stays in its group, whichever part of the program makes it grow.
            let group = tag & !SAMPLED;
            let tag = LOCAL.with(|local| {
                let tag = local.count(new, new_size, group);
                local.subtract(group, layout.size());
                tag
            });
            new.add(new_at).cast::<Tag>().write(tag);
            new
        }
    }
}
