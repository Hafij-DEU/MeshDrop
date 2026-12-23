//! MeshDrop's Linux desktop helpers, in Rust. Each subcommand keeps the stdin/stdout contract of
//! the helper it replaces:
//!
//! - `camera-sink --device /dev/videoN [--mirror] [--rotate 90|180|270]`: back-to-back JPEG frames
//!   on stdin become the "MeshDrop camera" v4l2loopback webcam (was a gst-launch-1.0 pipeline).
//! - `phone-media`: the phone's playback as an MPRIS media player on the session bus (was
//!   meshdrop-phone-media.py).
//! - `adb-discovery`: a JSON list of paired ADB names on stdin, the matching Avahi announcements of
//!   `_adb-tls-connect._tcp` as JSON on stdout (was meshdrop-adb-discovery.py).
//! - `adb-mdns connect|pairing [NAME]`: the phones Avahi sees with wireless debugging on, or showing a
//!   pairing code (whose name starts with NAME), written like `adb mdns services`.
//! - `remote-input TOKEN_FILE`: input from a phone through the RemoteDesktop portal (was
//!   meshdrop-input.py).
//! - `bluetooth SOCKET`: the MeshDrop RFCOMM profile with BlueZ (was meshdrop-bt.py).
//! - `kvm-capture`: shared keyboard and mouse from /dev/input (was meshdrop-evdev.py).
//! - `sound-sink --node NAME --name TITLE`: a phone's sound (s16le on stdin) on the speakers, with a
//!   jitter buffer (was pw-cat).
//! - `phone-sessions [SERIAL]`: what each adb phone is playing, as JSON (was polling in phone-media.ts).
//! - `android-desk OP SERIAL ...`: Android Desk's adb side: apps, icons, keys, open/stop (was in engines.ts).
//! - `desk`: Android Desk's windows, for as long as the app runs (was in engines.ts and legacyawake.ts).
//! - `fsdav --dir DIR`: the Device files WebDAV bridge on 127.0.0.1; device calls go back to the app
//!   as JSON lines (was fsdav.ts).
//! - `netman devices|wifi|host|join|stop|guard`: hotspots and the tether guard via nmcli (was netman.ts).
//! - `adpcm-send HOST PORT [--qos]` / `adpcm-encode`: PC sound to a phone as IMA-ADPCM (was adpcm.ts).
//! - `phone-setup devices|run`: "Set up a phone (USB)" through adb (was phonesetup.ts).
//! - `wifi-adb`: reconnects paired wireless-debugging phones (was wifi-adb.ts).

mod adb_discovery;
mod adpcm;
mod android_desk;
mod bluetooth;
mod desk;
mod desk_awake;
mod camera_sink;
mod fsdav;
mod gdrive;
mod kvm_capture;
mod netman;
mod pw_camera;
mod phone_media;
mod phone_ops;
mod phone_setup;
mod phone_sessions;
mod remote_input;
mod sound_sink;
mod wifi_adb;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("camera-sink") => camera_sink::run(&args[1..]),
        Some("phone-media") => phone_media::run(),
        Some("adb-discovery") => adb_discovery::run(),
        Some("adb-mdns") => adb_discovery::run_services(&args[1..]),
        Some("remote-input") => remote_input::run(&args[1..]),
        Some("bluetooth") => bluetooth::run(&args[1..]),
        Some("kvm-capture") => kvm_capture::run(),
        Some("phone-sessions") => phone_sessions::run(&args[1..]),
        Some("sound-sink") => sound_sink::run(&args[1..]),
        Some("desk") => desk::run(),
        Some("android-desk") => android_desk::run_cli(&args[1..]),
        Some("phone") => phone_ops::run_cli(&args[1..]),
        Some("gdrive-scan") => gdrive::run_scan(&args[1..]),
        Some("gdrive-watch") => gdrive::run_watch(&args[1..]),
        Some("fsdav") => fsdav::run(&args[1..]),
        Some("netman") => netman::run_cli(&args[1..]),
        Some("adpcm-send") => adpcm::run_send(&args[1..]),
        Some("adpcm-encode") => adpcm::run_encode(),
        Some("phone-setup") => phone_setup::run(&args[1..]),
        Some("wifi-adb") => wifi_adb::run(),
        _ => Err(anyhow::anyhow!("usage: meshdrop-helper camera-sink|phone-media|adb-discovery|adb-mdns|remote-input|bluetooth|kvm-capture|android-desk|sound-sink|phone-sessions|gdrive-scan|gdrive-watch|fsdav|netman|adpcm-send|adpcm-encode|phone|phone-setup|wifi-adb")),
    };
    if let Err(error) = result {
        eprintln!("meshdrop-helper: {error:#}");
        std::process::exit(1);
    }
}
