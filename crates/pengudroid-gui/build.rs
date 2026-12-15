include!("../pengudroid-cli/arm64-tls/link.rs");

fn main() {
    reserve_bionic_tls("pengudroid-gui", "../pengudroid-cli/arm64-tls/reserve.ld");
    slint_build::compile("ui/app.slint").expect("compile ui/app.slint");
}
