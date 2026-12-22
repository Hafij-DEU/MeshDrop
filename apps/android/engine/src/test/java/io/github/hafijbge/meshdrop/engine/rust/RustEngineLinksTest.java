package io.github.hafijbge.meshdrop.engine.rust;

import static io.github.hafijbge.meshdrop.engine.guest.GuestTest.http;
import static io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.bytes;
import static io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.cfg;
import static io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.tmp;
import static io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.write;
import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;
import static org.junit.Assume.assumeTrue;

import io.github.hafijbge.meshdrop.engine.EngineConfig;
import io.github.hafijbge.meshdrop.engine.EngineEvent;
import io.github.hafijbge.meshdrop.engine.guest.GuestTest.Res;
import io.github.hafijbge.meshdrop.engine.hub.HubClient;
import io.github.hafijbge.meshdrop.engine.hub.MemberLinkTest;
import io.github.hafijbge.meshdrop.engine.hub.RelayHubTest;
import io.github.hafijbge.meshdrop.engine.identity.Identity;
import io.github.hafijbge.meshdrop.engine.links.MemberLinks;
import io.github.hafijbge.meshdrop.engine.recv.DirectorySink;
import io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.FakeStore;
import io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.FakeUri;
import io.github.hafijbge.meshdrop.engine.testutil.NodeListen;
import io.github.hafijbge.meshdrop.engine.testutil.NodeMesh;
import io.github.hafijbge.meshdrop.engine.util.Json;
import java.io.File;
import java.io.IOException;
import java.math.BigInteger;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;
import org.junit.Before;
import org.junit.Test;

/** Guests, internet links and QR pairing on the Rust core, with files only Java can reach. */
public class RustEngineLinksTest {
    @Before
    public void needsCore() {
        assumeTrue("needs the Rust core (cargo build --features jni)", RustCore.available());
    }

    private static byte[] utf8(String s) {
        return s.getBytes(StandardCharsets.UTF_8);
    }

    @Test
    public void aGuestSendsIntoTheStoreAndDownloadsAReference() throws Exception {
        File store = tmp();
        EngineConfig c = cfg(tmp(), "phone", new FakeStore(store));
        c.guestPort = 0;
        c.lanAddrs = () -> List.of(new HubClient.LanAddr("127.0.0.1", 0));
        write(store, "note.txt", utf8("mine"));
        write(store, "trip/old.txt", utf8("mine"));
        List<EngineEvent> events = new CopyOnWriteArrayList<>();
        try (RustEngine e = RustEngine.create(c)) {
            e.addListener(events::add);
            e.start();
            FakeUri photo = new FakeUri(write(tmp(), "photo.bin", bytes(700_000)));
            assertThrows(IllegalStateException.class, () -> e.guestShare(List.of(photo)));

            Map<String, Object> g = e.guestStart(60, 0);
            String url = (String) g.get("url");
            assertTrue(url, url.startsWith("http://127.0.0.1:"));
            assertTrue(((String) g.get("qrSvg")).startsWith("<svg"));
            String token = url.substring(url.lastIndexOf('/') + 1), base = url.substring(0, url.lastIndexOf('/') + 1);
            Res page = http("GET", url, Map.of(), null, null);
            assertEquals(200, page.status);
            assertTrue(events.stream().anyMatch(x -> x.source.equals("guest") && x.type.equals("claimed")));
            Map<String, String> auth = Map.of("X-Guest-Token", token, "Cookie", page.cookie, "Content-Type", "application/json");

            Res offer = http("POST", base + "api/offers", auth, utf8("{\"files\":[{\"name\":\"note.txt\",\"size\":3},{\"name\":\"a.txt\",\"path\":\"trip/a.txt\",\"size\":2}],\"text\":\"hi\"}"), null);
            assertEquals(offer.body, 201, offer.status);
            String id = (String) ((Map<?, ?>) Json.parse(offer.body)).get("id");
            assertEquals(1, ((List<?>) e.guestState().get("offers")).size());
            e.guestAccept(id);
            assertThrows(IllegalStateException.class, () -> e.guestAccept(id));
            assertThrows(IllegalArgumentException.class, () -> e.guestAccept("nope"));
            assertEquals(200, http("PUT", base + "api/offers/" + id + "/0?offset=0", auth, utf8("new"), null).status);
            assertEquals(200, http("PUT", base + "api/offers/" + id + "/1?offset=0", auth, utf8("ok"), null).status);
            EngineEvent got = events.stream().filter(x -> x.type.equals("received")).findFirst().get();
            assertEquals("hi", got.data.get("text"));
            List<?> files = (List<?>) got.data.get("files");
            assertEquals("store:note (1).txt", files.get(0));
            assertEquals("mine", Files.readString(new File(store, "note.txt").toPath()));
            assertEquals("new", Files.readString(new File(store, "note (1).txt").toPath()));
            assertEquals("ok", Files.readString(new File(store, ((String) files.get(1)).substring("store:".length())).toPath()));

            String sid = (String) e.guestShare(List.of(photo)).get(0).get("id");
            assertTrue(http("GET", base + "api/shared", auth, null, null).body.contains("photo.bin"));
            Map<String, String> cookie = Map.of("Cookie", page.cookie);
            java.net.HttpURLConnection dl = (java.net.HttpURLConnection) new java.net.URL(base + "api/shared/" + sid + "?t=" + token).openConnection();
            dl.setRequestProperty("Cookie", page.cookie);
            assertArrayEquals(bytes(700_000), dl.getInputStream().readAllBytes());
            Res part = http("GET", base + "api/shared/" + sid + "?t=" + token, Map.of("Cookie", page.cookie, "Range", "bytes=3-5"), null, "Content-Range");
            assertEquals(206, part.status);
            assertEquals("bytes 3-5/700000", part.header);
            e.guestUnshare(sid);
            assertEquals(404, http("GET", base + "api/shared/" + sid + "?t=" + token, cookie, null, null).status);

            e.guestEnd();
            assertEquals(410, http("GET", url, Map.of(), null, null).status);
            assertEquals(false, e.guestState().get("active"));
        }
    }

    @Test
    public void aLinkOfAReferenceOpensInABrowser() throws Exception {
        int ingress = RelayHubTest.freePort();
        File hubHome = tmp(), home = tmp();
        NodeMesh.hubInit(hubHome);
        EngineConfig c = cfg(home, "phone", new DirectorySink(tmp()));
        NodeMesh.addMember(hubHome, Identity.loadOrCreate(home, c.vault), home, "phone", "ws://127.0.0.1:" + ingress + "/mesh/v1/hub");
        c.lanAddrs = Collections::emptyList;
        c.probeDirectoryAddrs = false;
        c.hubBackoffMs = new long[] {50, 200};
        byte[] data = bytes(5 * 1024 * 1024 + 123); // two chunks
        FakeUri f = new FakeUri(write(tmp(), "photo.jpg", data));
        try (NodeListen hub = NodeListen.startWith(hubHome, "--ingress-port", String.valueOf(ingress)); RustEngine e = RustEngine.create(c)) {
            e.start();
            MemberLinks.Made m = null;
            for (int i = 0; m == null; i++) {
                try {
                    m = e.linkCreate(Arrays.asList(f), "hello from the phone", 2 * 3_600_000L, "pw-test-123", 0);
                } catch (IOException x) {
                    if (i > 100 || !x.getMessage().startsWith("Not connected to a hub")) throw x;
                    Thread.sleep(100);
                }
            }
            assertTrue(m.url, m.url.startsWith("http://127.0.0.1:" + ingress + "/l/" + m.id + "#k="));
            assertTrue(m.expiresAt > System.currentTimeMillis());
            String sha = String.format("%064x", new BigInteger(1, java.security.MessageDigest.getInstance("SHA-256").digest(data)));
            assertEquals("{\"name\":\"photo.jpg\",\"size\":" + data.length + ",\"sha\":\"" + sha + "\",\"text\":\"hello from the phone\"}", MemberLinkTest.visit(m.url, "pw-test-123"));
            assertEquals("{\"status\":401}", MemberLinkTest.visit(m.url, "wrong"));
            List<Map<String, Object>> mine = e.linkList();
            assertEquals(1, mine.size());
            assertEquals(m.url, mine.get(0).get("url"));
            e.linkRevoke(m.id);
            assertEquals(0, e.linkList().size());
            assertFalse("the sealed copy is deleted", new File(home, "link-outbox").exists());
        }
    }

    @Test
    public void pairsByQrLinkAndScansForDevices() throws Exception {
        RustEngineCore pc = RustEngineCore.create(RustCore.args("home", tmp().getPath(), "inbox", tmp().getPath(), "port", 0L, "alias", "PC", "discovery", false, "guest", false, "localsend", false));
        try (RustEngine e = RustEngine.create(cfg(tmp(), "phone", new DirectorySink(tmp())))) {
            pc.start();
            e.start();
            String uri = (String) ((Map<?, ?>) pc.call("createPairLink", null)).get("uri");
            // the link lists the PC's LAN addresses; this test reaches it on loopback
            uri = uri.replaceAll("([?&]a=)[^&]*", "$1" + java.net.URLEncoder.encode("127.0.0.1:" + pc.port(), "UTF-8"));
            assertEquals("PC", e.pairByLink(" " + uri + " ", "My phone").alias);
            assertEquals("paired", e.devices().get(0).role);
            Map<?, ?> phone = (Map<?, ?>) ((List<?>) pc.call("devices", null)).get(0);
            assertEquals("My phone", phone.get("alias"));
            assertEquals(Boolean.TRUE, phone.get("trusted"));
            assertEquals(1, e.scanSubnet(List.of("127.0.0.0/30"), List.of(second().port()), 1000, 4));
            String used = uri;
            assertThrows("one device only", IOException.class, () -> third.pairByLink(used, "another"));
        } finally {
            pc.close();
            if (third != null) third.close();
        }
    }

    private RustEngine third;

    /** A device nobody knows yet, for the scan to find. */
    private RustEngine second() throws IOException {
        third = RustEngine.create(cfg(tmp(), "found me", new DirectorySink(tmp())));
        third.start();
        return third;
    }
}
