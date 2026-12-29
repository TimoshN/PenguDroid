//! Opt-in loading of prepared Android shared objects from noexec storage.
//!
//! Except for the launcher's explicit original-APK mode, the system loader
//! gets the first attempt. Loading is limited to opt-in directories: the application's
//! private `code_cache`, its per-package XDG cache, or directories listed in
//! PENGUDROID_MEMDL_DIRS. The signed package library directory is excluded.
//! This is a native-class loader (ARM ELF32 or AArch64 ELF64), not an ISA translator.

use std::path::{Path, PathBuf};

pub(crate) fn enabled() -> bool {
    std::env::var("PENGUDROID_MEMDL").is_ok_and(|value| {
        let value = value.trim();
        value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
    })
}

fn path_within_dirs(path: &Path, dirs: &[PathBuf]) -> bool {
    path.is_absolute()
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.contains(".so"))
        && dirs.iter().any(|dir| path.starts_with(dir))
}

fn outside_packaged_library_dir(path: &Path, packaged_lib: Option<&Path>) -> bool {
    !packaged_lib.is_some_and(|dir| path.starts_with(dir))
}

fn allowed_path(path: &Path, originals: Option<&Path>) -> bool {
    if !path.is_absolute() || (originals.is_none() && !enabled()) {
        return false;
    }
    let Ok(path) = std::fs::canonicalize(path) else {
        return false;
    };
    if !path.is_file() {
        return false;
    }
    let packaged_lib = std::env::var_os("PENGUDROID_ART_LIBS")
        .map(PathBuf::from)
        .and_then(|dir| std::fs::canonicalize(dir).ok());
    if !outside_packaged_library_dir(&path, packaged_lib.as_deref()) {
        return false;
    }
    if let Some(root) = originals {
        // Never expand a private APK dependency search via RPATH, other
        // cache directories, symlinks or PENGUDROID_MEMDL_DIRS.
        return path.parent() == Some(root) && path.extension().is_some_and(|ext| ext == "so");
    }
    let mut dirs = Vec::new();
    if let Some(prefix) = std::env::var_os("PENGUDROID_PREFIX") {
        dirs.push(PathBuf::from(prefix).join("code_cache"));
    }
    if let Some(cache) = std::env::var_os("XDG_CACHE_HOME") {
        dirs.push(PathBuf::from(cache));
    }
    if let Some(extra) = std::env::var_os("PENGUDROID_MEMDL_DIRS") {
        dirs.extend(std::env::split_paths(&extra));
    }
    let dirs: Vec<PathBuf> = dirs
        .into_iter()
        .filter_map(|dir| std::fs::canonicalize(dir).ok())
        .collect();
    path_within_dirs(&path, &dirs)
}

/// ART checks this before passing unprepared app DSOs to the shim.
#[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
#[no_mangle]
pub static __pengudroid_original_libs_v1: u8 = 1;

#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(target_arch = "arm")]
mod arm;
#[cfg(target_arch = "arm")]
pub use imp::find_exidx;

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
pub use imp::{close, dl_iterate_phdr, dladdr, dlopen_fallback, dlsym, dlvsym, is_handle, open_original, take_error};

#[cfg(test)]
mod tests {
    use super::{outside_packaged_library_dir, path_within_dirs};
    use std::path::{Path, PathBuf};

    #[test]
    fn package_cache_is_allowed_but_signed_package_libraries_are_excluded() {
        let packaged = Path::new("/usr/share/example.package/lib");
        assert!(!outside_packaged_library_dir(
            Path::new("/usr/share/example.package/lib/libpackaged.so"),
            Some(packaged),
        ));
        assert!(!outside_packaged_library_dir(
            Path::new("/usr/share/example.package/lib/com.example/libprivate.so"),
            Some(packaged),
        ));
        assert!(outside_packaged_library_dir(
            Path::new("/home/user/.cache/example/package/cache/libcache.so"),
            Some(packaged),
        ));
        assert!(outside_packaged_library_dir(
            Path::new("/home/user/.cache/example/package/cache/libcache.so"),
            None,
        ));
    }

    #[test]
    fn only_libraries_below_explicit_directories_are_accepted() {
        let dirs = vec![PathBuf::from("/data/app/code_cache")];
        assert!(path_within_dirs(
            Path::new("/data/app/code_cache/jit/libcache.so"),
            &dirs
        ));
        assert!(path_within_dirs(
            Path::new("/data/app/code_cache/libcache.so.1"),
            &dirs
        ));
        assert!(!path_within_dirs(
            Path::new("/data/app/files/libcache.so"),
            &dirs
        ));
        assert!(!path_within_dirs(
            Path::new("/data/app/code_cache/not-a-library"),
            &dirs
        ));
        assert!(!path_within_dirs(Path::new("libcache.so"), &dirs));
    }
}

#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
mod imp {
    mod versions;

    #[cfg(target_arch = "aarch64")]
    use super::aarch64 as abi;
    use super::allowed_path;
    #[cfg(target_arch = "arm")]
    use super::arm as abi;
    use abi::{Ehdr, Phdr, Rel, Sym};
    use libc::{c_char, c_int, c_void};
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::ffi::{CStr, CString};
    use std::mem::size_of;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};

    const ET_DYN: u16 = 3;
    const PT_LOAD: u32 = 1;
    const PT_DYNAMIC: u32 = 2;
    const PT_TLS: u32 = 7;
    const PF_X: u32 = 1;
    const PF_W: u32 = 2;
    const PF_R: u32 = 4;
    const DT_NEEDED: isize = 1;
    const DT_PLTRELSZ: isize = 2;
    const DT_HASH: isize = 4;
    const DT_STRTAB: isize = 5;
    const DT_SYMTAB: isize = 6;
    const DT_STRSZ: isize = 10;
    const DT_SYMENT: isize = 11;
    const DT_INIT: isize = 12;
    const DT_FINI: isize = 13;
    const DT_SONAME: isize = 14;
    const DT_RPATH: isize = 15;
    const DT_PLTREL: isize = 20;
    const DT_JMPREL: isize = 23;
    const DT_INIT_ARRAY: isize = 25;
    const DT_FINI_ARRAY: isize = 26;
    const DT_INIT_ARRAYSZ: isize = 27;
    const DT_FINI_ARRAYSZ: isize = 28;
    const DT_RUNPATH: isize = 29;
    const DT_FLAGS: isize = 30;
    const DT_FLAGS_1: isize = 0x6fff_fffb;
    const DT_TEXTREL: isize = 22;
    const DT_GNU_HASH: isize = 0x6fff_fef5;
    const SHN_UNDEF: u16 = 0;
    const STB_LOCAL: u8 = 0;
    const STB_WEAK: u8 = 2;
    const STT_TLS: u8 = 6;
    const STT_GNU_IFUNC: u8 = 10;
    const STV_PROTECTED: u8 = 3;
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum Reloc {
        None,
        Absolute,
        Global,
        JumpSlot,
        Relative,
        IRelative,
        TlsModule,
        TlsOffset,
        TlsStatic,
        #[cfg(target_arch = "arm")]
        PcRelative,
        #[cfg(target_arch = "aarch64")]
        Copy,
        #[cfg(target_arch = "aarch64")]
        TlsDesc,
        Unsupported(u32),
    }

    impl Reloc {
        fn is_tls_descriptor(self) -> bool {
            #[cfg(target_arch = "aarch64")]
            {
                self == Self::TlsDesc
            }
            #[cfg(target_arch = "arm")]
            {
                false
            }
        }
    }

    const MAX_NEEDED: usize = 64;

    type Result<T> = std::result::Result<T, String>;

    thread_local! {
        static ERROR: RefCell<CString> = RefCell::new(CString::default());
        static ERROR_PENDING: Cell<bool> = const { Cell::new(false) };
    }

    fn set_error(error: &str) {
        ERROR.with(|slot| {
            let clean = error.replace('\0', "\\0");
            *slot.borrow_mut() = CString::new(clean).unwrap_or_default();
        });
        ERROR_PENDING.with(|pending| pending.set(true));
    }

    pub fn take_error() -> *mut c_char {
        if !ERROR_PENDING.with(|pending| pending.replace(false)) {
            return ptr::null_mut();
        }
        ERROR.with(|slot| slot.borrow().as_ptr() as *mut c_char)
    }

    fn trace(message: impl std::fmt::Display) {
        if std::env::var_os("PENGUDROID_TRACE_DLOPEN").is_some() {
            eprintln!("[pengudroid:memdl] {message}");
        }
    }

    // Explicit, opt-in observation point for platform-loader debugging. It
    // never changes guest bytes, arguments, return values or protection state.
    fn debug_before_constructors(session: &Session, root: &Path) {
        let Some(request) = std::env::var_os("PENGUDROID_DEBUG_MEMDL_STOP") else {
            return;
        };
        if request != "1"
            && root.file_name().is_none_or(|name| name != request)
        {
            return;
        }
        eprintln!(
            "[pengudroid:memdl-debug] pid={} before constructors: {}",
            std::process::id(),
            root.display()
        );
        for obj in &session.objects {
            if !matches!(obj.kind, Kind::Memory) {
                continue;
            }
            eprintln!(
                "[pengudroid:memdl-debug] {} bias={:#x} span={:#x} init={:#x} init_array={:#x}/{:#x}",
                obj.name, obj.bias, obj.span, obj.init, obj.init_array, obj.init_array_size
            );
            if let Some(sym) = obj.export("JNI_OnLoad", None) {
                let value = obj.bias + unsafe { &*sym }.st_value as usize;
                eprintln!("[pengudroid:memdl-debug] {} JNI_OnLoad={value:#x}", obj.name);
            }
        }
        unsafe {
            // Respect the system's debugger permissions, including Yama.
            libc::raise(libc::SIGSTOP);
        }
    }

    #[cfg(target_arch = "aarch64")]
    #[derive(Clone, Copy)]
    enum LazyTarget {
        Direct(usize),
        Resolve {
            session_id: usize,
            requester: usize,
            symbol: usize,
        },
    }

    #[cfg(target_arch = "aarch64")]
    fn lazy_bindings() -> &'static Mutex<HashMap<usize, LazyTarget>> {
        static BINDINGS: OnceLock<Mutex<HashMap<usize, LazyTarget>>> = OnceLock::new();
        BINDINGS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    #[cfg(target_arch = "aarch64")]
    fn active_sessions() -> &'static Mutex<HashMap<usize, usize>> {
        static SESSIONS: OnceLock<Mutex<HashMap<usize, usize>>> = OnceLock::new();
        SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    #[cfg(target_arch = "aarch64")]
    fn next_session_id() -> usize {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(target_arch = "aarch64")]
    #[no_mangle]
    unsafe extern "C" fn __pengudroid_memdl_lazy_resolve(got: *mut usize) -> usize {
        let entry = lazy_bindings()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(got as usize))
            .copied();
        let Some(entry) = entry else {
            libc::_exit(127);
        };
        let target = match entry {
            LazyTarget::Direct(address) => address,
            LazyTarget::Resolve {
                session_id,
                requester,
                symbol,
            } => {
                let session = active_sessions()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&session_id)
                    .copied();
                let Some(session) = session else {
                    libc::_exit(127);
                };
                let session = &*(session as *const Session);
                let resolved = match session.resolve(requester, symbol as *mut Sym) {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        eprintln!("[pengudroid:memdl] lazy resolution failed: {error}");
                        libc::_exit(127);
                    }
                };
                let address = if resolved.ifunc {
                    match session.call_ifunc(resolved.address) {
                        Ok(address) => address,
                        Err(_) => libc::_exit(127),
                    }
                } else {
                    resolved.address
                };
                lazy_bindings()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(got as usize, LazyTarget::Direct(address));
                address
            }
        };
        (&*(got as *const std::sync::atomic::AtomicUsize))
            .store(target, std::sync::atomic::Ordering::Release);
        target
    }

    #[cfg(target_arch = "aarch64")]
    std::arch::global_asm!(
        ".p2align 2",
        ".global __pengudroid_memdl_lazy_trampoline",
        ".hidden __pengudroid_memdl_lazy_trampoline",
        ".type __pengudroid_memdl_lazy_trampoline, %function",
        "__pengudroid_memdl_lazy_trampoline:",
        "sub sp, sp, #224",
        "stp x0, x1, [sp, #0]",
        "stp x2, x3, [sp, #16]",
        "stp x4, x5, [sp, #32]",
        "stp x6, x7, [sp, #48]",
        "str x8, [sp, #64]",
        "str x30, [sp, #72]",
        "stp q0, q1, [sp, #80]",
        "stp q2, q3, [sp, #112]",
        "stp q4, q5, [sp, #144]",
        "stp q6, q7, [sp, #176]",
        "mov x0, x16",
        "bl __pengudroid_memdl_lazy_resolve",
        "mov x9, x0",
        "ldp q0, q1, [sp, #80]",
        "ldp q2, q3, [sp, #112]",
        "ldp q4, q5, [sp, #144]",
        "ldp q6, q7, [sp, #176]",
        "ldr x8, [sp, #64]",
        "ldr x30, [sp, #72]",
        "ldp x0, x1, [sp, #0]",
        "ldp x2, x3, [sp, #16]",
        "ldp x4, x5, [sp, #32]",
        "ldp x6, x7, [sp, #48]",
        "add sp, sp, #224",
        "br x9",
        ".size __pengudroid_memdl_lazy_trampoline, .-__pengudroid_memdl_lazy_trampoline",
    );

    #[cfg(target_arch = "aarch64")]
    unsafe extern "C" {
        fn __pengudroid_memdl_lazy_trampoline();
    }

    struct TlsTemplate {
        size: usize,
        align: usize,
        image: Vec<u8>,
    }

    #[cfg(target_arch = "aarch64")]
    struct TlsDesc {
        module_id: usize,
        offset: usize,
    }

    struct TlsAllocation {
        pointer: *mut u8,
        layout: std::alloc::Layout,
    }

    impl TlsAllocation {
        fn new(template: &TlsTemplate) -> Result<Self> {
            let layout =
                std::alloc::Layout::from_size_align(template.size.max(1), template.align.max(16))
                    .map_err(|_| "invalid TLS layout".to_string())?;
            let pointer = unsafe { std::alloc::alloc_zeroed(layout) };
            if pointer.is_null() {
                return Err("TLS allocation failed".into());
            }
            unsafe {
                std::ptr::copy_nonoverlapping(
                    template.image.as_ptr(),
                    pointer,
                    template.image.len(),
                );
            }
            Ok(Self { pointer, layout })
        }
    }

    impl Drop for TlsAllocation {
        fn drop(&mut self) {
            unsafe { std::alloc::dealloc(self.pointer, self.layout) };
        }
    }

    fn tls_modules() -> &'static Mutex<HashMap<usize, Arc<TlsTemplate>>> {
        static MODULES: OnceLock<Mutex<HashMap<usize, Arc<TlsTemplate>>>> = OnceLock::new();
        MODULES.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn next_tls_module() -> usize {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    thread_local! {
        static TLS_BLOCKS: RefCell<HashMap<usize, TlsAllocation>> = RefCell::new(HashMap::new());
    }

    fn tls_address(module: usize, offset: usize) -> Result<*mut u8> {
        let template = tls_modules()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&module)
            .cloned()
            .ok_or_else(|| format!("unknown TLS module {module}"))?;
        if offset > template.size {
            return Err("TLS offset outside module".into());
        }
        TLS_BLOCKS.with(|blocks| {
            let mut blocks = blocks.borrow_mut();
            if !blocks.contains_key(&module) {
                blocks.insert(module, TlsAllocation::new(&template)?);
            }
            let block = blocks
                .get(&module)
                .ok_or_else(|| "TLS block missing".to_string())?;
            Ok(unsafe { block.pointer.add(offset) })
        })
    }

    #[no_mangle]
    unsafe extern "C" fn __pengudroid_memdl_tls_get_addr(index: *const usize) -> *mut u8 {
        if index.is_null() {
            return ptr::null_mut();
        }
        let module = *index;
        let offset = *index.add(1);
        tls_address(module, offset).unwrap_or(ptr::null_mut())
    }

    #[cfg(target_arch = "aarch64")]
    #[no_mangle]
    unsafe extern "C" fn __pengudroid_memdl_tlsdesc_resolve(got: *const usize) -> usize {
        if got.is_null() {
            libc::_exit(127);
        }
        let descriptor = *got.add(1) as *const TlsDesc;
        if descriptor.is_null() {
            libc::_exit(127);
        }
        let descriptor = &*descriptor;
        let address = match tls_address(descriptor.module_id, descriptor.offset) {
            Ok(address) if !address.is_null() => address,
            _ => libc::_exit(127),
        };
        let thread_pointer: usize;
        std::arch::asm!("mrs {}, tpidr_el0", out(reg) thread_pointer);
        (address as usize).wrapping_sub(thread_pointer)
    }

    #[cfg(target_arch = "aarch64")]
    std::arch::global_asm!(
        ".p2align 2",
        ".global __pengudroid_memdl_tlsdesc_trampoline",
        ".hidden __pengudroid_memdl_tlsdesc_trampoline",
        ".type __pengudroid_memdl_tlsdesc_trampoline, %function",
        "__pengudroid_memdl_tlsdesc_trampoline:",
        "sub sp, sp, #224",
        "stp x1, x2, [sp, #0]",
        "stp x3, x4, [sp, #16]",
        "stp x5, x6, [sp, #32]",
        "stp x7, x8, [sp, #48]",
        "str x30, [sp, #64]",
        "stp q0, q1, [sp, #80]",
        "stp q2, q3, [sp, #112]",
        "stp q4, q5, [sp, #144]",
        "stp q6, q7, [sp, #176]",
        "bl __pengudroid_memdl_tlsdesc_resolve",
        "ldp q0, q1, [sp, #80]",
        "ldp q2, q3, [sp, #112]",
        "ldp q4, q5, [sp, #144]",
        "ldp q6, q7, [sp, #176]",
        "ldr x30, [sp, #64]",
        "ldp x1, x2, [sp, #0]",
        "ldp x3, x4, [sp, #16]",
        "ldp x5, x6, [sp, #32]",
        "ldp x7, x8, [sp, #48]",
        "add sp, sp, #224",
        "ret",
        ".size __pengudroid_memdl_tlsdesc_trampoline, .-__pengudroid_memdl_tlsdesc_trampoline",
    );

    #[cfg(target_arch = "aarch64")]
    unsafe extern "C" {
        fn __pengudroid_memdl_tlsdesc_trampoline();
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Dyn {
        d_tag: isize,
        d_val: usize,
    }

    #[derive(Clone, Copy)]
    enum Kind {
        Memory,
        System(*mut c_void),
    }

    struct Object {
        kind: Kind,
        name: String,
        path: Option<PathBuf>,
        file_name: Option<CString>,
        origin: Option<PathBuf>,
        mapping: *mut u8,
        span: usize,
        bias: usize,
        phdr: Vec<Phdr>,
        dynamic: *mut Dyn,
        dynamic_entries: usize,
        symtab: *mut Sym,
        strtab: *mut c_char,
        strsz: usize,
        symbol_count: usize,
        unhashed_imports: bool,
        exports: HashMap<String, usize>,
        versions: versions::Versions,
        soname: Option<String>,
        rpath: Option<usize>,
        runpath: Option<usize>,
        flags: usize,
        flags_1: usize,
        tls_module: Option<usize>,
        needed: Vec<usize>,
        dependencies: Vec<usize>,
        relr: usize,
        relrsz: usize,
        reloc: usize,
        relocsz: usize,
        relocent: usize,
        jmprel: usize,
        pltrelsz: usize,
        pltrel: usize,
        init: usize,
        init_array: usize,
        init_array_size: usize,
        fini: usize,
        fini_array: usize,
        fini_array_size: usize,
        initialized: AtomicBool,
    }

    // The mappings and dynamic tables are owned by their session.
    unsafe impl Send for Object {}

    impl Object {
        fn mapped<T>(&self, address: usize, bytes: usize, flags: u32) -> Result<*mut T> {
            let start = self
                .bias
                .checked_add(address)
                .ok_or_else(|| "ELF address overflow".to_string())?;
            let valid = self.phdr.iter().any(|p| {
                p.p_type == PT_LOAD
                    && p.p_flags & flags == flags
                    && address
                        .checked_sub(p.p_vaddr as usize)
                        .and_then(|offset| offset.checked_add(bytes))
                        .is_some_and(|end| end <= p.p_memsz as usize)
            });
            if !valid || bytes % size_of::<T>() != 0 || start % std::mem::align_of::<T>() != 0 {
                return Err(format!("{}: invalid ELF range at {address:#x}", self.name));
            }
            Ok(start as *mut T)
        }

        fn table<T>(&self, address: usize, bytes: usize) -> Result<*mut T> {
            self.mapped(address, bytes, PF_R)
        }

        fn relocation_symbol(&self, index: usize) -> Result<*mut Sym> {
            if index == 0 {
                return Ok(ptr::null_mut());
            }
            if index < self.symbol_count {
                return Ok(unsafe { self.symtab.add(index) });
            }
            // With no hashed exports GNU ld can set symoffset to 1 even
            // when .dynsym contains imports. Only accept referenced undefined
            // symbols, bounded by the readable segment and following strtab.
            if self.unhashed_imports {
                let bytes = index.checked_add(1).and_then(|n| n.checked_mul(size_of::<Sym>()))
                    .ok_or_else(|| "symbol index overflow".to_string())?;
                let start = self.symtab as usize;
                if (self.strtab as usize).checked_sub(start).is_some_and(|n| bytes <= n) {
                    let table = self.table::<Sym>(start - self.bias, bytes)?;
                    let sym = unsafe { table.add(index) };
                    if unsafe { (*sym).st_shndx == SHN_UNDEF && (*sym).st_name != 0 } {
                        return Ok(sym);
                    }
                }
            }
            Err(format!("{}: invalid relocation symbol {index}", self.name))
        }

        fn relocation_slot(&self, address: usize) -> Result<*mut usize> {
            self.mapped(address, size_of::<usize>(), PF_W)
        }

        // .tdata can contain relocated pointers. Copy the mapped template
        // after relocation, not the unrelocated bytes in the ELF file.
        fn register_tls(&self) -> Result<()> {
            let Some(module) = self.tls_module else {
                return Ok(());
            };
            let p = self
                .phdr
                .iter()
                .find(|p| p.p_type == PT_TLS && p.p_memsz != 0)
                .ok_or_else(|| "missing PT_TLS".to_string())?;
            let len = p.p_filesz as usize;
            let image = if len == 0 {
                Vec::new()
            } else {
                let start = self.table::<u8>(p.p_vaddr as usize, len)?;
                unsafe { std::slice::from_raw_parts(start, len) }.to_vec()
            };
            let template = TlsTemplate {
                size: p.p_memsz as usize,
                align: p.p_align as usize,
                image,
            };
            tls_modules()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(module, Arc::new(template));
            Ok(())
        }

        // RELR encodes one direct address or a bitmap of the next 31/63
        // native words. Android and standard tags have the same encoding.
        fn relocate_relr(&self) -> Result<()> {
            if self.relrsz == 0 {
                return Ok(());
            }
            let word = size_of::<usize>();
            let entries = self.table::<usize>(self.relr, self.relrsz)?;
            let mut cursor = None;
            let apply = |address| -> Result<()> {
                let slot = self.relocation_slot(address)?;
                unsafe { *slot = (*slot).wrapping_add(self.bias) };
                Ok(())
            };
            for i in 0..self.relrsz / word {
                let value = unsafe { *entries.add(i) };
                if value & 1 == 0 {
                    apply(value)?;
                    cursor = value.checked_add(word);
                } else {
                    let start = cursor.ok_or_else(|| "invalid RELR bitmap".to_string())?;
                    let end = start
                        .checked_add((usize::BITS as usize - 1) * word)
                        .ok_or_else(|| "RELR address overflow".to_string())?;
                    let mut bits = value >> 1;
                    while bits != 0 {
                        apply(start + bits.trailing_zeros() as usize * word)?;
                        bits &= bits - 1;
                    }
                    cursor = Some(end);
                }
            }
            Ok(())
        }

        unsafe fn string(&self, offset: usize) -> Result<&str> {
            if offset >= self.strsz || self.strtab.is_null() {
                return Err(format!("{}: invalid dynamic string offset", self.name));
            }
            let data = std::slice::from_raw_parts(self.strtab.add(offset), self.strsz - offset);
            let bytes = CStr::from_bytes_until_nul(data)
                .map_err(|_| format!("{}: unterminated dynamic string", self.name))?
                .to_bytes();
            std::str::from_utf8(bytes).map_err(|_| format!("{}: non-UTF-8 ELF string", self.name))
        }
    }

    impl Drop for Object {
        fn drop(&mut self) {
            unsafe {
                match self.kind {
                    Kind::Memory => {
                        if !self.mapping.is_null() {
                            libc::munmap(self.mapping.cast(), self.span);
                        }
                    }
                    Kind::System(handle) if !handle.is_null() => {
                        libc::dlclose(handle);
                    }
                    _ => {}
                }
            }
        }
    }

    struct Session {
        originals: Option<PathBuf>,
        #[cfg(target_arch = "aarch64")]
        id: usize,
        objects: Vec<Box<Object>>,
        init_order: Vec<usize>,
        copy_overrides: Mutex<HashMap<String, HashMap<String, usize>>>,
        copy_allocations: RefCell<Vec<*mut c_void>>,
        ifunc_cache: Mutex<HashMap<usize, usize>>,
        #[cfg(target_arch = "aarch64")]
        lazy: bool,
        #[cfg(target_arch = "aarch64")]
        lazy_keys: RefCell<Vec<usize>>,
        #[cfg(target_arch = "aarch64")]
        tls_descs: RefCell<Vec<Box<TlsDesc>>>,
    }

    #[derive(Clone, Copy)]
    struct Resolved {
        address: usize,
        ifunc: bool,
    }

    struct DeferredIfunc {
        destination: *mut usize,
        addend: usize,
        resolver: usize,
    }

    impl Drop for Session {
        fn drop(&mut self) {
            #[cfg(target_arch = "aarch64")]
            active_sessions()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.id);
            for module in self.objects.iter().filter_map(|obj| obj.tls_module) {
                tls_modules()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&module);
                TLS_BLOCKS.with(|blocks| {
                    blocks.borrow_mut().remove(&module);
                });
            }
            #[cfg(target_arch = "aarch64")]
            {
                let mut bindings = lazy_bindings().lock().unwrap_or_else(|e| e.into_inner());
                for key in self.lazy_keys.borrow().iter() {
                    bindings.remove(key);
                }
            }
            for allocation in self.copy_allocations.borrow_mut().drain(..) {
                unsafe { libc::free(allocation) };
            }
        }
    }

    unsafe impl Send for Session {}

    struct Handle {
        session: Box<Session>,
    }

    // After relocation the only changes to a published Handle are the
    // atomic initialization flags and synchronized caches. The metadata
    // remains immutable until the last Arc drops (including
    // the RefCells used only for setup/teardown); lazy bindings and IFUNC
    // caches use their own synchronization. Lookups only read ELF tables.
    unsafe impl Sync for Handle {}

    impl Drop for Handle {
        fn drop(&mut self) {
            // Reverse constructor order, including shared dependencies.
            for &index in self.session.init_order.iter().rev() {
                let obj = &mut self.session.objects[index];
                if !matches!(obj.kind, Kind::Memory) || !obj.initialized.load(Ordering::Acquire) {
                    continue;
                }
                unsafe {
                    if obj.fini_array != 0 {
                        let count = obj.fini_array_size / size_of::<usize>();
                        if let Ok(array) = obj.table::<usize>(obj.fini_array, obj.fini_array_size) {
                            for entry in (0..count).rev() {
                                let function = *array.add(entry);
                                if function != 0 && function != usize::MAX {
                                    let function: extern "C" fn() = std::mem::transmute(function);
                                    function();
                                }
                            }
                        }
                    }
                    if obj.fini != 0 {
                        if let Ok(function) = obj.mapped::<u8>(obj.fini, 1, PF_X) {
                            let function: extern "C" fn() = std::mem::transmute(function);
                            function();
                        }
                    }
                }
            }
        }
    }

    // Each group owns one set of mappings. Each explicitly opened DSO
    // has its own search scope and reference count. Temporary Arc pins for
    // dlsym and unwinding are not dlopen references.
    struct OpenRef {
        group: usize,
        index: usize,
        count: usize,
        nodelete: bool,
    }

    #[derive(Default)]
    struct Registry {
        groups: HashMap<usize, Arc<Handle>>,
        refs: HashMap<usize, OpenRef>,
        loading: HashMap<PathBuf, std::thread::ThreadId>,
    }

    fn handles() -> &'static Mutex<Registry> {
        static HANDLES: OnceLock<Mutex<Registry>> = OnceLock::new();
        HANDLES.get_or_init(|| Mutex::new(Registry::default()))
    }

    impl Registry {
        fn acquire(&mut self, group: usize, index: usize, flags: c_int) -> *mut c_void {
            let obj = &self.groups[&group].session.objects[index];
            let pointer = (&**obj as *const Object).cast_mut().cast::<c_void>();
            let entry = self.refs.entry(pointer as usize).or_insert(OpenRef {
                group,
                index,
                count: 0,
                nodelete: obj.flags_1 & 8 != 0, // DF_1_NODELETE
            });
            entry.count += 1;
            entry.nodelete |= flags & libc::RTLD_NODELETE != 0;
            pointer
        }

        fn find(&self, path: &Path, root: Option<&Path>, soname: Option<&str>) -> Option<(usize, usize)> {
            self.groups.iter().find_map(|(&key, handle)| {
                let session = &handle.session;
                if session.originals.as_deref() != root {
                    return None;
                }
                let index = session.objects.iter().position(|obj| {
                    obj.path.as_deref() == Some(path)
                        || (soname.is_some() && obj.soname.as_deref() == soname)
                })?;
                Some((key, index))
            })
        }
    }

    // Only threads opening the same root wait. No registry lock is held
    // during relocation, constructors, callbacks, or finalization.
    static LOADED: Condvar = Condvar::new();
    struct Loading(PathBuf);

    impl Drop for Loading {
        fn drop(&mut self) {
            handles().lock().unwrap_or_else(|e| e.into_inner()).loading.remove(&self.0);
            LOADED.notify_all();
        }
    }

    pub fn is_handle(handle: *mut c_void) -> bool {
        !handle.is_null()
            && handles().lock().unwrap_or_else(|e| e.into_inner())
                .refs.contains_key(&(handle as usize))
    }

    pub fn close(handle: *mut c_void) -> c_int {
        let mut registry = handles().lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = registry.refs.get_mut(&(handle as usize)).filter(|r| r.count != 0) else {
            drop(registry);
            set_error("invalid anonymous-loader handle");
            return -1;
        };
        entry.count -= 1;
        if entry.count != 0 || entry.nodelete {
            return 0;
        }
        let group = entry.group;
        registry.refs.remove(&(handle as usize));
        if !registry.refs.values().any(|r| r.group == group) {
            let last = registry.groups.remove(&group);
            drop(registry);
            drop(last);
        }
        0
    }

    pub unsafe fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void {
        dlvsym(handle, symbol, ptr::null())
    }

    pub unsafe fn dlvsym(
        handle: *mut c_void,
        symbol: *const c_char,
        version: *const c_char,
    ) -> *mut c_void {
        if handle.is_null() || symbol.is_null() {
            set_error("invalid anonymous-loader symbol lookup");
            return ptr::null_mut();
        }
        let name = CStr::from_ptr(symbol).to_string_lossy().into_owned();
        // A miss falls through to libc::dlsym, which may re-enter our
        // interposer (is_handle). IFUNC resolvers can call the loader too.
        // Pin the mapping, but never hold the registry lock across lookup.
        let (handle, index) = {
            let registry = handles().lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = registry.refs.get(&(handle as usize)) else {
                drop(registry);
                set_error("invalid anonymous-loader handle");
                return ptr::null_mut();
            };
            (Arc::clone(&registry.groups[&entry.group]), entry.index)
        };
        let version = (!version.is_null()).then(|| CStr::from_ptr(version).to_string_lossy());
        match handle.session.lookup_export(index, &name, version.as_deref()) {
            Ok(address) => address,
            Err(error) => {
                set_error(&error);
                ptr::null_mut()
            }
        }
    }

    pub fn dladdr(address: *const c_void, info: *mut libc::Dl_info) -> c_int {
        if address.is_null() || info.is_null() {
            return 0;
        }
        let handles = handles().lock().unwrap_or_else(|e| e.into_inner());
        for handle in handles.groups.values() {
            if unsafe { handle.session.fill_dladdr(address as usize, info) } {
                return 1;
            }
        }
        0
    }

    // ARM EHABI uses an index of 8-byte PREL31 pairs, not .eh_frame.
    // Return the mapped table itself: its entries are relative to their PC.
    #[cfg(target_arch = "arm")]
    pub unsafe fn find_exidx(pc: *mut c_void, count: *mut c_int) -> Option<*mut c_void> {
        if count.is_null() {
            return None;
        }
        let pc = pc as usize & !1;
        let handles = handles().lock().unwrap_or_else(|e| e.into_inner());
        for handle in handles.groups.values() {
            for obj in &handle.session.objects {
                if !matches!(obj.kind, Kind::Memory)
                    || !pc
                        .checked_sub(obj.mapping as usize)
                        .is_some_and(|off| off < obj.span)
                {
                    continue;
                }
                *count = 0;
                if let Some(p) = obj.phdr.iter().find(|p| p.p_type == abi::PT_ARM_EXIDX) {
                    if let Ok(table) = obj.table::<[u32; 2]>(p.p_vaddr as usize, p.p_memsz as usize)
                    {
                        *count = (p.p_memsz / 8) as c_int;
                        return Some(table.cast());
                    }
                }
                return Some(ptr::null_mut());
            }
        }
        None
    }

    type PhdrCallback = unsafe extern "C" fn(
        info: *mut libc::dl_phdr_info,
        size: usize,
        data: *mut c_void,
    ) -> c_int;

    /// Include anonymous modules in the host loader's program-header walk.
    /// C++ personality routines and libunwind locate `.eh_frame` through this
    /// iterator, so omitting these modules prevents the DSO's own catch blocks
    /// from running during unwinding.
    pub unsafe extern "C" fn dl_iterate_phdr(
        callback: Option<PhdrCallback>,
        data: *mut c_void,
    ) -> c_int {
        let Some(callback) = callback else {
            return 0;
        };
        // Pin the mapped segments as well as their headers while arbitrary
        // callbacks run, without blocking reentrant dlclose/dlsym calls.
        let modules: Vec<_> = handles()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .groups.values()
            .cloned()
            .collect();
        let size = size_of::<libc::dl_phdr_info>();
        for handle in modules {
            for obj in &handle.session.objects {
                if !matches!(obj.kind, Kind::Memory) {
                    continue;
                }
                let mut info: libc::dl_phdr_info = std::mem::zeroed();
                info.dlpi_addr = obj.bias as _;
                info.dlpi_name = obj.file_name.as_ref().map_or(c"".as_ptr(), |s| s.as_ptr());
                info.dlpi_phdr = obj.phdr.as_ptr();
                info.dlpi_phnum = obj.phdr.len() as _;
                info.dlpi_tls_modid = obj.tls_module.unwrap_or(0);
                let stop = callback(&mut info, size, data);
                if stop != 0 {
                    return stop;
                }
            }
        }
        // Check anonymous modules first. Their callers are typically C++
        // unwinders; stopping on a match avoids taking the host loader lock in
        // dl_iterate_phdr while another thread is inside dlopen.
        libc::dl_iterate_phdr(Some(callback), data)
    }

    pub unsafe fn dlopen_fallback(filename: *const c_char, flags: c_int) -> *mut c_void {
        if filename.is_null() || !super::enabled() {
            return ptr::null_mut();
        }
        let path = PathBuf::from(CStr::from_ptr(filename).to_string_lossy().into_owned());
        if !allowed_path(&path, None) {
            return ptr::null_mut();
        }
        open(&path, flags, None)
    }

    /// glibc can accept an ELF with Android-only relocation tags but skip
    /// the records. Never run its constructors first, or retry a failed load.
    pub fn open_original(filename: &CStr, flags: c_int) -> Option<*mut c_void> {
        use std::os::unix::ffi::OsStrExt;
        let path = Path::new(std::ffi::OsStr::from_bytes(filename.to_bytes()));
        let root = PathBuf::from(std::env::var_os("PENGUDROID_ORIGINAL_LIB_DIR")?);
        if path.file_name() == Some(path.as_os_str()) {
            // Bare names from the public interposer may also be host requests.
            // Only claim an existing APK module in this namespace.
            let candidate = root.join(path);
            let registry = handles().lock().unwrap_or_else(|e| e.into_inner());
            let (group, index) = registry.find(&candidate, Some(&root), path.to_str())?;
            let loaded = registry.groups[&group].session.objects[index].path.clone()?;
            drop(registry);
            return Some(open(&loaded, flags | libc::RTLD_NOLOAD, Some(root)));
        }
        if !path.is_absolute() || path.parent() != Some(root.as_path()) {
            return None;
        }
        let cache = std::env::var_os("PENGUDROID_PREFIX")
            .and_then(|prefix| std::fs::canonicalize(Path::new(&prefix).join("code_cache")).ok());
        if cache.as_deref() != root.parent() || !allowed_path(path, Some(&root)) {
            set_error("invalid original APK library path");
            return Some(ptr::null_mut());
        }
        Some(open(path, flags, Some(root)))
    }

    fn open(path: &Path, flags: c_int, originals: Option<PathBuf>) -> *mut c_void {
        let owner = std::thread::current().id();
        let _loading = {
            let mut registry = handles().lock().unwrap_or_else(|e| e.into_inner());
            while registry.loading.get(path).is_some_and(|thread| *thread != owner) {
                registry = LOADED.wait(registry).unwrap_or_else(|e| e.into_inner());
            }
            if let Some((group, index)) = registry.find(path, originals.as_deref(), None) {
                return registry.acquire(group, index, flags);
            }
            if flags & libc::RTLD_NOLOAD != 0 || registry.loading.contains_key(path) {
                // First use of dlerror TLS can register a destructor through
                // __cxa_thread_atexit_impl, which itself calls dlsym.
                drop(registry);
                set_error(&format!("library not loaded: {}", path.display()));
                return ptr::null_mut();
            }
            registry.loading.insert(path.to_owned(), owner);
            Loading(path.to_owned())
        };
        match Session::open(
            path,
            flags & libc::RTLD_LAZY != 0 && flags & libc::RTLD_NOW == 0,
            originals,
        ) {
            Ok(session) => {
                let handle = Arc::new(Handle { session });
                let group = Arc::as_ptr(&handle) as usize;
                let pointer = {
                    let mut registry = handles().lock().unwrap_or_else(|e| e.into_inner());
                    registry.groups.insert(group, Arc::clone(&handle));
                    registry.acquire(group, 0, flags)
                };
                debug_before_constructors(&handle.session, path);
                // Constructors may throw/catch or query dladdr. Publish the
                // unwind tables first and hold no loader locks across calls.
                let initialized = crate::during_dlopen(|| {
                    for &index in &handle.session.init_order {
                        handle.session.initialize(index)?;
                    }
                    Ok::<(), String>(())
                });
                if let Err(error) = initialized {
                    let mut registry = handles().lock().unwrap_or_else(|e| e.into_inner());
                    registry.refs.retain(|_, entry| entry.group != group);
                    registry.groups.remove(&group);
                    drop(registry);
                    set_error(&error);
                    return ptr::null_mut();
                }
                trace(format_args!(
                    "loaded {} into anonymous memory",
                    path.display()
                ));
                pointer
            }
            Err(error) => {
                set_error(&error);
                eprintln!("[pengudroid:memdl] {}: {error}", path.display());
                ptr::null_mut()
            }
        }
    }

    fn find_loaded(session: &Session, name: &str) -> Option<usize> {
        let base = Path::new(name).file_name()?.to_str()?;
        session.objects.iter().position(|obj| {
            obj.name == name
                || obj.name == base
                || obj.path.as_deref() == Some(Path::new(name))
                || obj.soname.as_deref() == Some(base)
        })
    }

    fn align_down(value: u64, page: usize) -> Result<usize> {
        usize::try_from(value & !((page as u64) - 1)).map_err(|_| "ELF alignment overflow".into())
    }

    fn align_up(value: u64, page: usize) -> Result<usize> {
        let value = value
            .checked_add((page as u64) - 1)
            .ok_or_else(|| "ELF address overflow".to_string())?;
        align_down(value, page)
    }

    fn expand_origin(entry: &str, origin: &Path) -> PathBuf {
        let origin = origin.to_string_lossy();
        PathBuf::from(entry.replace("$ORIGIN", &origin))
    }

    fn private_dependency(session: &Session, parent: usize, name: &str) -> Option<PathBuf> {
        if name.contains('/') {
            let path = PathBuf::from(name);
            return allowed_path(&path, session.originals.as_deref()).then_some(path);
        }
        let obj = session.objects.get(parent)?;
        let origin = obj.origin.as_ref()?;
        let mut dirs = vec![origin.clone()];
        let dynamic_path = unsafe {
            obj.runpath
                .or(if obj.runpath.is_none() {
                    obj.rpath
                } else {
                    None
                })
                .and_then(|offset| obj.string(offset).ok())
                .map(str::to_owned)
        };
        if let Some(paths) = dynamic_path {
            dirs.extend(
                paths
                    .split(':')
                    .filter(|s| !s.is_empty())
                    .map(|entry| expand_origin(entry, origin)),
            );
        }
        dirs.into_iter()
            .map(|dir| dir.join(name))
            .find(|path| path.is_file() && allowed_path(path, session.originals.as_deref()))
    }

    fn parse_dynamic(obj: &mut Object) -> Result<()> {
        let mut textrel = false;
        let mut hash = None;
        let mut gnu_hash = None;
        let mut soname = None;
        let mut versions = versions::Tags::default();
        let mut symtab = None;
        let mut strtab = None;
        for index in 0..obj.dynamic_entries {
            let d = unsafe { &*obj.dynamic.add(index) };
            let value = d.d_val;
            match d.d_tag {
                0 => break,
                DT_STRTAB => strtab = Some(value),
                DT_STRSZ => obj.strsz = value,
                DT_SYMTAB => symtab = Some(value),
                DT_SYMENT => {
                    if value != size_of::<Sym>() {
                        return Err(format!("{}: invalid DT_SYMENT", obj.name));
                    }
                }
                DT_HASH => hash = Some(value),
                DT_GNU_HASH => gnu_hash = Some(value),
                0x6fff_fff0 => versions.versym = Some(value),
                0x6fff_fffc => versions.verdef = Some(value),
                0x6fff_fffd => versions.verdefnum = value,
                0x6fff_fffe => versions.verneed = Some(value),
                0x6fff_ffff => versions.verneednum = value,
                DT_SONAME => soname = Some(value),
                DT_RPATH => obj.rpath = Some(value),
                DT_RUNPATH => obj.runpath = Some(value),
                DT_FLAGS => obj.flags = value,
                DT_FLAGS_1 => obj.flags_1 = value,
                35 | 0x6fff_e001 => obj.relrsz = value,
                36 | 0x6fff_e000 => obj.relr = value,
                37 | 0x6fff_e003 if value != size_of::<usize>() => {
                    return Err(format!("{}: invalid DT_RELRENT", obj.name));
                }
                abi::DT_RELOC => obj.reloc = value,
                abi::DT_RELOCSZ => obj.relocsz = value,
                abi::DT_RELOCENT => obj.relocent = value,
                tag if matches!(tag, 7 | 17) => {
                    return Err(format!(
                        "{}: wrong relocation format for {}",
                        obj.name,
                        abi::NAME
                    ))
                }
                DT_JMPREL => obj.jmprel = value,
                DT_PLTRELSZ => obj.pltrelsz = value,
                DT_PLTREL => obj.pltrel = value,
                DT_INIT => obj.init = value,
                DT_FINI => obj.fini = value,
                DT_INIT_ARRAY => obj.init_array = value,
                DT_FINI_ARRAY => obj.fini_array = value,
                DT_INIT_ARRAYSZ => obj.init_array_size = value,
                DT_FINI_ARRAYSZ => obj.fini_array_size = value,
                DT_TEXTREL => textrel = true,
                DT_NEEDED => {
                    if obj.needed.len() >= MAX_NEEDED {
                        return Err(format!("{}: too many dependencies", obj.name));
                    }
                    obj.needed.push(value);
                }
                _ => {}
            }
        }
        let Some(strtab) = strtab.filter(|_| obj.strsz != 0) else {
            return Err(format!("{}: dynamic strings are missing", obj.name));
        };
        obj.strtab = obj.table(strtab, obj.strsz)?;
        if let Some(offset) = soname {
            obj.soname = Some(unsafe { obj.string(offset)? }.to_owned());
        }
        // Index exported symbols once. Do not follow unbounded guest hash
        // chains during dlsym/dladdr. GNU bloom words have native ELF width.
        if let Some(address) = symtab {
            obj.symbol_count = if let Some(hash) = hash {
                let header = obj.table::<u32>(hash, 8)?;
                unsafe { *header.add(1) as usize }
            } else if let Some(hash) = gnu_hash {
                let len = obj
                    .phdr
                    .iter()
                    .find_map(|p| {
                        let offset = hash.checked_sub(p.p_vaddr as usize)?;
                        (p.p_type == PT_LOAD && offset < p.p_filesz as usize)
                            .then(|| p.p_filesz as usize - offset)
                    })
                    .ok_or_else(|| format!("{}: invalid GNU hash address", obj.name))?;
                let data = unsafe { std::slice::from_raw_parts(obj.table::<u8>(hash, len)?, len) };
                let count = pengudroid_elf::gnu_hash_symbol_count(data, abi::CLASS == 2)
                    .map_err(|e| format!("{}: {e}", obj.name))?;
                // gnu_hash_symbol_count has validated the header and buckets.
                let first = u32::from_le_bytes(data[4..8].try_into().unwrap());
                obj.unhashed_imports = count == u64::from(first);
                usize::try_from(count).map_err(|_| "symbol count overflow".to_string())?
            } else {
                return Err(format!("{}: no dynamic symbol hash", obj.name));
            };
            let bytes = obj
                .symbol_count
                .checked_mul(size_of::<Sym>())
                .ok_or_else(|| "symbol table size overflow".to_string())?;
            obj.symtab = obj.table(address, bytes)?;
            obj.read_versions(versions)?;
            for index in 1..obj.symbol_count {
                let sym = unsafe { &*obj.symtab.add(index) };
                if sym.st_shndx != SHN_UNDEF
                    && sym.st_info >> 4 != STB_LOCAL
                    && matches!(sym.st_other & 3, 0 | STV_PROTECTED)
                {
                    let name = unsafe { obj.string(sym.st_name as usize)? }.to_owned();
                    obj.index_export(name, index)?;
                }
            }
        }
        if textrel {
            return Err(format!("{}: TEXTREL is unsupported", obj.name));
        }
        if obj.pltrelsz != 0 && obj.pltrel != abi::DT_RELOC as usize {
            return Err(format!(
                "{}: invalid PLT relocation format for {}",
                obj.name,
                abi::NAME
            ));
        }
        Ok(())
    }

    impl Session {
        fn open(path: &Path, _lazy: bool, originals: Option<PathBuf>) -> Result<Box<Session>> {
            #[cfg(target_arch = "aarch64")]
            let id = next_session_id();
            let mut session = Box::new(Session {
                originals,
                #[cfg(target_arch = "aarch64")]
                id,
                objects: Vec::new(),
                init_order: Vec::new(),
                copy_overrides: Mutex::new(HashMap::new()),
                copy_allocations: RefCell::new(Vec::new()),
                ifunc_cache: Mutex::new(HashMap::new()),
                #[cfg(target_arch = "aarch64")]
                lazy: _lazy,
                #[cfg(target_arch = "aarch64")]
                lazy_keys: RefCell::new(Vec::new()),
                #[cfg(target_arch = "aarch64")]
                tls_descs: RefCell::new(Vec::new()),
            });
            #[cfg(target_arch = "aarch64")]
            active_sessions()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id, (&mut *session) as *mut Session as usize);
            let root = session.load_memory(path)?;
            if root != 0 {
                return Err("internal anonymous-loader root ordering error".into());
            }
            // Android's local lookup group is breadth first in DT_NEEDED
            // order. Constructor ordering is a different, dependency-first
            // walk; reversing the lookup group breaks diamonds and siblings.
            let mut index = 0;
            while index < session.objects.len() {
                session.load_dependencies(index)?;
                index += 1;
            }
            session.init_order = session.constructor_order();
            let mut deferred_ifuncs = Vec::new();
            for &index in &session.init_order {
                session.relocate(index, &mut deferred_ifuncs)?;
                session.objects[index].register_tls()?;
                trace(format_args!("relocated {}", session.objects[index].name));
            }
            // Make resolver code executable before invoking it. Deferred
            // relocations may only write to writable data segments.
            for index in (0..session.objects.len()).rev() {
                if matches!(session.objects[index].kind, Kind::Memory) {
                    session.protect(index)?;
                }
            }
            crate::during_dlopen(|| session.resolve_ifuncs(&deferred_ifuncs))?;
            Ok(session)
        }

        fn constructor_order(&self) -> Vec<usize> {
            let mut seen = vec![false; self.objects.len()];
            let mut stack = vec![(0, false)];
            let mut order = Vec::new();
            while let Some((index, done)) = stack.pop() {
                let obj = &self.objects[index];
                if done {
                    order.push(index);
                } else if matches!(obj.kind, Kind::Memory) && !seen[index] {
                    seen[index] = true;
                    stack.push((index, true));
                    stack.extend(obj.dependencies.iter().rev().map(|&dep| (dep, false)));
                }
            }
            order
        }

        fn load_memory(&mut self, path: &Path) -> Result<usize> {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| format!("{}: invalid library name", path.display()))?;
            if let Some(index) = find_loaded(self, name) {
                return Ok(index);
            }
            if !allowed_path(path, self.originals.as_deref()) {
                return Err(format!(
                    "{}: path is not enabled for anonymous loading",
                    path.display()
                ));
            }
            let original = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            // Unlike glibc, this loader understands the guest's version
            // namespace. Only expand packed relocations; keep .gnu.version*.
            let image = pengudroid_elf::unpack_android_relocations(&original)
                .map_err(|e| format!("{}: ELF preparation failed: {e}", path.display()))?
                .unwrap_or(original);
            if image.len() < size_of::<Ehdr>() {
                return Err(format!("{}: truncated ELF", path.display()));
            }
            let eh = unsafe { image.as_ptr().cast::<Ehdr>().read_unaligned() };
            if &eh.e_ident[..4] != b"\x7fELF"
                || eh.e_ident[4] != abi::CLASS
                || eh.e_ident[5] != 1
                || eh.e_type != ET_DYN
                || eh.e_machine != abi::MACHINE
                || eh.e_phentsize as usize != size_of::<Phdr>()
            {
                return Err(format!("{}: expected {} ET_DYN", path.display(), abi::NAME));
            }
            let phoff = eh.e_phoff as usize;
            let phnum = eh.e_phnum as usize;
            let phbytes = phnum
                .checked_mul(size_of::<Phdr>())
                .ok_or_else(|| "ELF program header overflow".to_string())?;
            if phoff
                .checked_add(phbytes)
                .is_none_or(|end| end > image.len())
            {
                return Err(format!("{}: truncated program headers", path.display()));
            }
            let mut phdr = vec![unsafe { std::mem::zeroed::<Phdr>() }; phnum];
            unsafe {
                std::ptr::copy_nonoverlapping(
                    image.as_ptr().add(phoff),
                    phdr.as_mut_ptr().cast::<u8>(),
                    phbytes,
                );
            }
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
            let mut low = u64::MAX;
            let mut high = 0u64;
            let mut tls_module = None;
            for p in &phdr {
                if p.p_type == PT_TLS && p.p_memsz != 0 {
                    if tls_module.is_some()
                        || p.p_filesz > p.p_memsz
                        || (p.p_offset as usize)
                            .checked_add(p.p_filesz as usize)
                            .is_none_or(|end| end > image.len())
                        || (p.p_align != 0 && !p.p_align.is_power_of_two())
                    {
                        return Err(format!("{}: invalid PT_TLS", path.display()));
                    }
                    tls_module = Some(next_tls_module());
                }
                if p.p_type != PT_LOAD || p.p_memsz == 0 {
                    continue;
                }
                if p.p_filesz > p.p_memsz
                    || (p.p_offset as usize)
                        .checked_add(p.p_filesz as usize)
                        .is_none_or(|end| end > image.len())
                {
                    return Err(format!("{}: invalid PT_LOAD", path.display()));
                }
                let end = u64::from(p.p_vaddr)
                    .checked_add(u64::from(p.p_memsz))
                    .ok_or_else(|| "PT_LOAD address overflow".to_string())?;
                low = low.min(align_down(p.p_vaddr.into(), page)? as u64);
                high = high.max(align_up(end, page)? as u64);
            }
            if high <= low {
                return Err(format!("{}: no loadable segments", path.display()));
            }
            let span = (high - low) as usize;
            let mapping = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    span,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                )
            };
            if mapping == libc::MAP_FAILED {
                return Err(format!(
                    "{}: anonymous mmap: {}",
                    path.display(),
                    std::io::Error::last_os_error()
                ));
            }
            let Some(bias) = (mapping as usize).checked_sub(low as usize) else {
                unsafe { libc::munmap(mapping, span) };
                return Err("unsupported ELF load bias".into());
            };
            let mut obj = Box::new(Object {
                kind: Kind::Memory,
                name: name.to_string(),
                path: Some(path.to_path_buf()),
                file_name: Some(
                    CString::new(path.to_string_lossy().as_bytes())
                        .map_err(|_| "invalid library path".to_string())?,
                ),
                origin: path.parent().map(Path::to_path_buf),
                mapping: mapping.cast(),
                span,
                bias,
                phdr,
                dynamic: ptr::null_mut(),
                dynamic_entries: 0,
                symtab: ptr::null_mut(),
                strtab: ptr::null_mut(),
                strsz: 0,
                symbol_count: 0,
                unhashed_imports: false,
                exports: HashMap::new(),
                versions: versions::Versions::default(),
                soname: None,
                rpath: None,
                runpath: None,
                flags: 0,
                flags_1: 0,
                tls_module,
                needed: Vec::new(),
                dependencies: Vec::new(),
                relr: 0,
                relrsz: 0,
                reloc: 0,
                relocsz: 0,
                relocent: 0,
                jmprel: 0,
                pltrelsz: 0,
                pltrel: 0,
                init: 0,
                init_array: 0,
                init_array_size: 0,
                fini: 0,
                fini_array: 0,
                fini_array_size: 0,
                initialized: AtomicBool::new(false),
            });
            for index in 0..obj.phdr.len() {
                let p = obj.phdr[index];
                if p.p_type == PT_LOAD && p.p_memsz != 0 {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            image.as_ptr().add(p.p_offset as usize),
                            (bias + p.p_vaddr as usize) as *mut u8,
                            p.p_filesz as usize,
                        );
                    }
                }
            }
            // PT_DYNAMIC normally is not PT_LOAD; locate it independently.
            for index in 0..obj.phdr.len() {
                let p = obj.phdr[index];
                if p.p_type == PT_DYNAMIC {
                    obj.dynamic = obj.table(p.p_vaddr as usize, p.p_memsz as usize)?;
                    obj.dynamic_entries = p.p_memsz as usize / size_of::<Dyn>();
                }
            }
            if obj.dynamic.is_null() {
                return Err(format!("{}: PT_DYNAMIC is missing", path.display()));
            }
            parse_dynamic(&mut obj)?;
            let index = self.objects.len();
            self.objects.push(obj);
            trace(format_args!("mapped {} at {mapping:p}", path.display()));
            Ok(index)
        }

        fn load_dependencies(&mut self, parent: usize) -> Result<()> {
            let needed = self.objects[parent].needed.clone();
            for offset in needed {
                let name = unsafe { self.objects[parent].string(offset)? }.to_owned();
                if let Some(index) = find_loaded(self, &name) {
                    self.objects[parent].dependencies.push(index);
                    continue;
                }
                if let Some(path) = private_dependency(self, parent, &name) {
                    let index = self.load_memory(&path)?;
                    self.objects[parent].dependencies.push(index);
                    continue;
                }
                if self.originals.is_some() && name.contains('/') {
                    return Err(format!("{}: dependency outside APK directory: {name}",
                                       self.objects[parent].name));
                }
                let cname =
                    CString::new(name.clone()).map_err(|_| "invalid DT_NEEDED name".to_string())?;
                let handle =
                    unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                if handle.is_null() {
                    let error = unsafe { libc::dlerror() };
                    let detail = if error.is_null() {
                        "unknown system loader error".into()
                    } else {
                        unsafe { CStr::from_ptr(error) }
                            .to_string_lossy()
                            .into_owned()
                    };
                    return Err(format!(
                        "{}: system dependency {name}: {detail}",
                        self.objects[parent].name
                    ));
                }
                let index = self.objects.len();
                self.objects[parent].dependencies.push(index);
                self.objects.push(Box::new(Object {
                    kind: Kind::System(handle),
                    name,
                    path: None,
                    file_name: None,
                    origin: None,
                    mapping: ptr::null_mut(),
                    span: 0,
                    bias: 0,
                    phdr: Vec::new(),
                    dynamic: ptr::null_mut(),
                    dynamic_entries: 0,
                    symtab: ptr::null_mut(),
                    strtab: ptr::null_mut(),
                    strsz: 0,
                    symbol_count: 0,
                    unhashed_imports: false,
                    exports: HashMap::new(),
                    versions: versions::Versions::default(),
                    soname: None,
                    rpath: None,
                    runpath: None,
                    flags: 0,
                    flags_1: 0,
                    tls_module: None,
                    needed: Vec::new(),
                    dependencies: Vec::new(),
                    relr: 0,
                    relrsz: 0,
                    reloc: 0,
                    relocsz: 0,
                    relocent: 0,
                    jmprel: 0,
                    pltrelsz: 0,
                    pltrel: 0,
                    init: 0,
                    init_array: 0,
                    init_array_size: 0,
                    fini: 0,
                    fini_array: 0,
                    fini_array_size: 0,
                    initialized: AtomicBool::new(false),
                }));
            }
            Ok(())
        }

        fn system_lookup(
            &self,
            name: &str,
            version: Option<&str>,
            scope: impl Iterator<Item = usize>,
        ) -> *mut c_void {
            let Ok(name) = CString::new(name) else {
                return ptr::null_mut();
            };
            let Ok(version) = version.map(CString::new).transpose() else {
                return ptr::null_mut();
            };
            for index in scope {
                if let Kind::System(handle) = self.objects[index].kind {
                    let address = unsafe {
                        match &version {
                            Some(v) => crate::__loader_dlvsym(handle, name.as_ptr(), v.as_ptr()),
                            None => libc::dlsym(handle, name.as_ptr()),
                        }
                    };
                    if !address.is_null() {
                        return address;
                    }
                }
            }
            ptr::null_mut()
        }

        fn system_import(
            &self,
            obj: &Object,
            symbol: &Sym,
            name: &str,
            version: Option<&str>,
        ) -> Result<*mut c_void> {
            // Only runtime providers bridge Bionic names to unversioned
            // host exports. A missing private ABI must fail the relocation.
            if let Some(version) = version {
                let Some(index) = obj.version_provider(symbol)?
                    .and_then(|provider| find_loaded(self, provider))
                else {
                    return Ok(ptr::null_mut());
                };
                if !matches!(self.objects[index].kind, Kind::System(_)) {
                    return Ok(ptr::null_mut());
                }
                let provider = std::iter::once(index);
                let exact = self.system_lookup(name, Some(version), provider.clone());
                if !exact.is_null() {
                    return Ok(exact);
                }
                let fallback = self.system_lookup(name, None, provider);
                if !fallback.is_null() {
                    return Ok(fallback);
                }
            } else {
                let address = self.system_lookup(name, None, 0..self.objects.len());
                if !address.is_null() {
                    return Ok(address);
                }
            }
            // Preloaded providers may supply unlisted guest imports. This
            // global fallback is never used for explicit handle lookups.
            let name = CString::new(name).map_err(|_| "invalid symbol name")?;
            Ok(unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) })
        }

        fn resolve(&self, requester: usize, sym: *mut Sym) -> Result<Resolved> {
            self.resolve_impl(requester, sym, true)
        }

        #[cfg(target_arch = "aarch64")]
        fn resolve_original(&self, requester: usize, sym: *mut Sym) -> Result<Resolved> {
            self.resolve_impl(requester, sym, false)
        }

        fn resolve_impl(
            &self,
            requester: usize,
            sym: *mut Sym,
            use_copies: bool,
        ) -> Result<Resolved> {
            if sym.is_null() {
                return Ok(Resolved {
                    address: 0,
                    ifunc: false,
                });
            }
            let obj = &self.objects[requester];
            let sym = unsafe { &*sym };
            let bind = sym.st_info >> 4;
            let kind = sym.st_info & 0xf;
            let visibility = sym.st_other & 3;
            if sym.st_shndx != SHN_UNDEF
                && (bind == STB_LOCAL
                    || visibility == STV_PROTECTED
                    || visibility == 1
                    || visibility == 2)
            {
                return Ok(Resolved {
                    address: obj.bias + sym.st_value as usize,
                    ifunc: kind == STT_GNU_IFUNC,
                });
            }
            let name = unsafe { obj.string(sym.st_name as usize)? };
            if name.is_empty() {
                return Ok(Resolved {
                    address: 0,
                    ifunc: false,
                });
            }
            let version = obj.symbol_version(sym)?;
            if use_copies {
                if let Some(address) = self
                    .copy_overrides
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(version.unwrap_or_default())
                    .and_then(|symbols| symbols.get(name))
                {
                    return Ok(Resolved {
                        address: *address,
                        ifunc: false,
                    });
                }
            }
            if name == "__tls_get_addr" {
                return Ok(Resolved {
                    address: __pengudroid_memdl_tls_get_addr as *const () as usize,
                    ifunc: false,
                });
            }
            #[cfg(target_arch = "arm")]
            if matches!(name, "dl_unwind_find_exidx" | "__gnu_Unwind_Find_exidx") {
                return Ok(Resolved {
                    address: crate::dl_unwind_find_exidx as *const () as usize,
                    ifunc: false,
                });
            }
            // Only guest calls search the app's private directory on first
            // dlopen. Host libraries continue to use their normal namespace.
            if sym.st_shndx == SHN_UNDEF {
                let guest_fn = match name {
                    "dlopen" if self.originals.is_some() => crate::__loader_dlopen as *const (),
                    "dlsym" if self.originals.is_some() => crate::__loader_dlsym as *const (),
                    // glibc cannot interpret a memory loader handle.
                    "dlvsym" => crate::__loader_dlvsym as *const (),
                    _ => ptr::null(),
                };
                if !guest_fn.is_null() {
                    return Ok(Resolved {
                        address: guest_fn as usize,
                        ifunc: false,
                    });
                }
            }
            if name == "dl_iterate_phdr" {
                return Ok(Resolved {
                    address: dl_iterate_phdr as *const () as usize,
                    ifunc: false,
                });
            }
            for index in 0..self.objects.len() {
                if !matches!(self.objects[index].kind, Kind::Memory) {
                    continue;
                }
                if let Some(found) = self.objects[index].export(name, version) {
                    let found = unsafe { &*found };
                    return Ok(Resolved {
                        address: self.objects[index].bias + found.st_value as usize,
                        ifunc: found.st_info & 0xf == STT_GNU_IFUNC,
                    });
                }
            }
            let system = self.system_import(obj, sym, name, version)?;
            if !system.is_null() || bind == STB_WEAK {
                Ok(Resolved {
                    address: system as usize,
                    ifunc: false,
                })
            } else {
                let suffix = version.map(|v| format!("@{v}")).unwrap_or_default();
                Err(format!("{}: unresolved symbol {name}{suffix}", obj.name))
            }
        }

        fn call_ifunc(&self, resolver: usize) -> Result<usize> {
            if let Some(address) = self
                .ifunc_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&resolver)
            {
                return Ok(*address);
            }
            if resolver == 0 {
                return Err("null IFUNC resolver".into());
            }
            let resolver_fn: extern "C" fn() -> usize = unsafe { std::mem::transmute(resolver) };
            let address = resolver_fn();
            if address == 0 {
                return Err("IFUNC resolver returned NULL".into());
            }
            self.ifunc_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(resolver, address);
            Ok(address)
        }

        fn resolve_ifuncs(&self, deferred: &[DeferredIfunc]) -> Result<()> {
            for entry in deferred {
                let address = self.call_ifunc(entry.resolver)?;
                unsafe { *entry.destination = address.wrapping_add(entry.addend) };
            }
            Ok(())
        }

        fn tls_definition(&self, requester: usize, sym: *mut Sym) -> Result<(usize, usize)> {
            let symbol = unsafe { sym.as_ref() }
                .ok_or_else(|| "TLS relocation without symbol".to_string())?;
            let visibility = symbol.st_other & 3;
            if symbol.st_shndx != SHN_UNDEF
                && (symbol.st_info >> 4 == STB_LOCAL
                    || visibility == STV_PROTECTED
                    || visibility == 1
                    || visibility == 2)
            {
                return Ok((requester, symbol.st_value as usize));
            }
            let name = unsafe { self.objects[requester].string(symbol.st_name as usize)? };
            let version = self.objects[requester].symbol_version(symbol)?;
            for index in 0..self.objects.len() {
                if !matches!(self.objects[index].kind, Kind::Memory) {
                    continue;
                }
                if let Some(found) = self.objects[index].export(name, version) {
                    return Ok((index, unsafe { &*found }.st_value as usize));
                }
            }
            Err(format!(
                "{}: TLS symbol {name} is not defined by an anonymous object",
                self.objects[requester].name
            ))
        }

        fn relocate_table(
            &self,
            index: usize,
            table: usize,
            bytes: usize,
            deferred_ifuncs: &mut Vec<DeferredIfunc>,
        ) -> Result<()> {
            if bytes == 0 {
                return Ok(());
            }
            let obj = &self.objects[index];
            if table == 0 {
                return Err(format!("{}: missing relocation table", obj.name));
            }
            let records = obj.table::<Rel>(table, bytes)?;
            for i in 0..bytes / size_of::<Rel>() {
                let r = unsafe { records.add(i).read() };
                let (kind, symbol_index) = abi::decode(&r);
                match kind {
                    Reloc::None => continue,
                    Reloc::Unsupported(number) => {
                        return Err(format!(
                            "{}: unsupported {} relocation {number}",
                            obj.name,
                            abi::NAME
                        ))
                    }
                    Reloc::TlsStatic => {
                        return Err(format!(
                            "{}: initial-exec/local-exec TLS requires static TP offsets",
                            obj.name
                        ))
                    }
                    _ => {}
                }
                let offset = r.r_offset as usize;
                let where_ptr = obj.relocation_slot(offset)?;
                let addend = abi::addend(&r, kind, unsafe { *where_ptr });
                let sym = obj.relocation_symbol(symbol_index)?;
                if matches!(kind, Reloc::TlsModule | Reloc::TlsOffset) || kind.is_tls_descriptor() {
                    // A linker can resolve a local TLS symbol to an offset
                    // in this DSO's PT_TLS (e.g. libsupc++ exception state).
                    // In that case the addend carries the entire offset.
                    let (definition, value) = if symbol_index == 0 {
                        (index, 0)
                    } else {
                        self.tls_definition(index, sym)?
                    };
                    let module_id = self.objects[definition]
                        .tls_module
                        .ok_or_else(|| format!("{}: TLS symbol outside PT_TLS", obj.name))?;
                    // TLS symbol st_value is already relative to the start
                    // of PT_TLS, unlike ordinary section virtual addresses.
                    let tls_offset = value.wrapping_add(addend);
                    match kind {
                        Reloc::TlsModule => unsafe { *where_ptr = module_id },
                        Reloc::TlsOffset => unsafe { *where_ptr = tls_offset },
                        #[cfg(target_arch = "aarch64")]
                        Reloc::TlsDesc => {
                            let arg = obj.relocation_slot(
                                offset
                                    .checked_add(size_of::<usize>())
                                    .ok_or_else(|| "TLS descriptor overflow".to_string())?,
                            )?;
                            let mut descriptor = Box::new(TlsDesc {
                                module_id,
                                offset: tls_offset,
                            });
                            let descriptor_pointer = (&mut *descriptor) as *mut TlsDesc;
                            self.tls_descs.borrow_mut().push(descriptor);
                            unsafe {
                                *where_ptr =
                                    __pengudroid_memdl_tlsdesc_trampoline as *const () as usize;
                                *arg = descriptor_pointer as usize;
                            }
                        }
                        _ => unreachable!(),
                    }
                    continue;
                }
                if kind == Reloc::Relative {
                    if symbol_index != 0 {
                        return Err(format!("{}: RELATIVE has a symbol", obj.name));
                    }
                    unsafe { *where_ptr = obj.bias.wrapping_add(addend) };
                    continue;
                }
                if kind == Reloc::IRelative {
                    deferred_ifuncs.push(DeferredIfunc {
                        destination: where_ptr,
                        resolver: obj.bias.wrapping_add(addend),
                        addend: 0,
                    });
                    continue;
                }
                #[cfg(target_arch = "aarch64")]
                if kind == Reloc::Copy {
                    let symbol =
                        unsafe { sym.as_ref() }.ok_or_else(|| "COPY without symbol".to_string())?;
                    let name = unsafe { obj.string(symbol.st_name as usize)? }.to_owned();
                    let mut size = symbol.st_size as usize;
                    if size == 0 {
                        for source_index in 0..self.objects.len() {
                            if !matches!(self.objects[source_index].kind, Kind::Memory) {
                                continue;
                            }
                            if let Some(definition) = self.objects[source_index]
                                .export(&name, obj.symbol_version(symbol)?)
                            {
                                size = unsafe { &*definition }.st_size as usize;
                                if size != 0 {
                                    break;
                                }
                            }
                        }
                    }
                    if size == 0 {
                        return Err(format!("{}: zero-sized COPY {name}", obj.name));
                    }
                    let source = self.resolve_original(index, sym)?;
                    if source.ifunc || source.address == 0 {
                        return Err(format!("{}: invalid COPY source {name}", obj.name));
                    }
                    let destination = unsafe { libc::malloc(size) };
                    if destination.is_null() {
                        return Err(format!("{}: COPY allocation failed", obj.name));
                    }
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            source.address as *const u8,
                            destination.cast::<u8>(),
                            size,
                        );
                        *where_ptr = destination as usize;
                    }
                    self.copy_allocations.borrow_mut().push(destination);
                    self.copy_overrides
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .entry(obj.symbol_version(symbol)?.unwrap_or_default().to_owned())
                        .or_default()
                        .insert(name, destination as usize);
                    continue;
                }
                // ARM PLT stubs use a different calling convention. Bind
                // eagerly there, as the Android linker does for RTLD_LAZY.
                #[cfg(target_arch = "aarch64")]
                if kind == Reloc::JumpSlot
                    && self.lazy
                    && obj.flags & 8 == 0
                    && obj.flags_1 & 1 == 0
                    && addend == 0
                {
                    let target = if sym.is_null() {
                        LazyTarget::Direct(0)
                    } else {
                        LazyTarget::Resolve {
                            session_id: self.id,
                            requester: index,
                            symbol: sym as usize,
                        }
                    };
                    let key = where_ptr as usize;
                    lazy_bindings()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, target);
                    self.lazy_keys.borrow_mut().push(key);
                    unsafe {
                        *where_ptr = __pengudroid_memdl_lazy_trampoline as *const () as usize
                    };
                    continue;
                }
                #[cfg(target_arch = "arm")]
                let addend = if kind == Reloc::PcRelative {
                    addend.wrapping_sub(where_ptr as usize)
                } else {
                    addend
                };
                let resolved = self.resolve(index, sym)?;
                if resolved.ifunc {
                    deferred_ifuncs.push(DeferredIfunc {
                        destination: where_ptr,
                        resolver: resolved.address,
                        addend,
                    });
                    continue;
                }
                unsafe { *where_ptr = resolved.address.wrapping_add(addend) };
            }
            Ok(())
        }

        fn relocate(&self, index: usize, deferred_ifuncs: &mut Vec<DeferredIfunc>) -> Result<()> {
            let obj = &self.objects[index];
            if obj.relocent != 0 && obj.relocent != size_of::<Rel>() {
                return Err(format!("{}: invalid relocation entry size", obj.name));
            }
            obj.relocate_relr()?;
            self.relocate_table(index, obj.reloc, obj.relocsz, deferred_ifuncs)?;
            self.relocate_table(index, obj.jmprel, obj.pltrelsz, deferred_ifuncs)
        }

        fn protect(&self, index: usize) -> Result<()> {
            let obj = &self.objects[index];
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
            for p in &obj.phdr {
                if p.p_type != PT_LOAD || p.p_memsz == 0 {
                    continue;
                }
                let start = align_down(obj.bias as u64 + u64::from(p.p_vaddr), page)?;
                let end = align_up(
                    obj.bias as u64 + u64::from(p.p_vaddr) + u64::from(p.p_memsz),
                    page,
                )?;
                let mut prot = 0;
                if p.p_flags & PF_R != 0 {
                    prot |= libc::PROT_READ;
                }
                if p.p_flags & PF_W != 0 {
                    prot |= libc::PROT_WRITE;
                }
                if p.p_flags & PF_X != 0 {
                    prot |= libc::PROT_EXEC;
                }
                if unsafe { libc::mprotect(start as *mut c_void, end - start, prot) } != 0 {
                    return Err(format!(
                        "{}: mprotect: {}",
                        obj.name,
                        std::io::Error::last_os_error()
                    ));
                }
            }
            unsafe extern "C" {
                fn __clear_cache(begin: *mut u8, end: *mut u8);
            }
            unsafe { __clear_cache(obj.mapping, obj.mapping.add(obj.span)) };
            Ok(())
        }

        fn initialize(&self, index: usize) -> Result<()> {
            let obj = &self.objects[index];
            if !matches!(obj.kind, Kind::Memory) {
                return Ok(());
            }
            unsafe {
                if obj.init != 0 {
                    let function: extern "C" fn() =
                        std::mem::transmute(obj.mapped::<u8>(obj.init, 1, PF_X)?);
                    function();
                }
                if obj.init_array != 0 {
                    let count = obj.init_array_size / size_of::<usize>();
                    let array = obj.table::<usize>(obj.init_array, obj.init_array_size)?;
                    for entry in 0..count {
                        let function = *array.add(entry);
                        if function != 0 && function != usize::MAX {
                            let function: extern "C" fn() = std::mem::transmute(function);
                            function();
                        }
                    }
                }
            }
            obj.initialized.store(true, Ordering::Release);
            trace(format_args!("initialized {}", obj.name));
            Ok(())
        }

        unsafe fn fill_dladdr(&self, address: usize, info: *mut libc::Dl_info) -> bool {
            let Some(obj) = self.objects.iter().find(|obj| {
                matches!(obj.kind, Kind::Memory)
                    && address >= obj.mapping as usize
                    && address < obj.mapping as usize + obj.span
            }) else {
                return false;
            };
            *info = std::mem::zeroed();
            (*info).dli_fbase = obj.mapping.cast();
            (*info).dli_fname = obj
                .file_name
                .as_ref()
                .map_or(c"".as_ptr(), |name| name.as_ptr());
            let mut nearest: Option<(usize, &Sym)> = None;
            for symbol_index in 0..obj.symbol_count {
                let sym = &*obj.symtab.add(symbol_index);
                if sym.st_shndx == SHN_UNDEF
                    || sym.st_name as usize >= obj.strsz
                    || sym.st_info & 0xf == STT_TLS
                    || sym.st_value == 0
                    || sym.st_value as usize > address.saturating_sub(obj.bias)
                {
                    continue;
                }
                if nearest
                    .as_ref()
                    .is_none_or(|(value, _)| sym.st_value as usize >= *value)
                {
                    nearest = Some((sym.st_value as usize, sym));
                }
            }
            if let Some((value, sym)) = nearest {
                (*info).dli_sname = obj.strtab.add(sym.st_name as usize);
                (*info).dli_saddr = (obj.bias + value) as *mut c_void;
            }
            true
        }

        fn lookup_export(
            &self,
            root: usize,
            name: &str,
            version: Option<&str>,
        ) -> Result<*mut c_void> {
            if let Some(address) = self
                .copy_overrides
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(version.unwrap_or_default())
                .and_then(|symbols| symbols.get(name))
            {
                return Ok(*address as *mut c_void);
            }
            // A handle to a dependency must not expose its parent's exports.
            let mut seen = vec![false; self.objects.len()];
            let mut scope = vec![root];
            seen[root] = true;
            let mut pos = 0;
            while pos < scope.len() {
                let index = scope[pos];
                pos += 1;
                for &dep in &self.objects[index].dependencies {
                    if !seen[dep] {
                        seen[dep] = true;
                        scope.push(dep);
                    }
                }
                if let Some(sym) = self.objects[index].export(name, version) {
                    let sym = unsafe { &*sym };
                    if sym.st_info & 0xf == STT_TLS {
                        let module_id = self.objects[index]
                            .tls_module
                            .ok_or_else(|| "TLS export without PT_TLS".to_string())?;
                        return Ok(tls_address(module_id, sym.st_value as usize)?.cast());
                    }
                    if sym.st_info & 0xf == STT_GNU_IFUNC {
                        let resolver = self.objects[index].bias + sym.st_value as usize;
                        return Ok(self.call_ifunc(resolver)? as *mut c_void);
                    }
                    return Ok((self.objects[index].bias + sym.st_value as usize) as *mut c_void);
                }
            }
            let system = self.system_lookup(name, version, scope.into_iter());
            if system.is_null() {
                let suffix = version.map(|v| format!("@{v}")).unwrap_or_default();
                Err(format!("symbol not found: {name}{suffix}"))
            } else {
                Ok(system)
            }
        }
    }
}
