//! Reports on what uses memory.

use core::cmp::Reverse;
use core::fmt;
use std::borrow::ToOwned;
use std::collections::BTreeMap;
use std::format;
use std::string::String;
use std::vec::Vec;

use super::{group, sample, ungrouped};

/// What uses memory, from [`TrackedAlloc::report`](crate::TrackedAlloc::report).
/// `{}` formats it as text. All sizes are in bytes.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Report {
    /// Everything in use, as the program asked for it. This includes the notes of call
    /// stacks, a few KiB each.
    pub total: usize,
    /// The groups, largest first.
    pub groups: Vec<GroupUse>,
    /// The places in the code whose memory is in use, largest first.
    pub places: Vec<Place>,
}

/// All [`Group`](crate::Group)s of one name.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct GroupUse {
    pub name: String,
    /// How many groups have the name.
    pub groups: usize,
    /// What they use together.
    pub bytes: usize,
    /// The most that one of them has used at once.
    pub peak: usize,
}

/// A place in the code that allocated memory which is in use.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Place {
    /// The functions, innermost first, without those of Rust's standard library. At most
    /// three, with the file and line if known.
    pub calls: Vec<String>,
    /// An estimate. It gets better with more memory: a place that uses 200 MiB is usually
    /// off by about 10%, and one that uses less than 2 MiB may be missing. See
    /// [`sample_every`](crate::TrackedAlloc::sample_every).
    pub bytes: usize,
}

pub fn make() -> Report {
    let groups = group::all();
    let total = ungrouped() + groups.iter().map(|group| group.bytes).sum::<usize>();
    let mut places = BTreeMap::<Vec<String>, usize>::new();
    for sample in sample::all() {
        *places.entry(calls(&format!("{}", sample.trace))).or_default() += sample.bytes;
    }
    let mut places: Vec<_> =
        places.into_iter().map(|(calls, bytes)| Place { calls, bytes }).collect();
    places.sort_by_key(|place| Reverse(place.bytes));
    Report { total, groups, places }
}

/// The program's own innermost functions in a formatted backtrace, which has a line
/// `3: name` for each function, and then `at file:line:column` if that is known.
fn calls(trace: &str) -> Vec<String> {
    let mut frames: Vec<(&str, &str)> = Vec::new();
    for line in trace.lines().map(str::trim) {
        if let Some(place) = line.strip_prefix("at ") {
            if let Some(last) = frames.last_mut() {
                last.1 = place.rsplit_once(':').map_or(place, |(line, _column)| line);
            }
        } else if let Some((_, name)) = line.split_once(": ") {
            // Rust marks where a thread's or the program's own code starts.
            if name.contains("__rust_begin_short_backtrace") {
                break;
            }
            frames.push((name, ""));
        }
    }
    frames
        .into_iter()
        // The innermost functions are those that take the sample.
        .skip_while(|&(name, place)| is_library(name, place) || place.contains("src/track/"))
        .filter(|&(name, place)| !is_library(name, place))
        .take(3)
        .map(|(name, place)| match (without_hash(name), place) {
            (name, "") => name.to_owned(),
            (name, place) => format!("{name} ({place})"),
        })
        .collect()
}

/// Whether a function belongs to Rust's standard library or this allocator.
fn is_library(name: &str, place: &str) -> bool {
    // With little debug information, names lack the module, but then the file is known.
    const FOLDERS: [&str; 5] = [
        "/rustc/",
        "/library/std/src/",
        "/library/core/src/",
        "/library/alloc/src/",
        "/hashbrown-",
    ];
    const MODULES: [&str; 6] =
        ["std::", "core::", "alloc::", "hashbrown::", "heapstash::track::", "__"];
    const THIS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/track/");
    if place.starts_with(THIS) || FOLDERS.iter().any(|folder| place.contains(folder)) {
        return true;
    }
    // `<Type as Trait>::function` belongs to the type, and `<T as ...>` to neither.
    let name = name.trim_start_matches(['<', '&', '[']);
    let of_type = name.split(" as ").next().unwrap_or(name);
    !of_type.contains("::") && of_type.len() != name.len()
        || MODULES.iter().any(|module| of_type.starts_with(module))
}

/// Cuts off the `::h0123456789abcdef` that older compilers add.
fn without_hash(name: &str) -> &str {
    match name.rsplit_once("::h") {
        Some((start, hash)) if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => {
            start
        }
        _ => name,
    }
}

/// A size for people.
struct Size(usize);
impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let size = self.0 as f64;
        let text = match self.0 {
            0..1024 => format!("{size} B"),
            1024..0x10_0000 => format!("{:.1} KiB", size / 1024.0),
            0x10_0000..0x4000_0000 => format!("{:.1} MiB", size / 1048576.0),
            _ => format!("{:.2} GiB", size / 1073741824.0),
        };
        f.pad(&text)
    }
}

impl fmt::Display for Report {
    /// Shows at most 10 groups and places, or all with `{:#}`.
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let most = if f.alternate() { usize::MAX } else { 10 };
        writeln!(f, "{} in use", Size(self.total))?;
        if !self.groups.is_empty() {
            writeln!(f, "\nBy group:")?;
        }
        for group in self.groups.iter().take(most) {
            write!(f, "{:>12}  {}", Size(group.bytes), group.name)?;
            match group.groups {
                1 => writeln!(f, " (at most {})", Size(group.peak))?,
                n => writeln!(f, " ({n} groups, at most {} each)", Size(group.peak))?,
            }
        }
        if !self.places.is_empty() {
            writeln!(f, "\nBy place (estimated):")?;
        }
        for place in self.places.iter().take(most) {
            let first = place.calls.first().map_or("unknown", String::as_str);
            writeln!(f, "{:>12}  {first}", Size(place.bytes))?;
            for call in place.calls.iter().skip(1) {
                writeln!(f, "{:>12}  called by {call}", "")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_programs_own_functions() {
        let trace = "   0: std::backtrace::Backtrace::create
             at /rustc/abc/library/std/src/backtrace.rs:331:13
   1: <heapstash::track::TrackedAlloc as core::alloc::global::GlobalAlloc>::alloc
   2: <T as alloc::slice::hack::ConvertVec>::to_vec
   3: <alloc::vec::Vec<T> as core::clone::Clone>::clone
   4: <shop::Cart as core::clone::Clone>::clone::h0123456789abcdef
             at ./src/cart.rs:12:5
   5: core::ops::function::FnOnce::call_once
   6: shop::serve
   7: std::sys::backtrace::__rust_begin_short_backtrace
   8: shop::start";
        let found = calls(trace);
        assert_eq!(
            found,
            ["<shop::Cart as core::clone::Clone>::clone (./src/cart.rs:12)", "shop::serve"]
        );
    }

    #[test]
    fn names_without_modules_work_too() {
        let trace = "   0: create
             at /rustc/abc/library/std/src/backtrace.rs:331:13
   1: take
             at /home/me/.cargo/git/checkouts/heapstash-1/src/track/sample.rs:35:26
   2: alloc
             at /home/me/.cargo/git/checkouts/heapstash-1/src/track/mod.rs:240:18
   3: with_capacity_in<u8, alloc::alloc::Global>
             at /rustc/abc/library/alloc/src/raw_vec/mod.rs:190:20
   4: {closure#0}
             at ./src/main.rs:12:29
   5: from_iter<alloc::vec::Vec<u8>>
             at /rustc/abc/library/alloc/src/vec/mod.rs:100:5
   6: load_images
             at ./src/main.rs:12:40";
        assert_eq!(
            calls(trace),
            ["{closure#0} (./src/main.rs:12)", "load_images (./src/main.rs:12)"]
        );
    }

    #[test]
    fn sizes_are_readable() {
        let text = [0, 1023, 1536, 5 << 20, 3 << 30].map(|size| format!("{}", Size(size)));
        assert_eq!(text, ["0 B", "1023 B", "1.5 KiB", "5.0 MiB", "3.00 GiB"]);
    }
}
