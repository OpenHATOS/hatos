fn main() {
    // HATOS: reduced from upstream's build.rs, which also probed for Zig for the
    // optional `zlob` feature that HATOS removes (it is a C library).
    println!("cargo::rustc-check-cfg=cfg(stress)");
    println!("cargo::rustc-check-cfg=cfg(rescan_stats)");
    if std::env::var("DEBUG").is_ok_and(|debug| debug != "false")
        || std::env::var("CARGO_FEATURE_RESCAN_STATS").is_ok()
    {
        println!("cargo::rustc-cfg=rescan_stats");
    }
}
