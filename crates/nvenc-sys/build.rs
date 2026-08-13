use std::{env, path::PathBuf};

fn main() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let header = manifest.join("vendor/nvEncodeAPI.h");
    let stub = manifest.join("vendor/stub");

    println!("cargo:rerun-if-changed={}", header.display());
    println!("cargo:rerun-if-changed={}", stub.display());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=LIBCLANG_PATH");

    // nvEncodeAPI.h pulls in all of <windows.h> when _WIN32 is defined, which
    // would drag the entire Win32 surface through bindgen. Parsing under a
    // non-Windows clang target takes the header's self-contained fallback path
    // (its own GUID / NVENC_RECT definitions) instead. That is layout-identical
    // here, and on x86_64 Windows __stdcall collapses to the single native ABI,
    // so the generated `extern "C"` function pointers are still correct. The
    // stub include directory keeps the parse hermetic under -nostdinc.
    let bindings = bindgen::Builder::default()
        .header(header.to_string_lossy())
        .clang_args([
            "--target=x86_64-unknown-linux-gnu",
            "-nostdinc",
            "-I",
            &stub.to_string_lossy(),
        ])
        .allowlist_type("NV_ENC.*")
        .allowlist_type("NVENC.*")
        .allowlist_type("_NV_ENC.*")
        .allowlist_type("GUID")
        .allowlist_function("NvEncodeAPI.*")
        .allowlist_var("NV_ENC.*")
        .allowlist_var("NVENC.*")
        // The header's codec/profile/preset GUIDs are `static const` values, not
        // DLL exports; leaving them in makes bindgen emit them as symbols to
        // resolve from nvEncodeAPI64.dll, which fails. They are re-declared by
        // hand in lib.rs instead.
        .blocklist_var(".*_GUID")
        .default_enum_style(bindgen::EnumVariation::NewType {
            is_bitfield: false,
            is_global: false,
        })
        .derive_default(true)
        .derive_debug(true)
        .layout_tests(false)
        // We resolve entry points from nvEncodeAPI64.dll at runtime rather than
        // linking nvencodeapi.lib, so the binary still starts with no NVIDIA GPU.
        .dynamic_library_name("NvEncLib")
        .dynamic_link_require_all(false)
        .generate()
        .expect("failed to generate NVENC bindings");

    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("nvenc_bindings.rs");
    bindings
        .write_to_file(&out)
        .expect("failed to write NVENC bindings");
}
