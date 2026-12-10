//! Non-invasive `ActivityThread.handleBindApplication` phase sampling.
//!
//! The framework performs application creation, provider installation and
//! `Application.onCreate` inside one Java method. Replacing that method with a
//! host-side sequence would change semantics, so a short-lived observer samples
//! only the main thread's Java stack while the real call runs.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::jni::{JObject, JniEnv};

const SAMPLE_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Framework,
    CreateApplication,
    InstallProviders,
    ApplicationOnCreate,
    Finish,
}

impl Phase {
    fn label(self) -> &'static str {
        match self {
            Phase::Framework => "framework setup before Application",
            Phase::CreateApplication => "LoadedApk.makeApplicationInner",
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
}

struct Shared {
    observations: Mutex<Vec<Observation>>,
    samples: AtomicUsize,
}

pub struct BindTrace {
    started: Instant,
    stop: Arc<AtomicBool>,
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl BindTrace {
    pub fn start(
        env: &JniEnv,
        started: Instant,
        providers: &[crate::apk::Component],
    ) -> Option<Self> {
        // Normal standalone launches have a surface and therefore a visible
        // timing report. Keep ordinary probe commands lightweight unless the
        // diagnostic is explicitly requested.
        if std::env::var_os("PENGUDROID_SURFACE_ID").is_none()
            && std::env::var_os("PENGUDROID_TRACE_BIND").is_none()
        {
            return None;
        }
        let vm = env.get_java_vm()? as usize;
        let provider_names: Vec<String> = providers.iter().map(|p| p.name.clone()).collect();
        let shared = Arc::new(Shared {
            observations: Mutex::new(vec![Observation {
                at: started,
                phase: Phase::Framework,
                provider: None,
            }]),
            samples: AtomicUsize::new(0),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let thread_shared = Arc::clone(&shared);
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("pengudroid-bind-trace".to_string())
            .spawn(move || {
                let Some(env) = crate::apphost::attach_current_thread(vm as *mut std::ffi::c_void)
                else {
                    return;
                };
                observe(&env, &provider_names, &thread_shared, &thread_stop);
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
        print_report(self.started, ended, &observations, samples);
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

    let mut current = (Phase::Framework, None::<String>);
    while !stop.load(Ordering::Acquire) {
        if let Some(stack) = stack_strings(env, thread, get_stack, to_string) {
            shared.samples.fetch_add(1, Ordering::Relaxed);
            let (mut phase, provider) = classify(&stack, providers);
            if phase == Phase::Framework && current.0 == Phase::ApplicationOnCreate {
                phase = Phase::Finish;
            }
            if (phase, provider.clone()) != current {
                shared
                    .observations
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(Observation {
                        at: Instant::now(),
                        phase,
                        provider: provider.clone(),
                    });
                current = (phase, provider);
            }
        }
        std::thread::sleep(SAMPLE_INTERVAL);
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

fn stack_strings(
    env: &JniEnv,
    thread: JObject,
    get_stack: crate::jni::JMethodId,
    to_string: crate::jni::JMethodId,
) -> Option<Vec<String>> {
    let _frame = env.local_frame(128)?;
    let frames = env.call_object(thread, get_stack, &[])?;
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
    Some(result)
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
        .any(|frame| frame.starts_with("android.app.LoadedApk.makeApplicationInner("))
    {
        return (Phase::CreateApplication, None);
    }
    (Phase::Framework, None)
}

fn print_report(started: Instant, ended: Instant, observations: &[Observation], samples: usize) {
    let order = [
        Phase::Framework,
        Phase::CreateApplication,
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
        SAMPLE_INTERVAL.as_millis()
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
