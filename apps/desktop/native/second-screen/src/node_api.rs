//! The stable Node-API boundary between Electron and the in-process engine.

use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{backend, server, state};

static HOST: Mutex<Option<Arc<state::Shared>>> = Mutex::new(None);

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Options {
    mode: Option<String>,
    monitor: Option<String>,
    fps: Option<u32>,
    bitrate: Option<u32>,
    scale: Option<f32>,
    usb: Option<bool>,
    wifi: Option<bool>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
enum Request {
    Start {
        home: PathBuf,
        options: Options,
    },
    Stop,
    Status,
    Monitors,
    ToggleMode,
    Disconnect,
    Pair {
        id: String,
        decision: state::PairingDecision,
    },
}

fn settings(home: &std::path::Path, options: Options) -> Result<state::Settings> {
    let mut settings = state::Settings::load(home)?;
    settings.mode = match options.mode.as_deref() {
        None | Some("extend") => backend::Mode::Extend,
        Some("mirror") => backend::Mode::Mirror,
        _ => bail!("Unknown second-screen mode"),
    };
    settings.monitor = options.monitor.filter(|s| !s.is_empty());
    settings.fps = options.fps.unwrap_or(settings.fps).clamp(5, 120);
    settings.bitrate_mbps = options
        .bitrate
        .unwrap_or(settings.bitrate_mbps)
        .clamp(1, 200);
    settings.scale = options.scale.unwrap_or(settings.scale).clamp(0.25, 4.0);
    settings.usb = options.usb.unwrap_or(settings.usb);
    settings.wifi = options.wifi.unwrap_or(settings.wifi);
    if !settings.usb && !settings.wifi {
        bail!("Enable Wi-Fi or USB for Second screen");
    }
    Ok(settings)
}

fn dispatch(request: Request) -> Result<Value> {
    let mut slot = HOST
        .lock()
        .map_err(|_| anyhow::anyhow!("Second-screen engine stopped unexpectedly"))?;
    match request {
        Request::Monitors => return Ok(json!(backend::list_monitors()?)),
        Request::Start { home, options } => {
            if !home.is_absolute() {
                bail!("Invalid Reefora Drop profile");
            }
            let home = home.join("second-screen");
            let settings = settings(&home, options)?;
            if let Some(current) = slot.take() {
                current.stop();
            }
            *slot = Some(server::start(&home, settings)?);
        }
        Request::Stop => {
            if let Some(current) = slot.take() {
                current.stop();
            }
        }
        Request::Status => {
            let Some(host) = slot.as_ref() else {
                return Ok(json!({ "running": false }));
            };
            let status = host.status();
            let mut view = json!({ "running": !host.is_stopped(), "code": host.code });
            if let Some(request) = &status.pairing {
                view["pairing"] = json!(request);
            }
            if let Some(viewer) = &status.viewer {
                view["connected"] = json!(viewer.name);
            }
            if let Some(error) = &status.error {
                view["error"] = json!(error);
            }
            return Ok(view);
        }
        Request::ToggleMode => {
            let host = slot.as_ref().context("Second screen is off")?;
            {
                let mut settings = host.settings.lock().unwrap();
                settings.mode = match settings.mode {
                    backend::Mode::Extend => backend::Mode::Mirror,
                    backend::Mode::Mirror => backend::Mode::Extend,
                };
            }
            host.disconnect();
        }
        Request::Disconnect => slot.as_ref().context("Second screen is off")?.disconnect(),
        Request::Pair { id, decision } => {
            let host = slot.as_ref().context("Second screen is off")?;
            if !host.answer_pairing(&id, decision) {
                bail!("This pairing request has expired");
            }
        }
    }
    Ok(Value::Null)
}

type Env = *mut c_void;
type JsValue = *mut c_void;
type CallbackInfo = *mut c_void;
type NapiStatus = i32;

extern "C" {
    fn napi_get_cb_info(
        env: Env,
        info: CallbackInfo,
        argc: *mut usize,
        argv: *mut JsValue,
        this: *mut JsValue,
        data: *mut *mut c_void,
    ) -> NapiStatus;
    fn napi_get_value_string_utf8(
        env: Env,
        value: JsValue,
        buf: *mut c_char,
        size: usize,
        read: *mut usize,
    ) -> NapiStatus;
    fn napi_create_string_utf8(
        env: Env,
        text: *const c_char,
        size: usize,
        result: *mut JsValue,
    ) -> NapiStatus;
    fn napi_create_function(
        env: Env,
        name: *const c_char,
        len: usize,
        cb: extern "C" fn(Env, CallbackInfo) -> JsValue,
        data: *mut c_void,
        out: *mut JsValue,
    ) -> NapiStatus;
    fn napi_set_named_property(
        env: Env,
        target: JsValue,
        name: *const c_char,
        value: JsValue,
    ) -> NapiStatus;
}

fn reply(operation: impl FnOnce() -> Result<Value>) -> String {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation)) {
        Ok(Ok(value)) => json!({ "ok": true, "value": value }),
        Ok(Err(error)) => json!({ "ok": false, "error": format!("{error:#}") }),
        Err(_) => json!({ "ok": false, "error": "Second-screen engine stopped unexpectedly." }),
    }
    .to_string()
}

extern "C" fn invoke(env: Env, info: CallbackInfo) -> JsValue {
    let response = reply(|| {
        let mut argc = 1;
        let mut value = ptr::null_mut();
        let mut size = 0;
        // Node-API owns env/info/value for the duration of this callback.
        unsafe {
            if napi_get_cb_info(
                env,
                info,
                &mut argc,
                &mut value,
                ptr::null_mut(),
                ptr::null_mut(),
            ) != 0
                || argc != 1
                || napi_get_value_string_utf8(env, value, ptr::null_mut(), 0, &mut size) != 0
                || size > 32_768
            {
                bail!("Invalid second-screen request");
            }
            let mut input = vec![0u8; size + 1];
            let mut read = 0;
            if napi_get_value_string_utf8(
                env,
                value,
                input.as_mut_ptr().cast(),
                input.len(),
                &mut read,
            ) != 0
                || read != size
            {
                bail!("Cannot read second-screen request");
            }
            dispatch(
                serde_json::from_slice(&input[..read]).context("invalid second-screen request")?,
            )
        }
    });
    let mut result = ptr::null_mut();
    // Node copies the JSON string before returning.
    unsafe { napi_create_string_utf8(env, response.as_ptr().cast(), response.len(), &mut result) };
    result
}

#[no_mangle]
pub extern "C" fn napi_register_module_v1(env: Env, exports: JsValue) -> JsValue {
    let mut function = ptr::null_mut();
    let name = c"dispatch";
    // The exports object and callback are registered for this Node environment.
    unsafe {
        if napi_create_function(
            env,
            name.as_ptr(),
            8,
            invoke,
            ptr::null_mut(),
            &mut function,
        ) == 0
            && napi_set_named_property(env, exports, name.as_ptr(), function) == 0
        {
            exports
        } else {
            ptr::null_mut()
        }
    }
}
