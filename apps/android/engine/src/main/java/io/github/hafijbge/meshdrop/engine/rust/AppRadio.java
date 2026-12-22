package io.github.hafijbge.meshdrop.engine.rust;

import io.github.hafijbge.meshdrop.engine.bt.BtPlatform;
import java.io.Closeable;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;

/**
 * The phone's Bluetooth radio for the Rust core, which runs the links: the core asks to list paired
 * devices, dial and listen, and gets each RFCOMM connection as a loopback pipe pumped by two threads.
 */
final class AppRadio implements RustEngineCore.Files {
    /** The radio is slow: what waits in the pipe is ahead of live sound and cannot be overtaken. */
    private static final int BUFFER = 8 * 1024;
    private final BtPlatform bt;
    private final RustEngineCore core;

    AppRadio(BtPlatform bt, RustEngineCore core) {
        this.bt = bt;
        this.core = core;
    }

    @Override
    public Object answer(String op, Map<?, ?> q) throws Exception {
        switch (op) {
            case "btBonded": {
                List<Object> out = new ArrayList<>();
                for (BtPlatform.Bonded b : bt.bonded()) out.add(RustCore.args("address", b.address, "name", b.name));
                return out;
            }
            case "btDial":
                join(bt.dial((String) q.get("address")), q.get("bridgePort"), q.get("token"));
                return null;
            case "btListen":
                bt.listen((conn, address) -> thread("bt-incoming", () -> {
                    try {
                        Map<?, ?> p = (Map<?, ?>) core.call("btIncoming", RustCore.args("address", address));
                        join(conn, p.get("port"), p.get("token"));
                    } catch (IOException | RuntimeException e) {
                        quiet(conn); // the engine stopped
                    }
                }));
                return null;
            case "btStop":
                bt.stop();
                return null;
            default:
                throw new IOException("unknown request " + op);
        }
    }

    /** A loopback pipe of the core (jsbridge.rs), named by its token. `buffer`: bytes it may hold; 0: the system's choice. */
    static Socket pipe(Object port, Object token, int buffer) throws IOException {
        Socket s = new Socket();
        try {
            if (buffer > 0) {
                s.setReceiveBufferSize(buffer);
                s.setSendBufferSize(buffer);
            }
            s.setTcpNoDelay(true);
            s.connect(new InetSocketAddress(InetAddress.getByAddress(new byte[] {127, 0, 0, 1}), ((Number) port).intValue()), 5_000);
            s.getOutputStream().write((token + "\n").getBytes(StandardCharsets.US_ASCII));
            return s;
        } catch (IOException | RuntimeException e) {
            s.close();
            throw e;
        }
    }

    private static void join(BtPlatform.Conn conn, Object port, Object token) throws IOException {
        Socket s = null;
        try {
            s = pipe(port, token, BUFFER);
            InputStream in = conn.in(), fromCore = s.getInputStream();
            OutputStream out = conn.out(), toCore = s.getOutputStream();
            Socket pipe = s;
            thread("bt-rx", () -> pump(in, toCore, conn, pipe));
            thread("bt-tx", () -> pump(fromCore, out, conn, pipe));
        } catch (IOException | RuntimeException e) {
            quiet(s);
            quiet(conn);
            throw e;
        }
    }

    /** Copies until either side ends; then both go, which closes the link. */
    private static void pump(InputStream from, OutputStream to, Closeable a, Closeable b) {
        byte[] buf = new byte[BUFFER];
        try {
            for (int n; (n = from.read(buf)) > 0; ) {
                to.write(buf, 0, n);
                to.flush();
            }
        } catch (IOException ignored) {
            // the link is over
        } finally {
            quiet(a);
            quiet(b);
        }
    }

    private static void thread(String name, Runnable r) {
        Thread t = new Thread(r, "meshdrop-" + name);
        t.setDaemon(true);
        t.start();
    }

    private static void quiet(Closeable c) {
        if (c == null) return;
        try {
            c.close();
        } catch (IOException ignored) {
            // closed
        }
    }
}
