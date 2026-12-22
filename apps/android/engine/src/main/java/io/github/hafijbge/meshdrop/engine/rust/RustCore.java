package io.github.hafijbge.meshdrop.engine.rust;

import io.github.hafijbge.meshdrop.engine.util.Json;
import java.io.IOException;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * The MeshDrop core in Rust (packages/core-rs, the engine the desktop app uses), reached through JNI.
 * Every request is the same JSON the desktop addon takes ({op, ...args}). On Android the library is
 * libmeshdrop_native.so (apps/android/rust-core); JVM tests point the system property
 * meshdrop.rustcore at a host build. Without the library, or with -Dmeshdrop.rust=off, callers fall back
 * to the Java engine.
 */
public final class RustCore {
    private static final boolean LOADED = load();

    private RustCore() {}

    private static boolean load() {
        if ("off".equals(System.getProperty("meshdrop.rust"))) return false;
        String path = System.getProperty("meshdrop.rustcore");
        try {
            if (path != null && !path.isEmpty()) System.load(path);
            else System.loadLibrary("meshdrop_native");
            call("{\"op\":\"ping\"}");
            return true;
        } catch (Throwable t) {
            return false;
        }
    }

    /** Whether the Rust core is here (else the Java engine serves). */
    public static boolean available() {
        return LOADED;
    }

    private static volatile boolean chosen = System.getProperty("meshdrop.rustcore") != null;

    /** The "Rust engine" setting: the app's own work (history, Google Drive, QR sharing) follows it too. */
    public static void choose(boolean rust) {
        chosen = rust;
    }

    /** Whether the app's own work runs in the core. */
    public static boolean chosen() {
        return LOADED && chosen;
    }

    /** Whether the Java engine runs its Bluetooth links in the core: only in JVM tests, the app's Java engine is all Java. */
    public static boolean inJavaEngine() {
        return System.getProperty("meshdrop.rustcore") != null && LOADED;
    }

    private static native String call(String request);

    /** From now on the core's events and requests come to {@link #onCore}. */
    private static native void listen();

    /** Where {@link #onCore} hands each engine's events and requests, by handle. */
    interface Sink {
        void core(Map<?, ?> message);
    }

    private static final Map<Long, Sink> SINKS = new java.util.concurrent.ConcurrentHashMap<>();
    private static boolean listening;

    /** Sends the core's messages for engine {@code handle} to {@code sink} (null: stop). */
    static synchronized void sink(long handle, Sink sink) {
        if (sink == null) {
            SINKS.remove(handle);
            return;
        }
        SINKS.put(handle, sink);
        if (!listening) {
            listen();
            listening = true;
        }
    }

    /** Called by the core, on one of its threads: {handle, event} or {handle, request}. */
    @SuppressWarnings("unused")
    private static void onCore(String text) {
        Object m = Json.parse(text);
        if (!(m instanceof Map)) return;
        Object h = ((Map<?, ?>) m).get("handle");
        Sink s = h instanceof Number ? SINKS.get(((Number) h).longValue()) : null;
        if (s != null) s.core((Map<?, ?>) m);
    }

    /** One request; the answer's value, or an IOException with the core's error. */
    public static Object call(String op, Map<String, Object> args) throws IOException {
        Map<String, Object> req = new LinkedHashMap<>();
        req.put("op", op);
        if (args != null) req.putAll(args);
        Object r = Json.parse(call(Json.stringify(req)));
        if (!(r instanceof Map)) throw new IOException("rust core: bad answer");
        Map<?, ?> m = (Map<?, ?>) r;
        return value(m);
    }

    /** An error of the core that has a name (UnknownDeviceError...) and data. */
    public static final class CoreException extends IOException {
        public final String name;
        public final Object data;

        CoreException(String message, String name, Object data) {
            super(message);
            this.name = name;
            this.data = data;
        }
    }

    /** The value of an answer {ok, value | error, name?, data?}, or its error thrown. */
    static Object value(Map<?, ?> m) throws IOException {
        if (Boolean.TRUE.equals(m.get("ok"))) return m.get("value");
        String error = String.valueOf(m.get("error"));
        if (m.get("name") instanceof String) throw new CoreException(error, (String) m.get("name"), m.get("data"));
        throw new IOException(error);
    }

    /** Arguments as key, value, key, value… */
    public static Map<String, Object> args(Object... kv) {
        Map<String, Object> m = new LinkedHashMap<>();
        for (int i = 0; i + 1 < kv.length; i += 2) m.put((String) kv[i], kv[i + 1]);
        return m;
    }
}
