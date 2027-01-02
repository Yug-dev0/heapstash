//! Notes of where memory was allocated, for a small share of all blocks.

use core::sync::atomic::AtomicUsize;
use std::backtrace::Backtrace;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::vec::Vec;

use super::without_samples;

/// The average number of bytes between two samples, or 0 for none.
pub static INTERVAL: AtomicUsize = AtomicUsize::new(2 * 1024 * 1024);

#[derive(Clone)]
pub struct Sample {
    /// How many allocated bytes the sample stands for.
    pub bytes: usize,
    pub trace: Arc<Backtrace>,
}

/// The sampled blocks in use, by address. Split up, so that threads rarely wait.
///
/// Whoever holds one of these locks must not allocate or free sampled blocks, since that
/// takes them too. `without_samples` takes care of it.
static SAMPLES: [Mutex<BTreeMap<usize, Sample>>; 16] = [const { Mutex::new(BTreeMap::new()) }; 16];

fn samples(p: *mut u8) -> MutexGuard<'static, BTreeMap<usize, Sample>> {
    let hash = p.addr().wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 60;
    SAMPLES[hash].lock().unwrap_or_else(PoisonError::into_inner)
}

/// Notes the call stack that leads here. Must run inside [`without_samples`].
pub fn take(p: *mut u8, bytes: usize) {
    // This does not look up any names yet, which takes much longer.
    let trace = Arc::new(Backtrace::force_capture());
    samples(p).insert(p.addr(), Sample { bytes, trace });
}

#[cold]
pub fn remove(p: *mut u8) -> Option<Sample> {
    without_samples(|| samples(p).remove(&p.addr()))
}

/// Puts back what [`remove`] returned.
#[cold]
pub fn put(p: *mut u8, sample: Sample) {
    without_samples(|| samples(p).insert(p.addr(), sample));
}

/// All current samples. Must run inside [`without_samples`].
pub fn all() -> Vec<Sample> {
    let mut all = Vec::new();
    for samples in &SAMPLES {
        let samples = samples.lock().unwrap_or_else(PoisonError::into_inner);
        all.extend(samples.values().cloned());
    }
    all
}
