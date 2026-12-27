include!("../pengudroid-cli/startup.rs");

fn main() {
    configure_startup("pengudroid-gui", "../pengudroid-cli/arm64-tls/reserve.ld");
    slint_build::compile("ui/app.slint").expect("compile ui/app.slint");
}
