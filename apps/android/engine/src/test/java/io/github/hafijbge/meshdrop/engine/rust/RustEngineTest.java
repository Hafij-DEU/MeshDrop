package io.github.hafijbge.meshdrop.engine.rust;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;
import static org.junit.Assume.assumeTrue;

import io.github.hafijbge.meshdrop.engine.Engine;
import io.github.hafijbge.meshdrop.engine.EngineConfig;
import io.github.hafijbge.meshdrop.engine.EngineDevice;
import io.github.hafijbge.meshdrop.engine.bt.LinkPolicy;
import io.github.hafijbge.meshdrop.engine.identity.KeyVault;
import io.github.hafijbge.meshdrop.engine.recv.DirectorySink;
import java.io.File;
import java.io.IOException;
import java.nio.file.Files;
import java.util.Collections;
import java.util.Map;
import org.junit.Before;
import org.junit.Test;

/** The Java engine's API on the Rust core, against a real Java engine and on a Java engine's home. */
public class RustEngineTest {
    /** Stands in for the Keystore: the key on disk is not readable without it. */
    private static final KeyVault VAULT = new KeyVault() {
        @Override
        public byte[] seal(byte[] plain) {
            byte[] out = plain.clone();
            for (int i = 0; i < out.length; i++) out[i] ^= 0x5a;
            return out;
        }

        @Override
        public byte[] open(byte[] sealed) {
            return seal(sealed);
        }
    };

    @Before
    public void needsCore() {
        assumeTrue("needs the Rust core (cargo build --features jni)", RustCore.available());
    }

    private static EngineConfig cfg(File home, String alias) {
        EngineConfig c = new EngineConfig(home, VAULT, new DirectorySink(new File(home, "in")));
        c.port = 0;
        c.alias = alias;
        c.discovery = false;
        c.autoResume = false;
        c.guestPort = -1;
        return c;
    }

    private static File tmp() throws IOException {
        return Files.createTempDirectory("md-rust-eng-").toFile();
    }

    @Test
    public void pairsWithAJavaEngineAndExchangesAppMessages() throws Exception {
        Engine java = Engine.create(cfg(tmp(), "java"));
        java.start();
        try (RustEngine rust = RustEngine.create(cfg(tmp(), "rust"))) {
            rust.start();
            Engine.PairProbe p = rust.pairProbe("127.0.0.1", java.port());
            assertEquals(java.identity().deviceId(), p.deviceId);
            assertEquals("java", p.alias);
            assertEquals(java.pairingCode(rust.identity().deviceId()), p.code);
            assertThrows(IOException.class, () -> rust.pairManual("127.0.0.1", java.port(), "x", rust.identity().deviceId()));
            assertEquals(p.deviceId, rust.pairManual("127.0.0.1", java.port(), "java", p.deviceId).deviceId);
            java.pairManual("127.0.0.1", rust.port(), "rust");

            EngineDevice d = rust.devices().get(0);
            assertEquals("paired", d.role);
            assertEquals("lan", d.reach);
            assertTrue(d.trusted);

            rust.setAppHandler((peer, msg) -> RustCore.args("status", 200L, "body", RustCore.args("peer", peer, "echo", msg)));
            Map<String, Object> r = java.appSend(rust.identity().deviceId(), RustCore.args("kind", "hello"), 5000);
            assertEquals(200L, ((Number) r.get("status")).longValue());
            assertEquals(java.identity().deviceId(), ((Map<?, ?>) r.get("body")).get("peer"));

            assertEquals(p.deviceId, rust.resolveDeviceId(p.deviceId.substring(0, 8)));
            assertEquals("invalid", assertThrows(Engine.UnknownDevice.class, () -> rust.resolveDeviceId("zz")).reason);
            rust.unpair(p.deviceId);
            assertTrue(rust.trusted().isEmpty());
            assertEquals("unknown", assertThrows(Engine.UnknownDevice.class, () -> rust.unpair(p.deviceId)).reason);
        } finally {
            java.stop();
        }
    }

    @Test
    public void takesOverAJavaEnginesHomeAndLeavesItUsable() throws Exception {
        File home = tmp();
        Engine other = Engine.create(cfg(tmp(), "other"));
        other.start();
        try {
            Engine before = Engine.create(cfg(home, "phone"));
            before.start();
            before.pairManual("127.0.0.1", other.port(), "Desk PC");
            before.stop();
            String id = before.identity().deviceId();
            byte[] key = Files.readAllBytes(new File(home, "identity/key.bin").toPath());

            try (RustEngine rust = RustEngine.create(cfg(home, "phone"))) {
                rust.start();
                assertEquals(id, rust.identity().deviceId());
                assertEquals("Desk PC", rust.trusted().get(0).alias);
            }
            // the sealed key is untouched, and no plain copy was written
            assertArrayEquals(key, Files.readAllBytes(new File(home, "identity/key.bin").toPath()));
            assertFalse(new File(home, "identity/key.pem").exists());
            // and going back to the Java engine still works
            Engine after = Engine.create(cfg(home, "phone"));
            assertEquals(id, after.identity().deviceId());
            assertEquals("Desk PC", after.trust().list().get(0).alias);
        } finally {
            other.stop();
        }
    }

    @Test
    public void keepsSettingsAndRefusesWhatItCannotDo() throws Exception {
        try (RustEngine rust = RustEngine.create(cfg(tmp(), "rust"))) {
            rust.start();
            assertTrue(rust.receiving());
            rust.setReceiving(false);
            assertFalse(rust.receiving());
            String dev = String.join("", Collections.nCopies(64, "a"));
            rust.setLinkPolicy(new LinkPolicy(true, false, Collections.singletonMap(dev, LinkPolicy.WIFI)));
            assertEquals(LinkPolicy.WIFI, rust.linkPolicy().deviceLinks.get(dev));
        }
        EngineConfig bt = cfg(tmp(), "bt");
        bt.bt = (io.github.hafijbge.meshdrop.engine.bt.BtPlatform) java.lang.reflect.Proxy.newProxyInstance(getClass().getClassLoader(),
                new Class<?>[] {io.github.hafijbge.meshdrop.engine.bt.BtPlatform.class}, (x, m, args) -> null);
        assertThrows(IOException.class, () -> RustEngine.create(bt));
    }
}
