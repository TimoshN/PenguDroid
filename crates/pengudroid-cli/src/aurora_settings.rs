//! Settings sent by the Aurora launcher over the inherited dconf pipe.

const UI_MODE_NIGHT_MASK: i32 = 0x30;

pub(crate) const NIGHT_MODE_ENV: &str = "PENGUDROID_ANDROID_NIGHT_MODE";
pub(crate) const WATCH_FD_ENV: &str = "PENGUDROID_DCONF_SETTINGS_FD";
pub(crate) const COLOR_SCHEME_KEY: &str = "/desktop/jolla/theme/color_scheme";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NightMode {
    Light = 0x10,
    Dark = 0x20,
}

impl NightMode {
    pub(crate) fn from_dconf(scheme: i32) -> Option<Self> {
        match scheme {
            // Silica names these by foreground/background, not by brightness.
            0 => Some(Self::Dark),  // LightOnDark
            1 => Some(Self::Light), // DarkOnLight
            _ => None,
        }
    }

    pub(crate) fn initial() -> Option<Self> {
        match std::env::var(NIGHT_MODE_ENV).ok()?.as_str() {
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub(crate) fn apply(self, ui_mode: i32) -> i32 {
        (ui_mode & !UI_MODE_NIGHT_MASK) | self as i32
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Setting {
    TopInset(i32),
    CutoutInset(i32),
    NightMode(NightMode),
}

impl Setting {
    // The existing merged top inset uses non-negative little-endian i32s.
    // Disjoint negative ranges carry theme and hardware cutout separately.
    pub(crate) fn encode(self) -> [u8; 4] {
        let value = match self {
            Self::TopInset(height) => height,
            Self::CutoutInset(height) => -0x1000 - height.clamp(0, 4096),
            Self::NightMode(mode) => -(mode as i32),
        };
        value.to_le_bytes()
    }

    pub(crate) fn decode(bytes: [u8; 4]) -> Option<Self> {
        match i32::from_le_bytes(bytes) {
            height @ 0..=4096 => Some(Self::TopInset(height)),
            value @ -8192..=-4096 => Some(Self::CutoutInset(-0x1000 - value)),
            -0x10 => Some(Self::NightMode(NightMode::Light)),
            -0x20 => Some(Self::NightMode(NightMode::Dark)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dconf_scheme_only_replaces_the_android_night_bits() {
        assert_eq!(NightMode::from_dconf(0), Some(NightMode::Dark));
        assert_eq!(NightMode::from_dconf(1), Some(NightMode::Light));
        assert_eq!(NightMode::from_dconf(2), None);
        assert_eq!(NightMode::Dark.apply(0x13), 0x23);
        assert_eq!(NightMode::Light.apply(0x23), 0x13);
    }

    #[test]
    fn theme_and_inset_events_cannot_collide() {
        for event in [
            Setting::TopInset(0),
            Setting::TopInset(0x20),
            Setting::TopInset(4096),
            Setting::CutoutInset(0),
            Setting::CutoutInset(96),
            Setting::CutoutInset(4096),
            Setting::NightMode(NightMode::Light),
            Setting::NightMode(NightMode::Dark),
        ] {
            assert_eq!(Setting::decode(event.encode()), Some(event));
        }
        assert_eq!(Setting::decode((-1_i32).to_le_bytes()), None);
        assert_eq!(Setting::decode(4097_i32.to_le_bytes()), None);
    }
}
