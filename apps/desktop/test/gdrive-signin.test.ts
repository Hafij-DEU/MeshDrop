import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { GDriveManager } from '../src/main/gdrive.ts';

// the developer's answers to requests for Full Drive access
const answers = vi.hoisted(() => ({ next: {} as Record<string, unknown>, asked: [] as unknown[] }));
vi.mock('@meshdrop/core/src/rust-engine.ts', async (original) => {
  const real = await original<typeof import('@meshdrop/core/src/rust-engine.ts')>();
  return {
    ...real,
    coreAsync: (method: string, args: object) => {
      if (method === 'driveAskAccess') return answers.asked.push(args), Promise.resolve({ token: 'device-token' });
      if (method === 'driveAccessState') return answers.next ? Promise.resolve(answers.next) : Promise.reject(new Error('offline'));
      return real.coreAsync(method, args as never);
    },
  };
});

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

/** Plays Google for one account: the token it gives says `scope`. */
function google(scope: string | undefined, email: string, refreshWorks = true): void {
  vi.mocked(fetch).mockImplementation((async (url: string, init?: { body?: URLSearchParams; headers?: Record<string, string> }) => {
    if (url.startsWith('https://oauth2.googleapis.com/token')) {
      if (init?.body?.get('grant_type') === 'refresh_token') return refreshWorks ? Response.json({ access_token: 'old-at', expires_in: 3600 }) : Response.json({ error: 'invalid_grant' }, { status: 400 });
      return Response.json({ access_token: 'new-at', refresh_token: 'new-rt', expires_in: 3600, scope });
    }
    if (url.includes('/about?')) return Response.json({ user: { emailAddress: init?.headers?.Authorization === 'Bearer a-at' ? 'a@example.com' : email }, storageQuota: {} });
    return Response.json({ files: [] });
  }) as unknown as typeof fetch);
}
const FULL = 'https://www.googleapis.com/auth/drive';
const OWN = `${FULL}.file`;
async function signIn(access?: { full?: boolean; email?: string }) {
  let page!: URL;
  const state = await manager.signIn(async (url) => {
    page = new URL(url);
    setTimeout(() => void callback(`code=c&state=${page.searchParams.get('state')}`), 5);
  }, 5000, access);
  return { state, asked: page.searchParams.get('scope'), hint: page.searchParams.get('login_hint') };
}
const refreshToken = () => (manager as unknown as { state: { config: { refreshToken?: string } } }).state.config.refreshToken;

it('asks for MeshDrop\'s own files only, and remembers the access of each account', async () => {
  expect(manager.getPublicState().fullAccess).toBe(true); // signed in before there was a choice
  google(OWN, 'b@example.com');
  const { state, asked } = await signIn();
  expect(asked).toBe(OWN);
  expect(state.fullAccess).toBe(false);
  expect(Object.fromEntries(state.accounts!.map((a) => [a.email, a.fullAccess]))).toEqual({ 'a@example.com': true, 'b@example.com': false });
  expect(manager.switchAccount('a@example.com').fullAccess).toBe(true);
  expect(manager.switchAccount('b@example.com').fullAccess).toBe(false);
});

it('turns full access on and off for the same account', async () => {
  google(OWN, 'a@example.com');
  const off = await signIn({ email: 'a@example.com' });
  expect([off.asked, off.hint, off.state.fullAccess, refreshToken()]).toEqual([OWN, 'a@example.com', false, 'new-rt']);
  google(`openid ${FULL}`, 'a@example.com');
  const on = await signIn({ full: true, email: 'a@example.com' });
  expect([on.asked, on.state.fullAccess, on.state.accounts?.length]).toEqual([FULL, true, 1]);
  google(OWN, 'a@example.com'); // asked for more, and Google gave less
  expect((await signIn({ full: true, email: 'a@example.com' })).state.fullAccess).toBe(false);
});

it('adding an account that is here with full access does not take it away', async () => {
  google(OWN, 'a@example.com');
  expect((await signIn()).state.fullAccess).toBe(true);
  expect(refreshToken()).toBe('a-rt');
  google(OWN, 'a@example.com', false); // but an expired sign-in is replaced
  expect((await signIn()).state.fullAccess).toBe(false);
  expect(refreshToken()).toBe('new-rt');
});

it('asking for another access ends the sign-in that is open', async () => {
  google(FULL, 'a@example.com');
  const first = manager.signIn(async () => {});
  const second = signIn({ full: true, email: 'a@example.com' });
  await expect(first).rejects.toThrow('Another Google sign-in was started.');
  expect((await second).asked).toBe(FULL);
});

it('own Google keys: used for the sign-in and its refresh, kept with their account, never shown', async () => {
  const id = '123-abc.apps.googleusercontent.com';
  expect(() => manager.setOwnKeys('nonsense', 's')).toThrow('not a Google client ID');
  expect(() => manager.setOwnKeys(id, '')).toThrow('client secret');
  const saved = manager.setOwnKeys(` ${id} `, 'own-secret');
  expect(saved.config.ownClientId).toBe(id);
  expect(JSON.stringify(saved)).not.toContain('own-secret');

  let opened = '';
  const s = await manager.signIn(async (url) => {
    opened = url;
    const state = new URL(url).searchParams.get('state')!;
    setTimeout(() => void callback(`code=own&state=${state}`), 10);
  });
  const page = new URL(opened).searchParams;
  expect([page.get('client_id'), page.get('scope')]).toEqual([id, 'https://www.googleapis.com/auth/drive']);
  expect(s.accounts?.map((a) => [a.email, a.ownKeys]).sort()).toEqual([['a@example.com', false], ['b@example.com', true]]);

  const keysOfRefresh = async () => {
    const m = manager as unknown as { state: { config: { expiresAt?: number } }; getAccessToken(): Promise<string> };
    m.state.config.expiresAt = 0;
    vi.mocked(fetch).mockClear();
    await m.getAccessToken();
    const body = vi.mocked(fetch).mock.calls.find(([u]) => String(u).includes('/token'))![1]!.body as URLSearchParams;
    return [body.get('client_id'), body.get('client_secret')];
  };
  expect(await keysOfRefresh()).toEqual([id, 'own-secret']);
  // forgetting the keys leaves the account that signed in with them working
  expect(manager.setOwnKeys('', '').config.ownClientId).toBeUndefined();
  expect(await keysOfRefresh()).toEqual([id, 'own-secret']);
  manager.switchAccount('a@example.com');
  expect(await keysOfRefresh()).toEqual(['client', 'secret']);
  manager.switchAccount('b@example.com');
  expect(await keysOfRefresh()).toEqual([id, 'own-secret']);
});

it('full access needs an accepted request, and then uses the keys that came with it', async () => {
  google(OWN, 'b@example.com');
  await signIn();
  google(FULL, 'b@example.com');
  await expect(signIn({ full: true, email: 'b@example.com' })).rejects.toThrow('Ask for Full Drive access first');
  await expect(signIn({ full: true })).rejects.toThrow('Ask for Full Drive access first');

  expect((await manager.requestAccess('Hi')).access?.state).toBe('waiting');
  expect(answers.asked).toEqual([{ email: 'b@example.com', note: 'Hi' }]);
  answers.next = { state: 'waiting' };
  await expect(signIn({ full: true, email: 'b@example.com' })).rejects.toThrow('Ask for Full Drive access first');
  answers.next = { state: 'declined' };
  expect((await manager.checkAccess()).access?.state).toBe('declined');

  answers.next = { state: 'accepted', clientId: 'full-project', clientSecret: 'full-secret' };
  const accepted = await manager.checkAccess();
  expect(accepted.access?.state).toBe('accepted');
  expect(JSON.stringify(accepted)).not.toMatch(/full-secret|device-token/);
  answers.next = null as never; // offline: the answer from before counts
  let opened = '';
  const on = await manager.signIn(async (url) => {
    opened = url;
    setTimeout(() => void callback(`code=c&state=${new URL(url).searchParams.get('state')}`), 5);
  }, 5000, { full: true, email: 'b@example.com' });
  expect(new URL(opened).searchParams.get('client_id')).toBe('full-project');
  expect([on.fullAccess, on.accounts?.find((a) => a.email === 'b@example.com')?.ownKeys]).toEqual([true, false]);

  answers.next = { state: 'unknown' }; // the developer deleted it
  expect((await manager.checkAccess()).access).toBeUndefined();
});
