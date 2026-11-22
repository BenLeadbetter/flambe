//! Compiles walk.c natively, for the tests to hold the assembled walk to the
//! C walk itself rather than to a port of it.
//!
//! NOTE: nothing but the tests calls the C walk in the host, so the linker
//! leaves it out of every binary that links this crate.

fn main() {
    println!("cargo:rerun-if-changed=src/walk.c");
    println!("cargo:rerun-if-changed=src/c/glib.h");
    cc::Build::new()
        .file("src/walk.c")
        .include("src/c")
        .warnings(true)
        .warnings_into_errors(true)
        .compile("flambe_walk_c");
}
