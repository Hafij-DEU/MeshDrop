package io.github.hafijbge.meshdrop.engine.rust;

import static io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.bytes;
import static io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.cfg;
import static io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.tmp;
import static io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.write;
import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;
import static org.junit.Assume.assumeTrue;

import io.github.hafijbge.meshdrop.engine.Engine;
import io.github.hafijbge.meshdrop.engine.EngineConfig;
import io.github.hafijbge.meshdrop.engine.bt.BtLinksTest;
import io.github.hafijbge.meshdrop.engine.bt.BtPlatform;
import io.github.hafijbge.meshdrop.engine.bt.LinkPolicy;
import io.github.hafijbge.meshdrop.engine.interop.BtStreamInteropTest;
import io.github.hafijbge.meshdrop.engine.interop.StreamInteropTest;
import io.github.hafijbge.meshdrop.engine.net.TrustStore;
import io.github.hafijbge.meshdrop.engine.recv.DirectorySink;
import io.github.hafijbge.meshdrop.engine.recv.MeshServer;
import io.github.hafijbge.meshdrop.engine.send.PathSource;
import io.github.hafijbge.meshdrop.engine.send.SendItem;
import io.github.hafijbge.meshdrop.engine.send.SendResult;
import io.github.hafijbge.meshdrop.engine.util.Json;
import java.io.BufferedReader;
import java.io.Closeable;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import java.util.function.BooleanSupplier;
import org.junit.Before;
import org.junit.Test;

/** Live streams and Bluetooth links on the Rust core, against Node and Java engines (RFCOMM faked as loopback TCP). */
public class RustEngineLiveTest {
    @Before
    public void needsCore() {
        assumeTrue("needs the Rust core (cargo build --features jni)", RustCore.available());
    }

    private static void until(String what, BooleanSupplier ok) throws InterruptedException {
        long end = System.currentTimeMillis() + 15_000;
        while (!ok.getAsBoolean()) {
            if (System.currentTimeMillis() > end) throw new AssertionError("timed out waiting for " + what);
            Thread.sleep(20);
        }
    }

    /** A Node engine with a stream handler. */
    private static final class Pc implements Closeable {
        final Process p;
        final BufferedReader out;
        final String id;
        final int port;
        final Map<?, ?> hello;

        Pc(String script) throws IOException {
            File js = new File(tmp(), "pc.mts");
            Files.write(js.toPath(), script.getBytes(StandardCharsets.UTF_8));
            ProcessBuilder pb = new ProcessBuilder("node", js.getPath(), tmp().getPath()).redirectErrorStream(true);
            pb.environment().put("CORE", new File(System.getProperty("meshdrop.repo"), "packages/core/src").toURI().toString());
            p = pb.start();
            out = new BufferedReader(new InputStreamReader(p.getInputStream(), StandardCharsets.UTF_8));
            hello = (Map<?, ?>) Json.parse(out.readLine());
            id = (String) hello.get("id");
            port = ((Number) hello.get("port")).intValue();
        }

        void pair(RustEngine e) throws IOException {
            e.pairManual("127.0.0.1", port, "pc");
            p.getOutputStream().write(("pair " + e.port() + "\n").getBytes(StandardCharsets.UTF_8));
            p.getOutputStream().flush();
            assertTrue(out.readLine().contains("paired"));
        }

        @Override
        public void close() {
            p.destroy();
        }
    }

    @Test(timeout = 60_000)
    public void playsPcSoundSendsTheCameraAndHoldsTheLocks() throws Exception {
        List<Boolean> busy = Collections.synchronizedList(new ArrayList<>());
        EngineConfig c = cfg(tmp(), "phone", new DirectorySink(tmp()));
        c.activityIdleMs = 300;
        c.activity = busy::add;
        try (Pc pc = new Pc(StreamInteropTest.PC); RustEngine e = RustEngine.create(c)) {
            e.start();
            pc.pair(e);
            try (Engine.Stream s = e.streamFrom(pc.id, "audio")) {
                byte[] all = s.in.readAllBytes();
                assertEquals(48000, all.length);
                assertEquals(5, all[47999]);
                assertTrue(s.localPort() > 0);
            }
            assertEquals("The PC refused (404).", assertThrows(IOException.class, () -> e.streamFrom(pc.id, "nothing")).getMessage());
            assertThrows(IOException.class, () -> e.streamFrom(pc.id, "audio HTTP/1.1\r\nX: y"));
            until("the locks let go", () -> !busy.isEmpty() && !busy.get(busy.size() - 1));

            Engine.Stream cam = e.streamTo(pc.id, "camera", "multipart/x-mixed-replace");
            for (int i = 0; i < 10; i++) cam.out.write(new byte[10_000]);
            Thread.sleep(1_000);
            assertEquals("held while the stream is open", Boolean.TRUE, busy.get(busy.size() - 1));
            cam.close();
            cam.close(); // twice is harmless
            assertEquals("{\"got\":100000}", pc.out.readLine());
            until("the locks let go", () -> !busy.get(busy.size() - 1));

            // a refused POST ends: the writer hears of it instead of talking to nobody
            try (Engine.Stream mic = e.streamTo(pc.id, "nothing", "audio/L16")) {
                assertEquals(-1, mic.in.read());
            }
        }
    }

    private static void trust(EngineConfig c, String id, String alias, String pem) throws IOException {
        new TrustStore(new File(c.home, "trust.json")).add(id, alias, pem);
    }

    @Test(timeout = 90_000)
    public void withNoLanPathEverythingGoesOverBluetooth() throws Exception {
        BtLinksTest.Air air = new BtLinksTest.Air();
        EngineConfig ca = cfg(tmp(), "phone", new DirectorySink(tmp())), cb = cfg(tmp(), "bee", new DirectorySink(tmp()));
        BtLinksTest.FakeRadio mine = new BtLinksTest.FakeRadio(air, "AA:AA:AA:AA:AA:AA"), far = new BtLinksTest.FakeRadio(air, "BB:BB:BB:BB:BB:BB");
        ca.bt = mine;
        cb.bt = far;
        ca.btTickMs = cb.btTickMs = 0;
        ca.autoResume = cb.autoResume = false;
        Engine java = Engine.create(cb);
        try (RustEngine rust = RustEngine.create(ca)) {
            String rustId = rust.identity().deviceId(), javaId = java.identity().deviceId();
            java.trust().add(rustId, "phone", TrustStore.pem(rust.identity().keyPair().getPublic()));
            trust(ca, javaId, "bee", TrustStore.pem(java.identity().keyPair().getPublic()));
            List<String> events = Collections.synchronizedList(new ArrayList<>());
            rust.addListener(x -> {
                if (x.source.equals("bt")) events.add(x.type + " " + x.data.get("deviceId"));
            });
            assertNull(rust.btAddress(javaId));
            java.start();
            rust.start();
            until("the link", () -> rust.btLinked().contains(javaId) && java.btLinked().contains(rustId));
            assertEquals("bt", rust.devices().get(0).reach);
            assertTrue(rust.viaBluetooth(javaId));
            assertEquals("BB:BB:BB:BB:BB:BB", rust.btAddress(javaId));
            until("the up event", () -> events.contains("up " + javaId));

            // files both ways, and an app message
            byte[] data = bytes(3_000_000);
            File src = write(tmp(), "over-bt.bin", data), back = write(tmp(), "back.bin", data);
            SendResult r = rust.send(List.of(javaId), List.of(SendItem.file(PathSource.file(src.toPath()))), null).get(30, TimeUnit.SECONDS).get(0);
            assertEquals(r.error, "done", r.status);
            assertArrayEquals(data, Files.readAllBytes(new File(cb.sink.locate("over-bt.bin")).toPath()));
            r = java.send(List.of(rustId), List.of(SendItem.file(PathSource.file(back.toPath()))), null).get(30, TimeUnit.SECONDS).get(0);
            assertEquals(r.error, "done", r.status);
            assertArrayEquals(data, Files.readAllBytes(new File(ca.sink.locate("back.bin")).toPath()));
            java.setAppHandler((peer, msg) -> new MeshServer.Reply(200, Json.stringify(peer).getBytes(StandardCharsets.UTF_8)));
            assertEquals(rustId, rust.appSend(javaId, Map.of("kind", "key", "key", "play"), 5_000).get("body"));
            IOException no = assertThrows(IOException.class, () -> rust.streamTo(javaId, "camera?x=1", "video/x-jpeg-frames"));
            assertTrue(no.getMessage(), no.getMessage().startsWith("Camera needs Wi-Fi"));

            // Bluetooth goes off and on again: the core listens anew each time, and the link comes back
            for (int i = 0; i < 5; i++) {
                rust.restartBluetooth();
                assertTrue("listening after restart " + i, mine.listening());
                until("the link after restart " + i, () -> rust.viaBluetooth(javaId));
            }

            // never over Bluetooth; then on demand
            rust.setLinkPolicy(new LinkPolicy(true, false, Map.of(javaId, LinkPolicy.WIFI)));
            until("the link to close", () -> !rust.btLinked().contains(javaId));
            until("the down event", () -> events.contains("down " + javaId));
            assertEquals("offline", rust.send(List.of(javaId), List.of(SendItem.text("x")), null).get(30, TimeUnit.SECONDS).get(0).error);
            rust.setLinkPolicy(new LinkPolicy(false, true, Map.of()));
            assertEquals(LinkPolicy.WIFI, rust.linkMode(javaId));
            rust.setLinkPolicy(LinkPolicy.DEFAULT);
            assertEquals("done", rust.send(List.of(javaId), List.of(SendItem.text("dial me")), null).get(30, TimeUnit.SECONDS).get(0).status);
            rust.stop();
            assertTrue("stopped listening", !mine.listening());
        } finally {
            java.stop();
        }
    }

    /** A radio that takes 200 KB/s. */
    private static final class SlowConn implements BtPlatform.Conn {
        final Socket s;

        SlowConn(Socket s) {
            this.s = s;
        }

        @Override
        public InputStream in() throws IOException {
            return s.getInputStream();
        }

        @Override
        public OutputStream out() throws IOException {
            OutputStream o = s.getOutputStream();
            return new OutputStream() {
                @Override
                public void write(int b) throws IOException {
                    o.write(b);
                }

                @Override
                public void write(byte[] b, int off, int len) throws IOException {
                    try {
                        TimeUnit.MICROSECONDS.sleep(len * 5L);
                    } catch (InterruptedException e) {
                        throw new IOException(e);
                    }
                    o.write(b, off, len);
                }
            };
        }

        @Override
        public void close() throws IOException {
            s.close();
        }
    }

    @Test(timeout = 90_000)
    public void soundOverASlowBluetoothLinkDoesNotWaitForAFile() throws Exception {
        String script = BtStreamInteropTest.PC.replace("  return false;", "  if (s.path === 'mic') { s.req.resume(); s.req.on('end', () => s.res.end('{}')); return true; }\n  return false;");
        try (Pc pc = new Pc(script)) {
            EngineConfig c = cfg(tmp(), "phone", new DirectorySink(tmp()));
            c.btTickMs = 0;
            c.bt = new BtPlatform() {
                @Override
                public List<Bonded> bonded() {
                    return List.of(new Bonded("PC:PC:PC:PC:PC:PC", "pc"));
                }

                @Override
                public Conn dial(String address) throws IOException {
                    return new SlowConn(new Socket(InetAddress.getLoopbackAddress(), ((Number) pc.hello.get("rfcomm")).intValue()));
                }

                @Override
                public void listen(Acceptor onConn) throws IOException {
                    // the phone dials
                }

                @Override
                public void stop() {
                    // nothing
                }
            };
            try (RustEngine e = RustEngine.create(c)) {
                e.start();
                pc.pair(e);
                e.setLinkPolicy(new LinkPolicy(true, false, Map.of(pc.id, LinkPolicy.BT)));
                assertTrue(e.viaBluetooth(pc.id));
                File big = write(tmp(), "big.bin", bytes(4_000_000)); // 20 s of this radio
                CompletableFuture<List<SendResult>> sending = e.send(List.of(pc.id), List.of(SendItem.file(PathSource.file(big.toPath()))), null);
                Thread.sleep(3_000);
                assertTrue("still sending", !sending.isDone());
                long t0 = System.nanoTime();
                try (Engine.Stream s = e.streamFrom(pc.id, "audio?codec=opus")) {
                    byte[] all = s.in.readAllBytes();
                    assertEquals(20000, all.length);
                    assertEquals(7, all[19999]);
                }
                long ms = (System.nanoTime() - t0) / 1_000_000;
                System.out.println("sound started and ended after " + ms + " ms beside a file");
                assertTrue("sound waited " + ms + " ms for the file", ms < 2_500);
                assertEquals(-1, e.btBacklog(pc.id, 1));
                assertTrue("still sending", !sending.isDone());
                assertEquals("done", sending.get(60, TimeUnit.SECONDS).get(0).status);
                // the sound sender sees what the radio has not taken yet
                try (Engine.Stream mic = e.streamTo(pc.id, "mic", "audio/opus-rtp")) {
                    mic.out.write(new byte[150_000]);
                    until("a backlog", () -> e.btBacklog(pc.id, mic.localPort()) > 50_000);
                    until("the backlog to drain", () -> e.btBacklog(pc.id, mic.localPort()) == 0);
                }
            }
        }
    }
}
