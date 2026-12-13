//! Translate the host's UI locale into an Android language tag.

pub(crate) const ANDROID_LOCALE_PROPERTY_ENV: &str = "PENGUDROID_PROP_ro.product.locale";
const FALLBACK: &str = "en-US";

pub(crate) fn guest_language_tag() -> String {
    resolve_language_tag(|key| std::env::var(key).ok())
}

fn resolve_language_tag(get: impl Fn(&str) -> Option<String>) -> String {
    // LC_ALL overrides individual categories. LC_MESSAGES (not LC_CTYPE)
    // represents the phone's UI language. GNU gettext's LANGUAGE is not a
    // locale; it overrides only that library's choice of translations.
    [ANDROID_LOCALE_PROPERTY_ENV, "LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|key| get(key))
        .find(|value| !value.trim().is_empty())
        .and_then(|value| language_tag(&value))
        .unwrap_or_else(|| FALLBACK.to_owned())
}

fn language_tag(locale: &str) -> Option<String> {
    let (name, modifier) = locale.trim().split_once('@').unwrap_or((locale.trim(), ""));
    let name = name.split('.').next()?;
    if name.eq_ignore_ascii_case("C") || name.eq_ignore_ascii_case("POSIX") {
        return None;
    }
    let mut parts = name.split(['_', '-']).peekable();
    let language = parts.next()?;
    if !(2..=8).contains(&language.len()) || !language.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let mut tag = language.to_ascii_lowercase();
    let script = parts
        .next_if(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_alphabetic()))
        .or(match modifier {
            "latin" => Some("Latn"),
            "cyrillic" => Some("Cyrl"),
            _ => None,
        });
    if let Some(script) = script {
        let mut script = script.to_ascii_lowercase();
        script[..1].make_ascii_uppercase();
        tag.push('-');
        tag.push_str(&script);
    }
    if let Some(region) = parts.next_if(|s| {
        (s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic()))
            || (s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()))
    }) {
        tag.push('-');
        tag.push_str(&region.to_ascii_uppercase());
    }
    for subtag in parts {
        if subtag.is_empty()
            || subtag.len() > 8
            || !subtag.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return None;
        }
        tag.push('-');
        tag.push_str(&subtag.to_ascii_lowercase());
    }
    if modifier == "valencia" && language.eq_ignore_ascii_case("ca") && !tag.ends_with("-valencia")
    {
        tag.push_str("-valencia");
    }
    // Android properties allow at most 91 bytes excluding the terminator.
    (tag.len() <= 91).then_some(tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(env: &[(&str, &str)]) -> String {
        resolve_language_tag(|key| {
            env.iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        })
    }

    #[test]
    fn normalizes_phone_locale_and_preserves_script_and_region() {
        for (locale, tag) in [
            ("ru_RU.utf8", "ru-RU"),
            ("fi_FI.UTF-8", "fi-FI"),
            ("zh_hant_tw", "zh-Hant-TW"),
            ("sr_RS.UTF-8@latin", "sr-Latn-RS"),
            ("ca_ES@valencia", "ca-ES-valencia"),
            ("es-419", "es-419"),
            ("pt", "pt"),
            ("de-DE-u-co-phonebk", "de-DE-u-co-phonebk"),
        ] {
            assert_eq!(resolve(&[("LANG", locale)]), tag, "{locale}");
        }
    }

    #[test]
    fn respects_message_locale_precedence_and_explicit_android_override() {
        let host = [
            ("LANG", "ru_RU.utf8"),
            ("LC_CTYPE", "C"),
            ("LANGUAGE", "de:en"),
        ];
        let messages = [
            host.as_slice(),
            &[("LC_MESSAGES", "uk_UA.utf8"), ("LC_ALL", "")],
        ]
        .concat();
        let all = [
            host.as_slice(),
            &[("LC_MESSAGES", "uk_UA.utf8"), ("LC_ALL", "fr_CA")],
        ]
        .concat();
        let explicit = [all.as_slice(), &[(ANDROID_LOCALE_PROPERTY_ENV, "ja-JP")]].concat();
        assert_eq!(resolve(&host), "ru-RU");
        assert_eq!(resolve(&messages), "uk-UA");
        assert_eq!(resolve(&all), "fr-CA");
        assert_eq!(resolve(&explicit), "ja-JP");
    }

    #[test]
    fn falls_back_when_host_has_no_language() {
        assert_eq!(resolve(&[]), FALLBACK);
        for locale in ["C", "C.UTF-8", "POSIX", "_RU", "ru__RU", "ru RU", "ё"] {
            assert_eq!(resolve(&[("LC_ALL", locale), ("LANG", "ru_RU")]), FALLBACK);
        }
    }
}
