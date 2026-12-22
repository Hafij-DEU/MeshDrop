package io.github.hafijbge.meshdrop.engine.rust;

import io.github.hafijbge.meshdrop.engine.Engine;
import io.github.hafijbge.meshdrop.engine.EngineConfig;
import io.github.hafijbge.meshdrop.engine.EngineDevice;
import io.github.hafijbge.meshdrop.engine.EngineEvent;
import io.github.hafijbge.meshdrop.engine.EngineListener;
import io.github.hafijbge.meshdrop.engine.bt.LinkPolicy;
import io.github.hafijbge.meshdrop.engine.identity.Identity;
import io.github.hafijbge.meshdrop.engine.net.TrustStore;
import io.github.hafijbge.meshdrop.engine.guest.GuestPage;
import io.github.hafijbge.meshdrop.engine.hub.HubClient;
import io.github.hafijbge.meshdrop.engine.links.MemberLinks;
import io.github.hafijbge.meshdrop.engine.mesh.MembershipStore;
import io.github.hafijbge.meshdrop.engine.mesh.Relays;
import io.github.hafijbge.meshdrop.engine.recv.DirectorySink;
import io.github.hafijbge.meshdrop.engine.send.SendItem;
import io.github.hafijbge.meshdrop.engine.send.SendResult;
import io.github.hafijbge.meshdrop.engine.send.Source;
import io.github.hafijbge.meshdrop.engine.sync.SyncState;
import java.io.Closeable;
import java.io.File;
import java.io.IOException;
import java.util.ArrayList;
import java.util.Base64;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;

/**
 * The Java {@link Engine}'s API on the Rust core, method by method (Phase 7 of CORE_RUST_PLAN.md).
 * It opens the same home folder as {@link Engine}. The identity key stays sealed by the KeyVault: it is
 * opened here and handed to the core in memory. Not used by the app yet.
 */
public final class RustEngine implements Closeable {
    private final EngineConfig cfg;
    private final Identity identity;
    private final RustEngineCore core;
    private final List<EngineListener> listeners = new CopyOnWriteArrayList<>();
    private volatile boolean started;
    private volatile int port;
    private volatile boolean idle;
    private volatile MembershipStore mesh;
    private volatile ExecutorService sends;
    private volatile ScheduledExecutorService ticker;
    /** Transfer activity, for wake and Wi-Fi locks. */
    private final Object act = new Object();
    private int activeSends;
    private long lastActivity;
    private boolean busy;

    private RustEngine(EngineConfig cfg, Identity identity, RustEngineCore core) {
        this.cfg = cfg;
        this.identity = identity;
        this.core = core;
        this.port = cfg.port;
        core.setListener(this::onEvent);
        core.setFiles(new AppFiles(cfg.sink, cfg.resolver, cfg.syncFolders, this::touch));
        if (cfg.bt != null) core.setRadio(new AppRadio(cfg.bt, core));
    }

    /** Loads (or creates) the identity under cfg.home. Opens no sockets: call start(). */
    public static RustEngine create(EngineConfig cfg) throws IOException {
        boolean folder = cfg.sink instanceof DirectorySink;
        if (!cfg.home.isDirectory() && !cfg.home.mkdirs()) throw new IOException("cannot create " + cfg.home);
        Identity id = Identity.loadOrCreate(cfg.home, cfg.vault);
        Base64.Encoder b64 = Base64.getEncoder();
        Map<String, Object> discovery = RustCore.args("intervalMs", cfg.discoveryIntervalMs);
        if (cfg.discoveryPort != null) discovery.put("port", (long) cfg.discoveryPort);
        List<Object> backoff = new ArrayList<>();
        for (long ms : cfg.hubBackoffMs) backoff.add(ms);
        Map<String, Object> opts = RustCore.args(
                "home", cfg.home.getPath(),
                "identity", RustCore.args("keyPkcs8", b64.encodeToString(id.keyPair().getPrivate().getEncoded()), "certDer", b64.encodeToString(id.certDer())),
                "inbox", (folder ? new File(cfg.sink.locate("")) : new File(cfg.home, "inbox-core")).getPath(),
                "inboxSink", !folder,
                "port", (long) cfg.port,
                "alias", cfg.alias,
                "deviceType", cfg.deviceType,
                "discovery", cfg.discovery ? discovery : (Object) false,
                "autoResume", cfg.autoResume,
                "partialMaxAgeMs", cfg.partialMaxAgeMs,
                "hubBackoffMs", backoff,
                "hubFailbackMs", cfg.hubFailbackMs,
                "hubDrainMs", cfg.hubDrainMs,
                "manualReprobeMs", cfg.manualReprobeMs,
                "cliPoll", false,
                "guest", cfg.guestPort < 0 ? (Object) false : RustCore.args("port", (long) cfg.guestPort),
                "localsend", false);
        if (cfg.bt != null) {
            List<Object> dials = new ArrayList<>();
            for (long ms : cfg.btBackoffMs) dials.add(ms);
            opts.put("bt", RustCore.args("tickMs", cfg.btTickMs, "idleMs", cfg.btIdleMs, "backoffMs", dials, "pingMs", cfg.btPingMs, "dialTimeoutMs", cfg.btDialTimeoutMs, "fill", true));
        }
        RustEngine e = new RustEngine(cfg, id, RustEngineCore.create(opts));
        e.setLinkPolicy(cfg.btPolicy);
        return e;
    }

    // ---- lifecycle ------------------------------------------------------------------------------

    public synchronized void start() throws IOException {
        if (started) return;
        EngineConfig.MulticastHooks hooks = cfg.discovery ? cfg.multicastHooks : null;
        if (hooks != null) hooks.acquire();
        try {
            loadMesh();
            tellLanAddrs();
            core.start();
            port = core.port();
            started = true;
            long tick = Math.max(50, cfg.activityIdleMs / 4);
            ticker = Executors.newSingleThreadScheduledExecutor(r -> daemon(r, "meshdrop-ticker"));
            ticker.scheduleWithFixedDelay(this::activityTick, tick, tick, TimeUnit.MILLISECONDS);
            sends = Executors.newCachedThreadPool(r -> daemon(r, "meshdrop-send"));
        } finally {
            if (!started && hooks != null) hooks.release();
        }
    }

    public synchronized void stop() {
        if (!started) return;
        try {
            core.call("stop", null);
        } catch (IOException ignored) {
            // stopped already
        }
        started = false;
        if (cfg.bt != null) cfg.bt.stop(); // the core asks for it too, but close() may come first
        sends.shutdown();
        ticker.shutdownNow();
        idleNow();
        if (cfg.discovery && cfg.multicastHooks != null) cfg.multicastHooks.release();
    }

    /** Stops the engine and frees it in the core; it cannot be started again. */
    @Override
    public void close() {
        stop();
        core.close();
    }

    public Identity identity() {
        return identity;
    }

    public String alias() {
        return cfg.alias;
    }

    /** The bound port once started, else the configured one. */
    public int port() {
        return port;
    }

    public boolean started() {
        return started;
    }

    public void addListener(EngineListener l) {
        listeners.add(l);
    }

    public void removeListener(EngineListener l) {
        listeners.remove(l);
    }

    // ---- the mesh -------------------------------------------------------------------------------

    /** This device's mesh state as last stored by the core (read only), or null if it is in none. */
    public MembershipStore mesh() {
        return mesh;
    }

    private void loadMesh() {
        try {
            mesh = MembershipStore.load(cfg.home);
        } catch (IOException | RuntimeException e) {
            mesh = null;
        }
    }

    private Map<?, ?> hubStatus() {
        return (Map<?, ?>) quick("hubStatus", null);
    }

    /** ONLINE or not: the core does not tell its other states apart (IDLE without a mesh). */
    public HubClient.State hubState() {
        if (mesh == null) return HubClient.State.IDLE;
        return Boolean.TRUE.equals(hubStatus().get("online")) ? HubClient.State.ONLINE : HubClient.State.CONNECTING;
    }

    /** "main", "relay" (linked to a relay hub while the main one is away), or null when offline. */
    public String linkedTo() {
        return str(hubStatus(), "linkedTo");
    }

    /** The verified relay list for this mesh (null: none). */
    public Relays.ListView relayList() {
        MembershipStore m = mesh;
        return m == null ? null : new Relays.Store(cfg.home).list(m.anchor, m.list().mesh);
    }

    /**
     * Redeems a QR invite ("member", or "provisional": the inviter has the hub sign this device in
     * later, and the core finishes the join by itself once it has).
     */
    public String join(String uri, String alias) throws IOException {
        String status = (String) core.call("join", RustCore.args("uri", uri, "alias", alias));
        loadMesh();
        return status;
    }

    /** True while a provisional join waits for the hub to sign this device in. */
    public boolean joinPending() {
        return "provisional".equals(hubStatus().get("role"));
    }

    /** After a network change: discovery, paired devices and the hub link start over on the new network. */
    public void restartNetworking() {
        if (!started) return;
        try {
            tellLanAddrs();
            core.call("networkChanged", null);
        } catch (IOException ignored) {
            // stopping
        }
    }

    /** Idle (the screen is off): periodic sync and re-probing slow down; receiving and the hub link do not. */
    public void setIdle(boolean on) {
        idle = on;
        try {
            core.call("setIdle", RustCore.args("on", on));
        } catch (IOException ignored) {
            // closed
        }
    }

    public boolean idle() {
        return idle;
    }

    private void onEvent(Map<?, ?> m) {
        Map<String, Object> data = new LinkedHashMap<>();
        for (Map.Entry<?, ?> x : m.entrySet()) data.put(String.valueOf(x.getKey()), x.getValue());
        EngineEvent e = new EngineEvent(String.valueOf(data.remove("source")), String.valueOf(data.remove("type")), data);
        if ("mesh".equals(e.source)) loadMesh();
        if ("guest".equals(e.source) && "opened".equals(e.type)) e = new EngineEvent("guest", "claimed", data); // Engine.java's name
        if ("receiver".equals(e.source) || "sender".equals(e.source) || "guest".equals(e.source) && ("received".equals(e.type) || "file".equals(e.type)) || "sync".equals(e.source)) touch();
        for (EngineListener l : listeners) {
            try {
                l.onEvent(e);
            } catch (RuntimeException ignored) {
                // a throwing listener must not break the others
            }
        }
    }

    // ---- devices and pairing --------------------------------------------------------------------

    /** Mesh members, paired devices and untrusted LAN peers; never this device. */
    public List<EngineDevice> devices() {
        List<EngineDevice> out = new ArrayList<>();
        for (Object x : (List<?>) quick("devices", null)) {
            Map<?, ?> d = (Map<?, ?>) x;
            boolean nearby = "nearby".equals(d.get("role"));
            out.add(new EngineDevice(str(d, "deviceId"), str(d, "alias"), str(d, "role"), Boolean.TRUE.equals(d.get("trusted")), str(d, "reach"),
                    str(d, "deviceType"), num(d, "lastSeen"), nearby ? str(d, "host") : null, nearby ? (int) num(d, "port") : 0));
        }
        return out;
    }

    /** The manually paired devices. */
    public List<TrustStore.Device> trusted() {
        List<TrustStore.Device> out = new ArrayList<>();
        for (Object x : (List<?>) quick("trustList", null)) out.add(device((Map<?, ?>) x));
        return out;
    }

    public TrustStore.Device pairManual(String host, int port, String alias) throws IOException {
        return pairManual(host, port, alias, null);
    }

    /** {@code expectDeviceId} (may be null): the device whose pairing code the user checked. */
    public TrustStore.Device pairManual(String host, int port, String alias, String expectDeviceId) throws IOException {
        Map<String, Object> a = RustCore.args("host", host, "port", (long) port, "alias", alias);
        if (expectDeviceId != null) a.put("expect", expectDeviceId);
        return device((Map<?, ?>) core.call("pairManual", a));
    }

    /** Redeems a PC's QR pair link (meshdrop://pair?…): both trust each other after it. A direct pairing: no mesh. */
    public TrustStore.Device pairByLink(String uri, String alias) throws IOException {
        requireRunning();
        return device((Map<?, ?>) core.call("pairByLink", RustCore.args("uri", uri.trim(), "alias", alias)));
    }

    /**
     * Probes every address of this device's /24 networks (or `cidrs`, at most 512 addresses) on the
     * given ports and returns how many devices it found that were not known before.
     */
    public int scanSubnet(List<String> cidrs, List<Integer> ports, int timeoutMs, int concurrency) throws IOException {
        requireRunning();
        Map<String, Object> a = RustCore.args("timeoutMs", (long) timeoutMs, "concurrency", (long) concurrency);
        if (cidrs != null) a.put("subnets", cidrs);
        if (ports != null) {
            List<Object> ps = new ArrayList<>();
            for (int p : ports) ps.add((long) p);
            a.put("ports", ps);
        }
        return ((Number) core.call("scanSubnet", a)).intValue();
    }

    public Engine.PairProbe pairProbe(String host, int port) throws IOException {
        Map<?, ?> p = (Map<?, ?>) core.call("pairProbe", RustCore.args("host", host, "port", (long) port));
        return new Engine.PairProbe(str(p, "deviceId"), str(p, "alias"), str(p, "code"));
    }

    public String pairingCode(String deviceId) {
        return (String) quick("pairingCode", RustCore.args("deviceId", deviceId));
    }

    public void addNearby(String host, int port) throws IOException {
        core.call("addNearby", RustCore.args("host", host, "port", (long) port));
    }

    public void unpair(String query) throws IOException {
        try {
            core.call("unpair", RustCore.args("query", query));
        } catch (RustCore.CoreException e) {
            throw unknown(query, e);
        }
    }

    public void forgetPeer(String deviceId) {
        quick("forgetPeer", RustCore.args("deviceId", deviceId));
    }

    /** Resolves a unique prefix (at least 4 hex characters) of a trusted device id. */
    public String resolveDeviceId(String query) {
        try {
            return (String) core.call("resolveDeviceId", RustCore.args("query", query));
        } catch (RustCore.CoreException e) {
            throw unknown(query, e);
        } catch (IOException e) {
            throw new IllegalStateException(e.getMessage(), e);
        }
    }

    // ---- sending --------------------------------------------------------------------------------

    /**
     * Sends to each device (unique trusted id prefixes), or to every trusted device present when
     * `ids` is null. Bad prefixes throw UnknownDevice before anything is sent.
     */
    public CompletableFuture<List<SendResult>> send(List<String> ids, List<SendItem> items, String tag) {
        return send(ids, items, tag, RustCore.args());
    }

    /** `backup`: a photo backup (the receiver files it in its backup folder). */
    public CompletableFuture<List<SendResult>> send(List<String> ids, List<SendItem> items, String tag, boolean backup) {
        return send(ids, items, tag, RustCore.args("backup", backup));
    }

    /** Copied files or an image: the receiver puts them on its clipboard. */
    public CompletableFuture<List<SendResult>> sendClipboardFiles(List<String> ids, List<SendItem> items, String tag) {
        return send(ids, items, tag, RustCore.args("clipboardFiles", true));
    }

    /** With burn after reading and/or print on the receiver. */
    public CompletableFuture<List<SendResult>> sendWith(List<String> ids, List<SendItem> items, String tag, boolean burn, boolean print) {
        return send(ids, items, tag, RustCore.args("burn", burn, "print", print));
    }

    public CompletableFuture<List<SendResult>> sendClipboard(List<String> ids, String text, String tag) {
        return send(ids, java.util.Arrays.asList(SendItem.clipboard(text)), tag);
    }

    private CompletableFuture<List<SendResult>> send(List<String> ids, List<SendItem> items, String tag, Map<String, Object> args) {
        requireRunning();
        if (ids != null) {
            Set<String> full = new LinkedHashSet<>();
            for (String q : ids) full.add(resolveDeviceId(q));
            args.put("ids", new ArrayList<>(full));
        } else args.put("ids", "all");
        if (tag != null) args.put("tag", tag);
        return sending(() -> {
            List<Object> list = new ArrayList<>();
            for (SendItem i : items) list.add(AppFiles.item(i));
            args.put("items", list);
            return core.call("send", args);
        });
    }

    /** Resumes every unfinished send whose device is trusted and present. */
    public CompletableFuture<List<SendResult>> resumePending() {
        requireRunning();
        return sending(() -> core.call("resumePending", null));
    }

    private CompletableFuture<List<SendResult>> sending(java.util.concurrent.Callable<Object> job) {
        CompletableFuture<List<SendResult>> f = new CompletableFuture<>();
        sendStarted();
        Runnable ended = this::sendEnded;
        try {
            sends.execute(() -> {
                try {
                    List<SendResult> out = new ArrayList<>();
                    for (Object x : (List<?>) job.call()) {
                        Map<?, ?> r = (Map<?, ?>) x;
                        out.add(new SendResult(str(r, "deviceId"), str(r, "status"), str(r, "sessionId"), str(r, "error")));
                    }
                    f.complete(out);
                } catch (Throwable x) {
                    f.completeExceptionally(x);
                } finally {
                    ended.run();
                }
            });
        } catch (java.util.concurrent.RejectedExecutionException x) {
            ended.run();
            throw new IllegalStateException("engine not started");
        }
        return f;
    }

    /** Unfinished sends, oldest first. */
    public List<Engine.OutboxItem> listOutbox() {
        List<Engine.OutboxItem> out = new ArrayList<>();
        for (Object x : (List<?>) quick("listOutbox", null)) {
            Map<?, ?> o = (Map<?, ?>) x;
            out.add(new Engine.OutboxItem(str(o, "sessionId"), str(o, "deviceId"), str(o, "alias"), num(o, "createdAt"), (int) num(o, "files"), num(o, "bytes"),
                    Boolean.TRUE.equals(o.get("text")), str(o, "lastError"), Boolean.TRUE.equals(o.get("waiting"))));
        }
        return out;
    }

    /** Drops an unfinished send (unique session id prefix); whether its receiver was told. */
    public boolean removeOutbox(String prefix) throws IOException {
        try {
            return Boolean.TRUE.equals(((Map<?, ?>) core.call("removeOutbox", RustCore.args("sessionId", prefix))).get("cancelled"));
        } catch (RustCore.CoreException e) {
            throw new IllegalArgumentException(e.getMessage(), e);
        }
    }

    private void requireRunning() {
        if (!started) throw new IllegalStateException("engine not started");
    }

    // ---- folder sync ----------------------------------------------------------------------------

    public List<SyncState.FolderConfig> syncFolders() {
        List<SyncState.FolderConfig> out = new ArrayList<>();
        for (Object x : (List<?>) ((Map<?, ?>) quick("syncConfig", null)).get("folders")) out.add(folderConfig(x));
        return out;
    }

    /**
     * Adds a synced folder, or changes the one called `name` (`previousName` renames it). `folder` is a
     * path or a picked folder's URI; no name: the folder's own.
     */
    public SyncState.FolderConfig syncPut(String name, String folder, List<String> partners, String previousName) throws IOException {
        String f = folder == null ? "" : folder.trim();
        if (f.isEmpty()) throw new IllegalArgumentException("Choose a folder.");
        String n = name == null || name.trim().isEmpty() ? SyncState.defaultName(f) : name.trim();
        Map<String, Object> a = RustCore.args("name", n, "folder", f, "partners", new ArrayList<Object>(partners));
        if (previousName != null) a.put("previous", previousName);
        try {
            return folderConfig(core.call("syncPut", a));
        } catch (IOException e) {
            if (AppFiles.NO_FOLDER.equals(e.getMessage())) throw e;
            throw new IllegalArgumentException(e.getMessage(), e);
        }
    }

    private boolean syncing() {
        for (Object f : (List<?>) syncStatus().get("folders")) {
            for (Object p : (List<?>) ((Map<?, ?>) f).get("partners")) if (Boolean.TRUE.equals(((Map<?, ?>) p).get("syncing"))) return true;
        }
        return false;
    }

    private static SyncState.FolderConfig folderConfig(Object x) {
        Map<?, ?> m = (Map<?, ?>) x;
        List<String> partners = new ArrayList<>();
        for (Object p : (List<?>) m.get("partners")) partners.add(String.valueOf(p));
        return new SyncState.FolderConfig(str(m, "name"), str(m, "folder"), partners);
    }

    /** Stops syncing a folder (its files stay). */
    public void syncRemove(String name) throws IOException {
        core.call("syncRemove", RustCore.args("name", name));
    }

    /** {folders:[{name, folder, partners:[{deviceId, alias?, present, syncing, last?}]}]} */
    public Map<String, Object> syncStatus() {
        return map(quick("syncStatus", null));
    }

    /** Runs a round now with every partner on the LAN, for one folder (or null: all), and waits for them. */
    public void syncNow(String name) {
        requireRunning();
        try {
            core.call("syncNow", name == null ? null : RustCore.args("name", name));
        } catch (IOException e) {
            throw new IllegalStateException(e.getMessage(), e);
        }
    }

    // ---- guests and internet links ----------------------------------------------------------------

    /** Opens a guest session (ending any earlier one): {url, qrSvg, expiresAt}. `ttlMs` > 0 overrides `minutes`. */
    public Map<String, Object> guestStart(int minutes, long ttlMs) {
        requireRunning();
        if (cfg.guestPort < 0 || !Boolean.TRUE.equals(guestState().get("available")))
            throw new IllegalStateException("Guest links are not available: port " + cfg.guestPort + " is used by another app.");
        Map<String, Object> a = RustCore.args("minutes", (long) minutes);
        if (ttlMs > 0) a.put("ttlMs", ttlMs);
        try {
            tellLanAddrs();
            Map<String, Object> out = map(core.call("guestStart", a));
            out.put("qrSvg", GuestPage.qrSvg((String) out.get("url")));
            return out;
        } catch (IOException e) {
            throw new IllegalStateException(e.getMessage(), e);
        }
    }

    /** Ends the guest session: the link stops working, unfinished uploads are deleted, shares are cleared. */
    public void guestEnd() {
        guest("guestEnd", null);
    }

    /** Offers files to the guest; returns the new entries [{id, name, size}]. */
    public List<Map<String, Object>> guestShare(List<Source> sources) throws IOException {
        if (!Boolean.TRUE.equals(guestState().get("active"))) throw new IllegalStateException("No guest session: show a guest QR code first.");
        return maps(core.call("guestShare", RustCore.args("paths", AppFiles.sources(sources))));
    }

    public void guestUnshare(String id) {
        guest("guestUnshare", id);
    }

    public void guestAccept(String id) throws IOException {
        guest("guestAccept", id);
    }

    public void guestReject(String id) {
        try {
            guest("guestReject", id);
        } catch (IllegalStateException ignored) {
            // gone already
        }
    }

    private void guest(String method, String id) {
        try {
            core.call(method, id == null ? null : RustCore.args("id", id));
        } catch (IOException e) {
            String m = String.valueOf(e.getMessage());
            if (m.equals("no such guest offer")) throw new IllegalArgumentException("That guest send is no longer there.", e);
            throw new IllegalStateException(method.equals("guestAccept") ? "That guest send was already answered (" + m + ")." : m, e);
        }
    }

    /** {active, available, url?, expiresAt?, claimed?, shared:[{id,name,size}], offers:[{id, files, text?}]} */
    public Map<String, Object> guestState() {
        return map(quick("guestState", null));
    }

    /** Seals the files here and uploads only ciphertext to the hub (or relay hub) this device is linked to. */
    public MemberLinks.Made linkCreate(List<Source> files, String text, long expiresInMs, String password, int maxDownloads) throws IOException {
        Map<String, Object> a = RustCore.args("files", AppFiles.sources(files), "hours", expiresInMs / 3_600_000.0);
        if (text != null) a.put("text", text);
        if (password != null) a.put("password", password);
        if (maxDownloads > 0) a.put("maxDownloads", (long) maxDownloads);
        Map<?, ?> m = (Map<?, ?>) core.call("linkCreate", a);
        return new MemberLinks.Made(str(m, "id"), str(m, "url"), num(m, "expiresAt"));
    }

    /** This device's links on its hub, each with its full URL (key included) when it was made here. */
    public List<Map<String, Object>> linkList() throws IOException {
        return maps(core.call("linkList", null));
    }

    public void linkRevoke(String id) throws IOException {
        core.call("linkRevoke", RustCore.args("id", id));
    }

    /** The addresses others on this network reach, when the app knows better than the interface list. */
    private void tellLanAddrs() throws IOException {
        if (cfg.lanAddrs == null) return;
        List<HubClient.LanAddr> now = cfg.lanAddrs.get();
        List<Object> out = new ArrayList<>();
        if (now != null) for (HubClient.LanAddr a : now) out.add(RustCore.args("host", a.host, "port", (long) a.port));
        core.call("setLanAddrs", RustCore.args("addrs", out.isEmpty() ? null : out));
    }

    private static Map<String, Object> map(Object o) {
        Map<String, Object> out = new LinkedHashMap<>();
        for (Map.Entry<?, ?> e : ((Map<?, ?>) o).entrySet()) out.put(String.valueOf(e.getKey()), e.getValue());
        return out;
    }

    private static List<Map<String, Object>> maps(Object o) {
        List<Map<String, Object>> out = new ArrayList<>();
        for (Object x : (List<?>) o) out.add(map(x));
        return out;
    }

    // ---- activity -------------------------------------------------------------------------------

    private void touch() {
        synchronized (act) {
            lastActivity = System.currentTimeMillis();
            if (busy) return;
            busy = true;
        }
        notifyBusy(true);
    }

    private void sendStarted() {
        synchronized (act) {
            activeSends++;
        }
        touch();
    }

    private void sendEnded() {
        synchronized (act) {
            activeSends--;
            lastActivity = System.currentTimeMillis();
        }
    }

    private void activityTick() {
        synchronized (act) {
            if (!busy || activeSends > 0 || System.currentTimeMillis() - lastActivity < cfg.activityIdleMs) return;
        }
        if (syncing()) {
            touch(); // a long round reports only when it ends
            return;
        }
        synchronized (act) {
            if (!busy || activeSends > 0 || System.currentTimeMillis() - lastActivity < cfg.activityIdleMs) return;
            busy = false;
        }
        notifyBusy(false);
    }

    /** Lets the locks go when the engine stops. */
    private void idleNow() {
        synchronized (act) {
            if (!busy) return;
            busy = false;
        }
        notifyBusy(false);
    }

    private void notifyBusy(boolean on) {
        if (cfg.activity == null) return;
        try {
            cfg.activity.onBusy(on);
        } catch (RuntimeException ignored) {
            // a lock that cannot be taken must not stop a transfer
        }
    }

    // ---- settings and app messages --------------------------------------------------------------

    public boolean receiving() {
        return Boolean.TRUE.equals(quick("receiving", null));
    }

    public void setReceiving(boolean on) {
        quick("setReceiving", RustCore.args("on", on));
    }

    public void setLinkPolicy(LinkPolicy p) {
        quick("setLinkPolicy", RustCore.args("policy", RustCore.args("bluetooth", p.bluetooth, "allBluetooth", p.allBluetooth, "deviceLinks", p.deviceLinks)));
    }

    public LinkPolicy linkPolicy() {
        Map<?, ?> p = (Map<?, ?>) quick("linkPolicy", null);
        Map<String, String> links = new LinkedHashMap<>();
        if (p.get("deviceLinks") instanceof Map) for (Map.Entry<?, ?> e : ((Map<?, ?>) p.get("deviceLinks")).entrySet()) links.put(String.valueOf(e.getKey()), String.valueOf(e.getValue()));
        return new LinkPolicy(Boolean.TRUE.equals(p.get("bluetooth")), Boolean.TRUE.equals(p.get("allBluetooth")), links);
    }

    public String linkMode(String deviceId) {
        return (String) quick("linkMode", RustCore.args("deviceId", deviceId));
    }

    /** Bluetooth turned on or off, or the app may now use it: drops the links and starts them again. */
    public void restartBluetooth() {
        quick("restartBluetooth", null);
    }

    /** Whether the device is reached over Bluetooth right now (live sound picks Opus then). May dial. */
    public boolean viaBluetooth(String deviceId) {
        try {
            return Boolean.TRUE.equals(core.call("viaBluetooth", RustCore.args("deviceId", deviceId)));
        } catch (RustCore.CoreException e) {
            throw unknown(deviceId, e);
        } catch (IOException e) {
            throw new IllegalStateException(e.getMessage(), e);
        }
    }

    /** The Bluetooth address last used for a device, or null. */
    public String btAddress(String deviceId) {
        try {
            return (String) core.call("btAddress", RustCore.args("deviceId", deviceId));
        } catch (IOException e) {
            return null; // not paired
        }
    }

    /**
     * Bytes of a Bluetooth stream (by its Stream.localPort()) the device has not taken yet, or -1 when
     * the stream does not go over a Bluetooth link to it.
     */
    public long btBacklog(String deviceId, int localPort) {
        try {
            Object n = core.call("btBacklog", RustCore.args("deviceId", deviceId, "port", (long) localPort));
            return n instanceof Number ? ((Number) n).longValue() : -1;
        } catch (IOException e) {
            return -1;
        }
    }

    /** Devices with a Bluetooth link up now. */
    public List<String> btLinked() {
        List<String> out = new ArrayList<>();
        for (Object x : (List<?>) quick("btLinked", null)) out.add((String) x);
        return out;
    }

    // ---- live streams ---------------------------------------------------------------------------

    private static final int STREAM_BUFFER = 64 * 1024;

    /** GET /mesh/v1/stream/<path>: the body as it comes. */
    public Engine.Stream streamFrom(String deviceId, String path) throws IOException {
        Map<?, ?> r = (Map<?, ?>) core.call("streamOpen", RustCore.args("deviceId", deviceId, "path", path));
        long code = num(r, "status");
        if (code != 200) throw new IOException(code == 403 ? "That PC does not allow this device: tick it on the PC (More > Remote)." : "The PC refused (" + code + ").");
        return stream(r, false);
    }

    /** POST /mesh/v1/stream/<path>: what is written to `out` goes until close(). */
    public Engine.Stream streamTo(String deviceId, String path, String contentType) throws IOException {
        return stream((Map<?, ?>) core.call("streamOpen", RustCore.args("deviceId", deviceId, "path", path, "contentType", contentType)), true);
    }

    /** A live stream holds the wake and Wi-Fi locks like a send: Wi-Fi power save stalls sound and frames. */
    private Engine.Stream stream(Map<?, ?> r, boolean out) throws IOException {
        java.net.Socket s = AppRadio.pipe(r.get("port"), r.get("token"), STREAM_BUFFER);
        try {
            if (!out) s.setSoTimeout(30_000);
            Engine.Stream x = new Engine.Stream(s, (int) num(r, "localPort"), s.getInputStream(), out ? s.getOutputStream() : null, this::sendEnded);
            sendStarted();
            return x;
        } catch (IOException e) {
            s.close();
            throw e;
        }
    }

    // ---- app messages ---------------------------------------------------------------------------

    public void setAppHandler(RustEngineCore.AppHandler h) throws IOException {
        core.setAppHandler(h == null ? null : (peer, msg) -> {
            touch();
            return h.handle(peer, msg);
        });
    }

    /** One app message to a device: {status, body}. */
    @SuppressWarnings("unchecked")
    public Map<String, Object> appSend(String deviceId, Map<String, Object> msg, int timeoutMs) throws IOException {
        touch(); // remote input is live: the locks keep Wi-Fi power save from delaying the next message
        return (Map<String, Object>) core.call("appSend", RustCore.args("deviceId", deviceId, "msg", msg, "timeoutMs", (long) timeoutMs));
    }

    // ---- helpers --------------------------------------------------------------------------------

    /** A call that only fails when the engine is gone. */
    private Object quick(String method, Map<String, Object> args) {
        try {
            return core.call(method, args);
        } catch (IOException e) {
            throw new IllegalStateException(e.getMessage(), e);
        }
    }

    private static Thread daemon(Runnable r, String name) {
        Thread t = new Thread(r, name);
        t.setDaemon(true);
        return t;
    }

    private static RuntimeException unknown(String query, RustCore.CoreException e) {
        Object reason = e.data instanceof Map ? ((Map<?, ?>) e.data).get("reason") : null;
        if ("UnknownDeviceError".equals(e.name) && reason instanceof String) return new Engine.UnknownDevice(query, (String) reason);
        return new IllegalStateException(e.getMessage(), e);
    }

    private static TrustStore.Device device(Map<?, ?> d) {
        return new TrustStore.Device(str(d, "deviceId"), str(d, "alias"), str(d, "publicKeyPem"), num(d, "addedAt"));
    }

    private static String str(Map<?, ?> m, String k) {
        Object v = m.get(k);
        return v instanceof String ? (String) v : null;
    }

    private static long num(Map<?, ?> m, String k) {
        Object v = m.get(k);
        return v instanceof Number ? ((Number) v).longValue() : 0;
    }
}
