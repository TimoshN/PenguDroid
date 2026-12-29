//! A minimal JNI binding used by the ART backend.
//!
//! ART hands back a `JNIEnv*`, which is a pointer to a struct whose first member
//! is a pointer to a table of function pointers (`JNINativeInterface`). The
//! order of that table is fixed by the JNI specification, so instead of
//! mirroring a 230-field struct we index the table with the standard slot
//! numbers. [`JniEnv::version`] is used as a self-check: slot 4 must return
//! `JNI_VERSION_1_6`, which catches an off-by-one base.

use std::ffi::{c_char, c_void};

/// JNI object references are opaque pointers.
pub type JObject = *mut c_void;
/// `jclass`
pub type JClass = JObject;
/// `jmethodID`
pub type JMethodId = *mut c_void;
/// `jfieldID`
pub type JFieldId = *mut c_void;
/// `jvalue`
#[repr(C)]
#[derive(Clone, Copy)]
pub union JValue {
    pub z: u8,
    pub b: i8,
    pub c: u16,
    pub s: i16,
    pub i: i32,
    pub j: i64,
    pub f: f32,
    pub d: f64,
    pub l: JObject,
}

pub const JNI_VERSION_1_6: i32 = 0x0001_0006;
pub const JNI_OK: i32 = 0;
pub const JNI_ERR: i32 = -1;

#[repr(C)]
pub struct JNativeMethod {
    name: *const c_char,
    signature: *const c_char,
    function: *mut c_void,
}

impl JNativeMethod {
    /// The caller must pass a native function with the specified JNI ABI.
    pub fn new(name: &std::ffi::CStr, signature: &std::ffi::CStr, function: *mut c_void) -> Self {
        Self { name: name.as_ptr(), signature: signature.as_ptr(), function }
    }
}

/// Slot numbers inside `JNINativeInterface` (see the JNI specification).
mod slot {
    pub const GET_VERSION: usize = 4;
    pub const FIND_CLASS: usize = 6;
    pub const TO_REFLECTED_METHOD: usize = 9;
    pub const THROW: usize = 13;
    pub const THROW_NEW: usize = 14;
    pub const EXCEPTION_OCCURRED: usize = 15;
    pub const EXCEPTION_DESCRIBE: usize = 16;
    pub const EXCEPTION_CLEAR: usize = 17;
    pub const EXCEPTION_CHECK: usize = 228;
    pub const PUSH_LOCAL_FRAME: usize = 19;
    pub const POP_LOCAL_FRAME: usize = 20;
    pub const NEW_GLOBAL_REF: usize = 21;
    pub const DELETE_GLOBAL_REF: usize = 22;
    pub const DELETE_LOCAL_REF: usize = 23;
    pub const IS_SAME_OBJECT: usize = 24;
    pub const GET_OBJECT_CLASS: usize = 31;
    pub const IS_INSTANCE_OF: usize = 32;
    pub const GET_METHOD_ID: usize = 33;
    pub const CALL_OBJECT_METHOD_A: usize = 36;
    pub const CALL_INT_METHOD_A: usize = 51;
    pub const CALL_LONG_METHOD_A: usize = 54;
    pub const CALL_BOOLEAN_METHOD_A: usize = 39;
    pub const NEW_OBJECT_A: usize = 30;
    pub const GET_FIELD_ID: usize = 94;
    pub const GET_OBJECT_FIELD: usize = 95;
    pub const GET_BOOLEAN_FIELD: usize = 96;
    pub const GET_INT_FIELD: usize = 100;
    pub const GET_LONG_FIELD: usize = 101;
    pub const GET_FLOAT_FIELD: usize = 102;
    pub const SET_OBJECT_FIELD: usize = 104;
    pub const SET_BOOLEAN_FIELD: usize = 105;
    pub const SET_INT_FIELD: usize = 109;
    pub const SET_FLOAT_FIELD: usize = 111;
    pub const GET_STATIC_OBJECT_FIELD: usize = 145;
    pub const GET_STATIC_BOOLEAN_FIELD: usize = 146;
    pub const SET_STATIC_OBJECT_FIELD: usize = 154;
    pub const GET_ARRAY_LENGTH: usize = 171;
    pub const GET_DIRECT_BUFFER_ADDRESS: usize = 230;
    pub const GET_DIRECT_BUFFER_CAPACITY: usize = 231;
    pub const GET_OBJECT_ARRAY_ELEMENT: usize = 173;
    pub const NEW_LONG_ARRAY: usize = 180;
    pub const NEW_FLOAT_ARRAY: usize = 181;
    pub const NEW_BYTE_ARRAY: usize = 176;
    pub const SET_BYTE_ARRAY_REGION: usize = 208;
    pub const SET_LONG_ARRAY_REGION: usize = 212;
    pub const SET_FLOAT_ARRAY_REGION: usize = 213;
    pub const CALL_VOID_METHOD_A: usize = 63;
    pub const GET_STATIC_METHOD_ID: usize = 113;
    pub const GET_STATIC_FIELD_ID: usize = 144;
    pub const CALL_STATIC_OBJECT_METHOD_A: usize = 116;
    pub const CALL_STATIC_BOOLEAN_METHOD_A: usize = 119;
    pub const CALL_STATIC_INT_METHOD_A: usize = 131;
    pub const CALL_STATIC_LONG_METHOD_A: usize = 134;
    pub const CALL_STATIC_VOID_METHOD_A: usize = 143;
    pub const CALL_STATIC_VOID_METHOD: usize = 141;
    pub const GET_STATIC_INT_FIELD: usize = 150;
    pub const NEW_STRING: usize = 163;
    pub const GET_STRING_LENGTH: usize = 164;
    pub const GET_STRING_CHARS: usize = 165;
    pub const RELEASE_STRING_CHARS: usize = 166;
    pub const NEW_STRING_UTF: usize = 167;
    pub const GET_STRING_UTF_CHARS: usize = 169;
    pub const RELEASE_STRING_UTF_CHARS: usize = 170;
    pub const NEW_OBJECT_ARRAY: usize = 172;
    pub const GET_BYTE_ARRAY_ELEMENTS: usize = 184;
    pub const RELEASE_BYTE_ARRAY_ELEMENTS: usize = 192;
    pub const SET_OBJECT_ARRAY_ELEMENT: usize = 174;
    pub const REGISTER_NATIVES: usize = 215;
    pub const MONITOR_ENTER: usize = 217;
    pub const MONITOR_EXIT: usize = 218;
    pub const GET_JAVA_VM: usize = 219;
}

/// A `JNIEnv*` wrapper.
#[derive(Clone, Copy)]
pub struct JniEnv(pub *mut c_void);

/// JNI references created on an attached native thread otherwise remain live
/// until the thread detaches. Bound each input event's temporary references.
pub struct LocalFrame(JniEnv);

impl Drop for LocalFrame {
    fn drop(&mut self) {
        let pop: unsafe extern "C" fn(*mut c_void, JObject) -> JObject =
            unsafe { self.0.func(slot::POP_LOCAL_FRAME) };
        unsafe { pop(self.0 .0, std::ptr::null_mut()) };
    }
}

pub struct Monitor(JniEnv, JObject);

impl Drop for Monitor {
    fn drop(&mut self) {
        let exit: unsafe extern "C" fn(*mut c_void, JObject) -> i32 =
            unsafe { self.0.func(slot::MONITOR_EXIT) };
        unsafe { exit(self.0.0, self.1) };
    }
}

impl JniEnv {
    /// Load a bundled helper through a child of the system class loader.
    pub fn load_embedded_class(&self, dex: &[u8], name: &str) -> Option<JClass> {
        let class_loader = self.find_class("java/lang/ClassLoader")?;
        let system = self.static_method_id(
            class_loader,
            "getSystemClassLoader",
            "()Ljava/lang/ClassLoader;",
        )?;
        let parent = self.call_static_object(class_loader, system, &[])?;
        let bytes = self.new_byte_array(dex.len() as i32)?;
        self.set_byte_array_region(bytes, 0, dex);
        let buffer_class = self.find_class("java/nio/ByteBuffer")?;
        let wrap = self.static_method_id(buffer_class, "wrap", "([B)Ljava/nio/ByteBuffer;")?;
        let buffer = self.call_static_object(buffer_class, wrap, &[JValue { l: bytes }])?;
        let dex_loader = self.find_class("dalvik/system/InMemoryDexClassLoader")?;
        let ctor = self.method_id(
            dex_loader,
            "<init>",
            "(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V",
        )?;
        let loader = self.new_object(
            dex_loader,
            ctor,
            &[JValue { l: buffer }, JValue { l: parent }],
        )?;
        let load = self.method_id(
            class_loader,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
        )?;
        let class = self.call_object(
            loader,
            load,
            &[JValue {
                l: self.new_string(name),
            }],
        )?;
        (!class.is_null()).then_some(class)
    }

    pub fn register_natives(&self, class: JClass, methods: &[JNativeMethod]) -> bool {
        let register: unsafe extern "C" fn(*mut c_void, JClass, *const JNativeMethod, i32) -> i32 =
            unsafe { self.func(slot::REGISTER_NATIVES) };
        unsafe { register(self.0, class, methods.as_ptr(), methods.len() as i32) == JNI_OK }
    }

    pub fn monitor(&self, object: JObject) -> Option<Monitor> {
        if object.is_null() {
            return None;
        }
        let enter: unsafe extern "C" fn(*mut c_void, JObject) -> i32 =
            unsafe { self.func(slot::MONITOR_ENTER) };
        (unsafe { enter(self.0, object) } == JNI_OK).then(|| Monitor(*self, object))
    }

    /// The function table. Slot 0 of the table is `GetVersion`'s predecessor
    /// only in the sense that the table itself starts at `reserved0`, so the
    /// table pointer must be read from `*env`.
    fn table(&self) -> *const *const c_void {
        // SAFETY: a JNIEnv is a pointer to a struct whose first member is the
        // function-table pointer.
        unsafe { *(self.0 as *const *const *const c_void) }
    }

    unsafe fn func<F: Copy>(&self, index: usize) -> F {
        let p = *self.table().add(index);
        debug_assert_eq!(
            std::mem::size_of::<F>(),
            std::mem::size_of::<*const c_void>()
        );
        std::mem::transmute_copy(&p)
    }

    pub fn local_frame(&self, capacity: i32) -> Option<LocalFrame> {
        let push: unsafe extern "C" fn(*mut c_void, i32) -> i32 =
            unsafe { self.func(slot::PUSH_LOCAL_FRAME) };
        if unsafe { push(self.0, capacity) } == JNI_OK {
            Some(LocalFrame(*self))
        } else {
            self.describe_exception();
            None
        }
    }

    /// `NewGlobalRef(obj)`.
    ///
    /// A global reference survives `PopLocalFrame` and can therefore back a
    /// retained framework object (an `ActivityClientRecord`, for example).
    pub fn new_global_ref(&self, obj: JObject) -> Option<JObject> {
        if obj.is_null() {
            return None;
        }
        let f: unsafe extern "C" fn(*mut c_void, JObject) -> JObject =
            unsafe { self.func(slot::NEW_GLOBAL_REF) };
        let global = unsafe { f(self.0, obj) };
        if global.is_null() {
            self.describe_exception();
            return None;
        }
        Some(global)
    }

    /// `DeleteGlobalRef(obj)`.
    pub fn delete_global_ref(&self, obj: JObject) {
        if obj.is_null() {
            return;
        }
        let f: unsafe extern "C" fn(*mut c_void, JObject) =
            unsafe { self.func(slot::DELETE_GLOBAL_REF) };
        unsafe { f(self.0, obj) };
    }

    /// JNI handles can differ while referring to the same Java object.
    pub fn is_same_object(&self, left: JObject, right: JObject) -> bool {
        let same: unsafe extern "C" fn(*mut c_void, JObject, JObject) -> u8 =
            unsafe { self.func(slot::IS_SAME_OBJECT) };
        unsafe { same(self.0, left, right) != 0 }
    }

    pub fn is_instance_of(&self, obj: JObject, class: JClass) -> bool {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JClass) -> u8 =
            unsafe { self.func(slot::IS_INSTANCE_OF) };
        !obj.is_null() && unsafe { f(self.0, obj, class) != 0 }
    }

    /// `GetVersion()` — used to validate the table layout.
    pub fn version(&self) -> i32 {
        let f: unsafe extern "C" fn(*mut c_void) -> i32 = unsafe { self.func(slot::GET_VERSION) };
        unsafe { f(self.0) }
    }

    /// `FindClass(name)`.
    pub fn find_class(&self, name: &str) -> Option<JClass> {
        let cname = std::ffi::CString::new(name).ok()?;
        let f: unsafe extern "C" fn(*mut c_void, *const c_char) -> JClass =
            unsafe { self.func(slot::FIND_CLASS) };
        let c = unsafe { f(self.0, cname.as_ptr()) };
        if c.is_null() {
            self.describe_exception();
            return None;
        }
        Some(c)
    }

    /// `FindClass(name)`, clearing any pending exception quietly without printing a stack trace.
    pub fn find_class_quiet(&self, name: &str) -> Option<JClass> {
        let cname = std::ffi::CString::new(name).ok()?;
        let f: unsafe extern "C" fn(*mut c_void, *const c_char) -> JClass =
            unsafe { self.func(slot::FIND_CLASS) };
        let c = unsafe { f(self.0, cname.as_ptr()) };
        if c.is_null() {
            self.exception_clear();
            return None;
        }
        Some(c)
    }

    /// `GetObjectClass(obj)`.
    pub fn object_class(&self, obj: JObject) -> Option<JClass> {
        if obj.is_null() {
            return None;
        }
        let f: unsafe extern "C" fn(*mut c_void, JObject) -> JClass =
            unsafe { self.func(slot::GET_OBJECT_CLASS) };
        let c = unsafe { f(self.0, obj) };
        if c.is_null() {
            self.describe_exception();
            return None;
        }
        Some(c)
    }

    /// `ToReflectedMethod(methodID, isStatic)`.
    ///
    /// ART ignores the `jclass` parameter and derives the reflect
    /// `Method`/`Constructor` from the `jmethodID` alone (see
    /// `art/runtime/jni/jni_internal.cc`).
    pub fn to_reflected_method(&self, method: JMethodId, is_static: bool) -> Option<JObject> {
        if method.is_null() {
            return None;
        }
        let f: unsafe extern "C" fn(*mut c_void, JClass, JMethodId, u8) -> JObject =
            unsafe { self.func(slot::TO_REFLECTED_METHOD) };
        let obj = unsafe { f(self.0, std::ptr::null_mut(), method, is_static as u8) };
        if obj.is_null() {
            self.describe_exception();
            return None;
        }
        Some(obj)
    }

    /// `GetStaticMethodID(clazz, name, sig)`.
    pub fn static_method_id(&self, class: JClass, name: &str, sig: &str) -> Option<JMethodId> {
        let cname = std::ffi::CString::new(name).ok()?;
        let csig = std::ffi::CString::new(sig).ok()?;
        let f: unsafe extern "C" fn(
            *mut c_void,
            JClass,
            *const c_char,
            *const c_char,
        ) -> JMethodId = unsafe { self.func(slot::GET_STATIC_METHOD_ID) };
        let m = unsafe { f(self.0, class, cname.as_ptr(), csig.as_ptr()) };
        if m.is_null() {
            self.describe_exception();
            return None;
        }
        Some(m)
    }

    /// `GetStaticMethodID(clazz, name, sig)`, clearing any exception quietly without printing a stack trace.
    pub fn static_method_id_quiet(
        &self,
        class: JClass,
        name: &str,
        sig: &str,
    ) -> Option<JMethodId> {
        let cname = std::ffi::CString::new(name).ok()?;
        let csig = std::ffi::CString::new(sig).ok()?;
        let f: unsafe extern "C" fn(
            *mut c_void,
            JClass,
            *const c_char,
            *const c_char,
        ) -> JMethodId = unsafe { self.func(slot::GET_STATIC_METHOD_ID) };
        let m = unsafe { f(self.0, class, cname.as_ptr(), csig.as_ptr()) };
        if m.is_null() {
            self.exception_clear();
            return None;
        }
        Some(m)
    }

    /// `GetStaticFieldID(clazz, name, sig)`.
    pub fn static_field_id(&self, class: JClass, name: &str, sig: &str) -> Option<JFieldId> {
        let cname = std::ffi::CString::new(name).ok()?;
        let csig = std::ffi::CString::new(sig).ok()?;
        let f: unsafe extern "C" fn(*mut c_void, JClass, *const c_char, *const c_char) -> JFieldId =
            unsafe { self.func(slot::GET_STATIC_FIELD_ID) };
        let id = unsafe { f(self.0, class, cname.as_ptr(), csig.as_ptr()) };
        if id.is_null() {
            self.describe_exception();
            return None;
        }
        Some(id)
    }

    /// `GetStaticFieldID(clazz, name, sig)` without logging a missing field.
    ///
    /// AIDL method names move between platform revisions, so callers probe
    /// several candidate names; an absent candidate is expected, not an error.
    pub fn try_static_field_id(&self, class: JClass, name: &str, sig: &str) -> Option<JFieldId> {
        let cname = std::ffi::CString::new(name).ok()?;
        let csig = std::ffi::CString::new(sig).ok()?;
        let f: unsafe extern "C" fn(*mut c_void, JClass, *const c_char, *const c_char) -> JFieldId =
            unsafe { self.func(slot::GET_STATIC_FIELD_ID) };
        let id = unsafe { f(self.0, class, cname.as_ptr(), csig.as_ptr()) };
        if id.is_null() {
            let clear: unsafe extern "C" fn(*mut c_void) =
                unsafe { self.func(slot::EXCEPTION_CLEAR) };
            unsafe { clear(self.0) };
            return None;
        }
        Some(id)
    }

    /// `GetStaticIntField(clazz, field_id)`.
    pub fn static_int_field(&self, class: JClass, field: JFieldId) -> i32 {
        let f: unsafe extern "C" fn(*mut c_void, JClass, JFieldId) -> i32 =
            unsafe { self.func(slot::GET_STATIC_INT_FIELD) };
        unsafe { f(self.0, class, field) }
    }

    /// `NewStringUTF(bytes)`.
    pub fn new_string(&self, s: &str) -> JObject {
        let c = std::ffi::CString::new(s).unwrap_or_default();
        let f: unsafe extern "C" fn(*mut c_void, *const c_char) -> JObject =
            unsafe { self.func(slot::NEW_STRING_UTF) };
        unsafe { f(self.0, c.as_ptr()) }
    }

    /// `GetMethodID(clazz, name, sig)`.
    pub fn method_id(&self, class: JClass, name: &str, sig: &str) -> Option<JMethodId> {
        let cname = std::ffi::CString::new(name).ok()?;
        let csig = std::ffi::CString::new(sig).ok()?;
        let f: unsafe extern "C" fn(
            *mut c_void,
            JClass,
            *const c_char,
            *const c_char,
        ) -> JMethodId = unsafe { self.func(slot::GET_METHOD_ID) };
        let m = unsafe { f(self.0, class, cname.as_ptr(), csig.as_ptr()) };
        if m.is_null() {
            self.describe_exception();
            return None;
        }
        Some(m)
    }

    /// `GetMethodID(clazz, name, sig)`, clearing any pending exception quietly.
    pub fn method_id_quiet(&self, class: JClass, name: &str, sig: &str) -> Option<JMethodId> {
        let cname = std::ffi::CString::new(name).ok()?;
        let csig = std::ffi::CString::new(sig).ok()?;
        let f: unsafe extern "C" fn(
            *mut c_void,
            JClass,
            *const c_char,
            *const c_char,
        ) -> JMethodId = unsafe { self.func(slot::GET_METHOD_ID) };
        let m = unsafe { f(self.0, class, cname.as_ptr(), csig.as_ptr()) };
        if m.is_null() {
            self.exception_clear();
            return None;
        }
        Some(m)
    }

    /// `CallObjectMethodA(obj, method, args)`.
    pub fn call_object(&self, obj: JObject, method: JMethodId, args: &[JValue]) -> Option<JObject> {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JMethodId, *const JValue) -> JObject =
            unsafe { self.func(slot::CALL_OBJECT_METHOD_A) };
        let v = unsafe { f(self.0, obj, method, args.as_ptr()) };
        self.exception_check().then_some(v)
    }

    /// `NewObjectA(clazz, method, args)`.
    pub fn new_object(&self, class: JClass, ctor: JMethodId, args: &[JValue]) -> Option<JObject> {
        let f: unsafe extern "C" fn(*mut c_void, JClass, JMethodId, *const JValue) -> JObject =
            unsafe { self.func(slot::NEW_OBJECT_A) };
        let v = unsafe { f(self.0, class, ctor, args.as_ptr()) };
        self.exception_check().then_some(v)
    }

    /// `GetFieldID(clazz, name, sig)`.
    pub fn field_id(&self, class: JClass, name: &str, sig: &str) -> Option<JFieldId> {
        let cname = std::ffi::CString::new(name).ok()?;
        let csig = std::ffi::CString::new(sig).ok()?;
        let f: unsafe extern "C" fn(*mut c_void, JClass, *const c_char, *const c_char) -> JFieldId =
            unsafe { self.func(slot::GET_FIELD_ID) };
        let id = unsafe { f(self.0, class, cname.as_ptr(), csig.as_ptr()) };
        if id.is_null() {
            self.describe_exception();
            return None;
        }
        Some(id)
    }

    /// `GetStaticObjectField(clazz, field)`.
    pub fn static_object_field(&self, class: JClass, field: JFieldId) -> JObject {
        let f: unsafe extern "C" fn(*mut c_void, JClass, JFieldId) -> JObject =
            unsafe { self.func(slot::GET_STATIC_OBJECT_FIELD) };
        unsafe { f(self.0, class, field) }
    }

    /// `SetStaticObjectField(clazz, field, value)`.
    pub fn set_static_object_field(&self, class: JClass, field: JFieldId, value: JObject) -> bool {
        let f: unsafe extern "C" fn(*mut c_void, JClass, JFieldId, JObject) =
            unsafe { self.func(slot::SET_STATIC_OBJECT_FIELD) };
        unsafe { f(self.0, class, field, value) };
        self.exception_check()
    }

    /// `GetStaticBooleanField(clazz, field)`.
    pub fn static_boolean_field(&self, class: JClass, field: JFieldId) -> bool {
        let f: unsafe extern "C" fn(*mut c_void, JClass, JFieldId) -> u8 =
            unsafe { self.func(slot::GET_STATIC_BOOLEAN_FIELD) };
        unsafe { f(self.0, class, field) != 0 }
    }

    /// `GetObjectField(obj, field)`.
    pub fn object_field(&self, obj: JObject, field: JFieldId) -> JObject {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JFieldId) -> JObject =
            unsafe { self.func(slot::GET_OBJECT_FIELD) };
        unsafe { f(self.0, obj, field) }
    }

    /// `GetBooleanField(obj, field)`.
    pub fn boolean_field(&self, obj: JObject, field: JFieldId) -> bool {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JFieldId) -> u8 =
            unsafe { self.func(slot::GET_BOOLEAN_FIELD) };
        unsafe { f(self.0, obj, field) != 0 }
    }

    /// `GetIntField(obj, field)`.
    pub fn int_field(&self, obj: JObject, field: JFieldId) -> i32 {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JFieldId) -> i32 =
            unsafe { self.func(slot::GET_INT_FIELD) };
        unsafe { f(self.0, obj, field) }
    }

    /// `GetLongField(obj, field)`.
    pub fn long_field(&self, obj: JObject, field: JFieldId) -> i64 {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JFieldId) -> i64 =
            unsafe { self.func(slot::GET_LONG_FIELD) };
        unsafe { f(self.0, obj, field) }
    }

    /// `GetJavaVM()`.
    pub fn get_java_vm(&self) -> Option<*mut c_void> {
        let f: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32 =
            unsafe { self.func(slot::GET_JAVA_VM) };
        let mut vm: *mut c_void = std::ptr::null_mut();
        let rc = unsafe { f(self.0, &mut vm) };
        (rc == 0 && !vm.is_null()).then_some(vm)
    }

    /// `SetObjectField(obj, field, value)`.
    pub fn set_object_field(&self, obj: JObject, field: JFieldId, value: JObject) {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JFieldId, JObject) =
            unsafe { self.func(slot::SET_OBJECT_FIELD) };
        unsafe { f(self.0, obj, field, value) }
    }

    /// `SetIntField(obj, field, value)`.
    pub fn set_int_field(&self, obj: JObject, field: JFieldId, value: i32) {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JFieldId, i32) =
            unsafe { self.func(slot::SET_INT_FIELD) };
        unsafe { f(self.0, obj, field, value) }
    }

    /// `SetBooleanField(obj, field, value)`.
    pub fn set_boolean_field(&self, obj: JObject, field: JFieldId, value: bool) {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JFieldId, u8) =
            unsafe { self.func(slot::SET_BOOLEAN_FIELD) };
        unsafe { f(self.0, obj, field, value as u8) }
    }

    /// `GetFloatField(obj, field)`.
    pub fn get_float_field(&self, obj: JObject, field: JFieldId) -> f32 {
        #[cfg(target_arch = "arm")]
        unsafe {
            // Android's 32-bit JNI uses AAPCS softfp even in this hard-float
            // host build: a float result is returned in r0, not s0.
            let function = *self.table().add(slot::GET_FLOAT_FIELD);
            let bits: u32;
            core::arch::asm!(
                "blx {function}",
                function = in(reg) function,
                inlateout("r0") self.0 => bits,
                in("r1") obj,
                in("r2") field,
                clobber_abi("C"),
            );
            return f32::from_bits(bits);
        }
        #[cfg(not(target_arch = "arm"))]
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, JObject, JFieldId) -> f32 =
                self.func(slot::GET_FLOAT_FIELD);
            f(self.0, obj, field)
        }
    }

    /// `SetFloatField(obj, field, value)`.
    pub fn set_float_field(&self, obj: JObject, field: JFieldId, value: f32) {
        #[cfg(target_arch = "arm")]
        unsafe {
            // The fourth softfp argument is the raw float bits in r3. A normal
            // extern "C" call from armv7hl passes it in s0, leaving r3 (and
            // therefore MotionEvent coordinates) as uninitialised data.
            let function = *self.table().add(slot::SET_FLOAT_FIELD);
            core::arch::asm!(
                "blx {function}",
                function = in(reg) function,
                in("r0") self.0,
                in("r1") obj,
                in("r2") field,
                in("r3") value.to_bits(),
                clobber_abi("C"),
            );
            return;
        }
        #[cfg(not(target_arch = "arm"))]
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, JObject, JFieldId, f32) =
                self.func(slot::SET_FLOAT_FIELD);
            f(self.0, obj, field, value)
        }
    }

    /// `CallFloatMethodA(obj, method, args)`.
    pub fn call_float(&self, obj: JObject, method: JMethodId, args: &[JValue]) -> Option<f32> {
        #[cfg(target_arch = "arm")]
        let value = unsafe {
            let function = *self.table().add(57);
            let bits: u32;
            core::arch::asm!(
                "blx {function}",
                function = in(reg) function,
                inlateout("r0") self.0 => bits,
                in("r1") obj,
                in("r2") method,
                in("r3") args.as_ptr(),
                clobber_abi("C"),
            );
            f32::from_bits(bits)
        };
        #[cfg(not(target_arch = "arm"))]
        let value = unsafe {
            let f: unsafe extern "C" fn(*mut c_void, JObject, JMethodId, *const JValue) -> f32 =
                self.func(57);
            f(self.0, obj, method, args.as_ptr())
        };
        self.exception_check().then_some(value)
    }

    /// `CallVoidMethodA(obj, method, args)`.
    pub fn call_void(&self, obj: JObject, method: JMethodId, args: &[JValue]) -> bool {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JMethodId, *const JValue) =
            unsafe { self.func(slot::CALL_VOID_METHOD_A) };
        unsafe { f(self.0, obj, method, args.as_ptr()) };
        self.exception_check()
    }

    /// `CallBooleanMethodA(obj, method, args)`.
    pub fn call_boolean(&self, obj: JObject, method: JMethodId, args: &[JValue]) -> Option<bool> {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JMethodId, *const JValue) -> u8 =
            unsafe { self.func(slot::CALL_BOOLEAN_METHOD_A) };
        let v = unsafe { f(self.0, obj, method, args.as_ptr()) };
        self.exception_check().then_some(v != 0)
    }

    /// `CallIntMethodA(obj, method, args)`.
    pub fn call_int(&self, obj: JObject, method: JMethodId, args: &[JValue]) -> Option<i32> {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JMethodId, *const JValue) -> i32 =
            unsafe { self.func(slot::CALL_INT_METHOD_A) };
        let v = unsafe { f(self.0, obj, method, args.as_ptr()) };
        self.exception_check().then_some(v)
    }

    /// `CallLongMethodA(obj, method, args)`.
    pub fn call_long(&self, obj: JObject, method: JMethodId, args: &[JValue]) -> Option<i64> {
        let f: unsafe extern "C" fn(*mut c_void, JObject, JMethodId, *const JValue) -> i64 =
            unsafe { self.func(slot::CALL_LONG_METHOD_A) };
        let v = unsafe { f(self.0, obj, method, args.as_ptr()) };
        self.exception_check().then_some(v)
    }

    /// `GetDirectBufferAddress(buffer)`.
    pub fn direct_buffer_address(&self, buffer: JObject) -> *mut u8 {
        if buffer.is_null() {
            return std::ptr::null_mut();
        }
        let f: unsafe extern "C" fn(*mut c_void, JObject) -> *mut u8 =
            unsafe { self.func(slot::GET_DIRECT_BUFFER_ADDRESS) };
        unsafe { f(self.0, buffer) }
    }

    /// `GetDirectBufferCapacity(buffer)`; -1 is not a direct buffer.
    pub fn direct_buffer_capacity(&self, buffer: JObject) -> i64 {
        if buffer.is_null() {
            return -1;
        }
        let f: unsafe extern "C" fn(*mut c_void, JObject) -> i64 =
            unsafe { self.func(slot::GET_DIRECT_BUFFER_CAPACITY) };
        unsafe { f(self.0, buffer) }
    }

    /// `GetArrayLength(array)`.
    pub fn array_length(&self, array: JObject) -> i32 {
        if array.is_null() {
            return 0;
        }
        let f: unsafe extern "C" fn(*mut c_void, JObject) -> i32 =
            unsafe { self.func(slot::GET_ARRAY_LENGTH) };
        unsafe { f(self.0, array) }
    }

    /// `GetObjectArrayElement(array, index)`.
    pub fn array_get(&self, array: JObject, index: i32) -> JObject {
        if array.is_null() {
            return std::ptr::null_mut();
        }
        let f: unsafe extern "C" fn(*mut c_void, JObject, i32) -> JObject =
            unsafe { self.func(slot::GET_OBJECT_ARRAY_ELEMENT) };
        unsafe { f(self.0, array, index) }
    }

    /// `NewObjectArray(len, elementClass, initial)`.
    pub fn new_object_array(&self, len: i32, class: JClass, initial: JObject) -> Option<JObject> {
        let f: unsafe extern "C" fn(*mut c_void, i32, JClass, JObject) -> JObject =
            unsafe { self.func(slot::NEW_OBJECT_ARRAY) };
        let v = unsafe { f(self.0, len, class, initial) };
        self.exception_check().then_some(v)
    }

    /// `SetObjectArrayElement(array, index, value)`.
    /// `GetObjectArrayElement(array, index)`.
    pub fn object_array_element(&self, array: JObject, index: i32) -> JObject {
        let f: unsafe extern "C" fn(*mut c_void, JObject, i32) -> JObject =
            unsafe { self.func(slot::GET_OBJECT_ARRAY_ELEMENT) };
        unsafe { f(self.0, array, index) }
    }

    pub fn set_object_array_element(&self, array: JObject, index: i32, value: JObject) {
        let f: unsafe extern "C" fn(*mut c_void, JObject, i32, JObject) =
            unsafe { self.func(slot::SET_OBJECT_ARRAY_ELEMENT) };
        unsafe { f(self.0, array, index, value) }
    }

    /// `NewByteArray(len)`.
    pub fn new_byte_array(&self, len: i32) -> Option<JObject> {
        let f: unsafe extern "C" fn(*mut c_void, i32) -> JObject =
            unsafe { self.func(slot::NEW_BYTE_ARRAY) };
        let v = unsafe { f(self.0, len) };
        self.exception_check().then_some(v)
    }

    /// `SetByteArrayRegion(array, start, len, buf)`.
    pub fn set_byte_array_region(&self, array: JObject, start: i32, values: &[u8]) {
        let f: unsafe extern "C" fn(*mut c_void, JObject, i32, i32, *const i8) =
            unsafe { self.func(slot::SET_BYTE_ARRAY_REGION) };
        unsafe {
            f(
                self.0,
                array,
                start,
                values.len() as i32,
                values.as_ptr() as *const i8,
            )
        };
    }

    /// `NewFloatArray(len)`.
    pub fn new_float_array(&self, len: i32) -> JObject {
        let f: unsafe extern "C" fn(*mut c_void, i32) -> JObject =
            unsafe { self.func(slot::NEW_FLOAT_ARRAY) };
        unsafe { f(self.0, len) }
    }

    /// `SetFloatArrayRegion(array, start, len, buf)`.
    pub fn set_float_array_region(&self, array: JObject, start: i32, values: &[f32]) {
        let f: unsafe extern "C" fn(*mut c_void, JObject, i32, i32, *const f32) =
            unsafe { self.func(slot::SET_FLOAT_ARRAY_REGION) };
        unsafe { f(self.0, array, start, values.len() as i32, values.as_ptr()) };
    }

    /// `NewLongArray(len)`.
    pub fn new_long_array(&self, len: i32) -> Option<JObject> {
        let f: unsafe extern "C" fn(*mut c_void, i32) -> JObject =
            unsafe { self.func(slot::NEW_LONG_ARRAY) };
        let v = unsafe { f(self.0, len) };
        self.exception_check().then_some(v)
    }

    pub fn set_long_array_region(&self, array: JObject, values: &[i64]) -> bool {
        let f: unsafe extern "C" fn(*mut c_void, JObject, i32, i32, *const i64) =
            unsafe { self.func(slot::SET_LONG_ARRAY_REGION) };
        unsafe { f(self.0, array, 0, values.len() as i32, values.as_ptr()) };
        self.exception_check()
    }

    /// Copy a `byte[]` out of the VM.
    pub fn byte_array_copy(&self, array: JObject) -> Option<Vec<u8>> {
        if array.is_null() {
            return None;
        }
        let len = self.array_length(array);
        if len <= 0 {
            return Some(Vec::new());
        }
        let get: unsafe extern "C" fn(*mut c_void, JObject, *mut u8) -> *mut u8 =
            unsafe { self.func(slot::GET_BYTE_ARRAY_ELEMENTS) };
        let release: unsafe extern "C" fn(*mut c_void, JObject, *mut u8, i32) =
            unsafe { self.func(slot::RELEASE_BYTE_ARRAY_ELEMENTS) };
        let ptr = unsafe { get(self.0, array, std::ptr::null_mut()) };
        if ptr.is_null() {
            self.describe_exception();
            return None;
        }
        let out = unsafe { std::slice::from_raw_parts(ptr, len as usize) }.to_vec();
        // JNI_ABORT (2): the array is not modified, so do not copy back.
        unsafe { release(self.0, array, ptr, 2) };
        Some(out)
    }

    /// `Resolve a class through the *system* class loader.
    ///
    /// `FindClass` from a native thread only consults the boot class path, so
    /// application classes (anything in `-Djava.class.path`) have to be loaded
    /// the way Java code would load them. This mirrors what `dalvikvm` and
    /// `app_process` do.
    pub fn load_class(&self, name: &str) -> Option<JClass> {
        let dotted = name
            .trim_start_matches('L')
            .trim_end_matches(';')
            .replace('/', ".");
        let loader_class = self.find_class("java/lang/ClassLoader")?;
        let get_loader = self.static_method_id(
            loader_class,
            "getSystemClassLoader",
            "()Ljava/lang/ClassLoader;",
        )?;
        let loader = self.call_static_object(loader_class, get_loader, &[])?;
        if loader.is_null() {
            return None;
        }
        let load = self.method_id(
            loader_class,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
        )?;
        let arg = self.new_string(&dotted);
        let result = self.call_object(loader, load, &[JValue { l: arg }]);
        match result {
            Some(c) if !c.is_null() => Some(c),
            _ => None,
        }
    }

    /// Construct a Java string without encoding it as JNI modified UTF-8.
    pub fn new_string_utf16(&self, value: &str) -> Option<JObject> {
        let units: Vec<u16> = value.encode_utf16().collect();
        let length = i32::try_from(units.len()).ok()?;
        let new_string: unsafe extern "C" fn(*mut c_void, *const u16, i32) -> JObject =
            unsafe { self.func(slot::NEW_STRING) };
        let string = unsafe { new_string(self.0, units.as_ptr(), length) };
        if string.is_null() {
            self.describe_exception();
            return None;
        }
        Some(string)
    }

    /// Read a Java string through UTF-16, so clipboard text never passes
    /// through JNI's modified UTF-8 (which may encode surrogate pairs).
    pub fn get_string_utf16(&self, s: JObject) -> Option<String> {
        if s.is_null() {
            return None;
        }
        let length: unsafe extern "C" fn(*mut c_void, JObject) -> i32 =
            unsafe { self.func(slot::GET_STRING_LENGTH) };
        let get: unsafe extern "C" fn(*mut c_void, JObject, *mut u8) -> *const u16 =
            unsafe { self.func(slot::GET_STRING_CHARS) };
        let release: unsafe extern "C" fn(*mut c_void, JObject, *const u16) =
            unsafe { self.func(slot::RELEASE_STRING_CHARS) };
        unsafe {
            let len = length(self.0, s) as usize;
            let chars = get(self.0, s, std::ptr::null_mut());
            if chars.is_null() {
                self.describe_exception();
                return None;
            }
            let out = String::from_utf16_lossy(std::slice::from_raw_parts(chars, len));
            release(self.0, s, chars);
            Some(out)
        }
    }

    /// `GetStringUTFChars` / `ReleaseStringUTFChars`.
    pub fn get_string(&self, s: JObject) -> Option<String> {
        if s.is_null() {
            return None;
        }
        let get: unsafe extern "C" fn(*mut c_void, JObject, *mut u8) -> *const c_char =
            unsafe { self.func(slot::GET_STRING_UTF_CHARS) };
        let release: unsafe extern "C" fn(*mut c_void, JObject, *const c_char) =
            unsafe { self.func(slot::RELEASE_STRING_UTF_CHARS) };
        unsafe {
            let p = get(self.0, s, std::ptr::null_mut());
            if p.is_null() {
                return None;
            }
            let out = std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned();
            release(self.0, s, p);
            Some(out)
        }
    }

    /// `NewObjectArray(len, String, null)` filled with `args`.
    pub fn string_array(&self, args: &[String]) -> Option<JObject> {
        let string_class = self.find_class("java/lang/String")?;
        let new_arr: unsafe extern "C" fn(*mut c_void, i32, JClass, JObject) -> JObject =
            unsafe { self.func(slot::NEW_OBJECT_ARRAY) };
        let set: unsafe extern "C" fn(*mut c_void, JObject, i32, JObject) =
            unsafe { self.func(slot::SET_OBJECT_ARRAY_ELEMENT) };
        unsafe {
            let arr = new_arr(
                self.0,
                args.len() as i32,
                string_class,
                std::ptr::null_mut(),
            );
            if arr.is_null() {
                self.describe_exception();
                return None;
            }
            for (i, a) in args.iter().enumerate() {
                let s = self.new_string(a);
                set(self.0, arr, i as i32, s);
            }
            Some(arr)
        }
    }

    /// `CallStaticVoidMethodA(clazz, method, args)`.
    pub fn call_static_void(&self, class: JClass, method: JMethodId, args: &[JValue]) -> bool {
        let f: unsafe extern "C" fn(*mut c_void, JClass, JMethodId, *const JValue) =
            unsafe { self.func(slot::CALL_STATIC_VOID_METHOD_A) };
        unsafe { f(self.0, class, method, args.as_ptr()) };
        self.exception_check()
    }

    /// `CallStaticBooleanMethodA(clazz, method, args)`.
    pub fn call_static_boolean(
        &self,
        class: JClass,
        method: JMethodId,
        args: &[JValue],
    ) -> Option<bool> {
        let value = self.call_static_boolean_raw(class, method, args);
        self.exception_check().then_some(value)
    }

    /// Like call_static_boolean, but retain the thrown object in the caller's
    /// local frame. ExceptionDescribe can call an overridden toString() that
    /// omits the Throwable's message. Preserve the normal stack trace too.
    pub(crate) fn call_static_boolean_result(
        &self,
        class: JClass,
        method: JMethodId,
        args: &[JValue],
    ) -> Result<bool, JObject> {
        let value = self.call_static_boolean_raw(class, method, args);
        let occurred: unsafe extern "C" fn(*mut c_void) -> JObject =
            unsafe { self.func(slot::EXCEPTION_OCCURRED) };
        let thrown = unsafe { occurred(self.0) };
        if self.exception_check() {
            Ok(value)
        } else {
            Err(thrown)
        }
    }

    // The caller must handle a pending exception before using the result.
    fn call_static_boolean_raw(&self, class: JClass, method: JMethodId, args: &[JValue]) -> bool {
        let f: unsafe extern "C" fn(*mut c_void, JClass, JMethodId, *const JValue) -> u8 =
            unsafe { self.func(slot::CALL_STATIC_BOOLEAN_METHOD_A) };
        unsafe { f(self.0, class, method, args.as_ptr()) != 0 }
    }

    /// `CallStaticIntMethodA(clazz, method, args)`.
    pub fn call_static_int(
        &self,
        class: JClass,
        method: JMethodId,
        args: &[JValue],
    ) -> Option<i32> {
        let f: unsafe extern "C" fn(*mut c_void, JClass, JMethodId, *const JValue) -> i32 =
            unsafe { self.func(slot::CALL_STATIC_INT_METHOD_A) };
        let v = unsafe { f(self.0, class, method, args.as_ptr()) };
        self.exception_check().then_some(v)
    }

    /// `CallStaticLongMethodA(clazz, method, args)`.
    pub fn call_static_long(
        &self,
        class: JClass,
        method: JMethodId,
        args: &[JValue],
    ) -> Option<i64> {
        let f: unsafe extern "C" fn(*mut c_void, JClass, JMethodId, *const JValue) -> i64 =
            unsafe { self.func(slot::CALL_STATIC_LONG_METHOD_A) };
        let v = unsafe { f(self.0, class, method, args.as_ptr()) };
        self.exception_check().then_some(v)
    }

    /// `CallStaticObjectMethodA(clazz, method, args)`.
    pub fn call_static_object(
        &self,
        class: JClass,
        method: JMethodId,
        args: &[JValue],
    ) -> Option<JObject> {
        let f: unsafe extern "C" fn(*mut c_void, JClass, JMethodId, *const JValue) -> JObject =
            unsafe { self.func(slot::CALL_STATIC_OBJECT_METHOD_A) };
        let v = unsafe { f(self.0, class, method, args.as_ptr()) };
        self.exception_check().then_some(v)
    }

    /// Clear any pending JNI exception without logging it.
    pub fn exception_clear(&self) {
        unsafe {
            let check: unsafe extern "C" fn(*mut c_void) -> u8 = self.func(slot::EXCEPTION_CHECK);
            if check(self.0) != 0 {
                let clear: unsafe extern "C" fn(*mut c_void) = self.func(slot::EXCEPTION_CLEAR);
                clear(self.0);
            }
        }
    }

    /// `ExceptionOccurred` + `ExceptionDescribe` + `ExceptionClear`.
    pub fn describe_exception(&self) {
        unsafe {
            let occurred: unsafe extern "C" fn(*mut c_void) -> JObject =
                self.func(slot::EXCEPTION_OCCURRED);
            if occurred(self.0).is_null() {
                return;
            }
            let describe: unsafe extern "C" fn(*mut c_void) = self.func(slot::EXCEPTION_DESCRIBE);
            describe(self.0);
            let clear: unsafe extern "C" fn(*mut c_void) = self.func(slot::EXCEPTION_CLEAR);
            clear(self.0);
        }
    }

    /// Returns `true` when no exception is pending (and logs it otherwise).
    pub fn exception_check(&self) -> bool {
        unsafe {
            let check: unsafe extern "C" fn(*mut c_void) -> u8 = self.func(slot::EXCEPTION_CHECK);
            if check(self.0) == 0 {
                return true;
            }
            let describe: unsafe extern "C" fn(*mut c_void) = self.func(slot::EXCEPTION_DESCRIBE);
            describe(self.0);
            let clear: unsafe extern "C" fn(*mut c_void) = self.func(slot::EXCEPTION_CLEAR);
            clear(self.0);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jvalue_is_8_bytes() {
        assert_eq!(std::mem::size_of::<JValue>(), 8);
    }

    #[test]
    fn slot_numbers_match_the_specification() {
        // Anchors from the JNI specification's table order. Note that only the
        // `Call*Method` families have `V`/`A` variants; field accessors do not,
        // which is why `GetStaticMethodID` is 113 and not 149.
        assert_eq!(slot::GET_VERSION, 4);
        assert_eq!(slot::FIND_CLASS, 6);
        assert_eq!(slot::IS_SAME_OBJECT, 24);
        assert_eq!(slot::GET_METHOD_ID, 33);
        assert_eq!(slot::GET_STATIC_METHOD_ID, 113);
        assert_eq!(slot::CALL_STATIC_VOID_METHOD_A, 143);
        assert_eq!(slot::SET_STATIC_OBJECT_FIELD, 154);
        assert_eq!(slot::GET_STATIC_BOOLEAN_FIELD, 146);
        assert_eq!(slot::NEW_STRING_UTF, 167);
        assert_eq!(slot::EXCEPTION_CHECK, 228);
    }
}
