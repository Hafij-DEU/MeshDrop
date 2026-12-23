package io.github.hafijbge.meshdrop.engine.app;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;

import org.junit.Test;

public class LiveTrimTest {
    static int ms(int n) {
        return 48 * n; // frames at 48 kHz
    }

    @Test
    public void onWiFiABacklogIsCutBackTo45ms() {
        LiveTrim t = LiveTrim.lan();
        assertEquals(ms(45), t.keep(ms(200), 0));
        assertEquals(ms(20), t.keep(ms(20), ms(75)));
        assertEquals(0, t.keep(ms(20), ms(80)));
    }

    /** Plays `seconds` of 10 ms pieces onto a track that holds 60 ms; each arrives up to `lateMs` late. */
    private static int queuedAfter(LiveTrim t, int startMs, int seconds, int lateMs, int[] dry) {
        java.util.Random r = new java.util.Random(1);
        int queued = ms(startMs);
        int late = 0;
        for (int i = 0; i < seconds * 100; i++) {
            int now = r.nextInt(lateMs + 1);
            queued -= ms(10 + now - late); // what played since the last piece
            late = now;
            if (queued < 0) {
                dry[0]++;
                queued = 0;
            }
            queued += t.keep(ms(10), queued);
        }
        return queued / 48;
    }

    @Test
    public void onSteadyWiFiAStandingDelayGoesAway() {
        LiveTrim t = LiveTrim.lan();
        t.fit(ms(60));
        int[] dry = new int[1];
        int left = queuedAfter(t, 60, 10, 3, dry);
        assertTrue("left " + left, left <= 35);
        assertEquals(0, dry[0]);
    }

    @Test
    public void onUnsteadyWiFiTheReserveStays() {
        LiveTrim t = LiveTrim.lan();
        t.fit(ms(60));
        int[] dry = new int[1];
        queuedAfter(t, 60, 120, 18, dry);
        assertEquals(0, dry[0]);
    }

    @Test
    public void aFullTrackIsNeverWrittenPastItsEnd() {
        // more would block the writer, and the delay would hide in the connection
        LiveTrim t = LiveTrim.lan();
        t.fit(ms(60));
        assertEquals(ms(10), t.keep(ms(10), ms(50)));
        assertEquals(0, t.keep(ms(10), ms(55)));
    }

    @Test
    public void aCutIsBlended() {
        byte[] pcm = new byte[ms(20) * 4];
        for (int i = 0; i < pcm.length; i += 2) { // 1000 in the part left out, 2000 after it
            int v = i < ms(10) * 4 ? 1000 : 2000;
            pcm[i] = (byte) v;
            pcm[i + 1] = (byte) (v >> 8);
        }
        int from = ms(10) * 4;
        LiveTrim.blend(pcm, from, pcm.length);
        int prev = 1000;
        for (int i = from; i < pcm.length; i += 4) {
            int v = (short) ((pcm[i] & 0xff) | pcm[i + 1] << 8);
            assertTrue(v >= prev && v - prev <= 20);
            prev = v;
        }
        assertEquals(2000, prev);
    }

    @Test
    public void overBluetoothABurstThatFitsIsPlayedWhole() {
        // RFCOMM delivers in bursts: a 300 ms burst onto 100 ms queued is jitter, not a backlog
        LiveTrim t = LiveTrim.bluetooth();
        assertEquals(ms(300), t.keep(ms(300), ms(100)));
        assertEquals(ms(40), t.keep(ms(40), ms(400)));
        assertEquals(0, t.dropped());
    }

    @Test
    public void overBluetoothABacklogIsCutBackToTheTarget() {
        LiveTrim t = LiveTrim.bluetooth();
        // 300 ms queued + 400 ms arriving passes the 500 ms ceiling: keep only up to 200 ms queued
        assertEquals(0, t.keep(ms(400), ms(300)));
        assertEquals(ms(150), t.keep(ms(2000), ms(50)));
        assertEquals(ms(400) + ms(1850), t.dropped());
    }
}
