package io.github.hafijbge.meshdrop;

import io.github.hafijbge.meshdrop.engine.app.Tr;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.os.IBinder;
import java.io.IOException;

/**
 * Keeps MeshDrop reachable: a foreground service of type connectedDevice (no daily time cap on
 * Android 15) that owns the engine, with an ongoing low-importance notification carrying
 * "Send clipboard" and "Pause/Resume receiving". Wi-Fi changes re-announce and re-probe.
 */
public final class MeshService extends Service {
    static final String CHANNEL = "service";
    static final String ACTION_PAUSE = "io.github.hafijbge.meshdrop.PAUSE";
    static final String ACTION_RESUME = "io.github.hafijbge.meshdrop.RESUME";
    private static final int NOTE_ID = 1;
    private static final long NET_SETTLE_MS = 2000;
    private ConnectivityManager.NetworkCallback netCallback;
    private java.util.concurrent.ScheduledExecutorService phoneLogin;
    private android.os.HandlerThread netThread;
    private android.os.Handler net;
    /** Screen off: background work slows down (sync, backup, re-probing); receiving stays as it is. */
    private android.content.BroadcastReceiver screen;
    private android.content.BroadcastReceiver btState;

    static void start(Context ctx) {
        ctx.startForegroundService(new Intent(ctx, MeshService.class));
    }

    private static volatile MeshService live;

    /** The service is up in this process (the watchdog restarts it when it is not). */
    static boolean running() {
        return live != null;
    }
    private boolean receivingNote = true;

    /**
     * M10b: camera and microphone use need the service to run with those types too (Android 11+), and
     * it may only switch them while the app is in front (the user just tapped Use as webcam).
     */
    static boolean setMediaTypes(int types) {
        MeshService s = live;
        if (s == null) return false;
        s.startForeground(NOTE_ID, s.notification(s.receivingNote), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE | types);
        return true;
    }

    @Override
    public void onCreate() {
        super.onCreate();
        NotificationManager nm = getSystemService(NotificationManager.class);
        NotificationChannel ch = new NotificationChannel(CHANNEL, "Receiving", NotificationManager.IMPORTANCE_LOW);
        ch.setShowBadge(false);
        nm.createNotificationChannel(ch);
        startForeground(NOTE_ID, notification(true), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE);
        live = this;
        phoneLogin = PhoneLogin.listen(this);
        Watchdog.schedule(this);
        Core core = ((MeshApp) getApplication()).core();
        new Thread(() -> {
            try {
                core.ensureStarted();
                core.controller.refresh();
            } catch (IOException e) {
                // shown in the UI as state.error / "Starting…"
            }
        }, "meshdrop-service-start").start();
        ConnectivityManager cm = getSystemService(ConnectivityManager.class);
        // One Wi-Fi change fires a burst of callbacks (available, link properties, lost): restart
        // networking once, NET_SETTLE_MS after the last one, on a thread of its own.
        netThread = new android.os.HandlerThread("meshdrop-net");
        netThread.start();
        net = new android.os.Handler(netThread.getLooper());
        Runnable restart = () -> {
            if (core.started()) core.controller.networkChanged();
        };
        netCallback = new ConnectivityManager.NetworkCallback() {
            private void changed() {
                net.removeCallbacks(restart);
                net.postDelayed(restart, NET_SETTLE_MS);
            }

            @Override
            public void onAvailable(Network network) {
                changed();
            }

            @Override
            public void onLost(Network network) {
                changed();
            }

            @Override
            public void onLinkPropertiesChanged(Network network, android.net.LinkProperties lp) {
                // a new address on the same Wi-Fi: the announce sockets are bound to the old one
                changed();
            }
        };
        cm.registerNetworkCallback(new NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI).build(), netCallback);
        btState = new android.content.BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent i) {
                int st = i.getIntExtra(android.bluetooth.BluetoothAdapter.EXTRA_STATE, -1);
                if (st != android.bluetooth.BluetoothAdapter.STATE_ON && st != android.bluetooth.BluetoothAdapter.STATE_OFF) return;
                if (core.started()) new Thread(core.controller::bluetoothChanged, "meshdrop-bt-state").start();
            }
        };
        registerReceiver(btState, new android.content.IntentFilter(android.bluetooth.BluetoothAdapter.ACTION_STATE_CHANGED));
        screen = new android.content.BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent i) {
                core.controller.setIdle(Intent.ACTION_SCREEN_OFF.equals(i.getAction()));
            }
        };
        android.content.IntentFilter f = new android.content.IntentFilter(Intent.ACTION_SCREEN_OFF);
        f.addAction(Intent.ACTION_SCREEN_ON);
        if (android.os.Build.VERSION.SDK_INT >= 33) registerReceiver(screen, f, Context.RECEIVER_NOT_EXPORTED);
        else registerReceiver(screen, f);
    }

    private Notification notification(boolean receiving) {
        PendingIntent open = PendingIntent.getActivity(this, 0, new Intent(this, MainActivity.class), PendingIntent.FLAG_IMMUTABLE);
        PendingIntent clip = PendingIntent.getActivity(this, 1, new Intent(this, ClipboardSendActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                PendingIntent.FLAG_IMMUTABLE);
        Intent toggle = new Intent(this, MeshService.class).setAction(receiving ? ACTION_PAUSE : ACTION_RESUME);
        PendingIntent pause = PendingIntent.getService(this, 2, toggle, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        return new Notification.Builder(this, CHANNEL)
                .setSmallIcon(R.drawable.ic_notify)
                .setContentTitle("Reefora Drop")
                .setContentText(receiving ? Tr.t("Ready to receive on this network") : Tr.t("Receiving paused"))
                .setContentIntent(open)
                .setOngoing(true)
                .setShowWhen(false)
                .addAction(new Notification.Action.Builder(null, Tr.t("Send clipboard"), clip).build())
                .addAction(new Notification.Action.Builder(null, receiving ? Tr.t("Pause receiving") : Tr.t("Resume"), pause).build())
                .build();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String a = intent == null ? null : intent.getAction();
        if (ACTION_PAUSE.equals(a) || ACTION_RESUME.equals(a)) {
            boolean on = ACTION_RESUME.equals(a);
            receivingNote = on;
            ((MeshApp) getApplication()).core().controller.setReceiving(on);
            getSystemService(NotificationManager.class).notify(NOTE_ID, notification(on));
        }
        return START_STICKY;
    }

    /** Swiped away from Recents: come back a few seconds later (the user did not turn receiving off). */
    @Override
    public void onTaskRemoved(Intent rootIntent) {
        android.app.AlarmManager am = getSystemService(android.app.AlarmManager.class);
        PendingIntent pi = PendingIntent.getForegroundService(this, 1, new Intent(this, MeshService.class), PendingIntent.FLAG_IMMUTABLE);
        if (am != null) am.setAndAllowWhileIdle(android.app.AlarmManager.ELAPSED_REALTIME_WAKEUP, android.os.SystemClock.elapsedRealtime() + 3000, pi);
        super.onTaskRemoved(rootIntent);
    }

    @Override
    public void onDestroy() {
        live = null;
        if (phoneLogin != null) phoneLogin.shutdownNow();
        if (netCallback != null) getSystemService(ConnectivityManager.class).unregisterNetworkCallback(netCallback);
        if (netThread != null) netThread.quit(); // drops a pending restart
        if (screen != null) unregisterReceiver(screen);
        if (btState != null) unregisterReceiver(btState);
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
