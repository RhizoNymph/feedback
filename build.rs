fn main() {
    // Optimus/Enduro laptops (e.g. RTX 3050 Ti + iGPU): exporting these symbols asks the
    // driver to run the whole process, including gpui's DirectX window, on the discrete GPU.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bins=/EXPORT:NvOptimusEnablement");
        println!("cargo:rustc-link-arg-bins=/EXPORT:AmdPowerXpressRequestHighPerformance");
    }
}
