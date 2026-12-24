package io.github.hafijbge.meshdrop;

import android.app.Activity;
import android.os.Handler;
import android.os.Looper;
import android.webkit.JavascriptInterface;
import android.webkit.WebView;
import io.github.hafijbge.meshdrop.engine.app.AppController;
import io.github.hafijbge.meshdrop.engine.util.Json;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * window.MeshDropBridge: one call(id, method, argsJson) entry point. Runs DesktopApi methods off the
 * UI thread and answers with window.__mdResolve(id, ok, json); state is pushed with window.__mdState.
 * Calls are accepted only while the page is the app's own asset origin.
 */
public final class Bridge {
    private final Activity activity;
    private final Core core;
    private final Pickers pickers;
    private final ExecutorService exec = Executors.newCachedThreadPool();
    private final Handler main = new Handler(Looper.getMainLooper());
    private volatile WebView web;
    private volatile boolean trusted;

    Bridge(Activity activity, Core core, Pickers pickers) {
        this.activity = activity;
        this.core = core;
        this.pickers = pickers;
        WifiCleanup.run(core); // the Wi-Fi tab moved to the Band Lock app
    }

    private final AppController.StateListener stateListener = json -> push("window.__mdState(" + Json.stringify(json) + ")");

    void attach(WebView w) {
        this.web = w;
        core.controller.addStateListener(stateListener);
    }

    void pageOrigin(String url) {
        trusted = url != null && url.startsWith(WebUi.ORIGIN + "/");
    }

    void destroy() {
        core.controller.removeStateListener(stateListener); // the process outlives this window
        web = null;
        exec.shutdownNow();
    }

    private void push(String js) {
        WebView w = web;
        if (w == null) return;
        main.post(() -> {
            WebView v = web;
            if (v != null) v.evaluateJavascript(js, null);
        });
    }

    private void resolve(int id, boolean ok, Object value) {
        String json = value == null ? "null" : Json.stringify(Json.stringify(value));
        push("window.__mdResolve(" + id + "," + ok + "," + json + ")");
    }

    @JavascriptInterface
    public String systemTheme() {
        if (!trusted) return "";
        int night = activity.getResources().getConfiguration().uiMode
                & android.content.res.Configuration.UI_MODE_NIGHT_MASK;
        return night == android.content.res.Configuration.UI_MODE_NIGHT_YES ? "dark" : "light";
    }

    /** window.close() from the page (the clipboard picker): finish the activity. */
    @JavascriptInterface
    public void close() {
        if (trusted) activity.runOnUiThread(activity::finish);
    }

    @JavascriptInterface
    @SuppressWarnings("unchecked")
    public void call(int id, String method, String argsJson) {
        if (!trusted) return;
        exec.execute(() -> {
            try {
                core.ensureStarted();
                Object parsed = Json.parse(argsJson);
                List<Object> args = parsed instanceof List ? (List<Object>) parsed : new ArrayList<>();
                resolve(id, true, dispatch(method, args));
            } catch (Throwable e) {
                Throwable c = e.getCause() != null && e instanceof java.lang.reflect.InvocationTargetException ? e.getCause() : e;
                String msg = c.getMessage();
                resolve(id, false, msg == null || msg.isEmpty() ? "Something went wrong." : msg);
            }
        });
    }

    /** Android needs these before it starts or joins a hotspot; asks for them and stops when missing. */
    private void requireNearby() {
        String[] perms = android.os.Build.VERSION.SDK_INT >= 33
                ? new String[] {"android.permission.NEARBY_WIFI_DEVICES"}
                : new String[] {android.Manifest.permission.ACCESS_FINE_LOCATION, android.Manifest.permission.ACCESS_COARSE_LOCATION};
        if (activity.checkSelfPermission(perms[0]) != android.content.pm.PackageManager.PERMISSION_GRANTED) {
            activity.runOnUiThread(() -> activity.requestPermissions(perms, 13));
            throw new IllegalStateException(android.os.Build.VERSION.SDK_INT >= 33
                    ? "Allow Reefora Drop to find nearby devices, then try again."
                    : "Allow Reefora Drop to use location (Android needs it for hotspots), then try again.");
        }
    }

    @SuppressWarnings("unchecked")
    private Object dispatch(String method, List<Object> args) throws Exception {
        AndroidPlatform p = core.platform;
        switch (method) {
            case "phoneLoginStatus":
                return PhoneLogin.status(activity);
            case "phoneLoginPair": {
                Object value = args.isEmpty() ? null : args.get(0);
                if (!(value instanceof String code) || !code.startsWith(PhoneLogin.PREFIX)
                        || !code.substring(PhoneLogin.PREFIX.length()).matches("[A-Za-z0-9_-]{43}")) {
                    throw new IllegalArgumentException("Scan the Phone sign-in code from Reefora Drop on Ubuntu.");
                }
                activity.runOnUiThread(() -> activity.startActivity(
                        new android.content.Intent(activity, PhoneLoginActivity.class)
                                .putExtra("pair", code.substring(PhoneLogin.PREFIX.length()))));
                return null;
            }
            case "phoneKeyringConfigure":
                activity.runOnUiThread(() -> activity.startActivity(
                        new android.content.Intent(activity, PhoneLoginActivity.class).putExtra("keyring-setup", true)));
                return null;
            case "phoneKeyringForget":
                PhoneKeyring.forget(activity);
                return null;
            case "phoneLoginForget":
                PhoneLoginActivity.forget(activity);
                return null;
            case "chooseItems":
                return pickers.choose();
            case "pickItems":
                return pickers.pick("dir".equals(args.isEmpty() ? null : args.get(0)));
            case "pickFiles": {
                List<Object> paths = new ArrayList<>();
                for (Object it : pickers.pick(false)) paths.add(((java.util.Map<?, ?>) it).get("path"));
                return paths;
            }
            case "pickFolder": {
                List<Object> got = pickers.pick(true);
                return got.isEmpty() ? null : ((java.util.Map<?, ?>) got.get(0)).get("path");
            }
            case "pickSavePath":
            case "pickOpenPath":
                return null;
            case "scanQr":
                return pickers.scanQr();
            case "scanDocument":
                return pickers.scanDocument();
            case "backupPermission": {
                String[] perms = android.os.Build.VERSION.SDK_INT >= 33
                        ? new String[] {android.Manifest.permission.READ_MEDIA_IMAGES, android.Manifest.permission.READ_MEDIA_VIDEO}
                        : new String[] {android.Manifest.permission.READ_EXTERNAL_STORAGE};
                activity.runOnUiThread(() -> activity.requestPermissions(perms, 9));
                return null;
            }
            case "setLang":
                io.github.hafijbge.meshdrop.engine.app.Tr.set(args.isEmpty() ? null : args.get(0), new java.io.File(core.home, "lang.json"));
                return null;
            case "qrShareStatus":
                return QrShare.of(activity, p).status();
            case "qrShareSetEnabled": {
                QrShare sm = QrShare.of(activity, p);
                sm.setEnabled(Boolean.TRUE.equals(args.isEmpty() ? null : args.get(0)));
                return sm.status();
            }
            case "qrShareSend": {
                // joining the sender's hotspot and hosting one both need these
                requireNearby();
                QrShare sm = QrShare.of(activity, p);
                Object items = args.size() > 1 ? args.get(1) : null;
                sm.send(args.isEmpty() ? "" : String.valueOf(args.get(0)), items instanceof List ? (List<Object>) items : new ArrayList<>());
                return sm.status();
            }
            case "qrShareReceive":
                requireNearby();
                return QrShare.of(activity, p).receive();
            case "qrShareStop": {
                QrShare sm = QrShare.of(activity, p);
                sm.stop();
                return sm.status();
            }
            case "qrShareOpen":
                QrShare.of(activity, p).open(String.valueOf(args.get(0)));
                return null;
            case "hotspotStart":
            case "hotspotJoin": {
                // M14: Android needs these before it starts or joins a hotspot
                String[] perms = android.os.Build.VERSION.SDK_INT >= 33
                        ? new String[] {"android.permission.NEARBY_WIFI_DEVICES"}
                        : new String[] {android.Manifest.permission.ACCESS_FINE_LOCATION, android.Manifest.permission.ACCESS_COARSE_LOCATION};
                if (activity.checkSelfPermission(perms[0]) != android.content.pm.PackageManager.PERMISSION_GRANTED) {
                    activity.runOnUiThread(() -> activity.requestPermissions(perms, 13));
                    throw new IllegalStateException(android.os.Build.VERSION.SDK_INT >= 33
                            ? "Allow Reefora Drop to find nearby devices, then try again."
                            : "Allow Reefora Drop to use location (Android needs it for hotspots), then try again.");
                }
                return core.controller.call(method, args);
            }
            case "takeSharedItems":
                return new ArrayList<Object>(p.takeShared());
            case "keepAliveAction":
                p.keepAliveAction(activity, (String) args.get(0));
                return null;
            case "gdriveAndroidAuth": {
                boolean full = !args.isEmpty() && Boolean.TRUE.equals(args.get(0));
                String[] own = AndroidGDriveTransfer.of(activity).ownKeys();
                if (own == null && full) own = AndroidGDriveTransfer.of(activity).accessKeys();
                Map<String, Object> tok = AndroidGDriveAuth.signIn(activity, full, own);
                AndroidGDriveTransfer.of(activity).signedIn(tok, own);
                return tok;
            }
            case "gdriveAndroidOwnKeys": {
                String[] own = AndroidGDriveTransfer.of(activity).ownKeys();
                return own == null ? "" : own[0];
            }
            case "gdriveAndroidSetOwnKeys":
                return AndroidGDriveTransfer.of(activity).setOwnKeys(String.valueOf(args.get(0)), String.valueOf(args.get(1)));
            case "gdriveAndroidRequestAccess":
                return AndroidGDriveTransfer.of(activity).requestAccess(String.valueOf(args.get(0)), String.valueOf(args.get(1)));
            case "gdriveAndroidCheckAccess":
                return AndroidGDriveTransfer.of(activity).checkAccess();
            case "gdriveAndroidRefresh": {
                String rt = String.valueOf(args.get(0));
                Map<String, Object> tok = AndroidGDriveAuth.refresh(rt, AndroidGDriveTransfer.of(activity).tokenKeys());
                AndroidGDriveTransfer.of(activity).setTokens(String.valueOf(tok.get("accessToken")), rt);
                return tok;
            }
            case "gdriveAndroidSetToken": {
                String at = args.size() > 0 && args.get(0) != null ? String.valueOf(args.get(0)) : "";
                String rt = args.size() > 1 && args.get(1) != null ? String.valueOf(args.get(1)) : "";
                AndroidGDriveTransfer.of(activity).setTokens(at, rt);
                return true;
            }
            case "gdriveAndroidTransfers":
                return AndroidGDriveTransfer.of(activity).list();
            case "gdriveAndroidList": {
                String parentId = args.size() > 0 && args.get(0) != null ? String.valueOf(args.get(0)) : "root";
                String search = args.size() > 1 && args.get(1) != null ? String.valueOf(args.get(1)) : "";
                return AndroidGDriveTransfer.of(activity).listFiles(parentId, search);
            }
            case "gdriveAndroidCreateFolder": {
                String name = args.size() > 0 && args.get(0) != null ? String.valueOf(args.get(0)) : "New Folder";
                String parentId = args.size() > 1 && args.get(1) != null ? String.valueOf(args.get(1)) : "root";
                return AndroidGDriveTransfer.of(activity).createFolder(name, parentId);
            }
            case "gdriveAndroidUpload": {
                @SuppressWarnings("unchecked")
                List<Object> raw = (List<Object>) args.get(0);
                List<String> uris = new ArrayList<>();
                for (Object o : raw) if (o != null) uris.add(String.valueOf(o));
                String parentId = args.size() > 1 && args.get(1) != null ? String.valueOf(args.get(1)) : "root";
                return AndroidGDriveTransfer.of(activity).enqueueUploads(uris, parentId);
            }
            case "gdriveAndroidDownload": {
                String fileId = String.valueOf(args.get(0));
                String fileName = args.size() > 1 && args.get(1) != null ? String.valueOf(args.get(1)) : "download";
                long size = args.size() > 2 && args.get(2) instanceof Number ? ((Number) args.get(2)).longValue() : 0L;
                return AndroidGDriveTransfer.of(activity).enqueueDownload(fileId, fileName, size);
            }
            case "gdriveAndroidDownloadFolder": {
                String folderId = String.valueOf(args.get(0));
                String folderName = args.size() > 1 && args.get(1) != null ? String.valueOf(args.get(1)) : "DriveFolder";
                return AndroidGDriveTransfer.of(activity).enqueueDownloadFolder(folderId, folderName);
            }
            case "gdriveAndroidPause":
                AndroidGDriveTransfer.of(activity).pause(String.valueOf(args.get(0)));
                return true;
            case "gdriveAndroidResume":
                AndroidGDriveTransfer.of(activity).resume(String.valueOf(args.get(0)));
                return true;
            case "gdriveAndroidCancel":
                AndroidGDriveTransfer.of(activity).cancel(String.valueOf(args.get(0)));
                return true;
            case "gdriveAndroidClearDone":
                AndroidGDriveTransfer.of(activity).clearCompleted();
                return true;
            case "secondScreenDiscover": {
                List<io.github.hafijbge.secondmonitor.Host> hosts = io.github.hafijbge.secondmonitor.Discovery.INSTANCE.scan(activity, 1800L);
                List<Map<String, Object>> found = new ArrayList<>();
                for (io.github.hafijbge.secondmonitor.Host h : hosts) {
                    Map<String, Object> m = new java.util.HashMap<>();
                    m.put("name", h.getName());
                    m.put("host", h.getAddress());
                    m.put("port", h.getPort());
                    found.add(m);
                }
                return found;
            }
            case "secondScreenConnect": {
                String host = args.size() > 0 && args.get(0) instanceof String ? ((String) args.get(0)).trim() : "";
                if (host.isEmpty() || host.length() > 253) throw new IllegalArgumentException("Invalid PC address");
                int port = io.github.hafijbge.secondmonitor.Protocol.DEFAULT_PORT;
                if (args.size() > 1 && args.get(1) != null) {
                    if (!(args.get(1) instanceof Number)) throw new IllegalArgumentException("Invalid second-screen port");
                    double requestedPort = ((Number) args.get(1)).doubleValue();
                    if (requestedPort < 1 || requestedPort > 65535 || requestedPort != (int) requestedPort) {
                        throw new IllegalArgumentException("Invalid second-screen port");
                    }
                    port = (int) requestedPort;
                }
                String name = args.size() > 2 && args.get(2) != null ? String.valueOf(args.get(2)) : host;
                final int targetPort = port;
                activity.runOnUiThread(() -> {
                    io.github.hafijbge.secondmonitor.AppSettings settings = new io.github.hafijbge.secondmonitor.AppSettings(activity);
                    settings.setLastHost(host);
                    settings.setLastPort(targetPort);
                    settings.setLastHostName(name);
                    android.content.Intent si = new android.content.Intent(activity, io.github.hafijbge.secondmonitor.StreamActivity.class);
                    si.putExtra(io.github.hafijbge.secondmonitor.StreamActivity.EXTRA_HOST, host);
                    si.putExtra(io.github.hafijbge.secondmonitor.StreamActivity.EXTRA_PORT, targetPort);
                    si.putExtra(io.github.hafijbge.secondmonitor.StreamActivity.EXTRA_NAME, name);
                    activity.startActivity(si);
                });
                return true;
            }
            case "wifiDebugStatus": {
                int wifiAdb = android.provider.Settings.Global.getInt(activity.getContentResolver(), "adb_wifi_enabled", 0);
                return wifiAdb == 1;
            }
            case "nativeEngineInfo":
                return NativeEngine.infoJson();
            default:
                AppController c = core.controller;
                return c.call(method, args);
        }
    }
}
