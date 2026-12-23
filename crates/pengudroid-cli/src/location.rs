//! Aurora GeoClue -> hosted Android LocationManager. GeoClue is accessed on
//! the app's own (Sailjail-filtered) D-Bus connection, not via a privileged broker.

use std::ffi::c_void;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use std::time::{Duration, Instant};

use zbus::blocking::Connection;
use zbus::zvariant::OwnedObjectPath;

use crate::jni::{JNativeMethod, JObject, JValue, JniEnv};

const DEX: &[u8] = include_bytes!("../../../runtime/location/classes.dex");
const BRIDGE: &str = "org.pengudroid.runtime.LocationBridge";
const MASTER: &str = "org.freedesktop.Geoclue.Master";
const MASTER_PATH: &str = "/org/freedesktop/Geoclue/Master";
const GEOCLUE: &str = "org.freedesktop.Geoclue";
const CLIENT: &str = "org.freedesktop.Geoclue.MasterClient";
const POSITION: &str = "org.freedesktop.Geoclue.Position";
const VELOCITY: &str = "org.freedesktop.Geoclue.Velocity";
const ACCURACY_DETAILED: i32 = 6;
const RESOURCE_GPS: i32 = 1 << 2;
const METHOD_TIMEOUT: Duration = Duration::from_millis(800);
const RETRY_DELAY: Duration = Duration::from_secs(5);

type Position = (i32, i32, f64, f64, f64, (i32, f64, f64));
type Velocity = (i32, i32, f64, f64, f64);

#[derive(Debug)]
struct Fix {
    time_ms: i64,
    lat: f64,
    lon: f64,
    alt: f64,
    accuracy: f64,
    vertical: f64,
    speed: f64,
    bearing: f64,
}

impl Fix {
    fn from_position(
        (fields, time, lat, lon, alt, (_, accuracy, vertical)): Position,
    ) -> Option<Self> {
        // Latitude and longitude must both be marked valid (0° is allowed).
        // Android requires a horizontal accuracy; an absent/zero one cannot
        // be replaced with a fabricated precision.
        if fields & 3 != 3
            || time <= 0
            || !(-90. ..=90.).contains(&lat)
            || !(-180. ..=180.).contains(&lon)
            || !positive_accuracy(accuracy)
        {
            return None;
        }
        let has_alt = fields & 4 != 0 && alt.is_finite();
        Some(Self {
            time_ms: i64::from(time) * 1000,
            lat,
            lon,
            alt: if has_alt { alt } else { f64::NAN },
            accuracy,
            vertical: if has_alt && positive_accuracy(vertical) {
                vertical
            } else {
                f64::NAN
            },
            speed: f64::NAN,
            bearing: f64::NAN,
        })
    }

    fn with_velocity(&mut self, (fields, time, speed, bearing, _): Velocity) {
        // Do not mix velocity from a previous location with the current fix.
        if i64::from(time) * 1000 != self.time_ms {
            return;
        }
        if fields & 1 != 0 && (0. ..=1000.).contains(&speed) {
            self.speed = speed * (1852. / 3600.); // GeoClue knots -> Android m/s
        }
        if fields & 2 != 0 && (0. ..=360.).contains(&bearing) {
            self.bearing = bearing % 360.;
        }
    }
}

fn positive_accuracy(metres: f64) -> bool {
    (metres as f32).is_finite() && metres as f32 > 0.
}

struct GeoClue {
    bus: Connection,
    client: OwnedObjectPath,
    started: bool,
}

impl GeoClue {
    fn new() -> zbus::Result<Self> {
        let bus = crate::aurora_dbus::connect_system_bus(METHOD_TIMEOUT)?;
        Self::on_bus(bus)
    }

    fn on_bus(bus: Connection) -> zbus::Result<Self> {
        let client: OwnedObjectPath = bus
            .call_method(Some(MASTER), MASTER_PATH, Some(MASTER), "Create", &())?
            .body()
            .deserialize()?;
        // Match QtPositioning's GeoClue 1 client lifetime. Create alone
        // allocates an object but does not register its owner with the master.
        bus.call_method(Some(MASTER), &*client, Some(GEOCLUE), "AddReference", &())?;
        Ok(Self {
            bus,
            client,
            started: false,
        })
    }

    fn start(&mut self) -> zbus::Result<()> {
        self.bus.call_method(
            Some(MASTER),
            &*self.client,
            Some(CLIENT),
            "SetRequirements",
            &(ACCURACY_DETAILED, 1i32, true, RESOURCE_GPS),
        )?;
        self.bus.call_method(
            Some(MASTER),
            &*self.client,
            Some(CLIENT),
            "PositionStart",
            &(),
        )?;
        self.started = true;
        Ok(())
    }

    fn position(&self) -> zbus::Result<Option<Fix>> {
        let pos = self
            .bus
            .call_method(
                Some(MASTER),
                &*self.client,
                Some(POSITION),
                "GetPosition",
                &(),
            )?
            .body()
            .deserialize()?;
        let Some(mut fix) = Fix::from_position(pos) else {
            return Ok(None);
        };
        // GeoClue 1 exposes velocity on the selected provider, not the master
        // position client. The Sailjail Location profile already allows this.
        if let Some(velocity) = self.velocity() {
            fix.with_velocity(velocity);
        }
        Ok(Some(fix))
    }

    fn velocity(&self) -> Option<Velocity> {
        let (_, _, service, path): (String, String, String, String) = self
            .bus
            .call_method(
                Some(MASTER),
                &*self.client,
                Some(CLIENT),
                "GetPositionProvider",
                &(),
            )
            .ok()?
            .body()
            .deserialize()
            .ok()?;
        if !service.starts_with("org.freedesktop.Geoclue.Providers.") {
            return None;
        }
        self.bus
            .call_method(
                Some(service.as_str()),
                path.as_str(),
                Some(VELOCITY),
                "GetVelocity",
                &(),
            )
            .ok()?
            .body()
            .deserialize()
            .ok()
    }

    fn close(self) {
        // Release the exact object on the owning connection, including for
        // the permission probe and a partially started request.
        let _ = self.bus.call_method(
            Some(MASTER),
            &*self.client,
            Some(GEOCLUE),
            "RemoveReference",
            &(),
        );
        let _ = self.bus.close();
    }
}

static AUTHORIZED: AtomicBool = AtomicBool::new(false);
static HOST_ACTIVE: AtomicBool = AtomicBool::new(false);
static SOURCE: Mutex<(Option<GeoClue>, Option<Instant>)> = Mutex::new((None, None));

pub(super) fn set_host_active(active: bool) {
    HOST_ACTIVE.store(active, Ordering::Release);
}

extern "C" fn host_active(_: *mut c_void, _: JObject) -> u8 {
    HOST_ACTIVE.load(Ordering::Acquire).into()
}

/// Register IPermissionManager for every hosted app, including those that
/// only check permissions of other packages. Only start the location bridge
/// for Qt hosts with a location declaration.
pub(super) fn install_permissions(env: &JniEnv, spec: &super::AppSpec<'_>) -> Option<()> {
    let _frame = env.local_frame(24)?;
    let publish_permissions = permission_setter(env)?;
    publish_permissions(false, false);
    if std::env::var_os("PENGUDROID_QT_HOST").is_none()
        || !(spec.declares_precise_location || spec.declares_coarse_location)
    {
        return Some(());
    }
    let class = env.load_embedded_class(DEX, BRIDGE)?;
    if !env.register_natives(
        class,
        &[
            JNativeMethod::new(c"hostActive", c"()Z", host_active as *mut _),
            JNativeMethod::new(
                c"readFix",
                c"()Landroid/location/Location;",
                read_fix as *mut _,
            ),
            JNativeMethod::new(c"stopSource", c"()V", stop_source as *mut _),
        ],
    ) {
        return None;
    }
    let allowed = spec.declares_precise_location
        && std::env::var_os("PENGUDROID_LOCATION").is_some_and(|value| value == "1");
    // Check access without starting GPS. Sailjail removes Create from the
    // allowed methods if the user did not grant Location for this launch.
    let authorized = allowed
        && match GeoClue::new() {
            Ok(probe) => {
                probe.close();
                true
            }
            Err(error) => {
                eprintln!("apphost: Aurora GeoClue access unavailable: {error}");
                false
            }
        };
    let install = env.static_method_id(class, "install", "(Ljava/lang/String;Z)V")?;
    env.call_static_void(
        class,
        install,
        &[
            JValue {
                l: env.new_string(spec.package),
            },
            JValue {
                z: authorized.into(),
            },
        ],
    )
    .then(|| {
        AUTHORIZED.store(authorized, Ordering::Release);
        publish_permissions(authorized, authorized && spec.declares_coarse_location);
        println!("apphost: Aurora LocationManager installed (GeoClue access: {authorized})");
    })
}

fn permission_setter(env: &JniEnv) -> Option<impl Fn(bool, bool)> {
    let activity = env.find_class("android/app/IActivityManager$Stub")?;
    let permissions = env.find_class("android/permission/IPermissionManager$Stub")?;
    let code = |class, name| {
        u32::try_from(env.static_int_field(class, env.static_field_id(class, name, "I")?)).ok()
    };
    let legacy = code(activity, "TRANSACTION_checkPermission")?;
    let device = code(activity, "TRANSACTION_checkPermissionForDevice")?;
    let package = code(permissions, "TRANSACTION_checkPermission")?;
    let uid = code(permissions, "TRANSACTION_checkUidPermission")?;
    let install: unsafe extern "C" fn(u32, u32, u32, u32, bool, bool) = unsafe {
        std::mem::transmute(super::shim_symbol(
            "__pengudroid_binder_set_location_permissions",
        )?)
    };
    Some(move |fine, coarse| unsafe { install(legacy, device, package, uid, fine, coarse) })
}

extern "C" fn read_fix(raw_env: *mut c_void, class: JObject) -> JObject {
    let Some(fix) = next_fix() else {
        return std::ptr::null_mut();
    };
    let env = JniEnv(raw_env);
    let Some(make) =
        env.static_method_id(class, "makeFix", "(JDDDDDDD)Landroid/location/Location;")
    else {
        return std::ptr::null_mut();
    };
    env.call_static_object(
        class,
        make,
        &[
            JValue { j: fix.time_ms },
            JValue { d: fix.lat },
            JValue { d: fix.lon },
            JValue { d: fix.alt },
            JValue { d: fix.accuracy },
            JValue { d: fix.vertical },
            JValue { d: fix.speed },
            JValue { d: fix.bearing },
        ],
    )
    .unwrap_or(std::ptr::null_mut())
}

fn next_fix() -> Option<Fix> {
    let mut state = SOURCE.lock().unwrap_or_else(|e| e.into_inner());
    if !AUTHORIZED.load(Ordering::Acquire) || !HOST_ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    if state.0.is_none() {
        if state.1.is_some_and(|last| last.elapsed() < RETRY_DELAY) {
            return None;
        }
        state.1 = Some(Instant::now());
        state.0 = Some(GeoClue::new().ok()?);
    }
    let source = state.0.as_mut()?;
    if !source.started {
        if source.start().is_err() {
            state.0.take()?.close();
            return None;
        }
        println!("location: Aurora GPS updates requested ({})", source.client);
    }
    match source.position() {
        Ok(fix) => fix,
        // A provider can be temporarily unavailable while waiting for GPS.
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str().starts_with("org.freedesktop.Geoclue.") =>
        {
            None
        }
        Err(_) => {
            state.1 = Some(Instant::now());
            state.0.take()?.close();
            None
        }
    }
}

/// The main Looper will no longer process location callbacks. Prevent a
/// racing worker from acquiring another GeoClue client after the last release.
pub(super) fn shutdown() {
    AUTHORIZED.store(false, Ordering::Release);
    release_source();
}

extern "C" fn stop_source(_: *mut c_void, _: JObject) {
    release_source();
}

fn release_source() {
    let mut state = SOURCE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(source) = state.0.take() {
        source.close();
        println!("location: Aurora GPS updates released");
    }
    state.1 = None;
}

#[cfg(test)]
#[path = "location/tests.rs"]
mod tests;
