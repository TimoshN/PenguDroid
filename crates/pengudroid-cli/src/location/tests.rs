use super::*;

#[test]
fn requires_valid_coordinates_and_accuracy() {
    let good = (3, 10, 0., 180., 100., (6, 8., 10.));
    let fix = Fix::from_position(good).unwrap();
    assert_eq!(fix.time_ms, 10_000);
    assert_eq!(fix.lat, 0.);
    assert_eq!(fix.lon, 180.);
    assert_eq!(fix.accuracy, 8.);
    assert!(fix.alt.is_nan() && fix.vertical.is_nan());
    assert!(Fix::from_position((1, good.1, good.2, good.3, good.4, good.5)).is_none());
    assert!(Fix::from_position((3, good.1, f64::NAN, good.3, good.4, good.5)).is_none());
    assert!(Fix::from_position((3, good.1, good.2, 181., good.4, good.5)).is_none());
    assert!(Fix::from_position((3, good.1, good.2, good.3, good.4, (6, 0., 10.))).is_none());
}

#[test]
fn velocity_uses_the_matching_timestamp_and_knots() {
    let mut fix = Fix::from_position((7, 11, 0., 0., 42., (6, 8., 10.))).unwrap();
    assert_eq!(fix.alt, 42.);
    assert_eq!(fix.vertical, 10.);
    fix.with_velocity((3, 10, 18., 90., 0.));
    assert!(fix.speed.is_nan() && fix.bearing.is_nan());
    fix.with_velocity((3, 11, 18., 90., 0.));
    assert!((fix.speed - 9.26).abs() < 0.0001);
    assert_eq!(fix.bearing, 90.);
}

#[test]
fn reads_geoclue_client_positions_over_a_private_dbus() {
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
        sync::Arc,
    };
    use zbus::blocking::connection::Builder;
    struct Bus(Child);
    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    const TEST_CLIENT: &str = "/org/freedesktop/Geoclue/Master/client0";
    const TEST_PROVIDER: &str = "org.freedesktop.Geoclue.Providers.Test";
    const TEST_PROVIDER_PATH: &str = "/org/freedesktop/Geoclue/Providers/Test";
    struct Master;
    #[zbus::interface(name = "org.freedesktop.Geoclue.Master")]
    impl Master {
        fn create(&self) -> OwnedObjectPath {
            TEST_CLIENT.try_into().unwrap()
        }
    }
    #[derive(Default)]
    struct State {
        referenced: AtomicBool,
        requirements: Mutex<Option<(i32, i32, bool, i32)>>,
        started: AtomicBool,
    }
    struct Reference(Arc<State>);
    #[zbus::interface(name = "org.freedesktop.Geoclue")]
    impl Reference {
        fn add_reference(&self) {
            assert!(!self.0.referenced.swap(true, Ordering::AcqRel));
        }
        fn remove_reference(&self) {
            assert!(self.0.referenced.swap(false, Ordering::AcqRel));
            self.0.started.store(false, Ordering::Release);
        }
    }
    struct Client(Arc<State>);
    #[zbus::interface(name = "org.freedesktop.Geoclue.MasterClient")]
    impl Client {
        fn set_requirements(&self, accuracy: i32, period: i32, updates: bool, resources: i32) {
            assert!(self.0.referenced.load(Ordering::Acquire));
            *self.0.requirements.lock().unwrap() = Some((accuracy, period, updates, resources));
        }
        fn position_start(&self) {
            self.0.started.store(true, Ordering::Release);
        }
        #[zbus(out_args("name", "description", "service", "path"))]
        fn get_position_provider(&self) -> (&str, &str, &str, &str) {
            (
                "Test",
                "Private test bus",
                TEST_PROVIDER,
                TEST_PROVIDER_PATH,
            )
        }
    }
    struct TestPosition(Arc<State>);
    #[zbus::interface(name = "org.freedesktop.Geoclue.Position")]
    impl TestPosition {
        #[zbus(out_args("fields", "timestamp", "latitude", "longitude", "altitude", "accuracy"))]
        fn get_position(&self) -> Position {
            if self.0.started.load(Ordering::Acquire) {
                (7, 10, 51.5, -0.1, 25., (6, 12., 17.))
            } else {
                (0, 0, f64::NAN, f64::NAN, f64::NAN, (0, 0., 0.))
            }
        }
    }
    struct TestVelocity;
    #[zbus::interface(name = "org.freedesktop.Geoclue.Velocity")]
    impl TestVelocity {
        #[zbus(out_args("fields", "timestamp", "speed", "bearing", "climb"))]
        fn get_velocity(&self) -> Velocity {
            (3, 10, 18., 90., 0.)
        }
    }
    let mut daemon = match Command::new("dbus-daemon")
        .args([
            "--session",
            "--nofork",
            "--nopidfile",
            "--print-address=1",
            "--address=unix:dir=/tmp",
        ])
        .stdout(Stdio::piped())
        .spawn()
    {
        Ok(child) => Bus(child),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipping GeoClue D-Bus roundtrip: dbus-daemon not installed");
            return;
        }
        Err(error) => panic!("start private D-Bus: {error}"),
    };
    let mut address = String::new();
    BufReader::new(daemon.0.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    let bus = || {
        Builder::address(address.trim())
            .unwrap()
            .method_timeout(Duration::from_secs(3))
    };
    let state = Arc::new(State::default());
    let _master = bus()
        .name(MASTER)
        .unwrap()
        .name(TEST_PROVIDER)
        .unwrap()
        .serve_at(MASTER_PATH, Master)
        .unwrap()
        .serve_at(TEST_CLIENT, Reference(state.clone()))
        .unwrap()
        .serve_at(TEST_CLIENT, Client(state.clone()))
        .unwrap()
        .serve_at(TEST_CLIENT, TestPosition(state.clone()))
        .unwrap()
        .serve_at(TEST_PROVIDER_PATH, TestVelocity)
        .unwrap()
        .build()
        .unwrap();
    let connect = || {
        crate::aurora_dbus::connect(address.trim().parse().unwrap(), Duration::from_secs(3))
            .unwrap()
    };
    let probe = GeoClue::on_bus(connect()).unwrap();
    assert!(state.referenced.load(Ordering::Acquire));
    probe.close();
    assert!(!state.referenced.load(Ordering::Acquire));
    assert!(state.requirements.lock().unwrap().is_none());
    let mut source = GeoClue::on_bus(connect()).unwrap();
    assert!(!state.started.load(Ordering::Acquire));
    assert!(source.position().unwrap().is_none());
    source.start().unwrap();
    assert_eq!(*state.requirements.lock().unwrap(), Some((6, 1, true, 4)));
    let fix = source.position().unwrap().unwrap();
    assert_eq!(
        (fix.lat, fix.lon, fix.alt, fix.accuracy, fix.vertical),
        (51.5, -0.1, 25., 12., 17.)
    );
    assert!((fix.speed - 9.26).abs() < 0.0001);
    assert_eq!(fix.bearing, 90.);
    // Finishing the last activity can end the Looper before Java stops
    // requesting updates. Release the live client even in that case.
    *SOURCE.lock().unwrap() = (Some(source), Some(Instant::now()));
    shutdown();
    assert!(!state.referenced.load(Ordering::Acquire));
    assert!(!state.started.load(Ordering::Acquire));
    let source = SOURCE.lock().unwrap();
    assert!(source.0.is_none() && source.1.is_none());
}
