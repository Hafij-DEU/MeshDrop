//! The phone camera (NDK Camera2, JPEG frames) and microphone (AAudio) for "Phone as webcam".
//! Replaces the capture half of MediaCast.java: Java keeps the permissions, the foreground service
//! and the stream to the PC; it asks Rust for each JPEG frame and each block of microphone samples.
//!
//! JNI (class io.github.hafijbge.meshdrop.NativeEngine):
//!   long   nativeCamOpen(boolean back, int width, int height, int quality)
//!   byte[] nativeCamFrame(long cam, int timeoutMs)   newest frame, or null when none came in time
//!   void   nativeCamClose(long cam)
//!   long   nativeMicOpen(int rate)
//!   int    nativeMicRead(long mic, byte[] buffer)     bytes of s16le mono read (blocks up to 200 ms)
//!   void   nativeMicClose(long mic)
//! Failures throw java.io.IOException; a camera another app holds throws CameraTakenException.

use jni::objects::{JByteArray, JClass};
use jni::sys::{jboolean, jbyteArray, jint, jlong};
use jni::JNIEnv;
use ndk::audio::{AudioDirection, AudioFormat, AudioInputPreset, AudioPerformanceMode, AudioStream, AudioStreamBuilder};
use ndk_sys as ffi;
use std::ffi::{c_void, CStr, CString};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

#[link(name = "camera2ndk")]
extern "C" {}

#[link(name = "mediandk")]
extern "C" {}

const TAKEN: &str = "io/github/hafijbge/meshdrop/engine/app/CameraTakenException";

/// Why a call failed: an ordinary error, or the camera is held by another app (it may come back).
pub(crate) enum Failure {
    Io(String),
    Taken,
}

fn throw(env: &mut JNIEnv, failure: Failure) {
    let _ = match failure {
        Failure::Io(message) => env.throw_new("java/io/IOException", message),
        // CameraTakenException has only a no-argument constructor
        Failure::Taken => env.find_class(TAKEN).and_then(|class| env.new_object(class, "()V", &[])).and_then(|e| env.throw(jni::objects::JThrowable::from(e))),
    };
}

// camera_status_t values the NDK documents (ACAMERA_ERROR_BASE = -10000)
const CAMERA_DISCONNECTED: i32 = -10002;
const CAMERA_IN_USE: i32 = -10010;
const MAX_CAMERA_IN_USE: i32 = -10011;
// ACameraDevice onError codes
const ERROR_CAMERA_IN_USE: i32 = 1;
const ERROR_MAX_CAMERAS_IN_USE: i32 = 2;

pub(crate) fn status_failure(status: i32, what: &str) -> Failure {
    match status {
        CAMERA_DISCONNECTED | CAMERA_IN_USE | MAX_CAMERA_IN_USE => Failure::Taken,
        _ => Failure::Io(format!("{what} ({status})")),
    }
}

/// The device's state after it opened: 0 fine, -1 disconnected, else the onError code.
struct DeviceState {
    lost: AtomicBool,
    error: AtomicI32,
}

unsafe extern "C" fn device_lost(context: *mut c_void, _device: *mut ffi::ACameraDevice) {
    (*context.cast::<DeviceState>()).lost.store(true, Ordering::SeqCst);
}

unsafe extern "C" fn device_error(context: *mut c_void, _device: *mut ffi::ACameraDevice, error: std::os::raw::c_int) {
    let state = &*context.cast::<DeviceState>();
    state.error.store(error, Ordering::SeqCst);
    state.lost.store(true, Ordering::SeqCst);
}

unsafe extern "C" fn session_state(_context: *mut c_void, _session: *mut ffi::ACameraCaptureSession) {}

struct Camera {
    manager: *mut ffi::ACameraManager,
    device: *mut ffi::ACameraDevice,
    reader: *mut ffi::AImageReader,
    container: *mut ffi::ACaptureSessionOutputContainer,
    output: *mut ffi::ACaptureSessionOutput,
    target: *mut ffi::ACameraOutputTarget,
    request: *mut ffi::ACaptureRequest,
    session: *mut ffi::ACameraCaptureSession,
    state: Box<DeviceState>,
}

fn check(status: ffi::camera_status_t, what: &str) -> Result<(), Failure> {
    if status.0 == 0 {
        Ok(())
    } else {
        Err(status_failure(status.0, what))
    }
}

impl Camera {
    fn open(back: bool, width: i32, height: i32, quality: u8) -> Result<Camera, Failure> {
        let mut camera = Camera {
            manager: unsafe { ffi::ACameraManager_create() },
            device: null_mut(),
            reader: null_mut(),
            container: null_mut(),
            output: null_mut(),
            target: null_mut(),
            request: null_mut(),
            session: null_mut(),
            state: Box::new(DeviceState { lost: AtomicBool::new(false), error: AtomicI32::new(0) }),
        };
        if camera.manager.is_null() {
            return Err(Failure::Io("The camera is not available.".into()));
        }
        let id = camera.pick(back)?;
        unsafe {
            if ffi::AImageReader_new(width, height, ffi::AIMAGE_FORMATS::AIMAGE_FORMAT_JPEG.0 as i32, 3, &mut camera.reader).0 != 0 {
                return Err(Failure::Io("The camera could not start.".into()));
            }
            let mut window = null_mut();
            if ffi::AImageReader_getWindow(camera.reader, &mut window).0 != 0 {
                return Err(Failure::Io("The camera could not start.".into()));
            }
            let mut callbacks = ffi::ACameraDevice_StateCallbacks {
                context: (&*camera.state as *const DeviceState).cast_mut().cast(),
                onDisconnected: Some(device_lost),
                onError: Some(device_error),
            };
            check(ffi::ACameraManager_openCamera(camera.manager, id.as_ptr(), &mut callbacks, &mut camera.device), "The camera is not available.")?;
            let setup = "The camera could not start.";
            check(ffi::ACaptureSessionOutputContainer_create(&mut camera.container), setup)?;
            check(ffi::ACaptureSessionOutput_create(window.cast(), &mut camera.output), setup)?;
            check(ffi::ACaptureSessionOutputContainer_add(camera.container, camera.output), setup)?;
            check(ffi::ACameraOutputTarget_create(window.cast(), &mut camera.target), setup)?;
            check(ffi::ACameraDevice_createCaptureRequest(camera.device, ffi::ACameraDevice_request_template::TEMPLATE_RECORD, &mut camera.request), setup)?;
            check(ffi::ACaptureRequest_addTarget(camera.request, camera.target), setup)?;
            let _ = ffi::ACaptureRequest_setEntry_u8(camera.request, ffi::acamera_metadata_tag::ACAMERA_JPEG_QUALITY.0, 1, &quality);
            let session_callbacks = ffi::ACameraCaptureSession_stateCallbacks {
                context: null_mut(),
                onClosed: Some(session_state),
                onReady: Some(session_state),
                onActive: Some(session_state),
            };
            check(ffi::ACameraDevice_createCaptureSession(camera.device, camera.container, &session_callbacks, &mut camera.session), setup)?;
            let mut requests = [camera.request];
            check(ffi::ACameraCaptureSession_setRepeatingRequest(camera.session, null_mut(), 1, requests.as_mut_ptr(), null_mut()), "The camera stopped.")?;
        }
        Ok(camera)
    }

    /// The camera facing the wanted way, else the first one (as MediaCast.java chose).
    fn pick(&self, back: bool) -> Result<CString, Failure> {
        unsafe {
            let mut list = null_mut();
            check(ffi::ACameraManager_getCameraIdList(self.manager, &mut list), "The camera is not available.")?;
            let ids: Vec<CString> = (0..(*list).numCameras as usize).map(|i| CStr::from_ptr(*(*list).cameraIds.add(i)).to_owned()).collect();
            ffi::ACameraManager_deleteCameraIdList(list);
            if ids.is_empty() {
                return Err(Failure::Io("This device has no camera.".into()));
            }
            // ACAMERA_LENS_FACING: 0 front, 1 back
            let want = u8::from(back);
            for id in &ids {
                let mut meta = null_mut();
                if ffi::ACameraManager_getCameraCharacteristics(self.manager, id.as_ptr(), &mut meta).0 != 0 {
                    continue;
                }
                let mut entry: ffi::ACameraMetadata_const_entry = std::mem::zeroed();
                let found = ffi::ACameraMetadata_getConstEntry(meta, ffi::acamera_metadata_tag::ACAMERA_LENS_FACING.0, &mut entry).0 == 0
                    && entry.count > 0
                    && *entry.data.u8_ == want;
                ffi::ACameraMetadata_free(meta);
                if found {
                    return Ok(id.clone());
                }
            }
            Ok(ids[0].clone())
        }
    }

    /// The device went away after it opened: face unlock or another app took it, or it failed.
    fn lost(&self) -> Option<Failure> {
        if !self.state.lost.load(Ordering::SeqCst) {
            return None;
        }
        Some(match self.state.error.load(Ordering::SeqCst) {
            0 | ERROR_CAMERA_IN_USE | ERROR_MAX_CAMERAS_IN_USE => Failure::Taken,
            code => Failure::Io(format!("The camera is not available ({code}).")),
        })
    }

    fn latest(&self) -> Option<Vec<u8>> {
        unsafe {
            let mut image = null_mut();
            if ffi::AImageReader_acquireLatestImage(self.reader, &mut image).0 != 0 || image.is_null() {
                return None;
            }
            let mut data = null_mut();
            let mut length = 0;
            let ok = ffi::AImage_getPlaneData(image, 0, &mut data, &mut length).0 == 0 && !data.is_null() && length > 0;
            let bytes = ok.then(|| std::slice::from_raw_parts(data, length as usize).to_vec());
            ffi::AImage_delete(image);
            bytes
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        unsafe {
            if !self.session.is_null() {
                ffi::ACameraCaptureSession_stopRepeating(self.session);
                ffi::ACameraCaptureSession_close(self.session);
            }
            if !self.request.is_null() {
                ffi::ACaptureRequest_free(self.request);
            }
            if !self.target.is_null() {
                ffi::ACameraOutputTarget_free(self.target);
            }
            if !self.container.is_null() {
                ffi::ACaptureSessionOutputContainer_free(self.container);
            }
            if !self.output.is_null() {
                ffi::ACaptureSessionOutput_free(self.output);
            }
            if !self.device.is_null() {
                ffi::ACameraDevice_close(self.device);
            }
            if !self.reader.is_null() {
                ffi::AImageReader_delete(self.reader);
            }
            ffi::ACameraManager_delete(self.manager);
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_NativeEngine_nativeCamOpen(
    mut env: JNIEnv,
    _class: JClass,
    back: jboolean,
    width: jint,
    height: jint,
    quality: jint,
) -> jlong {
    match Camera::open(back != 0, width, height, quality.clamp(1, 100) as u8) {
        Ok(camera) => Box::into_raw(Box::new(camera)) as jlong,
        Err(failure) => {
            throw(&mut env, failure);
            0
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_NativeEngine_nativeCamFrame(mut env: JNIEnv, _class: JClass, cam: jlong, timeout_ms: jint) -> jbyteArray {
    let Some(camera) = (unsafe { (cam as *const Camera).as_ref() }) else {
        throw(&mut env, Failure::Io("The camera stopped.".into()));
        return null_mut();
    };
    let until = Instant::now() + Duration::from_millis(timeout_ms.max(0) as u64);
    loop {
        if let Some(failure) = camera.lost() {
            throw(&mut env, failure);
            return null_mut();
        }
        if let Some(jpeg) = camera.latest() {
            return env.byte_array_from_slice(&jpeg).map(|a| a.into_raw()).unwrap_or(null_mut());
        }
        if Instant::now() >= until {
            return null_mut();
        }
        std::thread::sleep(Duration::from_millis(8));
    }
}

#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_NativeEngine_nativeCamClose(_env: JNIEnv, _class: JClass, cam: jlong) {
    if cam != 0 {
        drop(unsafe { Box::from_raw(cam as *mut Camera) });
    }
}

#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_NativeEngine_nativeMicOpen(mut env: JNIEnv, _class: JClass, rate: jint) -> jlong {
    let opened = AudioStreamBuilder::new()
        .and_then(|b| {
            b.direction(AudioDirection::Input)
                .sample_rate(rate)
                .channel_count(1)
                .format(AudioFormat::PCM_I16)
                .input_preset(AudioInputPreset::VoiceCommunication)
                .performance_mode(AudioPerformanceMode::LowLatency)
                .open_stream()
        })
        .and_then(|stream| stream.request_start().map(|_| stream));
    match opened {
        Ok(stream) => Box::into_raw(Box::new(stream)) as jlong,
        Err(_) => {
            throw(&mut env, Failure::Io("The microphone is busy.".into()));
            0
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_NativeEngine_nativeMicRead(mut env: JNIEnv, _class: JClass, mic: jlong, buffer: JByteArray) -> jint {
    let Some(stream) = (unsafe { (mic as *const AudioStream).as_ref() }) else {
        throw(&mut env, Failure::Io("microphone error -1".into()));
        return -1;
    };
    let Ok(capacity) = env.get_array_length(&buffer) else { return -1 };
    let mut samples = vec![0i16; capacity as usize / 2];
    match unsafe { stream.read(samples.as_mut_ptr().cast::<c_void>(), samples.len() as i32, 200_000_000) } {
        Ok(frames) => {
            let bytes: Vec<i8> = samples[..frames as usize].iter().flat_map(|s| s.to_le_bytes()).map(|b| b as i8).collect();
            if env.set_byte_array_region(&buffer, 0, &bytes).is_err() {
                return -1;
            }
            bytes.len() as jint
        }
        Err(e) => {
            throw(&mut env, Failure::Io(format!("microphone error {e}")));
            -1
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_io_github_hafijbge_meshdrop_NativeEngine_nativeMicClose(_env: JNIEnv, _class: JClass, mic: jlong) {
    if mic != 0 {
        let stream = unsafe { Box::from_raw(mic as *mut AudioStream) };
        let _ = stream.request_stop();
    }
}
