include!("../arm64-tls/reserve.rs");
#[cfg(pengudroid_armv7_start)]
core::arch::global_asm!(include_str!("../armv7-start.S"), options(raw));

fn main() {
    // Restore the default SIGPIPE disposition: Rust ignores it, which turns a
    // closed stdout (e.g. `pengudroid ... | head`) into a panic.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let mut args: Vec<String> = std::env::args().collect();
    // The Aurora Qt host uses the same invocation for CLI-only packages
    // and for packages shipping the GUI binary as their runtime entry point.
    if args.get(1).is_some_and(|arg| arg == "--cli") {
        args.remove(1);
    }
    std::process::exit(pengudroid_cli::real_main(&args));
}
