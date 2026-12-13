//! Photo-only adapter for MAX 26.41.0's in-process CameraX view. Its chat
//! camera doesn't launch ACTION_IMAGE_CAPTURE. Keep this version-gated and
//! feed the JPEG into MAX's own attachment editor, never directly to Send.

use super::{
    HOSTED_ACTIVITY, attachment_provider, create_picked_batch, file_pick_destination_dir,
    poll_host_file_pick, request_host_file_pick,
};
use crate::client::Client;
use crate::jni::{JClass, JObject, JValue, JniEnv};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const ACTION: &str = "org.pengudroid.action.CAPTURE_PHOTO";
const CHAT_CAMERA: i32 = 0x7f09_0356;
const GALLERY_CAMERA: i32 = 0x7f09_0394;
const CLOSE_CAMERA: i32 = 0x7f09_0a0d;
const MAX_JPEG: u64 = 4 * 1024 * 1024;

struct Pending {
    client: Client,
    view: usize, // global JNI reference, released on the main thread
}

#[derive(Default)]
struct State {
    pending: Option<Pending>,
    next_scan: Option<Instant>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

pub(super) fn configure(package: &str, version: u32) {
    if matches_max(package, version)
        && std::env::var_os("PENGUDROID_QT_HOST").is_some()
        && std::env::var("PENGUDROID_MAX_CAMERA").as_deref() != Ok("0")
    {
        let _ = STATE.set(Mutex::new(State::default()));
    }
}

fn matches_max(package: &str, version: u32) -> bool {
    package == "ru.oneme.app" && version == 6931
}

fn activity_decor(env: &JniEnv) -> Option<JObject> {
    let guard = HOSTED_ACTIVITY.lock().unwrap_or_else(|e| e.into_inner());
    let record = guard.as_ref()?.stack.last()?.record as JObject;
    let class = env.find_class("android/app/ActivityThread$ActivityClientRecord")?;
    let field = env.field_id(class, "activity", "Landroid/app/Activity;")?;
    let activity = env.object_field(record, field);
    drop(guard);
    let class = env.find_class("android/app/Activity")?;
    let get = env.method_id(class, "getWindow", "()Landroid/view/Window;")?;
    let window = object(env.call_object(activity, get, &[])?)?;
    let class = env.find_class("android/view/Window")?;
    let get = env.method_id(class, "peekDecorView", "()Landroid/view/View;")?;
    object(env.call_object(window, get, &[])?)
}

fn object(value: JObject) -> Option<JObject> {
    (!value.is_null()).then_some(value)
}

fn find_view(env: &JniEnv, parent: JObject, id: i32) -> Option<JObject> {
    let class = env.find_class("android/view/View")?;
    let find = env.method_id(class, "findViewById", "(I)Landroid/view/View;")?;
    object(env.call_object(parent, find, &[JValue { i: id }])?)
}

fn expanded_view(env: &JniEnv, decor: JObject, require_shown: bool) -> Option<(i32, JObject)> {
    let view_class = env.find_class("android/view/View")?;
    let is_shown = env.method_id(view_class, "isShown", "()Z")?;
    for id in [CHAT_CAMERA, GALLERY_CAMERA] {
        let Some(view) = find_view(env, decor, id) else {
            continue;
        };
        let class = env.object_class(view)?;
        let expanded = env.field_id(class, "n", "Z")?;
        if env.boolean_field(view, expanded)
            && (!require_shown || env.call_boolean(view, is_shown, &[])?)
        {
            return Some((id, view));
        }
    }
    None
}

fn collapse(env: &JniEnv, view: JObject) {
    let _ = (|| {
        let button = find_view(env, view, CLOSE_CAMERA)?;
        let class = env.find_class("android/view/View")?;
        let click = env.method_id(class, "performClick", "()Z")?;
        env.call_boolean(button, click, &[])
    })();
}

fn load_class(env: &JniEnv, owner: JClass, name: &str) -> Option<JClass> {
    let class = env.find_class("java/lang/Class")?;
    let get_loader = env.method_id(class, "getClassLoader", "()Ljava/lang/ClassLoader;")?;
    let loader = object(env.call_object(owner, get_loader, &[])?)?;
    let class = env.find_class("java/lang/ClassLoader")?;
    let load = env.method_id(class, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;")?;
    object(env.call_object(
        loader,
        load,
        &[JValue {
            l: env.new_string(name),
        }],
    )?)
}

fn readable_jpeg(env: &JniEnv, view: JObject, uri: JObject) -> Option<()> {
    let class = env.find_class("android/view/View")?;
    let get = env.method_id(class, "getContext", "()Landroid/content/Context;")?;
    let context = object(env.call_object(view, get, &[])?)?;
    let class = env.find_class("android/content/Context")?;
    let get = env.method_id(
        class,
        "getContentResolver",
        "()Landroid/content/ContentResolver;",
    )?;
    let resolver = object(env.call_object(context, get, &[])?)?;
    let class = env.find_class("android/content/ContentResolver")?;
    let get_type = env.method_id(class, "getType", "(Landroid/net/Uri;)Ljava/lang/String;")?;
    (env.get_string(env.call_object(resolver, get_type, &[JValue { l: uri }])?)?
        .as_str()
        == "image/jpeg")
        .then_some(())
}

fn deliver_photo(env: &JniEnv, view: JObject, path: &str) -> Option<()> {
    let owner = env.object_class(view)?;
    let camera = object(env.object_field(view, env.field_id(owner, "a", "Ln7g;")?))?;
    let class = env.object_class(camera)?;
    let model = object(env.object_field(camera, env.field_id(class, "d", "Ls7g;")?))?;
    let model_class = env.object_class(model)?;
    let events = object(env.object_field(model, env.field_id(model_class, "q", "Llc7;")?))?;
    let events_class = env.object_class(events)?;
    let emit = env.method_id(events_class, "e", "(Ljava/lang/Object;)V")?;

    // Publish the same attachment event as MAX's CameraX success path. The
    // source is our read-only attachment URI: MAX's scoped-storage writer
    // normally inserts into MediaStore, which we intentionally don't expose
    // for writes to Aurora's photo library.
    let uri = object(attachment_provider::uri(env, path)?)?;
    if readable_jpeg(env, view, uri).is_none() {
        eprintln!("apphost: attachment provider cannot read the captured JPEG");
        return None;
    }
    let uri_class = env.find_class("android/net/Uri")?;
    let to_string = env.method_id(uri_class, "toString", "()Ljava/lang/String;")?;
    let uri_string = object(env.call_object(uri, to_string, &[])?)?;
    let hash = env.method_id(uri_class, "hashCode", "()I")?;
    let id = i64::from(env.call_int(uri, hash, &[])?);
    let class = load_class(env, owner, "ema")?;
    let new = env.method_id(
        class,
        "<init>",
        "(IJLjava/lang/String;Ljava/lang/String;IJLjava/lang/String;JLandroid/net/Uri;)V",
    )?;
    let photo = object(env.new_object(
        class,
        new,
        &[
            JValue { i: 1 }, // Photo
            JValue { j: id },
            JValue { l: uri_string },
            JValue { l: uri_string },
            JValue { i: 0 },
            JValue { j: 0 },
            JValue {
                l: env.new_string("image/jpeg"),
            },
            JValue { j: 0 },
            JValue {
                l: std::ptr::null_mut(),
            },
        ],
    )?)?;
    let event_class = load_class(env, owner, "f7g")?;
    let new = env.method_id(event_class, "<init>", "(Lema;I)V")?;
    let mut position = -1;
    if env.boolean_field(model, env.field_id(model_class, "l", "Z")?) {
        let selection = object(env.object_field(model, env.field_id(model_class, "e", "Lfma;")?))?;
        let class = env.object_class(selection)?;
        let album = object(env.object_field(selection, env.field_id(class, "a", "Lcqh;")?))?;
        let class = env.object_class(album)?;
        let append = env.method_id(class, "u", "(Lema;)I")?;
        position = env.call_int(album, append, &[JValue { l: photo }])? - 1;
    }
    let event = object(env.new_object(
        event_class,
        new,
        &[JValue { l: photo }, JValue { i: position }],
    )?)?;
    env.call_void(events, emit, &[JValue { l: event }])
        .then_some(())
}

fn save_attachment(jpeg: &[u8]) -> Option<PathBuf> {
    let batch = create_picked_batch(&file_pick_destination_dir()?).ok()?;
    let path = batch.join("Photo.jpg");
    let result = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| file.write_all(jpeg));
    if result.is_err() {
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&batch);
        return None;
    }
    Some(path)
}

fn valid_photo_path(dir: &Path, path: &Path) -> bool {
    path.parent() == Some(dir)
        && path.file_name().and_then(|f| f.to_str()).is_some_and(|f| {
            f.strip_prefix("guest-camera-")
                .and_then(|f| f.strip_suffix(".jpg"))
                .is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        })
}

fn take_photo(path: &Path) -> Option<Vec<u8>> {
    let dir = PathBuf::from(std::env::var_os("XDG_CACHE_HOME")?).join("pengudroid-camera");
    if !valid_photo_path(&dir, path) {
        return None;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let size = file.metadata().ok()?;
    if !size.is_file() || size.len() > MAX_JPEG {
        return None;
    }
    let mut jpeg = Vec::with_capacity(size.len() as usize);
    let result = file.take(MAX_JPEG + 1).read_to_end(&mut jpeg);
    let _ = std::fs::remove_file(path);
    result.ok()?;
    (jpeg.len() as u64 <= MAX_JPEG
        && jpeg.starts_with(&[0xff, 0xd8])
        && jpeg.ends_with(&[0xff, 0xd9]))
    .then_some(jpeg)
}

/// Called between messages on the Android main looper. Returns true while
/// this adapter owns the file picker, preventing concurrent selections.
pub(super) fn tick(env: &JniEnv) -> bool {
    let Some(state) = STATE.get() else {
        return false;
    };
    let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pending) = &state.pending {
        let Some(result) = poll_host_file_pick(&pending.client) else {
            return true;
        };
        let pending = state.pending.take().unwrap();
        let _frame = env.local_frame(32);
        let view = pending.view as JObject;
        let jpeg = result.ok().and_then(|path| take_photo(Path::new(&path)));
        if activity_decor(env)
            .and_then(|decor| expanded_view(env, decor, false))
            .is_some_and(|(_, current)| env.is_same_object(view, current))
        {
            collapse(env, view);
            if let Some(jpeg) = jpeg {
                if let Some(path) = save_attachment(&jpeg) {
                    if path
                        .to_str()
                        .and_then(|p| deliver_photo(env, view, p))
                        .is_some()
                    {
                        println!(
                            "apphost: delivered StreamCamera photo to MAX attachment editor ({} bytes)",
                            jpeg.len()
                        );
                    } else {
                        let _ = std::fs::remove_file(&path);
                        if let Some(parent) = path.parent() {
                            let _ = std::fs::remove_dir(parent);
                        }
                        eprintln!("apphost: MAX rejected the captured photo");
                    }
                } else {
                    eprintln!("apphost: cannot retain the captured photo as a private attachment");
                }
            }
        }
        env.delete_global_ref(view);
        return true;
    }
    let now = Instant::now();
    if state.next_scan.is_some_and(|time| time > now) {
        return false;
    }
    state.next_scan = Some(now + Duration::from_millis(100));
    let _frame = env.local_frame(32);
    let Some((id, view)) = activity_decor(env).and_then(|decor| expanded_view(env, decor, true))
    else {
        return false;
    };
    let Some(reference) = env.new_global_ref(view) else {
        return false;
    };
    if let Some(client) = request_host_file_pick(ACTION, "image/jpeg") {
        println!("apphost: MAX requested StreamCamera photo from view {id:#x}");
        state.pending = Some(Pending {
            client,
            view: reference as usize,
        });
        true
    } else {
        env.delete_global_ref(reference);
        collapse(env, view);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_is_gated_to_the_known_max_abi() {
        assert!(matches_max("ru.oneme.app", 6931));
        assert!(!matches_max("ru.oneme.app", 6932));
        assert!(!matches_max("other.app", 6931));
    }

    #[test]
    fn imported_photo_batch_matches_the_attachment_provider_contract() {
        let root = std::env::temp_dir().join(format!(
            "pengudroid-camera-test-{}-{}",
            std::process::id(),
            super::super::monotonic_ms()
        ));
        let batch = create_picked_batch(&root).unwrap();
        let name = batch.file_name().unwrap().to_str().unwrap();
        let (pid, tick) = name.split_once('-').unwrap();
        assert_eq!(pid.parse::<u32>().unwrap(), std::process::id());
        assert!(tick.parse::<u64>().is_ok());
        std::fs::remove_dir(batch).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn only_a_private_camera_temporary_can_be_read_and_removed() {
        let dir = Path::new("/app/cache/pengudroid-camera");
        assert!(valid_photo_path(dir, &dir.join("guest-camera-a7bR90.jpg")));
        assert!(!valid_photo_path(
            dir,
            &dir.join("../guest-camera-a7bR90.jpg")
        ));
        assert!(!valid_photo_path(dir, &dir.join("another.jpg")));
    }
}
