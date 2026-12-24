package io.github.hafijbge.meshdrop.engine.app;

import java.io.File;
import java.io.IOException;
import java.io.RandomAccessFile;
import java.nio.file.DirectoryNotEmptyException;
import java.nio.file.FileAlreadyExistsException;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.NoSuchFileException;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.util.ArrayList;
import java.util.Base64;
import java.util.Comparator;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.stream.Stream;

/**
 * Device files: a paired device opens this device's folders ({kind:"fs", op:…} app messages, the same
 * protocol as the PC's fsshare.ts). Paths are "/<root name>/a/b"; nothing outside a root is reachable.
 */
public final class FsShare {
    public static final int READ = 512 * 1024;
    public static final int WRITE = 160 * 1024;

    /** A shared folder and the name the other side sees. */
    public static final class Root {
        public final String name;
        public final File dir;

        public Root(String name, File dir) {
            this.name = name;
            this.dir = dir;
        }
    }

    static final class FsException extends Exception {
        final String code;

        FsException(String code) {
            super(code);
            this.code = code;
        }
    }

    /** What a paired device may open here, asked for each of its requests. */
    public interface Access {
        /** Whether this device shares its files at all. */
        boolean on();

        /** The shared folders for `peer`, or null while this device may not share files yet. */
        List<Root> roots(String peer);
    }

    private FsShare() {}

    private static String[] parts(Object vpath) throws FsException {
        if (!(vpath instanceof String)) throw new FsException("bad-path");
        String v = (String) vpath;
        if (v.length() > 4096 || v.indexOf('\0') >= 0) throw new FsException("bad-path");
        List<String> out = new ArrayList<>();
        for (String p : v.split("/")) {
            if (p.isEmpty() || p.equals(".")) continue;
            if (p.equals("..")) throw new FsException("bad-path");
            out.add(p);
        }
        return out.toArray(new String[0]);
    }

    private static boolean isRoot(Object vpath) {
        try {
            return parts(vpath).length <= 1;
        } catch (FsException e) {
            return true;
        }
    }

    /** The real path of "/Root/a/b" inside its root; denied for anything that leaves it (links included). */
    static Path resolve(List<Root> roots, Object vpath, boolean mustExist) throws FsException, IOException {
        String[] p = parts(vpath);
        if (p.length == 0) throw new FsException("not-found");
        Root root = null;
        for (Root r : roots) if (r.name.equals(p[0])) root = r;
        if (root == null) throw new FsException("not-found");
        Path base = root.dir.toPath().toRealPath();
        Path want = base;
        for (int i = 1; i < p.length; i++) want = want.resolve(p[i]);
        want = want.normalize();
        Path probe = want;
        while (probe != null && !Files.exists(probe, LinkOption.NOFOLLOW_LINKS)) probe = probe.getParent();
        if (probe == null) throw new FsException("not-found");
        if (mustExist && !probe.equals(want)) throw new FsException("not-found");
        Path real = probe.toRealPath();
        Path full = real.resolve(probe.relativize(want)).normalize();
        if (!real.startsWith(base) || !full.startsWith(base)) throw new FsException("denied");
        return full;
    }

    static Object serve(List<Root> roots, Map<String, Object> msg) throws FsException, IOException {
        Object op = msg.get("op");
        if ("roots".equals(op)) {
            List<Object> out = new ArrayList<>();
            for (Root r : roots) {
                Map<String, Object> m = new LinkedHashMap<>();
                m.put("name", r.name);
                m.put("path", "/" + r.name);
                out.add(m);
            }
            Map<String, Object> b = new LinkedHashMap<>();
            b.put("roots", out);
            return b;
        }
        if ("list".equals(op)) {
            Path dir = resolve(roots, msg.get("path"), true);
            String[] names = dir.toFile().list();
            if (names == null) throw new FsException("denied");
            List<Object> entries = new ArrayList<>();
            int n = 0;
            for (String name : names) {
                if (n++ >= 5000) break;
                File f = new File(dir.toFile(), name);
                if (!f.exists()) continue; // a broken link or a file that went away
                Map<String, Object> e = new LinkedHashMap<>();
                e.put("name", name);
                e.put("dir", f.isDirectory());
                e.put("size", f.isDirectory() ? 0L : f.length());
                e.put("mtime", f.lastModified());
                entries.add(e);
            }
            Map<String, Object> b = new LinkedHashMap<>();
            b.put("path", msg.get("path"));
            b.put("entries", entries);
            return b;
        }
        if ("read".equals(op)) {
            Path f = resolve(roots, msg.get("path"), true);
            if (!Files.isRegularFile(f)) throw new FsException("bad-path");
            long off = Math.max(0, num(msg.get("off"), 0));
            int len = (int) Math.min(READ, Math.max(0, num(msg.get("len"), READ)));
            long size = Files.size(f);
            byte[] buf = new byte[(int) Math.max(0, Math.min(len, size - off))];
            int got = 0;
            try (RandomAccessFile raf = new RandomAccessFile(f.toFile(), "r")) {
                raf.seek(off);
                while (got < buf.length) {
                    int r = raf.read(buf, got, buf.length - got);
                    if (r < 0) break;
                    got += r;
                }
            }
            Map<String, Object> b = new LinkedHashMap<>();
            b.put("data", Base64.getEncoder().encodeToString(got == buf.length ? buf : java.util.Arrays.copyOf(buf, got)));
            b.put("size", size);
            b.put("eof", off + got >= size);
            return b;
        }
        if ("write".equals(op)) {
            // pieces go to "<name>.meshdrop-part"; the last one (done) puts the file in place
            if (isRoot(msg.get("path"))) throw new FsException("bad-path");
            Path f = resolve(roots, msg.get("path"), false);
            byte[] data = Base64.getDecoder().decode(msg.get("data") instanceof String ? (String) msg.get("data") : "");
            if (data.length > WRITE) throw new FsException("too-large");
            long off = Math.max(0, num(msg.get("off"), 0));
            File part = new File(f.toString() + ".meshdrop-part");
            if (off == 0) Files.deleteIfExists(part.toPath());
            try (RandomAccessFile raf = new RandomAccessFile(part, "rw")) {
                raf.seek(off);
                raf.write(data);
            }
            if (Boolean.TRUE.equals(msg.get("done"))) Files.move(part.toPath(), f, StandardCopyOption.REPLACE_EXISTING);
            return ok();
        }
        if ("mkdir".equals(op)) {
            Path f = resolve(roots, msg.get("path"), false);
            if (Files.exists(f, LinkOption.NOFOLLOW_LINKS)) throw new FsException("exists");
            Files.createDirectories(f);
            return ok();
        }
        if ("delete".equals(op)) {
            if (isRoot(msg.get("path"))) throw new FsException("denied");
            Path f = resolve(roots, msg.get("path"), true);
            if (Files.isDirectory(f, LinkOption.NOFOLLOW_LINKS)) {
                try (Stream<Path> s = Files.walk(f)) {
                    for (Path x : (Iterable<Path>) s.sorted(Comparator.reverseOrder())::iterator) Files.delete(x);
                }
            } else {
                Files.delete(f);
            }
            return ok();
        }
        if ("rename".equals(op)) {
            if (isRoot(msg.get("path")) || isRoot(msg.get("to"))) throw new FsException("denied");
            Path from = resolve(roots, msg.get("path"), true);
            Path to = resolve(roots, msg.get("to"), false);
            if (Files.exists(to, LinkOption.NOFOLLOW_LINKS)) throw new FsException("exists");
            Files.move(from, to);
            return ok();
        }
        throw new FsException("bad-path");
    }

    /** Answers one request into `body`; the HTTP status. `roots` null: this device may not share files yet. */
    @SuppressWarnings("unchecked")
    public static int reply(boolean on, List<Root> roots, Map<String, Object> msg, Map<String, Object> body) {
        if (!on) return error(body, 403, "off");
        if (roots == null) return error(body, 403, "permission");
        try {
            body.putAll((Map<String, Object>) serve(roots, msg));
            return 200;
        } catch (FsException e) {
            return error(body, e.code.equals("not-found") ? 404 : e.code.equals("exists") ? 409 : 403, e.code);
        } catch (NoSuchFileException e) {
            return error(body, 404, "not-found");
        } catch (FileAlreadyExistsException | DirectoryNotEmptyException e) {
            return error(body, 409, "exists");
        } catch (IOException | RuntimeException e) {
            return error(body, 403, "denied");
        }
    }

    private static int error(Map<String, Object> body, int status, String code) {
        body.put("error", code);
        return status;
    }

    private static Map<String, Object> ok() {
        Map<String, Object> b = new LinkedHashMap<>();
        b.put("ok", true);
        return b;
    }

    private static long num(Object o, long def) {
        return o instanceof Number ? ((Number) o).longValue() : def;
    }

    // ---- the calling side -------------------------------------------------------------------

    /** Sends one request to a paired device ({status, body} like Engine.appSend). */
    public interface Send {
        Map<String, Object> send(String deviceId, Map<String, Object> msg, int timeoutMs) throws IOException;
    }

    /** The body of a 200 answer, or an IOException whose message the UI shows. */
    @SuppressWarnings("unchecked")
    public static Map<String, Object> call(Send s, String deviceId, Map<String, Object> msg, int timeoutMs) throws IOException {
        Map<String, Object> m = new LinkedHashMap<>();
        m.put("kind", "fs");
        m.putAll(msg);
        Map<String, Object> r = s.send(deviceId, m, timeoutMs);
        Object st = r.get("status");
        Map<String, Object> body = r.get("body") instanceof Map ? (Map<String, Object>) r.get("body") : new LinkedHashMap<>();
        long status = st instanceof Number ? ((Number) st).longValue() : 0;
        if (status == 200) return body;
        throw refused(status, body.get("error") instanceof String ? (String) body.get("error") : "");
    }

    /** What the UI shows when a device says no: its HTTP status and its error code. */
    public static IOException refused(long status, String code) {
        String text;
        switch (code) {
            case "off":
                text = "That device does not share its files. Turn on \"Let my devices open my files\" there.";
                break;
            case "permission":
                text = "Allow Reefora Drop to open files on that phone first (it asks there now).";
                break;
            case "not-found":
                text = "That file or folder is not there any more.";
                break;
            case "exists":
                text = "Something with that name is already there.";
                break;
            case "denied":
                text = "That device does not allow this.";
                break;
            default:
                text = status == 400 || code.equals("bad-message") || code.equals("unknown")
                        ? "Update Reefora Drop on that device to open its files."
                        : "The device answered " + status + (code.isEmpty() ? "" : " (" + code + ")") + ".";
        }
        return new IOException(Tr.t(text));
    }

    /** Copies a paired device's file into `dest` (via "<dest>.meshdrop-part"). */
    public static void download(Send s, String deviceId, String vpath, File dest) throws IOException {
        File part = new File(dest.getPath() + ".meshdrop-part");
        File parent = dest.getParentFile();
        if (parent != null && !parent.isDirectory() && !parent.mkdirs()) throw new IOException("Could not save the file.");
        try (java.io.OutputStream out = new java.io.FileOutputStream(part)) {
            long off = 0;
            for (;;) {
                Map<String, Object> m = new LinkedHashMap<>();
                m.put("op", "read");
                m.put("path", vpath);
                m.put("off", off);
                m.put("len", (long) READ);
                Map<String, Object> r = call(s, deviceId, m, 60_000);
                byte[] data = Base64.getDecoder().decode(r.get("data") instanceof String ? (String) r.get("data") : "");
                out.write(data);
                off += data.length;
                if (Boolean.TRUE.equals(r.get("eof")) || data.length == 0) break;
            }
        } catch (IOException | RuntimeException e) {
            part.delete();
            throw e;
        }
        Files.move(part.toPath(), dest.toPath(), StandardCopyOption.REPLACE_EXISTING);
    }

    /** Copies `src` into a folder of a paired device under a free name; the path it got there. */
    @SuppressWarnings("unchecked")
    public static String upload(Send s, String deviceId, io.github.hafijbge.meshdrop.engine.send.Source src, String vdir) throws IOException {
        Map<String, Object> l = new LinkedHashMap<>();
        l.put("op", "list");
        l.put("path", vdir);
        Map<String, Object> listed = call(s, deviceId, l, 20_000);
        java.util.Set<String> taken = new java.util.HashSet<>();
        if (listed.get("entries") instanceof List) {
            for (Object e : (List<Object>) listed.get("entries")) if (e instanceof Map) taken.add(String.valueOf(((Map<String, Object>) e).get("name")));
        }
        String name = src.name();
        int dot = name.lastIndexOf('.');
        String stem = dot > 0 ? name.substring(0, dot) : name;
        String ext = dot > 0 ? name.substring(dot) : "";
        String free = name;
        for (int i = 2; taken.contains(free); i++) free = stem + " (" + i + ")" + ext;
        String target = vdir.replaceAll("/+$", "") + "/" + free;
        long size = src.size();
        try (java.nio.channels.SeekableByteChannel ch = src.open()) {
            java.nio.ByteBuffer buf = java.nio.ByteBuffer.allocate(WRITE);
            long off = 0;
            for (;;) {
                ((java.nio.Buffer) buf).clear(); // Buffer: ByteBuffer.clear() is Java 9+, missing on Android 10
                while (buf.hasRemaining()) {
                    int r = ch.read(buf);
                    if (r < 0) break;
                }
                int n = ((java.nio.Buffer) buf).position();
                boolean done = off + n >= size || n < WRITE;
                Map<String, Object> m = new LinkedHashMap<>();
                m.put("op", "write");
                m.put("path", target);
                m.put("off", off);
                m.put("data", Base64.getEncoder().encodeToString(java.util.Arrays.copyOf(buf.array(), n)));
                m.put("done", done);
                call(s, deviceId, m, 60_000);
                off += n;
                if (done) break;
            }
        }
        return target;
    }
}
