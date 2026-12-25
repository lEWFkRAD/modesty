//! Linker settings for the `modesty` binary.

use std::env;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let is = |key: &str, want: &str| env::var(key).is_ok_and(|v| v == want);
    if is("CARGO_CFG_TARGET_OS", "linux")
        && is("CARGO_CFG_TARGET_ENV", "gnu")
        && is("CARGO_CFG_TARGET_ARCH", "x86_64")
    {
        // Stores the load-time address table in packed form, about 0.5 MB smaller.
        // Needs glibc 2.36 or later.
        println!("cargo:rustc-link-arg-bins=-Wl,-z,pack-relative-relocs");
    }
}
