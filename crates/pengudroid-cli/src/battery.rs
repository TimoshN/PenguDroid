//! Publish the host battery as Android's sticky BATTERY_CHANGED snapshot.
use crate::jni::{JValue, JniEnv};
use std::path::Path;
use std::sync::Mutex;

const ACTION: &str = "android.intent.action.BATTERY_CHANGED";
static LAST: Mutex<Option<Battery>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Battery {
    level: i32,
    status: i32,
    plugged: i32,
}

fn property(path: &Path, name: &str) -> Option<String> {
    std::fs::read_to_string(path.join(name))
        .ok()
        .map(|value| value.trim().to_owned())
}

fn battery_status(status: &str) -> i32 {
    match status {
        "Charging" => 2,
        "Discharging" => 3,
        "Not charging" => 4,
        "Full" => 5,
        _ => 1, // BATTERY_STATUS_UNKNOWN
    }
}

fn plugged_type(typ: &str) -> i32 {
    match typ {
        "Mains" => 1,
        "Wireless" => 4,
        "USB" => 2,
        usb if usb.starts_with("USB_") => 2,
        _ => 0,
    }
}

fn read_battery(root: &Path) -> Option<Battery> {
    let mut battery = None;
    let mut plugged = 0;
    for supply in std::fs::read_dir(root).ok()?.flatten() {
        let path = supply.path();
        let Some(typ) = property(&path, "type") else {
            continue;
        };
        if typ == "Battery" {
            if battery.is_some()
                || property(&path, "present").as_deref() == Some("0")
                || property(&path, "scope").as_deref() == Some("Device")
            {
                continue;
            }
            let Some(level) = property(&path, "capacity").and_then(|v| v.parse::<i32>().ok())
            else {
                continue;
            };
            if !(0..=100).contains(&level) {
                continue;
            }
            let status = battery_status(property(&path, "status").as_deref().unwrap_or(""));
            battery = Some((level, status));
        } else if property(&path, "online").as_deref() == Some("1") {
            plugged |= plugged_type(&typ);
        }
    }
    let (level, status) = battery?;
    // Android describes a single source. Prefer wired power when a driver
    // reports both its AC and USB supply online.
    let plugged = if plugged == 0 {
        0
    } else {
        1 << plugged.trailing_zeros()
    };
    Some(Battery {
        level,
        status,
        plugged,
    })
}

fn publish(env: &JniEnv, battery: Battery) -> Option<()> {
    let _frame = env.local_frame(24)?;
    let class = env.find_class("android/content/Intent")?;
    let ctor = env.method_id(class, "<init>", "(Ljava/lang/String;)V")?;
    let intent = env.new_object(
        class,
        ctor,
        &[JValue {
            l: env.new_string(ACTION),
        }],
    )?;
    let extra_int = env.method_id(
        class,
        "putExtra",
        "(Ljava/lang/String;I)Landroid/content/Intent;",
    )?;
    let extra_bool = env.method_id(
        class,
        "putExtra",
        "(Ljava/lang/String;Z)Landroid/content/Intent;",
    )?;
    for (name, value) in [
        ("level", battery.level),
        ("scale", 100),
        ("status", battery.status),
        ("plugged", battery.plugged),
    ] {
        env.call_object(
            intent,
            extra_int,
            &[
                JValue {
                    l: env.new_string(name),
                },
                JValue { i: value },
            ],
        )?;
    }
    env.call_object(
        intent,
        extra_bool,
        &[
            JValue {
                l: env.new_string("present"),
            },
            JValue { z: 1 },
        ],
    )?;
    crate::apphost::publish_sticky_broadcast(env, ACTION, Some(intent))
}

/// Refresh the snapshot returned by registerReceiver. This does not emit a
/// live broadcast to already registered receivers.
pub(super) fn refresh(env: &JniEnv) {
    let Ok(mut last) = LAST.lock() else { return };
    let battery = read_battery(Path::new("/sys/class/power_supply"));
    if *last == battery {
        return;
    }
    let result = if let Some(battery) = battery {
        publish(env, battery)
    } else {
        crate::apphost::publish_sticky_broadcast(env, ACTION, None)
    };
    if result.is_some() {
        if let Some(battery) = battery {
            println!(
                "battery: BATTERY_CHANGED level={} status={} plugged={}",
                battery.level, battery.status, battery.plugged
            );
        }
        *last = battery;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_actual_capacity_and_power_supply_not_a_fabricated_full_battery() {
        let dir = std::env::temp_dir().join(format!(
            "pengudroid-battery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let root = dir.as_path();
        for (supply, props) in [
            (
                "main",
                &[
                    ("type", "Battery\n"),
                    ("capacity", "100\n"),
                    ("status", "Charging\n"),
                ][..],
            ),
            ("ac", &[("type", "Mains\n"), ("online", "1\n")][..]),
            ("usb", &[("type", "USB\n"), ("online", "0\n")][..]),
        ] {
            std::fs::create_dir(root.join(supply)).unwrap();
            for (name, value) in props {
                std::fs::write(root.join(supply).join(name), value).unwrap();
            }
        }
        assert_eq!(
            read_battery(root),
            Some(Battery {
                level: 100,
                status: 2,
                plugged: 1
            })
        );
        std::fs::write(root.join("ac/online"), "0").unwrap();
        std::fs::write(root.join("main/capacity"), "9").unwrap();
        std::fs::write(root.join("main/status"), "Discharging").unwrap();
        assert_eq!(
            read_battery(root),
            Some(Battery {
                level: 9,
                status: 3,
                plugged: 0
            })
        );
        std::fs::write(root.join("main/present"), "0").unwrap();
        assert_eq!(read_battery(root), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
