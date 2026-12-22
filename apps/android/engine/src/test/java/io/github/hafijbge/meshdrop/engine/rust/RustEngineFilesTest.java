package io.github.hafijbge.meshdrop.engine.rust;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;
import static org.junit.Assume.assumeTrue;

import io.github.hafijbge.meshdrop.engine.Engine;
import io.github.hafijbge.meshdrop.engine.EngineConfig;
import io.github.hafijbge.meshdrop.engine.EngineEvent;
import io.github.hafijbge.meshdrop.engine.identity.KeyVault;
import io.github.hafijbge.meshdrop.engine.recv.DirectorySink;
import io.github.hafijbge.meshdrop.engine.recv.InboxSink;
import io.github.hafijbge.meshdrop.engine.send.PathSource;
import io.github.hafijbge.meshdrop.engine.send.SendItem;
import io.github.hafijbge.meshdrop.engine.send.SendResult;
import io.github.hafijbge.meshdrop.engine.send.Source;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.nio.channels.SeekableByteChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.Random;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.TimeUnit;
import org.junit.After;
import org.junit.Before;
import org.junit.Test;

/** Sending and receiving on the Rust core with files only Java can reach, against the Java engine. */
public class RustEngineFilesTest {
    private static final KeyVault PLAIN = new KeyVault() {
        @Override
        public byte[] seal(byte[] plain) {
            return plain;
        }

        @Override
        public byte[] open(byte[] sealed) {
            return sealed;
        }
    };

    /** Like MediaStore: not a folder the core knows, reached only through these calls. */
    static final class FakeStore implements InboxSink {
        final DirectorySink dir;

        FakeStore(File root) {
            dir = new DirectorySink(root);
        }

        @Override
        public Kind kind(String rel) throws IOException {
            return dir.kind(rel);
        }

        @Override
        public void mkdirs(String relDir) throws IOException {
            dir.mkdirs(relDir);
        }

        @Override
        public String publishAs(String rel, File data, String mime) throws IOException {
            return dir.publishAs(rel, data, mime);
        }

        @Override
        public InputStream open(String rel) throws IOException {
            return dir.open(rel);
        }

        @Override
        public String locate(String rel) {
            return "store:" + rel;
        }
    }

    /** Like a content URI: a reference that only the resolver can open. */
    static final class FakeUri implements Source {
        final String ref;
        final File file;

        FakeUri(File file) {
            this.file = file;
            this.ref = "content://test" + file.getPath();
        }

        @Override
        public String name() {
            return file.getName();
        }

        @Override
        public long size() {
            return file.length();
        }

        @Override
        public long lastModified() {
            return file.lastModified();
        }

        @Override
        public SeekableByteChannel open() throws IOException {
            return Files.newByteChannel(file.toPath());
        }

        @Override
        public String mime() {
            return "text/x-test";
        }

        @Override
        public String ref() {
            return ref;
        }
    }

    private final List<AutoCloseable> open = new CopyOnWriteArrayList<>();

    @Before
    public void needsCore() {
        assumeTrue("needs the Rust core (cargo build --features jni)", RustCore.available());
    }

    @After
    public void close() throws Exception {
        for (AutoCloseable c : open) c.close();
    }

    static File tmp() throws IOException {
        return Files.createTempDirectory("md-rust-files-").toFile();
    }

    static EngineConfig cfg(File home, String alias, InboxSink sink) {
        EngineConfig c = new EngineConfig(home, PLAIN, sink);
        c.port = 0;
        c.alias = alias;
        c.discovery = false;
        c.autoResume = false;
        c.guestPort = -1;
        // what UriSource.resolver does: the reference leads back to the file
        c.resolver = ref -> ref.startsWith("content://test") ? new Opened(new File(ref.substring("content://test".length()))) : PathSource.RESOLVER.resolve(ref);
        return c;
    }

    /** The JVM has no descriptors to hand over: the resolved source is a path with the same time. */
    private static final class Opened implements Source {
        final Source p;

        Opened(File f) {
            p = path(f);
        }

        @Override
        public String name() {
            return p.name();
        }

        @Override
        public long size() throws IOException {
            return p.size();
        }

        @Override
        public long lastModified() throws IOException {
            return p.lastModified();
        }

        @Override
        public SeekableByteChannel open() throws IOException {
            return p.open();
        }

        @Override
        public String mime() {
            return p.mime();
        }

        @Override
        public String ref() {
            return p.ref();
        }
    }

    private Engine java(File home, File in) throws IOException {
        Engine e = Engine.create(cfg(home, "java", new DirectorySink(in)));
        e.start();
        open.add(e::stop);
        return e;
    }

    private RustEngine rust(EngineConfig c) throws IOException {
        RustEngine e = RustEngine.create(c);
        e.start();
        open.add(e);
        return e;
    }

    static File write(File dir, String name, byte[] data) throws IOException {
        File f = new File(dir, name);
        f.getParentFile().mkdirs();
        Files.write(f.toPath(), data);
        return f;
    }

    private static Source path(File f) {
        try {
            return PathSource.RESOLVER.resolve(f.getPath());
        } catch (IOException e) {
            throw new IllegalStateException(e);
        }
    }

    static byte[] bytes(int n) {
        byte[] b = new byte[n];
        new Random(n).nextBytes(b);
        return b;
    }

    private static List<SendResult> get(java.util.concurrent.CompletableFuture<List<SendResult>> f) throws Exception {
        return f.get(60, TimeUnit.SECONDS);
    }

    @Test
    public void sendsPathsReferencesFoldersAndText() throws Exception {
        File in = tmp(), src = tmp();
        Engine java = java(tmp(), in);
        RustEngine rust = rust(cfg(tmp(), "rust", new DirectorySink(tmp())));
        rust.pairManual("127.0.0.1", java.port(), "java");
        java.pairManual("127.0.0.1", rust.port(), "rust");
        List<EngineEvent> got = new CopyOnWriteArrayList<>();
        java.addListener(got::add);

        byte[] big = bytes(10_000_000); // several chunks
        File path = write(src, "plain.bin", bytes(5000)), uri = write(src, "photo.jpg", big);
        File inner = write(src, "album/one.txt", bytes(10));
        Source.Tree tree = new Source.Tree() {
            @Override
            public String name() {
                return "Album";
            }

            @Override
            public String ref() {
                return "content://test/tree";
            }

            @Override
            public List<Source.Entry> files() {
                return Collections.singletonList(new Source.Entry("sub/one.txt", new FakeUri(inner)));
            }

            @Override
            public List<String> emptyDirs() {
                return Collections.singletonList("empty");
            }
        };
        List<SendResult> r = get(rust.send(Collections.singletonList(java.identity().deviceId().substring(0, 8)), Arrays.asList(SendItem.file(path(path)),
                SendItem.file(new FakeUri(uri)), SendItem.dir(tree), SendItem.text("hello")), "t1"));
        assertEquals(r.toString(), "done", r.get(0).status);
        assertArrayEquals(bytes(5000), Files.readAllBytes(new File(in, "plain.bin").toPath()));
        assertArrayEquals(big, Files.readAllBytes(new File(in, "photo.jpg").toPath()));
        assertArrayEquals(bytes(10), Files.readAllBytes(new File(in, "Album/sub/one.txt").toPath()));
        assertTrue(new File(in, "Album/empty").isDirectory());
        assertTrue(got.stream().anyMatch(e -> e.type.equals("received") && "hello".equals(e.data.get("text"))));
        assertTrue(rust.listOutbox().isEmpty());
    }

    @Test
    public void receivesIntoAStoreThatIsNotAFolder() throws Exception {
        File store = tmp(), home = tmp(), src = tmp();
        Engine java = java(tmp(), tmp());
        EngineConfig c = cfg(home, "rust", new FakeStore(store));
        List<Boolean> busy = new CopyOnWriteArrayList<>();
        c.activity = busy::add;
        c.activityIdleMs = 200;
        RustEngine rust = rust(c);
        rust.pairManual("127.0.0.1", java.port(), "java");
        java.pairManual("127.0.0.1", rust.port(), "rust");
        List<EngineEvent> got = new CopyOnWriteArrayList<>();
        rust.addListener(got::add);

        write(store, "a.txt", "already here".getBytes(StandardCharsets.UTF_8));
        byte[] big = bytes(9_000_000);
        write(src, "dir/b.bin", big);
        new File(src, "dir/empty").mkdirs();
        File a = write(src, "a.txt", "new".getBytes(StandardCharsets.UTF_8));
        List<SendResult> r = get(java.send(Collections.singletonList(rust.identity().deviceId()),
                Arrays.asList(SendItem.file(path(a)), SendItem.dir(PathSource.tree(new File(src, "dir").toPath()))), null));
        assertEquals(r.toString(), "done", r.get(0).status);
        // nothing overwritten, and the event names files the way the store does
        assertEquals("already here", new String(Files.readAllBytes(new File(store, "a.txt").toPath()), StandardCharsets.UTF_8));
        assertEquals("new", new String(Files.readAllBytes(new File(store, "a (1).txt").toPath()), StandardCharsets.UTF_8));
        assertArrayEquals(big, Files.readAllBytes(new File(store, "dir/b.bin").toPath()));
        assertTrue(new File(store, "dir/empty").isDirectory());
        for (int i = 0; i < 100 && got.stream().noneMatch(e -> e.type.equals("received")); i++) Thread.sleep(20);
        EngineEvent done = got.stream().filter(e -> e.type.equals("received")).findFirst().get();
        assertEquals(Arrays.asList("store:a (1).txt", "store:dir/b.bin"), done.data.get("files"));
        // no partial data is left behind in the app's folder
        try (java.util.stream.Stream<java.nio.file.Path> w = Files.walk(new File(home, "inbox-core").toPath())) {
            assertFalse(w.anyMatch(p -> p.toString().endsWith(".part")));
        }
        // the locks were taken for the transfer and let go after it
        for (int i = 0; i < 100 && (busy.isEmpty() || busy.get(busy.size() - 1)); i++) Thread.sleep(20);
        assertTrue(busy.get(0));
        assertFalse(busy.get(busy.size() - 1));
    }

    @Test
    public void anUnfinishedSendMovesBetweenTheEngines() throws Exception {
        File home = tmp(), in = tmp(), pcHome = tmp(), src = tmp();
        File path = write(src, "wait.bin", bytes(5_000_000)), uri = write(src, "uri.bin", bytes(3000));
        Engine pc = java(pcHome, in);
        String pcId = pc.identity().deviceId();

        // the Java engine leaves a send of a path and a reference in the outbox: the PC is away
        Engine before = Engine.create(cfg(home, "phone", new DirectorySink(tmp())));
        before.start();
        before.pairManual("127.0.0.1", pc.port(), "PC");
        pc.pairManual("127.0.0.1", before.port(), "phone");
        pc.stop();
        SendResult r = get(before.send(Collections.singletonList(pcId), Arrays.asList(SendItem.file(path(path)), SendItem.file(new FakeUri(uri))), null)).get(0);
        assertEquals("failed", r.status);
        before.stop();

        // the Rust engine sees it, keeps it, and finishes it once the PC is back
        RustEngine rust = rust(cfg(home, "phone", new DirectorySink(tmp())));
        Engine.OutboxItem item = rust.listOutbox().get(0);
        assertEquals(r.sessionId, item.sessionId);
        assertEquals("PC", item.alias);
        assertEquals(2, item.files);
        assertEquals(5_003_000, item.bytes);
        assertTrue(item.waiting);
        // and one that starts in the Rust engine is readable by the Java engine
        SendResult own = get(rust.send(Collections.singletonList(pcId), Collections.singletonList(SendItem.text("later")), null)).get(0);
        assertEquals("failed", own.status);
        Engine again = Engine.create(cfg(home, "phone", new DirectorySink(tmp())));
        assertEquals(2, again.listOutbox().size());

        Engine back = java(pcHome, in);
        rust.pairManual("127.0.0.1", back.port(), "PC");
        for (SendResult x : get(rust.resumePending())) {
            assertEquals(x.toString(), "done", x.status);
            assertNull(x.error);
        }
        assertArrayEquals(bytes(5_000_000), Files.readAllBytes(new File(in, "wait.bin").toPath()));
        assertArrayEquals(bytes(3000), Files.readAllBytes(new File(in, "uri.bin").toPath()));
        assertTrue(rust.listOutbox().isEmpty());
    }

    @Test
    public void aReferenceThatIsGoneFailsAndDropsNothingElse() throws Exception {
        File src = tmp(), in = tmp();
        Engine java = java(tmp(), in);
        RustEngine rust = rust(cfg(tmp(), "rust", new DirectorySink(tmp())));
        rust.pairManual("127.0.0.1", java.port(), "java");
        java.pairManual("127.0.0.1", rust.port(), "rust");
        FakeUri gone = new FakeUri(new File(src, "gone.txt"));
        SendResult r = get(rust.send(null, Collections.singletonList(SendItem.file(gone)), null)).get(0);
        assertEquals("failed", r.status);
        assertTrue(rust.listOutbox().isEmpty());
        assertEquals("done", get(rust.sendClipboard(null, "still works", null)).get(0).status);
    }
}
