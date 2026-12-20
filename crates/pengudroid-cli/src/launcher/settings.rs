//! Per-APK launch preferences. Keep the UI's typed values separate from the
//! user's free-form pengudroid.env and from Android's resettable app data.

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const FILE: &str = "launch.json";
const MAX_BYTES: u64 = 8192;

#[derive(Default, Debug, Copy, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Execution {
    #[default]
    Auto,
    Jit,
    Xint,
}

#[derive(Default, Debug, Copy, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Codec2 {
    #[default]
    Auto,
    Off,
    Software,
    StreamCamera,
}

#[derive(Default, Debug, Copy, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Graphics {
    #[default]
    Auto,
    Gralloc,
    Ring,
    Dmabuf,
    Shm,
}

#[derive(Default, Debug, Copy, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum WebView {
    #[default]
    Auto,
    Off,
    Software,
    Hardware,
}

#[derive(Default, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Settings {
    pub execution: Execution,
    pub disable_aot: bool,
    pub heap_mb: Option<u16>,
    pub jit_warmup: Option<u16>,
    pub jit_threshold: Option<u16>,
    codec2: Codec2,
    graphics: Graphics,
    webview: WebView,
}

impl Settings {
    pub fn parse(bytes: &[u8]) -> io::Result<Self> {
        let invalid = || io::Error::new(ErrorKind::InvalidData, "invalid launch.json");
        if bytes.len() as u64 > MAX_BYTES {
            return Err(invalid());
        }
        let value: Self = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if value.heap_mb.is_some_and(|n| !(64..=2048).contains(&n)) {
            return Err(invalid());
        }
        match (value.jit_warmup, value.jit_threshold) {
            (None, None) => (),
            (Some(warmup), Some(threshold)) if warmup > 0 && warmup < threshold => (),
            _ => return Err(invalid()),
        }
        Ok(value)
    }

    pub fn load(prefix: &Path) -> io::Result<Self> {
        let file = match File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(prefix.join(FILE))
        {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            result => result?,
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(ErrorKind::InvalidData, "not a file"));
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        Self::parse(&bytes)
    }

    pub fn save(&self, prefix: &Path) -> io::Result<()> {
        let mut pending = tempfile::NamedTempFile::new_in(prefix)?;
        serde_json::to_writer_pretty(&mut pending, self)?;
        pending.write_all(b"\n")?;
        pending.as_file().sync_all()?;
        pending.persist(prefix.join(FILE))?;
        Ok(())
    }

    // Feed the existing capability checks, rather than forcing unsupported
    // libraries into the guest. Auto leaves hand-written overrides untouched.
    pub fn apply_media(&self, env: &mut Vec<(String, String)>) {
        env.retain(|(key, _)| match key.as_str() {
            "PENGUDROID_NO_CODEC2_SERVICE"
            | "PENGUDROID_CODEC2_AVC"
            | "PENGUDROID_CODEC2_ARM32"
            | "PENGUDROID_CODEC2_AAC"
            | "PENGUDROID_STREAMCAMERA" => matches!(self.codec2, Codec2::Auto),
            "PENGUDROID_WEBVIEW" | "PENGUDROID_WEBVIEW_SOFTWARE" => {
                matches!(self.webview, WebView::Auto)
            }
            "PENGUDROID_FORCE_SHM"
            | "PENGUDROID_FORCE_DMABUF"
            | "PENGUDROID_GRALLOC"
            | "PENGUDROID_GRALLOC_SHM"
            | "PENGUDROID_GRALLOC_RING" => {
                matches!(self.graphics, Graphics::Auto)
            }
            _ => true,
        });
        let mut set = |key: &str, value: &str| env.push((key.into(), value.into()));
        match self.codec2 {
            Codec2::Auto => (),
            Codec2::Off => {
                set("PENGUDROID_NO_CODEC2_SERVICE", "1");
                set("PENGUDROID_CODEC2_AVC", "0");
                set("PENGUDROID_STREAMCAMERA", "0");
            }
            Codec2::Software | Codec2::StreamCamera => {
                set("PENGUDROID_CODEC2_AVC", "1");
                let hw = matches!(self.codec2, Codec2::StreamCamera);
                set("PENGUDROID_STREAMCAMERA", if hw { "1" } else { "0" });
            }
        }
        match self.webview {
            WebView::Auto => (),
            WebView::Off => set("PENGUDROID_WEBVIEW", "0"),
            WebView::Software => set("PENGUDROID_WEBVIEW_SOFTWARE", "1"),
            WebView::Hardware => set("PENGUDROID_WEBVIEW_SOFTWARE", "0"),
        }
        match self.graphics {
            Graphics::Auto => (),
            Graphics::Gralloc => set("PENGUDROID_GRALLOC_RING", "0"),
            Graphics::Ring => set("PENGUDROID_GRALLOC_RING", "1"),
            Graphics::Dmabuf => set("PENGUDROID_FORCE_DMABUF", "1"),
            Graphics::Shm => set("PENGUDROID_FORCE_SHM", "1"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_leave_manual_overrides_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path();
        let mut env = super::super::create_prefix(prefix, "org.example").unwrap();
        let manual = std::fs::read(prefix.join("pengudroid.env")).unwrap();
        env.push(("PENGUDROID_NO_CODEC2_SERVICE".into(), "1".into()));
        env.push(("PENGUDROID_FORCE_DMABUF".into(), "1".into()));
        let before = env.clone();
        Settings::load(prefix).unwrap().apply_media(&mut env);
        assert_eq!(env, before);
        let config = Settings::parse(br#"{"execution":"jit","heapMb":768,"jitWarmup":256,"jitThreshold":4096,"codec2":"software","graphics":"shm","webview":"off"}"#).unwrap();
        config.save(prefix).unwrap();
        let loaded = Settings::load(prefix).unwrap();
        assert_eq!(loaded.heap_mb, Some(768));
        assert_eq!(loaded.execution, Execution::Jit);
        loaded.apply_media(&mut env);
        assert!(!env
            .iter()
            .any(|(key, _)| key == "PENGUDROID_NO_CODEC2_SERVICE"
                || key == "PENGUDROID_FORCE_DMABUF"));
        assert!(env.contains(&("PENGUDROID_STREAMCAMERA".into(), "0".into())));
        assert!(env.contains(&("PENGUDROID_FORCE_SHM".into(), "1".into())));
        assert!(env.contains(&("PENGUDROID_WEBVIEW".into(), "0".into())));
        Settings::default().save(prefix).unwrap();
        assert_eq!(Settings::load(prefix).unwrap().heap_mb, None);
        assert_eq!(
            std::fs::read(prefix.join("pengudroid.env")).unwrap(),
            manual
        );
    }

    #[test]
    fn rejects_invalid_or_unrelated_options() {
        for json in [
            r#"{"heapMb":63}"#,
            r#"{"heapMb":2049}"#,
            r#"{"jitWarmup":100}"#,
            r#"{"jitWarmup":100,"jitThreshold":99}"#,
            r#"{"codec2":"invalid"}"#,
            r#"{"LD_PRELOAD":"foo"}"#,
        ] {
            assert!(Settings::parse(json.as_bytes()).is_err());
        }
    }
}
