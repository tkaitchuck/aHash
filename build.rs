#![deny(warnings)]

use std::env;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-check-cfg=cfg(fuzzing)");
    let arch = env::var("CARGO_CFG_TARGET_ARCH").expect("CARGO_CFG_TARGET_ARCH was not set");
    println!("cargo:rustc-check-cfg=cfg(folded_multiply)");
    if arch.eq_ignore_ascii_case("x86_64")
        || arch.eq_ignore_ascii_case("aarch64")
        || arch.eq_ignore_ascii_case("mips64")
        || arch.eq_ignore_ascii_case("powerpc64")
        || arch.eq_ignore_ascii_case("riscv64")
        || arch.eq_ignore_ascii_case("s390x")
    {
        println!("cargo:rustc-cfg=folded_multiply");
    }
    // `atomic_cas` is set when pointer sized atomic compare-and-swap is available, natively or from `portable-atomic`.
    // Without it there is no `set_random_source`, and `RandomState::new` uses a counter with only atomic loads and stores.
    println!("cargo:rustc-check-cfg=cfg(atomic_cas)");
    let has_atomic = env::var("CARGO_CFG_TARGET_HAS_ATOMIC").unwrap_or_default();
    if has_atomic.split(',').any(|width| width == "ptr") || env::var_os("CARGO_FEATURE_ATOMIC_POLYFILL").is_some() {
        println!("cargo:rustc-cfg=atomic_cas");
    }
    let features = env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
    let enabled = |feature: &str| features.split(',').any(|f| f == feature);
    // `aes_hash` is set when the AES hasher is used, so this is the only place that decides it. The ARM intrinsics
    // are nightly only, so they need the `nightly-arm-aes` feature. Miri does not run the AES intrinsics.
    println!("cargo:rustc-check-cfg=cfg(aes_hash)");
    let nightly_arm_aes = env::var_os("CARGO_FEATURE_NIGHTLY_ARM_AES").is_some();
    let aes_hash = env::var_os("CARGO_CFG_MIRI").is_none()
        && enabled("aes")
        && match arch.as_str() {
            "x86" | "x86_64" | "aarch64" => true,
            "arm" => nightly_arm_aes,
            _ => false,
        };
    if aes_hash {
        println!("cargo:rustc-cfg=aes_hash");
    }
    // The 256 bit AES instructions can be used if they are enabled.
    println!("cargo:rustc-check-cfg=cfg(vaes)");
    if aes_hash && arch == "x86_64" && enabled("vaes") && enabled("avx2") {
        println!("cargo:rustc-cfg=vaes");
    }
}
