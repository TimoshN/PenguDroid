//! Synchronous checkpoints on the Android main queue for hosted startup.
//! Only the owner of the prepared main Looper may drive this queue.
use std::time::{Duration, Instant};

use crate::jni::{JMethodId, JObject, JValue, JniEnv};

type DispatchResult<T> = Result<T, &'static str>;

const DISPATCH_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn require(condition: bool, message: &'static str) -> DispatchResult<()> {
    if condition {
        Ok(())
    } else {
        Err(message)
    }
}

pub(crate) fn object(value: Option<JObject>, message: &'static str) -> DispatchResult<JObject> {
    value.filter(|value| !value.is_null()).ok_or(message)
}

fn main_handler(env: &JniEnv, thread: JObject) -> DispatchResult<JObject> {
    let class = env
        .find_class("android/app/ActivityThread")
        .ok_or("ActivityThread missing")?;
    let get_handler = env
        .method_id(class, "getHandler", "()Landroid/os/Handler;")
        .ok_or("ActivityThread.getHandler missing")?;
    object(env.call_object(thread, get_handler, &[]), "no main Handler")
}

/// Enqueue a framework lifecycle message, using H's actual code from this
/// system image. Handler.sendMessage reports rejection on a quitting queue.
pub(crate) fn post_to_h(
    env: &JniEnv,
    thread: JObject,
    what_field: &str,
    data: JObject,
) -> DispatchResult<()> {
    let _frame = env.local_frame(8).ok_or("cannot allocate message frame")?;
    let handler = main_handler(env, thread)?;
    let h = env
        .find_class("android/app/ActivityThread$H")
        .ok_or("ActivityThread.H missing")?;
    let field = env
        .static_field_id(h, what_field, "I")
        .ok_or("H message code missing")?;
    let what = env.static_int_field(h, field);
    let obtain = env
        .method_id(
            h,
            "obtainMessage",
            "(ILjava/lang/Object;)Landroid/os/Message;",
        )
        .ok_or("Handler.obtainMessage missing")?;
    let send = env
        .method_id(h, "sendMessage", "(Landroid/os/Message;)Z")
        .ok_or("Handler.sendMessage missing")?;
    let message = object(
        env.call_object(handler, obtain, &[JValue { i: what }, JValue { l: data }]),
        "cannot obtain lifecycle Message",
    )?;
    require(
        env.call_boolean(handler, send, &[JValue { l: message }]) == Some(true),
        "main Handler rejected lifecycle Message",
    )
}

fn owner_looper(env: &JniEnv, handler: JObject) -> DispatchResult<JObject> {
    let handler_class = env
        .find_class("android/os/Handler")
        .ok_or("Handler missing")?;
    let get_looper = env
        .method_id(handler_class, "getLooper", "()Landroid/os/Looper;")
        .ok_or("Handler.getLooper missing")?;
    let main = object(
        env.call_object(handler, get_looper, &[]),
        "no Handler Looper",
    )?;
    let looper = env
        .find_class("android/os/Looper")
        .ok_or("Looper missing")?;
    let current = env
        .method_id(looper, "isCurrentThread", "()Z")
        .ok_or("isCurrentThread missing")?;
    require(
        env.call_boolean(main, current, &[]) == Some(true),
        "not on the ActivityThread Looper",
    )?;
    Ok(main)
}

/// Run the framework's BIND_APPLICATION turn, including messages already
/// queued ahead of it. Check the exact bind object *between* loopOnce calls:
/// handleBindApplication sets mBoundApplication before calling into app code,
/// so a throwing dispatch must fail even when that field was already set.
pub(crate) fn bind_application(env: &JniEnv, thread: JObject, data: JObject) -> DispatchResult<()> {
    let _frame = env
        .local_frame(32)
        .ok_or("cannot allocate bind dispatch frame")?;
    let class = env
        .find_class("android/app/ActivityThread")
        .ok_or("ActivityThread missing")?;
    let bound = env
        .field_id(
            class,
            "mBoundApplication",
            "Landroid/app/ActivityThread$AppBindData;",
        )
        .ok_or("mBoundApplication missing")?;
    let initial = env
        .field_id(class, "mInitialApplication", "Landroid/app/Application;")
        .ok_or("mInitialApplication missing")?;
    let main = owner_looper(env, main_handler(env, thread)?)?;
    require(
        env.object_field(thread, bound).is_null(),
        "ActivityThread is already bound",
    )?;
    post_to_h(env, thread, "BIND_APPLICATION", data)?;
    dispatch_until(env, main, || {
        let active = env.object_field(thread, bound);
        if active.is_null() {
            return Ok(false);
        }
        require(
            env.is_same_object(active, data),
            "unexpected application bind",
        )?;
        require(
            !env.object_field(thread, initial).is_null(),
            "bind returned without an Application",
        )?;
        Ok(true)
    })
}

/// A synchronous marker respects Android's barriers and Handler ordering;
/// delayed work and messages behind the marker are left for the normal loop.
pub fn before_activity(env: &JniEnv, thread: JObject) -> DispatchResult<()> {
    let _frame = env
        .local_frame(32)
        .ok_or("cannot allocate launch dispatch frame")?;
    let handler = main_handler(env, thread)?;
    let main = owner_looper(env, handler)?;
    let handler_class = env
        .find_class("android/os/Handler")
        .ok_or("Handler missing")?;
    let task = future_task(env, std::ptr::null_mut())?;
    let future = env
        .find_class("java/util/concurrent/FutureTask")
        .ok_or("FutureTask missing")?;
    let is_done = env
        .method_id(future, "isDone", "()Z")
        .ok_or("FutureTask.isDone missing")?;
    let post = env
        .method_id(handler_class, "post", "(Ljava/lang/Runnable;)Z")
        .ok_or("Handler.post missing")?;
    require(
        env.call_boolean(handler, post, &[JValue { l: task }]) == Some(true),
        "main Handler rejected launch marker",
    )?;
    dispatch_until_done(env, main, task, is_done)
}

pub(crate) fn future_task(env: &JniEnv, result: JObject) -> DispatchResult<JObject> {
    let thread_class = env.find_class("java/lang/Thread").ok_or("Thread missing")?;
    let thread_ctor = env
        .method_id(thread_class, "<init>", "()V")
        .ok_or("Thread constructor missing")?;
    // An unstarted Thread is a standard-library Runnable whose run() is a no-op.
    let runnable = object(
        env.new_object(thread_class, thread_ctor, &[]),
        "cannot create no-op Runnable",
    )?;
    let class = env
        .find_class("java/util/concurrent/FutureTask")
        .ok_or("FutureTask missing")?;
    let ctor = env
        .method_id(class, "<init>", "(Ljava/lang/Runnable;Ljava/lang/Object;)V")
        .ok_or("FutureTask Runnable constructor missing")?;
    object(
        env.new_object(class, ctor, &[JValue { l: runnable }, JValue { l: result }]),
        "cannot create FutureTask",
    )
}

pub(crate) fn dispatch_until_done(
    env: &JniEnv,
    main: JObject,
    task: JObject,
    is_done: JMethodId,
) -> DispatchResult<()> {
    dispatch_until(env, main, || {
        env.call_boolean(task, is_done, &[])
            .ok_or("FutureTask.isDone threw")
    })
}

fn dispatch_until(
    env: &JniEnv,
    main: JObject,
    done: impl Fn() -> DispatchResult<bool>,
) -> DispatchResult<()> {
    let looper = env
        .find_class("android/os/Looper")
        .ok_or("Looper missing")?;
    let in_loop = env
        .field_id(looper, "mInLoop", "Z")
        .ok_or("Looper.mInLoop missing")?;
    let previous = env.boolean_field(main, in_loop);
    env.set_boolean_field(main, in_loop, true);
    let result = drive_queue(env, main, done);
    env.set_boolean_field(main, in_loop, previous);
    result
}

fn drive_queue(
    env: &JniEnv,
    main: JObject,
    done: impl Fn() -> DispatchResult<bool>,
) -> DispatchResult<()> {
    let handler_class = env
        .find_class("android/os/Handler")
        .ok_or("watchdog Handler missing")?;
    let create_async = env
        .static_method_id(
            handler_class,
            "createAsync",
            "(Landroid/os/Looper;)Landroid/os/Handler;",
        )
        .ok_or("API-37 Handler.createAsync missing")?;
    let handler = object(
        env.call_static_object(handler_class, create_async, &[JValue { l: main }]),
        "cannot create watchdog Handler",
    )?;
    let timeout = future_task(env, std::ptr::null_mut())?;
    let future = env
        .find_class("java/util/concurrent/FutureTask")
        .ok_or("FutureTask missing")?;
    let is_done = env
        .method_id(future, "isDone", "()Z")
        .ok_or("FutureTask.isDone missing")?;
    let post = env
        .method_id(handler_class, "postDelayed", "(Ljava/lang/Runnable;J)Z")
        .ok_or("Handler.postDelayed missing")?;
    let remove = env
        .method_id(handler_class, "removeCallbacks", "(Ljava/lang/Runnable;)V")
        .ok_or("Handler.removeCallbacks missing")?;
    let mut callback = Callback {
        env: *env,
        handler,
        runnable: timeout,
        remove,
        active: true,
    };
    // An asynchronous timeout can wake next() even if a synchronization barrier
    // prevents the ordinary main Handler's marker from being dispatched.
    require(
        env.call_boolean(
            handler,
            post,
            &[
                JValue { l: timeout },
                JValue {
                    j: DISPATCH_TIMEOUT.as_millis() as i64,
                },
            ],
        ) == Some(true),
        "cannot post dispatch watchdog",
    )?;

    let binder = env
        .find_class("android/os/Binder")
        .ok_or("Binder missing")?;
    let clear = env
        .static_method_id(binder, "clearCallingIdentity", "()J")
        .ok_or("clearCallingIdentity missing")?;
    let restore = env
        .static_method_id(binder, "restoreCallingIdentity", "(J)V")
        .ok_or("restoreCallingIdentity missing")?;
    let token = env
        .call_static_long(binder, clear, &[])
        .ok_or("clearCallingIdentity threw")?;
    let _identity = BinderIdentity {
        env: *env,
        class: binder,
        restore,
        token,
    };
    let ident = env
        .call_static_long(binder, clear, &[])
        .ok_or("cannot establish loop identity")?;
    let looper = env
        .find_class("android/os/Looper")
        .ok_or("dispatch Looper missing")?;
    let once = env
        .static_method_id(looper, "loopOnce", "(Landroid/os/Looper;JI)Z")
        .ok_or("API-37 Looper.loopOnce missing")?;
    let deadline = Instant::now() + DISPATCH_TIMEOUT;
    loop {
        let _iteration = env
            .local_frame(8)
            .ok_or("cannot allocate dispatch local frame")?;
        if done()? {
            break;
        }
        require(
            Instant::now() < deadline && env.call_boolean(timeout, is_done, &[]) == Some(false),
            "main Looper did not reach the requested turn before the deadline",
        )?;
        // As in the long-running driver, -1 keeps Looper's own slow
        // message thresholds. Zero would trace every startup message.
        let args = [JValue { l: main }, JValue { j: ident }, JValue { i: -1 }];
        match env.call_static_boolean_result(looper, once, &args) {
            Ok(true) => {}
            Ok(false) => return Err("main Looper queue quit during startup"),
            Err(thrown) => {
                if let Ok(mode) = std::env::var("PENGUDROID_TRACE_STARTUP_EXCEPTION") {
                    if matches!(mode.as_str(), "1" | "text") {
                        let _ = report_exception(env, thrown, mode == "text");
                    }
                }
                return Err("API-37 Looper.loopOnce threw during startup");
            }
        }
    }
    require(callback.cancel(), "cannot remove dispatch watchdog")
}

/// Supplement the existing ExceptionDescribe only after a failed dispatch.
/// Accessors can run application code, so this is strictly opt-in. Avoid
/// unbounded cause chains and never use the result to resume dispatch.
pub(crate) fn report_exception(env: &JniEnv, thrown: JObject, text: bool) -> Option<()> {
    let _frame = env.local_frame(64)?;
    let throwable = env.find_class("java/lang/Throwable")?;
    let message = env.method_id(throwable, "getMessage", "()Ljava/lang/String;")?;
    let cause = env.method_id(throwable, "getCause", "()Ljava/lang/Throwable;")?;
    let suppressed = env.method_id(throwable, "getSuppressed", "()[Ljava/lang/Throwable;")?;
    let class = env.find_class("java/lang/Class")?;
    let get_name = env.method_id(class, "getName", "()Ljava/lang/String;")?;
    let string = env.find_class("java/lang/String")?;
    let length = env.method_id(string, "length", "()I")?;
    let mut error = thrown;
    let mut seen = Vec::new();
    for depth in 0..8 {
        if error.is_null() || seen.iter().any(|&old| env.is_same_object(old, error)) {
            break;
        }
        seen.push(error);
        let name = env.call_object(env.object_class(error)?, get_name, &[])?;
        let name = env.get_string_utf16(name)?;
        let detail = env.call_object(error, message, &[])?;
        let summary = if detail.is_null() {
            "null".to_owned()
        } else {
            let len = env.call_int(detail, length, &[])?;
            if text && (0..=160).contains(&len) {
                format!("{:?}", env.get_string_utf16(detail)?)
            } else {
                format!("utf16-length:{len}")
            }
        };
        let extra = env.call_object(error, suppressed, &[])?;
        let count = env.array_length(extra);
        error = env.call_object(error, cause, &[])?;
        eprintln!(
            "startup-exception: depth={depth} type={name} message={summary} cause={} suppressed={count}",
            !error.is_null()
        );
    }
    Some(())
}

struct Callback {
    env: JniEnv,
    handler: JObject,
    runnable: JObject,
    remove: JMethodId,
    active: bool,
}

impl Callback {
    fn cancel(&mut self) -> bool {
        if !self.active {
            return true;
        }
        self.active = false;
        self.env
            .call_void(self.handler, self.remove, &[JValue { l: self.runnable }])
    }
}

impl Drop for Callback {
    fn drop(&mut self) {
        if !self.cancel() {
            eprintln!("main-dispatch: watchdog cleanup threw");
        }
    }
}

struct BinderIdentity {
    env: JniEnv,
    class: JObject,
    restore: JMethodId,
    token: i64,
}

impl Drop for BinderIdentity {
    fn drop(&mut self) {
        if !self
            .env
            .call_static_void(self.class, self.restore, &[JValue { j: self.token }])
        {
            eprintln!("main-dispatch: restoring Binder identity threw");
        }
    }
}
