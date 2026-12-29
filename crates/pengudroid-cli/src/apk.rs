//! APK reading and binary `AndroidManifest.xml` (AXML) parsing.
//!
//! An APK is a ZIP archive whose `AndroidManifest.xml` is *not* text: it is the
//! compiled binary XML format produced by `aapt`. Reading it requires (a) ZIP
//! central-directory parsing with DEFLATE support and (b) a chunked AXML
//! parser. Both are implemented here on top of `miniz_oxide` for inflate.
//!
//! This module is the only place that understands the on-disk container format;
//! the rest of the CLI works with [`ApkInfo`].

use miniz_oxide::inflate::decompress_to_vec;
use std::path::PathBuf;

/// A `<meta-data>` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaValue {
    Str(String),
    Int(i32),
    /// TYPE_FLOAT's IEEE-754 bits, including signed zero and NaN payloads.
    FloatBits(u32),
    Bool(bool),
    /// `android:resource` — a resource id (stays an id, e.g. FileProvider's
    /// `@xml` meta-data is loaded with `Resources.getXml(resId)`).
    Ref(u32),
    /// `android:value="@type/name"` that `resources.arsc` could not resolve to
    /// a simple value. Resolved ones retain their scalar type, as the
    /// platform's manifest parser does (it reads `value` through a TypedArray,
    /// which follows the reference).
    ValueRef(u32),
}

/// A declared Android component (`activity`, `service`, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    /// Fully-qualified class name (already expanded against the package).
    pub name: String,
    /// `android:exported`, defaulting to the platform default when absent.
    pub exported: bool,
    /// `android:enabled`; components are enabled unless explicitly disabled.
    pub enabled: bool,
    /// True if this component handles the MAIN/LAUNCHER intent.
    pub is_launcher: bool,
    /// `android:theme` as a resource id, when the manifest names one.
    pub theme: Option<u32>,
    /// `android:authorities` of a `<provider>` (a `;`-separated list is kept
    /// verbatim, which is what `ProviderInfo.authority` expects).
    pub authority: Option<String>,
    /// Explicit android:process (including the leading ':' of private processes).
    pub process: Option<String>,
    /// Higher priority providers initialize first within their process.
    pub init_order: i32,
    /// `android:grantUriPermissions` of a `<provider>`.
    pub grant_uri_permissions: bool,
    /// Whether a service must not run inside the app's process.
    pub isolated_process: bool,
    /// Actions from service filters that do not require data or a MIME type.
    pub service_actions: Vec<String>,
    /// URI schemes in default VIEW activity filters with no other data constraints.
    pub default_view_schemes: Vec<String>,
    /// Literal DEFAULT + BROWSABLE VIEW targets for package-scoped queries.
    pub browsable_view_uris: Vec<String>,
    /// Whether a launch targeting the resumed instance uses onNewIntent.
    pub reuse_top: bool,
    /// The component's `<meta-data>` children.
    pub meta: Vec<(String, MetaValue)>,
    /// `android:screenOrientation` of an `<activity>`, as the
    /// `ActivityInfo.SCREEN_ORIENTATION_*` value (`-1` is `unspecified`).
    pub screen_orientation: Option<i32>,
    /// Manifest bitmask of configuration changes handled by the activity itself.
    pub config_changes: u32,
}

impl Component {
    pub fn is_launcher_activity(&self) -> bool {
        self.is_launcher && self.enabled && self.exported
    }
}

/// Everything PenguDroid extracts from a manifest.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApkInfo {
    pub package: String,
    /// Manifest split name; absent for the base APK.
    pub split_name: Option<String>,
    pub version_name: Option<String>,
    pub version_code: Option<u32>,
    pub version_code_major: Option<u32>,
    pub min_sdk: Option<u32>,
    pub target_sdk: Option<u32>,
    /// `android:label` when it is an inline string (not a resource reference).
    pub label: Option<String>,
    /// Resource-backed application label, resolved by Android for the current locale.
    pub label_res: Option<u32>,
    /// `android:name` of `<application>` (custom Application subclass).
    pub application_class: Option<String>,
    pub app_component_factory: Option<String>,
    pub application_process: Option<String>,
    pub extract_native_libs: Option<bool>,
    pub hardware_accelerated: Option<bool>,
    pub supports_rtl: bool,
    /// `android:theme` of `<application>` as a resource id.
    pub application_theme: Option<u32>,
    /// `android:networkSecurityConfig` of `<application>` as a resource id.
    pub network_security_config: Option<u32>,
    /// Explicit `android:usesCleartextTraffic`, including an explicit false.
    pub uses_cleartext_traffic: Option<bool>,
    /// `<meta-data>` children of `<application>`.
    pub application_meta: Vec<(String, MetaValue)>,
    pub activities: Vec<Component>,
    pub services: Vec<Component>,
    pub receivers: Vec<Component>,
    pub providers: Vec<Component>,
    pub permissions: Vec<String>,
    pub uses_features: Vec<String>,
    /// The MAIN/LAUNCHER activity, if one is declared.
    pub main_activity: Option<String>,
    /// Manifest component used by the launcher Intent, before alias resolution.
    pub launcher_component: Option<String>,
}

/// Android expands private process names; global names do not use class-name
/// resolution. A missing process inherits the containing application.
fn process_name(package: &str, name: Option<String>) -> Option<String> {
    name.filter(|s| !s.is_empty()).map(|s| {
        if s.starts_with(':') { format!("{package}{s}") } else { s }
    })
}

impl ApkInfo {
    /// Expand a manifest component name against the package, mirroring
    /// Android's own rules: `.Main` → `pkg.Main`, `Main` → `pkg.Main`,
    /// `a.b.C` → unchanged.
    pub fn resolve(&self, name: &str) -> String {
        if let Some(rest) = name.strip_prefix('.') {
            format!("{}.{}", self.package, rest)
        } else if !name.contains('.') {
            format!("{}.{}", self.package, name)
        } else {
            name.to_string()
        }
    }

    /// ApplicationInfo flags for the installed, code-bearing package.
    pub fn application_flags(&self) -> i32 {
        const HAS_CODE: i32 = 1 << 2;
        const SUPPORTS_SCREEN_DENSITIES: i32 = 1 << 13;
        const SUPPORTS_RTL: i32 = 1 << 22;
        const INSTALLED: i32 = 1 << 23;
        const EXTRACT_NATIVE_LIBS: i32 = 1 << 28;
        const HARDWARE_ACCELERATED: i32 = 1 << 29;
        let mut flags = HAS_CODE | SUPPORTS_SCREEN_DENSITIES | INSTALLED;
        if self.hardware_accelerated.unwrap_or(self.target_sdk.unwrap_or(37) >= 14) {
            flags |= HARDWARE_ACCELERATED;
        }
        if self.extract_native_libs.unwrap_or(true) {
            flags |= EXTRACT_NATIVE_LIBS;
        }
        if self.supports_rtl {
            flags |= SUPPORTS_RTL;
        }
        flags
    }

    pub fn long_version_code(&self) -> i64 {
        (i64::from(self.version_code_major.unwrap_or(0)) << 32)
            | i64::from(self.version_code.unwrap_or(1))
    }

    /// The hosted runtime only binds the application's primary process.
    /// A component without an explicit process inherits the application's.
    pub fn bind_providers(&self, classes: &DexClassIndex) -> Vec<Component> {
        let primary = self.application_process.as_deref().unwrap_or(&self.package);
        let mut providers: Vec<_> = self.providers.iter().filter(|provider| {
            if !provider.enabled || provider.process.as_deref().is_some_and(|p| p != primary) {
                return false;
            }
            // AppComponentFactory can supply its own ClassLoader and can
            // instantiate providers not defined in the initial DEX files.
            if self.app_component_factory.is_none() && !classes.contains(&provider.name) {
                println!("apphost: skipping provider {} (class not in the APK)", provider.name);
                return false;
            }
            true
        }).cloned().collect();
        providers.sort_by_key(|provider| std::cmp::Reverse(provider.init_order));
        providers
    }

    /// `android:screenOrientation` declared for `activity` (a resolved class
    /// name). An `<activity-alias>` adds a second entry for the same class
    /// without the attribute, so every entry is consulted.
    pub fn screen_orientation(&self, activity: &str) -> Option<i32> {
        self.activities
            .iter()
            .filter(|a| a.name == activity)
            .find_map(|a| a.screen_orientation)
    }

    /// The component to launch, if any.
    pub fn main_activity_name(&self) -> Option<&str> {
        self.main_activity.as_deref()
    }
}

/// Read and parse an APK at `path`.
pub fn read_apk(path: &str) -> Result<ApkInfo, String> {
    let archive = ApkFile::open(path)?;
    read_apk_metadata(|name| archive.extract(name))
}

/// Read and parse an APK that is already in memory.
pub fn read_apk_bytes(data: &[u8]) -> Result<ApkInfo, String> {
    let entries = read_central_directory(data)?;
    read_apk_metadata(|name| extract_entry(data, find_entry(&entries, name)?))
}

fn read_apk_metadata(extract: impl Fn(&str) -> Result<Vec<u8>, String>) -> Result<ApkInfo, String> {
    let (mut info, refs) = parse_axml(&extract("AndroidManifest.xml")?)?;
    let has_refs = |meta: &[(String, MetaValue)]| {
        meta.iter().any(|(_, value)| matches!(value, MetaValue::ValueRef(_)))
    };
    // Only read resources.arsc if an extracted field needs it, and share the
    // table between component strings and <meta-data>.
    if !refs.authorities.is_empty()
        || !refs.view_schemes.is_empty()
        || has_refs(&info.application_meta)
        || info
            .activities
            .iter()
            .chain(&info.services)
            .chain(&info.receivers)
            .chain(&info.providers)
            .any(|component| has_refs(&component.meta))
    {
        if let Ok(bytes) = extract("resources.arsc") {
            if let Ok(table) = ResourceTable::parse(&bytes) {
                resolve_meta_references(&mut info, &table);
                for (index, id) in refs.authorities {
                    if let Some(MetaValue::Str(authority)) = table.simple_value(id) {
                        info.providers[index].authority = Some(authority);
                    }
                }
                for (index, id) in refs.view_schemes {
                    if let Some(MetaValue::Str(scheme)) = table.simple_value(id) {
                        info.activities[index].default_view_schemes.push(scheme);
                    }
                }
            }
        }
    }
    Ok(info)
}

/// Replace every `ValueRef` in the manifest's `<meta-data>` with the value it
/// names in `table`, where that value is a string, integer or boolean.
fn resolve_meta_references(info: &mut ApkInfo, table: &ResourceTable<'_>) {
    let resolve = |meta: &mut Vec<(String, MetaValue)>| {
        for (_, value) in meta.iter_mut() {
            if let MetaValue::ValueRef(id) = *value {
                if let Some(resolved) = table.simple_value(id) {
                    *value = resolved;
                }
            }
        }
    };
    resolve(&mut info.application_meta);
    for component in info
        .activities
        .iter_mut()
        .chain(info.services.iter_mut())
        .chain(info.receivers.iter_mut())
        .chain(info.providers.iter_mut())
    {
        resolve(&mut component.meta);
    }
}

/// Just enough of `resources.arsc` to read simple values in the default
/// configuration (frameworks/base/libs/androidfw/include/androidfw/ResourceTypes.h).
struct ResourceTable<'a> {
    data: &'a [u8],
    strings: Vec<String>,
    /// `(package id, chunk offset of the package)`.
    packages: Vec<(u8, usize)>,
}
impl<'a> ResourceTable<'a> {
    fn parse(data: &'a [u8]) -> Result<Self, String> {
        if le_u16(data, 0)? != 0x0002 {
            return Err("not a resource table".into());
        }
        let header = le_u16(data, 2)? as usize;
        let mut table = ResourceTable {
            data,
            strings: Vec::new(),
            packages: Vec::new(),
        };
        let mut offset = header;
        while offset + 8 <= data.len() {
            let kind = le_u16(data, offset)?;
            let size = le_u32(data, offset + 4)? as usize;
            if size < 8 || offset + size > data.len() {
                break;
            }
            match kind {
                0x0001 if table.strings.is_empty() => {
                    table.strings = parse_string_pool(data, offset)?
                }
                0x0200 => table
                    .packages
                    .push((le_u32(data, offset + 8)? as u8, offset)),
                _ => {}
            }
            offset += size;
        }
        Ok(table)
    }
    /// The `(type, data)` of `id` in the default configuration, or else in the
    /// first configuration that has it. Follows up to eight references.
    fn value(&self, mut id: u32) -> Option<(u8, u32)> {
        for _ in 0..8 {
            let (kind, data) = self.entry(id)?;
            if kind != TYPE_REFERENCE {
                return Some((kind, data));
            }
            id = data;
        }
        None
    }
    fn simple_value(&self, id: u32) -> Option<MetaValue> {
        let (kind, data) = self.value(id)?;
        Some(match kind {
            TYPE_STRING => MetaValue::Str(self.strings.get(data as usize)?.clone()),
            TYPE_FLOAT => MetaValue::FloatBits(data),
            TYPE_INT_BOOLEAN => MetaValue::Bool(data != 0),
            // Decimal, hex and the four color encodings are all plain ints.
            0x10 | 0x11 | 0x1c..=0x1f => MetaValue::Int(data as i32),
            _ => return None,
        })
    }
    fn entry(&self, id: u32) -> Option<(u8, u32)> {
        let (package, kind, index) = (
            (id >> 24) as u8,
            ((id >> 16) & 0xff) as u8,
            (id & 0xffff) as usize,
        );
        let &(_, start) = self.packages.iter().find(|(p, _)| *p == package)?;
        let d = self.data;
        let package_size = le_u32(d, start + 4).ok()? as usize;
        let mut offset = start + le_u16(d, start + 2).ok()? as usize;
        let mut fallback = None;
        while offset + 8 <= start + package_size {
            let chunk = le_u16(d, offset).ok()?;
            let size = le_u32(d, offset + 4).ok()? as usize;
            if size < 8 {
                return None;
            }
            if chunk == 0x0201 && d.get(offset + 8) == Some(&kind) {
                if let Some(value) = Self::type_entry(d, offset, index) {
                    let config_size = le_u32(d, offset + 20).ok()? as usize;
                    let config = d.get(offset + 24..offset + 20 + config_size)?;
                    if config.iter().all(|b| *b == 0) {
                        return Some(value);
                    }
                    fallback.get_or_insert(value);
                }
            }
            offset += size;
        }
        fallback
    }
    /// Entry `index` of the `ResTable_type` chunk at `chunk`, if it is simple.
    fn type_entry(d: &[u8], chunk: usize, index: usize) -> Option<(u8, u32)> {
        let flags = *d.get(chunk + 9)?;
        let count = le_u32(d, chunk + 12).ok()? as usize;
        let entries = chunk + le_u32(d, chunk + 16).ok()? as usize;
        let offsets = chunk + le_u16(d, chunk + 2).ok()? as usize;
        let entry_offset = if flags & 0x01 != 0 {
            // FLAG_SPARSE: sorted {u16 index, u16 offset / 4} pairs.
            (0..count).find_map(|i| {
                let at = offsets + i * 4;
                (le_u16(d, at).ok()? as usize == index)
                    .then(|| le_u16(d, at + 2).ok().map(|o| o as usize * 4))
                    .flatten()
            })?
        } else if flags & 0x02 != 0 {
            // FLAG_OFFSET16: u16 offset / 4, 0xffff for "no entry".
            if index >= count {
                return None;
            }
            let raw = le_u16(d, offsets + index * 2).ok()?;
            if raw == 0xffff {
                return None;
            }
            raw as usize * 4
        } else {
            if index >= count {
                return None;
            }
            let raw = le_u32(d, offsets + index * 4).ok()?;
            if raw == NO_INDEX {
                return None;
            }
            raw as usize
        };
        let entry = entries + entry_offset;
        let entry_flags = le_u16(d, entry + 2).ok()?;
        if entry_flags & 0x0008 != 0 {
            // FLAG_COMPACT: {u16 key, u16 flags with the type in the high byte, u32 data}.
            return Some(((entry_flags >> 8) as u8, le_u32(d, entry + 4).ok()?));
        }
        if entry_flags & 0x0001 != 0 {
            return None;
        } // FLAG_COMPLEX: a bag
        let value = entry + le_u16(d, entry).ok()? as usize;
        Some((*d.get(value + 3)?, le_u32(d, value + 4).ok()?))
    }
}

// ---------------------------------------------------------------------------
// Little-endian read helpers (every access is bounds-checked; nothing panics).
// ---------------------------------------------------------------------------

fn le_u16(d: &[u8], o: usize) -> Result<u16, String> {
    let b = d
        .get(o..o + 2)
        .ok_or_else(|| format!("truncated u16 at offset {o}"))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn le_u32(d: &[u8], o: usize) -> Result<u32, String> {
    let b = d
        .get(o..o + 4)
        .ok_or_else(|| format!("truncated u32 at offset {o}"))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

// ---------------------------------------------------------------------------
// ZIP container
// ---------------------------------------------------------------------------

/// One entry from the ZIP central directory.
struct ZipEntry {
    name: String,
    /// Compression method: 0 = stored, 8 = deflate.
    method: u16,
    compressed_size: usize,
    /// Offset of the matching local file header.
    local_offset: usize,
}

/// Locate the End Of Central Directory record. The record is at least 22 bytes
/// and is followed by an optional comment of up to 65535 bytes, so we scan the
/// last 65557 bytes backwards for its signature.
fn find_eocd(data: &[u8]) -> Result<usize, String> {
    if data.len() < 22 {
        return Err("file is too small to be a ZIP archive".into());
    }
    let window = data.len().min(65557);
    let start = data.len() - window;
    // i is the candidate EOCD start; the record must fit entirely.
    for i in (start..=data.len() - 22).rev() {
        if data[i..i + 4] == [0x50, 0x4b, 0x05, 0x06] {
            return Ok(i);
        }
    }
    Err("ZIP end-of-central-directory record not found".into())
}

/// Parse the central directory into a list of entries.
fn read_central_directory(data: &[u8]) -> Result<Vec<ZipEntry>, String> {
    let eocd = find_eocd(data)?;
    let total_entries = le_u16(data, eocd + 10)? as usize;
    let cd_size = le_u32(data, eocd + 12)? as usize;
    let cd_offset = le_u32(data, eocd + 16)? as usize;
    let cd = data[..eocd].get(cd_offset..cd_offset.saturating_add(cd_size))
        .ok_or("central directory outside ZIP")?;
    parse_central_directory(cd, total_entries)
}

fn parse_central_directory(data: &[u8], total_entries: usize) -> Result<Vec<ZipEntry>, String> {
    if total_entries > data.len() / 46 {
        return Err("truncated ZIP central directory".into());
    }
    let mut out = Vec::with_capacity(total_entries);
    let mut off = 0;
    for n in 0..total_entries {
        if le_u32(data, off)? != 0x0201_4b50 {
            return Err(format!("bad central directory signature for entry {n}"));
        }
        let method = le_u16(data, off + 10)?;
        let compressed_size = le_u32(data, off + 20)? as usize;
        let name_len = le_u16(data, off + 28)? as usize;
        let extra_len = le_u16(data, off + 30)? as usize;
        let comment_len = le_u16(data, off + 32)? as usize;
        let local_offset = le_u32(data, off + 42)? as usize;

        let name_start = off + 46;
        let name_bytes = data
            .get(name_start..name_start + name_len)
            .ok_or_else(|| format!("truncated filename for entry {n}"))?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();

        out.push(ZipEntry {
            name,
            method,
            compressed_size,
            local_offset,
        });
        off = name_start + name_len + extra_len + comment_len;
    }
    Ok(out)
}

fn entry_data_start(data: &[u8], entry: &ZipEntry) -> Result<usize, String> {
    local_payload_offset(data, entry.local_offset, &entry.name)
}

fn local_payload_offset(data: &[u8], l: usize, name: &str) -> Result<usize, String> {
    if le_u32(data, l)? != 0x0403_4b50 {
        return Err(format!("bad local header signature for `{name}`"));
    }
    // The local header stores its own filename/extra lengths, which may differ
    // from the central directory's, so read them from here.
    let name_len = le_u16(data, l + 26)? as usize;
    let extra_len = le_u16(data, l + 28)? as usize;
    Ok(l + 30 + name_len + extra_len)
}

/// Extract (and, for DEFLATE entries, inflate) a single entry's bytes.
fn extract_entry(data: &[u8], entry: &ZipEntry) -> Result<Vec<u8>, String> {
    let data_start = entry_data_start(data, entry)?;
    let data_end = data_start + entry.compressed_size;
    let compressed = data
        .get(data_start..data_end)
        .ok_or_else(|| format!("truncated data for `{}`", entry.name))?;

    inflate_entry(entry, compressed)
}

fn inflate_entry(entry: &ZipEntry, compressed: &[u8]) -> Result<Vec<u8>, String> {
    match entry.method {
        0 => Ok(compressed.to_vec()),
        8 => decompress_to_vec(compressed)
            .map_err(|e| format!("inflate failed for `{}`: {e:?}", entry.name)),
        m => Err(format!("unsupported compression method {m} for `{}`", entry.name)),
    }
}

fn find_entry<'a>(entries: &'a [ZipEntry], name: &str) -> Result<&'a ZipEntry, String> {
    entries.iter().find(|entry| entry.name == name).ok_or_else(|| format!("no entry `{name}`"))
}

/// File-backed ZIP access for startup metadata. In particular, do not read the
/// whole 216 MiB WebView APK a second time after Android verifies its signer.
struct ApkFile {
    file: std::fs::File,
    len: u64,
    entries: Vec<ZipEntry>,
}

impl ApkFile {
    fn open(path: &str) -> Result<Self, String> {
        Self::open_inner(path).map_err(|e| format!("cannot read APK `{path}`: {e}"))
    }

    fn open_inner(path: &str) -> Result<Self, String> {
        use std::os::unix::fs::FileExt;
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        let tail_len = len.min(65_557) as usize;
        let mut tail = vec![0; tail_len];
        let tail_start = len - tail_len as u64;
        file.read_exact_at(&mut tail, tail_start).map_err(|e| e.to_string())?;
        let end = find_eocd(&tail)?;
        let size = le_u32(&tail, end + 12)? as usize;
        let offset = le_u32(&tail, end + 16)? as u64;
        let count = le_u16(&tail, end + 10)? as usize;
        if count > size / 46 || offset + size as u64 > tail_start + end as u64 {
            return Err("central directory outside ZIP".into());
        }
        // ZIP32 stores the entry count in 16 bits and the three variable
        // fields of each entry are 16 bits as well. Limit allocation even for
        // an invalid EOCD which points into a very large or sparse file.
        const MAX_DIRECTORY_BYTES: usize = 64 * 1024 * 1024;
        if size > MAX_DIRECTORY_BYTES {
            return Err("ZIP central directory exceeds metadata read limit".into());
        }
        let mut directory = vec![0; size];
        file.read_exact_at(&mut directory, offset).map_err(|e| e.to_string())?;
        let entries = parse_central_directory(&directory, count)?;
        Ok(Self { file, len, entries })
    }

    fn extract(&self, name: &str) -> Result<Vec<u8>, String> {
        use std::os::unix::fs::FileExt;
        let entry = find_entry(&self.entries, name)?;
        let offset = entry.local_offset as u64;
        let mut header = [0; 30];
        self.file.read_exact_at(&mut header, offset).map_err(|e| e.to_string())?;
        let start = offset + local_payload_offset(&header, 0, name)? as u64;
        if start + entry.compressed_size as u64 > self.len {
            return Err(format!("truncated data for `{name}`"));
        }
        let mut payload = vec![0; entry.compressed_size];
        self.file.read_exact_at(&mut payload, start).map_err(|e| e.to_string())?;
        if entry.method == 0 { Ok(payload) } else { inflate_entry(entry, &payload) }
    }
}

static RUNTIME_DEX_CLASSPATH: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The unpacked DEX path used only for code loading. ApplicationInfo and all
/// signature verification continue to reference the original APK.
pub fn runtime_dex_class_path() -> Option<&'static str> {
    RUNTIME_DEX_CLASSPATH.get().map(String::as_str)
}

fn dex_source_stamp(path: &str) -> Result<String, String> {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    let metadata = std::fs::metadata(&canonical)
        .map_err(|error| format!("cannot stat {}: {error}", canonical.display()))?;
    use std::os::unix::fs::MetadataExt;
    Ok(format!("{:?}:{}:{}:{}:{}:{}:{}:{}", canonical, metadata.len(), metadata.dev(),
        metadata.ino(), metadata.mtime(), metadata.mtime_nsec(), metadata.ctime(), metadata.ctime_nsec()))
}

fn dex_source_manifest(classpath: &[String]) -> Result<String, String> {
    Ok(classpath.iter().map(|path| dex_source_stamp(path)).collect::<Result<Vec<_>, _>>()?.join("\n"))
}

fn dex_source_digests(classpath: &[String]) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut result = Vec::new();
    for path in classpath {
        let mut file = std::fs::File::open(path).map_err(|e| format!("cannot open `{path}`: {e}"))?;
        let mut digest = Sha256::new();
        std::io::copy(&mut file, &mut digest).map_err(|e| format!("cannot hash `{path}`: {e}"))?;
        result.push(format!("{:x}", digest.finalize()));
    }
    Ok(result.join("\n"))
}

fn valid_dex_classpath(root: &std::path::Path, cached: &str) -> bool {
    let mut paths = cached.split(':').peekable();
    paths.peek().is_some() && paths.all(|path| {
        let path = std::path::Path::new(path);
        path.parent() == Some(root) && path.symlink_metadata().is_ok_and(|metadata| {
            !metadata.file_type().is_symlink()
                && (metadata.is_dir() || (metadata.is_file() && metadata.len() >= 112))
        })
    })
}

/// Materialise DEX as ordinary files when ART could not mmap their ZIP payloads
/// directly. The original signed APK is never modified. A quick file stamp
/// covers normal relaunches; if an RPM changes the path/inode, compare the
/// ordered APK/split digests before invalidating the extracted DEX/resources.
pub fn prepare_runtime_dex_class_path(classpath: &[String]) -> Result<Option<String>, String> {
    if classpath.is_empty() {
        return Ok(None);
    }
    let Some(prefix) = std::env::var_os("PENGUDROID_PREFIX") else {
        return Ok(None);
    };
    let direct = std::env::var("PENGUDROID_APK_CLASSPATH").as_deref() == Ok("1");
    let cached = runtime_dex_cache(classpath, std::path::Path::new(&prefix), direct)?;
    if let Some(cached) = &cached {
        let _ = RUNTIME_DEX_CLASSPATH.set(cached.clone());
    }
    Ok(cached)
}

fn runtime_dex_cache(
    classpath: &[String],
    prefix: &std::path::Path,
    direct: bool,
) -> Result<Option<String>, String> {
    if direct {
        // Keep the APK locations and ZIP resources visible to PathClassLoader.
        // Do not publish a cached DEX path or change any existing OAT links.
        println!("dex-cache: direct APK class path ({} APKs)", classpath.len());
        return Ok(None);
    }
    prepare_dex_cache(classpath, &prefix.join("code_cache/pengudroid-dex-v2"))
}

/// Validate an existing receipt only. An early Qt check never extracts or
/// replaces files and never publishes a class path to the daemon. The guest
/// checks the source stamp again and owns all cache misses and OAT links.
pub(crate) fn existing_dex_cache(classpath: &[String], root: &std::path::Path) -> Result<Option<String>, String> {
    let manifest = dex_source_manifest(classpath)?;
    let manifest_path = root.join("sources-v3");
    let digest_path = root.join("content-sha256");
    let paths_path = root.join("classpath-v2");
    if let Some(cached) = std::fs::read_to_string(&paths_path).ok()
        .filter(|cached| valid_dex_classpath(root, cached))
    {
        if std::fs::read_to_string(&manifest_path).ok().as_deref() == Some(manifest.as_str()) {
            println!("dex-cache: using cached DEX/resources ({} class-path entries); original APK is unchanged", cached.split(':').count());
            return Ok(Some(cached));
        }
        if let Ok(previous) = std::fs::read_to_string(&digest_path) {
            let started = std::time::Instant::now();
            if dex_source_digests(classpath)? == previous && dex_source_manifest(classpath)? == manifest {
                let mut pending = tempfile::NamedTempFile::new_in(root)
                    .map_err(|e| format!("cannot create APK source stamp: {e}"))?;
                std::io::Write::write_all(&mut pending, manifest.as_bytes())
                    .and_then(|()| pending.persist(&manifest_path).map_err(|e| e.error))
                    .map_err(|e| format!("cannot refresh APK source stamp: {e}"))?;
                println!("dex-cache: APK content unchanged after path or metadata change (SHA-256 in {} ms); reusing DEX/resources", started.elapsed().as_millis());
                return Ok(Some(cached));
            }
        }
    }

    Ok(None)
}

fn prepare_dex_cache(classpath: &[String], root: &std::path::Path) -> Result<Option<String>, String> {
    use sha2::{Digest, Sha256};
    if let Some(cached) = existing_dex_cache(classpath, root)? {
        return Ok(Some(cached));
    }
    let manifest = dex_source_manifest(classpath)?;
    let started = std::time::Instant::now();
    let mut sources = Vec::new();
    // Even aligned, stored DEX needs an individual location when the RPM
    // supplies per-DEX ODEX/VDEX rather than an oat file for the whole APK.
    let mut needs_unpack = classpath.iter().any(|apk| precompiled_odex_count(apk) > 0);
    for path in classpath {
        let data = std::fs::read(path).map_err(|e| format!("cannot read `{path}`: {e}"))?;
        let entries = read_central_directory(&data)?;
        for entry in entries.iter().filter(|entry| entry.name.ends_with(".dex")) {
            if entry.method != 0 || entry_data_start(&data, entry)? % 4 != 0 {
                needs_unpack = true;
            }
        }
        sources.push((data, entries));
    }
    if !needs_unpack {
        return Ok(None);
    }

    if let Some(parent) = root.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let staging = root.with_extension(format!("tmp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)
        .map_err(|error| format!("cannot create {}: {error}", staging.display()))?;
    let mut outputs = Vec::<String>::new();
    let mut resource_outputs = Vec::<String>::new();
    let mut digests = Vec::new();
    let mut dex_count = 0usize;
    for (source_index, (data, entries)) in sources.iter().enumerate() {
        digests.push(format!("{:x}", Sha256::digest(data)));
        for entry in entries.iter().filter(|entry| entry.name.ends_with(".dex")) {
            let name = entry.name.replace('/', "_");
            let output = staging.join(format!("{source_index:03}-{name}"));
            let bytes = extract_entry(data, entry)?;
            std::fs::write(&output, &bytes)
                .map_err(|error| format!("cannot write {}: {error}", output.display()))?;
            let mut permissions = std::fs::metadata(&output)
                .map_err(|error| error.to_string())?
                .permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(&output, permissions).map_err(|error| error.to_string())?;
            outputs.push(root.join(output.file_name().unwrap()).display().to_string());
            dex_count += 1;
        }
        // DexPathList explicitly supports directories for resource lookup.
        // Preserve every non-DEX entry's relative path so getResource() and
        // getResourceAsStream() keep working without the original APK on the
        // class path. AssetManager/sourceDir still use the original as well.
        let resource_root = staging.join(format!("resources-{source_index:03}"));
        let mut has_resources = false;
        for entry in entries.iter().filter(|entry| !entry.name.ends_with(".dex")) {
            if entry.name.is_empty() || entry.name.ends_with('/') {
                continue;
            }
            let relative = std::path::Path::new(&entry.name);
            if relative.is_absolute()
                || !relative
                    .components()
                    .all(|component| matches!(component, std::path::Component::Normal(_)))
            {
                return Err(format!("unsafe resource path in APK: {}", entry.name));
            }
            let output = resource_root.join(relative);
            if let Some(parent) = output.parent() {
                std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            let bytes = extract_entry(data, entry)?;
            std::fs::write(&output, &bytes).map_err(|error| error.to_string())?;
            has_resources = true;
        }
        if has_resources {
            resource_outputs.push(root.join(resource_root.file_name().unwrap()).display().to_string());
        }
    }
    outputs.extend(resource_outputs);
    if dex_count == 0 {
        let _ = std::fs::remove_dir_all(&staging);
        return Ok(None);
    }
    let cached_classpath = outputs.join(":");
    if dex_source_manifest(classpath)? != manifest {
        let _ = std::fs::remove_dir_all(&staging);
        return Err("APK changed while preparing DEX cache".into());
    }
    std::fs::write(staging.join("sources-v3"), &manifest).map_err(|e| e.to_string())?;
    std::fs::write(staging.join("content-sha256"), digests.join("\n")).map_err(|e| e.to_string())?;
    std::fs::write(staging.join("classpath-v2"), &cached_classpath).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(root);
    std::fs::rename(&staging, root).map_err(|error| error.to_string())?;
    println!(
        "dex-cache: unpacked {} DEX file(s) plus resources in {} ms; original APK is unchanged",
        dex_count,
        started.elapsed().as_millis()
    );
    Ok(Some(cached_classpath))
}

pub fn report_precompiled_odex(classpath: &[String], dex_paths: &str, enabled: bool) -> Option<usize> {
    match install_precompiled_odex(classpath, dex_paths, enabled) {
        Ok(count) => {
            if count > 0 {
                println!("dex-cache: {count} precompiled odex/vdex pair(s) installed beside the DEX files");
            }
            Some(count)
        }
        Err(error) => {
            eprintln!("dex-cache: {error}");
            None
        }
    }
}

/// `<APK dir>/oat/<isa>/<APK stem>` (`arm64`, or `arm` on the ARMv7hl
/// phones): where the package ships the build host's ahead-of-time output of
/// `tools/aot-compile-apk.sh` for this APK (`000-classes.odex`,
/// `000-classes.vdex`, `000-classes2.odex`, ...).
pub fn precompiled_odex_dir(apk: &str) -> Option<PathBuf> {
    let path = PathBuf::from(apk);
    let stem = path.file_stem()?.to_str()?;
    Some(path.parent()?.join("oat").join(android_isa()).join(stem))
}

/// Number of DEX files compiled ahead of time for `apk`.
pub fn precompiled_odex_count(apk: &str) -> usize {
    precompiled_odex_dir(apk)
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().extension().is_some_and(|x| x == "odex"))
                .count()
        })
        .unwrap_or(0)
}

/// The instruction set name ART uses in `oat/<isa>/` paths for this build.
fn android_isa() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "arm" => "arm",
        "x86_64" => "x86_64",
        "x86" => "x86",
        other => other,
    }
}

/// Make the precompiled odex and vdex of every unpacked DEX file available
/// where ART looks for them.
///
/// `OatFileAssistant::DexLocationToOdexFilename` forms the odex name by
/// replacing the extension with `.odex` and inserting an `oat/<isa>`
/// directory: `<dex dir>/oat/arm64/000-classes.odex` for `000-classes.dex`.
/// ART accepts the pair only while the dex checksums, the class loader
/// context and the boot class path checksums match, which ties it to exactly
/// the APK the package ships.
///
/// The odex is *linked*, not copied: ART maps its code segment executable, and
/// the DEX cache lives under the user's home directory, which Aurora mounts
/// `noexec` ("Failed to map ELF file segment 2 ... Permission denied"). The
/// package's own copy under /opt/app is mapped executable like its native
/// libraries. Where a link cannot be made the file is copied for hosts whose
/// home directory allows it.
fn install_precompiled_odex(classpath: &[String], dex_paths: &str, enabled: bool) -> Result<usize, String> {
    let mut installed = 0;
    for dex in dex_paths.split(':').filter(|path| path.ends_with(".dex")) {
        let dex_path = PathBuf::from(dex);
        let Some(name) = dex_path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(dex_dir) = dex_path.parent() else { continue };
        let oat_dir = dex_dir.join("oat").join(android_isa());
        // `<class-path index>-<entry>`: the archive the DEX file came from.
        let Some(index) = name.split('-').next().and_then(|i| i.parse::<usize>().ok()) else {
            continue;
        };
        let Some(apk) = classpath.get(index) else { continue };
        let Some(source_dir) = precompiled_odex_dir(apk) else {
            continue;
        };
        let stem = name.strip_suffix(".dex").unwrap_or(name);
        let artifacts = [format!("{stem}.odex"), format!("{stem}.vdex")];
        if !enabled || !artifacts.iter().all(|name| source_dir.join(name).is_file()) {
            // A DEX cache can now outlive the RPM that supplied these links.
            // A new release without a complete pair must not use the old code.
            for name in artifacts {
                match std::fs::remove_file(oat_dir.join(name)) {
                    Ok(()) => {},
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
                    Err(e) => return Err(format!("cannot remove stale AOT artifact: {e}")),
                }
            }
            continue;
        }
        std::fs::create_dir_all(&oat_dir)
            .map_err(|error| format!("cannot create {}: {error}", oat_dir.display()))?;
        for name in artifacts {
            let source = source_dir.join(&name);
            let target = oat_dir.join(&name);
            let current = std::fs::read_link(&target).ok();
            if current.as_deref() == Some(source.as_path()) {
                continue;
            }
            #[cfg(unix)]
            {
                let _ = std::fs::remove_file(&target);
                if std::os::unix::fs::symlink(&source, &target).is_ok() {
                    continue;
                }
            }
            #[cfg(not(unix))]
            let _ = std::fs::remove_file(&target);
            std::fs::copy(&source, &target)
                .map_err(|error| format!("cannot install {}: {error}", target.display()))?;
            let mut permissions = std::fs::metadata(&target)
                .map_err(|error| error.to_string())?
                .permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(&target, permissions).map_err(|error| error.to_string())?;
        }
        installed += 1;
    }
    Ok(installed)
}

/// Extract the raw `AndroidManifest.xml` bytes from an APK.
pub fn extract_manifest(path: &str) -> Result<Vec<u8>, String> {
    let data = std::fs::read(path).map_err(|e| format!("cannot read `{path}`: {e}"))?;
    let entries = read_central_directory(&data)?;
    let entry = entries
        .iter()
        .find(|e| e.name == "AndroidManifest.xml")
        .ok_or_else(|| format!("`{path}` contains no AndroidManifest.xml"))?;
    extract_entry(&data, entry)
}

/// List the entry names in an APK's central directory.
pub fn apk_entries(path: &str) -> Result<Vec<String>, String> {
    let data = std::fs::read(path).map_err(|e| format!("cannot read `{path}`: {e}"))?;
    apk_entries_bytes(&data)
}

/// List the entry names of an in-memory ZIP/APK.
pub fn apk_entries_bytes(data: &[u8]) -> Result<Vec<String>, String> {
    let entries = read_central_directory(data)?;
    Ok(entries.into_iter().map(|e| e.name).collect())
}

/// A native library shipped inside an APK (an entry under `lib/<abi>/`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeLib {
    /// Android ABI directory, e.g. `x86_64`, `arm64-v8a`.
    pub abi: String,
    /// File name, e.g. `libfoo.so`.
    pub file: String,
    /// Full archive entry name, e.g. `lib/x86_64/libfoo.so`.
    pub entry: String,
}

impl NativeLib {
    /// The base name without the `lib` prefix and `.so` suffix, useful for
    /// comparing against a `DT_NEEDED` entry (e.g. `libfoo.so` -> `foo`).
    #[allow(dead_code)] // used by dependency matching on the next milestone
    pub fn base(&self) -> &str {
        let stem = self.file.strip_suffix(".so").unwrap_or(&self.file);
        stem.strip_prefix("lib").unwrap_or(stem)
    }
}

/// List the native libraries in an APK across every ABI it ships.
pub fn native_libs(path: &str) -> Result<Vec<NativeLib>, String> {
    Ok(native_lib_entries(ApkFile::open(path)?.entries.into_iter().map(|entry| entry.name)))
}

/// Keep the originals separate from both the prepared ELF cache and installed
/// libraries. The supervising launcher owns this directory until ART exits.
pub(crate) fn stage_original_libraries(
    cache: &std::path::Path,
    apks: &[String],
    abi: &str,
) -> Result<tempfile::TempDir, String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let cache = cache.canonicalize().map_err(|e| format!("{}: {e}", cache.display()))?;
    let dir = tempfile::Builder::new().prefix("apk-libs-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(cache).map_err(|e| format!("cannot stage APK libraries: {e}"))?;
    let prefix = format!("lib/{abi}/");
    for path in apks {
        let apk = ApkFile::open(path)?;
        for entry in &apk.entries {
            let Some(name) = entry.name.strip_prefix(&prefix) else { continue };
            if !name.ends_with(".so") || name.contains('/') {
                continue;
            }
            // Fail on collisions, including duplicates across split APKs.
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true)
                .mode(0o400).open(dir.path().join(name))
                .map_err(|e| format!("cannot stage {} from {path}: {e}", entry.name))?;
            let bytes = apk.extract(&entry.name)?;
            file.write_all(&bytes).map_err(|e| format!("cannot write {name}: {e}"))?;
        }
    }
    Ok(dir)
}

/// List the native libraries of an in-memory APK.
pub fn native_libs_bytes(data: &[u8]) -> Result<Vec<NativeLib>, String> {
    Ok(native_lib_entries(apk_entries_bytes(data)?))
}

fn native_lib_entries(entries: impl IntoIterator<Item = String>) -> Vec<NativeLib> {
    let mut out = Vec::new();
    for entry in entries {
        // Shape: lib/<abi>/<file>.so
        let parts: Vec<&str> = entry.split('/').collect();
        if parts.len() == 3 && parts[0] == "lib" && parts[2].ends_with(".so") {
            out.push(NativeLib {
                abi: parts[1].to_string(),
                file: parts[2].to_string(),
                entry,
            });
        }
    }
    out.sort_by(|a, b| (&a.abi, &a.file).cmp(&(&b.abi, &b.file)));
    out
}

/// Extract a named entry from an APK (any file, not just the manifest).
pub fn extract_named(path: &str, name: &str) -> Result<Vec<u8>, String> {
    let data = std::fs::read(path).map_err(|e| format!("cannot read `{path}`: {e}"))?;
    extract_named_bytes(&data, name)
}

/// Extract a named entry from an in-memory ZIP/APK.
pub fn extract_named_bytes(data: &[u8], name: &str) -> Result<Vec<u8>, String> {
    let entries = read_central_directory(data)?;
    let entry = entries
        .iter()
        .find(|e| e.name == name)
        .ok_or_else(|| format!("no entry `{name}`"))?;
    extract_entry(data, entry)
}

/// Extract every entry whose name starts with `prefix` into `dest`, stripping the
/// prefix. Returns the number of bytes written (0 when nothing matched).
///
/// Used to materialise an APK's `assets/` so an app that opens relative paths
/// against its working directory can find them.
pub fn extract_prefix(path: &str, prefix: &str, dest: &std::path::Path) -> Result<u64, String> {
    let data = std::fs::read(path).map_err(|e| format!("cannot read `{path}`: {e}"))?;
    let entries = read_central_directory(&data)?;
    let mut written = 0u64;
    for entry in &entries {
        let Some(rel) = entry.name.strip_prefix(prefix) else {
            continue;
        };
        if rel.is_empty() || rel.ends_with('/') {
            continue;
        }
        // Refuse to escape the destination.
        if rel.split('/').any(|p| p == "..") {
            continue;
        }
        let target = dest.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let bytes = extract_entry(&data, entry)?;
        std::fs::write(&target, &bytes)
            .map_err(|e| format!("cannot write {}: {e}", target.display()))?;
        written += bytes.len() as u64;
    }
    Ok(written)
}

/// Definitions from every `classes*.dex` in one or more APKs. Building this
/// index once avoids re-reading and re-scanning the whole APK for every
/// manifest provider. Unlike a byte search, `class_defs` proves that the class
/// is defined here rather than merely referenced by another class.
#[derive(Default)]
pub struct DexClassIndex {
    descriptors: std::collections::HashSet<String>,
}

impl DexClassIndex {
    pub fn extend_from_apk(&mut self, path: &str) -> Result<(), String> {
        let data = std::fs::read(path).map_err(|e| format!("cannot read `{path}`: {e}"))?;
        let entries = read_central_directory(&data)?;
        for entry in entries.iter().filter(|entry| entry.name.ends_with(".dex")) {
            let bytes = extract_entry(&data, entry)?;
            self.extend_from_dex_bytes(&bytes);
        }
        Ok(())
    }

    pub fn extend_from_dex_file(&mut self, path: &std::path::Path) -> Result<(), String> {
        let bytes = std::fs::read(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        self.extend_from_dex_bytes(&bytes);
        Ok(())
    }

    pub fn extend_from_dex_bytes(&mut self, bytes: &[u8]) {
        if let Some(descriptors) = dex_class_descriptors(bytes) {
            self.descriptors.extend(descriptors);
        }
    }

    pub fn contains(&self, class_name: &str) -> bool {
        self.descriptors
            .contains(&format!("L{};", class_name.replace('.', "/")))
    }

    pub fn len(&self) -> usize {
        self.descriptors.len()
    }
}

/// Decode definitions through DEX `class_def -> type_id -> string_id` links.
/// Offsets and indices are checked before every access; a malformed optional
/// DEX behaves like the old scanner and contributes no definitions.
fn dex_class_descriptors(bytes: &[u8]) -> Option<Vec<String>> {
    if bytes.len() < 112 || bytes.get(0..4)? != b"dex\n" {
        return None;
    }
    let string_ids_size = le_u32(bytes, 0x38).ok()? as usize;
    let string_ids_off = le_u32(bytes, 0x3c).ok()? as usize;
    let type_ids_size = le_u32(bytes, 0x40).ok()? as usize;
    let type_ids_off = le_u32(bytes, 0x44).ok()? as usize;
    let class_defs_size = le_u32(bytes, 0x60).ok()? as usize;
    let class_defs_off = le_u32(bytes, 0x64).ok()? as usize;
    let mut descriptors = Vec::new();
    for index in 0..class_defs_size {
        let class_def =
            bytes.get(class_defs_off + index * 32..class_defs_off + (index + 1) * 32)?;
        let class_index = le_u32(class_def, 0).ok()? as usize;
        if class_index >= type_ids_size {
            return None;
        }
        let descriptor_index = le_u32(bytes, type_ids_off + class_index * 4).ok()? as usize;
        if descriptor_index >= string_ids_size {
            return None;
        }
        let string_offset = le_u32(bytes, string_ids_off + descriptor_index * 4).ok()? as usize;
        // string_data_item begins with a ULEB128 UTF-16 length. Descriptors
        // themselves are ASCII and end at the following NUL byte.
        let mut start = string_offset;
        for _ in 0..5 {
            let byte = *bytes.get(start)?;
            start += 1;
            if byte & 0x80 == 0 {
                break;
            }
        }
        let tail = bytes.get(start..)?;
        let end = tail.iter().position(|byte| *byte == 0)?;
        let descriptor = std::str::from_utf8(&tail[..end]).ok()?;
        descriptors.push(descriptor.to_string());
    }
    Some(descriptors)
}

// ---------------------------------------------------------------------------
// Binary XML (AXML)
// ---------------------------------------------------------------------------

// Chunk types.
const RES_XML_TYPE: u16 = 0x0003;
const RES_STRING_POOL_TYPE: u16 = 0x0001;
const RES_XML_START_ELEMENT_TYPE: u16 = 0x0102;
const RES_XML_END_ELEMENT_TYPE: u16 = 0x0103;

// Attribute value typed kinds.
const TYPE_STRING: u8 = 0x03;
const TYPE_FLOAT: u8 = 0x04;
/// `Res_value::TYPE_REFERENCE` — the value is a resource id.
const TYPE_REFERENCE: u8 = 0x01;
const TYPE_INT_DEC: u8 = 0x10;
const TYPE_INT_HEX: u8 = 0x11;
const TYPE_INT_BOOLEAN: u8 = 0x12;

const NO_INDEX: u32 = 0xFFFF_FFFF;

/// A decoded attribute of a start-element chunk.
struct Attr {
    /// Local attribute name (namespace deliberately ignored).
    name: String,
    /// `raw_value` resolved against the string pool, when it is a valid index.
    raw: Option<String>,
    typed_type: u8,
    typed_data: u32,
}

/// Parse the string pool chunk beginning at `chunk_start`.
fn parse_string_pool(data: &[u8], chunk_start: usize) -> Result<Vec<String>, String> {
    let count = le_u32(data, chunk_start + 8)? as usize;
    let flags = le_u32(data, chunk_start + 16)?;
    let strings_start = le_u32(data, chunk_start + 20)? as usize;
    let is_utf8 = flags & 0x100 != 0;

    let offsets_base = chunk_start + 28;
    let strings_base = chunk_start + strings_start;

    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = le_u32(data, offsets_base + i * 4)? as usize;
        let p = strings_base + off;
        let s = if is_utf8 {
            read_utf8_string(data, p)?
        } else {
            read_utf16_string(data, p)?
        };
        out.push(s);
    }
    Ok(out)
}

/// Read a length-prefixed UTF-16LE string from the pool.
fn read_utf16_string(data: &[u8], off: usize) -> Result<String, String> {
    let len = le_u16(data, off)? as usize;
    let start = off + 2;
    let end = start + len * 2;
    let bytes = data
        .get(start..end)
        .ok_or("truncated UTF-16 string in pool")?;
    let units = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]));
    Ok(char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect())
}

/// Read a length-prefixed UTF-8 string from the pool. Lengths may be encoded in
/// one or two bytes when the high bit is set.
fn read_utf8_string(data: &[u8], off: usize) -> Result<String, String> {
    let mut p = off;
    let first = *data.get(p).ok_or("truncated UTF-8 length")?;
    p += 1;
    // The first length is the UTF-16 code-unit count; it is only skipped here.
    if first & 0x80 != 0 {
        // Two-byte length: consume the second byte.
        data.get(p).ok_or("truncated UTF-8 length")?;
        p += 1;
    }
    let b0 = *data.get(p).ok_or("truncated UTF-8 byte length")?;
    p += 1;
    let byte_len = if b0 & 0x80 != 0 {
        let b1 = *data.get(p).ok_or("truncated UTF-8 byte length")?;
        p += 1;
        (((b0 as usize & 0x7f) << 8) | b1 as usize) as usize
    } else {
        b0 as usize
    };
    let bytes = data
        .get(p..p + byte_len)
        .ok_or("truncated UTF-8 string in pool")?;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

/// Decode a string-pool index, treating `NO_INDEX` as absent.
fn pool_get(pool: &[String], index: u32) -> Option<String> {
    if index == NO_INDEX {
        None
    } else {
        pool.get(index as usize).cloned()
    }
}

/// Read an attribute's value as a string, preferring `raw_value`.
fn attr_str(pool: &[String], attrs: &[Attr], want: &str) -> Option<String> {
    let a = attrs.iter().find(|a| a.name == want)?;
    if let Some(raw) = &a.raw {
        return Some(raw.clone());
    }
    if a.typed_type == TYPE_STRING {
        return pool_get(pool, a.typed_data);
    }
    None
}

/// Read an attribute's value as an integer, accepting either an int-typed value
/// or a string that parses as one.
fn attr_int(pool: &[String], attrs: &[Attr], want: &str) -> Option<u32> {
    let a = attrs.iter().find(|a| a.name == want)?;
    if a.typed_type == TYPE_INT_DEC || a.typed_type == TYPE_INT_HEX {
        return Some(a.typed_data);
    }
    let as_str = match &a.raw {
        Some(raw) => raw.clone(),
        None if a.typed_type == TYPE_STRING => pool_get(pool, a.typed_data).unwrap_or_default(),
        None => return None,
    };
    parse_sdk_number(&as_str)
}

/// Read a `<meta-data>` value: `android:value` (string, int, boolean) or
/// `android:resource` (a resource id).
fn attr_meta_value(pool: &[String], attrs: &[Attr]) -> Option<MetaValue> {
    if let Some(a) = attrs.iter().find(|a| a.name == "value") {
        return Some(match a.typed_type {
            TYPE_STRING => MetaValue::Str(pool_get(pool, a.typed_data).unwrap_or_default()),
            TYPE_INT_DEC | TYPE_INT_HEX => MetaValue::Int(a.typed_data as i32),
            TYPE_FLOAT => MetaValue::FloatBits(a.typed_data),
            TYPE_INT_BOOLEAN => MetaValue::Bool(a.typed_data != 0),
            TYPE_REFERENCE => MetaValue::ValueRef(a.typed_data),
            _ => match &a.raw {
                Some(raw) => MetaValue::Str(raw.clone()),
                None => MetaValue::Str(pool_get(pool, a.typed_data).unwrap_or_default()),
            },
        });
    }
    attrs
        .iter()
        .find(|a| a.name == "resource")
        .map(|a| MetaValue::Ref(a.typed_data))
}

/// Read an attribute's value as a resource reference (typed `0x01`).
///
/// `android:theme` is always a reference to a style in the APK's resources, so
/// the raw `typed_data` is the resource id the framework expects.
fn attr_ref(attrs: &[Attr], want: &str) -> Option<u32> {
    let a = attrs.iter().find(|a| a.name == want)?;
    if a.typed_type == TYPE_REFERENCE {
        Some(a.typed_data)
    } else {
        None
    }
}

/// Read an attribute's value as a boolean (typed `0x12`, or any non-zero int).
fn attr_bool(attrs: &[Attr], want: &str) -> Option<bool> {
    let a = attrs.iter().find(|a| a.name == want)?;
    if a.typed_type == TYPE_INT_BOOLEAN
        || a.typed_type == TYPE_INT_DEC
        || a.typed_type == TYPE_INT_HEX
    {
        Some(a.typed_data != 0)
    } else {
        None
    }
}

/// Extract a leading decimal number, tolerating a `v` prefix or a codename like
/// `"S"` (for which `None` is returned — a codename is not a numeric API level).
fn parse_sdk_number(s: &str) -> Option<u32> {
    let digits: String = s
        .trim()
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u32>().ok()
}

/// Decode the attributes of a start-element chunk into [`Attr`]s.
fn parse_attrs(data: &[u8], pool: &[String], chunk_start: usize) -> Result<Vec<Attr>, String> {
    let attr_start = le_u16(data, chunk_start + 24)? as usize;
    let attr_count = le_u16(data, chunk_start + 28)? as usize;
    // Attributes live after the 16-byte chunk header plus `attr_start` bytes.
    let base = chunk_start + 16 + attr_start;

    let mut out = Vec::with_capacity(attr_count);
    for i in 0..attr_count {
        let o = base + i * 20;
        let name_index = le_u32(data, o + 4)?;
        let raw_value = le_u32(data, o + 8)?;
        let typed_type = *data.get(o + 15).ok_or("truncated attribute record")?;
        let typed_data = le_u32(data, o + 16)?;

        let Some(name) = pool_get(pool, name_index) else {
            continue;
        };
        let raw = pool_get(pool, raw_value);
        out.push(Attr {
            name,
            raw,
            typed_type,
            typed_data,
        });
    }
    Ok(out)
}

/// Which kind of component an open element frame describes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CompKind {
    Activity,
    Service,
    Receiver,
    Provider,
}

/// Combine `<data>` elements only within one filter. Decline patterns, resource
/// references and alternatives rather than advertising a broader handler.
#[derive(Default)]
struct LiteralViewTarget {
    scheme: Option<String>,
    host: Option<String>,
    path: Option<String>,
    unsupported: bool,
}

impl LiteralViewTarget {
    fn add(&mut self, pool: &[String], attrs: &[Attr]) {
        for attr in attrs {
            let slot = match attr.name.as_str() {
                "scheme" => &mut self.scheme,
                "host" => &mut self.host,
                "path" => &mut self.path,
                _ => {
                    self.unsupported = true;
                    return;
                }
            };
            if slot.is_some() || attr.typed_type != TYPE_STRING {
                self.unsupported = true;
                return;
            }
            *slot = attr.raw.clone().or_else(|| pool_get(pool, attr.typed_data));
            self.unsupported |= slot.is_none();
        }
    }

    fn uri(&self) -> Option<String> {
        let scheme = self.scheme.as_deref()?;
        let host = self.host.as_deref()?;
        let path = self.path.as_deref().unwrap_or("");
        if self.unsupported
            || scheme.contains(':')
            || host.is_empty()
            || host.contains(['*', '@', ':', '/', '?', '#'])
            || (!path.is_empty() && !path.starts_with('/'))
            || path.contains(['?', '#', '%'])
        {
            return None;
        }
        Some(format!("{scheme}://{host}{path}"))
    }
}

/// An open element while walking the chunk stream.
#[derive(Default)]
struct Frame {
    /// Resolved component name, set for component frames.
    /// Index into the matching `ApkInfo` component vector.
    comp_index: Option<usize>,
    comp_kind: Option<CompKind>,
    /// `android:exported` as written, if present.
    explicit_exported: Option<bool>,
    /// Whether the component contains an `<intent-filter>`.
    has_intent_filter: bool,
    /// This frame is an `<intent-filter>`.
    is_intent: bool,
    intent_main: bool,
    intent_launcher: bool,
    intent_actions: Vec<String>,
    intent_has_data: bool,
    intent_default: bool,
    intent_browsable: bool,
    view_target: LiteralViewTarget,
    intent_scheme_only: bool,
    intent_schemes: Vec<MetaValue>,
    /// This frame is `<application>`.
    is_application: bool,
    /// This frame is `<queries>`; its provider entries declare package
    /// visibility filters, not instantiable application components.
    is_queries: bool,
    /// `<meta-data>` name and value, set on a `meta-data` frame.
    meta_name: Option<String>,
    meta_value: Option<MetaValue>,
    /// `<meta-data>` collected from this frame's children.
    meta: Vec<(String, MetaValue)>,
}

/// Fields that must be resolved against the APK's resource table. Each entry
/// pairs an index in the matching component list with a resource ID.
#[derive(Default)]
struct ManifestRefs {
    authorities: Vec<(usize, u32)>,
    view_schemes: Vec<(usize, u32)>,
}

fn parse_axml(data: &[u8]) -> Result<(ApkInfo, ManifestRefs), String> {
    if le_u16(data, 0)? != RES_XML_TYPE {
        return Err("not binary XML: missing RES_XML_TYPE header".into());
    }
    let header_size = le_u16(data, 2)? as usize;

    let mut info = ApkInfo::default();
    let mut refs = ManifestRefs::default();
    let mut pool: Vec<String> = Vec::new();
    let mut stack: Vec<Frame> = Vec::new();
    let mut alias_names = std::collections::BTreeMap::new();

    // Walk the chunk stream, starting just past the 8-byte file header.
    let mut off = header_size;
    while off + 8 <= data.len() {
        let ctype = le_u16(data, off)?;
        let csize = le_u32(data, off + 4)? as usize;
        if csize < 8 {
            return Err(format!("invalid chunk size {csize} at offset {off}"));
        }

        match ctype {
            RES_STRING_POOL_TYPE => {
                pool = parse_string_pool(data, off)?;
            }
            RES_XML_START_ELEMENT_TYPE => {
                let name = pool_get(&pool, le_u32(data, off + 20)?).unwrap_or_default();
                let attrs = parse_attrs(data, &pool, off)?;

                let mut frame = Frame::default();
                match name.as_str() {
                    "manifest" => {
                        info.package = attr_str(&pool, &attrs, "package").unwrap_or_default();
                        info.split_name = attr_str(&pool, &attrs, "split").filter(|s| !s.is_empty());
                        info.version_name = attr_str(&pool, &attrs, "versionName");
                        info.version_code = attr_int(&pool, &attrs, "versionCode");
                        info.version_code_major = attr_int(&pool, &attrs, "versionCodeMajor");
                    }
                    "uses-sdk" => {
                        info.min_sdk = attr_int(&pool, &attrs, "minSdkVersion");
                        info.target_sdk = attr_int(&pool, &attrs, "targetSdkVersion");
                    }
                    "uses-permission" | "uses-permission-sdk-23" => {
                        if let Some(n) = attr_str(&pool, &attrs, "name") {
                            if !info.permissions.contains(&n) {
                                info.permissions.push(n);
                            }
                        }
                    }
                    "uses-feature" => {
                        if let Some(n) = attr_str(&pool, &attrs, "name") {
                            if !info.uses_features.contains(&n) {
                                info.uses_features.push(n);
                            }
                        }
                    }
                    "application" => {
                        frame.is_application = true;
                        info.label_res = attr_ref(&attrs, "label");
                        if info.label_res.is_none() {
                            info.label = attr_str(&pool, &attrs, "label");
                        }
                        info.application_theme = attr_ref(&attrs, "theme");
                        info.app_component_factory = attr_str(&pool, &attrs, "appComponentFactory")
                            .filter(|s| !s.is_empty())
                            .map(|name| info.resolve(&name));
                        info.application_process = process_name(&info.package, attr_str(&pool, &attrs, "process"));
                        info.extract_native_libs = attr_bool(&attrs, "extractNativeLibs");
                        info.hardware_accelerated = attr_bool(&attrs, "hardwareAccelerated");
                        info.supports_rtl = attr_bool(&attrs, "supportsRtl").unwrap_or(false);
                        info.network_security_config = attr_ref(&attrs, "networkSecurityConfig");
                        info.uses_cleartext_traffic = attr_bool(&attrs, "usesCleartextTraffic");
                        if let Some(n) = attr_str(&pool, &attrs, "name") {
                            info.application_class = Some(info.resolve(&n));
                        }
                    }
                    "queries" => {
                        frame.is_queries = true;
                    }
                    "provider" if stack.last().is_some_and(|parent| parent.is_queries) => {}
                    "activity" | "service" | "receiver" | "provider" => {
                        let kind = match name.as_str() {
                            "activity" => CompKind::Activity,
                            "service" => CompKind::Service,
                            "receiver" => CompKind::Receiver,
                            _ => CompKind::Provider,
                        };
                        let raw = attr_str(&pool, &attrs, "name")
                            .ok_or_else(|| format!("<{name}> is missing android:name"))?;
                        let resolved = info.resolve(&raw);
                        let explicit = attr_bool(&attrs, "exported");
                        let authority = if kind == CompKind::Provider {
                            if let Some(id) = attr_ref(&attrs, "authorities") {
                                refs.authorities.push((info.providers.len(), id));
                                None
                            } else {
                                attr_str(&pool, &attrs, "authorities")
                            }
                        } else {
                            None
                        };
                        let component = Component {
                            name: resolved.clone(),
                            exported: explicit.unwrap_or(false),
                            enabled: attr_bool(&attrs, "enabled").unwrap_or(true),
                            is_launcher: false,
                            theme: attr_ref(&attrs, "theme"),
                            authority,
                            process: process_name(&info.package, attr_str(&pool, &attrs, "process")),
                            init_order: attr_int(&pool, &attrs, "initOrder").unwrap_or(0) as i32,
                            grant_uri_permissions: attr_bool(&attrs, "grantUriPermissions")
                                .unwrap_or(false),
                            // If an explicit value is a resource we cannot resolve here,
                            // do not assume that it is safe to host in-process.
                            isolated_process: kind == CompKind::Service
                                && attr_bool(&attrs, "isolatedProcess").unwrap_or_else(|| {
                                    attrs.iter().any(|a| a.name == "isolatedProcess")
                                }),
                            service_actions: Vec::new(),
                            default_view_schemes: Vec::new(),
                            browsable_view_uris: Vec::new(),
                            // singleTop and singleTask both reuse a matching top instance.
                            reuse_top: matches!(attr_int(&pool, &attrs, "launchMode"), Some(1 | 2)),
                            meta: Vec::new(),
                            config_changes: attr_int(&pool, &attrs, "configChanges").unwrap_or(0),
                            screen_orientation: attr_int(&pool, &attrs, "screenOrientation")
                                .map(|v| v as i32),
                        };
                        let idx = match kind {
                            CompKind::Activity => {
                                info.activities.push(component);
                                info.activities.len() - 1
                            }
                            CompKind::Service => {
                                info.services.push(component);
                                info.services.len() - 1
                            }
                            CompKind::Receiver => {
                                info.receivers.push(component);
                                info.receivers.len() - 1
                            }
                            CompKind::Provider => {
                                info.providers.push(component);
                                info.providers.len() - 1
                            }
                        };
                        frame.comp_index = Some(idx);
                        frame.comp_kind = Some(kind);
                        frame.explicit_exported = explicit;
                    }
                    "intent-filter" => {
                        frame.is_intent = true;
                        frame.intent_scheme_only = true;
                    }
                    // `<activity-alias>` is how a manifest names its launcher
                    // without putting MAIN/LAUNCHER on the activity itself —
                    // Roblox's `ActivitySplash` is only reachable that way. The
                    // alias becomes an activity entry pointing at
                    // `android:targetActivity`, because `ActivityThread` needs a
                    // real class to instantiate (there is no package manager here
                    // to resolve aliases at launch time).
                    "activity-alias" => {
                        let target = attr_str(&pool, &attrs, "targetActivity");
                        let name = attr_str(&pool, &attrs, "name");
                        if let (Some(target), Some(name)) = (target, name) {
                            let resolved = info.resolve(&target);
                            alias_names.insert(info.activities.len(), info.resolve(&name));
                            let explicit = attr_bool(&attrs, "exported");
                            let component = Component {
                                name: resolved.clone(),
                                exported: explicit.unwrap_or(true),
                                enabled: attr_bool(&attrs, "enabled").unwrap_or(true),
                                is_launcher: false,
                                theme: attr_ref(&attrs, "theme"),
                                authority: None,
                                process: None,
                                init_order: 0,
                                grant_uri_permissions: false,
                                isolated_process: false,
                                service_actions: Vec::new(),
                                default_view_schemes: Vec::new(),
                                browsable_view_uris: Vec::new(),
                                reuse_top: info.activities.iter()
                                    .any(|activity| activity.name == resolved && activity.reuse_top),
                                meta: Vec::new(),
                                // An alias has no orientation of its own; the
                                // target activity's entry carries it.
                                screen_orientation: None,
                                config_changes: info.activities.iter()
                                    .find(|activity| activity.name == resolved)
                                    .map_or(0, |activity| activity.config_changes),
                            };
                            info.activities.push(component);
                            let idx = info.activities.len() - 1;
                            frame.comp_index = Some(idx);
                            frame.comp_kind = Some(CompKind::Activity);
                            frame.explicit_exported = explicit;
                        }
                    }
                    "meta-data" => {
                        frame.meta_name = attr_str(&pool, &attrs, "name");
                        frame.meta_value = attr_meta_value(&pool, &attrs);
                    }
                    "action" => {
                        if let Some(top) = stack.last_mut().filter(|top| top.is_intent) {
                            if let Some(action) = attr_str(&pool, &attrs, "name") {
                                top.intent_main |= action == "android.intent.action.MAIN";
                                top.intent_actions.push(action);
                            }
                        }
                    }
                    "data" | "uri-relative-filter-group" => {
                        if let Some(top) = stack.last_mut().filter(|top| top.is_intent) {
                            top.intent_has_data = true;
                            if name == "data" {
                                top.view_target.add(&pool, &attrs);
                            } else {
                                top.view_target.unsupported = true;
                            }
                            // All <data> entries within one filter combine. Do not
                            // publish a scheme when a different entry constrains it.
                            if name != "data" || attrs.iter().any(|a| a.name != "scheme") {
                                top.intent_scheme_only = false;
                            } else if let Some(id) = attr_ref(&attrs, "scheme") {
                                top.intent_schemes.push(MetaValue::ValueRef(id));
                            } else if let Some(scheme) = attr_str(&pool, &attrs, "scheme") {
                                top.intent_schemes.push(MetaValue::Str(scheme));
                            }
                        }
                    }
                    "category" => {
                        if let Some(top) = stack.last_mut().filter(|top| top.is_intent) {
                            match attr_str(&pool, &attrs, "name").as_deref() {
                                Some("android.intent.category.LAUNCHER") => top.intent_launcher = true,
                                Some("android.intent.category.DEFAULT") => top.intent_default = true,
                                Some("android.intent.category.BROWSABLE") => top.intent_browsable = true,
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
                stack.push(frame);
            }
            RES_XML_END_ELEMENT_TYPE => {
                let Some(frame) = stack.pop() else { continue };

                // A `<meta-data>` child belongs to its enclosing component or
                // to `<application>`.
                if let (Some(name), Some(value)) =
                    (frame.meta_name.clone(), frame.meta_value.clone())
                {
                    if let Some(parent) = stack.last_mut() {
                        parent.meta.push((name, value));
                    }
                }

                // Closing an intent-filter marks its enclosing component.
                if frame.is_intent {
                    if let Some(parent) = stack.last_mut() {
                        if let Some(idx) = parent.comp_index {
                            parent.has_intent_filter = true;
                            if parent.comp_kind == Some(CompKind::Activity)
                                && frame.intent_default
                                && frame.intent_actions.iter().any(|a| a == "android.intent.action.VIEW")
                            {
                                if frame.intent_browsable {
                                    if let Some(uri) = frame.view_target.uri() {
                                        info.activities[idx].browsable_view_uris.push(uri);
                                    }
                                }
                                if frame.intent_scheme_only {
                                    for scheme in frame.intent_schemes {
                                        match scheme {
                                            MetaValue::Str(scheme) => {
                                                info.activities[idx].default_view_schemes.push(scheme);
                                            }
                                            MetaValue::ValueRef(id) => refs.view_schemes.push((idx, id)),
                                            _ => unreachable!(),
                                        }
                                    }
                                }
                            }
                            if parent.comp_kind == Some(CompKind::Service) && !frame.intent_has_data {
                                let actions = &mut info.services[idx].service_actions;
                                for action in frame.intent_actions {
                                    if !actions.contains(&action) {
                                        actions.push(action);
                                    }
                                }
                            }
                            if parent.comp_kind == Some(CompKind::Activity)
                                && frame.intent_main && frame.intent_launcher
                            {
                                info.activities[idx].is_launcher = true;
                            }
                        }
                    }
                }

                // Finalise a component's default `exported` once it has closed
                // and we know whether it declared an intent-filter. Services
                // default to false; the others to true when filtered.
                if let (Some(idx), Some(kind)) = (frame.comp_index, frame.comp_kind) {
                    if frame.explicit_exported.is_none() && kind != CompKind::Service {
                        let exported = frame.has_intent_filter;
                        match kind {
                            CompKind::Activity => info.activities[idx].exported = exported,
                            CompKind::Receiver => info.receivers[idx].exported = exported,
                            CompKind::Provider => info.providers[idx].exported = exported,
                            CompKind::Service => {}
                        }
                    }
                    // Hand the collected `<meta-data>` to the component.
                    match kind {
                        CompKind::Activity => info.activities[idx].meta = frame.meta.clone(),
                        CompKind::Service => info.services[idx].meta = frame.meta.clone(),
                        CompKind::Receiver => info.receivers[idx].meta = frame.meta.clone(),
                        CompKind::Provider => info.providers[idx].meta = frame.meta.clone(),
                    }
                }
                if frame.is_application {
                    info.application_meta = frame.meta.clone();
                }
            }
            // Resource map, namespaces, etc. carry no information we need.
            _ => {}
        }

        off += csize;
    }

    // Wait until default exported values have been resolved. A filter
    // on a service, receiver or disabled alias is not a launch target.
    if let Some(index) = info.activities.iter().position(Component::is_launcher_activity) {
        let target = &info.activities[index].name;
        info.main_activity = Some(target.clone());
        info.launcher_component = Some(alias_names.remove(&index).unwrap_or_else(|| target.clone()));
    }
    Ok((info, refs))
}

/// Resolve a `TYPE_REFERENCE` used as a meta-data *value* (`android:value="@integer/..."`)
/// to the literal value defined for `res_id` in the APK's `resources.arsc`.
/// Only integer entries resolve; anything else returns `None` so the caller
/// can fall back to the raw resource id.
pub fn resolve_value_reference(arsc: &[u8], res_id: u32) -> Option<i32> {
    let pkg_id = ((res_id >> 24) & 0xff) as u32;
    let type_id = ((res_id >> 16) & 0xff) as usize; // 1-based index into typeStrings
    let entry_idx = (res_id & 0xffff) as usize;
    if arsc.len() < 12 || le_u16(arsc, 0).ok()? != 0x0002 {
        return None; // not a RES_TABLE_TYPE chunk
    }
    let hsize = le_u16(arsc, 2).ok()? as usize;
    let tsize = le_u32(arsc, 4).ok()? as usize;
    let end = tsize.min(arsc.len());
    let mut off = hsize;
    while off + 8 <= end {
        let cty = le_u16(arsc, off).ok()?;
        let chsize = le_u16(arsc, off + 2).ok()? as usize;
        let csize = le_u32(arsc, off + 4).ok()? as usize;
        if cty == 0x0200 && csize >= 288 {
            // ResTable_package
            if le_u32(arsc, off + 8).ok()? & 0xff == pkg_id {
                let type_strings = le_u32(arsc, off + 268).ok()? as usize;
                let type_pool = parse_string_pool(arsc, off + type_strings).ok()?;
                if type_id == 0 || type_id > type_pool.len() || type_pool[type_id - 1] != "integer"
                {
                    return None;
                }
                let cend = (off + csize).min(arsc.len());
                let mut io = off + chsize;
                while io + 20 <= cend {
                    let ity = le_u16(arsc, io).ok()?;
                    let ihsize = le_u16(arsc, io + 2).ok()? as usize;
                    let isize = le_u32(arsc, io + 4).ok()? as usize;
                    if ity == 0x0201 && arsc.get(io + 8).copied()? as usize == type_id {
                        // ResTable_type
                        let entry_count = le_u32(arsc, io + 12).ok()? as usize;
                        let entries_start = le_u32(arsc, io + 16).ok()? as usize;
                        if entry_idx < entry_count {
                            // The u32 offset array sits right after the chunk
                            // header; each offset is relative to entriesStart.
                            let eo = le_u32(arsc, io + ihsize + entry_idx * 4).ok()?;
                            if eo != 0xFFFF_FFFF {
                                let eo = io + entries_start + eo as usize;
                                let eflags = le_u16(arsc, eo + 2).ok()?;
                                if eflags & 0x0001 == 0 {
                                    // ResTable_entry (8 bytes) then Res_value
                                    let vtype = arsc.get(eo + 8 + 3).copied()?;
                                    let vdata = le_u32(arsc, eo + 8 + 4).ok()?;
                                    if vtype == TYPE_INT_DEC || vtype == TYPE_INT_HEX {
                                        return Some(vdata as i32);
                                    }
                                }
                            }
                        }
                    }
                    io += isize.max(8) as usize;
                }
            }
        }
        off += csize.max(8) as usize;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pengudroid-apk-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn precompiled_odex_follows_the_unpacked_dex_names() {
        let dir = scratch("odex");
        let apk = dir.join("apps").join("MaxNext.apk");
        std::fs::create_dir_all(apk.parent().unwrap()).unwrap();
        std::fs::write(&apk, b"pk").unwrap();
        let shipped = dir.join("apps").join("oat").join(android_isa()).join("MaxNext");
        std::fs::create_dir_all(&shipped).unwrap();
        for name in ["000-classes", "000-classes2"] {
            std::fs::write(shipped.join(format!("{name}.odex")), b"oat").unwrap();
            std::fs::write(shipped.join(format!("{name}.vdex")), b"vdex").unwrap();
        }
        assert_eq!(precompiled_odex_count(apk.to_str().unwrap()), 2);
        assert_eq!(
            precompiled_odex_dir(apk.to_str().unwrap()),
            Some(shipped.clone())
        );

        // The DEX cache of the first class-path entry; the third DEX file has
        // no precompiled code and must not count or fail.
        let cache = dir.join("cache").join("pengudroid-dex-v2");
        std::fs::create_dir_all(&cache).unwrap();
        for name in ["000-classes.dex", "000-classes2.dex", "000-classes3.dex"] {
            std::fs::write(cache.join(name), b"dex").unwrap();
        }
        let dex_paths = [
            cache.join("000-classes.dex"),
            cache.join("000-classes2.dex"),
            cache.join("000-classes3.dex"),
        ]
        .map(|path| path.display().to_string())
        .join(":");
        let classpath = [apk.display().to_string()];
        assert_eq!(install_precompiled_odex(&classpath, &dex_paths, true).unwrap(), 2);
        let oat_dir = cache.join("oat").join(android_isa());
        for name in ["000-classes.odex", "000-classes.vdex", "000-classes2.odex", "000-classes2.vdex"] {
            let target = oat_dir.join(name);
            assert_eq!(std::fs::read(&target).unwrap(), if name.ends_with("vdex") { &b"vdex"[..] } else { &b"oat"[..] });
            // A link keeps the code on the package's exec-mounted filesystem.
            assert!(
                std::fs::symlink_metadata(&target).unwrap().file_type().is_symlink(),
                "{name} must be a link"
            );
        }
        assert!(!oat_dir.join("000-classes3.odex").exists());
        // Opting out also removes previously installed links without
        // deleting the packaged artifacts, so AOT can be enabled again.
        assert_eq!(install_precompiled_odex(&classpath, &dex_paths, false).unwrap(), 0);
        assert!(oat_dir.join("000-classes.odex").symlink_metadata().is_err());
        assert!(oat_dir.join("000-classes2.vdex").symlink_metadata().is_err());
        // Installing again is idempotent, and a link follows its package file.
        assert_eq!(install_precompiled_odex(&classpath, &dex_paths, true).unwrap(), 2);
        std::fs::write(shipped.join("000-classes.odex"), b"oat2").unwrap();
        assert_eq!(install_precompiled_odex(&classpath, &dex_paths, true).unwrap(), 2);
        assert_eq!(std::fs::read(oat_dir.join("000-classes.odex")).unwrap(), b"oat2");
        // A later RPM can supply a replacement pair or none at all.
        let new_apk = dir.join("new").join("MaxNext.apk");
        let new_path = new_apk.display().to_string();
        let new_oat = precompiled_odex_dir(&new_path).unwrap();
        std::fs::create_dir_all(&new_oat).unwrap();
        std::fs::write(new_oat.join("000-classes.odex"), b"new-oat").unwrap();
        std::fs::write(new_oat.join("000-classes.vdex"), b"new-vdex").unwrap();
        assert_eq!(install_precompiled_odex(&[new_path], &dex_paths, true).unwrap(), 1);
        assert_eq!(std::fs::read(oat_dir.join("000-classes.odex")).unwrap(), b"new-oat");
        assert!(oat_dir.join("000-classes2.vdex").symlink_metadata().is_err());
        assert!(oat_dir.join("000-classes2.odex").symlink_metadata().is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn aligned_dex_uses_individual_locations_for_packaged_aot() {
        let dir = scratch("aligned-aot");
        let root = dir.join("cache");
        let apk = dir.join("base.apk");
        // 30-byte local header + 14-byte name is 4-byte aligned.
        std::fs::write(&apk, make_zip("classes123.dex", &[1; 128])).unwrap();
        let paths = [apk.display().to_string()];
        assert!(prepare_dex_cache(&paths, &root).unwrap().is_none());
        let shipped = precompiled_odex_dir(&paths[0]).unwrap();
        std::fs::create_dir_all(&shipped).unwrap();
        std::fs::write(shipped.join("000-classes123.odex"), b"oat").unwrap();
        std::fs::write(shipped.join("000-classes123.vdex"), b"vdex").unwrap();
        let dex = prepare_dex_cache(&paths, &root).unwrap().unwrap();
        assert_eq!(install_precompiled_odex(&paths, &dex, true).unwrap(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn direct_apk_classpath_ignores_cache_without_replacing_it() {
        let dir = scratch("direct-classpath");
        let apk = dir.join("base.apk");
        std::fs::write(&apk, make_zip("classes.dex", &[1; 128])).unwrap();
        let paths = [apk.display().to_string()];
        assert!(runtime_dex_cache(&paths, &dir, true).unwrap().is_none());
        assert!(!dir.join("code_cache").exists());
        let cached = runtime_dex_cache(&paths, &dir, false).unwrap().unwrap();
        assert!(runtime_dex_cache(&paths, &dir, true).unwrap().is_none());
        assert_eq!(std::fs::read(&cached).unwrap(), [1; 128]);
        assert_eq!(runtime_dex_cache(&paths, &dir, false).unwrap(), Some(cached));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dex_cache_reuses_identical_apk_and_invalidates_changed_bytes() {
        use std::os::unix::fs::MetadataExt;
        let dir = scratch("dex-content-id");
        let root = dir.join("cache");
        let apk = dir.join("first.apk");
        let new_apk = dir.join("second.apk");
        let data = make_zip("classes.dex", &[1; 128]); // unaligned ZIP payload
        std::fs::write(&apk, &data).unwrap();
        let first = [apk.display().to_string()];
        assert!(existing_dex_cache(&first, &root).unwrap().is_none());
        assert!(!root.exists());
        let cached = prepare_dex_cache(&first, &root).unwrap().unwrap();
        let dex = std::path::Path::new(&cached);
        let inode = dex.metadata().unwrap().ino();
        std::fs::write(&new_apk, &data).unwrap();
        let second = [new_apk.display().to_string()];
        assert_eq!(existing_dex_cache(&second, &root).unwrap().unwrap(), cached);
        assert_eq!(prepare_dex_cache(&second, &root).unwrap().unwrap(), cached);
        assert_eq!(dex.metadata().unwrap().ino(), inode);
        assert_eq!(std::fs::read_to_string(root.join("sources-v3")).unwrap(), dex_source_manifest(&second).unwrap());
        std::fs::write(&new_apk, make_zip("classes.dex", &[2; 128])).unwrap();
        assert!(existing_dex_cache(&second, &root).unwrap().is_none());
        assert_eq!(std::fs::read(dex).unwrap(), [1; 128]);
        assert_eq!(prepare_dex_cache(&second, &root).unwrap().unwrap(), cached);
        assert_eq!(std::fs::read(dex).unwrap(), [2; 128]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_backed_zip_matches_memory_reader() {
        let dir = scratch("zip-ranges");
        let path = dir.join("fixture.apk");
        let content = b"sample JNI library";
        let zip = make_zip("lib/armeabi-v7a/libsample.so", content);
        std::fs::write(&path, &zip).unwrap();
        let path = path.to_str().unwrap();
        assert_eq!(native_libs(path).unwrap()[0].entry, native_libs_bytes(&zip).unwrap()[0].entry);
        let archive = ApkFile::open(path).unwrap();
        assert_eq!(archive.extract("lib/armeabi-v7a/libsample.so").unwrap(), content);
        assert!(archive.extract("AndroidManifest.xml").is_err());
        let mut malformed = zip.clone();
        let cd = find_eocd(&malformed).unwrap();
        malformed[cd + 16..cd + 20].copy_from_slice(&u32::MAX.to_le_bytes());
        std::fs::write(path, malformed).unwrap();
        assert!(ApkFile::open(path).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resolve_rules() {
        let info = ApkInfo {
            package: "com.example.app".into(),
            ..Default::default()
        };
        assert_eq!(info.resolve(".Main"), "com.example.app.Main");
        assert_eq!(info.resolve("Main"), "com.example.app.Main");
        assert_eq!(info.resolve("a.b.C"), "a.b.C");
    }

    // Env-gated smoke against a real APK: resolves the GMS version meta-data
    // reference the same way `build_app_info` does at launch time.
    #[test]
    fn resolve_value_reference_against_real_apk() {
        let Ok(apk) = std::env::var("PENGUDROID_TEST_APK") else {
            return;
        };
        let arsc = extract_named(&apk, "resources.arsc").expect("resources.arsc");
        let manifest = extract_named(&apk, "AndroidManifest.xml").expect("manifest");
        let (info, _) = parse_axml(&manifest).expect("parse");
        let gms = info
            .application_meta
            .iter()
            .find(|(k, _)| k == "com.google.android.gms.version")
            .expect("gms meta-data present");
        let MetaValue::ValueRef(r) = gms.1 else {
            panic!("gms meta-data should be a value reference, got {:?}", gms.1);
        };
        assert_eq!(
            resolve_value_reference(&arsc, r),
            Some(12451000),
            "gms version ref 0x{r:08x} must resolve to 12451000"
        );
    }

    // -- AXML builder --------------------------------------------------------

    /// An attribute value for the test builder.
    enum A {
        Str(&'static str),
        Int(u32),
        Float(f32),
        Ref(u32),
        Bool(bool),
    }

    /// A compact AXML document builder (UTF-16LE string pool).
    struct Axml {
        strings: Vec<String>,
        body: Vec<u8>,
    }

    impl Axml {
        fn new() -> Self {
            Axml {
                strings: Vec::new(),
                body: Vec::new(),
            }
        }

        fn intern(&mut self, s: &str) -> u32 {
            if let Some(i) = self.strings.iter().position(|x| x == s) {
                return i as u32;
            }
            self.strings.push(s.to_string());
            (self.strings.len() - 1) as u32
        }

        fn start(&mut self, name: &str, attrs: &[(&str, A)]) {
            let name_idx = self.intern(name);
            let size = 36 + 20 * attrs.len();
            let mut c = Vec::new();
            c.extend(RES_XML_START_ELEMENT_TYPE.to_le_bytes());
            c.extend(16u16.to_le_bytes());
            c.extend((size as u32).to_le_bytes());
            c.extend(0u32.to_le_bytes()); // line
            c.extend(NO_INDEX.to_le_bytes()); // comment
            c.extend(NO_INDEX.to_le_bytes()); // namespace
            c.extend(name_idx.to_le_bytes());
            c.extend(20u16.to_le_bytes()); // attribute_start
            c.extend(20u16.to_le_bytes()); // attribute_size
            c.extend((attrs.len() as u16).to_le_bytes());
            c.extend(0u16.to_le_bytes()); // id index
            c.extend(0u16.to_le_bytes()); // class index
            c.extend(0u16.to_le_bytes()); // style index
            for (an, av) in attrs {
                let an_idx = self.intern(an);
                c.extend(NO_INDEX.to_le_bytes()); // attribute namespace
                c.extend(an_idx.to_le_bytes());
                match av {
                    A::Str(v) => {
                        let vi = self.intern(v);
                        c.extend(vi.to_le_bytes()); // raw_value
                        c.extend(8u16.to_le_bytes()); // typed_size
                        c.push(0); // res0
                        c.push(TYPE_STRING);
                        c.extend(vi.to_le_bytes());
                    }
                    A::Float(v) => {
                        c.extend(NO_INDEX.to_le_bytes());
                        c.extend(8u16.to_le_bytes());
                        c.push(0);
                        c.push(TYPE_FLOAT);
                        c.extend(v.to_le_bytes());
                    }
                    A::Int(v) => {
                        c.extend(NO_INDEX.to_le_bytes());
                        c.extend(8u16.to_le_bytes());
                        c.push(0);
                        c.push(TYPE_INT_DEC);
                        c.extend(v.to_le_bytes());
                    }
                    A::Ref(v) => {
                        c.extend(NO_INDEX.to_le_bytes());
                        c.extend(8u16.to_le_bytes());
                        c.push(0);
                        c.push(TYPE_REFERENCE);
                        c.extend(v.to_le_bytes());
                    }
                    A::Bool(v) => {
                        c.extend(NO_INDEX.to_le_bytes());
                        c.extend(8u16.to_le_bytes());
                        c.push(0);
                        c.push(TYPE_INT_BOOLEAN);
                        c.extend((if *v { 1u32 } else { 0u32 }).to_le_bytes());
                    }
                }
            }
            self.body.extend(c);
        }

        fn end(&mut self, name: &str) {
            let name_idx = self.intern(name);
            let mut c = Vec::new();
            c.extend(RES_XML_END_ELEMENT_TYPE.to_le_bytes());
            c.extend(16u16.to_le_bytes());
            c.extend(24u32.to_le_bytes());
            c.extend(0u32.to_le_bytes()); // line
            c.extend(NO_INDEX.to_le_bytes()); // comment
            c.extend(NO_INDEX.to_le_bytes()); // namespace
            c.extend(name_idx.to_le_bytes());
            self.body.extend(c);
        }

        fn finish(self) -> Vec<u8> {
            let pool = build_string_pool(&self.strings);
            let mut body = pool;
            body.extend(self.body);
            let total = 8 + body.len();
            let mut out = Vec::new();
            out.extend(RES_XML_TYPE.to_le_bytes());
            out.extend(8u16.to_le_bytes());
            out.extend((total as u32).to_le_bytes());
            out.extend(body);
            out
        }
    }

    /// Build a UTF-16LE string pool chunk.
    fn build_string_pool(strings: &[String]) -> Vec<u8> {
        let mut blob = Vec::new();
        let mut offsets = Vec::with_capacity(strings.len());
        for s in strings {
            offsets.push(blob.len() as u32);
            let units: Vec<u16> = s.encode_utf16().collect();
            blob.extend((units.len() as u16).to_le_bytes());
            for u in &units {
                blob.extend(u.to_le_bytes());
            }
            blob.extend(0u16.to_le_bytes());
        }

        let count = strings.len();
        let strings_start = 28 + count * 4;
        let size = strings_start + blob.len();

        let mut c = Vec::new();
        c.extend(RES_STRING_POOL_TYPE.to_le_bytes());
        c.extend(28u16.to_le_bytes());
        c.extend((size as u32).to_le_bytes());
        c.extend((count as u32).to_le_bytes()); // string_count
        c.extend(0u32.to_le_bytes()); // style_count
        c.extend(0u32.to_le_bytes()); // flags (UTF-16LE)
        c.extend((strings_start as u32).to_le_bytes());
        c.extend(0u32.to_le_bytes()); // styles_start
        for o in offsets {
            c.extend(o.to_le_bytes());
        }
        c.extend(blob);
        c
    }

    /// Build a minimal single-entry (stored) ZIP archive.
    fn make_zip(name: &str, content: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let name_bytes = name.as_bytes();
        let crc: u32 = 0; // never validated by the reader

        // Local file header.
        let local_offset = out.len() as u32;
        out.extend(0x0403_4b50u32.to_le_bytes());
        out.extend(20u16.to_le_bytes()); // version needed
        out.extend(0u16.to_le_bytes()); // flags
        out.extend(0u16.to_le_bytes()); // method = stored
        out.extend(0u16.to_le_bytes()); // time
        out.extend(0u16.to_le_bytes()); // date
        out.extend(crc.to_le_bytes());
        out.extend((content.len() as u32).to_le_bytes()); // compressed size
        out.extend((content.len() as u32).to_le_bytes()); // uncompressed size
        out.extend((name_bytes.len() as u16).to_le_bytes());
        out.extend(0u16.to_le_bytes()); // extra length
        out.extend(name_bytes);
        out.extend(content);

        // Central directory.
        let cd_offset = out.len() as u32;
        out.extend(0x0201_4b50u32.to_le_bytes());
        out.extend(20u16.to_le_bytes()); // version made by
        out.extend(20u16.to_le_bytes()); // version needed
        out.extend(0u16.to_le_bytes()); // flags
        out.extend(0u16.to_le_bytes()); // method
        out.extend(0u16.to_le_bytes()); // time
        out.extend(0u16.to_le_bytes()); // date
        out.extend(crc.to_le_bytes());
        out.extend((content.len() as u32).to_le_bytes());
        out.extend((content.len() as u32).to_le_bytes());
        out.extend((name_bytes.len() as u16).to_le_bytes());
        out.extend(0u16.to_le_bytes()); // extra length
        out.extend(0u16.to_le_bytes()); // comment length
        out.extend(0u16.to_le_bytes()); // disk number start
        out.extend(0u16.to_le_bytes()); // internal attributes
        out.extend(0u32.to_le_bytes()); // external attributes
        out.extend(local_offset.to_le_bytes());
        out.extend(name_bytes);

        let cd_size = out.len() as u32 - cd_offset;

        // End of central directory.
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend(0u16.to_le_bytes()); // disk number
        out.extend(0u16.to_le_bytes()); // disk with central directory
        out.extend(1u16.to_le_bytes()); // entries on this disk
        out.extend(1u16.to_le_bytes()); // total entries
        out.extend(cd_size.to_le_bytes());
        out.extend(cd_offset.to_le_bytes());
        out.extend(0u16.to_le_bytes()); // comment length
        out
    }

    /// A small hand-built manifest document used by several tests.
    fn demo_manifest_axml() -> Vec<u8> {
        let mut b = Axml::new();
        b.start(
            "manifest",
            &[
                ("package", A::Str("com.example.demo")),
                ("versionName", A::Str("1.0")),
                ("versionCode", A::Int(1)),
            ],
        );
        b.start(
            "uses-sdk",
            &[
                ("minSdkVersion", A::Int(21)),
                ("targetSdkVersion", A::Int(36)),
            ],
        );
        b.end("uses-sdk");
        b.start(
            "uses-permission",
            &[("name", A::Str("android.permission.INTERNET"))],
        );
        b.end("uses-permission");
        b.start(
            "application",
            &[
                ("label", A::Str("Demo")),
                ("networkSecurityConfig", A::Ref(0x7f15_0008)),
                ("usesCleartextTraffic", A::Bool(true)),
            ],
        );
        b.start("activity", &[("name", A::Str(".MainActivity"))]);
        b.start("intent-filter", &[]);
        b.start("action", &[("name", A::Str("android.intent.action.MAIN"))]);
        b.end("action");
        b.start(
            "category",
            &[("name", A::Str("android.intent.category.LAUNCHER"))],
        );
        b.end("category");
        b.end("intent-filter");
        b.end("activity");
        b.end("application");
        b.end("manifest");
        b.finish()
    }

    #[test]
    fn component_factory_can_supply_providers_outside_the_static_dex_index() {
        let mut b = Axml::new();
        b.start("manifest", &[
            ("package", A::Str("org.example")),
            ("versionCode", A::Int(7)),
            ("versionCodeMajor", A::Int(2)),
        ]);
        b.start("application", &[
            ("appComponentFactory", A::Str(".Factory")),
            ("extractNativeLibs", A::Bool(false)),
            ("hardwareAccelerated", A::Bool(true)),
            ("supportsRtl", A::Bool(true)),
        ]);
        for (name, process, priority, enabled) in [
            (".First", "org.example", 1, true),
            (".Remote", ":worker", 10, true),
            (".Second", "org.example", 1, true),
            (".Disabled", "org.example", 20, false),
        ] {
            b.start("provider", &[
                ("name", A::Str(name)),
                ("process", A::Str(process)),
                ("initOrder", A::Int(priority)),
                ("enabled", A::Bool(enabled)),
            ]);
            b.end("provider");
        }
        b.start("provider", &[("name", A::Str(".Early")), ("initOrder", A::Int(99))]);
        b.end("provider");
        b.end("application");
        b.end("manifest");
        let (mut info, _) = parse_axml(&b.finish()).unwrap();
        assert_eq!(info.app_component_factory.as_deref(), Some("org.example.Factory"));
        assert_eq!(info.long_version_code(), (2i64 << 32) | 7);
        assert_eq!(info.extract_native_libs, Some(false));
        assert_eq!(info.hardware_accelerated, Some(true));
        assert!(info.supports_rtl);
        assert_eq!(info.application_flags() & 0x30c0_0000, 0x20c0_0000);
        let classes = DexClassIndex::default();
        let providers = info.bind_providers(&classes);
        assert_eq!(providers.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
                   ["org.example.Early", "org.example.First", "org.example.Second"]);
        info.app_component_factory = None;
        assert!(info.bind_providers(&classes).is_empty());
    }

    #[test]
    fn private_process_names_expand_and_components_inherit_the_application_process() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("org.test"))]);
        b.start("application", &[("process", A::Str(":main")), ("appComponentFactory", A::Str(".Factory"))]);
        b.start("provider", &[("name", A::Str(".Implicit"))]);
        b.end("provider");
        b.start("provider", &[("name", A::Str(".Explicit")), ("process", A::Str("org.test:main"))]);
        b.end("provider");
        b.start("provider", &[("name", A::Str(".Remote")), ("process", A::Str(":other"))]);
        b.end("provider");
        b.start("service", &[("name", A::Str(".Service")), ("process", A::Str("org.external"))]);
        b.end("service");
        b.end("application");
        b.end("manifest");
        let (info, _) = parse_axml(&b.finish()).unwrap();
        assert_eq!(info.application_process.as_deref(), Some("org.test:main"));
        assert_eq!(info.providers[2].process.as_deref(), Some("org.test:other"));
        assert_eq!(info.services[0].process.as_deref(), Some("org.external"));
        let selected = info.bind_providers(&DexClassIndex::default());
        assert_eq!(selected.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
                   ["org.test.Implicit", "org.test.Explicit"]);
    }

    #[test]
    fn application_label_preserves_resource_id_for_android() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("com.example.demo"))]);
        b.start("application", &[("label", A::Ref(0x7f13_0092))]);
        b.start(
            "activity",
            &[("name", A::Str(".Main")), ("label", A::Ref(0x7f13_0093))],
        );
        b.end("activity");
        b.end("application");
        b.end("manifest");
        let (info, _) = parse_axml(&b.finish()).unwrap();
        assert_eq!(info.label_res, Some(0x7f13_0092));
        assert_eq!(info.label, None);
    }

    #[test]
    fn queries_provider_does_not_require_a_component_name() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("com.example.demo"))]);
        b.start("queries", &[]);
        b.start("provider", &[("authorities", A::Ref(0x7f01_0000))]);
        b.end("provider");
        b.end("queries");
        b.start("application", &[]);
        b.end("application");
        b.end("manifest");
        let (info, authority_refs) = parse_axml(&b.finish()).expect("queries provider is valid");
        assert_eq!(info.package, "com.example.demo");
        assert!(info.providers.is_empty());
        assert!(authority_refs.authorities.is_empty());
    }

    /// One package with one dense type chunk in the default configuration.
    fn authority_resource_table(strings: &[String], values: &[(u8, u32)]) -> Vec<u8> {
        let pool = build_string_pool(strings);
        let table_header = 12u16;
        let package_header = 288u16;
        let config_size = 64u32;
        let type_header = 20 + config_size as u16;
        let entries_start = u32::from(type_header) + 4 * values.len() as u32;
        let type_size = entries_start + 16 * values.len() as u32;
        let package_size = u32::from(package_header) + type_size;

        let mut table = Vec::new();
        table.extend(0x0002u16.to_le_bytes());
        table.extend(table_header.to_le_bytes());
        table.extend((u32::from(table_header) + pool.len() as u32 + package_size).to_le_bytes());
        table.extend(1u32.to_le_bytes()); // package count
        table.extend(pool);
        let start = table.len();
        table.extend(0x0200u16.to_le_bytes());
        table.extend(package_header.to_le_bytes());
        table.extend(package_size.to_le_bytes());
        table.extend(0x7fu32.to_le_bytes()); // package id
        table.resize(start + usize::from(package_header), 0);
        table.extend(0x0201u16.to_le_bytes());
        table.extend(type_header.to_le_bytes());
        table.extend(type_size.to_le_bytes());
        table.extend([1, 0, 0, 0]); // type id, flags, reserved
        table.extend((values.len() as u32).to_le_bytes());
        table.extend(entries_start.to_le_bytes());
        table.extend(config_size.to_le_bytes());
        table.resize(table.len() + config_size as usize - 4, 0);
        for i in 0..values.len() {
            table.extend((16 * i as u32).to_le_bytes());
        }
        for &(kind, value) in values {
            table.extend(8u16.to_le_bytes()); // entry size
            table.extend(0u16.to_le_bytes()); // entry flags
            table.extend(0u32.to_le_bytes()); // entry key index
            table.extend(8u16.to_le_bytes()); // value size
            table.extend([0, kind]);
            table.extend(value.to_le_bytes());
        }
        table
    }

    #[test]
    fn resolves_provider_authority_string_resources() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("com.example.app"))]);
        b.start("application", &[]);
        for (name, value) in [
            (".Literal", A::Str("com.example.literal")),
            (".Reference", A::Ref(0x7f01_0000)),
            (".NonString", A::Ref(0x7f01_0002)),
            (".Missing", A::Ref(0x7f01_0003)),
        ] {
            b.start("provider", &[("name", A::Str(name)), ("authorities", value)]);
            b.end("provider");
        }
        b.end("application");
        b.end("manifest");
        let manifest = b.finish();
        let multi = "com.example.one;com.example.two";
        let table = authority_resource_table(
            &[multi.into()],
            &[
                (TYPE_REFERENCE, 0x7f01_0001),
                (TYPE_STRING, 0),
                (TYPE_INT_DEC, 42),
            ],
        );
        let info = read_apk_metadata(|name| match name {
            "AndroidManifest.xml" => Ok(manifest.clone()),
            "resources.arsc" => Ok(table.clone()),
            _ => panic!("unexpected APK entry: {name}"),
        })
        .expect("parse provider authorities");
        let authorities: Vec<_> = info
            .providers
            .iter()
            .map(|p| p.authority.as_deref())
            .collect();
        assert_eq!(
            authorities,
            [Some("com.example.literal"), Some(multi), None, None]
        );
    }

    #[test]
    fn application_metadata_preserves_float_values_and_references() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("com.example.app"))]);
        b.start("application", &[]);
        for (key, value) in [("version", A::Float(501.0)), ("ratio", A::Ref(0x7f01_0000))] {
            b.start("meta-data", &[("name", A::Str(key)), ("value", value)]);
            b.end("meta-data");
        }
        b.end("application");
        b.end("manifest");
        let manifest = b.finish();
        let table = authority_resource_table(&[], &[(TYPE_FLOAT, 0.125_f32.to_bits())]);
        let info = read_apk_metadata(|name| match name {
            "AndroidManifest.xml" => Ok(manifest.clone()),
            "resources.arsc" => Ok(table.clone()),
            _ => panic!("unexpected APK entry: {name}"),
        }).unwrap();
        assert_eq!(info.application_meta, [
            ("version".into(), MetaValue::FloatBits(501.0_f32.to_bits())),
            ("ratio".into(), MetaValue::FloatBits(0.125_f32.to_bits())),
        ]);
    }

    #[test]
    fn browsable_targets_keep_host_and_path_scoped_to_their_filter() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("com.example.app"))]);
        b.start("application", &[]);
        b.start("activity", &[("name", A::Str(".Callback"))]);
        for (scheme, host, path, browsable) in [
            ("https", "example.org", Some("path"), true),
            ("demo", "callback", None, true),
            ("https", "ignored.org", Some("pathPrefix"), true),
            ("private", "callback", None, false),
        ] {
            b.start("intent-filter", &[]);
            b.start("action", &[("name", A::Str("android.intent.action.VIEW"))]);
            b.end("action");
            b.start("category", &[("name", A::Str("android.intent.category.DEFAULT"))]);
            b.end("category");
            if browsable {
                b.start("category", &[("name", A::Str("android.intent.category.BROWSABLE"))]);
                b.end("category");
            }
            b.start("data", &[("scheme", A::Str(scheme))]);
            b.end("data");
            b.start("data", &[("host", A::Str(host))]);
            b.end("data");
            if let Some(key) = path {
                b.start("data", &[(key, A::Str("/login"))]);
                b.end("data");
            }
            b.end("intent-filter");
        }
        b.end("activity");
        b.end("application");
        b.end("manifest");
        let (info, _) = parse_axml(&b.finish()).unwrap();
        assert_eq!(
            info.activities[0].browsable_view_uris,
            ["https://example.org/login", "demo://callback"]
        );
        assert!(info.activities[0].default_view_schemes.is_empty());
    }

    #[test]
    fn resolves_default_view_schemes_without_broadening_other_filters() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("com.example.app"))]);
        b.start("application", &[]);
        b.start("activity", &[("name", A::Str(".DeepLink")), ("launchMode", A::Int(2))]);
        for (scheme, default, host) in [
            (A::Str("literal"), true, false),
            (A::Ref(0x7f01_0000), true, false),
            (A::Ref(0x7f01_0001), true, false),
            (A::Str("no-default"), false, false),
            (A::Str("needs-host"), true, true),
        ] {
            b.start("intent-filter", &[]);
            b.start("action", &[("name", A::Str("android.intent.action.VIEW"))]);
            b.end("action");
            if default {
                b.start("category", &[("name", A::Str("android.intent.category.DEFAULT"))]);
                b.end("category");
            }
            b.start("data", &[("scheme", scheme)]);
            b.end("data");
            if host {
                b.start("data", &[("host", A::Str("example.com"))]);
                b.end("data");
            }
            b.end("intent-filter");
        }
        b.end("activity");
        b.end("application");
        b.end("manifest");
        let manifest = b.finish();
        let table = authority_resource_table(
            &["referenced".into()],
            &[(TYPE_STRING, 0), (TYPE_INT_DEC, 42)],
        );
        let info = read_apk_metadata(|name| match name {
            "AndroidManifest.xml" => Ok(manifest.clone()),
            "resources.arsc" => Ok(table.clone()),
            _ => panic!("unexpected APK entry: {name}"),
        }).expect("parse scheme filters");
        assert!(info.activities[0].reuse_top);
        assert_eq!(info.activities[0].default_view_schemes, ["literal", "referenced"]);
    }

    #[test]
    fn component_enabled_defaults_to_true_and_honours_explicit_false() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("com.example.demo"))]);
        b.start("application", &[]);
        b.start(
            "provider",
            &[
                ("name", A::Str(".DisabledProvider")),
                ("enabled", A::Bool(false)),
            ],
        );
        b.end("provider");
        b.start("provider", &[("name", A::Str(".DefaultProvider"))]);
        b.end("provider");
        b.end("application");
        b.end("manifest");
        let (info, _) = parse_axml(&b.finish()).expect("component enabled flags");
        assert!(!info.providers[0].enabled);
        assert!(info.providers[1].enabled);
    }

    #[test]
    fn launcher_requires_an_enabled_exported_activity_or_alias() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("org.example"))]);
        b.start("application", &[]);
        for (tag, name, enabled, exported) in [
            ("receiver", ".Receiver", true, true),
            ("service", ".Service", true, true),
            ("activity", ".Disabled", false, true),
            ("activity", ".Private", true, false),
            ("activity-alias", ".Entry", true, true),
        ] {
            let mut attrs = vec![
                ("name", A::Str(name)),
                ("enabled", A::Bool(enabled)),
                ("exported", A::Bool(exported)),
            ];
            if tag == "activity-alias" {
                attrs.push(("targetActivity", A::Str(".Private")));
            }
            b.start(tag, &attrs);
            b.start("intent-filter", &[]);
            b.start("action", &[("name", A::Str("android.intent.action.MAIN"))]);
            b.end("action");
            b.start("category", &[("name", A::Str("android.intent.category.LAUNCHER"))]);
            b.end("category");
            b.end("intent-filter");
            b.end(tag);
        }
        b.end("application");
        b.end("manifest");
        let (info, _) = parse_axml(&b.finish()).unwrap();
        assert_eq!(info.main_activity_name(), Some("org.example.Private"));
        assert_eq!(info.launcher_component.as_deref(), Some("org.example.Entry"));
        assert!(!info.activities[0].is_launcher_activity());
        assert!(!info.activities[1].is_launcher_activity());
        assert!(info.activities[2].is_launcher_activity());
    }

    #[test]
    fn parses_demo_manifest() {
        let axml = demo_manifest_axml();
        let (info, _) = parse_axml(&axml).expect("parse_axml");

        assert_eq!(info.package, "com.example.demo");
        assert_eq!(info.version_name.as_deref(), Some("1.0"));
        assert_eq!(info.version_code, Some(1));
        assert_eq!(info.min_sdk, Some(21));
        assert_eq!(info.target_sdk, Some(36));
        assert_eq!(info.label.as_deref(), Some("Demo"));
        assert_eq!(info.label_res, None);
        assert_eq!(info.network_security_config, Some(0x7f15_0008));
        assert_eq!(info.uses_cleartext_traffic, Some(true));
        assert_eq!(
            info.main_activity.as_deref(),
            Some("com.example.demo.MainActivity")
        );
        assert!(info
            .permissions
            .iter()
            .any(|p| p == "android.permission.INTERNET"));

        let activity = info
            .activities
            .iter()
            .find(|a| a.name == "com.example.demo.MainActivity")
            .expect("launcher activity present");
        assert!(activity.is_launcher);
        // Activities with an intent-filter default to exported.
        assert!(activity.exported);
    }

    #[test]
    fn extracts_manifest_from_zip() {
        let axml = demo_manifest_axml();
        let zip = make_zip("AndroidManifest.xml", &axml);

        let path =
            std::env::temp_dir().join(format!("pengudroid_apk_test_{}.apk", std::process::id()));
        let path_str = path.to_str().expect("temp path is UTF-8");
        std::fs::write(&path, &zip).expect("write temp apk");

        let extracted = extract_manifest(path_str).expect("extract_manifest");
        assert_eq!(extracted, axml);

        let entries = apk_entries(path_str).expect("apk_entries");
        assert_eq!(entries, vec!["AndroidManifest.xml".to_string()]);

        // And the full round-trip through read_apk.
        let info = read_apk(path_str).expect("read_apk");
        assert_eq!(info.package, "com.example.demo");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reads_config_changes_for_activity_and_alias() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("com.example"))]);
        b.start("application", &[]);
        b.start("activity", &[("name", A::Str(".Resizable")), ("configChanges", A::Int(0xfb0))]);
        b.end("activity");
        b.start("activity", &[("name", A::Str(".Default"))]);
        b.end("activity");
        b.start("activity-alias", &[
            ("name", A::Str(".Shortcut")), ("targetActivity", A::Str(".Resizable")),
        ]);
        b.end("activity-alias");
        b.end("application");
        b.end("manifest");
        let (info, _) = parse_axml(&b.finish()).expect("parse");
        assert_eq!(info.activities[0].config_changes, 0xfb0);
        assert_eq!(info.activities[1].config_changes, 0);
        assert_eq!(info.activities[2].config_changes, 0xfb0);
    }

    #[test]
    fn reads_screen_orientation_through_an_alias() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("com.game"))]);
        b.start("application", &[]);
        // sensorLandscape = 6, the value a landscape-only game declares.
        b.start(
            "activity",
            &[("name", A::Str(".Game")), ("screenOrientation", A::Int(6))],
        );
        b.end("activity");
        b.start("activity", &[("name", A::Str(".Free"))]);
        b.end("activity");
        // `unspecified` is stored as 0xffffffff.
        b.start(
            "activity",
            &[
                ("name", A::Str(".Any")),
                ("screenOrientation", A::Int(u32::MAX)),
            ],
        );
        b.end("activity");
        b.start(
            "activity-alias",
            &[
                ("name", A::Str(".Launcher")),
                ("targetActivity", A::Str(".Game")),
            ],
        );
        b.end("activity-alias");
        b.end("application");
        b.end("manifest");
        let (info, _) = parse_axml(&b.finish()).expect("parse");
        assert_eq!(info.screen_orientation("com.game.Game"), Some(6));
        assert_eq!(info.screen_orientation("com.game.Free"), None);
        assert_eq!(info.screen_orientation("com.game.Any"), Some(-1));
        assert_eq!(info.screen_orientation("com.game.Missing"), None);
    }

    #[test]
    fn explicit_exported_and_service_default() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("com.example.svc"))]);
        b.start(
            "service",
            &[("name", A::Str(".Svc")), ("exported", A::Bool(true))],
        );
        b.end("service");
        b.start("receiver", &[("name", A::Str(".Rec"))]);
        b.end("receiver");
        b.end("manifest");
        let (info, _) = parse_axml(&b.finish()).expect("parse_axml");

        // Explicit exported is honoured, even for services.
        assert_eq!(info.services.len(), 1);
        assert!(info.services[0].exported);
        // A receiver with no intent-filter defaults to not exported.
        assert_eq!(info.receivers.len(), 1);
        assert!(!info.receivers[0].exported);
    }

    #[test]
    fn service_process_isolation_is_preserved() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("com.example.app"))]);
        b.start("application", &[]);
        for (name, value) in [
            (".Default", None),
            (".Local", Some(A::Bool(false))),
            (".Isolated", Some(A::Bool(true))),
            (".Resource", Some(A::Ref(0x7f01_0000))),
        ] {
            let mut attrs = vec![("name", A::Str(name))];
            if let Some(value) = value {
                attrs.push(("isolatedProcess", value));
            }
            b.start("service", &attrs);
            b.end("service");
        }
        b.end("application");
        b.end("manifest");
        let (info, _) = parse_axml(&b.finish()).expect("parse_axml");
        let isolation: Vec<_> = info.services.iter().map(|s| s.isolated_process).collect();
        assert_eq!(isolation, [false, false, true, true]);
    }

    #[test]
    fn service_discovery_keeps_only_actions_that_can_match_without_data() {
        let mut b = Axml::new();
        b.start("manifest", &[("package", A::Str("com.example.app"))]);
        b.start("application", &[]);
        b.start("service", &[("name", A::Str("org.example.SessionService"))]);
        b.start("intent-filter", &[]);
        b.start("action", &[("name", A::Str("androidx.media3.session.MediaSessionService"))]);
        b.end("action");
        b.end("intent-filter");
        b.start("intent-filter", &[]);
        b.start("action", &[("name", A::Str("example.play_uri"))]);
        b.end("action");
        b.start("data", &[("scheme", A::Str("https"))]);
        b.end("data");
        b.end("intent-filter");
        b.end("service");
        b.end("application");
        b.end("manifest");
        let (info, _) = parse_axml(&b.finish()).expect("parse_axml");
        assert_eq!(info.services[0].name, "org.example.SessionService");
        assert_eq!(info.services[0].service_actions, ["androidx.media3.session.MediaSessionService"]);
        assert!(!info.services[0].exported);
    }

    #[test]
    fn rejects_malformed_input() {
        assert!(parse_axml(&[0, 1, 2, 3]).is_err());
        assert!(extract_manifest("/nonexistent/pengudroid.apk").is_err());
    }

    #[test]
    fn dex_class_index_reads_actual_definitions_from_the_apk() {
        let descriptor = b"Lcom/example/DemoProvider;";
        let class_defs_off = 160usize;
        let mut dex = vec![0u8; class_defs_off + 32];
        dex[0..8].copy_from_slice(b"dex\n035\0");
        let mut set = |offset: usize, value: u32| {
            dex[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        };
        set(0x38, 1); // string_ids_size
        set(0x3c, 112); // string_ids_off
        set(0x40, 1); // type_ids_size
        set(0x44, 116); // type_ids_off
        set(0x60, 1); // class_defs_size
        set(0x64, class_defs_off as u32);
        set(112, 120); // string_ids[0] -> string_data_item
        set(116, 0); // type_ids[0] -> string_ids[0]
        dex[120] = descriptor.len() as u8;
        dex[121..121 + descriptor.len()].copy_from_slice(descriptor);
        // class_def.class_idx at class_defs_off is already zero.

        let path =
            std::env::temp_dir().join(format!("pengudroid-dex-index-{}.apk", std::process::id()));
        std::fs::write(&path, make_zip("classes.dex", &dex)).unwrap();
        let mut index = DexClassIndex::default();
        index.extend_from_apk(path.to_str().unwrap()).unwrap();
        assert_eq!(index.len(), 1);
        assert!(index.contains("com.example.DemoProvider"));
        assert!(!index.contains("com.example.ReferencedOnly"));
        assert!(dex_class_descriptors(b"not a DEX").is_none());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn original_libraries_are_private_abi_specific_and_not_reused() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let apk = |name: &str, entry: &str, data: &[u8]| {
            let path = root.path().join(name);
            std::fs::write(&path, make_zip(entry, data)).unwrap();
            path.to_str().unwrap().to_owned()
        };
        for abi in ["armeabi-v7a", "arm64-v8a"] {
            let entry = format!("lib/{abi}/libdemo.so");
            let bytes = b"\x7fELF\0untouched";
            let paths = [
                apk("base.apk", "lib/x86/libdemo.so", b"wrong ABI"),
                apk("split.apk", &entry, bytes),
                apk("data.apk", &format!("lib/{abi}/data.so"), b"not ELF"),
                apk("nested.apk", &format!("lib/{abi}/../outside.so"), b"ignored"),
            ];
            let stage = stage_original_libraries(root.path(), &paths, abi).unwrap();
            let path = stage.path().join("libdemo.so");
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o400);
            assert_eq!(std::fs::read(stage.path().join("data.so")).unwrap(), b"not ELF");
            assert!(!root.path().join("outside.so").exists());
            let duplicate = [paths[1].clone(), paths[1].clone()];
            assert!(stage_original_libraries(root.path(), &duplicate, abi).is_err());
            assert_eq!(extract_named(&paths[1], &entry).unwrap(), bytes);
            drop(stage);
            assert!(!path.exists());
        }
    }

    #[test]
    fn lists_and_extracts_native_libs() {
        let zip = make_zip("lib/x86_64/libdemo.so", b"\x7fELF-not-really");
        let path = std::env::temp_dir().join("pengudroid-native-libs-test.apk");
        std::fs::write(&path, &zip).unwrap();
        let p = path.to_str().unwrap();

        let libs = native_libs(p).unwrap();
        assert_eq!(libs.len(), 1);
        assert_eq!(libs[0].abi, "x86_64");
        assert_eq!(libs[0].file, "libdemo.so");
        assert_eq!(libs[0].entry, "lib/x86_64/libdemo.so");
        assert_eq!(libs[0].base(), "demo");

        let bytes = extract_named(p, "lib/x86_64/libdemo.so").unwrap();
        assert_eq!(bytes, b"\x7fELF-not-really");
        assert!(extract_named(p, "lib/x86_64/missing.so").is_err());

        let _ = std::fs::remove_file(&path);
    }
}
