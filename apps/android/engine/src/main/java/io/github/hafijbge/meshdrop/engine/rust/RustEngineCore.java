package io.github.hafijbge.meshdrop.engine.rust;

import io.github.hafijbge.meshdrop.engine.app.FsShare;
import java.io.Closeable;
import java.io.IOException;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * One engine in the Rust core (packages/core-rs engine_api), driven from Java: the base the Android
 * app's engine moves onto (Phase 7 of CORE_RUST_PLAN.md). Methods are the core's engine calls by
 * name, with JSON-shaped arguments; events arrive in order on one thread, and the core's requests
 * (an app message to answer, a flush) are answered on a pool, so the core's threads never wait on Java.
 */
public final class RustEngineCore implements Closeable {
    /** Engine events, in order. */
    public interface Listener {
        void onEvent(Map<?, ?> event);
    }

    /** Answers an app message from a peer: {status, body}. */
    public interface AppHandler {
        Map<String, Object> handle(String peer, Object msg) throws Exception;
    }

    /** Answers the core's requests about what only the app can reach: files (core-rs appfiles.rs), the Bluetooth radio. */
    interface Files {
        Object answer(String op, Map<?, ?> request) throws Exception;
    }

    private final long handle;
    private final Map<?, ?> info;
    private final ExecutorService events = Executors.newSingleThreadExecutor(r -> daemon(r, "meshdrop-core-events"));
    private final ExecutorService requests = Executors.newCachedThreadPool(r -> daemon(r, "meshdrop-core-request"));
    private volatile Listener listener;
    private volatile AppHandler appHandler;
    private volatile Files files;
    private volatile Files radio;
    private volatile FsShare.Access fsShare;
    private volatile boolean closed;

    private static Thread daemon(Runnable r, String name) {
        Thread t = new Thread(r, name);
        t.setDaemon(true);
        return t;
    }

    private RustEngineCore(Map<?, ?> info) {
        this.info = info;
        this.handle = ((Number) info.get("handle")).longValue();
        RustCore.sink(handle, this::onCore);
    }

    /** Creates an engine with the core's options (home, inbox, port, alias, ...). */
    public static RustEngineCore create(Map<String, Object> opts) throws IOException {
        if (!RustCore.available()) throw new IOException("the Rust core is not here");
        Object r = RustCore.call("engineCreate", RustCore.args("opts", opts));
        if (!(r instanceof Map)) throw new IOException("rust core: bad engine");
        return new RustEngineCore((Map<?, ?>) r);
    }

    /** What the core said at creation: handle, deviceId, home, inboxDir, alias, port, ... */
    public Map<?, ?> info() {
        return info;
    }

    public String deviceId() {
        return (String) info.get("deviceId");
    }

    public void setListener(Listener l) {
        listener = l;
    }

    /** One engine call; blocks until the core answers (never call it on the UI thread). */
    public Object call(String method, Map<String, Object> args) throws IOException {
        Object r = RustCore.call("engineSync", RustCore.args("handle", handle, "method", method, "args", args == null ? new LinkedHashMap<>() : args));
        if (!(r instanceof Map)) throw new IOException("rust core: bad answer");
        return RustCore.value((Map<?, ?>) r);
    }

    void setFiles(Files f) {
        files = f;
    }

    void setFsShare(FsShare.Access a) throws IOException {
        fsShare = a;
        call("setFsShare", RustCore.args("on", a != null));
    }

    void setRadio(Files f) {
        radio = f;
    }

    public void start() throws IOException {
        call("start", null);
    }

    /** Port the engine listens on. */
    public int port() throws IOException {
        return ((Number) call("port", null)).intValue();
    }

    public void setAppHandler(AppHandler h) throws IOException {
        appHandler = h;
        call("setAppHandler", RustCore.args("on", h != null));
    }

    private void onCore(Map<?, ?> m) {
        if (closed) return;
        Object ev = m.get("event");
        if (ev instanceof Map) {
            events.execute(() -> {
                Listener l = listener;
                if (l != null) l.onEvent((Map<?, ?>) ev);
            });
            return;
        }
        Object q = m.get("request");
        if (!(q instanceof Map)) return;
        // a flush is answered behind the events emitted before it, everything else on the pool
        ("flush".equals(((Map<?, ?>) q).get("op")) ? events : requests).execute(() -> answer((Map<?, ?>) q));
    }

    private void answer(Map<?, ?> q) {
        Object id = q.get("id");
        Map<String, Object> reply = new LinkedHashMap<>();
        reply.put("id", id);
        try {
            String op = String.valueOf(q.get("op"));
            if ("flush".equals(op)) reply.put("value", null);
            else if ("app".equals(op)) {
                AppHandler h = appHandler;
                Map<String, Object> notFound = new LinkedHashMap<>();
                notFound.put("status", 404L);
                notFound.put("body", RustCore.args("error", "not-found"));
                reply.put("value", h == null ? notFound : h.handle((String) q.get("peer"), q.get("msg")));
            } else if (files != null && (op.startsWith("inbox") || op.startsWith("src") || op.startsWith("sync"))) {
                reply.put("value", files.answer(op, q));
            } else if ("fsRoots".equals(op) && fsShare != null) {
                List<FsShare.Root> roots = fsShare.roots((String) q.get("peer"));
                List<Object> out = roots == null ? null : new ArrayList<>();
                if (roots != null) for (FsShare.Root r : roots) out.add(RustCore.args("name", r.name, "dir", r.dir.getPath()));
                reply.put("value", RustCore.args("on", fsShare.on(), "roots", out));
            } else if (radio != null && op.startsWith("bt")) {
                reply.put("value", radio.answer(op, q));
            } else throw new IOException("not supported on Android yet: " + op);
        } catch (Exception e) {
            reply.put("error", String.valueOf(e.getMessage()));
        }
        try {
            RustCore.call("engineReply", reply);
        } catch (IOException ignored) {
            // the engine is gone
        }
    }

    /** Stops the engine and frees it in the core. */
    @Override
    public void close() {
        if (closed) return;
        try {
            call("dispose", null);
        } catch (IOException ignored) {
            // gone already
        }
        closed = true;
        RustCore.sink(handle, null);
        events.shutdown();
        requests.shutdown();
    }
}
