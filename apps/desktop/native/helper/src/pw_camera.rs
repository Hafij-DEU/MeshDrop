//! The PipeWire camera ("<phone> camera (MeshDrop)"): a Video/Source node apps pick like any webcam,
//! the one gst-launch's pipewiresink provided before. Frames are packed YUYV of one fixed size.

use anyhow::{anyhow, Result};
use pipewire as pw;
use pw::spa;
use pw::spa::pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value};
use pw::spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Rectangle};
use std::sync::{Arc, Mutex};

pub(crate) type Latest = Arc<Mutex<Option<Arc<Vec<u8>>>>>;

/// Starts the node on its own thread; send `()` on the returned channel after each new frame.
pub(crate) fn spawn(node: String, description: String, width: u32, height: u32, latest: Latest) -> pw::channel::Sender<()> {
    let (tx, rx) = pw::channel::channel::<()>();
    std::thread::spawn(move || {
        if let Err(e) = serve(&node, &description, width, height, latest, rx) {
            eprintln!("pipewire camera: {e}");
        }
    });
    tx
}

fn bytes(value: Value) -> Vec<u8> {
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &value).map(|(c, _)| c.into_inner()).unwrap_or_default()
}

fn prop(key: u32, value: Value) -> Property {
    Property { key, flags: PropertyFlags::empty(), value }
}

fn format(width: u32, height: u32) -> Vec<u8> {
    use spa::param::format::{FormatProperties as F, MediaSubtype, MediaType};
    bytes(Value::Object(Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: vec![
            prop(F::MediaType.as_raw(), Value::Id(spa::utils::Id(MediaType::Video.as_raw()))),
            prop(F::MediaSubtype.as_raw(), Value::Id(spa::utils::Id(MediaSubtype::Raw.as_raw()))),
            prop(F::VideoFormat.as_raw(), Value::Id(spa::utils::Id(spa::param::video::VideoFormat::YUY2.as_raw()))),
            prop(F::VideoSize.as_raw(), Value::Rectangle(Rectangle { width, height })),
            prop(
                F::VideoFramerate.as_raw(),
                Value::Choice(ChoiceValue::Fraction(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range { default: Fraction { num: 30, denom: 1 }, min: Fraction { num: 0, denom: 1 }, max: Fraction { num: 60, denom: 1 } },
                ))),
            ),
        ],
    }))
}

fn buffers(size: u32, stride: u32) -> Vec<u8> {
    use spa::sys::*;
    bytes(Value::Object(Object {
        type_: SPA_TYPE_OBJECT_ParamBuffers,
        id: SPA_PARAM_Buffers,
        properties: vec![
            prop(SPA_PARAM_BUFFERS_buffers, Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), ChoiceEnum::Range { default: 4, min: 2, max: 8 })))),
            prop(SPA_PARAM_BUFFERS_blocks, Value::Int(1)),
            prop(SPA_PARAM_BUFFERS_size, Value::Int(size as i32)),
            prop(SPA_PARAM_BUFFERS_stride, Value::Int(stride as i32)),
            prop(SPA_PARAM_BUFFERS_dataType, Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), ChoiceEnum::Flags { default: 1 << SPA_DATA_MemPtr, flags: vec![1 << SPA_DATA_MemPtr, 1 << SPA_DATA_MemFd] })))),
        ],
    }))
}

/// Asks for a header on each buffer: its time and number (apps such as GNOME Camera pace frames by it).
fn header_meta() -> Vec<u8> {
    use spa::sys::*;
    bytes(Value::Object(Object {
        type_: SPA_TYPE_OBJECT_ParamMeta,
        id: SPA_PARAM_Meta,
        properties: vec![
            prop(SPA_PARAM_META_type, Value::Id(spa::utils::Id(SPA_META_Header))),
            prop(SPA_PARAM_META_size, Value::Int(std::mem::size_of::<spa_meta_header>() as i32)),
        ],
    }))
}

fn monotonic_ns() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec * 1_000_000_000 + ts.tv_nsec
}

fn serve(node: &str, description: &str, width: u32, height: u32, latest: Latest, rx: pw::channel::Receiver<()>) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let stream = pw::stream::StreamRc::new(
        core,
        node,
        pw::properties::properties! {
            *pw::keys::MEDIA_CLASS => "Video/Source",
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_ROLE => "Camera",
            *pw::keys::NODE_NAME => node,
            *pw::keys::NODE_DESCRIPTION => description,
        },
    )?;
    let stride = width * 2;
    let size = stride * height;
    let _listener = stream
        .add_local_listener_with_user_data((latest, 0u64))
        .param_changed(move |stream, _, id, param| {
            if id == spa::param::ParamType::Format.as_raw() && param.is_some() {
                let (b, m) = (buffers(size, stride), header_meta());
                if let (Some(b), Some(m)) = (Pod::from_bytes(&b), Pod::from_bytes(&m)) {
                    let _ = stream.update_params(&mut [b, m]);
                }
            }
        })
        .process(move |stream, state: &mut (Latest, u64)| {
            // the raw buffer: the header meta is not reachable through pipewire-rs for writing
            unsafe {
                let raw = pw::sys::pw_stream_dequeue_buffer(stream.as_raw_ptr());
                if raw.is_null() {
                    return;
                }
                let buf = (*raw).buffer;
                let frame = state.0.lock().ok().and_then(|f| f.clone());
                let mut n = 0u32;
                if (*buf).n_datas > 0 {
                    let d = &mut *(*buf).datas;
                    if let (Some(frame), false) = (frame, d.data.is_null()) {
                        n = (frame.len() as u32).min(d.maxsize);
                        std::ptr::copy_nonoverlapping(frame.as_ptr(), d.data as *mut u8, n as usize);
                    }
                    let c = &mut *d.chunk;
                    c.offset = 0;
                    c.stride = stride as i32;
                    c.size = n;
                }
                let h = spa::sys::spa_buffer_find_meta_data(buf, spa::sys::SPA_META_Header, std::mem::size_of::<spa::sys::spa_meta_header>()) as *mut spa::sys::spa_meta_header;
                if !h.is_null() {
                    (*h).flags = 0;
                    (*h).offset = 0;
                    (*h).pts = monotonic_ns();
                    (*h).dts_offset = 0;
                    (*h).seq = state.1;
                }
                state.1 += 1;
                pw::sys::pw_stream_queue_buffer(stream.as_raw_ptr(), raw);
            }
        })
        .register()?;
    let f = format(width, height);
    let mut params = [Pod::from_bytes(&f).ok_or_else(|| anyhow!("format"))?];
    stream.connect(spa::utils::Direction::Output, None, pw::stream::StreamFlags::DRIVER | pw::stream::StreamFlags::MAP_BUFFERS, &mut params)?;
    let trigger = stream.clone();
    let _attached = rx.attach(mainloop.loop_(), move |()| {
        let _ = trigger.trigger_process();
    });
    mainloop.run();
    Ok(())
}
