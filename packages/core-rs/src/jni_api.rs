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
