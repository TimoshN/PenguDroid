//! Opt-in loading of prepared Android shared objects from noexec storage.
//!
//! The normal system loader always gets the first attempt. This module is
//! deliberately limited to explicit opt-in directories: the application's
//! private `code_cache`, its per-package XDG cache, or directories listed in
//! PENGUDROID_MEMDL_DIRS. The signed package library directory is excluded.
//! It is an AArch64 prototype, not a general replacement for glibc's loader.

use std::path::{Path, PathBuf};

fn enabled() -> bool {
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

fn allowed_path(path: &Path) -> bool {
    if !enabled() || !path.is_absolute() {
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

#[cfg(target_arch = "aarch64")]
pub use imp::{close, dladdr, dlopen_fallback, dlsym, is_handle, take_error};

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

#[cfg(target_arch = "aarch64")]
mod imp {
    use super::allowed_path;
    use libc::{c_char, c_int, c_void};
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::ffi::{CStr, CString};
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::{Mutex, OnceLock};

    const EM_AARCH64: u16 = 183;
    const ET_DYN: u16 = 3;
    const PT_LOAD: u32 = 1;
    const PT_DYNAMIC: u32 = 2;
    const PT_TLS: u32 = 7;
    const PF_X: u32 = 1;
    const PF_W: u32 = 2;
    const PF_R: u32 = 4;
    const DT_NEEDED: i64 = 1;
    const DT_PLTRELSZ: i64 = 2;
    const DT_HASH: i64 = 4;
    const DT_STRTAB: i64 = 5;
    const DT_SYMTAB: i64 = 6;
    const DT_RELA: i64 = 7;
    const DT_RELASZ: i64 = 8;
    const DT_RELAENT: i64 = 9;
    const DT_STRSZ: i64 = 10;
    const DT_SYMENT: i64 = 11;
    const DT_INIT: i64 = 12;
    const DT_FINI: i64 = 13;
    const DT_SONAME: i64 = 14;
    const DT_RPATH: i64 = 15;
    const DT_PLTREL: i64 = 20;
    const DT_JMPREL: i64 = 23;
    const DT_INIT_ARRAY: i64 = 25;
    const DT_FINI_ARRAY: i64 = 26;
    const DT_INIT_ARRAYSZ: i64 = 27;
    const DT_FINI_ARRAYSZ: i64 = 28;
    const DT_RUNPATH: i64 = 29;
    const DT_FLAGS: i64 = 30;
    const DT_FLAGS_1: i64 = 0x6fff_fffb;
    const DT_TEXTREL: i64 = 22;
    const DT_GNU_HASH: i64 = 0x6fff_fef5;
    const SHN_UNDEF: u16 = 0;
    const STB_LOCAL: u8 = 0;
    const STB_WEAK: u8 = 2;
    const STT_GNU_IFUNC: u8 = 10;
    const STV_PROTECTED: u8 = 3;
    const R_NONE: u32 = 0;
    const R_COPY: u32 = 1024;
    const R_GLOB_DAT: u32 = 1025;
    const R_JUMP_SLOT: u32 = 1026;
    const R_RELATIVE: u32 = 1027;
    const R_ABS64: u32 = 257;
    const R_TLSDESC: u32 = 1031;
    const R_TLS_DTPMOD: u32 = 1028;
    const R_TLS_DTPREL: u32 = 1029;
    const R_TLS_TPREL: u32 = 1030;
    const R_IRELATIVE: u32 = 1032;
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

    #[derive(Clone, Copy)]
    enum LazyTarget {
        Direct(usize),
        Resolve {
            session_id: usize,
            requester: usize,
            symbol: usize,
        },
    }

    fn lazy_bindings() -> &'static Mutex<HashMap<usize, LazyTarget>> {
        static BINDINGS: OnceLock<Mutex<HashMap<usize, LazyTarget>>> = OnceLock::new();
        BINDINGS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn active_sessions() -> &'static Mutex<HashMap<usize, usize>> {
        static SESSIONS: OnceLock<Mutex<HashMap<usize, usize>>> = OnceLock::new();
        SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn next_session_id() -> usize {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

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
                let resolved = match session.resolve(requester, symbol as *mut libc::Elf64_Sym) {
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

    unsafe extern "C" {
        fn __pengudroid_memdl_lazy_trampoline();
    }

    #[derive(Clone)]
    struct TlsTemplate {
        module_id: usize,
        size: usize,
        align: usize,
        image: Vec<u8>,
    }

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

    fn tls_modules() -> &'static Mutex<HashMap<usize, TlsTemplate>> {
        static MODULES: OnceLock<Mutex<HashMap<usize, TlsTemplate>>> = OnceLock::new();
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
    unsafe extern "C" fn __pengudroid_memdl_tls_get_addr(index: *const u64) -> *mut u8 {
        if index.is_null() {
            return ptr::null_mut();
        }
        let module = *index as usize;
        let offset = *index.add(1) as usize;
        tls_address(module, offset).unwrap_or(ptr::null_mut())
    }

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

    unsafe extern "C" {
        fn __pengudroid_memdl_tlsdesc_trampoline();
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Elf64_Dyn {
        d_tag: i64,
        d_val: u64,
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
        phdr: Vec<libc::Elf64_Phdr>,
        dynamic: *mut Elf64_Dyn,
        dynamic_entries: usize,
        symtab: *mut libc::Elf64_Sym,
        strtab: *mut c_char,
        strsz: usize,
        sysv_hash: *mut u32,
        gnu_hash: *mut u32,
        soname: Option<usize>,
        rpath: Option<usize>,
        runpath: Option<usize>,
        flags: u64,
        flags_1: u64,
        tls: Option<TlsTemplate>,
        needed: Vec<usize>,
        rela: u64,
        relasz: u64,
        relaent: u64,
        jmprel: u64,
        pltrelsz: u64,
        pltrel: u64,
        init: u64,
        init_array: u64,
        init_array_size: u64,
        fini: u64,
        fini_array: u64,
        fini_array_size: u64,
        initialized: bool,
    }

    // The mappings and dynamic tables are owned by their session. All access
    // to a published session is serialized by the handle registry lock.
    unsafe impl Send for Object {}

    impl Object {
        unsafe fn ptr<T>(&self, address: u64) -> Result<*mut T> {
            let offset =
                usize::try_from(address).map_err(|_| "ELF address overflow".to_string())?;
            let pointer = self
                .bias
                .checked_add(offset)
                .ok_or_else(|| "ELF pointer overflow".to_string())?;
            let start = self.mapping as usize;
            let end = start + self.span;
            if pointer < start || pointer >= end {
                return Err(format!("{}: dynamic address outside mapping", self.name));
            }
            Ok(pointer as *mut T)
        }

        unsafe fn string(&self, offset: usize) -> Result<&str> {
            if offset >= self.strsz || self.strtab.is_null() {
                return Err(format!("{}: invalid dynamic string offset", self.name));
            }
            let bytes = CStr::from_ptr(self.strtab.add(offset)).to_bytes();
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
        id: usize,
        objects: Vec<Box<Object>>,
        copy_overrides: Mutex<HashMap<String, usize>>,
        copy_allocations: RefCell<Vec<*mut c_void>>,
        ifunc_cache: Mutex<HashMap<usize, usize>>,
        lazy: bool,
        lazy_keys: RefCell<Vec<usize>>,
        tls_modules: RefCell<Vec<usize>>,
        tls_descs: RefCell<Vec<Box<TlsDesc>>>,
    }

    #[derive(Clone, Copy)]
    struct Resolved {
        address: usize,
        ifunc: bool,
    }

    struct DeferredIfunc {
        destination: *mut u64,
        resolver: usize,
    }

    impl Drop for Session {
        fn drop(&mut self) {
            active_sessions()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.id);
            for module in self.tls_modules.borrow_mut().drain(..) {
                tls_modules()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&module);
                TLS_BLOCKS.with(|blocks| {
                    blocks.borrow_mut().remove(&module);
                });
            }
            let mut bindings = lazy_bindings().lock().unwrap_or_else(|e| e.into_inner());
            for key in self.lazy_keys.borrow().iter() {
                bindings.remove(key);
            }
            drop(bindings);
            for allocation in self.copy_allocations.borrow_mut().drain(..) {
                unsafe { libc::free(allocation) };
            }
        }
    }

    unsafe impl Send for Session {}

    struct Handle {
        session: Box<Session>,
    }

    unsafe impl Send for Handle {}

    impl Drop for Handle {
        fn drop(&mut self) {
            // Reverse initialization order: the root is finalized before its
            // dependencies. Object Drop subsequently unmaps/closes libraries.
            for index in 0..self.session.objects.len() {
                let obj = &mut self.session.objects[index];
                if !matches!(obj.kind, Kind::Memory) || !obj.initialized {
                    continue;
                }
                unsafe {
                    if obj.fini_array != 0 {
                        let count = obj.fini_array_size as usize / 8;
                        if let Ok(array) = obj.ptr::<u64>(obj.fini_array) {
                            for entry in (0..count).rev() {
                                let function = *array.add(entry);
                                if function != 0 {
                                    let function: extern "C" fn() =
                                        std::mem::transmute(function as usize);
                                    function();
                                }
                            }
                        }
                    }
                    if obj.fini != 0 {
                        if let Ok(function) = obj.ptr::<()>(obj.fini) {
                            let function: extern "C" fn() = std::mem::transmute(function);
                            function();
                        }
                    }
                }
            }
        }
    }

    fn handles() -> &'static Mutex<HashMap<usize, Box<Handle>>> {
        static HANDLES: OnceLock<Mutex<HashMap<usize, Box<Handle>>>> = OnceLock::new();
        HANDLES.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub fn is_handle(handle: *mut c_void) -> bool {
        !handle.is_null()
            && handles()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&(handle as usize))
    }

    pub fn close(handle: *mut c_void) -> c_int {
        let handle = handles()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(handle as usize));
        if handle.is_none() {
            set_error("invalid anonymous-loader handle");
            return -1;
        }
        drop(handle);
        0
    }

    pub unsafe fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void {
        if handle.is_null() || symbol.is_null() {
            set_error("invalid anonymous-loader symbol lookup");
            return ptr::null_mut();
        }
        let name = CStr::from_ptr(symbol).to_string_lossy().into_owned();
        let handles = handles().lock().unwrap_or_else(|e| e.into_inner());
        let Some(handle) = handles.get(&(handle as usize)) else {
            set_error("invalid anonymous-loader handle");
            return ptr::null_mut();
        };
        match handle.session.lookup_export(&name) {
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
        for handle in handles.values() {
            if unsafe { handle.session.fill_dladdr(address as usize, info) } {
                return 1;
            }
        }
        0
    }

    pub unsafe fn dlopen_fallback(filename: *const c_char, flags: c_int) -> *mut c_void {
        if filename.is_null() || flags & libc::RTLD_NOLOAD != 0 || !super::enabled() {
            return ptr::null_mut();
        }
        let path = PathBuf::from(CStr::from_ptr(filename).to_string_lossy().into_owned());
        if !allowed_path(&path) {
            return ptr::null_mut();
        }
        match Session::open(
            &path,
            flags & libc::RTLD_LAZY != 0 && flags & libc::RTLD_NOW == 0,
        ) {
            Ok(session) => {
                let mut handle = Box::new(Handle { session });
                let pointer = (&mut *handle) as *mut Handle as *mut c_void;
                handles()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(pointer as usize, handle);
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
                || (matches!(obj.kind, Kind::Memory)
                    && obj.soname.is_some_and(|offset| unsafe {
                        obj.string(offset).is_ok_and(|soname| soname == base)
                    }))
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
            return (allowed_path(&path) && path.is_file()).then_some(path);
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
            .find(|path| path.is_file() && allowed_path(path))
    }

    fn parse_dynamic(obj: &mut Object) -> Result<()> {
        let mut textrel = false;
        for index in 0..obj.dynamic_entries {
            let d = unsafe { &*obj.dynamic.add(index) };
            let value = d.d_val;
            match d.d_tag {
                DT_STRTAB => obj.strtab = unsafe { obj.ptr(value)? },
                DT_STRSZ => obj.strsz = value as usize,
                DT_SYMTAB => obj.symtab = unsafe { obj.ptr(value)? },
                DT_SYMENT => {
                    if value as usize != std::mem::size_of::<libc::Elf64_Sym>() {
                        return Err(format!("{}: invalid DT_SYMENT", obj.name));
                    }
                }
                DT_HASH => obj.sysv_hash = unsafe { obj.ptr(value)? },
                DT_GNU_HASH => obj.gnu_hash = unsafe { obj.ptr(value)? },
                DT_SONAME => obj.soname = Some(value as usize),
                DT_RPATH => obj.rpath = Some(value as usize),
                DT_RUNPATH => obj.runpath = Some(value as usize),
                DT_FLAGS => obj.flags = value,
                DT_FLAGS_1 => obj.flags_1 = value,
                DT_RELA => obj.rela = value,
                DT_RELASZ => obj.relasz = value,
                DT_RELAENT => obj.relaent = value,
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
                    obj.needed.push(value as usize);
                }
                _ => {}
            }
        }
        if obj.strtab.is_null() || obj.strsz == 0 {
            return Err(format!("{}: dynamic strings are missing", obj.name));
        }
        if textrel {
            return Err(format!("{}: TEXTREL is unsupported", obj.name));
        }
        if obj.pltrelsz != 0 && obj.pltrel != 7 {
            return Err(format!(
                "{}: only RELA PLT relocations are supported",
                obj.name
            ));
        }
        Ok(())
    }

    impl Session {
        fn open(path: &Path, lazy: bool) -> Result<Box<Session>> {
            let id = next_session_id();
            let mut session = Box::new(Session {
                id,
                objects: Vec::new(),
                copy_overrides: Mutex::new(HashMap::new()),
                copy_allocations: RefCell::new(Vec::new()),
                ifunc_cache: Mutex::new(HashMap::new()),
                lazy,
                lazy_keys: RefCell::new(Vec::new()),
                tls_modules: RefCell::new(Vec::new()),
                tls_descs: RefCell::new(Vec::new()),
            });
            active_sessions()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id, (&mut *session) as *mut Session as usize);
            let root = session.load_memory(path)?;
            if root != 0 {
                return Err("internal anonymous-loader root ordering error".into());
            }
            // A root is appended before its dependencies. Relocate and
            // initialize dependencies first. Constructors may recursively
            // dlopen another object, so no global handle lock is held here.
            let mut deferred_ifuncs = Vec::new();
            for index in (0..session.objects.len()).rev() {
                if !matches!(session.objects[index].kind, Kind::Memory) {
                    continue;
                }
                session.relocate(index, &mut deferred_ifuncs)?;
                trace(format_args!("relocated {}", session.objects[index].name));
            }
            // IFUNC resolvers run only after all ordinary relocations are
            // available, but before the segments become read-only/executable.
            crate::during_dlopen(|| session.resolve_ifuncs(&deferred_ifuncs))?;
            for index in (0..session.objects.len()).rev() {
                if matches!(session.objects[index].kind, Kind::Memory) {
                    session.protect(index)?;
                }
            }
            crate::during_dlopen(|| {
                for index in (0..session.objects.len()).rev() {
                    session.initialize(index)?;
                }
                Ok::<(), String>(())
            })?;
            Ok(session)
        }

        fn load_memory(&mut self, path: &Path) -> Result<usize> {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| format!("{}: invalid library name", path.display()))?;
            if let Some(index) = find_loaded(self, name) {
                return Ok(index);
            }
            if !allowed_path(path) {
                return Err(format!(
                    "{}: path is not enabled for anonymous loading",
                    path.display()
                ));
            }
            let original = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let image = pengudroid_elf::strip_android_versions(&original)
                .map_err(|e| format!("{}: ELF preparation failed: {e}", path.display()))?;
            if image.len() < std::mem::size_of::<libc::Elf64_Ehdr>() {
                return Err(format!("{}: truncated ELF", path.display()));
            }
            let eh = unsafe { &*(image.as_ptr() as *const libc::Elf64_Ehdr) };
            if &eh.e_ident[..4] != b"\x7fELF"
                || eh.e_ident[4] != 2
                || eh.e_ident[5] != 1
                || eh.e_type != ET_DYN
                || eh.e_machine != EM_AARCH64
                || eh.e_phentsize as usize != std::mem::size_of::<libc::Elf64_Phdr>()
            {
                return Err(format!("{}: expected AArch64 ET_DYN", path.display()));
            }
            let phoff = eh.e_phoff as usize;
            let phnum = eh.e_phnum as usize;
            let phbytes = phnum
                .checked_mul(std::mem::size_of::<libc::Elf64_Phdr>())
                .ok_or_else(|| "ELF program header overflow".to_string())?;
            if phoff
                .checked_add(phbytes)
                .is_none_or(|end| end > image.len())
            {
                return Err(format!("{}: truncated program headers", path.display()));
            }
            let mut phdr = vec![unsafe { std::mem::zeroed::<libc::Elf64_Phdr>() }; phnum];
            unsafe {
                std::ptr::copy_nonoverlapping(
                    image.as_ptr().add(phoff).cast::<libc::Elf64_Phdr>(),
                    phdr.as_mut_ptr(),
                    phnum,
                );
            }
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
            let mut low = u64::MAX;
            let mut high = 0u64;
            let mut tls = None;
            for p in &phdr {
                if p.p_type == PT_TLS && p.p_memsz != 0 {
                    if tls.is_some()
                        || p.p_filesz > p.p_memsz
                        || (p.p_offset as usize)
                            .checked_add(p.p_filesz as usize)
                            .is_none_or(|end| end > image.len())
                        || (p.p_align != 0 && !p.p_align.is_power_of_two())
                    {
                        return Err(format!("{}: invalid PT_TLS", path.display()));
                    }
                    tls = Some(TlsTemplate {
                        module_id: 0,
                        size: p.p_memsz as usize,
                        align: p.p_align as usize,
                        image: image
                            [p.p_offset as usize..p.p_offset as usize + p.p_filesz as usize]
                            .to_vec(),
                    });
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
                low = low.min(align_down(p.p_vaddr, page)? as u64);
                high = high.max(align_up(p.p_vaddr + p.p_memsz, page)? as u64);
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
            let bias = mapping as usize - low as usize;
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
                sysv_hash: ptr::null_mut(),
                gnu_hash: ptr::null_mut(),
                soname: None,
                rpath: None,
                runpath: None,
                flags: 0,
                flags_1: 0,
                tls,
                needed: Vec::new(),
                rela: 0,
                relasz: 0,
                relaent: 0,
                jmprel: 0,
                pltrelsz: 0,
                pltrel: 0,
                init: 0,
                init_array: 0,
                init_array_size: 0,
                fini: 0,
                fini_array: 0,
                fini_array_size: 0,
                initialized: false,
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
                    obj.dynamic = unsafe { obj.ptr(p.p_vaddr)? };
                    obj.dynamic_entries = p.p_memsz as usize / std::mem::size_of::<Elf64_Dyn>();
                }
            }
            if obj.dynamic.is_null() {
                return Err(format!("{}: PT_DYNAMIC is missing", path.display()));
            }
            parse_dynamic(&mut obj)?;
            let index = self.objects.len();
            self.objects.push(obj);
            if self.objects[index].tls.is_some() {
                let module = next_tls_module();
                let template = {
                    let object = &mut self.objects[index];
                    let template = object.tls.as_mut().expect("TLS template");
                    template.module_id = module;
                    template.clone()
                };
                tls_modules()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(module, template);
                self.tls_modules.borrow_mut().push(module);
            }
            trace(format_args!("mapped {} at {mapping:p}", path.display()));
            self.load_dependencies(index)?;
            Ok(index)
        }

        fn load_dependencies(&mut self, parent: usize) -> Result<()> {
            let needed = self.objects[parent].needed.clone();
            for offset in needed {
                let name = unsafe { self.objects[parent].string(offset)? }.to_owned();
                if find_loaded(self, &name).is_some() {
                    continue;
                }
                if let Some(path) = private_dependency(self, parent, &name) {
                    self.load_memory(&path)?;
                    continue;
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
                    sysv_hash: ptr::null_mut(),
                    gnu_hash: ptr::null_mut(),
                    soname: None,
                    rpath: None,
                    runpath: None,
                    flags: 0,
                    flags_1: 0,
                    tls: None,
                    needed: Vec::new(),
                    rela: 0,
                    relasz: 0,
                    relaent: 0,
                    jmprel: 0,
                    pltrelsz: 0,
                    pltrel: 0,
                    init: 0,
                    init_array: 0,
                    init_array_size: 0,
                    fini: 0,
                    fini_array: 0,
                    fini_array_size: 0,
                    initialized: false,
                }));
            }
            Ok(())
        }

        fn lookup_mem_one(&self, index: usize, name: &str) -> Option<*mut libc::Elf64_Sym> {
            let obj = &self.objects[index];
            if obj.symtab.is_null() {
                return None;
            }
            unsafe {
                if !obj.sysv_hash.is_null() {
                    let nbucket = *obj.sysv_hash;
                    if nbucket == 0 {
                        return None;
                    }
                    let buckets = obj.sysv_hash.add(2);
                    let chains = buckets.add(nbucket as usize);
                    let mut hash = 0u32;
                    for byte in name.bytes() {
                        hash = (hash << 4).wrapping_add(byte as u32);
                        let high = hash & 0xf000_0000;
                        if high != 0 {
                            hash ^= high >> 24;
                        }
                        hash &= !high;
                    }
                    let mut index = *buckets.add((hash % nbucket) as usize);
                    while index != 0 {
                        let sym = &mut *obj.symtab.add(index as usize);
                        if obj
                            .string(sym.st_name as usize)
                            .is_ok_and(|candidate| candidate == name)
                            && sym.st_shndx != SHN_UNDEF
                            && (sym.st_other & 3) <= STV_PROTECTED
                        {
                            return Some(sym);
                        }
                        index = *chains.add(index as usize);
                    }
                    return None;
                }
                if obj.gnu_hash.is_null() {
                    return None;
                }
                let h = obj.gnu_hash;
                let nbuckets = *h;
                let symoffset = *h.add(1);
                let bloom_size = *h.add(2);
                let shift = *h.add(3);
                if nbuckets == 0 || bloom_size == 0 {
                    return None;
                }
                let bloom = h.add(4).cast::<u64>();
                let buckets = bloom.add(bloom_size as usize).cast::<u32>();
                let chains = buckets.add(nbuckets as usize);
                let mut hash = 5381u32;
                for byte in name.bytes() {
                    hash = hash.wrapping_mul(33).wrapping_add(byte as u32);
                }
                let word = *bloom.add(((hash / 64) % bloom_size) as usize);
                if word & (1u64 << (hash % 64)) == 0 || word & (1u64 << ((hash >> shift) % 64)) == 0
                {
                    return None;
                }
                let mut index = *buckets.add((hash % nbuckets) as usize);
                if index < symoffset {
                    return None;
                }
                loop {
                    let current = *chains.add((index - symoffset) as usize);
                    if current | 1 == hash | 1 {
                        let sym = &mut *obj.symtab.add(index as usize);
                        if obj
                            .string(sym.st_name as usize)
                            .is_ok_and(|candidate| candidate == name)
                            && sym.st_shndx != SHN_UNDEF
                            && (sym.st_other & 3) <= STV_PROTECTED
                        {
                            return Some(sym);
                        }
                    }
                    if current & 1 != 0 {
                        break;
                    }
                    index = index.checked_add(1)?;
                }
            }
            None
        }

        fn system_lookup(&self, name: &str) -> *mut c_void {
            let Ok(name) = CString::new(name) else {
                return ptr::null_mut();
            };
            for obj in &self.objects {
                if let Kind::System(handle) = obj.kind {
                    let address = unsafe { libc::dlsym(handle, name.as_ptr()) };
                    if !address.is_null() {
                        return address;
                    }
                }
            }
            unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) }
        }

        fn resolve(&self, requester: usize, sym: *mut libc::Elf64_Sym) -> Result<Resolved> {
            self.resolve_impl(requester, sym, true)
        }

        fn resolve_original(
            &self,
            requester: usize,
            sym: *mut libc::Elf64_Sym,
        ) -> Result<Resolved> {
            self.resolve_impl(requester, sym, false)
        }

        fn resolve_impl(
            &self,
            requester: usize,
            sym: *mut libc::Elf64_Sym,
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
            if use_copies {
                if let Some(address) = self
                    .copy_overrides
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(name)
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
            for index in 0..self.objects.len() {
                if !matches!(self.objects[index].kind, Kind::Memory) {
                    continue;
                }
                if let Some(found) = self.lookup_mem_one(index, name) {
                    let found = unsafe { &*found };
                    return Ok(Resolved {
                        address: self.objects[index].bias + found.st_value as usize,
                        ifunc: found.st_info & 0xf == STT_GNU_IFUNC,
                    });
                }
            }
            let system = self.system_lookup(name);
            if !system.is_null() || bind == STB_WEAK {
                Ok(Resolved {
                    address: system as usize,
                    ifunc: false,
                })
            } else {
                Err(format!("{}: unresolved symbol {name}", obj.name))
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
                unsafe { *entry.destination = address as u64 };
            }
            Ok(())
        }

        fn tls_definition(
            &self,
            requester: usize,
            sym: *mut libc::Elf64_Sym,
        ) -> Result<(usize, u64)> {
            let symbol = unsafe { sym.as_ref() }
                .ok_or_else(|| "TLS relocation without symbol".to_string())?;
            let visibility = symbol.st_other & 3;
            if symbol.st_shndx != SHN_UNDEF
                && (symbol.st_info >> 4 == STB_LOCAL
                    || visibility == STV_PROTECTED
                    || visibility == 1
                    || visibility == 2)
            {
                return Ok((requester, symbol.st_value));
            }
            let name = unsafe { self.objects[requester].string(symbol.st_name as usize)? };
            for index in 0..self.objects.len() {
                if !matches!(self.objects[index].kind, Kind::Memory) {
                    continue;
                }
                if let Some(found) = self.lookup_mem_one(index, name) {
                    return Ok((index, unsafe { &*found }.st_value));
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
            table: u64,
            bytes: u64,
            entry_size: u64,
            deferred_ifuncs: &mut Vec<DeferredIfunc>,
        ) -> Result<()> {
            if table == 0 || bytes == 0 {
                return Ok(());
            }
            if entry_size as usize != std::mem::size_of::<libc::Elf64_Rela>()
                || bytes % std::mem::size_of::<libc::Elf64_Rela>() as u64 != 0
            {
                return Err(format!("{}: invalid RELA table", self.objects[index].name));
            }
            let obj = &self.objects[index];
            let relas = unsafe { obj.ptr::<libc::Elf64_Rela>(table)? };
            for offset in (0..bytes).step_by(std::mem::size_of::<libc::Elf64_Rela>()) {
                let r = unsafe {
                    &*relas.add((offset as usize) / std::mem::size_of::<libc::Elf64_Rela>())
                };
                let kind = r.r_info as u32;
                if kind == R_NONE {
                    continue;
                }
                if kind == R_TLS_TPREL {
                    return Err(format!(
                        "{}: initial-exec/local-exec TLS requires static TP offsets",
                        obj.name
                    ));
                }
                let where_ptr = unsafe { obj.ptr::<u64>(r.r_offset)? };
                if kind == R_TLS_DTPMOD || kind == R_TLS_DTPREL || kind == R_TLSDESC {
                    let symbol_index = (r.r_info >> 32) as usize;
                    if obj.symtab.is_null() || symbol_index == 0 {
                        return Err(format!("{}: TLS relocation without symbol", obj.name));
                    }
                    let sym = unsafe { obj.symtab.add(symbol_index) };
                    let (definition, value) = self.tls_definition(index, sym)?;
                    let template = self.objects[definition]
                        .tls
                        .as_ref()
                        .ok_or_else(|| format!("{}: TLS symbol outside PT_TLS", obj.name))?
                        .clone();
                    // TLS symbol st_value is already relative to the start
                    // of PT_TLS, unlike ordinary section virtual addresses.
                    let offset = value.wrapping_add(r.r_addend as u64);
                    match kind {
                        R_TLS_DTPMOD => unsafe { *where_ptr = template.module_id as u64 },
                        R_TLS_DTPREL => unsafe { *where_ptr = offset },
                        R_TLSDESC => {
                            let mut descriptor = Box::new(TlsDesc {
                                module_id: template.module_id,
                                offset: offset as usize,
                            });
                            let descriptor_pointer = (&mut *descriptor) as *mut TlsDesc;
                            self.tls_descs.borrow_mut().push(descriptor);
                            unsafe {
                                *where_ptr = __pengudroid_memdl_tlsdesc_trampoline as *const ()
                                    as usize as u64;
                                *where_ptr.add(1) = descriptor_pointer as usize as u64;
                            }
                        }
                        _ => unreachable!(),
                    }
                    continue;
                }
                if kind == R_RELATIVE {
                    if (r.r_info >> 32) != 0 {
                        return Err(format!("{}: RELATIVE has a symbol", obj.name));
                    }
                    unsafe { *where_ptr = (obj.bias as u64).wrapping_add(r.r_addend as u64) };
                    continue;
                }
                if kind == R_IRELATIVE {
                    deferred_ifuncs.push(DeferredIfunc {
                        destination: where_ptr,
                        resolver: obj.bias.wrapping_add(r.r_addend as usize),
                    });
                    continue;
                }
                if kind != R_ABS64 && kind != R_GLOB_DAT && kind != R_JUMP_SLOT && kind != R_COPY {
                    return Err(format!("{}: unsupported relocation {kind}", obj.name));
                }
                let symbol_index = (r.r_info >> 32) as usize;
                let sym = if symbol_index == 0 {
                    ptr::null_mut()
                } else {
                    if obj.symtab.is_null() {
                        return Err(format!("{}: missing dynamic symbols", obj.name));
                    }
                    unsafe { obj.symtab.add(symbol_index) }
                };
                if kind == R_COPY {
                    let symbol =
                        unsafe { sym.as_ref() }.ok_or_else(|| "COPY without symbol".to_string())?;
                    let name = unsafe { obj.string(symbol.st_name as usize)? }.to_owned();
                    let mut size = symbol.st_size as usize;
                    if size == 0 {
                        for source_index in 0..self.objects.len() {
                            if !matches!(self.objects[source_index].kind, Kind::Memory) {
                                continue;
                            }
                            if let Some(definition) = self.lookup_mem_one(source_index, &name) {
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
                        *where_ptr = destination as u64;
                    }
                    self.copy_allocations.borrow_mut().push(destination);
                    self.copy_overrides
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(name, destination as usize);
                    continue;
                }
                let bind_now = obj.flags & 0x8 != 0 || obj.flags_1 & 0x1 != 0;
                if kind == R_JUMP_SLOT && self.lazy && !bind_now {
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
                        *where_ptr = __pengudroid_memdl_lazy_trampoline as *const () as usize as u64
                    };
                    continue;
                }
                let resolved = self.resolve(index, sym)?;
                if resolved.ifunc {
                    deferred_ifuncs.push(DeferredIfunc {
                        destination: where_ptr,
                        resolver: resolved.address,
                    });
                    continue;
                }
                let mut value = resolved.address as u64;
                if kind == R_ABS64 {
                    value = value.wrapping_add(r.r_addend as u64);
                }
                unsafe { *where_ptr = value };
            }
            Ok(())
        }

        fn relocate(&self, index: usize, deferred_ifuncs: &mut Vec<DeferredIfunc>) -> Result<()> {
            let obj = &self.objects[index];
            self.relocate_table(
                index,
                obj.rela,
                obj.relasz,
                if obj.relaent == 0 { 24 } else { obj.relaent },
                deferred_ifuncs,
            )?;
            self.relocate_table(index, obj.jmprel, obj.pltrelsz, 24, deferred_ifuncs)
        }

        fn protect(&self, index: usize) -> Result<()> {
            let obj = &self.objects[index];
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
            for p in &obj.phdr {
                if p.p_type != PT_LOAD || p.p_memsz == 0 {
                    continue;
                }
                let start = align_down(obj.bias as u64 + p.p_vaddr, page)?;
                let end = align_up(obj.bias as u64 + p.p_vaddr + p.p_memsz, page)?;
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

        fn initialize(&mut self, index: usize) -> Result<()> {
            let obj = &mut self.objects[index];
            if !matches!(obj.kind, Kind::Memory) || obj.initialized {
                return Ok(());
            }
            obj.initialized = true;
            unsafe {
                if obj.init != 0 {
                    let function: extern "C" fn() = std::mem::transmute(obj.ptr::<()>(obj.init)?);
                    function();
                }
                if obj.init_array != 0 {
                    let count = obj.init_array_size as usize / 8;
                    let array = obj.ptr::<u64>(obj.init_array)?;
                    for entry in 0..count {
                        let function = *array.add(entry);
                        if function != 0 {
                            let function: extern "C" fn() = std::mem::transmute(function as usize);
                            function();
                        }
                    }
                }
            }
            trace(format_args!("initialized {}", obj.name));
            Ok(())
        }

        fn symbol_count(&self, index: usize) -> usize {
            let obj = &self.objects[index];
            unsafe {
                if !obj.sysv_hash.is_null() {
                    return *obj.sysv_hash.add(1) as usize;
                }
                if obj.gnu_hash.is_null() {
                    return 0;
                }
                let h = obj.gnu_hash;
                let nbuckets = *h;
                let first = *h.add(1);
                let bloom_size = *h.add(2);
                if nbuckets == 0 || bloom_size == 0 {
                    return 0;
                }
                let buckets = h
                    .add(4)
                    .cast::<u64>()
                    .add(bloom_size as usize)
                    .cast::<u32>();
                let chains = buckets.add(nbuckets as usize);
                let mut last = first;
                for bucket in 0..nbuckets {
                    last = last.max(*buckets.add(bucket as usize));
                }
                if last < first {
                    return first as usize;
                }
                let mut count = last;
                loop {
                    let end = *chains.add((count - first) as usize) & 1 != 0;
                    count += 1;
                    if end {
                        return count as usize;
                    }
                }
            }
        }

        unsafe fn fill_dladdr(&self, address: usize, info: *mut libc::Dl_info) -> bool {
            let Some((index, obj)) = self.objects.iter().enumerate().find(|(_, obj)| {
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
            let mut nearest: Option<(u64, &libc::Elf64_Sym)> = None;
            for symbol_index in 0..self.symbol_count(index) {
                if obj.symtab.is_null() {
                    break;
                }
                let sym = &*obj.symtab.add(symbol_index);
                if sym.st_shndx == SHN_UNDEF
                    || sym.st_value == 0
                    || sym.st_value as usize > address.saturating_sub(obj.bias)
                {
                    continue;
                }
                if nearest
                    .as_ref()
                    .is_none_or(|(value, _)| sym.st_value >= *value)
                {
                    nearest = Some((sym.st_value, sym));
                }
            }
            if let Some((value, sym)) = nearest {
                (*info).dli_sname = obj.strtab.add(sym.st_name as usize);
                (*info).dli_saddr = (obj.bias + value as usize) as *mut c_void;
            }
            true
        }

        fn lookup_export(&self, name: &str) -> Result<*mut c_void> {
            if let Some(address) = self
                .copy_overrides
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(name)
            {
                return Ok(*address as *mut c_void);
            }
            for index in 0..self.objects.len() {
                if !matches!(self.objects[index].kind, Kind::Memory) {
                    continue;
                }
                if let Some(sym) = self.lookup_mem_one(index, name) {
                    let sym = unsafe { &*sym };
                    if sym.st_info & 0xf == STT_GNU_IFUNC {
                        let resolver = self.objects[index].bias + sym.st_value as usize;
                        return Ok(self.call_ifunc(resolver)? as *mut c_void);
                    }
                    return Ok((self.objects[index].bias + sym.st_value as usize) as *mut c_void);
                }
            }
            let system = self.system_lookup(name);
            if system.is_null() {
                Err(format!("symbol not found: {name}"))
            } else {
                Ok(system)
            }
        }
    }
}
