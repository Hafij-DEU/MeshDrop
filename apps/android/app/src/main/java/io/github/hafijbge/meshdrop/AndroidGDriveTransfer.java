package io.github.hafijbge.meshdrop;

import android.content.Context;
import android.content.SharedPreferences;
import android.database.Cursor;
import android.net.Uri;
import android.os.Environment;
import android.provider.OpenableColumns;
import java.io.BufferedInputStream;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import io.github.hafijbge.meshdrop.engine.rust.RustCore;
import org.json.JSONArray;
import org.json.JSONObject;

/**
 * Persistent, restart-resumable Google Drive upload & download manager for Android.
 * - Uploads use Google Drive Resumable Upload API (uploadType=resumable), saving sessionUri + offset.
 * - Downloads use HTTP Range resumption into Download/MeshDrop/<name>.part, renaming on completion.
 * - Queue state persists in SharedPreferences so unfinished transfers resume cleanly after app/device restart.
 */
final class AndroidGDriveTransfer {
    private static final String PREFS = "meshdrop_gdrive_queue";
    private static final String KEY_JOBS = "jobs_v1";
    private static final String KEY_ACCESS = "access_token";
    private static final String KEY_REFRESH = "refresh_token";
    /** The person's own Google keys: "own" for the next sign-in, "token" the ones the current sign-in was made with. */
    private static final String KEYS_OWN = "own_client";
    private static final String KEYS_TOKEN = "token_client";
    private static final int CHUNK_SIZE = 2 * 1024 * 1024; // 2 MiB (multiple of 256 KiB)

    private static AndroidGDriveTransfer INSTANCE;
    private final Context ctx;
    private final SharedPreferences prefs;
    private final ExecutorService pool = Executors.newFixedThreadPool(3);
    private final List<Job> jobs = new ArrayList<>();
    private final ConcurrentHashMap<String, Boolean> paused = new ConcurrentHashMap<>();
    private final ConcurrentHashMap<String, Boolean> cancelled = new ConcurrentHashMap<>();
    private final ConcurrentHashMap<String, Boolean> running = new ConcurrentHashMap<>();

    static final class Job {
        String id;
        String direction; // "upload" | "download"
        String fileName;
        String localUri; // content:// or file path
        String driveFileId;
        String parentId;
        String sessionUri;
        long totalBytes;
        long doneBytes;
        String status; // "active" | "paused" | "completed" | "failed"
        String error;
        boolean verified;
        String verifiedAlgo;
        boolean rustEngine;
        long updatedAt;
    }

    private AndroidGDriveTransfer(Context ctx) {
        this.ctx = ctx.getApplicationContext();
        this.prefs = this.ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        loadJobs();
    }

    static synchronized AndroidGDriveTransfer of(Context ctx) {
        if (INSTANCE == null) INSTANCE = new AndroidGDriveTransfer(ctx);
        return INSTANCE;
    }

    synchronized void setTokens(String accessToken, String refreshToken) {
        SharedPreferences.Editor e = prefs.edit();
        if (accessToken != null && !accessToken.isEmpty()) e.putString(KEY_ACCESS, accessToken);
        if (refreshToken != null && !refreshToken.isEmpty()) e.putString(KEY_REFRESH, refreshToken);
        e.apply();
        autoResumeAll();
    }

    private String[] keys(String which) {
        String id = prefs.getString(which + "_id", "");
        String secret = prefs.getString(which + "_secret", "");
        return id.isEmpty() || secret.isEmpty() ? null : new String[] {id, secret};
    }

    private void putKeys(String which, String[] keys) {
        prefs.edit()
                .putString(which + "_id", keys == null ? "" : keys[0])
                .putString(which + "_secret", keys == null ? "" : keys[1])
                .apply();
    }

    String[] ownKeys() {
        return keys(KEYS_OWN);
    }

    String[] tokenKeys() {
        return keys(KEYS_TOKEN);
    }

    /** The keys for full access that came with an accepted request; null: none, so the app's. */
    String[] accessKeys() {
        return "accepted".equals(prefs.getString("access_state", "")) ? keys("access") : null;
    }

    /** Asks the developer for Full Drive access. The answer comes with {@link #checkAccess}. */
    Map<String, Object> requestAccess(String email, String note) throws java.io.IOException {
        String token = String.valueOf(AndroidGDriveAuth.core("driveAskAccess", "email", email, "note", note).get("token"));
        putKeys("access", null);
        prefs.edit().putString("access_token", token).putString("access_state", "waiting").putLong("access_asked", System.currentTimeMillis()).apply();
        return access();
    }

    /** The request with the developer's newest answer; null: there is none. */
    Map<String, Object> checkAccess() throws java.io.IOException {
        String token = prefs.getString("access_token", "");
        if (token.isEmpty()) return null;
        Map<?, ?> r = AndroidGDriveAuth.core("driveAccessState", "token", token);
        String state = String.valueOf(r.get("state"));
        if ("unknown".equals(state)) { // deleted by the developer: the person can ask again
            putKeys("access", null);
            prefs.edit().remove("access_token").remove("access_state").remove("access_asked").apply();
            return null;
        }
        putKeys("access", r.get("clientId") == null || r.get("clientSecret") == null ? null
                : new String[] {String.valueOf(r.get("clientId")), String.valueOf(r.get("clientSecret"))});
        prefs.edit().putString("access_state", state).apply();
        return access();
    }

    private Map<String, Object> access() {
        Map<String, Object> m = new HashMap<>();
        m.put("state", prefs.getString("access_state", ""));
        m.put("asked", prefs.getLong("access_asked", 0));
        return m;
    }

    /** Two empty texts forget the keys. The current sign-in keeps the keys it was made with. */
    String setOwnKeys(String clientId, String clientSecret) {
        String id = clientId.trim();
        String secret = clientSecret.trim();
        if (id.isEmpty() && secret.isEmpty()) {
            putKeys(KEYS_OWN, null);
            return "";
        }
        if (!id.matches("[\\w-]+\\.apps\\.googleusercontent\\.com")) {
            throw new IllegalArgumentException("This is not a Google client ID. It ends with .apps.googleusercontent.com.");
        }
        if (secret.isEmpty() || secret.matches(".*\\s.*")) {
            throw new IllegalArgumentException("Paste the client secret that belongs to this client ID.");
        }
        putKeys(KEYS_OWN, new String[] {id, secret});
        return id;
    }

    /** The tokens of a new sign-in, and the keys it was made with (null: the app's). */
    synchronized void signedIn(Map<String, Object> tok, String[] keys) {
        putKeys(KEYS_TOKEN, keys);
        setTokens(String.valueOf(tok.get("accessToken")), String.valueOf(tok.get("refreshToken")));
    }

    private String getAccessToken(boolean forceRefresh) throws Exception {
        String tok = prefs.getString(KEY_ACCESS, "");
        String rt = prefs.getString(KEY_REFRESH, "");
        if ((forceRefresh || tok.isEmpty()) && !rt.isEmpty()) {
            Map<String, Object> r = AndroidGDriveAuth.refresh(rt, tokenKeys());
            String fresh = String.valueOf(r.get("accessToken"));
            if (!fresh.isEmpty()) {
                prefs.edit().putString(KEY_ACCESS, fresh).apply();
                return fresh;
            }
        }
        if (tok.isEmpty()) throw new IllegalStateException("Sign in with Google Drive first.");
        return tok;
    }

    synchronized List<Map<String, Object>> list() {
        autoResumeAll();
        List<Map<String, Object>> out = new ArrayList<>();
        for (Job j : jobs) {
            Map<String, Object> m = new HashMap<>();
            m.put("id", j.id);
            m.put("direction", j.direction);
            m.put("fileName", j.fileName);
            m.put("totalBytes", j.totalBytes);
            m.put("doneBytes", j.doneBytes);
            m.put("status", j.status);
            m.put("error", j.error == null ? "" : j.error);
            m.put("verified", j.verified);
            m.put("verifiedAlgo", j.verifiedAlgo == null ? "" : j.verifiedAlgo);
            m.put("rustEngine", j.rustEngine);
            m.put("updatedAt", j.updatedAt);
            out.add(m);
        }
        return out;
    }

    /** Native HTTPS Drive folder listing (bypasses WebView CORS + auto-refreshes expired tokens). */
    List<Map<String, Object>> listFiles(String parentId, String search) throws Exception {
        if (RustCore.chosen()) {
            List<Map<String, Object>> out = new ArrayList<>();
            for (Object f : (List<?>) withToken(t -> core("driveList", "token", t, "parentId", parentId, "search", search, "natural", true, "shared", true))) out.add(row(f));
            return out;
        }
        String token = getAccessToken(false);
        String pid = (parentId == null || parentId.isEmpty()) ? "root" : parentId;
        String q = (search != null && !search.trim().isEmpty())
                ? "trashed = false and name contains '" + search.trim().replace("'", "\\'") + "'"
                : "'" + pid.replace("'", "\\'") + "' in parents and trashed = false";
        String urlStr = "https://www.googleapis.com/drive/v3/files"
                + "?q=" + java.net.URLEncoder.encode(q, "UTF-8")
                + "&pageSize=200"
                + "&orderBy=" + java.net.URLEncoder.encode("folder,name_natural", "UTF-8")
                + "&fields=" + java.net.URLEncoder.encode("files(id,name,mimeType,size,md5Checksum,sha256Checksum,modifiedTime)", "UTF-8")
                + "&supportsAllDrives=true&includeItemsFromAllDrives=true";

        for (int attempt = 0; attempt < 2; attempt++) {
            HttpURLConnection conn = (HttpURLConnection) new URL(urlStr).openConnection();
            conn.setRequestMethod("GET");
            conn.setConnectTimeout(15_000);
            conn.setReadTimeout(20_000);
            conn.setRequestProperty("Authorization", "Bearer " + token);
            int code = conn.getResponseCode();
            if (code == 401 && attempt == 0) {
                conn.disconnect();
                token = getAccessToken(true);
                continue;
            }
            InputStream is = (code >= 200 && code < 300) ? conn.getInputStream() : conn.getErrorStream();
            String body = readUtf8(is);
            conn.disconnect();
            if (code < 200 || code >= 300) {
                String msg = "Drive error (" + code + ")";
                try {
                    String em = new JSONObject(body).optJSONObject("error").optString("message", "");
                    if (!em.isEmpty()) msg = em;
                } catch (Exception ignored) {}
                throw new IllegalStateException(msg);
            }
            JSONArray arr = new JSONObject(body).optJSONArray("files");
            List<Map<String, Object>> out = new ArrayList<>();
            if (arr != null) {
                for (int i = 0; i < arr.length(); i++) {
                    JSONObject f = arr.getJSONObject(i);
                    String mime = f.optString("mimeType", "");
                    Map<String, Object> m = new HashMap<>();
                    m.put("id", f.optString("id", ""));
                    m.put("name", f.optString("name", ""));
                    m.put("mimeType", mime);
                    m.put("size", Long.parseLong(f.optString("size", "0").isEmpty() ? "0" : f.optString("size", "0")));
                    m.put("md5Checksum", f.optString("md5Checksum", ""));
                    m.put("modifiedTime", f.optString("modifiedTime", ""));
                    m.put("isFolder", "application/vnd.google-apps.folder".equals(mime));
                    out.add(m);
                }
            }
            return out;
        }
        return new ArrayList<>();
    }

    /** Creates a new folder in Google Drive inside parentId. */
    Map<String, Object> createFolder(String name, String parentId) throws Exception {
        if (RustCore.chosen()) return row(withToken(t -> core("driveFolder", "token", t, "name", name, "parentId", parentId)));
        String token = getAccessToken(false);
        JSONObject meta = new JSONObject();
        meta.put("name", name);
        meta.put("mimeType", "application/vnd.google-apps.folder");
        if (parentId != null && !parentId.isEmpty() && !"root".equals(parentId)) {
            JSONArray parents = new JSONArray();
            parents.put(parentId);
            meta.put("parents", parents);
        }
        byte[] body = meta.toString().getBytes(StandardCharsets.UTF_8);
        for (int attempt = 0; attempt < 2; attempt++) {
            HttpURLConnection conn = (HttpURLConnection) new URL("https://www.googleapis.com/drive/v3/files?fields=id,name").openConnection();
            conn.setRequestMethod("POST");
            conn.setDoOutput(true);
            conn.setConnectTimeout(15_000);
            conn.setReadTimeout(15_000);
            conn.setRequestProperty("Authorization", "Bearer " + token);
            conn.setRequestProperty("Content-Type", "application/json; charset=UTF-8");
            try (OutputStream os = conn.getOutputStream()) {
                os.write(body);
            }
            int code = conn.getResponseCode();
            if (code == 401 && attempt == 0) {
                conn.disconnect();
                token = getAccessToken(true);
                continue;
            }
            InputStream is = (code >= 200 && code < 300) ? conn.getInputStream() : conn.getErrorStream();
            String resp = readUtf8(is);
            conn.disconnect();
            if (code < 200 || code >= 300) throw new IllegalStateException("Create folder failed (HTTP " + code + ")");
            JSONObject o = new JSONObject(resp);
            Map<String, Object> r = new HashMap<>();
            r.put("id", o.optString("id", ""));
            r.put("name", o.optString("name", name));
            return r;
        }
        throw new IllegalStateException("Create folder failed");
    }

    synchronized Map<String, Object> enqueueUploads(List<String> uris, String parentId) {
        int count = 0;
        for (String uStr : uris) {
            if (uStr == null || uStr.isEmpty()) continue;
            Uri uri = Uri.parse(uStr);
            String name = "file";
            long size = 0;
            try (Cursor c = ctx.getContentResolver().query(uri, new String[] {OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE}, null, null, null)) {
                if (c != null && c.moveToFirst()) {
                    int ni = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                    int si = c.getColumnIndex(OpenableColumns.SIZE);
                    if (ni >= 0 && c.getString(ni) != null) name = c.getString(ni);
                    if (si >= 0 && !c.isNull(si)) size = c.getLong(si);
                }
            } catch (Exception ignored) {
                File f = new File(uStr);
                if (f.exists()) {
                    name = f.getName();
                    size = f.length();
                }
            }
            Job j = new Job();
            j.id = UUID.randomUUID().toString();
            j.direction = "upload";
            j.fileName = name;
            j.localUri = uStr;
            j.parentId = (parentId == null || parentId.isEmpty()) ? "root" : parentId;
            j.totalBytes = size;
            j.doneBytes = 0;
            j.status = "active";
            j.updatedAt = System.currentTimeMillis();
            jobs.add(0, j);
            count++;
            schedule(j);
        }
        saveJobs();
        Map<String, Object> r = new HashMap<>();
        r.put("queued", count);
        return r;
    }

    synchronized Map<String, Object> enqueueDownload(String fileId, String fileName, long size) {
        Job j = new Job();
        j.id = UUID.randomUUID().toString();
        j.direction = "download";
        j.driveFileId = fileId;
        j.fileName = (fileName == null || fileName.isEmpty()) ? "download" : fileName;
        File dir = new File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "MeshDrop");
        dir.mkdirs();
        j.localUri = new File(dir, sanitizeSegment(j.fileName)).getAbsolutePath();
        j.totalBytes = size;
        j.doneBytes = 0;
        j.status = "active";
        j.updatedAt = System.currentTimeMillis();
        jobs.add(0, j);
        saveJobs();
        schedule(j);
        Map<String, Object> r = new HashMap<>();
        r.put("id", j.id);
        r.put("path", j.localUri);
        return r;
    }

    /** Recursively lists a Google Drive folder (with pagination) and queues every file into Download/MeshDrop/<folderName>/... */
    Map<String, Object> enqueueDownloadFolder(String folderId, String folderName) throws Exception {
        String safeRoot = sanitizeSegment((folderName == null || folderName.isEmpty()) ? "DriveFolder" : folderName);
        File baseDir = new File(new File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "MeshDrop"), safeRoot);
        baseDir.mkdirs();
        List<Job> queued = new ArrayList<>();
        collectFolderDownloads(folderId, baseDir, safeRoot, queued);
        synchronized (this) {
            for (int i = queued.size() - 1; i >= 0; i--) {
                Job j = queued.get(i);
                jobs.add(0, j);
            }
            saveJobs();
            for (Job j : queued) schedule(j);
        }
        Map<String, Object> r = new HashMap<>();
        r.put("queued", queued.size());
        r.put("path", baseDir.getAbsolutePath());
        return r;
    }

    private void collectFolderDownloads(String folderId, File localDir, String relPrefix, List<Job> out) throws Exception {
        localDir.mkdirs();
        if (RustCore.chosen()) {
            for (Object o : (List<?>) withToken(t -> core("driveList", "token", t, "parentId", folderId, "natural", true, "shared", true))) {
                Map<String, Object> f = row(o);
                String name = sanitizeSegment((String) f.get("name"));
                String mime = String.valueOf(f.get("mimeType"));
                if (Boolean.TRUE.equals(f.get("isFolder"))) {
                    collectFolderDownloads((String) f.get("id"), new File(localDir, name), relPrefix + "/" + name, out);
                } else if (!mime.startsWith("application/vnd.google-apps.")) {
                    Job j = new Job();
                    j.id = UUID.randomUUID().toString();
                    j.direction = "download";
                    j.driveFileId = (String) f.get("id");
                    j.fileName = relPrefix + "/" + name;
                    j.localUri = new File(localDir, name).getAbsolutePath();
                    j.totalBytes = ((Number) f.get("size")).longValue();
                    j.status = "active";
                    j.updatedAt = System.currentTimeMillis();
                    out.add(j);
                }
            }
            return;
        }
        String pageToken = null;
        do {
            String token = getAccessToken(false);
            String q = "'" + folderId.replace("'", "\\'") + "' in parents and trashed = false";
            StringBuilder urlSb = new StringBuilder("https://www.googleapis.com/drive/v3/files")
                    .append("?q=").append(java.net.URLEncoder.encode(q, "UTF-8"))
                    .append("&pageSize=200")
                    .append("&orderBy=").append(java.net.URLEncoder.encode("folder,name_natural", "UTF-8"))
                    .append("&fields=").append(java.net.URLEncoder.encode("nextPageToken,files(id,name,mimeType,size)", "UTF-8"))
                    .append("&supportsAllDrives=true&includeItemsFromAllDrives=true");
            if (pageToken != null && !pageToken.isEmpty()) {
                urlSb.append("&pageToken=").append(java.net.URLEncoder.encode(pageToken, "UTF-8"));
            }
            JSONObject page = null;
            for (int attempt = 0; attempt < 2; attempt++) {
                HttpURLConnection conn = (HttpURLConnection) new URL(urlSb.toString()).openConnection();
                conn.setRequestMethod("GET");
                conn.setConnectTimeout(15_000);
                conn.setReadTimeout(20_000);
                conn.setRequestProperty("Authorization", "Bearer " + token);
                int code = conn.getResponseCode();
                if (code == 401 && attempt == 0) {
                    conn.disconnect();
                    token = getAccessToken(true);
                    continue;
                }
                InputStream is = (code >= 200 && code < 300) ? conn.getInputStream() : conn.getErrorStream();
                String body = readUtf8(is);
                conn.disconnect();
                if (code < 200 || code >= 300) throw new IllegalStateException("Drive folder scan failed (HTTP " + code + ")");
                page = new JSONObject(body);
                break;
            }
            if (page == null) break;
            JSONArray arr = page.optJSONArray("files");
            if (arr != null) {
                for (int i = 0; i < arr.length(); i++) {
                    JSONObject f = arr.getJSONObject(i);
                    String id = f.optString("id", "");
                    String name = sanitizeSegment(f.optString("name", "file"));
                    String mime = f.optString("mimeType", "");
                    if ("application/vnd.google-apps.folder".equals(mime)) {
                        collectFolderDownloads(id, new File(localDir, name), relPrefix + "/" + name, out);
                    } else if (!mime.startsWith("application/vnd.google-apps.")) {
                        long size = Long.parseLong(f.optString("size", "0").isEmpty() ? "0" : f.optString("size", "0"));
                        Job j = new Job();
                        j.id = UUID.randomUUID().toString();
                        j.direction = "download";
                        j.driveFileId = id;
                        j.fileName = relPrefix + "/" + name;
                        j.localUri = new File(localDir, name).getAbsolutePath();
                        j.totalBytes = size;
                        j.doneBytes = 0;
                        j.status = "active";
                        j.updatedAt = System.currentTimeMillis();
                        out.add(j);
                    }
                }
            }
            pageToken = page.optString("nextPageToken", "");
        } while (!pageToken.isEmpty());
    }

    private static String sanitizeSegment(String name) {
        String s = (name == null ? "file" : name).replace('/', '_').replace('\\', '_').trim();
        if (s.isEmpty() || ".".equals(s) || "..".equals(s)) return "file";
        return s;
    }

    synchronized void pause(String id) {
        paused.put(id, true);
        for (Job j : jobs) {
            if (j.id.equals(id) && "active".equals(j.status)) {
                j.status = "paused";
                j.updatedAt = System.currentTimeMillis();
            }
        }
        saveJobs();
    }

    synchronized void resume(String id) {
        paused.remove(id);
        cancelled.remove(id);
        for (Job j : jobs) {
            if (j.id.equals(id) && !"completed".equals(j.status)) {
                j.status = "active";
                j.error = null;
                j.updatedAt = System.currentTimeMillis();
                schedule(j);
            }
        }
        saveJobs();
    }

    synchronized void cancel(String id) {
        cancelled.put(id, true);
        paused.remove(id);
        jobs.removeIf(j -> j.id.equals(id));
        saveJobs();
    }

    synchronized void clearCompleted() {
        jobs.removeIf(j -> "completed".equals(j.status));
        saveJobs();
    }

    private synchronized void autoResumeAll() {
        for (Job j : jobs) {
            if ("active".equals(j.status) && !Boolean.TRUE.equals(running.get(j.id))) {
                schedule(j);
            }
        }
    }

    private void schedule(Job j) {
        if (Boolean.TRUE.equals(running.putIfAbsent(j.id, true))) return;
        pool.execute(() -> {
            try {
                if (RustCore.chosen()) runInCore(j);
                else if ("upload".equals(j.direction)) runUpload(j);
                else runDownload(j);
            } catch (Exception e) {
                synchronized (this) {
                    if (!Boolean.TRUE.equals(paused.get(j.id)) && !Boolean.TRUE.equals(cancelled.get(j.id))) {
                        j.status = "failed";
                        j.error = e.getMessage() != null ? e.getMessage() : e.toString();
                        j.updatedAt = System.currentTimeMillis();
                        saveJobs();
                    }
                }
            } finally {
                running.remove(j.id);
            }
        });
    }

    // ---- in the Rust core (core-rs/src/drive.rs); the Java loops below serve while the "Rust engine" setting is off

    private interface WithToken {
        Object call(String token) throws Exception;
    }

    private static Object core(String method, Object... kv) throws IOException {
        return RustCore.call("drive", RustCore.args("method", method, "args", RustCore.args(kv)));
    }

    @SuppressWarnings("unchecked")
    private static Map<String, Object> row(Object o) {
        return (Map<String, Object>) o;
    }

    /** `c` with the saved token, and once more with a new one when Google says it is no longer good. */
    private Object withToken(WithToken c) throws Exception {
        try {
            return c.call(getAccessToken(false));
        } catch (IOException e) {
            if (!String.valueOf(e.getMessage()).contains("(401)")) throw e;
            return c.call(getAccessToken(true));
        }
    }

    private void runInCore(Job j) throws Exception {
        for (boolean fresh = false; ; fresh = true) {
            Map<String, Object> end = followInCore(j, getAccessToken(fresh));
            if (end == null) return;
            if (Boolean.TRUE.equals(end.get("ok"))) {
                synchronized (this) {
                    j.doneBytes = ((Number) end.get("bytes")).longValue();
                    j.totalBytes = j.doneBytes;
                    j.verified = end.get("verified") != null;
                    j.verifiedAlgo = j.verified ? (String) end.get("verified") : "";
                    j.rustEngine = true;
                    j.status = "completed";
                    j.error = null;
                    j.updatedAt = System.currentTimeMillis();
                    saveJobs();
                }
                return;
            }
            Object status = end.get("status");
            if (fresh || !(status instanceof Number) || ((Number) status).intValue() != 401) throw new IOException(String.valueOf(end.get("error")));
        }
    }

    /** Runs the job in the core and keeps its row and the saved queue up to date; null when it was paused or cancelled. */
    private Map<String, Object> followInCore(Job j, String token) throws Exception {
        boolean up = "upload".equals(j.direction);
        Map<String, Object> args = RustCore.args("direction", j.direction, "token", token, "chunk", (long) CHUNK_SIZE, "name", j.fileName);
        if (up) {
            args.put("driveId", j.parentId);
            args.put("session", j.sessionUri);
            args.put("total", j.totalBytes);
            Uri uri = Uri.parse(j.localUri);
            if ("content".equals(uri.getScheme())) {
                android.os.ParcelFileDescriptor fd = ctx.getContentResolver().openFileDescriptor(uri, "r");
                if (fd == null) throw new IllegalStateException("Cannot read selected file.");
                args.put("fd", (long) fd.detachFd()); // the core closes it
            } else args.put("path", j.localUri);
        } else {
            args.put("driveId", j.driveFileId);
            args.put("path", j.localUri);
            args.put("mkdir", true);
        }
        Object id = RustCore.call("drive", RustCore.args("method", "driveStart", "args", args));
        Object seen = 0L;
        while (true) {
            Map<String, Object> s = row(core("driveWait", "id", id, "seen", seen, "ms", 700L));
            Map<String, Object> end = row(s.get("end"));
            if (Boolean.TRUE.equals(cancelled.get(j.id)) || Boolean.TRUE.equals(paused.get(j.id))) {
                if (end == null) core("driveStop", "id", id);
                synchronized (this) { saveJobs(); }
                return null;
            }
            if (!seen.equals(s.get("version"))) {
                seen = s.get("version");
                synchronized (this) {
                    if (up) j.sessionUri = (String) s.get("session");
                    j.doneBytes = ((Number) s.get("done")).longValue();
                    if (s.get("total") instanceof Number && ((Number) s.get("total")).longValue() > 0) j.totalBytes = ((Number) s.get("total")).longValue();
                    j.updatedAt = System.currentTimeMillis();
                    saveJobs();
                }
            }
            if (end != null) return end;
        }
    }

    private void runUpload(Job j) throws Exception {
        String token = getAccessToken(false);
        // 1. Start or resume resumable upload session
        if (j.sessionUri == null || j.sessionUri.isEmpty()) {
            j.sessionUri = initResumableUpload(j, token);
            synchronized (this) { saveJobs(); }
        } else {
            // Query server for exact committed offset after app/device restart
            long serverOff = queryUploadOffset(j.sessionUri, j.totalBytes);
            if (serverOff < 0) {
                j.sessionUri = initResumableUpload(j, getAccessToken(true));
                j.doneBytes = 0;
            } else {
                j.doneBytes = serverOff;
            }
            synchronized (this) { saveJobs(); }
        }

        Uri uri = Uri.parse(j.localUri);
        InputStream raw = "content".equals(uri.getScheme())
                ? ctx.getContentResolver().openInputStream(uri)
                : new java.io.FileInputStream(new File(j.localUri));
        if (raw == null) throw new IllegalStateException("Cannot read selected file.");

        try (InputStream in = new BufferedInputStream(raw)) {
            if (j.doneBytes > 0) {
                long toSkip = j.doneBytes;
                while (toSkip > 0) {
                    long sk = in.skip(toSkip);
                    if (sk <= 0) break;
                    toSkip -= sk;
                }
            }
            byte[] buf = new byte[CHUNK_SIZE];
            while (true) {
                if (Boolean.TRUE.equals(cancelled.get(j.id)) || Boolean.TRUE.equals(paused.get(j.id))) return;
                int got = readFully(in, buf);
                if (got <= 0) break;
                long start = j.doneBytes;
                long end = start + got - 1;
                long total = j.totalBytes > 0 ? j.totalBytes : (got < CHUNK_SIZE ? end + 1 : -1);
                String range = "bytes " + start + "-" + end + "/" + (total > 0 ? String.valueOf(total) : "*");

                HttpURLConnection conn = (HttpURLConnection) new URL(j.sessionUri).openConnection();
                conn.setRequestMethod("PUT");
                conn.setDoOutput(true);
                conn.setConnectTimeout(20_000);
                conn.setReadTimeout(60_000);
                conn.setFixedLengthStreamingMode(got);
                conn.setRequestProperty("Content-Range", range);
                try (OutputStream os = conn.getOutputStream()) {
                    os.write(buf, 0, got);
                }
                int code = conn.getResponseCode();
                String respBody = "";
                if (code == 200 || code == 201) {
                    try {
                        respBody = readUtf8(conn.getInputStream());
                    } catch (Exception ignored) {}
                }
                conn.disconnect();
                if (code == 200 || code == 201) {
                    String uploadedId = "";
                    try { uploadedId = new JSONObject(respBody).optString("id", ""); } catch (Exception ignored) {}
                    verifyTransfer(j, uploadedId, token);
                    synchronized (this) {
                        j.doneBytes = end + 1;
                        if (j.totalBytes <= 0) j.totalBytes = j.doneBytes;
                        j.status = "completed";
                        j.error = null;
                        j.updatedAt = System.currentTimeMillis();
                        saveJobs();
                    }
                    return;
                } else if (code == 308) {
                    synchronized (this) {
                        j.doneBytes = end + 1;
                        j.updatedAt = System.currentTimeMillis();
                        saveJobs();
                    }
                } else {
                    throw new IllegalStateException("Upload chunk failed (HTTP " + code + ")");
                }
            }
            synchronized (this) {
                j.status = "completed";
                j.updatedAt = System.currentTimeMillis();
                saveJobs();
            }
        }
    }

    private String initResumableUpload(Job j, String token) throws Exception {
        JSONObject meta = new JSONObject();
        meta.put("name", j.fileName);
        if (j.parentId != null && !j.parentId.isEmpty() && !"root".equals(j.parentId)) {
            JSONArray parents = new JSONArray();
            parents.put(j.parentId);
            meta.put("parents", parents);
        }
        byte[] body = meta.toString().getBytes(StandardCharsets.UTF_8);
        for (int attempt = 0; attempt < 2; attempt++) {
            HttpURLConnection conn = (HttpURLConnection) new URL("https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable").openConnection();
            conn.setRequestMethod("POST");
            conn.setDoOutput(true);
            conn.setConnectTimeout(15_000);
            conn.setReadTimeout(15_000);
            conn.setRequestProperty("Authorization", "Bearer " + token);
            conn.setRequestProperty("Content-Type", "application/json; charset=UTF-8");
            if (j.totalBytes > 0) conn.setRequestProperty("X-Upload-Content-Length", String.valueOf(j.totalBytes));
            try (OutputStream os = conn.getOutputStream()) {
                os.write(body);
            }
            int code = conn.getResponseCode();
            String loc = conn.getHeaderField("Location");
            conn.disconnect();
            if (code == 401 && attempt == 0) {
                token = getAccessToken(true);
                continue;
            }
            if (code >= 200 && code < 300 && loc != null && !loc.isEmpty()) return loc;
            throw new IllegalStateException("Could not start upload (HTTP " + code + ")");
        }
        throw new IllegalStateException("Could not start upload");
    }

    private long queryUploadOffset(String sessionUri, long totalBytes) {
        try {
            HttpURLConnection conn = (HttpURLConnection) new URL(sessionUri).openConnection();
            conn.setRequestMethod("PUT");
            conn.setRequestProperty("Content-Length", "0");
            conn.setRequestProperty("Content-Range", "bytes */" + (totalBytes > 0 ? String.valueOf(totalBytes) : "*"));
            int code = conn.getResponseCode();
            String rng = conn.getHeaderField("Range");
            conn.disconnect();
            if (code == 200 || code == 201) return totalBytes;
            if (code == 308) {
                if (rng == null) return 0;
                int dash = rng.indexOf('-');
                if (dash > 0) return Long.parseLong(rng.substring(dash + 1).trim()) + 1;
                return 0;
            }
            return -1;
        } catch (Exception e) {
            return -1;
        }
    }

    private void runDownload(Job j) throws Exception {
        String token = getAccessToken(false);
        File target = new File(j.localUri);
        File part = new File(j.localUri + ".part");
        if (target.getParentFile() != null) target.getParentFile().mkdirs();
        long existing = part.exists() ? part.length() : 0;
        j.doneBytes = existing;
        synchronized (this) { saveJobs(); }

        for (int attempt = 0; attempt < 2; attempt++) {
            HttpURLConnection conn = (HttpURLConnection) new URL("https://www.googleapis.com/drive/v3/files/" + j.driveFileId + "?alt=media").openConnection();
            conn.setRequestMethod("GET");
            conn.setConnectTimeout(20_000);
            conn.setReadTimeout(60_000);
            conn.setRequestProperty("Authorization", "Bearer " + token);
            if (existing > 0) conn.setRequestProperty("Range", "bytes=" + existing + "-");
            int code = conn.getResponseCode();
            if (code == 401 && attempt == 0) {
                conn.disconnect();
                token = getAccessToken(true);
                continue;
            }
            if (code != 200 && code != 206) {
                conn.disconnect();
                throw new IllegalStateException("Download failed (HTTP " + code + ")");
            }
            boolean append = (code == 206 && existing > 0);
            if (!append) existing = 0;
            long cl = conn.getContentLengthLong();
            if (cl > 0 && j.totalBytes <= 0) j.totalBytes = existing + cl;

            try (InputStream in = conn.getInputStream(); FileOutputStream out = new FileOutputStream(part, append)) {
                byte[] buf = new byte[65536];
                long lastSave = System.currentTimeMillis();
                for (int n; (n = in.read(buf)) > 0; ) {
                    if (Boolean.TRUE.equals(cancelled.get(j.id)) || Boolean.TRUE.equals(paused.get(j.id))) {
                        conn.disconnect();
                        synchronized (this) { saveJobs(); }
                        return;
                    }
                    out.write(buf, 0, n);
                    j.doneBytes += n;
                    long now = System.currentTimeMillis();
                    if (now - lastSave > 1200) {
                        lastSave = now;
                        synchronized (this) {
                            j.updatedAt = now;
                            saveJobs();
                        }
                    }
                }
            } finally {
                conn.disconnect();
            }
            if (target.exists()) target.delete();
            part.renameTo(target);
            verifyTransfer(j, j.driveFileId, token);
            synchronized (this) {
                if (j.totalBytes <= 0) j.totalBytes = j.doneBytes;
                j.status = "completed";
                j.error = null;
                j.updatedAt = System.currentTimeMillis();
                saveJobs();
            }
            return;
        }
    }

    /** Verifies completed upload/download using native Rust single-pass SHA-256 + MD5 against Google Drive. */
    private void verifyTransfer(Job j, String driveId, String token) {
        if (driveId == null || driveId.isEmpty()) return;
        try {
            NativeEngine.FileHashes local = NativeEngine.hashUri(ctx, j.localUri);
            j.rustEngine = local.rust;
            HttpURLConnection meta = (HttpURLConnection) new URL(
                    "https://www.googleapis.com/drive/v3/files/" + driveId + "?fields=sha256Checksum,md5Checksum").openConnection();
            meta.setRequestProperty("Authorization", "Bearer " + token);
            meta.setConnectTimeout(15_000);
            meta.setReadTimeout(15_000);
            int code = meta.getResponseCode();
            if (code >= 200 && code < 300) {
                String body = readUtf8(meta.getInputStream());
                JSONObject o = new JSONObject(body);
                String rSha = o.optString("sha256Checksum", "");
                String rMd5 = o.optString("md5Checksum", "");
                if (!rSha.isEmpty() && rSha.equalsIgnoreCase(local.sha256)) {
                    j.verified = true;
                    j.verifiedAlgo = "sha256";
                } else if (!rMd5.isEmpty() && rMd5.equalsIgnoreCase(local.md5)) {
                    j.verified = true;
                    j.verifiedAlgo = "md5";
                }
            }
            meta.disconnect();
        } catch (Exception ignored) {}
    }

    private static String readUtf8(InputStream input) throws IOException {
        if (input == null) return "";
        try (InputStream response = input) {
            ByteArrayOutputStream bytes = new ByteArrayOutputStream();
            byte[] buffer = new byte[8192];
            int len;
            while ((len = response.read(buffer)) != -1) bytes.write(buffer, 0, len);
            return new String(bytes.toByteArray(), StandardCharsets.UTF_8);
        }
    }

    private static int readFully(InputStream in, byte[] buf) throws Exception {
        int off = 0;
        while (off < buf.length) {
            int n = in.read(buf, off, buf.length - off);
            if (n < 0) break;
            off += n;
        }
        return off;
    }

    private void loadJobs() {
        try {
            JSONArray arr = new JSONArray(prefs.getString(KEY_JOBS, "[]"));
            for (int i = 0; i < arr.length(); i++) {
                JSONObject o = arr.getJSONObject(i);
                Job j = new Job();
                j.id = o.optString("id");
                j.direction = o.optString("direction");
                j.fileName = o.optString("fileName");
                j.localUri = o.optString("localUri");
                j.driveFileId = o.optString("driveFileId");
                j.parentId = o.optString("parentId", "root");
                j.sessionUri = o.optString("sessionUri");
                j.totalBytes = o.optLong("totalBytes", 0);
                j.doneBytes = o.optLong("doneBytes", 0);
                j.status = o.optString("status", "paused");
                j.error = o.optString("error", "");
                j.verified = o.optBoolean("verified", false);
                j.verifiedAlgo = o.optString("verifiedAlgo", "");
                j.rustEngine = o.optBoolean("rustEngine", false);
                j.updatedAt = o.optLong("updatedAt", 0);
                jobs.add(j);
            }
        } catch (Exception ignored) {}
    }

    private void saveJobs() {
        try {
            JSONArray arr = new JSONArray();
            int limit = Math.min(jobs.size(), 60);
            for (int i = 0; i < limit; i++) {
                Job j = jobs.get(i);
                JSONObject o = new JSONObject();
                o.put("id", j.id);
                o.put("direction", j.direction);
                o.put("fileName", j.fileName);
                o.put("localUri", j.localUri);
                o.put("driveFileId", j.driveFileId == null ? "" : j.driveFileId);
                o.put("parentId", j.parentId == null ? "root" : j.parentId);
                o.put("sessionUri", j.sessionUri == null ? "" : j.sessionUri);
                o.put("totalBytes", j.totalBytes);
                o.put("doneBytes", j.doneBytes);
                o.put("status", j.status);
                o.put("error", j.error == null ? "" : j.error);
                o.put("verified", j.verified);
                o.put("verifiedAlgo", j.verifiedAlgo == null ? "" : j.verifiedAlgo);
                o.put("rustEngine", j.rustEngine);
                o.put("updatedAt", j.updatedAt);
                arr.put(o);
            }
            prefs.edit().putString(KEY_JOBS, arr.toString()).apply();
        } catch (Exception ignored) {}
    }
}
