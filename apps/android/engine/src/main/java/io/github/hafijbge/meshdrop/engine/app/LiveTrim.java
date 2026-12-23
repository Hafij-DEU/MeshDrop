package io.github.hafijbge.meshdrop.engine.app;

/**
 * Keeps live sound live on the phone: decides how much of what just arrived a playing track takes.
 * Once more than `high` would be queued, the newest audio is kept only up to `target` queued and the
 * rest dropped, or a stall's delay would last for the rest of the stream. Over Wi-Fi a queue that stays
 * longer than the link needs is also shortened, 10 ms a second, until only a small reserve is left.
 * A Bluetooth link delivers in bursts (sniff intervals, a radio shared with earbuds), so there a burst
 * that still fits under 500 ms is jitter and plays whole; cutting it to 120 ms made the sound stutter.
 */
public final class LiveTrim {
    static final int RATE = 48_000;
    /** How often the queue is judged, in sound that arrived: 1 s. */
    private static final int WINDOW = RATE;
    private static final int STEP = RATE / 1000 * 10;
    private static final int MIN_RESERVE = RATE / 1000 * 20;
    private final int target;
    private int high;
    private long dropped;
    /** What should still be queued when the next sound arrives; 0: the queue is not shortened. */
    private int reserve;
    private int seen;
    private int lowest = Integer.MAX_VALUE;
    private int calm;

    LiveTrim(int targetMs, int highMs) {
        target = RATE / 1000 * targetMs;
        high = RATE / 1000 * highMs;
    }

    public static LiveTrim lan() {
        // Low-latency Wi-Fi trim with burst headroom (45 ms target, 95 ms high) so steady-state delay stays tight.
        LiveTrim t = new LiveTrim(45, 95);
        t.reserve = MIN_RESERVE;
        return t;
    }

    /** SonoBus-style ultra-low-latency Wi-Fi mode (5 ms Opus / 5 ms ADPCM UDP frames). */
    public static LiveTrim ultra() {
        return new LiveTrim(15, 45);
    }

    public static LiveTrim bluetooth() {
        return new LiveTrim(200, 500);
    }

    /** The most frames a track should hold. */
    public int highFrames() {
        return high;
    }

    /**
     * The track holds only `capacity` frames. Without this limit a full track blocks the writer, and late sound
     * then waits in the connection, where it is not counted and so never dropped.
     */
    public void fit(int capacity) {
        high = Math.min(high, Math.max(capacity, target));
    }

    /** Of `incoming` frames arriving with `queued` frames not yet played, how many (the newest) to keep. */
    public int keep(int incoming, int queued) {
        int keep = queued + incoming <= high ? incoming : Math.min(incoming, Math.max(0, target - queued));
        if (reserve > 0) keep -= Math.min(keep, surplus(incoming, queued));
        dropped += incoming - keep;
        return keep;
    }

    /** Once a second: how many frames to leave out because the queue never got near running dry. */
    private int surplus(int incoming, int queued) {
        lowest = Math.min(lowest, queued);
        seen += incoming;
        if (seen < WINDOW) return 0;
        int low = lowest;
        seen = 0;
        lowest = Integer.MAX_VALUE;
        if (low < RATE / 1000 * 2) { // it ran dry or nearly: this link needs more
            reserve = Math.min(target, reserve + STEP);
            calm = 0;
            return 0;
        }
        if (++calm >= 30 && reserve > MIN_RESERVE) {
            reserve = Math.max(MIN_RESERVE, reserve - STEP / 2);
            calm = 0;
        }
        return Math.min(STEP, Math.max(0, low - reserve));
    }

    /**
     * Frames before `from` (bytes, s16le stereo) are left out: blends the first 2 ms of what plays next with
     * what would have come, so the cut makes no click.
     */
    public static void blend(byte[] pcm, int from, int end) {
        int frames = Math.min(RATE / 1000 * 2, Math.min(from, end - from) / 4);
        for (int i = 0; i < frames * 2; i++) {
            int a = i * 2;
            int b = from + i * 2;
            int was = (short) ((pcm[a] & 0xff) | pcm[a + 1] << 8);
            int next = (short) ((pcm[b] & 0xff) | pcm[b + 1] << 8);
            int f = i / 2;
            int v = (was * (frames - f) + next * f) / frames;
            pcm[b] = (byte) v;
            pcm[b + 1] = (byte) (v >> 8);
        }
    }

    /** Frames dropped so far. */
    public long dropped() {
        return dropped;
    }
}
