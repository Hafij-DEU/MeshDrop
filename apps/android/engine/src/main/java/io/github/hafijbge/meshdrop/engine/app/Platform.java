package io.github.hafijbge.meshdrop.engine.app;

import io.github.hafijbge.meshdrop.engine.send.SendItem;
import java.io.File;
import java.io.IOException;
import java.util.Map;

/** What the AppController needs from the platform (Android, or a fake in tests). */
public interface Platform {
    /** `openRef`: a received file to open when the notification is tapped, or null. */
    void notify(String title, String body, String openRef);

    /** Prompts the user to open Android's debugging settings. */
    default boolean askToEnableDebugging(String peerName, boolean detected) { return false; }

    void writeClipboard(String text);

    String readClipboard();

    void openInbox();

    void reveal(String ref);

    /** A file or folder the UI picked ("file"/"dir"; a path or a content URI) as a send item. */
    SendItem item(String kind, String pathOrUri) throws IOException;

    /** Adds platform fields to the state (platform, keepAlive, sharedPending, joinLink). */
    void decorate(Map<String, Object> state);

    /** A join was attempted: a pending meshdrop://join link has been dealt with. */
    default void joinHandled() {}

    /** A camera photo or video (MediaStore id and content URI). */
    final class Media {
        public final long id;
        public final String uri;

        public Media(long id, String uri) {
            this.id = id;
            this.uri = uri;
        }
    }

    /** Copied content other than text (Android: content URIs of a copied image or files), or an empty list. */
    default java.util.List<String> clipboardUris() {
        return new java.util.ArrayList<>();
    }

    /** Puts received files on the clipboard (refs as the inbox located them). */
    default void writeClipboardFiles(java.util.List<String> refs) {}

    /** Photo backup exists on this platform (Android). */
    default boolean supportsBackup() {
        return false;
    }

    /** Photo backup: whether the app may read the camera photos and videos. */
    default boolean mediaPermission() {
        return false;
    }

    /** Camera photos and videos (under DCIM/) with a MediaStore id above `afterId`, oldest first, at most `limit`. */
    default java.util.List<Media> cameraMediaAfter(long afterId, int limit) {
        return new java.util.ArrayList<>();
    }

    /** The highest MediaStore id of a camera photo or video now (0: none). */
    default long cameraMediaMaxId() {
        return 0;
    }

    /** Device files: the folders paired devices may open, or null while the app may not read them yet. */
    default java.util.List<FsShare.Root> fsRoots() {
        return null;
    }

    /** Device files: asks the user (a notification) to let MeshDrop open this device's files for `who`. */
    default void fsAskPermission(String who) {}

    /** Device files: opens a local WebDAV address in Harbor Files; "harbor", or "none" when it is not installed. */
    default String fsOpenApp(String url, String title) {
        return "none";
    }

    /** Device files: opens the system screen that gives MeshDrop file access. */
    default void fsRequestPermission() {}

    /** Device files: copies a downloaded file into the inbox (Download/MeshDrop); its located path. */
    default String fsPublish(File data, String name) throws IOException {
        return data.getPath();
    }

    /** A small preview (a data: URL) of a received image or video, or null. */
    default String thumbnail(String ref) {
        return null;
    }

    // ---- M10 ----

    /** Find my device: rings at full alarm volume (even on silent) until stopped. */
    default void ring(boolean on) {}

    /** {battery:{level,charging}, storage:{free,total}, signal:{level,type}} as far as known. */
    default java.util.Map<String, Object> status() {
        return new java.util.LinkedHashMap<>();
    }

    /** Opens an http(s) link a trusted device handed over (or offers it in a notification). */
    default void openUrl(String url) {}

    /** Answers a forwarded notification through its own reply action; false when it is gone. */
    default boolean replyNotification(String key, String text) {
        return false;
    }

    /** Notification access is granted (forwarding needs it). */
    default boolean notificationAccess() {
        return false;
    }

    // ---- Messages / Phone calls for paired devices, without USB debugging ----

    /** The SMS ("sms") or call log + calling ("phone") permissions are granted. */
    default boolean phoneAllowed(String what) {
        return false;
    }

    /** A paired device asked for SMS / calls but the permission is missing: tell the owner. */
    default void phoneAskPermission(String what, String who) {}

    /** Newest SMS first: address, body, date (ms), type (1 inbox, 2 sent); null without permission. */
    default java.util.List<java.util.Map<String, Object>> phoneSms(int limit) {
        return null;
    }

    default boolean phoneSendSms(String to, String text) {
        return false;
    }

    /** Newest calls first: number, name, date (ms), type, duration (s); null without permission. */
    default java.util.List<java.util.Map<String, Object>> phoneCalls(int limit) {
        return null;
    }

    default boolean phoneDial(String number) {
        return false;
    }

    // ---- M10b: live sound, camera, microphone (LAN) ----

    /** Throws (with what to do) unless this kind ("audio" | "camera" | "mic") can start now; also keeps the service running for it. */
    default void mediaStarting(String kind) throws java.io.IOException {
        throw new java.io.IOException("Not available on this device.");
    }

    default void mediaStopped(String kind) {}

    /**
     * Runs `start` once MeshDrop may turn on `kind` (camera, mic or sound): the camera, microphone or sound capture: Android allows that only
     * while the app is on screen, so the phone shows MeshDrop for a moment when it is allowed to (else it
     * posts `title` as a notification, and `start` runs when it is tapped).
     */
    default void inFront(String kind, String title, Runnable start) {
        Thread t = new Thread(start, "in-front");
        t.setDaemon(true);
        t.start();
    }

    /**
     * Plays raw s16le 48 kHz stereo from `in` until it ends or `stop` says so; `bluetooth`: it comes in
     * bursts, so queue more ({@link LiveTrim}); `pcAddress`: then the PC's Bluetooth address (or null),
     * which keeps an A2DP link to the PC streaming meanwhile so the radio favours the link.
     */
    default void playAudio(java.io.InputStream in, java.util.function.BooleanSupplier stop, boolean bluetooth, String pcAddress) throws java.io.IOException {
        throw new java.io.IOException("Not available on this device.");
    }

    default void playAudioUltra(java.io.InputStream in, java.util.function.BooleanSupplier stop) throws java.io.IOException {
        playAudio(in, stop, false, null);
    }

    /** Writes JPEG frames (back to back) from the front (or `back`) camera to `out` until `stop` says so; throws {@link CameraTakenException} when another app has the camera. */
    default void captureCamera(java.io.OutputStream out, java.util.function.BooleanSupplier stop, boolean back) throws java.io.IOException {
        throw new java.io.IOException("Not available on this device.");
    }

    /** Writes s16le 48 kHz mono from the microphone to `out` until `stop` says so. */
    default void captureMic(java.io.OutputStream out, java.util.function.BooleanSupplier stop) throws java.io.IOException {
        throw new java.io.IOException("Not available on this device.");
    }

    /** Writes what this device plays (s16le 48 kHz stereo) to `out` until `stop` says so. */
    default void captureSound(java.io.OutputStream out, java.util.function.BooleanSupplier stop) throws java.io.IOException {
        throw new java.io.IOException("Not available on this device.");
    }

    // ---- M14: sound over a Bluetooth link goes as Opus ----

    /** An Opus encoder: 20 ms of s16le 48 kHz PCM in, Opus packets out. */
    default io.github.hafijbge.meshdrop.engine.bt.OpusRtp.Codec opusEncoder(int channels, int bitrate) throws java.io.IOException {
        throw new java.io.IOException(io.github.hafijbge.meshdrop.engine.bt.OpusRtp.NO_CODEC);
    }

    /** An Opus decoder: one Opus packet in, s16le 48 kHz PCM out. */
    default io.github.hafijbge.meshdrop.engine.bt.OpusRtp.Codec opusDecoder(int channels) throws java.io.IOException {
        throw new java.io.IOException(io.github.hafijbge.meshdrop.engine.bt.OpusRtp.NO_CODEC);
    }

    /** Bluetooth addresses this device now plays its sound to as Bluetooth audio (A2DP), upper case; empty when none or unknown. */
    default java.util.Set<String> a2dpSinks() {
        return java.util.Collections.emptySet();
    }

    // ---- M14: hotspots, for devices with no Wi-Fi network to share ----

    /**
     * Starts a hotspot on this device for the others to join: "ssid", "psk", and "ips" (this device's
     * addresses on it, a List of String, best first). Closed by {@link #hotspotStop}.
     */
    default java.util.Map<String, Object> hotspotHost() throws java.io.IOException {
        throw new java.io.IOException("Hotspots are not available on this device.");
    }

    /** Joins another device's hotspot (returns once connected); left by {@link #hotspotStop}. */
    default void hotspotJoin(String ssid, String psk) throws java.io.IOException {
        throw new java.io.IOException("Hotspots are not available on this device.");
    }

    /** Ends the hotspot this device hosts, or leaves the one it joined. */
    default void hotspotStop() {}

    // ---- M11 ----

    /** The name a picked file shows (a content:// ref has its own name). */
    default String displayName(String ref) {
        int i = ref.lastIndexOf('/');
        return i >= 0 ? ref.substring(i + 1) : ref;
    }

    /** Deletes a received file (burn after reading). */
    default void deleteReceived(String ref) {
        try {
            java.nio.file.Files.deleteIfExists(java.nio.file.Paths.get(ref));
        } catch (java.io.IOException | RuntimeException ignored) {
            // gone already
        }
    }

    // ---- KVM: this phone driven by a PC's mouse and keyboard ----

    /** This screen as the PC should see it: "w", "h" (pixels as turned now) and "rot"; empty when unknown. */
    default java.util.Map<String, Object> kvmScreen() {
        return java.util.Collections.emptyMap();
    }

    /** True when this phone can apply clicks and keys itself (its Accessibility service is on). */
    default boolean kvmCanInject() {
        return false;
    }

    /** True when MeshDrop may draw over other apps (the pointer arrow without the Accessibility service). */
    /** The Accessibility switch is on in Settings, but Android is not running the service (HyperOS/MIUI after an update). */
    default boolean kvmA11yStopped() {
        return false;
    }

    default boolean kvmOverlay() {
        return false;
    }

    /** A PC started (true) or stopped (false) driving this phone; {@code mode} is "a11y" or "adb". */
    default void kvmSession(String pcName, String mode, boolean on) {}

    /** Where the PC's pointer is on this screen (pixels), and whether to draw it. */
    default void kvmPointer(float x, float y, boolean show) {}

    /** A click, wheel or key from the PC (lane.ts KvmEvent), applied with the Accessibility service. */
    default void kvmEvent(java.util.Map<String, Object> e) {}
}
