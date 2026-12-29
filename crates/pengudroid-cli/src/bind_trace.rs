//! Non-invasive `ActivityThread.handleBindApplication` phase sampling.
//!
//! The framework performs application creation, provider installation and
//! `Application.onCreate` inside one Java method. Replacing that method with a
//! host-side sequence would change semantics, so a short-lived observer samples
//! the main stack and the presence of the framework's provider request.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::jni::{JFieldId, JObject, JniEnv};

fn sample_interval(value: Option<&str>) -> Duration {
    let ms = value
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|ms| (2..=100).contains(ms))
        .unwrap_or(20);
    Duration::from_millis(ms)
}

/// Read only reference presence. Do not iterate or invoke methods on a
/// mutable List from the observer. All handles are local to the worker.
struct ProviderProbe {
    thread: JObject,
    bound: JFieldId,
    providers: JFieldId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    Unbound,
    Present,
    Null,
}

impl ProviderProbe {
    fn new(env: &JniEnv) -> Option<Self> {
        let class = env.find_class("android/app/ActivityThread")?;
        let data = env.find_class("android/app/ActivityThread$AppBindData")?;
        Some(Self {
            thread: crate::apphost::current_activity_thread(env)?,
            bound: env.field_id(
                class,
                "mBoundApplication",
                "Landroid/app/ActivityThread$AppBindData;",
            )?,
            providers: env.field_id(data, "providers", "Ljava/util/List;")?,
        })
    }

    fn request(&self, env: &JniEnv) -> Request {
        let data = env.object_field(self.thread, self.bound);
        if data.is_null() {
            Request::Unbound
        } else if env.object_field(data, self.providers).is_null() {
            Request::Null
        } else {
            Request::Present
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Framework,
    CreateApplication,
    AttachApplication,
    InstallProviders,
    ApplicationOnCreate,
    Finish,
}

impl Phase {
    fn label(self) -> &'static str {
        match self {
            Phase::Framework => "framework setup before Application",
            Phase::CreateApplication => "LoadedApk.makeApplicationInner",
            Phase::AttachApplication => "Application.attach",
            Phase::InstallProviders => "ActivityThread.installContentProviders",
            Phase::ApplicationOnCreate => "Application.onCreate",
            Phase::Finish => "post-onCreate / finishAttachApplication",
        }
    }
}

#[derive(Clone)]
struct Observation {
    at: Instant,
    phase: Phase,
    provider: Option<String>,
    request: Option<(Request, Request)>,
}

struct Shared {
    observations: Mutex<Vec<Observation>>,
    samples: AtomicUsize,
    interval: Duration,
}

pub struct BindTrace {
    started: Instant,
    stop: Arc<AtomicBool>,
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn enabled() -> bool {
    std::env::var_os("PENGUDROID_TRACE_BIND").is_some_and(|value| value != "0")
}

/// Sampling can miss an entire provider installation. Observe the actual
/// framework collections on the main thread at the two dispatch boundaries.
/// Never enumerate providers, invoke an app-supplied List implementation or
/// change AppBindData. The local map can already contain hosted providers.
pub(crate) fn report_providers(
    env: &JniEnv,
    thread: JObject,
    data: JObject,
    original: JObject,
    when: &str,
) {
    if !enabled() {
        return;
    }
    let snapshot = || -> Option<()> {
        let _frame = env.local_frame(16)?;
        let bind = env.find_class("android/app/ActivityThread$AppBindData")?;
        let providers =
            env.object_field(data, env.field_id(bind, "providers", "Ljava/util/List;")?);
        let restricted = env.boolean_field(data, env.field_id(bind, "restrictedBackupMode", "Z")?);
        let list = env.find_class("java/util/ArrayList")?;
        let size = env.method_id(list, "size", "()I")?;
        let count = env.call_int(original, size, &[])?;
        let request = if providers.is_null() {
            "null".to_owned()
        } else if env.is_same_object(providers, original) {
            format!("original({count})")
        } else if env.is_same_object(env.object_class(providers)?, list) {
            format!("replacement({})", env.call_int(providers, size, &[])?)
        } else {
            "other-list".to_owned()
        };
        let activity_thread = env.find_class("android/app/ActivityThread")?;
        let map = env.find_class("android/util/ArrayMap")?;
        let map_size = env.method_id(map, "size", "()I")?;
        let field = |name| env.field_id(activity_thread, name, "Landroid/util/ArrayMap;");
        let lock = env.object_field(thread, field("mProviderMap")?);
        let local = env.object_field(thread, field("mLocalProvidersByName")?);
        if local.is_null() {
            return None;
        }
        let installed = {
            let _guard = env.monitor(lock)?;
            env.call_int(local, map_size, &[])?
        };
        println!(
            "bind-trace: providers {when} request={request} original_count={count} restricted_backup={restricted} local_by_name={installed}"
        );
        Some(())
    };
    if snapshot().is_none() {
        eprintln!("bind-trace: provider counts unavailable {when}");
    }
}

impl BindTrace {
    pub fn start(
        env: &JniEnv,
        started: Instant,
        providers: &[crate::apk::Component],
    ) -> Option<Self> {
        // Sampling Java stacks can itself perturb the main-thread timing.
        // The inexpensive phase timers remain enabled in ordinary launches.
        if !enabled() {
            return None;
        }
        let vm = env.get_java_vm()? as usize;
        let provider_names: Vec<String> = providers.iter().map(|p| p.name.clone()).collect();
        let shared = Arc::new(Shared {
            observations: Mutex::new(vec![Observation {
                at: started,
                phase: Phase::Framework,
                provider: None,
                request: None,
            }]),
            samples: AtomicUsize::new(0),
            interval: sample_interval(std::env::var("PENGUDROID_TRACE_BIND_MS").ok().as_deref()),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let thread_shared = Arc::clone(&shared);
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("pengudroid-bind-trace".to_string())
            .spawn(move || {
                // Detach this short-lived worker before terminating the thread.
                crate::apphost::with_attached_worker(vm, |env| {
                    observe(env, &provider_names, &thread_shared, &thread_stop);
                    Some(())
                });
            })
            .ok()?;
        Some(Self {
            started,
            stop,
            shared,
            thread: Some(thread),
        })
    }

    pub fn finish(mut self) {
        let ended = Instant::now();
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let observations = self
            .shared
            .observations
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let samples = self.shared.samples.load(Ordering::Relaxed);
        print_report(
            self.started,
            ended,
            &observations,
            samples,
            self.shared.interval,
        );
    }
}

fn observe(env: &JniEnv, providers: &[String], shared: &Shared, stop: &AtomicBool) {
    let Some(thread) = main_thread(env) else {
        return;
    };
    let Some(thread_class) = env.find_class("java/lang/Thread") else {
        env.delete_global_ref(thread);
        return;
    };
    let Some(get_stack) = env.method_id(
        thread_class,
        "getStackTrace",
        "()[Ljava/lang/StackTraceElement;",
    ) else {
        env.delete_global_ref(thread);
        return;
    };
    let Some(element_class) = env.find_class("java/lang/StackTraceElement") else {
        env.delete_global_ref(thread);
        return;
    };
    let Some(to_string) = env.method_id(element_class, "toString", "()Ljava/lang/String;") else {
        env.delete_global_ref(thread);
        return;
    };

    let probe = ProviderProbe::new(env);
    let mut current = (Phase::Framework, None::<String>, None);
    while !stop.load(Ordering::Acquire) {
        let at = Instant::now();
        if let Some((stack, request)) =
            stack_sample(env, thread, get_stack, to_string, probe.as_ref())
        {
            shared.samples.fetch_add(1, Ordering::Relaxed);
            let (mut phase, provider) = classify(&stack, providers);
            if phase == Phase::Framework
                && matches!(current.0, Phase::ApplicationOnCreate | Phase::Finish)
            {
                phase = Phase::Finish;
            }
            if (phase, provider.clone(), request) != current {
                shared
                    .observations
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(Observation {
                        at,
                        phase,
                        provider: provider.clone(),
                        request,
                    });
                current = (phase, provider, request);
            }
        }
        std::thread::sleep(shared.interval);
    }
    env.delete_global_ref(thread);
}

fn main_thread(env: &JniEnv) -> Option<JObject> {
    let looper_class = env.find_class("android/os/Looper")?;
    let get_main = env.static_method_id(looper_class, "getMainLooper", "()Landroid/os/Looper;")?;
    let looper = env.call_static_object(looper_class, get_main, &[])?;
    if looper.is_null() {
        return None;
    }
    let get_thread = env.method_id(looper_class, "getThread", "()Ljava/lang/Thread;")?;
    let thread = env.call_object(looper, get_thread, &[])?;
    if thread.is_null() {
        return None;
    }
    env.new_global_ref(thread)
}

type StackSample = (Vec<String>, Option<(Request, Request)>);

fn stack_sample(
    env: &JniEnv,
    thread: JObject,
    get_stack: crate::jni::JMethodId,
    to_string: crate::jni::JMethodId,
    probe: Option<&ProviderProbe>,
) -> Option<StackSample> {
    let _frame = env.local_frame(208)?;
    // These are observations around getStackTrace, not a simultaneous
    // snapshot. Report both so a transition is not attributed to one frame.
    let before = probe.map(|probe| probe.request(env));
    let frames = env.call_object(thread, get_stack, &[])?;
    let after = probe.map(|probe| probe.request(env));
    let mut result = Vec::new();
    for index in 0..env.array_length(frames).min(96) {
        let frame = env.array_get(frames, index);
        if frame.is_null() {
            continue;
        }
        if let Some(line) = env
            .call_object(frame, to_string, &[])
            .and_then(|line| env.get_string(line))
        {
            result.push(line);
        }
    }
    Some((result, before.zip(after)))
}

fn classify(stack: &[String], providers: &[String]) -> (Phase, Option<String>) {
    // Application code can itself install a provider. The outer
    // callApplicationOnCreate frame keeps that work attributed to onCreate.
    if stack
        .iter()
        .any(|frame| frame.starts_with("android.app.Instrumentation.callApplicationOnCreate("))
    {
        return (Phase::ApplicationOnCreate, None);
    }
    if stack.iter().any(|frame| {
        frame.starts_with("android.app.ActivityThread.installContentProviders(")
            || frame.starts_with("android.app.ActivityThread.installProvider(")
    }) {
        let provider = providers.iter().find(|name| {
            stack.iter().any(|frame| {
                frame
                    .strip_prefix(name.as_str())
                    .is_some_and(|suffix| suffix.starts_with('.'))
            })
        });
        return (Phase::InstallProviders, provider.cloned());
    }
    if stack
        .iter()
        .any(|frame| frame.starts_with("android.app.Application.attach("))
    {
        return (Phase::AttachApplication, None);
    }
    if stack
        .iter()
        .any(|frame| frame.starts_with("android.app.LoadedApk.makeApplicationInner("))
    {
        return (Phase::CreateApplication, None);
    }
    (Phase::Framework, None)
}

fn print_report(
    started: Instant,
    ended: Instant,
    observations: &[Observation],
    samples: usize,
    interval: Duration,
) {
    let order = [
        Phase::Framework,
        Phase::CreateApplication,
        Phase::AttachApplication,
        Phase::InstallProviders,
        Phase::ApplicationOnCreate,
        Phase::Finish,
    ];
    let mut durations: BTreeMap<Phase, u128> =
        order.iter().copied().map(|phase| (phase, 0)).collect();
    let mut provider_durations = BTreeMap::<String, u128>::new();
    for (index, observation) in observations.iter().enumerate() {
        let from = observation.at.min(ended);
        let to = observations
            .get(index + 1)
            .map(|next| next.at.min(ended))
            .unwrap_or(ended);
        if to <= from {
            continue;
        }
        if let Some((before, after)) = observation.request {
            println!(
                "bind-trace: sample +{}ms phase={:?} providers={before:?}/{after:?}",
                from.saturating_duration_since(started).as_millis(),
                observation.phase
            );
        }
        let duration = (to - from).as_millis();
        *durations.entry(observation.phase).or_default() += duration;
        if observation.phase == Phase::InstallProviders {
            if let Some(provider) = &observation.provider {
                *provider_durations.entry(provider.clone()).or_default() += duration;
            }
        }
    }
    println!(
        "apphost: handleBindApplication breakdown ({} ms stack sampling, {samples} samples):",
        interval.as_millis()
    );
    for phase in order {
        println!(
            "  {:<48} {:>8} ms",
            phase.label(),
            durations.get(&phase).copied().unwrap_or(0)
        );
    }
    for (provider, duration) in provider_durations {
        println!("  provider {provider:<43} {duration:>8} ms");
    }
    println!(
        "  {:<48} {:>8} ms",
        "TOTAL",
        ended.saturating_duration_since(started).as_millis()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_sampling_interval_is_bounded() {
        for value in [None, Some("bad"), Some("0"), Some("1"), Some("101")] {
            assert_eq!(sample_interval(value), Duration::from_millis(20));
        }
        assert_eq!(sample_interval(Some("2")), Duration::from_millis(2));
    }

    #[test]
    fn attach_is_distinct_from_make_application() {
        let stack = [
            "android.app.Application.attach(Application.java:1)".to_owned(),
            "android.app.LoadedApk.makeApplicationInner(LoadedApk.java:2)".to_owned(),
        ];
        assert_eq!(classify(&stack, &[]), (Phase::AttachApplication, None));
    }

    #[test]
    fn stack_sampling_distinguishes_framework_application_and_providers() {
        let providers = vec!["example.StartupProvider".to_string()];
        assert_eq!(
            classify(
                &["android.app.LoadedApk.makeApplicationInner(LoadedApk.java:1)".into()],
                &providers
            ),
            (Phase::CreateApplication, None)
        );
        assert_eq!(
            classify(
                &[
                    "example.StartupProvider.onCreate(StartupProvider.java:2)".into(),
                    "android.content.ContentProvider.attachInfo(ContentProvider.java:3)".into(),
                    "android.app.ActivityThread.installProvider(ActivityThread.java:4)".into(),
                    "android.app.ActivityThread.installContentProviders(ActivityThread.java:5)"
                        .into(),
                ],
                &providers
            ),
            (Phase::InstallProviders, Some(providers[0].clone()))
        );
        assert_eq!(
            classify(
                &[
                    "example.App.onCreate(App.java:6)".into(),
                    "android.app.Instrumentation.callApplicationOnCreate(Instrumentation.java:7)"
                        .into(),
                    "android.app.ActivityThread.installContentProviders(ActivityThread.java:8)"
                        .into(),
                ],
                &providers
            ),
            (Phase::ApplicationOnCreate, None)
        );
    }
}
