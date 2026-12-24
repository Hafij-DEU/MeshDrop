// node --test: the worker against a real SQLite database, reached the way Cloudflare D1 is.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { DatabaseSync } from 'node:sqlite';
import test from 'node:test';
import worker, { closeMonths, count, stats } from './worker.mjs';

function d1() {
  const db = new DatabaseSync(':memory:');
  db.exec(readFileSync(new URL('./schema.sql', import.meta.url), 'utf8'));
  const prepare = (sql) => {
    let args = [];
    const st = {
      bind: (...a) => ((args = a), st),
      run: async () => {
        const q = db.prepare(sql);
        if (/^\s*SELECT/.test(sql)) return { results: q.all(...args), meta: { changes: 0 } };
        return { results: [], meta: { changes: Number(q.run(...args).changes) } };
      },
    };
    return st;
  };
  return { prepare, batch: async (all) => { const out = []; for (const s of all) out.push(await s.run()); return out; }, raw: db };
}
const code = (n) => n.toString(16).padStart(64, '0');
const device = (n, more = {}) => ({ app: 'reefora-drop', version: '0.16.0', os: 'linux', code: code(n), ...more });

test('one device counts once a day and once a month, however often it starts or is installed', async () => {
  const db = d1();
  for (let i = 0; i < 100; i++) await count(db, device(1), new Date('2026-12-24T10:00:00Z'));
  await count(db, device(2, { os: 'android' }), new Date('2026-12-24T11:00:00Z'));
  await count(db, device(1, { version: '0.17.0' }), new Date('2026-12-25T10:00:00Z'));
  const [a] = (await stats(db, ['reefora-drop'], new Date('2026-12-25T12:00:00Z'))).apps;
  assert.deepEqual([a.today, a.month], [1, 2]);
  assert.deepEqual(a.daily.map((d) => d.devices), [2, 1]);
  assert.deepEqual(a.versions.map((v) => v.version).sort(), ['0.16.0', '0.17.0']);
});

test('a finished month keeps its total and loses its codes', async () => {
  const db = d1();
  for (const n of [1, 2, 3]) await count(db, device(n), new Date('2026-12-30T10:00:00Z'));
  await count(db, device(9), new Date('2027-01-01T10:00:00Z'));
  const now = new Date('2027-01-02T03:17:00Z');
  const before = (await stats(db, ['reefora-drop'], now)).apps[0];
  await closeMonths(db, now);
  await closeMonths(db, now);
  const after = (await stats(db, ['reefora-drop'], now)).apps[0];
  assert.deepEqual(after.months.map((m) => ({ ...m })), [{ month: '2026-12', devices: 3 }]);
  assert.deepEqual([before.months[0].devices, after.month], [3, 1]);
  assert.equal(db.raw.prepare('SELECT COUNT(*) AS n FROM seen').get().n, 1);
});

test('the numbers need the password, and bad messages are refused', async () => {
  const env = { DB: d1(), APPS: 'reefora-drop, other', OWNER_KEY: 'right' };
  const ask = (path, init) => worker.fetch(new Request(`https://x.test${path}`, init), env);
  const post = async (b) => (await ask('/v1/count', { method: 'POST', body: typeof b === 'string' ? b : JSON.stringify(b) })).status;
  assert.equal(await post(device(1)), 204);
  for (const bad of [device(1, { app: 'x' }), device(1, { os: 'x' }), device(1, { code: 'x' }), device(1, { version: '<b>' }), 'x', 'null', JSON.stringify(device(1)) + ' '.repeat(600)]) assert.equal(await post(bad), 400);
  assert.equal((await ask('/v1/stats')).status, 401);
  assert.equal((await ask('/v1/stats', { headers: { authorization: 'Bearer wrong' } })).status, 401);
  assert.equal((await worker.fetch(new Request('https://x.test/v1/stats', { headers: { authorization: 'Bearer undefined' } }), { ...env, OWNER_KEY: undefined })).status, 401);
  const ok = await (await ask('/v1/stats', { headers: { authorization: 'Bearer right' } })).json();
  assert.deepEqual(ok.apps.map((a) => [a.app, a.month]), [['reefora-drop', 1], ['other', 0]]);
  assert.match(await (await ask('/')).text(), /App users/);
});

test('full Drive access: only an accepted device gets the keys', async () => {
  const env = { DB: d1(), APPS: 'reefora-drop', OWNER_KEY: 'right', DRIVE_CLIENT_ID: 'id', DRIVE_CLIENT_SECRET: 'secret' };
  const ask = async (path, key, body) => {
    const r = await worker.fetch(new Request(`https://x.test/v1/drive/${path}`, { method: body ? 'POST' : 'GET', headers: key ? { authorization: `Bearer ${key}` } : {}, body: body && JSON.stringify(body) }), env);
    return { status: r.status, ...(await r.json()) };
  };
  const one = await ask('request', '', { email: 'Ann@Example.org', note: ' Hi ' });
  const same = await ask('request', '', { email: 'ann@example.org' }); // somebody else who types her address
  assert.deepEqual([one.status, same.status, one.token.length], [201, 201, 64]);
  assert.deepEqual(await ask('status', one.token), { status: 200, state: 'waiting' });
  for (const bad of [{}, { email: 'x' }, { email: '<b>@x.org' }, { email: 'a@b.org', note: 'x'.repeat(301) }]) assert.equal((await ask('request', '', bad)).status, 400);
  assert.equal((await ask('requests', 'wrong')).status, 401);
  assert.equal((await ask('answer', 'wrong', { id: 'x', state: 'accepted' })).status, 401);
  const { requests } = await ask('requests', 'right');
  assert.equal(JSON.stringify(requests).includes(one.token), false);
  const mine = requests.find((r) => r.note === 'Hi');
  assert.equal(mine.email, 'ann@example.org');
  assert.equal((await ask('answer', 'right', { id: mine.id, state: 'accepted' })).status, 200);
  assert.deepEqual(await ask('status', one.token), { status: 200, state: 'accepted', clientId: 'id', clientSecret: 'secret' });
  assert.deepEqual(await ask('status', same.token), { status: 200, state: 'waiting' });
  await ask('answer', 'right', { id: mine.id, state: 'declined' });
  assert.deepEqual(await ask('status', one.token), { status: 200, state: 'declined' });
  await worker.scheduled(null, env);
  assert.equal((await ask('status', one.token)).state, 'declined', 'kept for 90 days');
  await ask('answer', 'right', { id: mine.id, state: 'forget' });
  assert.equal((await ask('status', one.token)).state, 'unknown');
  await ask('request', '', { email: 'ann@example.org' });
  await ask('request', '', { email: 'ann@example.org' });
  assert.equal((await ask('request', '', { email: 'ann@example.org' })).status, 429);
  assert.equal((await ask('status', 'x')).status, 400);
});

test('release checks: one answer for everybody, public repositories only, the token stays here', async () => {
  const github = await import('./github.mjs');
  const asked = [];
  let reply = (url) => (/\/releases/.test(url) ? { status: 200, body: [{ tag_name: 'v1', body: 'notes', author: { login: 'x' }, assets: [{ name: 'a.deb', browser_download_url: 'https://x/a.deb', uploader: {} }] }], etag: '"e1"' } : { status: 200, body: { private: /secret/.test(url) } });
  const real = globalThis.fetch;
  globalThis.fetch = async (url, o) => {
    asked.push([url, o.headers]);
    const r = reply(url, o.headers);
    if (!r) throw new Error('offline');
    return new Response(r.status === 304 ? null : JSON.stringify(r.body ?? {}), { status: r.status, headers: { ...(r.etag ? { etag: r.etag } : {}), ...(r.to ? { location: r.to } : {}) } });
  };
  try {
    const env = { DB: d1(), APPS: 'reefora-drop', REPO_OWNERS: 'Hafij-DEU, storytold', GITHUB_TOKEN: 'tok-secret' };
    const get = (path, headers = {}) => worker.fetch(new Request('http://x/v1/github/repos/' + path, { headers }), env);
    const first = await get('Hafij-DEU/harbor/releases?per_page=30');
    const text = await first.text();
    assert.deepEqual(JSON.parse(text), [{ tag_name: 'v1', body: 'notes', assets: [{ name: 'a.deb', browser_download_url: 'https://x/a.deb' }] }]);
    assert.equal(asked.length, 2); // is it public, then the releases
    assert.equal(asked[1][1].authorization, 'Bearer tok-secret');
    assert.ok(!(text + JSON.stringify([...first.headers])).includes('tok-secret'));
    for (let i = 0; i < 50; i++) assert.equal((await get('hafij-deu/Harbor/releases?per_page=30&x=' + i)).status, 200);
    assert.equal(asked.length, 2); // fifty people, no further request
    assert.equal((await get('Hafij-DEU/harbor/releases?per_page=30', { 'if-none-match': first.headers.get('etag') })).status, 304);

    // a renamed repository: the token goes to GitHub's API again, and nowhere else
    const plain = reply;
    reply = (u) => (u.includes('/repos/Hafij-DEU/old') ? { status: 301, to: u.replace('/repos/Hafij-DEU/old', '/repositories/7') } : u.includes('/repos/Hafij-DEU/evil') ? { status: 301, to: 'https://example.org/x' } : plain(u));
    assert.equal((await get('Hafij-DEU/old/releases/latest')).status, 200);
    assert.deepEqual(asked.at(-1).map((x) => x.authorization ?? x), ['https://api.github.com/repositories/7/releases/latest', 'Bearer tok-secret']);
    assert.equal((await get('Hafij-DEU/evil/releases/latest')).status, 503);
    assert.ok(!asked.some(([u]) => u.includes('example.org')));
    reply = plain;

    // private, somebody else's, or another kind of request
    assert.equal((await get('Hafij-DEU/secret-app/releases/latest')).status, 404);
    assert.ok(!asked.some(([u]) => /secret-app\/releases/.test(u)));
    const before = asked.length;
    for (const path of ['torvalds/linux/releases', 'Hafij-DEU/harbor', 'Hafij-DEU/harbor/actions/secrets', 'Hafij-DEU/../../user/releases', 'Hafij-DEU/%2e%2e/releases', 'Hafij-DEU/harbor/releases/latest/x']) assert.equal((await get(path)).status, 404, path);
    assert.equal(asked.length, before);

    // later: unchanged, limited, offline and down
    const what = github.allowed('Hafij-DEU/harbor/releases', new URLSearchParams('per_page=30'), ['Hafij-DEU']);
    reply = (_u, h) => (h['if-none-match'] === '"e1"' ? { status: 304 } : { status: 500 });
    const later = Date.now() + 11 * 60_000;
    assert.equal((await github.releases(what, env, later)).status, 200);
    assert.equal(asked.length, before + 1);
    reply = () => ({ status: 403 });
    assert.equal((await github.releases(what, env, later + 11 * 60_000)).status, 200); // the kept answer
    reply = () => null;
    assert.equal((await github.releases(what, env, later + 22 * 60_000)).status, 200);
    assert.equal((await get('storytold/new/releases')).status, 503); // Hub then asks GitHub itself
  } finally {
    globalThis.fetch = real;
  }
});
