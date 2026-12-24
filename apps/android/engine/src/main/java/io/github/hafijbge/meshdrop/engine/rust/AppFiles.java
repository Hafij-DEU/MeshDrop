package io.github.hafijbge.meshdrop.engine.rust;

import io.github.hafijbge.meshdrop.engine.EngineConfig;
import io.github.hafijbge.meshdrop.engine.recv.InboxSink;
import io.github.hafijbge.meshdrop.engine.send.FdSource;
import io.github.hafijbge.meshdrop.engine.send.SendItem;
import io.github.hafijbge.meshdrop.engine.send.Source;
import io.github.hafijbge.meshdrop.engine.sync.SyncFolder;
import io.github.hafijbge.meshdrop.engine.sync.SyncIgnore;
import io.github.hafijbge.meshdrop.engine.util.Hex;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/** Files the Rust core cannot open by path: finished files go to an InboxSink, sources come from a Resolver. */
final class AppFiles implements RustEngineCore.Files {
    static final String NO_FOLDER = "Reefora Drop lost access to this folder: choose it again";
    private final InboxSink sink;
    private final Source.Resolver resolver;
    private final EngineConfig.SyncFolders syncFolders;
    /** A sync round uses the network: the locks stay taken. */
    private final Runnable touch;
    private final Map<String, SyncFolder> folders = new ConcurrentHashMap<>();

    AppFiles(InboxSink sink, Source.Resolver resolver, EngineConfig.SyncFolders syncFolders, Runnable touch) {
        this.touch = touch;
        this.syncFolders = syncFolders;
        this.sink = sink;
        this.resolver = resolver;
    }

    @Override
    public Object answer(String op, Map<?, ?> q) throws Exception {
        String rel = (String) q.get("rel");
        switch (op) {
            case "inboxKind":
                return sink.kind(rel).name().toLowerCase(Locale.ROOT);
            case "inboxMkdirs":
                sink.mkdirs(rel);
                return null;
            case "inboxPublish":
                return sink.publishAs(rel, new File((String) q.get("path")), (String) q.get("mime"));
            case "inboxHash":
                return hash(rel);
            case "inboxLocate":
                return sink.locate(rel);
            case "syncCheck":
                folders.remove((String) q.get("folder")); // chosen again: look at it afresh
                folder(q);
                return null;
            case "syncList": {
                touch.run();
                List<Object> out = new ArrayList<>();
                for (SyncFolder.Entry e : folder(q).list(SyncIgnore::ignored)) out.add(Arrays.<Object>asList(e.rel, e.size, e.mtime));
                return out;
            }
            case "syncStat": {
                SyncFolder.Entry e = folder(q).stat(rel);
                return e == null ? null : Arrays.<Object>asList(e.size, e.mtime);
            }
            case "syncOpen": {
                File local = folder(q).localFile(rel);
                return local != null ? RustCore.args("path", local.getPath()) : RustCore.args("fd", (long) folder(q).detachFd(rel));
            }
            case "syncCommit":
                folder(q).commit(new File((String) q.get("path")), rel, ((Number) q.get("mtimeMs")).longValue());
                return null;
            case "syncRename":
                folder(q).move(rel, (String) q.get("to"));
                return null;
            case "syncExists":
                return folder(q).exists(rel);
            case "syncPruneTrash":
                folder(q).pruneTrash(((Number) q.get("before")).longValue());
                return null;
            case "srcOpen":
                return open((String) q.get("ref"));
            default:
                throw new IOException("unknown request " + op);
        }
    }

    /** A synced folder by its reference, opened on first use. */
    private SyncFolder folder(Map<?, ?> q) throws IOException {
        String ref = (String) q.get("folder");
        SyncFolder f = folders.get(ref);
        if (f == null) {
            try {
                f = syncFolders.open(ref);
            } catch (IOException | RuntimeException e) {
                throw new IOException(NO_FOLDER, e);
            }
            folders.put(ref, f);
        }
        return f;
    }

    private String hash(String rel) throws Exception {
        try (InputStream in = sink.open(rel)) {
            if (in == null) return null;
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            byte[] buf = new byte[1 << 16];
            for (int n; (n = in.read(buf)) > 0; ) md.update(buf, 0, n);
            return Hex.of(md.digest());
        }
    }

    private Map<String, Object> open(String ref) throws IOException {
        Source s = resolver.resolve(ref);
        long mtime = s.lastModified();
        if (s instanceof FdSource) return RustCore.args("fd", (long) ((FdSource) s).detachFd(), "mtimeMs", mtime);
        if (isPath(s.ref())) return RustCore.args("path", s.ref(), "mtimeMs", mtime);
        throw new IOException("cannot open " + ref);
    }

    private static boolean isPath(String ref) {
        return ref.startsWith("/");
    }

    /** A send item as the core takes it: plain paths by path, everything else by reference. */
    static Map<String, Object> item(SendItem i) throws IOException {
        if (i.kind == SendItem.Kind.TEXT) return RustCore.args("kind", "text", "text", i.text, "clipboard", i.clipboard);
        if (i.kind == SendItem.Kind.FILE) {
            if (isPath(i.source.ref())) return RustCore.args("kind", "file", "srcPath", i.source.ref());
            Map<String, Object> m = file(i.source.name(), i.source);
            m.put("kind", "ref");
            return m;
        }
        if (isPath(i.tree.ref())) return RustCore.args("kind", "dir", "srcPath", i.tree.ref());
        List<Object> files = new ArrayList<>();
        for (Source.Entry e : i.tree.files()) files.add(file(e.relPath, e.source));
        return RustCore.args("kind", "tree", "ref", i.tree.ref(), "name", i.tree.name(), "files", files, "emptyDirs", new ArrayList<Object>(i.tree.emptyDirs()));
    }

    /** Files for a guest or an internet link: a path, or a reference with its name. */
    static List<Object> sources(List<Source> files) {
        List<Object> out = new ArrayList<>();
        for (Source s : files) out.add(isPath(s.ref()) ? s.ref() : file(s.name(), s));
        return out;
    }

    private static Map<String, Object> file(String name, Source s) {
        return RustCore.args("ref", s.ref(), "name", name, "mime", s.mime());
    }
}
