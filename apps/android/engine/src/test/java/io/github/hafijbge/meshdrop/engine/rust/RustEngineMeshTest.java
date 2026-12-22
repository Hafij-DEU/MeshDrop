package io.github.hafijbge.meshdrop.engine.rust;

import static io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.bytes;
import static io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.cfg;
import static io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.tmp;
import static io.github.hafijbge.meshdrop.engine.rust.RustEngineFilesTest.write;
import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;
import static org.junit.Assume.assumeTrue;

import io.github.hafijbge.meshdrop.engine.EngineConfig;
import io.github.hafijbge.meshdrop.engine.EngineDevice;
import io.github.hafijbge.meshdrop.engine.EngineEvent;
import io.github.hafijbge.meshdrop.engine.hub.HubClient;
import io.github.hafijbge.meshdrop.engine.hub.RelayHubTest;
import io.github.hafijbge.meshdrop.engine.identity.Identity;
import io.github.hafijbge.meshdrop.engine.recv.DirectorySink;
import io.github.hafijbge.meshdrop.engine.send.PathSource;
import io.github.hafijbge.meshdrop.engine.send.SendItem;
import io.github.hafijbge.meshdrop.engine.send.SendResult;
import io.github.hafijbge.meshdrop.engine.testutil.Node;
import io.github.hafijbge.meshdrop.engine.testutil.NodeListen;
import io.github.hafijbge.meshdrop.engine.testutil.NodeMesh;
import java.io.File;
import java.io.IOException;
import java.nio.file.Files;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.TimeUnit;
import java.util.function.BooleanSupplier;
import org.junit.Before;
import org.junit.Test;

/** The mesh on the Rust core as the phone uses it, against a Node hub and a Node member. */
public class RustEngineMeshTest {
    private final List<EngineEvent> events = new CopyOnWriteArrayList<>();

    @Before
    public void needsCore() {
        assumeTrue("needs the Rust core (cargo build --features jni)", RustCore.available());
    }

    private static void until(String what, BooleanSupplier ok) throws InterruptedException {
        long end = System.currentTimeMillis() + 30_000;
        while (!ok.getAsBoolean()) {
            if (System.currentTimeMillis() > end) throw new AssertionError("timed out waiting for " + what);
            Thread.sleep(50);
        }
    }

    private long seen(String source, String type) {
        return events.stream().filter(e -> e.source.equals(source) && e.type.equals(type)).count();
    }

    private static String reach(RustEngine e, String id) {
        for (EngineDevice d : e.devices()) if (d.deviceId.equals(id)) return d.reach;
        return null;
    }

    private EngineConfig phone(File home, File inbox) {
        EngineConfig c = cfg(home, "phone", new DirectorySink(inbox));
        c.lanAddrs = Collections::emptyList; // not on the LAN: everything goes through the hub
        c.hubBackoffMs = new long[] {50, 200};
        c.manualReprobeMs = 300; // a device found at its directory address is dropped soon after it leaves
        return c;
    }

    @Test
    public void sendsThroughTheHubBothWaysHoldsAndIsRevoked() throws Exception {
        int ingress = RelayHubTest.freePort();
        String url = "ws://127.0.0.1:" + ingress + "/mesh/v1/hub";
        File hubHome = tmp(), bHome = tmp(), home = tmp(), in = tmp(), src = tmp();
        NodeMesh.hubInit(hubHome);
        EngineConfig c = phone(home, in);
        Identity id = Identity.loadOrCreate(home, c.vault);
        NodeMesh.addMember(hubHome, id, home, "phone", url);
        String bId = NodeMesh.addNodeMember(hubHome, bHome, "b", url);
        NodeListen b = NodeListen.start(bHome);
        try (NodeListen hub = NodeListen.startWith(hubHome, "--ingress-port", String.valueOf(ingress)); RustEngine e = RustEngine.create(c)) {
            e.addListener(events::add);
            assertNull(e.linkedTo());
            e.start();
            until("hub link", () -> e.hubState() == HubClient.State.ONLINE);
            assertEquals("main", e.linkedTo());
            assertEquals(3, e.mesh().list().members.size());
            assertNull(e.relayList());
            assertFalse(e.joinPending());
            until("B is there", () -> !"offline".equals(reach(e, bId)));

            File one = write(src, "one.bin", bytes(300_000));
            assertEquals("done", send(e, bId, one).status);
            assertArrayEquals(bytes(300_000), Files.readAllBytes(new File(b.inbox, "one.bin").toPath()));

            // held on the hub while B is away, delivered when it is back
            b.close();
            until("B offline", () -> "offline".equals(reach(e, bId)));
            assertEquals("held", send(e, bId, write(src, "two.bin", bytes(200_000))).status);
            b = NodeListen.start(bHome);
            File got = new File(b.inbox, "two.bin");
            until("held file delivered", () -> got.length() == 200_000);

            // the other way, after the phone changed networks
            b.close();
            e.restartNetworking();
            until("a new link", () -> seen("mesh", "online") >= 2 && e.hubState() == HubClient.State.ONLINE);
            StringBuilder order = new StringBuilder();
            for (EngineEvent x : events) if (x.source.equals("mesh")) order.append(x.type).append(' ');
            assertEquals(order.toString(), 1, seen("mesh", "offline"));
            File three = write(src, "three.bin", bytes(100_000));
            Node.Result s = Node.run(120, "send", id.deviceId().substring(0, 8), three.getPath(), "--home", bHome.getPath());
            assertEquals(s.out, 0, s.code);
            until("relayed file", () -> new File(in, "three.bin").length() == 100_000);

            Node.Result r = Node.run("hub", "revoke", id.deviceId().substring(0, 12), "--home", hubHome.getPath());
            assertEquals(r.out, 0, r.code);
            until("revoked", () -> seen("mesh", "revoked") == 1);
            assertNull(e.mesh());
            assertFalse(new File(home, "mesh").exists());
            assertEquals(HubClient.State.IDLE, e.hubState());
        } finally {
            b.close();
        }
    }

    private static SendResult send(RustEngine e, String to, File f) throws Exception {
        return e.send(Collections.singletonList(to.substring(0, 8)), Collections.singletonList(SendItem.file(PathSource.file(f.toPath()))), null).get(60, TimeUnit.SECONDS).get(0);
    }

    @Test
    public void joinsFromAQrInvite() throws Exception {
        File hubHome = tmp(), home = tmp();
        NodeMesh.hubInit(hubHome);
        EngineConfig c = phone(home, tmp());
        try (NodeListen hub = NodeListen.startWith(hubHome, "--ingress-port", String.valueOf(RelayHubTest.freePort())); RustEngine e = RustEngine.create(c)) {
            e.addListener(events::add);
            e.start();
            assertNull(e.mesh());
            assertEquals(HubClient.State.IDLE, e.hubState());
            Node.Result inv = Node.run("invite", "--home", hubHome.getPath());
            assertEquals(inv.out, 0, inv.code);
            String uri = inv.out.split("\n")[0].trim();
            assertThrows(IOException.class, () -> e.join("meshdrop://join?v=1", "My phone"));
            assertEquals("member", e.join(uri, "My phone"));
            assertEquals("My phone", e.mesh().list().member(e.identity().deviceId()).alias);
            until("hub link", () -> e.hubState() == HubClient.State.ONLINE);
            until("the joined event", () -> seen("mesh", "joined") == 1);
            assertThrows(IOException.class, () -> e.join(uri, "again"));
            assertNotNull(e.mesh());
        }
    }

    @Test
    public void aPairedDeviceThatIsGoneIsForgottenAndComesBack() throws Exception {
        File pcHome = tmp();
        EngineConfig pc = cfg(pcHome, "PC", new DirectorySink(tmp()));
        RustEngine first = RustEngine.create(pc);
        first.start();
        int port = first.port();
        EngineConfig c = phone(tmp(), tmp());
        c.manualReprobeMs = 200;
        try (RustEngine e = RustEngine.create(c)) {
            e.start();
            String id = e.pairManual("127.0.0.1", port, "PC").deviceId;
            assertEquals("lan", reach(e, id));
            first.close();
            until("the PC is offline", () -> "offline".equals(reach(e, id)));
            // idle: looked up rarely, so it stays away until the screen is on again
            e.setIdle(true);
            Thread.sleep(500);
            pc.port = port;
            try (RustEngine again = RustEngine.create(pc)) {
                again.start();
                Thread.sleep(600);
                assertEquals("offline", reach(e, id));
                e.setIdle(false);
                until("the PC is back", () -> "lan".equals(reach(e, id)));
            }
        }
    }
}
