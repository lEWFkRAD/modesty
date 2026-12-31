//! Linker settings for the `modesty` binary.

use std::env;

/// What Windows shows for the program: its name, version, maker and icon.
#[cfg(windows)]
fn describe_to_windows(description: &str) {
    let icon = "../../desktop/icon.ico";
    println!("cargo:rerun-if-changed={icon}");
    let done = winresource::WindowsResource::new()
        .set_icon(icon)
        .set("ProductName", "Modesty")
        .set("FileDescription", description)
        .set("CompanyName", "Onyx Intelligence Systems LLC")
        .set(
            "LegalCopyright",
            "Copyright 2026 Onyx Intelligence Systems LLC. All rights reserved.",
        )
        .compile();
    // Needs the Windows SDK. A build without it still works; the release script insists on it.
    if let Err(e) = done {
        println!("cargo:warning=the program gets no name or icon in Windows: {e}");
    }
}

fn main() {
    #[cfg(windows)]
    describe_to_windows("Modesty server and command line");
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
