package io.github.hafijbge.meshdrop;

import android.content.Context;
import android.os.Build;
import io.github.hafijbge.meshdrop.engine.rust.RustCore;
import io.github.hafijbge.meshdrop.engine.MeshEngine;
import io.github.hafijbge.meshdrop.engine.EngineConfig;
import io.github.hafijbge.meshdrop.engine.app.AppController;
import io.github.hafijbge.meshdrop.engine.app.HistoryStore;
import io.github.hafijbge.meshdrop.engine.app.Settings;
import io.github.hafijbge.meshdrop.engine.app.SettingsStore;
import io.github.hafijbge.meshdrop.engine.recv.InboxSink;
import java.io.File;
import java.io.IOException;

/** The engine and the AppController for this process, started once and shared by the UI and the service. */
public final class Core {
    public final Context app;
    public final File home;
    public final AndroidPlatform platform;
    public final AppController controller;
    private boolean started;

    Core(Context ctx) {
        this.app = ctx.getApplicationContext();
        this.home = new File(app.getFilesDir(), "meshdrop");
        io.github.hafijbge.meshdrop.engine.app.Tr.load(new File(home, "lang.json")); // notifications before the page loads
        this.platform = new AndroidPlatform(app);
        SettingsStore settings = new SettingsStore(new File(home, "android-settings.json"), Settings.defaults(Build.MODEL == null ? "Android" : Build.MODEL));
        if (settings.get().rustEngine && crashedTwice(app)) {
            try {
                settings.set(java.util.Collections.singletonMap("rustEngine", false));
                android.util.Log.w("MeshDrop", "the Rust engine crashed twice in a row: back to the Java engine");
            } catch (IOException e) {
                android.util.Log.w("MeshDrop", "cannot save the settings", e);
            }
        }
        RustCore.choose(settings.get().rustEngine);
        HistoryStore history = new HistoryStore(new File(home, "desktop-history.json"));
        InboxSink sink = platform.inboxSink();
        this.controller = new AppController(settings, history, platform, s -> {
            RustCore.choose(s.rustEngine);
            EngineConfig c = new EngineConfig(home, platform.keyVault(), sink);
            c.port = s.port;
            c.alias = s.alias;
            c.deviceType = "mobile";
            c.discovery = s.discovery;
            c.multicastHooks = platform.multicastHooks();
            c.resolver = platform.resolver();
            c.activity = platform.transferLocks();
            if (s.bluetooth) c.bt = new AndroidBt(app); // M14: links to paired devices without Wi-Fi
            c.btPolicy = AppController.linkPolicy(s);
            c.syncFolders = folder -> folder.startsWith("content://")
                    ? new SafSyncFolder(app, android.net.Uri.parse(folder))
                    : new io.github.hafijbge.meshdrop.engine.sync.PathSyncFolder(java.nio.file.Paths.get(folder));
            return MeshEngine.create(c, s.rustEngine);
        });
        platform.attach(controller);
    }

    /** Whether the app's last two runs both ended in a native crash (Android 11 and later tell). */
    private static boolean crashedTwice(android.content.Context app) {
        if (Build.VERSION.SDK_INT < 30) return false;
        java.util.List<android.app.ApplicationExitInfo> last = app.getSystemService(android.app.ActivityManager.class).getHistoricalProcessExitReasons(null, 0, 2);
        if (last.size() < 2) return false;
        for (android.app.ApplicationExitInfo i : last) if (i.getReason() != android.app.ApplicationExitInfo.REASON_CRASH_NATIVE) return false;
        return true;
    }

    /** Starts the engine once (on a background thread: it binds sockets and may create the identity). */
    public synchronized void ensureStarted() throws IOException {
        if (started) return;
        controller.start();
        started = true;
        if (RustCore.available()) counter.scheduleWithFixedDelay(this::countDevice, 60, 3600, java.util.concurrent.TimeUnit.SECONDS);
    }

    private final java.util.concurrent.ScheduledExecutorService counter = java.util.concurrent.Executors.newSingleThreadScheduledExecutor();

    /** Once a day, unless the person turned it off: one more device uses the app (core-rs/src/counter.rs, PRIVACY.md). */
    private void countDevice() {
        if (!controller.settingsSnapshot().countDevice) return;
        try {
            RustCore.call("drive", RustCore.args("method", "countDevice", "args", RustCore.args(
                    "app", "reefora-drop", "version", BuildConfig.VERSION_NAME, "os", "android", "file", new File(home, "count.json").getPath(),
                    // Android's own number for this app on this device; only a hash of it is sent
                    "machine", android.provider.Settings.Secure.getString(app.getContentResolver(), android.provider.Settings.Secure.ANDROID_ID))));
        } catch (IOException | RuntimeException ignored) {
            // no network: the next hour
        }
    }

    public synchronized boolean started() {
        return started;
    }
}
