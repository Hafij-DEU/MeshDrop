package io.github.hafijbge.meshdrop.engine.rust;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;
import static org.junit.Assume.assumeTrue;

import java.io.File;
import java.nio.file.Files;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;
import org.junit.Test;

/** Two engines in the Rust core, driven through JNI: pairing, an app message answered from Java, events. */
public class RustEngineCoreTest {
    private static RustEngineCore make(String alias) throws Exception {
        File home = Files.createTempDirectory("md-rust-").toFile();
        Map<String, Object> opts = RustCore.args(
                "home", home.getPath(), "inbox", new File(home, "inbox").getPath(), "port", 0L, "alias", alias,
                "discovery", false, "autoResume", false, "guest", false, "localsend", false, "hub", RustCore.args("ingressPort", 0L));
        RustEngineCore e = RustEngineCore.create(opts);
        e.start();
        return e;
    }

    @Test
    public void pairsAndAnswersAppMessagesFromJava() throws Exception {
        assumeTrue("needs the Rust core (cargo build --features jni)", RustCore.available());
        try (RustEngineCore a = make("ay"); RustEngineCore b = make("bee")) {
            List<Map<?, ?>> seen = new CopyOnWriteArrayList<>();
            a.setListener(seen::add);
            a.call("pairManual", RustCore.args("host", "127.0.0.1", "port", (long) b.port(), "alias", "bee"));
            b.call("pairManual", RustCore.args("host", "127.0.0.1", "port", (long) a.port(), "alias", "ay"));
            b.setAppHandler((peer, msg) -> RustCore.args("status", 200L, "body", RustCore.args("peer", peer, "echo", msg)));
            Map<?, ?> r = (Map<?, ?>) a.call("appSend", RustCore.args("deviceId", b.deviceId(), "msg", RustCore.args("kind", "ping", "n", 7L), "timeoutMs", 5000L));
            assertEquals(200L, ((Number) r.get("status")).longValue());
            Map<?, ?> body = (Map<?, ?>) r.get("body");
            assertEquals(a.deviceId(), body.get("peer"));
            assertEquals(7L, ((Number) ((Map<?, ?>) body.get("echo")).get("n")).longValue());
            List<?> devs = (List<?>) a.call("devices", null);
            assertTrue(devs.stream().anyMatch(d -> b.deviceId().equals(((Map<?, ?>) d).get("deviceId"))));
            for (int i = 0; i < 50 && seen.isEmpty(); i++) Thread.sleep(20);
            assertTrue("engine events reach Java", !seen.isEmpty());
        }
    }
}
