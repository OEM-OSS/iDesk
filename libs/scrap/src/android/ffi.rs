use jni::objects::JByteBuffer;
use jni::objects::JString;
use jni::objects::JValue;
use jni::sys::jboolean;
use jni::JNIEnv;
use jni::{
    objects::{GlobalRef, JClass, JObject},
    strings::JNIString,
    JavaVM,
};

use base::message_proto::MultiClipboards;
use hbb_common::protobuf::Message;
use jni::errors::{Error as JniError, Result as JniResult};
use lazy_static::lazy_static;
use serde::Deserialize;
use std::ops::Not;
use std::os::raw::c_void;
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

static JVM: OnceLock<JavaVM> = OnceLock::new();

lazy_static! {
    static ref MAIN_SERVICE_CTX: RwLock<Option<GlobalRef>> = RwLock::new(None); // MainService -> video service / audio service / info
    static ref APPLICATION_CONTEXT: RwLock<Option<GlobalRef>> = RwLock::new(None);
    static ref VIDEO_RAW: Mutex<FrameRaw> = Mutex::new(FrameRaw::new("video", MAX_VIDEO_FRAME_TIMEOUT));
    static ref AUDIO_RAW: Mutex<FrameRaw> = Mutex::new(FrameRaw::new("audio", MAX_AUDIO_FRAME_TIMEOUT));
    static ref NDK_CONTEXT_INITED: Mutex<bool> = Default::default();
    static ref MEDIA_CODEC_INFOS: RwLock<Option<MediaCodecInfos>> = RwLock::new(None);
    static ref CLIPBOARD_MANAGER: RwLock<Option<GlobalRef>> = RwLock::new(None);
    static ref CLIPBOARDS_HOST: Mutex<Option<MultiClipboards>> = Mutex::new(None);
    static ref CLIPBOARDS_CLIENT: Mutex<Option<MultiClipboards>> = Mutex::new(None);
}

const MAX_VIDEO_FRAME_TIMEOUT: Duration = Duration::from_millis(100);
const MAX_AUDIO_FRAME_TIMEOUT: Duration = Duration::from_millis(1000);

struct FrameRaw {
    name: &'static str,
    data: Vec<u8>,
    ready: bool,
    last_update: Instant,
    timeout: Duration,
    enable: bool,
}

impl FrameRaw {
    fn new(name: &'static str, timeout: Duration) -> Self {
        FrameRaw {
            name,
            data: Vec::new(),
            ready: false,
            last_update: Instant::now(),
            timeout,
            enable: false,
        }
    }

    fn set_enable(&mut self, value: bool) {
        self.enable = value;
        self.ready = false;
        self.data = Vec::new();
    }

    fn update(&mut self, data: *mut u8, len: usize) {
        if self.enable.not() || data.is_null() || len == 0 {
            return;
        }
        let src = unsafe { std::slice::from_raw_parts(data, len) };
        self.data.clear();
        self.data.extend_from_slice(src);
        self.ready = true;
        self.last_update = Instant::now();
    }

    fn take<'a>(&mut self, dst: &mut Vec<u8>, last: &mut Vec<u8>) -> Option<()> {
        if self.enable.not() || !self.ready {
            return None;
        }
        if self.last_update.elapsed() > self.timeout {
            log::trace!("Failed to take {} raw,timeout!", self.name);
            return None;
        }
        self.ready = false;
        // Never true: `last` starts empty and only `would_block_if_equal` fills it. Left off on
        // purpose: Android sends a frame only when the screen recomposes, so repeats are rare.
        if last.len() == self.data.len() && crate::would_block_if_equal(last, &self.data).is_err()
        {
            return None;
        }
        std::mem::swap(dst, &mut self.data);
        Some(())
    }
}

pub fn get_video_raw<'a>(dst: &mut Vec<u8>, last: &mut Vec<u8>) -> Option<()> {
    VIDEO_RAW.lock().ok()?.take(dst, last)
}

pub fn get_audio_raw<'a>(dst: &mut Vec<u8>, last: &mut Vec<u8>) -> Option<()> {
    AUDIO_RAW.lock().ok()?.take(dst, last)
}

pub fn get_clipboards(client: bool) -> Option<MultiClipboards> {
    if client {
        CLIPBOARDS_CLIENT.lock().ok()?.take()
    } else {
        CLIPBOARDS_HOST.lock().ok()?.take()
    }
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_onVideoFrameUpdate(
    env: JNIEnv,
    _class: JClass,
    buffer: JObject,
) {
    let jb = JByteBuffer::from(buffer);
    if let Ok(data) = env.get_direct_buffer_address(&jb) {
        if let Ok(len) = env.get_direct_buffer_capacity(&jb) {
            VIDEO_RAW.lock().unwrap().update(data, len);
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_onAudioFrameUpdate(
    env: JNIEnv,
    _class: JClass,
    buffer: JObject,
) {
    let jb = JByteBuffer::from(buffer);
    if let Ok(data) = env.get_direct_buffer_address(&jb) {
        if let Ok(len) = env.get_direct_buffer_capacity(&jb) {
            AUDIO_RAW.lock().unwrap().update(data, len);
        }
    }
}

fn clipboard_update(data: &[u8]) -> Option<(bool, MultiClipboards)> {
    let (&side, payload) = data.split_first()?;
    if payload.is_empty() {
        return None;
    }
    Some((side == 1, MultiClipboards::parse_from_bytes(payload).ok()?))
}

#[test]
fn rejects_empty_truncated_and_malformed_clipboard_frames() {
    assert!(clipboard_update(&[]).is_none());
    assert!(clipboard_update(&[1]).is_none());
    assert!(clipboard_update(&[0, 0xff]).is_none());
    assert!(clipboard_update(&[1, 0x0a, 0]).unwrap().0);
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_onClipboardUpdate(
    env: JNIEnv,
    _class: JClass,
    buffer: JByteBuffer,
) {
    if let Ok(data) = env.get_direct_buffer_address(&buffer) {
        if let Ok(len) = env.get_direct_buffer_capacity(&buffer) {
            if data.is_null() || len < 2 {
                return;
            }
            let data = unsafe { std::slice::from_raw_parts(data, len) };
            if let Some((is_client, clips)) = clipboard_update(data) {
                if is_client {
                    *CLIPBOARDS_CLIENT.lock().unwrap() = Some(clips);
                } else {
                    *CLIPBOARDS_HOST.lock().unwrap() = Some(clips);
                }
            }
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_setFrameRawEnable(
    env: JNIEnv,
    _class: JClass,
    name: JString,
    value: jboolean,
) {
    let mut env = env;
    if let Ok(name) = env.get_string(&name) {
        let name: String = name.into();
        let value = value.eq(&1);
        if name.eq("video") {
            VIDEO_RAW.lock().unwrap().set_enable(value);
        } else if name.eq("audio") {
            AUDIO_RAW.lock().unwrap().set_enable(value);
        }
    };
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_init(env: JNIEnv, _class: JClass, ctx: JObject) {
    if ctx.is_null() {
        return;
    }
    if let Ok(context) = env.new_global_ref(ctx) {
        *MAIN_SERVICE_CTX.write().unwrap() = Some(context);
    }
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_releaseService(env: JNIEnv, _class: JClass, ctx: JObject) {
    let mut current = MAIN_SERVICE_CTX.write().unwrap();
    // An old service can finish after the replacement has registered.
    if current.as_ref().is_some_and(|service| {
        env.is_same_object(service.as_obj(), &ctx).unwrap_or(false)
    }) {
        *current = None;
    }
}

// Drop the read lock before calling back into Java. Only an in-flight call may
// keep the old global reference alive after releaseService.
fn main_service_context() -> Option<GlobalRef> {
    MAIN_SERVICE_CTX.read().unwrap().clone()
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_setClipboardManager(
    env: JNIEnv,
    _class: JClass,
    clipboard_manager: JObject,
) {
    log::debug!("ClipboardManager init from java");
    if let Ok(jvm) = env.get_java_vm() {
        let _ = JVM.set(jvm);
        if let Ok(manager) = env.new_global_ref(clipboard_manager) {
            let old = CLIPBOARD_MANAGER.write().unwrap().replace(manager);
            drop(old);
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
pub struct MediaCodecInfo {
    pub name: String,
    pub is_encoder: bool,
    #[serde(default)]
    pub hw: Option<bool>, // api 29+
    pub mime_type: String,
    pub surface: bool,
    pub nv12: bool,
    #[serde(default)]
    pub low_latency: Option<bool>, // api 30+, decoder
    pub min_bitrate: u32,
    pub max_bitrate: u32,
    pub min_width: usize,
    pub max_width: usize,
    pub min_height: usize,
    pub max_height: usize,
}

#[derive(Debug, Deserialize, Clone)]
pub struct MediaCodecInfos {
    pub version: usize,
    pub w: usize, // aligned
    pub h: usize, // aligned
    pub codecs: Vec<MediaCodecInfo>,
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_setCodecInfo(env: JNIEnv, _class: JClass, info: JString) {
    let mut env = env;
    if let Ok(info) = env.get_string(&info) {
        let info: String = info.into();
        if let Ok(infos) = serde_json::from_str::<MediaCodecInfos>(&info) {
            *MEDIA_CODEC_INFOS.write().unwrap() = Some(infos);
        }
    }
}

pub fn get_codec_info() -> Option<MediaCodecInfos> {
    MEDIA_CODEC_INFOS.read().unwrap().as_ref().cloned()
}

pub fn clear_codec_info() {
    *MEDIA_CODEC_INFOS.write().unwrap() = None;
}

// A Java exception must not survive a callback on a persistent native thread.
// Capture the result first, including errors from creating the local frame.
macro_rules! finish_callback {
    ($env:ident, $result:expr) => {{
        let result = $result;
        if $env.exception_check()? {
            $env.exception_clear()?;
        }
        result
    }};
}

#[test]
fn callback_clears_java_exceptions_before_propagating_the_result() -> JniResult<()> {
    struct Thread {
        pending: bool,
        clears: usize,
    }
    impl Thread {
        fn exception_check(&self) -> JniResult<bool> {
            Ok(self.pending)
        }

        fn exception_clear(&mut self) -> JniResult<()> {
            self.pending = false;
            self.clears += 1;
            Ok(())
        }
    }
    let mut env = Thread { pending: true, clears: 0 };
    let error: JniResult<()> = finish_callback!(env, Err(JniError::JavaException));
    assert!(matches!(error, Err(JniError::JavaException)));
    assert!(!env.pending);
    assert_eq!(finish_callback!(env, Ok::<_, JniError>("next"))?, "next");
    assert_eq!(env.clears, 1);
    env.pending = true;
    finish_callback!(env, Ok::<_, JniError>(()))?;
    assert_eq!(env.clears, 2);
    Ok(())
}

// another way to fix "reference table overflow" error caused by new_string and call_main_service_pointer_input frequently called
// is below, but here I change kind from string to int for performance
/*
        env.with_local_frame(10, || {
            let kind = env.new_string(kind)?;
            env.call_method(
                ctx,
                "rustPointerInput",
                "(Ljava/lang/String;III)V",
                &[
                    JValue::Object(&JObject::from(kind)),
                    JValue::Int(mask),
                    JValue::Int(x),
                    JValue::Int(y),
                ],
            )?;
            Ok(JObject::null())
        })?;
*/
pub fn call_main_service_pointer_input(kind: &str, mask: i32, x: i32, y: i32) -> JniResult<()> {
    if let (Some(jvm), Some(ctx)) = (
        JVM.get(),
        main_service_context(),
    ) {
        let mut env = jvm.attach_current_thread_as_daemon()?;
        let kind = if kind == "touch" { 0 } else { 1 };
        let result = env.call_method(
            &ctx,
            "rustPointerInput",
            "(IIII)V",
            &[
                JValue::Int(kind),
                JValue::Int(mask),
                JValue::Int(x),
                JValue::Int(y),
            ],
        ).map(|_| ());
        finish_callback!(env, result)
    } else {
        return Err(JniError::ThrowFailed(-1));
    }
}

pub fn call_main_service_key_event(data: &[u8]) -> JniResult<()> {
    if let (Some(jvm), Some(ctx)) = (
        JVM.get(),
        main_service_context(),
    ) {
        let mut env = jvm.attach_current_thread_as_daemon()?;
        // This thread remains attached across key events.
        let result = env.with_local_frame(2, |env| -> JniResult<()> {
            let data = env.byte_array_from_slice(data)?;
            env.call_method(
                &ctx,
                "rustKeyEventInput",
                "([B)V",
                &[JValue::Object(&JObject::from(data))],
            )?;
            Ok(())
        });
        finish_callback!(env, result)
    } else {
        return Err(JniError::ThrowFailed(-1));
    }
}

// The Java callback may replace the manager synchronously.
fn callback_target<T: Clone>(slot: &RwLock<Option<T>>) -> Option<T> {
    slot.read().unwrap().clone()
}

#[test]
fn clipboard_callback_keeps_a_snapshot_without_locking_replacement() {
    let slot = RwLock::new(Some(String::from("first")));
    let target = callback_target(&slot);
    *slot.try_write().unwrap() = Some(String::from("second"));
    assert_eq!(target.as_deref(), Some("first"));
    assert_eq!(callback_target(&slot).as_deref(), Some("second"));
}

fn _call_clipboard_manager<S, T>(name: S, sig: T, args: &[JValue]) -> JniResult<()>
where
    S: Into<JNIString>,
    T: Into<JNIString> + AsRef<str>,
{
    if let (Some(jvm), Some(cm)) = (
        JVM.get(),
        callback_target(&CLIPBOARD_MANAGER),
    ) {
        let mut env = jvm.attach_current_thread()?;
        let result = env.call_method(&cm, name, sig, args).map(|_| ());
        finish_callback!(env, result)
    } else {
        return Err(JniError::ThrowFailed(-1));
    }
}

pub fn call_clipboard_manager_update_clipboard(data: &[u8]) -> JniResult<()> {
    if let (Some(jvm), Some(cm)) = (
        JVM.get(),
        callback_target(&CLIPBOARD_MANAGER),
    ) {
        let mut env = jvm.attach_current_thread()?;
        let result = env.with_local_frame(2, |env| -> JniResult<()> {
            let data = env.byte_array_from_slice(data)?;
            env.call_method(
                &cm,
                "rustUpdateClipboard",
                "([B)V",
                &[JValue::Object(&JObject::from(data))],
            )?;
            Ok(())
        });
        finish_callback!(env, result)
    } else {
        return Err(JniError::ThrowFailed(-1));
    }
}

pub fn call_clipboard_manager_enable_client_clipboard(enable: bool) -> JniResult<()> {
    _call_clipboard_manager(
        "rustEnableClientClipboard",
        "(Z)V",
        &[JValue::Bool(jboolean::from(enable))],
    )
}

pub fn call_main_service_get_by_name(name: &str) -> JniResult<String> {
    if let (Some(jvm), Some(ctx)) = (
        JVM.get(),
        main_service_context(),
    ) {
        let mut env = jvm.attach_current_thread_as_daemon()?;
        let res = env.with_local_frame(10, |env| -> JniResult<String> {
            let name = env.new_string(name)?;
            let res = env
                .call_method(
                    &ctx,
                    "rustGetByName",
                    "(Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(&JObject::from(name))],
                )?
                .l()?;
            let res = JString::from(res);
            let res = env.get_string(&res)?;
            let res = res.to_string_lossy().to_string();
            Ok(res)
        });
        finish_callback!(env, res)
    } else {
        return Err(JniError::ThrowFailed(-1));
    }
}

pub fn call_main_service_set_by_name(
    name: &str,
    arg1: Option<&str>,
    arg2: Option<&str>,
) -> JniResult<()> {
    if let (Some(jvm), Some(ctx)) = (
        JVM.get(),
        main_service_context(),
    ) {
        let mut env = jvm.attach_current_thread_as_daemon()?;
        let result = env.with_local_frame(10, |env| -> JniResult<()> {
            let name = env.new_string(name)?;
            let arg1 = env.new_string(arg1.unwrap_or(""))?;
            let arg2 = env.new_string(arg2.unwrap_or(""))?;

            env.call_method(
                &ctx,
                "rustSetByName",
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
                &[
                    JValue::Object(&JObject::from(name)),
                    JValue::Object(&JObject::from(arg1)),
                    JValue::Object(&JObject::from(arg2)),
                ],
            )?;
            Ok(())
        });
        finish_callback!(env, result)
    } else {
        return Err(JniError::ThrowFailed(-1));
    }
}

// JNI_OnLoad has no Context. MainApplication replaces that placeholder once.
// NDK consumers must never keep a pointer into a destructible service.
fn init_ndk_context(java_vm: *mut c_void, context_jobject: *mut c_void) {
    let mut lock = NDK_CONTEXT_INITED.lock().unwrap();
    if *lock {
        unsafe {
            ndk_context::release_android_context();
        }
        *lock = false;
    }
    unsafe {
        ndk_context::initialize_android_context(java_vm, context_jobject);
        #[cfg(feature = "hwcodec")]
        hwcodec::android::ffmpeg_set_java_vm(java_vm);
    }
    *lock = true;
}

fn try_init_rustls_platform_verifier(env: &mut JNIEnv, context_jobject: *mut c_void) {
    use hbb_common::config::ANDROID_RUSTLS_PLATFORM_VERIFIER_INITIALIZED as INITIALIZED;
    use std::sync::atomic::Ordering;
    let initialized = INITIALIZED.load(Ordering::Relaxed);
    if !initialized {
        let ctx_for_rustls = unsafe { JObject::from_raw(context_jobject as jni::sys::jobject) };
        if let Err(e) =
            hbb_common::rustls_platform_verifier::android::init_hosted(env, ctx_for_rustls)
        {
            log::error!("Failed to initialize rustls-platform-verifier: {:?}", e);
        } else {
            INITIALIZED.store(true, Ordering::Relaxed);
            log::info!("rustls-platform-verifier initialized successfully");
        }
    }
}

// https://cjycode.com/flutter_rust_bridge/guides/how-to/ndk-init
#[no_mangle]
pub extern "C" fn JNI_OnLoad(vm: jni::JavaVM, res: *mut std::os::raw::c_void) -> jni::sys::jint {
    if let Ok(env) = vm.get_env() {
        let vm = vm.get_java_vm_pointer() as *mut std::os::raw::c_void;
        init_ndk_context(vm, res);
    }
    jni::JNIVersion::V6.into()
}

#[no_mangle]
pub extern "system" fn Java_ffi_FFI_onAppStart(mut env: JNIEnv, _class: JClass, ctx: JObject) {
    if ctx.is_null() {
        log::error!("application context is null");
        return;
    }
    if APPLICATION_CONTEXT.read().unwrap().is_some() {
        log::info!("application context already initialized");
        return;
    }
    if let Ok(jvm) = env.get_java_vm() {
        if let Ok(context) = env.new_global_ref(ctx) {
            let java_vm = jvm.get_java_vm_pointer() as *mut c_void;
            let context_jobject = context.as_obj().as_raw() as *mut c_void;
            *APPLICATION_CONTEXT.write().unwrap() = Some(context);
            let _ = JVM.set(jvm);
            init_ndk_context(java_vm, context_jobject);
            if let Err(error) = base::fs::android::initialize(call_document_storage) {
                log::error!("Unable to initialize document storage: {}", error);
            }
            try_init_rustls_platform_verifier(&mut env, context_jobject);
        }
    }
}

fn call_document_storage(request: &str) -> hbb_common::ResultType<String> {
    use hbb_common::anyhow::anyhow;

    const LOCAL_REFS: i32 = 4;
    let context = APPLICATION_CONTEXT
        .read()
        .unwrap()
        .clone()
        .ok_or(anyhow!("Android application context is unavailable"))?;
    let jvm = JVM.get().ok_or(anyhow!("Android VM is unavailable"))?;
    let mut env = jvm.attach_current_thread_as_daemon()?;
    let result = env.with_local_frame(LOCAL_REFS, |env| -> JniResult<String> {
        let request = env.new_string(request)?;
        let value = env
            .call_method(
                &context,
                "rustDocumentStorage",
                "(Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(&JObject::from(request))],
            )?
            .l()?;
        let value = JString::from(value);
        let value = env.get_string(&value)?;
        Ok(value.into())
    });
    Ok(finish_callback!(env, result)?)
}
