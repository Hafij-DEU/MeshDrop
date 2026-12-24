import { describe, expect, it, vi } from 'vitest';
import { knownAdbGuids, planWirelessAdbReconnect, runWirelessAdbReconnect } from '../src/main/wifi-adb.ts';

const tablet = { name: 'adb-Tablet-A1b2', address: '192.168.10.4', port: 41903 };
const phone = { name: 'adb-Tecno-Z9x8', address: '192.168.10.5', port: 42217 };
const paired = new Set(['adb-Tablet', 'adb-Tecno']);

describe('Wireless Debugging reconnection', () => {
  it('reads only complete identity records from the ADB pairing cache', () => {
    // Two host_infos entries, each with a length-delimited guid.
    const data = Buffer.from('0a0c0a0a6164622d5461626c65740a0b0a096164622d5465636e6f', 'hex');
    expect(knownAdbGuids(data)).toEqual(paired);
    expect(knownAdbGuids(data.subarray(0, -1))).toEqual(new Set());
    expect(knownAdbGuids(Buffer.from('0a0b0a096164622d4131323334', 'hex'))).toEqual(new Set(['adb-A1234']));
  });

  it('uses the currently advertised port for each previously paired device', () => {
    const advertisements = [
      tablet,
      phone,
      { name: 'adb-Unknown-12ab', address: '192.168.10.9', port: 51234 },
      { name: phone.name, address: '127.0.0.1', port: 51234 },
      { name: phone.name, address: '8.8.8.8', port: 51234 },
      { name: phone.name, address: '192.168.10.5', port: 70000 },
    ];
    expect(planWirelessAdbReconnect(advertisements, paired, new Set())).toEqual([
      ['192.168.10.4:41903'],
      ['192.168.10.5:42217'],
    ]);
  });

  it('reconnects the phone even when a different paired tablet is already connected', async () => {
    const connect = vi.fn().mockResolvedValue(true);
    await runWirelessAdbReconnect({
      paired: async () => paired,
      discover: async () => [tablet, phone],
      active: async () => new Set(['adb-Tablet-A1b2._adb-tls-connect._tcp']),
      connect,
    }, new AbortController().signal);
    expect(connect.mock.calls).toEqual([['192.168.10.5:42217']]);
  });

  it('does not replace an already active transport using a numeric serial', () => {
    expect(planWirelessAdbReconnect([tablet, phone], paired, new Set(['192.168.10.4:41903']))).toEqual([
      ['192.168.10.5:42217'],
    ]);
  });

  it('does not start discovery or ADB when no devices have been paired', async () => {
    const discover = vi.fn();
    const active = vi.fn();
    const connect = vi.fn();
    await runWirelessAdbReconnect({
      paired: async () => new Set(),
      discover,
      active,
      connect,
    }, new AbortController().signal);
    expect(discover).not.toHaveBeenCalled();
    expect(active).not.toHaveBeenCalled();
    expect(connect).not.toHaveBeenCalled();
  });

  it('does not connect a discovered phone if Reefora Drop stopped during discovery', async () => {
    const controller = new AbortController();
    const connect = vi.fn();
    await runWirelessAdbReconnect({
      paired: async () => paired,
      discover: async () => {
        controller.abort();
        return [phone];
      },
      active: async () => new Set(),
      connect,
    }, controller.signal);
    expect(connect).not.toHaveBeenCalled();
  });
});
