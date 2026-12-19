package io.github.hafijbge.meshdrop.engine.bt;

import java.io.IOException;
import java.io.InputStream;

/**
 * Zero-latency stereo IMA-ADPCM decoder (1 byte/frame -> 4 bytes s16le stereo PCM).
 * 4:1 compression (1536 kbps -> 384 kbps) with 0 ms framing latency and trivial CPU cost.
 */
public final class ImaAdpcm {
    private static final int[] INDEX_TABLE = {-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8};
    private static final int[] STEP_TABLE = {
            7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97,
            107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
            876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428,
            4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350,
            22385, 24623, 27086, 29794, 32767
    };

    private ImaAdpcm() {}

    public static InputStream decoding(InputStream in) {
        return new InputStream() {
            private final byte[] raw = new byte[1024];
            private int predL = 0, idxL = 0;
            private int predR = 0, idxR = 0;

            private int decodeNibble(int code, boolean left) {
                int pred = left ? predL : predR;
                int idx = left ? idxL : idxR;
                int step = STEP_TABLE[idx];
                int delta = step >> 3;
                if ((code & 4) != 0) delta += step;
                if ((code & 2) != 0) delta += (step >> 1);
                if ((code & 1) != 0) delta += (step >> 2);
                pred = (code & 8) != 0 ? pred - delta : pred + delta;
                if (pred > 32767) pred = 32767;
                else if (pred < -32768) pred = -32768;
                idx += INDEX_TABLE[code & 0x0F];
                if (idx < 0) idx = 0;
                else if (idx > 88) idx = 88;
                if (left) { predL = pred; idxL = idx; } else { predR = pred; idxR = idx; }
                return pred;
            }

            @Override
            public int read() throws IOException {
                byte[] b = new byte[4];
                int n = read(b, 0, 4);
                return n <= 0 ? -1 : (b[0] & 0xFF);
            }

            @Override
            public int read(byte[] b, int off, int len) throws IOException {
                int maxFrames = Math.min(raw.length, len / 4);
                if (maxFrames <= 0) return 0;
                int n = in.read(raw, 0, maxFrames);
                if (n < 0) return -1;
                int outPos = off;
                for (int i = 0; i < n; i++) {
                    int v = raw[i] & 0xFF;
                    int l = decodeNibble(v & 0x0F, true);
                    int r = decodeNibble((v >>> 4) & 0x0F, false);
                    b[outPos++] = (byte) (l & 0xFF);
                    b[outPos++] = (byte) ((l >>> 8) & 0xFF);
                    b[outPos++] = (byte) (r & 0xFF);
                    b[outPos++] = (byte) ((r >>> 8) & 0xFF);
                }
                return n * 4;
            }

            @Override
            public void close() throws IOException {
                in.close();
            }
        };
    }

    /**
     * Self-synced 5 ms block IMA-ADPCM over UDP: [predL:i16le, idxL:u8, predR:i16le, idxR:u8, N bytes ADPCM].
     * Zero TCP bufferbloat and instant resync after any dropped packet.
     */
    public static InputStream decodingUdp(java.net.DatagramSocket sock, java.util.function.BooleanSupplier stop) {
        return new InputStream() {
            private final byte[] pktBuf = new byte[2048];
            private final byte[] pcmBuf = new byte[8192];
            private int pos = 0, len = 0;

            private int decodeStep(int code, int[] state) {
                int pred = state[0];
                int idx = state[1];
                int step = STEP_TABLE[idx];
                int delta = step >> 3;
                if ((code & 4) != 0) delta += step;
                if ((code & 2) != 0) delta += (step >> 1);
                if ((code & 1) != 0) delta += (step >> 2);
                pred = (code & 8) != 0 ? pred - delta : pred + delta;
                if (pred > 32767) pred = 32767;
                else if (pred < -32768) pred = -32768;
                idx += INDEX_TABLE[code & 0x0F];
                if (idx < 0) idx = 0;
                else if (idx > 88) idx = 88;
                state[0] = pred;
                state[1] = idx;
                return pred;
            }

            @Override
            public int read() throws IOException {
                byte[] b = new byte[1];
                int n = read(b, 0, 1);
                return n <= 0 ? -1 : (b[0] & 0xFF);
            }

            @Override
            public int read(byte[] b, int off, int req) throws IOException {
                while (pos >= len) {
                    if (stop.getAsBoolean() || sock.isClosed()) return -1;
                    java.net.DatagramPacket p = new java.net.DatagramPacket(pktBuf, pktBuf.length);
                    try {
                        sock.receive(p);
                    } catch (java.net.SocketTimeoutException te) {
                        continue;
                    } catch (java.net.SocketException se) {
                        return -1;
                    }
                    int plen = p.getLength();
                    if (plen <= 6) continue;
                    int predL = (short) ((pktBuf[0] & 0xFF) | ((pktBuf[1] & 0xFF) << 8));
                    int idxL = Math.max(0, Math.min(88, pktBuf[2] & 0xFF));
                    int predR = (short) ((pktBuf[3] & 0xFF) | ((pktBuf[4] & 0xFF) << 8));
                    int idxR = Math.max(0, Math.min(88, pktBuf[5] & 0xFF));
                    int[] stL = new int[] { predL, idxL };
                    int[] stR = new int[] { predR, idxR };
                    int frames = plen - 6;
                    int outPos = 0;
                    for (int i = 0; i < frames && outPos + 4 <= pcmBuf.length; i++) {
                        int v = pktBuf[6 + i] & 0xFF;
                        int l = decodeStep(v & 0x0F, stL);
                        int r = decodeStep((v >>> 4) & 0x0F, stR);
                        pcmBuf[outPos++] = (byte) (l & 0xFF);
                        pcmBuf[outPos++] = (byte) ((l >>> 8) & 0xFF);
                        pcmBuf[outPos++] = (byte) (r & 0xFF);
                        pcmBuf[outPos++] = (byte) ((r >>> 8) & 0xFF);
                    }
                    pos = 0;
                    len = outPos;
                }
                int take = Math.min(req, len - pos);
                System.arraycopy(pcmBuf, pos, b, off, take);
                pos += take;
                return take;
            }

            @Override
            public void close() {
                sock.close();
            }
        };
    }
}
