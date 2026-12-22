import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { GDriveManager } from '../src/main/gdrive.ts';

// Google Drive sign-in: gdriveAuthStart resolves with the new state once the browser comes back to
// the local OAuth callback, and a new account joins the list instead of replacing the old one.

let home: string;
let manager: GDriveManager;

type Http = { handleHttp(req: { url: string; method?: string; headers?: object }, res: FakeRes): Promise<void> };
class FakeRes {
  statusCode = 200;
  body = '';
  writeHead(code: number): this {
    this.statusCode = code;
    return this;
  }
  setHeader(): void {}
  end(b?: string): void {
    this.body = b ?? '';
  }
}

/** Plays the browser: Google sends it back to the callback with `query`. */
async function callback(query: string): Promise<FakeRes> {
  const res = new FakeRes();
  await (manager as unknown as Http).handleHttp({ url: `/oauth/callback?${query}`, method: 'GET', headers: {} }, res).catch((e: Error) => {
    res.statusCode = 500;
    res.body = e.message;
  });
  return res;
}

beforeEach(async () => {
  home = mkdtempSync(join(tmpdir(), 'meshdrop-drive-signin-'));
  writeFileSync(join(home, 'gdrive-state.json'), JSON.stringify({
    config: { clientId: 'client', clientSecret: 'secret', accountEmail: 'a@example.com', accessToken: 'a-at', refreshToken: 'a-rt', expiresAt: Date.now() + 3_600_000 },
    transfers: [],
    liveRules: [],
  }));
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: { headers?: Record<string, string> }) => {
    if (url.startsWith('https://oauth2.googleapis.com/token')) return Response.json({ access_token: 'b-at', refresh_token: 'b-rt', expires_in: 3600 });
    if (url.includes('/about?')) {
      const b = init?.headers?.Authorization === 'Bearer b-at';
      return Response.json({ user: { emailAddress: b ? 'b@example.com' : 'a@example.com' }, storageQuota: { usage: '1', limit: '2' } });
    }
    return Response.json({ files: [] });
  }));
  manager = new GDriveManager(home);
  vi.spyOn(manager as unknown as { startLocalHttpServer(): void }, 'startLocalHttpServer').mockImplementation(() => {});
  await manager.start();
});

afterEach(() => {
  manager.stop?.();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  rmSync(home, { recursive: true, force: true });
});

it('resolves with the new account once the callback arrives, and keeps the old account', async () => {
  let opened = '';
  const s = await manager.signIn(async (url) => {
    opened = url;
    const state = new URL(url).searchParams.get('state')!;
    setTimeout(() => void callback(`code=c1&state=${state}`), 10);
  });
  expect(new URL(opened).searchParams.get('prompt')).toBe('consent select_account');
  expect(s.accountEmail).toBe('b@example.com');
  expect(s.accounts?.map((a) => a.email).sort()).toEqual(['a@example.com', 'b@example.com']);
  // switching back uses a's own tokens
  expect(manager.switchAccount('a@example.com').accountEmail).toBe('a@example.com');
});

it('rejects when the person cancels in the browser', async () => {
  await expect(manager.signIn(async (url) => {
    const state = new URL(url).searchParams.get('state')!;
    setTimeout(() => void callback(`error=access_denied&state=${state}`), 10);
  })).rejects.toThrow('Google sign-in was cancelled.');
  expect(manager.getPublicState().accountEmail).toBe('a@example.com');
});

it('ignores a stale callback from an older tab', async () => {
  const p = manager.signIn(async (url) => {
    const state = new URL(url).searchParams.get('state')!;
    setTimeout(() => void (async () => {
      const stale = await callback('code=old&state=not-the-current-one');
      expect(stale.statusCode).toBe(500);
      await callback(`code=c2&state=${state}`);
    })(), 10);
  });
  await expect(p).resolves.toMatchObject({ accountEmail: 'b@example.com' });
});

it('rejects after the timeout', async () => {
  await expect(manager.signIn(async () => {}, 50)).rejects.toThrow('timed out');
});

it('a second click reopens the same sign-in, and either tab finishes it', async () => {
  const urls: string[] = [];
  const first = manager.signIn(async (url) => void urls.push(url));
  const second = manager.signIn(async (url) => {
    urls.push(url);
    const state = new URL(url).searchParams.get('state')!;
    setTimeout(() => void callback(`code=c3&state=${state}`), 10);
  });
  expect(urls[1]).toBe(urls[0]);
  await expect(first).resolves.toMatchObject({ accountEmail: 'b@example.com' });
  await expect(second).resolves.toMatchObject({ accountEmail: 'b@example.com' });
});

it('signs out of one account (revoked at Google) and keeps the other', async () => {
  await manager.signIn(async (url) => {
    const state = new URL(url).searchParams.get('state')!;
    setTimeout(() => void callback(`code=c4&state=${state}`), 10);
  });
  const s = manager.removeAccount('b@example.com');
  expect(s.accountEmail).toBe('a@example.com');
  expect(s.accounts?.map((a) => a.email)).toEqual(['a@example.com']);
  expect(vi.mocked(fetch).mock.calls.some(([u]) => String(u).startsWith('https://oauth2.googleapis.com/revoke?token=b-rt'))).toBe(true);
});

it('Sign Out signs out of every account', async () => {
  await manager.signIn(async (url) => {
    const state = new URL(url).searchParams.get('state')!;
    setTimeout(() => void callback(`code=c5&state=${state}`), 10);
  });
  const s = manager.logout();
  expect(s.authenticated).toBe(false);
  expect(s.accounts ?? []).toEqual([]);
});
