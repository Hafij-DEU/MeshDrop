package io.github.hafijbge.meshdrop.engine.app;

import io.github.hafijbge.meshdrop.engine.Engine;
import io.github.hafijbge.meshdrop.engine.EngineEvent;
import io.github.hafijbge.meshdrop.engine.MeshEngine;
import io.github.hafijbge.meshdrop.engine.rust.RustCore;
import io.github.hafijbge.meshdrop.engine.proto.Chunks;
import io.github.hafijbge.meshdrop.engine.proto.Manifest;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Function;

/**
 * The transfer rows of the UI. The Rust engine keeps them in the core (core-rs/src/book.rs), so its
 * progress events never cross JNI; {@link InJava} does the same for the Java engine.
 */
interface TransferRows {
    /** An engine event (the core has seen its own already). */
    void event(EngineEvent ev);

    /** One "preparing" row per target, tied to this send by `tag`. */
    void start(List<String> ids, String tag, long files, long bytes);

    /** The send of `tag` failed as a whole. */
    void fail(String tag, String error);

    /** A read receipt: whether a row got it for the first time. */
    boolean opened(String deviceId, String sessionId);

    /** `e`'s unfinished sends as the UI shows them; the rows follow them (waiting, cancelled). */
    List<Map<String, Object>> outbox(MeshEngine e);

    /** Newest first. */
    List<Object> view();

    /** The rows for `e`: `now` when it can go on with them. */
    static TransferRows of(MeshEngine e, long book, TransferRows now, Function<String, String> name) {
        if (book > 0 && e.bindBook(book)) return new InCore(e, book, name);
        return now instanceof InJava ? now : new InJava(name);
    }

    final class InCore implements TransferRows {
        private final MeshEngine e;
        private final long book;
        private final Function<String, String> name;

        InCore(MeshEngine e, long book, Function<String, String> name) {
            this.e = e;
            this.book = book;
            this.name = name;
        }

        private Object call(String rows, Object... kv) {
            Map<String, Object> args = RustCore.args(kv);
            args.put("book", book);
            args.put("rows", rows);
            try {
                return RustCore.call("book", args);
            } catch (IOException x) {
                throw new IllegalStateException(x.getMessage(), x);
            }
        }

        @Override
        public void event(EngineEvent ev) {}

        @Override
        public void start(List<String> ids, String tag, long files, long bytes) {
            List<Object> targets = new ArrayList<>();
            for (String id : ids) targets.add(RustCore.args("deviceId", id, "alias", name.apply(id)));
            call("start", "targets", targets, "tag", tag, "files", files, "bytes", bytes);
        }

        @Override
        public void fail(String tag, String error) {
            call("fail", "tag", tag, "error", error);
        }

        @Override
        public boolean opened(String deviceId, String sessionId) {
            return Boolean.TRUE.equals(call("opened", "deviceId", deviceId, "sessionId", sessionId));
        }

        @Override
        public List<Map<String, Object>> outbox(MeshEngine e) {
            return e.bookOutbox();
        }

        @Override
        @SuppressWarnings("unchecked")
        public List<Object> view() {
            e.nameBookRows();
            return (List<Object>) call("view");
        }
    }

        final class Row {
            String key;
            String direction;
            String deviceId;
            String alias;
            long files;
            long bytes;
            long sent;
            String status;
            String error;
            long startedAt;
            String tagKey;
            String sessionId;
            /** M11 read receipt: when the receiver opened it (0: not yet). */
            long openedAt;
            long rateAt;
            long rateSent;
            double bytesPerSec = -1;
            final Map<Long, Long> done = new HashMap<>();
            final Map<Long, Long> sizes = new HashMap<>();

            Map<String, Object> toMap() {
                Map<String, Object> m = new LinkedHashMap<>();
                m.put("key", key);
                m.put("direction", direction);
                m.put("deviceId", deviceId);
                m.put("alias", alias);
                m.put("files", files);
                m.put("bytes", bytes);
                m.put("sent", sent);
                m.put("status", status);
                if (error != null) m.put("error", error);
                if (bytesPerSec >= 0) m.put("bytesPerSec", (long) bytesPerSec);
                m.put("startedAt", startedAt);
                if (openedAt > 0) m.put("openedAt", openedAt);
                return m;
            }

            void sum() {
                long n = 0;
                for (long v : done.values()) n += v;
                sent = bytes > 0 ? Math.min(n, bytes) : n;
                // Speed: bytes over windows of at least 500 ms, smoothed so the time left does not jump.
                long now = System.currentTimeMillis();
                if (rateAt == 0) {
                    rateAt = now;
                    rateSent = sent;
                } else if (now - rateAt >= 500) {
                    double r = (sent - rateSent) * 1000.0 / (now - rateAt);
                    bytesPerSec = bytesPerSec < 0 ? r : 0.7 * bytesPerSec + 0.3 * r;
                    rateAt = now;
                    rateSent = sent;
                }
            }
        }

    final class InJava implements TransferRows {
        private static final int MAX_TRANSFERS = 100;
        private final LinkedHashMap<String, Row> rows = new LinkedHashMap<>();
        private final Map<String, String> byTag = new HashMap<>();
        private final Map<String, String> bySession = new HashMap<>();
        private final Function<String, String> name;
        private volatile List<Map<String, Object>> kept = new ArrayList<>();

        InJava(Function<String, String> name) {
            this.name = name;
        }

        private String aliasOf(String id) {
            return name.apply(id);
        }

        @Override
        public void event(EngineEvent ev) {
            if (ev.source.equals("sender")) onSender(ev);
            else onReceiver(ev);
        }

        @Override
        public List<Object> view() {
            List<Object> out = new ArrayList<>();
            synchronized (rows) {
                for (Row r : rows.values()) out.add(0, r.toMap());
            }
            return out;
        }

        @Override
        public void start(List<String> ids, String tag, long files, long bytes) {
            long now = System.currentTimeMillis();
            synchronized (rows) {
                for (String id : ids) {
                    Row r = new Row();
                    r.key = id + ":" + tag;
                    r.direction = "out";
                    r.deviceId = id;
                    r.alias = aliasOf(id);
                    r.files = files;
                    r.bytes = bytes;
                    r.status = "preparing";
                    r.startedAt = now;
                    r.tagKey = id + "\0" + tag;
                    byTag.put(r.tagKey, r.key);
                    addRow(r);
                }
            }
        }

        @Override
        public void fail(String tag, String error) {
            synchronized (rows) {
                for (Row r : rows.values()) {
                    if (r.tagKey == null || !r.tagKey.endsWith("\0" + tag) || !r.status.equals("preparing") && !r.status.equals("sending")) continue;
                    r.status = "failed";
                    r.error = error;
                }
            }
        }

        @Override
        public boolean opened(String deviceId, String sessionId) {
            boolean any = false;
            synchronized (rows) {
                for (Row r : rows.values()) {
                    if ("out".equals(r.direction) && deviceId.equals(r.deviceId) && r.sessionId != null && r.sessionId.equals(sessionId) && r.openedAt == 0) {
                        r.openedAt = System.currentTimeMillis();
                        any = true;
                    }
                }
            }
            return any;
        }

        @Override
        public List<Map<String, Object>> outbox(MeshEngine e) {
            List<Map<String, Object>> out = new ArrayList<>();
            for (Engine.OutboxItem o : e.listOutbox()) {
                Map<String, Object> m = new LinkedHashMap<>();
                m.put("sessionId", o.sessionId);
                m.put("deviceId", o.deviceId);
                if (o.alias != null) m.put("alias", o.alias);
                m.put("files", (long) o.files);
                m.put("bytes", o.bytes);
                m.put("waiting", o.waiting);
                if (o.lastError != null && !o.waiting) m.put("error", o.lastError);
                out.add(m);
            }
            kept = out;
            // A failed send the engine kept for auto-resume because the device was away (not one the device
            // answered, e.g. "http-503 paused") is waiting, not failed. One the owner cancelled stops waiting.
            java.util.Set<String> all = new java.util.HashSet<>();
            java.util.Set<String> waiting = new java.util.HashSet<>();
            for (Map<String, Object> m : out) {
                all.add((String) m.get("sessionId"));
                if (Boolean.TRUE.equals(m.get("waiting"))) waiting.add((String) m.get("sessionId"));
            }
            synchronized (rows) {
                for (Row r : rows.values()) {
                    if (!"out".equals(r.direction) || r.sessionId == null) continue;
                    if ("failed".equals(r.status) && waiting.contains(r.sessionId) && (r.error == null || !r.error.startsWith("http-"))) {
                        r.status = "waiting";
                        r.error = r.alias + " is not reachable now. It gets this when it is back online (or cancel it under Unfinished sends).";
                    } else if ("waiting".equals(r.status) && !all.contains(r.sessionId)) {
                        r.status = "failed";
                        r.error = "Send cancelled.";
                    }
                }
            }
            return out;
        }

        private Row addRow(Row r) {
            synchronized (rows) {
                rows.remove(r.key);
                rows.put(r.key, r);
                while (rows.size() > MAX_TRANSFERS) {
                    Row old = rows.remove(rows.keySet().iterator().next());
                    if (old.tagKey != null) byTag.remove(old.tagKey);
                    if (old.sessionId != null) bySession.remove(old.sessionId);
                }
            }
            return r;
        }

        /** The outgoing row of an event: by the send()'s tag, else by session (a resume gets a row on its first progress). */
        private Row outRow(Map<String, Object> d, boolean create) {
            String dev = (String) d.get("deviceId");
            String sid = (String) d.get("sessionId");
            String tag = (String) d.get("tag");
            synchronized (rows) {
                String key = tag != null ? byTag.get(dev + "\0" + tag) : null;
                if (key == null && sid != null && !sid.isEmpty()) key = bySession.get(sid);
                Row r = key != null ? rows.get(key) : null;
                if (r == null && create && sid != null && !sid.isEmpty()) {
                    r = new Row();
                    r.key = dev + ":" + sid;
                    r.direction = "out";
                    r.deviceId = dev;
                    r.alias = aliasOf(dev);
                    for (Map<String, Object> o : kept) {
                        if (sid.equals(o.get("sessionId"))) {
                            r.files = (Long) o.get("files");
                            r.bytes = (Long) o.get("bytes");
                        }
                    }
                    r.status = "sending";
                    r.startedAt = System.currentTimeMillis();
                    addRow(r);
                }
                if (r != null && sid != null && !sid.isEmpty() && !sid.equals(r.sessionId)) {
                    r.sessionId = sid;
                    bySession.put(sid, r.key);
                }
                return r;
            }
        }

        private void onSender(EngineEvent ev) {
            Map<String, Object> d = ev.data;
            if (ev.type.equals("progress")) {
                Row r = outRow(d, true);
                if (r == null) return;
                synchronized (rows) {
                    r.status = "sending";
                    r.done.put(((Number) d.get("fileId")).longValue(), ((Number) d.get("sent")).longValue());
                    r.sum();
                }
                return;
            }
            Row r = outRow(d, false);
            if (r != null) {
                synchronized (rows) {
                    r.status = (String) d.get("status");
                    if ("done".equals(r.status)) r.sent = r.bytes;
                    r.error = d.get("error") != null ? (String) d.get("error") : null;
                }
            }
        }

        @SuppressWarnings("unchecked")
        private void onReceiver(EngineEvent ev) {
            Map<String, Object> d = ev.data;
            String from = (String) d.get("from");
            String key = from + ":" + d.get("sessionId");
            if (ev.type.equals("offer")) {
                Manifest m = (Manifest) d.get("manifest");
                Row r = new Row();
                r.key = key;
                r.direction = "in";
                r.deviceId = from;
                r.alias = aliasOf(from);
                r.files = m.files.size();
                for (Manifest.FileEntry f : m.files) {
                    r.sizes.put(f.fileId, f.size);
                    r.bytes += f.size;
                }
                if (m.text != null) r.bytes += m.text.getBytes(StandardCharsets.UTF_8).length;
                r.status = "receiving";
                r.startedAt = System.currentTimeMillis();
                addRow(r);
                return;
            }
            Row r;
            synchronized (rows) {
                r = rows.get(key);
            }
            if (ev.type.equals("received")) {
                if (r != null) {
                    synchronized (rows) {
                        r.status = "done";
                        r.sent = r.bytes;
                    }
                }
                return;
            }
            if (r == null) return;
            synchronized (rows) {
                switch (ev.type) {
                    case "progress": {
                        long fileId = ((Number) d.get("fileId")).longValue();
                        long size = r.sizes.getOrDefault(fileId, 0L);
                        long chunks = ((Number) d.get("chunks")).longValue();
                        r.done.put(fileId, Math.min(size, chunks * Chunks.CHUNK_SIZE));
                        r.sum();
                        break;
                    }
                    case "file":
                        r.done.put(((Number) d.get("fileId")).longValue(), r.sizes.getOrDefault(((Number) d.get("fileId")).longValue(), 0L));
                        r.sum();
                        break;
                    case "error":
                        r.status = "failed";
                        r.error = (String) d.get("code");
                        break;
                    case "cancelled":
                        r.status = "cancelled";
                        break;
                    default:
                        break;
                }
            }
        }
    }
}
