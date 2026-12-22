package io.github.hafijbge.meshdrop.engine.bt;

import io.github.hafijbge.meshdrop.engine.rust.RustCore;
import java.io.Closeable;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.Socket;
import java.util.Map;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.function.IntSupplier;

/**
 * A BtLink run by the Rust core (bt.rs, the same btmux the desktop runs). Rust takes the link's bytes on a
 * loopback socket; two threads pump them to and from the RFCOMM streams, which only Android can open.
 */
final class RustBtLink {
    private final InputStream in;
    private final OutputStream out;
    private final Closeable conn;
    private final boolean dialer;
    private final String selfId;
    private final IntSupplier meshPort;
    private final long pingMs;
    private final BtLink owner;
    private final BtLink.Listener listener;
    private final CountDownLatch ready = new CountDownLatch(1);
    private volatile long handle = -1;
    private volatile Socket bridge;
    private volatile Map<?, ?> state;
    private volatile boolean closed;

    RustBtLink(InputStream in, OutputStream out, Closeable conn, boolean dialer, String selfId, IntSupplier meshPort, long pingMs, BtLink owner, BtLink.Listener listener) {
        this.in = in;
        this.out = out;
        this.conn = conn;
        this.dialer = dialer;
        this.selfId = selfId;
        this.meshPort = meshPort;
        this.pingMs = pingMs;
        this.owner = owner;
        this.listener = listener;
    }

    private Object call(String c, Object... kv) throws IOException {
        Map<String, Object> a = RustCore.args(kv);
        a.put("handle", handle);
        a.put("call", c);
        return RustCore.call("btLinkCall", a);
    }

    void start() {
        BtLink.thread(this::run, "bt-rust");
    }

    private void run() {
        Exception why = null;
        try {
            Map<?, ?> r = (Map<?, ?>) RustCore.call("btLink", RustCore.args("selfId", selfId, "dialer", dialer, "meshPort", (long) meshPort.getAsInt(), "pingMs", pingMs, "fill", true));
            handle = ((Number) r.get("handle")).longValue();
            Socket s = new Socket(InetAddress.getByAddress(new byte[] {127, 0, 0, 1}), ((Number) r.get("port")).intValue());
            s.setTcpNoDelay(true);
            bridge = s;
            if (closed) throw new IOException("closed");
            if (!Boolean.TRUE.equals(call("awaitConnected", "ms", 5000L))) throw new IOException("btmux: no bridge");
            BtLink.thread(() -> pump(in, socketOut(s)), "bt-rx");
            BtLink.thread(() -> pump(socketIn(s), out), "bt-tx");
            Object peer = call("awaitReady", "ms", 15_000L);
            refresh();
            if (peer instanceof String) {
                ready.countDown();
                listener.onReady(owner, (String) peer);
            }
            int lastMesh = meshPort.getAsInt();
            while (!Boolean.TRUE.equals(call("awaitClosed", "ms", 2000L))) {
                int m = meshPort.getAsInt();
                if (m != lastMesh) call("meshPort", "port", (long) (lastMesh = m));
            }
            refresh();
            Object e = state == null ? null : state.get("error");
            if (e instanceof String) why = new IOException((String) e);
        } catch (IOException | RuntimeException e) {
            why = e instanceof IOException ? e : new IOException(e);
        } finally {
            closed = true;
            ready.countDown();
            quiet(bridge);
            quiet(conn);
            try {
                if (handle >= 0) call("release");
            } catch (IOException ignored) {
            }
            BtLink.LOG.info("link closed peer=" + peerId() + " dialer=" + dialer + " why=" + why + " engine=rust");
            listener.onClosed(owner, why);
        }
    }

    private static OutputStream socketOut(Socket s) {
        try {
            return s.getOutputStream();
        } catch (IOException e) {
            throw new IllegalStateException(e);
        }
    }

    private static InputStream socketIn(Socket s) {
        try {
            return s.getInputStream();
        } catch (IOException e) {
            throw new IllegalStateException(e);
        }
    }

    /** Copies until either side ends; then both ends go, which closes the link. */
    private void pump(InputStream from, OutputStream to) {
        byte[] b = new byte[64 * 1024];
        try {
            int n;
            while ((n = from.read(b)) > 0) {
                to.write(b, 0, n);
                to.flush();
            }
        } catch (IOException ignored) {
        } finally {
            quiet(bridge);
            quiet(conn);
        }
    }

    private void refresh() {
        try {
            Object s = handle >= 0 ? call("state") : null;
            if (s instanceof Map) state = (Map<?, ?>) s;
        } catch (IOException ignored) {
        }
    }

    private Map<?, ?> live() {
        if (!closed) refresh();
        return state;
    }

    boolean awaitReady(long ms) throws InterruptedException {
        return ready.await(ms, TimeUnit.MILLISECONDS) && !closed();
    }

    String peerId() {
        Map<?, ?> s = state;
        return s != null && s.get("peer") instanceof String ? (String) s.get("peer") : null;
    }

    private int port(String which) {
        Map<?, ?> s = state;
        Object p = s == null ? null : s.get("ports");
        return p instanceof Map && ((Map<?, ?>) p).get(which) instanceof Number ? ((Number) ((Map<?, ?>) p).get(which)).intValue() : 0;
    }

    int normalPort() {
        return port("normal");
    }

    int priorityPort() {
        return port("priority");
    }

    long lastActive(long fallback) {
        Map<?, ?> s = live();
        return s != null && s.get("lastActiveMs") instanceof Number ? ((Number) s.get("lastActiveMs")).longValue() : fallback;
    }

    int streams() {
        Map<?, ?> s = live();
        return s != null && s.get("streams") instanceof Number ? ((Number) s.get("streams")).intValue() : 0;
    }

    long backlog(int port) {
        if (closed || handle < 0) return -1;
        try {
            Object n = call("backlog", "port", (long) port);
            return n instanceof Number ? ((Number) n).longValue() : -1;
        } catch (IOException e) {
            return -1;
        }
    }

    boolean closed() {
        return closed;
    }

    void close() {
        closed = true;
        try {
            if (handle >= 0) call("close");
        } catch (IOException ignored) {
        }
        quiet(bridge);
        quiet(conn);
    }

    private static void quiet(Closeable c) {
        if (c == null) return;
        try {
            c.close();
        } catch (IOException ignored) {
        }
    }
}
