// Link the native Android ABI entry-point support into both runtime binaries.
include!("arm64-tls/link.rs");

fn configure_startup(binary: &str, tls_script: &str) {
    reserve_bionic_tls(binary, tls_script);
    println!("cargo:rustc-check-cfg=cfg(pengudroid_armv7_start)");
    if std::env::var("TARGET").as_deref() == Ok("armv7-unknown-linux-gnueabihf") {
        println!("cargo:rustc-cfg=pengudroid_armv7_start");
        println!("cargo:rustc-link-arg-bin={binary}=-Wl,--wrap=__libc_start_main");
    }
}
