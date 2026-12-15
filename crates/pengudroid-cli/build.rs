include!("arm64-tls/link.rs");

fn main() {
    reserve_bionic_tls("pengudroid", "arm64-tls/reserve.ld");
}
