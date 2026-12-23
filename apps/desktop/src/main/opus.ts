// M14: live sound over Bluetooth. Raw PCM (192 kB/s stereo) does not fit an RFCOMM link, so sound
// there goes as Opus in RTP, framed per RFC 4571 (u16 length + RTP packet; payload type 96, 48 kHz
// clock, 20 ms frames). GStreamer does the codec; MeshDrop keeps its raw-PCM capture and sinks and
// puts these transforms between them and the link.
import { spawn } from 'node:child_process';
import { Duplex, PassThrough } from 'node:stream';

/** The content type of an Opus stream. */
export const opusType = (channels: 1 | 2): string => `audio/opus-rtp; channels=${channels}`;

/** The channel count of an Opus content type, or null for anything else (raw PCM). */
export function opusChannels(contentType: string | undefined): 1 | 2 | null {
  const m = /^audio\/opus-rtp\s*(?:;\s*channels=([12]))?/i.exec(contentType ?? '');
  if (!m) return null;
  return m[1] === '1' ? 1 : 2;
}

/**
 * 24 kbit/s when nothing else is asked; Settings picks 8 to 32 (12 by default). Stereo was 96 kbit/s,
 * then 48 kbit/s, but a phone that is the Bluetooth central lets this PC send only about 6 kB/s, so the
 * sound fell behind and broke up. The phone sends at the rate picked in its own Settings.
 */
export const opusBitrate = (_channels: 1 | 2): number => 24_000;

/**
 * How many bytes of sound may queue ahead of a phone over Bluetooth: 1 s of Opus at `bitrate` plus
 * its RTP, RFC 4571 and HTTP chunk overhead (about 1.3 kB/s at 50 frames a second). The count
 * includes bytes on their way, and a phone's credit takes 0.4 s or more to come back, so a cap much
 * under 1 s drops sound even while the link keeps up.
 */
export const opusLiveBytes = (bitrate: number): number => bitrate / 8 + 1300;

const RTP_CAPS = 'application/x-rtp-stream,media=audio,clock-rate=48000,encoding-name=OPUS,payload=96';

/**
 * gst-launch arguments: s16le 48 kHz PCM in, RFC 4571 Opus RTP out. A frame leaves only once it is full, and
 * the phone's decoder holds one back, so over Wi-Fi 10 ms frames bring the sound about 20 ms earlier than
 * the 20 ms ones that a Bluetooth link needs to save bytes.
 */
export function encodeArgs(channels: 1 | 2, bitrate = opusBitrate(channels), frameSizeMs = 20): string[] {
  return [
    '-q', 'fdsrc', 'fd=0', `blocksize=${frameSizeMs * 48 * channels * 2}`, '!',
    'rawaudioparse', 'format=pcm', 'pcm-format=s16le', 'sample-rate=48000', `num-channels=${channels}`, '!',
    'audioconvert', '!',
    'opusenc', `bitrate=${bitrate}`, 'bitrate-type=vbr', `frame-size=${frameSizeMs}`, 'inband-fec=true', 'packet-loss-percentage=10', '!',
    'rtpopuspay', 'pt=96', '!',
    'rtpstreampay', '!',
    'fdsink', 'fd=1', 'sync=false',
  ];
}

/** gst-launch arguments: RFC 4571 Opus RTP in, s16le 48 kHz PCM out. */
function decodeArgs(channels: 1 | 2): string[] {
  return [
    '-q', 'fdsrc', 'fd=0', '!',
    RTP_CAPS, '!',
    'rtpstreamdepay', '!',
    'rtpopusdepay', '!',
    'opusdec', 'plc=true', '!',
    'audioconvert', '!', 'audioresample', '!',
    `audio/x-raw,format=S16LE,rate=48000,channels=${channels}`, '!',
    'fdsink', 'fd=1', 'sync=false',
  ];
}

/** A gst-launch process as a Duplex: write to its stdin, read its stdout; destroy() kills it. */
function gst(args: string[], cmd = 'gst-launch-1.0'): Duplex {
  const p = spawn(cmd, args, { stdio: ['pipe', 'pipe', 'ignore'] });
  const out = new PassThrough();
  p.stdout.pipe(out);
  p.stdin.on('error', () => undefined);
  // Node accepts a {writable, readable} pair here; its typings only know web streams for that form
  const d = Duplex.from({ writable: p.stdin, readable: out } as unknown as Parameters<typeof Duplex.from>[0]);
  p.on('error', (e) => d.destroy(new Error(`Sound over Bluetooth needs GStreamer (gst-launch-1.0): ${e.message}`)));
  d.on('close', () => p.kill());
  return d;
}

/** PCM in, Opus RTP (RFC 4571) out. */
export function opusEncoder(channels: 1 | 2, o: { bitrate?: number; frameSizeMs?: number; cmd?: string } = {}): Duplex {
  return gst(encodeArgs(channels, o.bitrate, o.frameSizeMs), o.cmd);
}

/**
 * Direct GStreamer PCM -> Opus (VBR + In-Band FEC) -> UDP RTP sender.
 * When `qos` is true, sets `qos-dscp=46` (DSCP EF / Wi-Fi WMM Voice AC_VO priority) directly on the
 * kernel UDP socket so Wi-Fi cards & routers prioritize audio ahead of downloads—no router config needed.
 */
export function opusUdpSender(
  host: string,
  port: number,
  o: { channels?: 1 | 2; bitrate?: number; frameSizeMs?: number; qos?: boolean; cmd?: string; onBytes?: (n: number) => void } = {},
): { stdin: NodeJS.WritableStream; stop: () => void } {
  const ip = host.startsWith('::ffff:') ? host.slice(7) : host;
  const channels = o.channels ?? 2;
  const bitrate = o.bitrate ?? 96_000;
  const frameSize = o.frameSizeMs ?? 20;
  const sinkArgs = ['udpsink', `host=${ip}`, `port=${port}`, 'sync=false'];
  if (o.qos !== false) sinkArgs.push('qos-dscp=46');
  const blockBytes = Math.max(960, frameSize * 48 * channels * 2);
  const args = [
    '-q', 'fdsrc', 'fd=0', `blocksize=${blockBytes}`, '!',
    'rawaudioparse', 'format=pcm', 'pcm-format=s16le', 'sample-rate=48000', `num-channels=${channels}`, '!',
    'audioconvert', '!',
    'opusenc', `bitrate=${bitrate}`, 'bitrate-type=vbr', `frame-size=${frameSize}`, 'inband-fec=true', 'packet-loss-percentage=10', '!',
    'rtpopuspay', 'pt=96', '!',
    'tee', 'name=t',
    't.', '!', 'queue', 'max-size-buffers=2', 'leaky=downstream', '!', ...sinkArgs,
    't.', '!', 'queue', 'max-size-buffers=2', 'leaky=downstream', '!', 'fdsink', 'fd=1', 'sync=false',
  ];
  const p = spawn(o.cmd ?? 'gst-launch-1.0', args, { stdio: ['pipe', 'pipe', 'ignore'] });
  p.stdin.on('error', () => undefined);
  p.stdout.on('data', (chunk: Buffer) => o.onBytes?.(chunk.length));
  return {
    stdin: p.stdin,
    stop: () => {
      try { p.kill(); } catch { /* ignore */ }
    },
  };
}

/** Opus RTP (RFC 4571) in, PCM out. */
export function opusDecoder(channels: 1 | 2, cmd?: string): Duplex {
  return gst(decodeArgs(channels), cmd);
}
