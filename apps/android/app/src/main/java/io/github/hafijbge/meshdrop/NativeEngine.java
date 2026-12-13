package io.github.hafijbge.meshdrop;

import android.content.Context;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import java.io.File;
import java.io.FileInputStream;
import java.io.InputStream;
import java.security.MessageDigest;

/**
 * JNI facade over libmeshdrop_native.so (Rust native core for Android).
 * Provides high-throughput zero-GC SHA-256 + MD5 hashing and UDP discovery,
 * with transparent Java fallback on ABIs where the native library is absent.
 */
final class NativeEngine {
    static final class FileHashes {
        final String sha256;
        final String md5;
        final long bytes;
        final boolean rust;

        FileHashes(String sha256, String md5, long bytes, boolean rust) {
            this.sha256 = sha256;
            this.md5 = md5;
            this.bytes = bytes;
            this.rust = rust;
        }
    }

    private static final boolean LOADED;
    private static final String LOAD_ERROR;

    static {
        boolean ok = false;
        String err = "";
        try {
            System.loadLibrary("meshdrop_native");
            ok = true;
        } catch (Throwable t) {
            err = t.getMessage() != null ? t.getMessage() : t.toString();
        }
        LOADED = ok;
        LOAD_ERROR = err;
    }

    private NativeEngine() {}

    static boolean isLoaded() {
        return LOADED;
    }

    static String infoJson() {
        if (LOADED) {
            try {
                String info = nativeInfo();
                if (info != null && !info.isEmpty()) return info;
            } catch (Throwable ignored) {}
        }
        return "{\"engine\":\"java-fallback\",\"error\":\"" + LOAD_ERROR.replace("\"", "'") + "\"}";
    }

    /** Single-pass native Rust SHA-256 + MD5 for a filesystem path (Java fallback if unavailable). */
    static FileHashes hashFile(File file) throws Exception {
        if (LOADED && file != null && file.isFile()) {
            String res = nativeHashFileBoth(file.getAbsolutePath());
            FileHashes parsed = parseHashes(res, true);
            if (parsed != null) return parsed;
        }
        try (InputStream in = new FileInputStream(file)) {
            return hashStreamJava(in);
        }
    }

    /** Single-pass native Rust SHA-256 + MD5 for an Android content:// URI or file path. */
    static FileHashes hashUri(Context ctx, String uriOrPath) throws Exception {
        Uri uri = Uri.parse(uriOrPath);
        if (!"content".equals(uri.getScheme())) {
            return hashFile(new File(uriOrPath));
        }
        if (LOADED) {
            try (ParcelFileDescriptor pfd = ctx.getContentResolver().openFileDescriptor(uri, "r")) {
                if (pfd != null) {
                    int detached = pfd.detachFd();
                    String res = nativeHashFdBoth(detached);
                    FileHashes parsed = parseHashes(res, true);
                    if (parsed != null) return parsed;
                }
            } catch (Throwable ignored) {}
        }
        try (InputStream in = ctx.getContentResolver().openInputStream(uri)) {
            if (in == null) throw new IllegalStateException("Cannot open URI for hashing");
            return hashStreamJava(in);
        }
    }

    static String sha256File(File file) throws Exception {
        if (LOADED && file != null && file.isFile()) {
            String hex = nativeSha256File(file.getAbsolutePath());
            if (hex != null && hex.length() == 64) return hex;
        }
        return hashFile(file).sha256;
    }

    private static FileHashes parseHashes(String raw, boolean rust) {
        if (raw == null || raw.isEmpty()) return null;
        String[] parts = raw.split("\\|");
        if (parts.length != 3) return null;
        try {
            return new FileHashes(parts[0], parts[1], Long.parseLong(parts[2]), rust);
        } catch (NumberFormatException e) {
            return null;
        }
    }

    private static FileHashes hashStreamJava(InputStream in) throws Exception {
        MessageDigest sha = MessageDigest.getInstance("SHA-256");
        MessageDigest md5 = MessageDigest.getInstance("MD5");
        byte[] buf = new byte[128 * 1024];
        long total = 0;
        for (int n; (n = in.read(buf)) > 0; ) {
            sha.update(buf, 0, n);
            md5.update(buf, 0, n);
            total += n;
        }
        return new FileHashes(toHex(sha.digest()), toHex(md5.digest()), total, false);
    }

    private static String toHex(byte[] bytes) {
        StringBuilder sb = new StringBuilder(bytes.length * 2);
        for (byte b : bytes) sb.append(String.format("%02x", b & 0xff));
        return sb.toString();
    }

    /** A JPEG as a one-page PDF in Rust (the Java JpegPdf when the library is absent or refuses it). */
    static byte[] jpegToPdf(byte[] jpeg) throws java.io.IOException {
        if (LOADED) {
            try {
                byte[] pdf = nativeJpegToPdf(jpeg);
                if (pdf != null) return pdf;
            } catch (Throwable ignored) {}
        }
        return io.github.hafijbge.meshdrop.engine.util.JpegPdf.fromJpeg(jpeg);
    }

    private static native byte[] nativeJpegToPdf(byte[] jpeg);
    private static native byte[] nativeScrypt(byte[] password, byte[] salt, int n, int r, int p, int dkLen);

    /** Makes the engine's scrypt (link passwords) run in Rust; the Java stays as the fallback. */
    static void installScrypt() {
        if (!LOADED) return;
        io.github.hafijbge.meshdrop.engine.util.Scrypt.useFast((pw, salt, n, r, p, len) -> {
            try {
                return nativeScrypt(pw, salt, n, r, p, len);
            } catch (Throwable t) {
                return null;
            }
        });
    }
    private static native String nativeInfo();
    private static native String nativeSha256File(String path);
    private static native String nativeHashFileBoth(String path);
    private static native String nativeHashFdBoth(int fd);
    static native String nativeUdpDiscover(int port, String query, String replyPrefix, long timeoutMs);

    // Phone as webcam: the camera (NDK Camera2, JPEG) and microphone (AAudio) in Rust (rust-core/src/media.rs).
    // Failures throw IOException; a camera another app holds throws CameraTakenException.
    static native long nativeCamOpen(boolean back, int width, int height, int quality);
    /** The newest JPEG frame, or null when none came within timeoutMs. */
    static native byte[] nativeCamFrame(long cam, int timeoutMs);
    static native void nativeCamClose(long cam);
    static native long nativeMicOpen(int rate);
    /** s16le mono bytes read into buffer (blocks up to 200 ms). */
    static native int nativeMicRead(long mic, byte[] buffer);
    static native void nativeMicClose(long mic);
}
