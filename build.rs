fn main() {
    let windows_msvc = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if windows_msvc {
        // Optimus/Enduro laptops (e.g. RTX 3050 Ti + iGPU): exporting these symbols asks the
        // driver to run the whole process, including gpui's DirectX window, on the discrete GPU.
        println!("cargo:rustc-link-arg-bins=/EXPORT:NvOptimusEnablement");
        println!("cargo:rustc-link-arg-bins=/EXPORT:AmdPowerXpressRequestHighPerformance");
    }
    build_link();
}

/// Ableton Link is header-only C++ plus a small C wrapper (`abl_link`); compile the wrapper
/// directly instead of going through Link's CMake build.
fn build_link() {
    let root = std::path::Path::new("third_party/link");
    println!("cargo:rerun-if-changed=third_party/link/abl_link/src/abl_link.cpp");
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .file(root.join("abl_link/src/abl_link.cpp"))
        .include(root.join("include"))
        .include(root.join("abl_link/include"))
        .include(root.join("asio/include"))
        .warnings(false);
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("windows") => {
            build
                .define("LINK_PLATFORM_WINDOWS", "1")
                .define("_WIN32_WINNT", "0x0A00")
                .define("NOMINMAX", None)
                .define("WIN32_LEAN_AND_MEAN", None)
                .flag_if_supported("/std:c++17")
                .flag_if_supported("/EHsc");
            for lib in ["ws2_32", "iphlpapi", "winmm"] {
                println!("cargo:rustc-link-lib={lib}");
            }
        }
        Ok("macos") => {
            build.define("LINK_PLATFORM_MACOSX", "1").define("LINK_PLATFORM_UNIX", "1").flag("-std=c++17");
        }
        _ => {
            build.define("LINK_PLATFORM_LINUX", "1").define("LINK_PLATFORM_UNIX", "1").flag("-std=c++17");
            println!("cargo:rustc-link-lib=atomic");
        }
    }
    build.compile("abl_link");
}
