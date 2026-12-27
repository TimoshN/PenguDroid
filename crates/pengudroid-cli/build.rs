include!("startup.rs");

fn main() {
    configure_startup("pengudroid", "arm64-tls/reserve.ld");
}
