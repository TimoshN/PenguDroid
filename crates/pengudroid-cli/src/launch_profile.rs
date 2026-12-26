//! A bounded, allowlisted snapshot for the Qt info page. Report the final ART
//! arguments and guest environment, not package defaults or arbitrary -D values.

pub(crate) fn report(xmx: &str, extra: &[String], aot_pairs: Option<usize>, enabled: bool) {
    let aot = match aot_pairs {
        None => "error".into(),
        Some(_) if !enabled => "off".into(),
        Some(count) => count.to_string(),
    };
    let profile = describe(crate::nativelib::host_abi(), xmx, extra, &aot, |key| {
        if key == crate::qt_transport::WEBVIEW {
            // The FD number has already been removed from the environment.
            return crate::qt_transport::ART_WEBVIEW
                .lock()
                .unwrap()
                .is_some()
                .then(|| "1".into());
        }
        std::env::var(key).ok()
    });
    eprintln!("pengudroid launch profile: {profile}");
}

fn describe(
    abi: &str,
    xmx: &str,
    extra: &[String],
    aot: &str,
    env: impl Fn(&str) -> Option<String>,
) -> String {
    let option = |prefix: &str| extra.iter().rev().find_map(|s| s.strip_prefix(prefix));
    let number = |prefix: &str| {
        option(prefix)
            .and_then(|value| value.parse::<u32>().ok())
            .map_or_else(|| "default".into(), |n| n.to_string())
    };
    let xint = extra.iter().any(|arg| arg == "-Xint");
    let enabled = |key| env(key).as_deref() == Some("1");
    let jit = !xint
        && match option("-Xusejit:") {
            Some("false") => false,
            Some("true") => true,
            _ => enabled("PENGUDROID_ART_JIT"),
        };
    let heap = option("-Xmx").unwrap_or(xmx);
    let digits = heap
        .strip_suffix(['k', 'K', 'm', 'M', 'g', 'G'])
        .unwrap_or(heap);
    let heap =
        if heap.len() <= 20 && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            heap
        } else {
            "unknown"
        };
    let warmup = number("-Xjitwarmupthreshold:");
    let threshold = number("-Xjitthreshold:");

    // This is the requested profile, not a claim that hardware decoding or
    // a specific graphics transport succeeded for the current video/frame.
    let stream = enabled("PENGUDROID_STREAMCAMERA");
    let avc = enabled("PENGUDROID_CODEC2_AVC");
    let player = match abi {
        "arm64-v8a" => stream || avc,
        "armeabi-v7a" => {
            enabled("PENGUDROID_CODEC2_ARM32")
                && (stream || avc || enabled("PENGUDROID_CODEC2_AAC"))
        }
        _ => false,
    };
    let codec2 = if env("PENGUDROID_NO_CODEC2_SERVICE").is_some_and(|s| s != "0") {
        "off"
    } else if !player {
        "default"
    } else if stream {
        "streamcamera"
    } else {
        "software"
    };
    let graphics = if env("PENGUDROID_FORCE_DMABUF").is_some() {
        "dmabuf"
    } else if env("PENGUDROID_FORCE_SHM").is_some() {
        "shm"
    } else if env("PENGUDROID_GRALLOC").is_none() {
        "auto"
    } else if env("PENGUDROID_GRALLOC_RING")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
    {
        "ring"
    } else {
        "gralloc"
    };
    let webview = if enabled(crate::qt_transport::WEBVIEW) {
        "aurora"
    } else if !env("PENGUDROID_WEBVIEW").is_some_and(|s| s != "0") {
        "off"
    } else if env("PENGUDROID_WEBVIEW_SOFTWARE").is_some_and(|s| s != "0") {
        "software"
    } else {
        "auto"
    };
    format!(
        "abi={abi} xint={xint} jit={jit} aot={aot} heap={heap} warmup={warmup} threshold={threshold} \
         codec2={codec2} graphics={graphics} webview={webview}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpreter_overrides_jit_without_exposing_other_vm_options() {
        let flags = ["-Xint", "-Xusejit:true", "-Xmx256m", "-Dtoken=secret"].map(String::from);
        let profile = describe("arm64-v8a", "512m", &flags, "0", |_| Some("1".into()));
        assert!(profile.contains("xint=true jit=false aot=0 heap=256m"));
        assert!(profile.contains("codec2=off"));
        assert!(!profile.contains("secret"));
    }

    #[test]
    fn aurora_provider_is_not_reported_as_disabled_chromium() {
        for abi in ["armeabi-v7a", "arm64-v8a"] {
            let profile = describe(abi, "512m", &[], "0", |key| {
                (key == crate::qt_transport::WEBVIEW).then(|| "1".into())
            });
            assert!(profile.ends_with("webview=aurora"));
        }
    }

    #[test]
    fn hosted_aot_and_jit_coexist_and_codec_selection_respects_the_service() {
        let flags = ["-Xjitwarmupthreshold:512", "-Xjitthreshold:4096"].map(String::from);
        let profile = describe("armeabi-v7a", "512m", &flags, "3", |key| match key {
            "PENGUDROID_ART_JIT"
            | "PENGUDROID_CODEC2_ARM32"
            | "PENGUDROID_STREAMCAMERA"
            | "PENGUDROID_GRALLOC"
            | "PENGUDROID_GRALLOC_RING" => Some("1".into()),
            _ => None,
        });
        assert_eq!(
            profile,
            "abi=armeabi-v7a xint=false jit=true aot=3 heap=512m warmup=512 threshold=4096 \
             codec2=streamcamera graphics=ring webview=off"
        );
        let profile = describe(
            "arm64-v8a",
            "512m",
            &["-Xusejit:false".into()],
            "error",
            |key| matches!(key, "PENGUDROID_ART_JIT" | "PENGUDROID_CODEC2_AVC").then(|| "1".into()),
        );
        assert!(profile.contains("jit=false aot=error"));
        assert!(profile.contains("codec2=software"));
    }
}
