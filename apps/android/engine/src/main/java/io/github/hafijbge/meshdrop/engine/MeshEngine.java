package io.github.hafijbge.meshdrop.engine;

import io.github.hafijbge.meshdrop.engine.app.FsShare;
import io.github.hafijbge.meshdrop.engine.bt.LinkPolicy;
import io.github.hafijbge.meshdrop.engine.hub.HubClient;
import io.github.hafijbge.meshdrop.engine.identity.Identity;
import io.github.hafijbge.meshdrop.engine.links.MemberLinks;
import io.github.hafijbge.meshdrop.engine.mesh.MembershipStore;
import io.github.hafijbge.meshdrop.engine.mesh.Relays;
import io.github.hafijbge.meshdrop.engine.net.TrustStore;
import io.github.hafijbge.meshdrop.engine.recv.MeshServer;
import io.github.hafijbge.meshdrop.engine.rust.RustCore;
import io.github.hafijbge.meshdrop.engine.rust.RustEngine;
import io.github.hafijbge.meshdrop.engine.send.SendItem;
import io.github.hafijbge.meshdrop.engine.send.SendResult;
import io.github.hafijbge.meshdrop.engine.send.Source;
import io.github.hafijbge.meshdrop.engine.sync.SyncState;
import java.io.Closeable;
import java.io.File;
import java.io.IOException;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;

/**
 * What the app needs from an engine: the Java one ({@link Engine}) and the one on the Rust core
 * (rust/RustEngine) both offer it, on the same home folder (one at a time).
 */
public interface MeshEngine extends Closeable {
    /** Loads (or creates) the identity under cfg.home; start() opens the sockets. `rust`: on the Rust core, when it is here. */
    static MeshEngine create(EngineConfig cfg, boolean rust) throws IOException {
        return rust && RustCore.available() ? RustEngine.create(cfg) : Engine.create(cfg);
    }

    Identity identity();

    /** This device's mesh state, or null if it is in none. */
    MembershipStore mesh();

    /** The hub link's state ("idle" without a mesh). */
    HubClient.State hubState();

    /** The verified relay list for this mesh (null: none). */
    Relays.ListView relayList();

    /** "main", "relay" (linked to a relay hub while the main one is away), or null when offline. */
    String linkedTo();

    String alias();

    /** The bound port once started, else the configured one. */
    int port();

    boolean started();

    void addListener(EngineListener l);

    void removeListener(EngineListener l);

    void start() throws IOException;

    /**
     * Redeems a QR invite ("member", or "provisional": the inviter has the hub sign this device in
     * later, and the engine finishes the join by itself once it has).
     */
    String join(String uri, String alias) throws IOException;

    /** True while a provisional join waits for the hub to sign this device in. */
    boolean joinPending();

    /** Closes the server and discovery; in-flight sends end 'cancelled' and stay in the outbox. Idempotent. */
    void stop();

    /** After a network change: re-bind discovery on the current interfaces, re-probe manual peers, re-check auto-resume. */
    void restartNetworking();

    /**
     * Idle (Android: the screen is off): periodic sync rounds and re-probing of paired devices slow
     * down to save battery. Incoming sends, the hub link and LAN discovery keep working as before; a
     * device that shows up, a partner's poke or "Sync now" still sync at once.
     */
    void setIdle(boolean on);

    boolean idle();

    List<SyncState.FolderConfig> syncFolders();

    /**
     * Adds or changes a synced folder (a path, or on Android a picked folder's URI). `name` matches it
     * with the partners' folders (null/empty: the folder's own name); `previousName` renames that entry.
     */
    SyncState.FolderConfig syncPut(String name, String folder, List<String> partners, String previousName) throws IOException;

    /** Stops syncing a folder (its files stay). */
    void syncRemove(String name) throws IOException;

    /** {folders:[{name, folder, partners:[{deviceId, alias?, present, syncing, last?}]}]} as the desktop's. */
    Map<String, Object> syncStatus();

    /** Runs a round now with every partner on the LAN, for one folder (or null: all), and waits for them. */
    void syncNow(String name);

    /**
     * Opens a guest session (ending any earlier one): a one-time link for a browser on the LAN, shown
     * as a QR code: {url, qrSvg, expiresAt}. The guest can send to this device (after guestAccept) and
     * download what guestShare offers. `ttlMs` > 0 overrides `minutes` (tests).
     */
    Map<String, Object> guestStart(int minutes, long ttlMs);

    /** Ends the guest session: the link stops working, unfinished uploads are deleted, shares are cleared. */
    void guestEnd();

    /** Offers files to the guest; returns the new entries [{id, name, size}]. */
    List<Map<String, Object>> guestShare(List<Source> sources) throws IOException;

    void guestUnshare(String id);

    void guestAccept(String id) throws IOException;

    void guestReject(String id);

    /** {active, available, url?, expiresAt?, claimed?, shared:[{id,name,size}], offers:[{id, files, text?}]} */
    Map<String, Object> guestState();

    boolean receiving();

    /** Pauses or resumes receiving: offers get 503 'paused'; the server and discovery keep running. */
    void setReceiving(boolean on);

    /**
     * Trusts the device at host:port by the certificate it presents (trust on first use; the other side
     * must pair back). The address is kept in manual-peers.json and re-probed on every start.
     */
    TrustStore.Device pairManual(String host, int port, String alias) throws IOException;

    /**
     * Looks at the device at host:port without trusting it: its id, its name, and the pairing code to
     * compare with what that device shows (both compute it from the two ids).
     */
    Engine.PairProbe pairProbe(String host, int port) throws IOException;

    /** The pairing code with a device (the same number that device shows for this one). */
    String pairingCode(String deviceId);

    /**
     * Redeems a PC's QR pair link (meshdrop://pair?…): proves the link's secret over TLS pinned to that
     * PC, which then trusts this phone, and trusts the PC in turn. A direct pairing: no mesh.
     */
    TrustStore.Device pairByLink(String uri, String alias) throws IOException;

    /**
     * Same, and {@code expectDeviceId} (may be null) is the device whose pairing code the user checked
     * (pairProbe): a different certificate answering now is refused.
     */
    TrustStore.Device pairManual(String host, int port, String alias, String expectDeviceId) throws IOException;

    /** Looks for a MeshDrop device at host:port (nearby until paired); a known device that answers may auto-resume. */
    void addNearby(String host, int port) throws IOException;

    /**
     * Unpairs a manually paired device: no longer trusted, its saved address and unfinished sends are
     * dropped; on the LAN it shows as nearby again (Pair re-pairs it). Mesh members are revoked on the hub.
     */
    void unpair(String query) throws IOException;

    void forgetPeer(String deviceId);

    /** Mesh members, paired devices (on the LAN, through the hub, or offline) and untrusted LAN peers; never this device. */
    List<EngineDevice> devices();

    /**
     * Probes every address of this device's /24 networks (or `cidrs`, at most 512 addresses) on the
     * given ports and returns how many devices it found that were not known before.
     */
    int scanSubnet(List<String> cidrs, List<Integer> ports, int timeoutMs, int concurrency) throws IOException, InterruptedException;

    /** Resolves a unique prefix (at least 4 hex characters) of a trusted device id. */
    String resolveDeviceId(String query);

    /** Bluetooth turned on or off, or the app may now use it: drops the links and starts them again. */
    void restartBluetooth();

    /** The link policy (No Wi-Fi settings): Bluetooth on/off, everything over Bluetooth, per-device mode. */
    void setLinkPolicy(LinkPolicy p);

    LinkPolicy linkPolicy();

    /** How a device may be reached: "wifi" whenever this engine has no Bluetooth. */
    String linkMode(String deviceId);

    /** Whether the device is reached over Bluetooth right now (live sound picks Opus then). May dial. */
    boolean viaBluetooth(String deviceId);

    /** The Bluetooth address last used for a device, or null. */
    String btAddress(String deviceId);

    /**
     * Bytes of a Bluetooth stream (by its Stream.localPort()) the device (its full id, as
     * resolveDeviceId gives it) has not taken yet, or -1 when the stream does not go over a Bluetooth link
     * to it. Cheap enough to ask for every sound frame.
     */
    long btBacklog(String deviceId, int localPort);

    /** Devices with a Bluetooth link up now. */
    List<String> btLinked();

    /** GET /mesh/v1/stream/<path>: the body as it comes (HTTP/1.0, so it is never chunked). */
    Engine.Stream streamFrom(String deviceId, String path) throws IOException;

    /** POST /mesh/v1/stream/<path>: what is written to `out` goes as chunks until close(). */
    Engine.Stream streamTo(String deviceId, String path, String contentType) throws IOException;

    void setAppHandler(MeshServer.AppHandler h);

    /** {status, body} of an app message to a paired device: LAN when it is there, else through the hub. */
    Map<String, Object> appSend(String deviceId, Map<String, Object> msg, int timeoutMs) throws IOException;

    /** Seals the files here and uploads only ciphertext to the hub (or relay hub) this device is linked to. */
    MemberLinks.Made linkCreate(List<Source> files, String text, long expiresInMs, String password, int maxDownloads) throws IOException;

    /** This device's links on its hub, each with its full URL (key included) when it was made here. */
    List<Map<String, Object>> linkList() throws IOException;

    void linkRevoke(String id) throws IOException;

    /**
     * Sends to each device (unique trusted id prefixes), or to every trusted device present when
     * `ids` is null ("all"). Bad prefixes throw UnknownDevice before anything is sent. A trusted
     * device that is not present fails 'offline'. Progress and result events carry `tag`.
     */
    CompletableFuture<List<SendResult>> send(List<String> ids, List<SendItem> items, String tag);

    /** `backup`: a photo backup (the receiver files it in its backup folder). */
    CompletableFuture<List<SendResult>> send(List<String> ids, List<SendItem> items, String tag, boolean backup);

    /** Copied files or an image: the receiver puts them on its clipboard. */
    CompletableFuture<List<SendResult>> sendClipboardFiles(List<String> ids, List<SendItem> items, String tag);

    /** M11: with burn after reading and/or print on the receiver. */
    CompletableFuture<List<SendResult>> sendWith(List<String> ids, List<SendItem> items, String tag, boolean burn, boolean print);

    CompletableFuture<List<SendResult>> sendClipboard(List<String> ids, String text, String tag);

    /** Resumes every unfinished send whose device is trusted and present. */
    CompletableFuture<List<SendResult>> resumePending();

    /** Unfinished sends, oldest first. */
    List<Engine.OutboxItem> listOutbox();

    /** Drops an unfinished send (unique session id prefix) and tells its receiver to discard it. */
    boolean removeOutbox(String prefix) throws IOException;

    // ---- the app's book ---------------------------------------------------------------------------

    /**
     * Keeps this engine's transfers in the core's book `book` (HistoryStore.book): progress then stays in
     * the core, and "rows" events say when to read the rows again. False: this engine cannot.
     */
    default boolean bindBook(long book) {
        return false;
    }

    /** The unfinished sends as the app shows them; the rows of the bound book follow them. */
    default List<Map<String, Object>> bookOutbox() {
        throw new UnsupportedOperationException();
    }

    /** Looks up the device names of the bound book's new rows. */
    default void nameBookRows() {}

    // ---- device files -------------------------------------------------------------------------------

    /**
     * An engine that can answers a paired device's file requests ({kind:"fs"} app messages) itself;
     * others hand them to the app handler like every message.
     */
    default void setFsShare(FsShare.Access access) {}

    /** Copies a paired device's file to `dest`. */
    default void fsDownload(String deviceId, String vpath, File dest) throws IOException {
        FsShare.download(this::appSend, deviceId, vpath, dest);
    }

    /** Copies `src` into a folder of a paired device under a free name; the path it got there. */
    default String fsUpload(String deviceId, Source src, String vdir) throws IOException {
        return FsShare.upload(this::appSend, deviceId, src, vdir);
    }

    /**
     * Starts (once) this engine's WebDAV address for other apps on this phone and returns it, ending in
     * "/", or null when the engine has none. `dir` keeps its token.
     */
    default String fsDav(File dir) throws IOException {
        return null;
    }

    /** Folder name → device id of the devices that address shows. */
    default Map<String, String> fsDavNames() {
        return Collections.emptyMap();
    }

    /** Stops the engine for good and frees what it holds. */
    @Override
    void close();
}
