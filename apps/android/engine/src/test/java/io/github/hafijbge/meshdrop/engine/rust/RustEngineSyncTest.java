package io.github.hafijbge.meshdrop.engine.rust;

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

import io.github.hafijbge.meshdrop.engine.Engine;
import io.github.hafijbge.meshdrop.engine.EngineConfig;
import io.github.hafijbge.meshdrop.engine.recv.DirectorySink;
import io.github.hafijbge.meshdrop.engine.sync.PathSyncFolder;
import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.attribute.FileTime;
import java.util.List;
import java.util.Map;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.BooleanSupplier;
import org.junit.Before;
import org.junit.Test;

/** Folder sync on the Rust core with a folder only Java can reach (a picked one), against the Java engine. */
public class RustEngineSyncTest {
    private static final String PICKED = "content://test/tree/primary%3APictures%2FTrip";

    @Before
    public void needsCore() {
        assumeTrue("needs the Rust core (cargo build --features jni)", RustCore.available());
    }

    private static byte[] utf8(String s) {
        return s.getBytes(StandardCharsets.UTF_8);
    }

    private static String read(File dir, String rel) throws IOException {
        return Files.readString(new File(dir, rel).toPath());
    }

    private static void until(String what, BooleanSupplier ok) throws InterruptedException {
        long end = System.currentTimeMillis() + 20_000;
        while (!ok.getAsBoolean()) {
            if (System.currentTimeMillis() > end) throw new AssertionError("timed out waiting for " + what);
            Thread.sleep(50);
        }
    }

    @Test
    public void aPickedFolderSyncsBothWays() throws Exception {
        File mine = tmp(), theirs = tmp(), home = tmp();
        AtomicBoolean granted = new AtomicBoolean(true);
        EngineConfig pc = cfg(tmp(), "PC", new DirectorySink(tmp()));
        EngineConfig c = cfg(home, "phone", new DirectorySink(tmp()));
        c.syncFolders = ref -> {
            if (!ref.equals(PICKED) || !granted.get()) throw new IOException("no grant for " + ref);
            return new PathSyncFolder(mine.toPath());
        };
        Engine java = Engine.create(pc);
        java.start();
        try (RustEngine rust = RustEngine.create(c)) {
            rust.start();
            rust.pairManual("127.0.0.1", java.port(), "PC");
            java.pairManual("127.0.0.1", rust.port(), "phone");
            String pcId = java.identity().deviceId(), phoneId = rust.identity().deviceId();

            byte[] big = bytes(9_000_000); // three slices
            write(mine, "sub/mine.bin", big);
            write(mine, "same.txt", utf8("same"));
            write(theirs, "same.txt", utf8("same"));
            write(theirs, "a/theirs.bin", big);
            assertThrows(IOException.class, () -> rust.syncPut("Trip", "content://other/tree", List.of(pcId), null));
            assertThrows(IllegalArgumentException.class, () -> rust.syncPut("Trip", " ", List.of(pcId), null));
            assertThrows(IllegalArgumentException.class, () -> rust.syncPut("a/b", PICKED, List.of(pcId), null));
            assertEquals("Trip", rust.syncPut(null, PICKED, List.of(pcId.substring(0, 8)), null).name);
            assertEquals(PICKED, rust.syncFolders().get(0).folder);
            java.syncPut("Trip", theirs.getPath(), List.of(phoneId), null);

            rust.syncNow(null);
            assertArrayEquals(big, Files.readAllBytes(new File(mine, "a/theirs.bin").toPath()));
            // the phone has no watcher: after its round it told the PC to pull
            until("the PC pulled", () -> new File(theirs, "sub/mine.bin").length() == big.length);
            assertArrayEquals(big, Files.readAllBytes(new File(theirs, "sub/mine.bin").toPath()));

            // a change replaces, a deletion moves to Deleted, a conflict keeps both
            java.syncNow(null);
            rust.syncNow(null);
            write(theirs, "same.txt", utf8("edited on the PC"));
            assertTrue(new File(theirs, "a/theirs.bin").delete());
            rust.syncNow("Trip");
            assertEquals("edited on the PC", read(mine, "same.txt"));
            assertEquals("same", read(mine, "Deleted/same.txt"));
            assertFalse(new File(mine, "a/theirs.bin").exists());
            assertTrue(new File(mine, "Deleted/a/theirs.bin").exists());
            java.syncNow(null);
            write(mine, "same.txt", utf8("phone version"));
            Files.setLastModifiedTime(new File(mine, "same.txt").toPath(), FileTime.fromMillis(1_000_000_000_000L));
            write(theirs, "same.txt", utf8("PC version"));
            rust.syncNow(null);
            assertEquals("PC version", read(mine, "same.txt"));
            String[] kept = mine.list((d, n) -> n.startsWith("same") && !n.equals("same.txt"));
            assertEquals(1, kept.length);
            assertEquals("phone version", read(mine, kept[0]));
            assertEquals("no partial left", 0, new File(home, "sync/partial").list().length);

            // the grant is taken away: the round says so, and a new choice repairs it
            Map<?, ?> partner = (Map<?, ?>) ((List<?>) ((Map<?, ?>) ((List<?>) rust.syncStatus().get("folders")).get(0)).get("partners")).get(0);
            assertEquals("PC", partner.get("alias"));
            assertEquals(Boolean.TRUE, partner.get("present"));
            assertEquals(0L, ((Map<?, ?>) partner.get("last")).get("errors"));
            granted.set(false);
            assertThrows(IOException.class, () -> rust.syncPut("Trip", PICKED, List.of(pcId), "Trip"));
            rust.syncNow(null);
            partner = (Map<?, ?>) ((List<?>) ((Map<?, ?>) ((List<?>) rust.syncStatus().get("folders")).get(0)).get("partners")).get(0);
            assertEquals("Reefora Drop lost access to this folder: choose it again", ((Map<?, ?>) partner.get("last")).get("error"));
            granted.set(true);
            assertEquals("Holiday", rust.syncPut("Holiday", PICKED, List.of(pcId), "Trip").name);
            rust.syncRemove("Holiday");
            assertTrue(rust.syncFolders().isEmpty());
            assertTrue(new File(mine, "same.txt").exists());
        } finally {
            java.stop();
        }
    }
}
