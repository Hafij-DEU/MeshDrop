//! JNI boundary for the Android app: `io.github.hafijbge.meshdrop.engine.rust.RustCore.call(String)`
//! takes the same JSON requests as the desktop addon's `call` and answers {ok, value} or {ok, error}.
//! Calls may block (they run on the caller's thread); the Java side never calls from the UI thread.

use jni::objects::{JClass, JString};
use jni::sys::jstring;
use jni::JNIEnv;

#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_engine_rust_RustCore_call<'l>(mut env: JNIEnv<'l>, _class: JClass<'l>, request: JString<'l>) -> jstring {
    let response = crate::reply(|| {
        let req: String = env.get_string(&request).map_err(|e| anyhow::anyhow!("cannot read core request: {e}"))?.into();
        crate::dispatch(&serde_json::from_str(&req).map_err(|e| anyhow::anyhow!("core request is not JSON: {e}"))?)
    });
    env.new_string(response).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

/// `RustCore.listen()`: from now on, engine events and the core's requests (`{handle, event}`,
/// `{handle, request}`, `{lane, ...}`) go to the static `RustCore.onCore(String)`. The class is kept
/// as a global reference: a thread the core started cannot look up app classes on Android.
#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_engine_rust_RustCore_listen<'l>(env: JNIEnv<'l>, class: JClass<'l>) {
    let (Ok(vm), Ok(cls)) = (env.get_java_vm(), env.new_global_ref(&class)) else { return };
    let vm = std::sync::Arc::new(vm);
    crate::engine_api::set_event_sink(Some(std::sync::Arc::new(move |v: serde_json::Value| {
        let Ok(mut env) = vm.attach_current_thread_as_daemon() else { return };
        let Ok(text) = env.new_string(v.to_string()) else { return };
        let c: &JClass = cls.as_obj().into();
        if env.call_static_method(c, "onCore", "(Ljava/lang/String;)V", &[(&text).into()]).is_err() {
            let _ = env.exception_clear();
        }
        let _ = env.delete_local_ref(text);
    })));
}
