//! Builds the VST3 shim when Steinberg's VST3 SDK is available.
//!
//! The SDK is looked for in `VST3_SDK_DIR`, then `third_party/vst3sdk` at
//! the repository root (`scripts/fetch-vst3-sdk.sh` puts it there). Without
//! it the host builds with CLAP only, and says so when asked for VST3.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_vst3)");
    println!("cargo:rerun-if-env-changed=VST3_SDK_DIR");
    println!("cargo:rerun-if-changed=vst3-shim");
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let sdk = std::env::var_os("VST3_SDK_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("../../third_party/vst3sdk"));
    println!("cargo:rerun-if-changed={}", sdk.display());
    if !sdk.join("pluginterfaces/vst/ivstcomponent.h").is_file() {
        println!(
            "cargo:warning=VST3 SDK not found at {} (set VST3_SDK_DIR or run scripts/fetch-vst3-sdk.sh); building with CLAP only",
            sdk.display()
        );
        return;
    }
    build_shim(&manifest, &sdk);
    println!("cargo:rustc-cfg=has_vst3");
}

fn build_shim(manifest: &Path, sdk: &Path) {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap();
    let mut b = cc::Build::new();
    b.cpp(true)
        .std("c++17")
        .include(sdk)
        .warnings(false)
        .define("RELEASE", "1")
        .file(manifest.join("vst3-shim/shim.cpp"));
    for f in [
        "pluginterfaces/base/conststringtable.cpp",
        "pluginterfaces/base/coreiids.cpp",
        "pluginterfaces/base/funknown.cpp",
        "pluginterfaces/base/ustring.cpp",
        "public.sdk/source/common/commonstringconvert.cpp",
        "public.sdk/source/vst/hosting/hostclasses.cpp",
        "public.sdk/source/vst/hosting/module.cpp",
        "public.sdk/source/vst/hosting/parameterchanges.cpp",
        "public.sdk/source/vst/hosting/pluginterfacesupport.cpp",
        "public.sdk/source/vst/hosting/eventlist.cpp",
        "public.sdk/source/vst/utility/stringconvert.cpp",
        "public.sdk/source/vst/vstinitiids.cpp",
    ] {
        b.file(sdk.join(f));
    }
    match target_os.as_str() {
        "macos" => {
            b.file(sdk.join("public.sdk/source/vst/hosting/module_mac.mm"))
                .flag("-fobjc-arc");
            println!("cargo:rustc-link-lib=framework=CoreFoundation");
            println!("cargo:rustc-link-lib=framework=Foundation");
        }
        "windows" => {
            b.file(sdk.join("public.sdk/source/vst/hosting/module_win32.cpp"))
                .define("UNICODE", None)
                .define("_UNICODE", None)
                .flag_if_supported("/utf-8");
            println!("cargo:rustc-link-lib=ole32");
            println!("cargo:rustc-link-lib=shell32");
        }
        _ => {
            b.file(sdk.join("public.sdk/source/vst/hosting/module_linux.cpp"));
            println!("cargo:rustc-link-lib=dl");
        }
    }
    b.compile("cdaw_vst3_shim");
}
