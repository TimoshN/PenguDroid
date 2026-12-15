pub fn reserve_bionic_tls(binary: &str, script: &str) {
    let target = |var| std::env::var(var).unwrap_or_default();
    if target("CARGO_CFG_TARGET_OS") == "linux"
        && target("CARGO_CFG_TARGET_ENV") == "gnu"
        && target("CARGO_CFG_TARGET_ARCH") == "aarch64"
    {
        let manifest_dir = target("CARGO_MANIFEST_DIR");
        let script = std::path::Path::new(&manifest_dir).join(script);
        println!("cargo:rerun-if-changed={}", script.display());
        println!("cargo:rustc-link-arg-bin={binary}=-Wl,-T,{}", script.display());
    }
}
