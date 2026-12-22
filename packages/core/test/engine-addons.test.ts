// Add-on transports (addons.ts) through the engine: peers show as devices, offers go to the add-on,
// received files land in the inbox under a safe name, sends reach the add-on.
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import type { AddonHost, AddonOffer, AddonTransport } from '../src/addons.ts';
import { Engine, type EngineEvent } from '../src/engine.ts';

const tmps: string[] = [];
const engines: Engine[] = [];
afterEach(async () => {
  for (const e of engines.splice(0)) await e.stop();
  for (const d of tmps.splice(0)) rmSync(d, { recursive: true, force: true });
});

class FakeAddon implements AddonTransport {
  readonly id = 'fake';
  readonly label = 'Fake Share';
  host: AddonHost | null = null;
  offers: AddonOffer[] = [];
  sent: { peer: string; paths: string[]; text?: string }[] = [];
  stopped = false;
  async start(host: AddonHost): Promise<void> {
    this.host = host;
  }
  async stop(): Promise<void> {
    this.stopped = true;
  }
  peers() {
    return [{ id: 'p1', alias: 'Phone', lastSeen: 1 }];
  }
  async send(peer: string, items: { paths: string[]; text?: string }) {
    this.sent.push({ peer, ...items });
  }
  pending() {
    return this.offers;
  }
  has(id: string) {
    return this.offers.some((o) => o.id === id);
  }
  async accept(id: string) {
    this.offers = this.offers.filter((o) => o.id !== id);
    const part = join(this.host!.partialDir, 'x.part');
    writeFileSync(part, 'addon bytes');
    const path = await this.host!.land(part, '../evil/name.txt');
    this.host!.emit({ type: 'received', id, alias: 'Phone', files: [path] });
  }
  async reject(id: string) {
    this.offers = this.offers.filter((o) => o.id !== id);
    this.host!.emit({ type: 'rejected', id });
  }
}

describe('engine add-on transports', () => {
  it('shows add-on peers, routes offers and sends to the add-on, and lands its files in the inbox', async () => {
    const d = mkdtempSync(join(tmpdir(), 'md-addon-'));
    tmps.push(d);
    const t = new FakeAddon();
    const e = await Engine.create({ home: join(d, 'h'), inbox: join(d, 'inbox'), port: 0, alias: 'PC', discovery: false, guest: false, localsend: false, addons: [t] });
    engines.push(e);
    const events: EngineEvent[] = [];
    e.on('event', (ev: EngineEvent) => events.push(ev));
    await e.start();
    expect(t.host).toMatchObject({ alias: 'PC' });
    expect(e.devices().find((x) => x.deviceId === 'fake:p1')).toMatchObject({ role: 'addon', transport: 'Fake Share', trusted: false, alias: 'Phone' });
    t.offers.push({ id: 'o1', alias: 'Phone', files: [{ name: 'name.txt', size: 11 }] as never });
    t.host!.emit({ type: 'offer', ...t.offers[0]! });
    expect(events.find((x) => x.source === 'guest' && x.type === 'offer')).toMatchObject({ id: 'o1', via: 'addon', transport: 'Fake Share' });
    expect(e.guestState().offers).toMatchObject([{ id: 'o1', via: 'addon', transport: 'Fake Share' }]);
    await e.guestAccept('o1');
    expect(readFileSync(join(d, 'inbox', 'name.txt'), 'utf8')).toBe('addon bytes');
    expect(events.find((x) => x.source === 'guest' && x.type === 'received')).toMatchObject({ id: 'o1', via: 'addon' });
    await e.addonSend('fake:p1', { paths: ['/x'], text: 'hi' });
    expect(t.sent).toEqual([{ peer: 'p1', paths: ['/x'], text: 'hi' }]);
    await expect(e.addonSend('nope:p1', { paths: [] })).rejects.toThrow('that add-on is not running');
    await e.stop();
    expect(t.stopped).toBe(true);
  });
});
