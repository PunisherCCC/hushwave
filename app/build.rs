//! Embeds the app icon and version information into hushwave.exe (see
//! `winres.rs`).

use std::path::PathBuf;

#[allow(dead_code)]
#[path = "src/icons.rs"]
mod icons;
mod winres;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=winres.rs");
    println!("cargo:rerun-if-changed=src/icons.rs");
    println!("cargo:rerun-if-env-changed=RC");
    let windows_msvc = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if !windows_msvc {
        return;
    }
    let Some(out) = std::env::var_os("OUT_DIR").map(PathBuf::from) else {
        return;
    };
    let exe = winres::Exe {
        name: "hushwave",
        description: "Hushwave noise cancellation",
        manifest: None,
    };
    match winres::compile(&out, &exe) {
        Ok(res) => println!("cargo:rustc-link-arg-bin=hushwave={}", res.display()),
        Err(e) => println!("cargo:warning=hushwave.exe gets no icon/version resource: {e}"),
    }
}
