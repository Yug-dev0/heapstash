//! Size classes: 8, then steps of 16 up to 128, then 8 steps per doubling. Rounding
//! up therefore wastes at most 12.5% of a block once requests exceed 128 bytes.

use core::alloc::Layout;

/// Requests above this get their own memory mapping.
pub const MAX_SMALL: usize = 128 * 1024;
pub const CLASSES: usize = class_for(MAX_SMALL) + 1;

/// Mapping sizes are multiples of this, which covers every common OS page size.
const LARGE_STEP: usize = 64 * 1024;

const BLOCK_SIZES: [u32; CLASSES] = {
    let mut sizes = [0; CLASSES];
    let mut class = 0;
    while class < CLASSES {
        sizes[class] = match class {
            0 => 8,
            1..=8 => class as u32 * 16,
            _ => {
                let group = (class - 9) / 8; // 0 covers 129..=256, 1 covers 257..=512, ...
                let step = (class - 9) % 8 + 1;
                (128 + 16 * step as u32) << group
            }
        };
        class += 1;
    }
    sizes
};

pub fn block_size(class: usize) -> usize {
    BLOCK_SIZES[class] as usize
}

/// The smallest class that holds `size <= MAX_SMALL` bytes.
#[inline(always)]
pub const fn class_for(size: usize) -> usize {
    if size <= 8 {
        0
    } else if size <= 128 {
        size.div_ceil(16)
    } else {
        let last = size - 1;
        let log = last.ilog2() as usize;
        9 + (log - 7) * 8 + ((last >> (log - 3)) & 7)
    }
}

/// Whether [`small_class`] has a class for `layout`, without working out which.
#[inline(always)]
pub fn is_small(layout: Layout) -> bool {
    layout.size().max(layout.align()) <= MAX_SMALL
}

/// The size class serving `layout`, or `None` if it needs its own mapping.
#[inline(always)]
pub fn small_class(layout: Layout) -> Option<usize> {
    let (size, align) = (layout.size(), layout.align());
    if align <= 8 && size <= MAX_SMALL {
        Some(class_for(size))
    } else {
        aligned_class(size, align)
    }
}

/// Blocks sit at multiples of their size, so a class whose block size is a multiple
/// of `align` is aligned for free. Powers of two always qualify.
fn aligned_class(size: usize, align: usize) -> Option<usize> {
    let size = size.max(align);
    if size > MAX_SMALL {
        return None;
    }
    let mut class = class_for(size);
    while !block_size(class).is_multiple_of(align) {
        class += 1;
    }
    Some(class)
}

/// The mapping length for a large `layout`, or `None` if it is absurdly big. The
/// slack is address space only: the OS does not back pages until they are touched.
pub fn large_len(layout: Layout) -> Option<usize> {
    let size = layout.size().max(LARGE_STEP + 1);
    let step = (1 << ((size - 1).ilog2() - 3)).max(LARGE_STEP);
    size.checked_next_multiple_of(step)
        .filter(|&len| len <= isize::MAX as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_size_gets_the_tightest_class() {
        for size in 0..=MAX_SMALL {
            let class = class_for(size);
            assert!(block_size(class) >= size);
            assert!(class == 0 || block_size(class - 1) < size);
            assert!(size <= 128 || (block_size(class) - size) * 8 <= size);
        }
    }

    #[test]
    fn aligned_classes_are_aligned() {
        for shift in 0..=17 {
            for size in (0..=MAX_SMALL).step_by(61) {
                let class = small_class(Layout::from_size_align(size, 1 << shift).unwrap()).unwrap();
                assert!(block_size(class) >= size);
                assert_eq!(block_size(class) % (1 << shift), 0);
            }
        }
    }

    #[test]
    fn is_small_agrees_with_small_class() {
        for align in (0..=20).map(|shift| 1 << shift) {
            for size in [0, 1, MAX_SMALL - 1, MAX_SMALL, MAX_SMALL + 1, 1 << 30] {
                let layout = Layout::from_size_align(size, align).unwrap();
                assert_eq!(is_small(layout), small_class(layout).is_some());
            }
        }
    }

    #[test]
    fn large_lengths_cover_the_request() {
        for size in [1, MAX_SMALL + 1, 1 << 20, (1 << 20) + 1, 12_345_678, 1 << 40] {
            let len = large_len(Layout::from_size_align(size, 1).unwrap()).unwrap();
            assert!(len >= size && len.is_multiple_of(LARGE_STEP));
        }
        assert_eq!(large_len(Layout::from_size_align(isize::MAX as usize, 1).unwrap()), None);
    }
}
