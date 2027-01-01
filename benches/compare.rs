//! `cargo bench` runs the comparison in `compare/`. That is a separate package, so
//! that building or testing this crate never compiles the C allocators.
//!
//! To run only some workloads, name part of their titles: cargo bench -- threads

use std::env;
use std::process::{Command, exit};

fn main() {
    let status = Command::new(env!("CARGO"))
        .args(["run", "--release", "--manifest-path"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/compare/Cargo.toml"))
        // jemalloc cannot be built in a path with spaces, which this one may have.
        .arg("--target-dir")
        .arg(env::temp_dir().join("heapstash-compare"))
        .arg("--")
        .args(env::args().skip(1).filter(|arg| arg != "--bench")) // Added by cargo.
        .status()
        .expect("could not start cargo");
    exit(status.code().unwrap_or(1));
}
