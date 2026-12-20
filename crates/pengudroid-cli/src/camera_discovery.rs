//! Opt-in Camera2 service. Discovery is read-only unless the Qt host supplies
//! a connected anonymous preview socket after consent.

use crate::jni::{JObject, JValue, JniEnv};
use std::fmt::Write as _;
use std::fs::File;
use std::io::Write as _;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::sync::{Mutex, OnceLock};

const PREVIEW_FD: &str = "PENGUDROID_CAMERA2_PREVIEW_FD";
const PHOTO: &str = "PENGUDROID_CAMERA2_PHOTO";
const VIDEO: &str = "PENGUDROID_CAMERA2_VIDEO";

pub(super) struct Grant {
    fd: OwnedFd,
    photo: bool,
    video: bool,
}

static ART_GRANT: Mutex<Option<Grant>> = Mutex::new(None);

/// Called at entry to launch/art-test, before they can start other threads.
pub(super) fn take_inherited_grant() -> Option<Grant> {
    let value = std::env::var_os(PREVIEW_FD);
    let photo = std::env::var(PHOTO).as_deref() == Ok("1");
    let video =
        photo && cfg!(any(target_arch = "aarch64", target_arch = "arm"))
            && std::env::var(VIDEO).as_deref() == Ok("1");
    // SAFETY: the command handlers call this before creating any threads.
    unsafe {
        for key in [PREVIEW_FD, PHOTO, VIDEO] {
            if std::env::var_os(key).is_some() {
                std::env::remove_var(key);
            }
        }
    }
    let value = value?.into_string().ok()?;
    if std::env::var("PENGUDROID_QT_HOST").as_deref() != Ok("1")
        || std::env::var_os("PENGUDROID_CAMERA2_DISCOVERY_MODES").is_none()
    {
        return None;
    }
    let raw = value.parse::<i32>().ok().filter(|fd| *fd >= 3)?;
    is_preview_transport(raw).then(|| {
        // SAFETY: verified live, inherited socket with CLOEXEC set; this
        // process owns the handle and has not passed it elsewhere.
        Grant {
            fd: unsafe { OwnedFd::from_raw_fd(raw) },
            photo,
            video,
        }
    })
}

fn is_preview_transport(fd: i32) -> bool {
    unsafe {
        // Trust only an unnamed Unix stream on both ends; a numeric env var
        // alone cannot create a grant or substitute a listening/path socket.
        let mut ty = 0i32;
        let mut len = std::mem::size_of_val(&ty) as libc::socklen_t;
        if libc::fcntl(fd, libc::F_GETFD) != 0
            || libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&raw mut ty).cast(),
                &mut len,
            ) != 0
            || ty != libc::SOCK_STREAM
        {
            return false;
        }
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        let size = std::mem::size_of_val(&addr) as libc::socklen_t;
        let unnamed = std::mem::offset_of!(libc::sockaddr_un, sun_path) as libc::socklen_t;
        len = size;
        if libc::getsockname(fd, (&raw mut addr).cast(), &mut len) != 0
            || addr.sun_family != libc::AF_UNIX as libc::sa_family_t
            || len != unnamed
        {
            return false;
        }
        len = size;
        libc::getpeername(fd, (&raw mut addr).cast(), &mut len) == 0
            && addr.sun_family == libc::AF_UNIX as libc::sa_family_t
            && len == unnamed
            && libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == 0
    }
}

pub(super) fn forward_grant(cmd: &mut std::process::Command, grant: Option<&Grant>) {
    cmd.env_remove(PREVIEW_FD).env_remove(PHOTO).env_remove(VIDEO);
    if let Some(grant) = grant {
        let raw = grant.fd.as_raw_fd();
        cmd.env(PREVIEW_FD, raw.to_string());
        if grant.photo {
            cmd.env(PHOTO, "1");
        }
        if grant.video {
            cmd.env(VIDEO, "1");
        }
        // SAFETY: just fcntl in the child. Caller owns fd until cmd.spawn().
        unsafe {
            cmd.pre_exec(move || {
                if libc::fcntl(raw, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

pub(super) fn init_art_grant() {
    let grant = take_inherited_grant();
    if grant.is_some() {
        // android.system.Os.write can race host shutdown. Let it return EPIPE
        // rather than killing ART when the user revokes the grant.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    }
    *ART_GRANT.lock().unwrap() = grant;
}

const DEX: &[u8] = include_bytes!("../../../runtime/camera/classes.dex");

#[derive(Clone, Copy, Default)]
pub(super) struct Installed {
    pub discovery: bool,
    pub video: bool,
}

pub(super) fn install(env: &JniEnv) -> Installed {
    if std::env::var("PENGUDROID_QT_HOST").as_deref() != Ok("1") {
        return Installed::default();
    }
    let Ok(modes) = std::env::var("PENGUDROID_CAMERA2_DISCOVERY_MODES") else {
        return Installed::default();
    };
    if modes.is_empty() || modes.len() > 80 {
        return Installed::default();
    }
    let grant = ART_GRANT.lock().unwrap().take();
    let fd = grant.as_ref().map_or(-1, |grant| grant.fd.as_raw_fd());
    let photo = grant.as_ref().is_some_and(|grant| grant.photo);
    let requested_video = grant.as_ref().is_some_and(|grant| grant.video)
        && recording_available();
    let Some(preview) = publish(env, &modes, fd, photo, requested_video) else {
        env.describe_exception();
        env.exception_clear();
        eprintln!(
            "camera2-discovery: framework setup failed; leaving the normal camera path untouched"
        );
        return Installed::default();
    };
    let video = preview && requested_video && install_recording_profiles(&modes).is_some();
    if video {
        println!("camera2-video: installed media.camera with host video grant");
    } else if preview && photo {
        println!("camera2-photo: installed media.camera with host photo grant");
    } else if preview {
        println!("camera2-preview: installed media.camera with host preview grant");
    } else {
        println!("camera2-discovery: installed read-only media.camera");
    }
    Installed {
        discovery: true,
        video,
    }
}

fn recording_available() -> bool {
    if !cfg!(target_arch = "arm") {
        return cfg!(target_arch = "aarch64");
    }
    // Only the ART process has the final profile and a loaded guest shim.
    crate::apphost::shim_symbol("__pengudroid_codec2_recording_available")
        .is_some_and(|symbol| unsafe {
            std::mem::transmute::<_, unsafe extern "C" fn() -> bool>(symbol)()
        })
}

fn recording_profiles(modes: &str) -> Option<String> {
    let mut xml = String::from("<?xml version=\"1.0\"?><MediaSettings>\n");
    let mut ids = [false; 2];
    for mode in modes.split(';') {
        let fields = mode
            .split(',')
            .map(str::parse::<u16>)
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        let [id, width, height, fps, orientation] = fields[..] else {
            return None;
        };
        let seen = ids.get_mut(id as usize)?;
        if *seen
            || !(2..=1280).contains(&width)
            || !(2..=960).contains(&height)
            || width % 2 != 0
            || height % 2 != 0
            || !(1..=60).contains(&fps)
            || orientation > 270
            || orientation % 90 != 0
        {
            return None;
        }
        *seen = true;
        let quality = match width.min(height) {
            720.. => "720p",
            480.. => "480p",
            240.. => "qvga",
            _ => "qcif",
        };
        writeln!(xml, "<CamcorderProfiles cameraId=\"{id}\">").ok()?;
        for quality in ["low", "high", quality] {
            writeln!(xml, r#"<EncoderProfile quality="{quality}" fileFormat="mp4" duration="60">
<Video codec="h264" bitRate="1500000" width="{width}" height="{height}" frameRate="{fps}"/>
<Audio codec="aac" bitRate="96000" sampleRate="48000" channels="1"/>
</EncoderProfile>"#).ok()?;
        }
        xml.push_str("</CamcorderProfiles>\n");
    }
    xml.push_str("<EncoderOutputFileFormat name=\"mp4\"/></MediaSettings>\n");
    Some(xml)
}

fn install_recording_profiles(modes: &str) -> Option<()> {
    let symbol = crate::apphost::shim_symbol("__pengudroid_codec2_enable_recording")?;
    let enable: unsafe extern "C" fn(i32) = unsafe { std::mem::transmute(symbol) };
    let xml = recording_profiles(modes)?;
    let fd = unsafe {
        libc::memfd_create(
            c"pd-camera-profiles".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if fd < 0 {
        return None;
    }
    let mut profiles = unsafe { File::from_raw_fd(fd) };
    profiles.write_all(xml.as_bytes()).ok()?;
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } != 0 {
        return None;
    }
    // MediaProfiles reads the property lazily, potentially long after bind.
    static PROFILES: OnceLock<File> = OnceLock::new();
    PROFILES.set(profiles).ok()?;
    unsafe { enable(fd) };
    Some(())
}

fn publish(env: &JniEnv, modes: &str, fd: i32, photo: bool, video: bool) -> Option<bool> {
    let _frame = env.local_frame(32)?;
    let manager = env.find_class("android/os/ServiceManager")?;
    let cache_id = env.static_field_id(manager, "sCache", "Ljava/util/Map;")?;
    let cache = non_null(env.static_object_field(manager, cache_id))?;
    let map = env.find_class("java/util/Map")?;
    let put = env.method_id(
        map,
        "put",
        "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
    )?;
    let get = env.method_id(map, "get", "(Ljava/lang/Object;)Ljava/lang/Object;")?;
    let name = non_null(env.new_string("media.camera"))?;
    if !env
        .call_object(cache, get, &[JValue { l: name }])?
        .is_null()
    {
        return None; // Never replace a service already installed by the runtime.
    }

    let class_loader = env.find_class("java/lang/ClassLoader")?;
    let system = env.static_method_id(
        class_loader,
        "getSystemClassLoader",
        "()Ljava/lang/ClassLoader;",
    )?;
    let parent = non_null(env.call_static_object(class_loader, system, &[])?)?;
    let buffer_class = env.find_class("java/nio/ByteBuffer")?;
    let wrap = env.static_method_id(buffer_class, "wrap", "([B)Ljava/nio/ByteBuffer;")?;
    let dex = non_null(env.new_byte_array(DEX.len() as i32)?)?;
    env.set_byte_array_region(dex, 0, DEX);
    let buffer = non_null(env.call_static_object(buffer_class, wrap, &[JValue { l: dex }])?)?;
    let dex_loader = env.find_class("dalvik/system/InMemoryDexClassLoader")?;
    let ctor = env.method_id(
        dex_loader,
        "<init>",
        "(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V",
    )?;
    let loader = non_null(env.new_object(
        dex_loader,
        ctor,
        &[JValue { l: buffer }, JValue { l: parent }],
    )?)?;
    let load = env.method_id(
        class_loader,
        "loadClass",
        "(Ljava/lang/String;)Ljava/lang/Class;",
    )?;
    let class = non_null(env.call_object(
        loader,
        load,
        &[JValue {
            l: non_null(env.new_string("org.pengudroid.runtime.CameraDiscovery"))?,
        }],
    )?)?;
    let create = env.static_method_id(
        class,
        "create",
        "(Ljava/lang/String;IZZ)Landroid/os/IBinder;",
    )?;
    let modes = non_null(env.new_string(modes))?;
    let mut preview = fd >= 0;
    if preview {
        let registered = (|| {
            let name = non_null(env.new_string("org.pengudroid.runtime.PreviewOutput"))?;
            let class = non_null(env.call_object(loader, load, &[JValue { l: name }])?)?;
            crate::camera_pixels::register(env, class).then_some(())
        })();
        if registered.is_none() {
            env.describe_exception();
            env.exception_clear();
            eprintln!("camera2-preview: could not register preview buffer converter");
            preview = false;
        }
    }
    let fd = if preview { fd } else { -1 };
    let attempt = env.call_static_object(
        class,
        create,
        &[
            JValue { l: modes },
            JValue { i: fd },
            JValue { z: u8::from(photo) },
            JValue { z: u8::from(video) },
        ],
    );
    let binder = match attempt.and_then(non_null) {
        Some(binder) => binder,
        None if preview => {
            env.describe_exception();
            env.exception_clear();
            eprintln!("camera2-preview: ABI or transport unavailable; discovery only");
            preview = false;
            non_null(env.call_static_object(
                class,
                create,
                &[
                    JValue { l: modes },
                    JValue { i: -1 },
                    JValue { z: 0 },
                    JValue { z: 0 },
                ],
            )?)?
        }
        None => return None,
    };
    env.call_object(cache, put, &[JValue { l: name }, JValue { l: binder }])?;
    Some(preview)
}

fn non_null(value: JObject) -> Option<JObject> {
    (!value.is_null()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::{UnixDatagram, UnixStream};

    #[test]
    fn recording_profiles_use_only_the_granted_camera_modes() {
        let xml = recording_profiles("0,640,480,30,90;1,320,240,15,270").unwrap();
        assert_eq!(xml.matches("<CamcorderProfiles ").count(), 2);
        assert_eq!(xml.matches(r#"width="640" height="480" frameRate="30""#).count(), 3);
        assert_eq!(xml.matches(r#"width="320" height="240" frameRate="15""#).count(), 3);
        assert!(recording_profiles("0,640,480,30,90;0,320,240,15,270").is_none());
        assert!(recording_profiles("1,640,480,0,90").is_none());
        assert!(recording_profiles("2,640,480,30,90").is_none());
    }

    #[test]
    fn grant_requires_inherited_anonymous_stream() {
        let (stream, _peer) = UnixStream::pair().unwrap();
        let (datagram, _other) = UnixDatagram::pair().unwrap();
        let raw = stream.as_raw_fd();
        assert!(!is_preview_transport(raw)); // still CLOEXEC, not an inherited grant
        assert_eq!(unsafe { libc::fcntl(raw, libc::F_SETFD, 0) }, 0);
        assert!(is_preview_transport(raw));
        assert_eq!(unsafe { libc::fcntl(raw, libc::F_GETFD) }, libc::FD_CLOEXEC);
        assert_eq!(
            unsafe { libc::fcntl(datagram.as_raw_fd(), libc::F_SETFD, 0) },
            0
        );
        assert!(!is_preview_transport(datagram.as_raw_fd()));
        assert!(!is_preview_transport(-1));
    }

    #[test]
    fn grant_survives_only_the_selected_exec() {
        let (stream, _peer) = UnixStream::pair().unwrap();
        let grant = Grant {
            fd: OwnedFd::from(stream),
            photo: true,
            video: true,
        };
        let path = format!("/proc/self/fd/{}", grant.fd.as_raw_fd());
        let mut unrelated = std::process::Command::new("/bin/sh");
        assert!(
            unrelated
                .args(["-c", "test ! -S \"$1\"", "sh", &path])
                .status()
                .unwrap()
                .success()
        );
        let mut art = std::process::Command::new("/bin/sh");
        art.args([
            "-c",
            "test -S \"$1\" && test -n \"$PENGUDROID_CAMERA2_PREVIEW_FD\" && test \"$PENGUDROID_CAMERA2_PHOTO\" = 1 && test \"$PENGUDROID_CAMERA2_VIDEO\" = 1",
            "sh",
            &path,
        ]);
        forward_grant(&mut art, Some(&grant));
        assert!(art.status().unwrap().success());
        assert_eq!(
            unsafe { libc::fcntl(grant.fd.as_raw_fd(), libc::F_GETFD) },
            libc::FD_CLOEXEC
        );
    }
}
