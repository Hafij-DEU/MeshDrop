package io.github.hafijbge.meshdrop.engine.app;

import java.io.BufferedInputStream;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.URLDecoder;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.text.SimpleDateFormat;
import java.util.ArrayList;
import java.util.Base64;
import java.util.Date;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.TimeZone;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.function.Supplier;

/**
 * Device files for other apps on this phone (Harbor Files): a WebDAV address on 127.0.0.1 that shows each
 * paired device's shared folders, http://127.0.0.1:port/token/device/root/… Every request goes over the
 * trusted mesh link as the {kind:"fs"} messages of FsShare. The random token in the path keeps other apps out.
 */
public final class FsDav {
    /** A paired device: its id and its folder name in the bridge. */
    public static final class Device {
        public final String deviceId;
        public final String alias;

        public Device(String deviceId, String alias) {
            this.deviceId = deviceId;
            this.alias = alias;
        }
    }

    private static final class DavError extends Exception {
        final int status;

        DavError(int status) {
            super(String.valueOf(status));
            this.status = status;
        }
    }

    private static final class Entry {
        final String name;
        final boolean dir;
        final long size;
        final long mtime;

        Entry(String name, boolean dir, long size, long mtime) {
            this.name = name;
            this.dir = dir;
            this.size = size;
            this.mtime = mtime;
        }
    }

    /** The port tried first (as on the PC), so a saved address keeps working across restarts. */
    public static final int PORT = 47820;

    private final FsShare.Send send;
    private final Supplier<List<Device>> devices;
    private final String token;
    private ServerSocket server;
    private ExecutorService pool;

    public FsDav(FsShare.Send send, Supplier<List<Device>> devices, String token) {
        this.send = send;
        this.devices = devices;
        if (token == null || !token.matches("^[0-9a-f]{32,}$")) {
            byte[] b = new byte[20];
            new SecureRandom().nextBytes(b);
            StringBuilder s = new StringBuilder();
            for (byte x : b) s.append(String.format("%02x", x & 0xff));
            token = s.toString();
        }
        this.token = token;
    }

    public String token() {
        return token;
    }

    /** Starts (once) on 127.0.0.1; the port. */
    public synchronized int start() throws IOException {
        if (server != null) return server.getLocalPort();
        ServerSocket s = new ServerSocket();
        s.setReuseAddress(true);
        try {
            s.bind(new InetSocketAddress(InetAddress.getByName("127.0.0.1"), PORT)); // stable: Reefora Files keeps the address
        } catch (IOException busy) {
            s.close();
            s = new ServerSocket();
            s.setReuseAddress(true);
            s.bind(new InetSocketAddress(InetAddress.getByName("127.0.0.1"), 0));
        }
        server = s;
        pool = Executors.newCachedThreadPool(r -> {
            Thread t = new Thread(r, "meshdrop-dav");
            t.setDaemon(true);
            return t;
        });
        final ServerSocket ss = s;
        Thread t = new Thread(() -> {
            while (server == ss) {
                try {
                    Socket c = ss.accept();
                    pool.execute(() -> serve(c));
                } catch (IOException e) {
                    if (server != ss) return;
                }
            }
        }, "meshdrop-dav-accept");
        t.setDaemon(true);
        t.start();
        return s.getLocalPort();
    }

    public synchronized void stop() {
        ServerSocket s = server;
        server = null;
        try {
            if (s != null) s.close();
        } catch (IOException ignored) {
            // closing anyway
        }
        if (pool != null) pool.shutdownNow();
    }

    /** Folder names of the devices (aliases made unique) → device ids. */
    public Map<String, String> names() {
        Map<String, String> out = new LinkedHashMap<>();
        for (Device d : devices.get()) {
            String base = (d.alias == null || d.alias.trim().isEmpty() ? "Device" : d.alias.trim()).replace('/', '_').replace('\\', '_');
            String n = base;
            for (int i = 2; out.containsKey(n); i++) n = base + " (" + i + ")";
            out.put(n, d.deviceId);
        }
        return out;
    }

    // ---- one connection: requests until the client closes ------------------------------------

    private void serve(Socket sock) {
        try (Socket c = sock) {
            c.setSoTimeout(60_000);
            InputStream in = new BufferedInputStream(c.getInputStream());
            OutputStream out = new java.io.BufferedOutputStream(c.getOutputStream(), 64 * 1024);
            for (;;) {
                String line = readLine(in);
                if (line == null || line.isEmpty()) return;
                String[] rl = line.split(" ");
                if (rl.length != 3) return;
                Map<String, String> h = new LinkedHashMap<>();
                for (String l; (l = readLine(in)) != null && !l.isEmpty(); ) {
                    int i = l.indexOf(':');
                    if (i > 0) h.put(l.substring(0, i).trim().toLowerCase(Locale.ROOT), l.substring(i + 1).trim());
                    if (h.size() > 100) return;
                }
                Body body = new Body(in, h);
                boolean keep = !"close".equalsIgnoreCase(h.get("connection"));
                try {
                    handle(rl[0], rl[1], h, body, out);
                } catch (DavError e) {
                    body.drain();
                    empty(out, e.status, null);
                } catch (IOException | RuntimeException e) {
                    body.drain();
                    empty(out, 502, null);
                }
                out.flush();
                if (!keep) return;
            }
        } catch (IOException ignored) {
            // the client went away
        }
    }

    /** A request body: Content-Length or chunked, read as a stream. */
    private static final class Body extends InputStream {
        private final InputStream in;
        private final boolean chunked;
        private long left;
        private boolean done;

        Body(InputStream in, Map<String, String> h) {
            this.in = in;
            String te = h.get("transfer-encoding");
            chunked = te != null && te.toLowerCase(Locale.ROOT).contains("chunked");
            long n = 0;
            try {
                n = Long.parseLong(String.valueOf(h.getOrDefault("content-length", "0")).trim());
            } catch (NumberFormatException ignored) {
                // none
            }
            left = chunked ? 0 : Math.max(0, n);
            done = !chunked && left == 0;
        }

        @Override
        public int read() throws IOException {
            byte[] b = new byte[1];
            int n = read(b, 0, 1);
            return n < 0 ? -1 : b[0] & 0xff;
        }

        @Override
        public int read(byte[] b, int off, int len) throws IOException {
            if (done) return -1;
            if (left == 0 && chunked) {
                String line = readLine(in);
                if (line == null) throw new IOException("closed");
                int semi = line.indexOf(';');
                left = Long.parseLong((semi >= 0 ? line.substring(0, semi) : line).trim(), 16);
                if (left == 0) {
                    while (true) {
                        String t = readLine(in);
                        if (t == null || t.isEmpty()) break;
                    }
                    done = true;
                    return -1;
                }
            }
            int n = in.read(b, off, (int) Math.min(len, left));
            if (n < 0) throw new IOException("closed");
            left -= n;
            if (left == 0) {
                if (chunked) readLine(in);
                else done = true;
            }
            return n;
        }

        void drain() throws IOException {
            byte[] buf = new byte[16 * 1024];
            while (read(buf, 0, buf.length) >= 0) {
                // skip
            }
        }
    }

    private static String readLine(InputStream in) throws IOException {
        ByteArrayOutputStream b = new ByteArrayOutputStream();
        for (;;) {
            int c = in.read();
            if (c < 0) return b.size() == 0 ? null : b.toString("ISO-8859-1");
            if (c == '\n') break;
            if (c != '\r') b.write(c);
            if (b.size() > 8192) throw new IOException("line too long");
        }
        return b.toString("ISO-8859-1");
    }

    // ---- requests ------------------------------------------------------------------------------

    private static final class Target {
        List<String> segs;
        String deviceId;
        String vpath;
        boolean unknownDevice;
    }

    private Target parse(String url) {
        String p = url;
        int q = p.indexOf('?');
        if (q >= 0) p = p.substring(0, q);
        int scheme = p.indexOf("://");
        if (scheme >= 0) {
            int slash = p.indexOf('/', scheme + 3);
            p = slash < 0 ? "/" : p.substring(slash);
        }
        List<String> segs = new ArrayList<>();
        for (String s : p.split("/")) {
            if (s.isEmpty()) continue;
            String d;
            try {
                d = URLDecoder.decode(s.replace("+", "%2B"), "UTF-8");
            } catch (IllegalArgumentException | java.io.UnsupportedEncodingException e) {
                return null;
            }
            if (d.equals("..") || d.equals(".") || d.indexOf('\0') >= 0) return null;
            segs.add(d);
        }
        if (segs.isEmpty() || !segs.get(0).equals(token)) return null;
        Target t = new Target();
        t.segs = segs;
        if (segs.size() > 1) {
            t.deviceId = names().get(segs.get(1));
            t.unknownDevice = t.deviceId == null;
        }
        StringBuilder v = new StringBuilder();
        for (int i = 2; i < segs.size(); i++) v.append('/').append(segs.get(i));
        t.vpath = v.length() == 0 ? "/" : v.toString();
        return t;
    }

    private Map<String, Object> fs(String deviceId, Map<String, Object> msg, int ms) throws DavError {
        Map<String, Object> m = new LinkedHashMap<>();
        m.put("kind", "fs");
        m.putAll(msg);
        Map<String, Object> r;
        try {
            r = send.send(deviceId, m, ms);
        } catch (IOException e) {
            throw new DavError(502);
        }
        long st = r.get("status") instanceof Number ? ((Number) r.get("status")).longValue() : 0;
        if (st == 200) {
            @SuppressWarnings("unchecked")
            Map<String, Object> b = r.get("body") instanceof Map ? (Map<String, Object>) r.get("body") : new LinkedHashMap<>();
            return b;
        }
        throw new DavError(st == 404 ? 404 : st == 409 ? 409 : st == 403 ? 403 : 502);
    }

    private static Map<String, Object> op(Object... kv) {
        Map<String, Object> m = new LinkedHashMap<>();
        for (int i = 0; i < kv.length; i += 2) m.put((String) kv[i], kv[i + 1]);
        return m;
    }

    @SuppressWarnings("unchecked")
    private List<Entry> entries(Object list) {
        List<Entry> out = new ArrayList<>();
        if (!(list instanceof List)) return out;
        for (Object o : (List<Object>) list) {
            if (!(o instanceof Map)) continue;
            Map<String, Object> e = (Map<String, Object>) o;
            out.add(new Entry(String.valueOf(e.get("name")), Boolean.TRUE.equals(e.get("dir")),
                    e.get("size") instanceof Number ? ((Number) e.get("size")).longValue() : 0,
                    e.get("mtime") instanceof Number ? ((Number) e.get("mtime")).longValue() : 0));
        }
        return out;
    }

    @SuppressWarnings("unchecked")
    private List<Entry> roots(String deviceId) throws DavError {
        List<Entry> out = new ArrayList<>();
        Object rs = fs(deviceId, op("op", "roots"), 30_000).get("roots");
        if (rs instanceof List) for (Object o : (List<Object>) rs) if (o instanceof Map) out.add(new Entry(String.valueOf(((Map<String, Object>) o).get("name")), true, 0, 0));
        return out;
    }

    private Entry stat(Target t) throws DavError {
        if (t.unknownDevice) throw new DavError(404);
        int depth = t.segs.size() - 1;
        String name = t.segs.get(t.segs.size() - 1);
        if (depth <= 1) return new Entry(name, true, 0, 0);
        if (depth == 2) {
            for (Entry r : roots(t.deviceId)) if (r.name.equals(name)) return r;
            throw new DavError(404);
        }
        String parent = t.vpath.substring(0, t.vpath.lastIndexOf('/'));
        for (Entry e : entries(fs(t.deviceId, op("op", "list", "path", parent.isEmpty() ? "/" : parent), 30_000).get("entries"))) {
            if (e.name.equals(name)) return e;
        }
        throw new DavError(404);
    }

    private List<Entry> children(Target t) throws DavError {
        int depth = t.segs.size() - 1;
        List<Entry> out = new ArrayList<>();
        if (depth == 0) {
            for (String n : names().keySet()) out.add(new Entry(n, true, 0, 0));
            return out;
        }
        if (depth == 1) return roots(t.deviceId);
        return entries(fs(t.deviceId, op("op", "list", "path", t.vpath), 30_000).get("entries"));
    }

    private void handle(String m, String url, Map<String, String> h, Body body, OutputStream out) throws DavError, IOException {
        Target t = parse(url);
        if (t == null) throw new DavError(404);
        switch (m) {
            case "OPTIONS":
                body.drain();
                empty(out, 200, "DAV: 1\r\nAllow: OPTIONS, PROPFIND, GET, HEAD, PUT, MKCOL, DELETE, MOVE\r\n");
                return;
            case "PROPFIND":
                body.drain();
                propfind(t, h, out);
                return;
            case "GET":
            case "HEAD":
                body.drain();
                get(t, h, out, m.equals("HEAD"));
                return;
            default:
                break;
        }
        if (t.unknownDevice) throw new DavError(404);
        if (t.segs.size() < 4) throw new DavError(m.equals("PUT") || m.equals("MKCOL") ? 403 : 405);
        if (m.equals("PUT")) {
            put(t, body);
            empty(out, 201, null);
            return;
        }
        body.drain();
        if (m.equals("MKCOL")) {
            try {
                fs(t.deviceId, op("op", "mkdir", "path", t.vpath), 30_000);
            } catch (DavError e) {
                throw e.status == 409 ? new DavError(405) : e;
            }
            empty(out, 201, null);
        } else if (m.equals("DELETE")) {
            fs(t.deviceId, op("op", "delete", "path", t.vpath), 120_000);
            empty(out, 204, null);
        } else if (m.equals("MOVE")) {
            Target to = parse(String.valueOf(h.get("destination")));
            if (to == null || to.deviceId == null || !to.deviceId.equals(t.deviceId) || to.segs.size() < 4) throw new DavError(502);
            boolean existed = true;
            try {
                stat(to);
            } catch (DavError e) {
                if (e.status != 404) throw e;
                existed = false;
            }
            if (existed) {
                if ("F".equalsIgnoreCase(h.get("overwrite"))) throw new DavError(412);
                fs(t.deviceId, op("op", "delete", "path", to.vpath), 120_000);
            }
            fs(t.deviceId, op("op", "rename", "path", t.vpath, "to", to.vpath), 30_000);
            empty(out, existed ? 204 : 201, null);
        } else {
            throw new DavError(405);
        }
    }

    private static String enc(String s) {
        try {
            return URLEncoder.encode(s, "UTF-8").replace("+", "%20");
        } catch (java.io.UnsupportedEncodingException e) {
            return s;
        }
    }

    private static String href(List<String> segs, boolean dir) {
        StringBuilder b = new StringBuilder();
        for (String s : segs) b.append('/').append(enc(s));
        if (dir) b.append('/');
        return b.toString();
    }

    private static String xml(String s) {
        return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;").replace("\"", "&quot;");
    }

    private static String httpDate(long ms) {
        SimpleDateFormat f = new SimpleDateFormat("EEE, dd MMM yyyy HH:mm:ss 'GMT'", Locale.US);
        f.setTimeZone(TimeZone.getTimeZone("GMT"));
        return f.format(new Date(ms));
    }

    private static String mime(String name) {
        String n = name.toLowerCase(Locale.ROOT);
        String ext = n.substring(n.lastIndexOf('.') + 1);
        String t = java.net.URLConnection.guessContentTypeFromName(n);
        if (t != null) return t;
        switch (ext) {
            case "mp4": return "video/mp4";
            case "mkv": return "video/x-matroska";
            case "mp3": return "audio/mpeg";
            case "pdf": return "application/pdf";
            case "apk": return "application/vnd.android.package-archive";
            default: return "application/octet-stream";
        }
    }

    private void propfind(Target t, Map<String, String> h, OutputStream out) throws DavError, IOException {
        Entry self = stat(t);
        List<List<String>> segs = new ArrayList<>();
        List<Entry> rows = new ArrayList<>();
        segs.add(t.segs);
        rows.add(self);
        if (self.dir && !"0".equals(h.get("depth"))) {
            for (Entry c : children(t)) {
                List<String> s = new ArrayList<>(t.segs);
                s.add(c.name);
                segs.add(s);
                rows.add(c);
            }
        }
        StringBuilder x = new StringBuilder("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">");
        for (int i = 0; i < rows.size(); i++) {
            Entry e = rows.get(i);
            List<String> s = segs.get(i);
            x.append("<D:response><D:href>").append(xml(href(s, e.dir))).append("</D:href><D:propstat><D:prop>");
            x.append("<D:displayname>").append(xml(s.size() > 1 ? e.name : "MeshDrop")).append("</D:displayname>");
            x.append(e.dir ? "<D:resourcetype><D:collection/></D:resourcetype>" : "<D:resourcetype/>");
            if (e.mtime > 0) x.append("<D:getlastmodified>").append(httpDate(e.mtime)).append("</D:getlastmodified>");
            if (!e.dir) x.append("<D:getcontentlength>").append(e.size).append("</D:getcontentlength><D:getcontenttype>").append(xml(mime(e.name))).append("</D:getcontenttype>");
            x.append("</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>");
        }
        x.append("</D:multistatus>");
        byte[] b = x.toString().getBytes(StandardCharsets.UTF_8);
        head(out, 207, "Content-Type: application/xml; charset=utf-8\r\nContent-Length: " + b.length + "\r\n");
        out.write(b);
    }

    private void get(Target t, Map<String, String> h, OutputStream out, boolean headOnly) throws DavError, IOException {
        Entry e = stat(t);
        if (e.dir) {
            StringBuilder x = new StringBuilder("<!doctype html><meta charset=\"utf-8\"><ul>");
            for (Entry c : children(t)) {
                List<String> s = new ArrayList<>(t.segs);
                s.add(c.name);
                x.append("<li><a href=\"").append(xml(href(s, c.dir))).append("\">").append(xml(c.name)).append(c.dir ? "/" : "").append("</a></li>");
            }
            byte[] b = x.append("</ul>").toString().getBytes(StandardCharsets.UTF_8);
            head(out, 200, "Content-Type: text/html; charset=utf-8\r\nContent-Length: " + b.length + "\r\n");
            if (!headOnly) out.write(b);
            return;
        }
        long start = 0;
        long end = e.size - 1;
        int status = 200;
        java.util.regex.Matcher r = java.util.regex.Pattern.compile("^bytes=(\\d*)-(\\d*)$").matcher(String.valueOf(h.get("range")));
        if (r.matches() && e.size > 0) {
            if (!r.group(1).isEmpty()) {
                start = Long.parseLong(r.group(1));
                if (!r.group(2).isEmpty()) end = Math.min(end, Long.parseLong(r.group(2)));
            } else if (!r.group(2).isEmpty()) {
                start = Math.max(0, e.size - Long.parseLong(r.group(2)));
            }
            if (start > end || start >= e.size) {
                head(out, 416, "Content-Range: bytes */" + e.size + "\r\nContent-Length: 0\r\n");
                return;
            }
            status = 206;
        }
        long len = e.size == 0 ? 0 : end - start + 1;
        StringBuilder hd = new StringBuilder("Content-Type: ").append(mime(e.name)).append("\r\nContent-Length: ").append(len).append("\r\nAccept-Ranges: bytes\r\n");
        if (e.mtime > 0) hd.append("Last-Modified: ").append(httpDate(e.mtime)).append("\r\n");
        if (status == 206) hd.append("Content-Range: bytes ").append(start).append('-').append(end).append('/').append(e.size).append("\r\n");
        head(out, status, hd.toString());
        if (headOnly || len == 0) return;
        long off = start;
        while (off <= end) {
            long want = Math.min(FsShare.READ, end - off + 1);
            Map<String, Object> rd = fs(t.deviceId, op("op", "read", "path", t.vpath, "off", off, "len", want), 60_000);
            byte[] data = Base64.getDecoder().decode(rd.get("data") instanceof String ? (String) rd.get("data") : "");
            if (data.length == 0) throw new IOException("short read"); // the length is promised: close instead
            out.write(data);
            off += data.length;
        }
    }

    private void put(Target t, Body body) throws DavError, IOException {
        byte[] buf = new byte[FsShare.WRITE];
        long off = 0;
        int n = fill(body, buf);
        for (;;) {
            byte[] next = new byte[FsShare.WRITE];
            int m = n == buf.length ? fill(body, next) : 0;
            boolean done = m == 0;
            fs(t.deviceId, op("op", "write", "path", t.vpath, "off", off, "data", Base64.getEncoder().encodeToString(java.util.Arrays.copyOf(buf, n)), "done", done), 60_000);
            off += n;
            if (done) return;
            buf = next;
            n = m;
        }
    }

    private static int fill(InputStream in, byte[] buf) throws IOException {
        int n = 0;
        while (n < buf.length) {
            int r = in.read(buf, n, buf.length - n);
            if (r < 0) break;
            n += r;
        }
        return n;
    }

    private static void head(OutputStream out, int status, String headers) throws IOException {
        String reason = status == 200 ? "OK" : status == 201 ? "Created" : status == 204 ? "No Content" : status == 206 ? "Partial Content"
                : status == 207 ? "Multi-Status" : status == 404 ? "Not Found" : status == 403 ? "Forbidden" : status == 405 ? "Method Not Allowed" : "Status";
        out.write(("HTTP/1.1 " + status + " " + reason + "\r\n" + headers + "\r\n").getBytes(StandardCharsets.ISO_8859_1));
    }

    private static void empty(OutputStream out, int status, String extra) throws IOException {
        head(out, status, (extra == null ? "" : extra) + (status == 204 ? "" : "Content-Length: 0\r\n"));
    }
}
