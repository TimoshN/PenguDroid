//! Standalone Android 17 process. Neither the glibc shim nor the host's
//! dynamic loader participates in loading any guest library.
use crate::{
    apk,
    runtime::{RuntimeArch, HOST_ARCH},
    sysroot::Layout,
};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;

mod stage;

const USAGE: &str = "pengudroid bionic stage-apk FILE NEW_DIR arm|arm64 [arm64]\n\
    pengudroid bionic --sysroot DIR [--arch arm|arm64] [--qemu] \
    (--apk FILE [--apk SPLIT] --list | --classpath APK/JAR/DEX [--classpath SPLIT] --main CLASS | --exec ANDROID-PIE) [-- ARGS...]";
const PINS: &str = include_str!("bionic/CP2A.260605.012.sha256");

#[derive(Debug)]
enum Entry {
    Main(String),
    List,
    Exec(PathBuf),
}

#[derive(Debug)]
struct Launch {
    root: PathBuf,
    arch: RuntimeArch,
    qemu: bool,
    entry: Entry,
    classpath: Vec<PathBuf>,
    args: Vec<String>,
}

impl Launch {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut root = None;
        let mut arch = None;
        let mut entry = None;
        let mut classpath = Vec::new();
        let mut qemu = false;
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            let mut value = || {
                it.next()
                    .filter(|v| !v.is_empty() && !v.starts_with('-'))
                    .ok_or_else(|| format!("{arg} needs a value"))
            };
            match arg.as_str() {
                "--sysroot" if root.is_none() => root = Some(PathBuf::from(value()?)),
                "--arch" if arch.is_none() => {
                    arch = Some(match value()?.as_str() {
                        "arm" | "armv7" => RuntimeArch::Arm,
                        "arm64" | "aarch64" => RuntimeArch::Arm64,
                        other => return Err(format!("unsupported ARM architecture {other}")),
                    })
                }
                "--qemu" if !qemu => qemu = true,
                "--apk" | "--classpath" => classpath.push(PathBuf::from(value()?)),
                "--exec" if entry.is_none() => entry = Some(Entry::Exec(PathBuf::from(value()?))),
                "--list" if entry.is_none() => entry = Some(Entry::List),
                "--main" if entry.is_none() => entry = Some(Entry::Main(value()?.clone())),
                "--" => break,
                _ => return Err(format!("unknown or conflicting argument {arg}")),
            }
        }
        let args: Vec<_> = it.cloned().collect();
        let entry = entry.ok_or("choose --main, --exec or --list")?;
        match &entry {
            Entry::Exec(_) if !classpath.is_empty() => {
                return Err("--exec does not take APKs".into())
            }
            Entry::Main(_) | Entry::List if classpath.is_empty() => {
                return Err("missing classpath".into())
            }
            Entry::List if !args.is_empty() => {
                return Err("--list does not take program arguments".into())
            }
            _ => {}
        }
        let arch = arch.unwrap_or(HOST_ARCH);
        if arch == RuntimeArch::X86_64 || (!qemu && arch != HOST_ARCH) {
            return Err(
                "select a matching ARM host or pass --arch arm|arm64 --qemu for testing".into(),
            );
        }
        Ok(Self {
            root: root.ok_or("missing --sysroot")?,
            arch,
            qemu,
            entry,
            classpath,
            args,
        })
    }

    fn run(&self) -> Result<i32, String> {
        if !Path::new("/usr/bin/bwrap").is_file() {
            return Err("native Bionic requires bubblewrap and user/mount/PID namespaces; not falling back to the host runtime".into());
        }
        let layout = Layout::detect(&self.root)?;
        if layout.data_only() {
            return Err("requires the full Android GSI, not a split/data-only runtime".into());
        }
        let arm = self.arch == RuntimeArch::Arm;
        let lib = self.arch.lib_dir();
        let abi = if arm { "armeabi-v7a" } else { "arm64-v8a" };
        let linker = if arm { "linker" } else { "linker64" };
        let vm = if arm { "dalvikvm32" } else { "dalvikvm64" };
        let linker = format!("/apex/com.android.runtime/bin/{linker}");
        let vm = format!("/apex/com.android.art/bin/{vm}");
        let system = &layout.android_root;
        for path in [
            linker.clone(),
            vm.clone(),
            format!("/apex/com.android.art/{lib}/libart.so"),
            format!("/apex/com.android.runtime/{lib}/bionic/libc.so"),
            format!("/apex/com.android.runtime/{lib}/bionic/libdl.so"),
            format!("/apex/com.android.runtime/{lib}/bionic/libdl_android.so"),
            format!("/apex/com.android.runtime/{lib}/bionic/libm.so"),
        ] {
            verify_platform(system, &path[1..], self.arch)?;
        }
        let (config, search) = linker_config(system, lib)?;
        let work = tempfile::Builder::new()
            .prefix("pengudroid-bionic-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .map_err(|e| format!("cannot create private workspace: {e}"))?;
        let config_path = work.path().join("ld.config.txt");
        std::fs::write(&config_path, config).map_err(|e| format!("linker configuration: {e}"))?;
        let mut files = Vec::new();
        let mut archives = Vec::new();
        for (i, path) in self.classpath.iter().enumerate() {
            let path = regular_file(path)?;
            let ext = path
                .extension()
                .and_then(|v| v.to_str())
                .unwrap_or_default();
            match ext {
                "apk" => archives.push(path.to_str().ok_or("non-UTF8 APK path")?.to_owned()),
                "dex" | "jar" if !matches!(self.entry, Entry::List) => {}
                _ => return Err(format!("unsupported input {}", path.display())),
            }
            let dest = format!("/app/{i}.{ext}");
            files.push((path, dest));
        }
        let libraries = apk::stage_original_libraries(work.path(), &archives, abi)?;
        let libs = libraries.path();
        let mut objects = std::fs::read_dir(libs)
            .map_err(|e| e.to_string())?
            .map(|r| r.map(|e| e.path()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        objects.sort();
        for path in &objects {
            check_elf(path, self.arch)?;
        }
        if objects.is_empty() {
            for path in &archives {
                if !apk::native_libs(path)?.is_empty() {
                    return Err(format!("APK has native libraries but none for {abi}"));
                }
            }
        }
        let boot = layout.boot_classpath_locations();
        let program = match &self.entry {
            Entry::Exec(path) => {
                let source = regular_file(path)?;
                check_program(&source, self.arch)?;
                // Multicall tools (e.g. toybox) dispatch on argv[0].
                let dest =
                    Path::new("/app/bin").join(path.file_name().ok_or("missing program name")?);
                Some((source, dest))
            }
            _ => None,
        };
        let command = || {
            // Fixed mounts, no inherited loader settings, network, home,
            // host sockets, or writable host data. Never retry unsandboxed.
            let mut cmd = Command::new("/usr/bin/bwrap");
            cmd.env_clear().args([
                "--die-with-parent",
                "--new-session",
                "--unshare-all",
                "--clearenv",
                "--proc",
                "/proc",
                "--dev",
                "/dev",
                "--tmpfs",
                "/tmp",
                "--tmpfs",
                "/data",
                "--dir",
                "/data/dalvik-cache",
                "--chdir",
                "/data",
            ]);
            cmd.arg("--ro-bind")
                .arg(system)
                .arg("/system")
                .args(["--symlink", "/system/apex", "/apex"])
                .arg("--ro-bind")
                .arg(&config_path)
                .arg("/linkerconfig/ld.config.txt")
                .arg("--ro-bind")
                .arg(libs)
                .arg("/app/lib");
            for (file, guest) in &files {
                cmd.arg("--ro-bind").arg(file).arg(guest);
            }
            if self.qemu {
                let runner = if arm {
                    "/usr/bin/qemu-arm-static"
                } else {
                    "/usr/bin/qemu-aarch64-static"
                };
                cmd.args(["--ro-bind", runner, "/qemu"]);
            }
            for (key, value) in [
                ("ANDROID_DATA", "/data"),
                ("ANDROID_ROOT", "/system"),
                ("ANDROID_ART_ROOT", "/apex/com.android.art"),
                ("ANDROID_RUNTIME_ROOT", "/apex/com.android.runtime"),
                ("ANDROID_I18N_ROOT", "/apex/com.android.i18n"),
                ("ANDROID_TZDATA_ROOT", "/apex/com.android.tzdata"),
                ("BOOTCLASSPATH", boot.as_str()),
                ("TMPDIR", "/tmp"),
                ("PATH", "/system/bin"),
            ] {
                cmd.args(["--setenv", key, value]);
            }
            if let Some((source, dest)) = &program {
                cmd.arg("--ro-bind").arg(source).arg(dest);
            }
            if matches!(self.entry, Entry::List) {
                // In listing mode the selected APK DSO is the linker's
                // main object. Java launches use the class loader instead.
                cmd.args(["--setenv", "LD_LIBRARY_PATH", &format!("{search}:/app/lib")]);
            }
            if self.qemu {
                cmd.arg("/qemu");
            }
            cmd.arg(&linker);
            cmd
        };
        eprintln!(
            "bionic: Android 17 {abi}, original {linker}, {} APK libraries",
            objects.len()
        );
        match &self.entry {
            Entry::Main(main) => {
                let cp = files
                    .iter()
                    .map(|(_, dest)| dest.as_str())
                    .collect::<Vec<_>>()
                    .join(":");
                let mut cmd = command();
                cmd.arg(&vm)
                    .args(["-Xint", "-Xmx256m", "-Ximage:/system/framework/boot.art"])
                    .arg(format!("-Xbootclasspath:{boot}"))
                    .arg(format!("-Djava.library.path=/app/lib:{search}"))
                    .args(["-cp", &cp, main])
                    .args(&self.args);
                run_child(&mut cmd)
            }
            Entry::Exec(_) => {
                let (_, dest) = program.as_ref().ok_or("missing guest program")?;
                run_child(command().arg(dest).args(&self.args))
            }
            Entry::List => {
                if objects.is_empty() {
                    return Err(format!("no {abi} libraries in APK input"));
                }
                let mut failed = 0;
                for path in &objects {
                    let name = path.file_name().unwrap();
                    eprintln!("bionic: --list {}", name.to_string_lossy());
                    if run_child(
                        command()
                            .arg("--list")
                            .arg(Path::new("/app/lib").join(name)),
                    )? != 0
                    {
                        failed += 1;
                    }
                }
                eprintln!(
                    "bionic: {} dependency lists, {failed} failed",
                    objects.len()
                );
                Ok(i32::from(failed != 0))
            }
        }
    }
}

fn regular_file(path: &Path) -> Result<PathBuf, String> {
    let path = path
        .canonicalize()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !path.is_file() {
        return Err(format!("not a regular file: {}", path.display()));
    }
    Ok(path)
}

fn check_elf(path: &Path, arch: RuntimeArch) -> Result<(), String> {
    let mut bytes = [0; 20];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes[..4] != *b"\x7fELF"
        || bytes[4] != arch.elf_class()
        || bytes[5] != 1
        || u16::from_le_bytes([bytes[16], bytes[17]]) != 3
        || RuntimeArch::from_elf_machine(u16::from_le_bytes([bytes[18], bytes[19]])) != Some(arch)
    {
        return Err(format!(
            "expected little-endian {} ET_DYN: {}",
            arch.label(),
            path.display()
        ));
    }
    Ok(())
}

/// ET_DYN alone also matches shared objects and glibc PIEs. Only dispatch
/// a program which declares the matching Android interpreter.
fn check_program(path: &Path, arch: RuntimeArch) -> Result<(), String> {
    use std::os::unix::fs::FileExt;
    check_elf(path, arch)?;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let read = |offset, buf: &mut [u8]| {
        file.read_exact_at(buf, offset)
            .map_err(|e| format!("{}: truncated ELF: {e}", path.display()))
    };
    let mut hdr = [0; 64];
    read(0, &mut hdr)?;
    let u16_at = |i| u16::from_le_bytes([hdr[i], hdr[i + 1]]);
    let word = |bytes: &[u8], at| {
        if arch == RuntimeArch::Arm {
            u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as u64
        } else {
            u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
        }
    };
    let (base, stride, count, ph_size, width, expected) = if arch == RuntimeArch::Arm {
        (
            word(&hdr, 28),
            u16_at(42),
            u16_at(44),
            32,
            4,
            b"/system/bin/linker\0".as_slice(),
        )
    } else {
        (
            word(&hdr, 32),
            u16_at(54),
            u16_at(56),
            56,
            8,
            b"/system/bin/linker64\0".as_slice(),
        )
    };
    let mut ph = [0; 56];
    if word(&hdr, 24) == 0 || stride != ph_size || count > 1024 {
        return Err("invalid Android executable header".into());
    }
    for i in 0..count {
        let offset = base
            .checked_add(u64::from(i) * u64::from(stride))
            .ok_or("ELF offset overflow")?;
        read(offset, &mut ph[..usize::from(stride)])?;
        if ph[..4] == 3u32.to_le_bytes() {
            // PT_INTERP
            if word(&ph, 4 * width) == expected.len() as u64 {
                let mut name = vec![0; expected.len()];
                read(word(&ph, width), &mut name)?;
                if name == expected {
                    return Ok(());
                }
            }
            break;
        }
    }
    Err(format!(
        "{}: missing or incompatible Android PT_INTERP",
        path.display()
    ))
}

fn verify_platform(system: &Path, relative: &str, arch: RuntimeArch) -> Result<(), String> {
    let path = regular_file(&system.join(relative))?;
    if !path.starts_with(system) {
        return Err(format!("runtime file escapes system tree: {relative}"));
    }
    check_elf(&path, arch)?;
    let expected = PINS
        .lines()
        .filter_map(|line| line.split_once("  "))
        .find_map(|(digest, name)| (relative == name).then_some(digest))
        .ok_or("missing runtime pin")?;
    let mut hash = Sha256::new();
    std::io::copy(
        &mut std::fs::File::open(path).map_err(|e| e.to_string())?,
        &mut hash,
    )
    .map_err(|e| e.to_string())?;
    if format!("{:x}", hash.finalize()) != expected {
        return Err(format!(
            "expected original CP2A.260605.012 {relative}; use a freshly extracted sysroot"
        ));
    }
    Ok(())
}

fn linker_config(system: &Path, lib: &str) -> Result<(String, String), String> {
    use std::fmt::Write;
    let mut names = Vec::new();
    let mut paths = vec![
        format!("/apex/com.android.runtime/{lib}/bionic"),
        format!("/apex/com.android.art/{lib}"),
        format!("/system/{lib}"),
    ];
    for entry in std::fs::read_dir(system.join("apex")).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            continue;
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "invalid APEX name")?;
        if !name.starts_with("com.android.") {
            continue;
        }
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err("invalid APEX name".into());
        }
        if entry.path().join(lib).is_dir() {
            let path = format!("/apex/{name}/{lib}");
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        if entry.path().join("javalib").is_dir() {
            names.push(name.replace('.', "_"));
        }
    }
    paths[3..].sort();
    names.sort();
    let search = paths.join(":");
    // There is no Android init/linkerconfig service here. ART locates the
    // system namespace and the namespaces of boot JARs by their visible
    // names. Share the platform graph, not separate instances of libc/ART.
    let mut config = format!(
        "dir.pd = /apex/com.android.art/bin
dir.pd = /system/apex/com.android.art/bin
dir.pd = /app
[pd]
namespace.default.visible = true
namespace.default.isolated = false
namespace.default.search.paths = {search}
additional.namespaces = {}
",
        names.join(",")
    );
    for name in names {
        for setting in [
            "visible = true",
            "isolated = true",
            "links = default",
            "link.default.allow_all_shared_libs = true",
        ] {
            writeln!(config, "namespace.{name}.{setting}").unwrap();
        }
    }
    Ok((config, search))
}

fn run_child(cmd: &mut Command) -> Result<i32, String> {
    let status = cmd.status().map_err(|e| {
        format!("cannot start private Android mount view (requires /usr/bin/bwrap): {e}")
    })?;
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)))
}

#[cfg(test)]
mod tests;

pub fn run(args: &[String]) -> i32 {
    if args == ["--help"] {
        println!("{USAGE}");
        return 0;
    }
    let result = if args.first().map(String::as_str) == Some("stage-apk") {
        stage::run(&args[1..]).map(|()| 0)
    } else {
        Launch::parse(args).and_then(|plan| plan.run())
    };
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("pengudroid bionic: {error}\n{USAGE}");
            1
        }
    }
}
