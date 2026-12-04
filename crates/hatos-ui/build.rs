fn main() {
    // Musl provides dlopen in libc; the unused softbuffer Wayland backend still links -ldl.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("musl") {
        let out = std::env::var_os("OUT_DIR").expect("OUT_DIR");
        std::fs::write(std::path::Path::new(&out).join("libdl.a"), b"!<arch>\n")
            .expect("write empty libdl archive");
        println!(
            "cargo:rustc-link-search=native={}",
            std::path::Path::new(&out).display()
        );
    }
    slint_build::compile_with_config(
        "ui/main.slint",
        slint_build::CompilerConfiguration::new()
            .embed_resources(slint_build::EmbedResourcesKind::EmbedForSoftwareRenderer),
    )
    .expect("Slint interface must compile");
}
