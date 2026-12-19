import { createSocket } from 'node:dgram';
import type { Readable } from 'node:stream';

/**
 * Streams RFC 4571 framed Opus RTP packets (`[u16be len][RTP payload]`) over UDP to `host:port`.
 * Unlike HTTP/TCP, a lost Wi-Fi packet never stalls subsequent packets (no head-of-line blocking).
 */
export function streamOpusOverUdp(opusRtp: Readable, host: string, port: number): () => void {
  const ip = host.startsWith('::ffff:') ? host.slice(7) : host;
  const sock = createSocket('udp4');
  let carry = Buffer.alloc(0);
  let closed = false;

  const onData = (chunk: Buffer) => {
    if (closed) return;
    const buf = carry.length ? Buffer.concat([carry, chunk]) : chunk;
    let at = 0;
    while (at + 2 <= buf.length) {
      const len = buf.readUInt16BE(at);
      if (at + 2 + len > buf.length) break;
      const packet = buf.subarray(at + 2, at + 2 + len);
      sock.send(packet, port, ip, () => undefined);
      at += 2 + len;
    }
    carry = at < buf.length ? Buffer.from(buf.subarray(at)) : Buffer.alloc(0);
  };

  opusRtp.on('data', onData);
  sock.on('error', () => undefined);

  return () => {
    if (closed) return;
    closed = true;
    opusRtp.off('data', onData);
    try {
      sock.close();
    } catch {
      // already closed
    }
  };
}
