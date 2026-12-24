// Counts how many devices use each app, without knowing whose they are.
// A device sends {app, version, os, code} once a day. The code is a hash of the app, the month and the
// device's own machine number: the same all month (also after a reinstall), another one next month.
// No address, name or permanent number is stored with it. Requests for Full Drive access: access.mjs.
import * as access from './access.mjs';
import * as github from './github.mjs';
import { PAGE } from './page.mjs';

const SYSTEMS = ['linux', 'windows', 'macos', 'android', 'browser', 'other'];
const reply = (status, body) => Response.json(body, { status, headers: { 'cache-control': 'no-store' } });

export function valid(b, apps) {
  return Boolean(
    b && typeof b === 'object' && apps.includes(b.app) && SYSTEMS.includes(b.os) &&
    typeof b.version === 'string' && /^[\w.+-]{1,32}$/.test(b.version) && typeof b.code === 'string' && /^[0-9a-f]{64}$/.test(b.code),
  );
}

export async function count(db, b, now) {
  const day = now.toISOString().slice(0, 10);
  const r = await db
    .prepare(
      `INSERT INTO seen (month, app, code, day, os, version) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
       ON CONFLICT (month, app, code) DO UPDATE SET day = excluded.day, os = excluded.os, version = excluded.version WHERE seen.day <> excluded.day`,
    )
    .bind(day.slice(0, 7), b.app, b.code, day, b.os, b.version)
    .run();
  if (!r.meta.changes) return; // counted today already
  await db
    .prepare('INSERT INTO daily (day, app, devices) VALUES (?1, ?2, 1) ON CONFLICT (day, app) DO UPDATE SET devices = devices + 1')
    .bind(day, b.app)
    .run();
}

/** Finished months become totals, and their device codes are deleted. */
export async function closeMonths(db, now) {
  const month = now.toISOString().slice(0, 7);
  await db.batch([
    db.prepare('INSERT OR REPLACE INTO monthly SELECT month, app, os, COUNT(*) FROM seen WHERE month < ?1 GROUP BY month, app, os').bind(month),
    db.prepare('DELETE FROM seen WHERE month < ?1').bind(month),
  ]);
}

export async function stats(db, apps, now) {
  const today = now.toISOString().slice(0, 10);
  const month = today.slice(0, 7);
  const from = new Date(now.getTime() - 29 * 86_400_000).toISOString().slice(0, 10);
  const [daily, systems, versions, months] = await db.batch([
    db.prepare('SELECT app, day, devices FROM daily WHERE day >= ?1 ORDER BY day').bind(from),
    db.prepare('SELECT app, os, COUNT(*) AS devices FROM seen WHERE month = ?1 GROUP BY app, os ORDER BY devices DESC').bind(month),
    db.prepare('SELECT app, version, COUNT(*) AS devices FROM seen WHERE month = ?1 GROUP BY app, version ORDER BY devices DESC').bind(month),
    db.prepare(
      `SELECT app, month, SUM(devices) AS devices FROM (SELECT app, month, devices FROM monthly UNION ALL SELECT app, month, COUNT(*) FROM seen WHERE month < ?1 GROUP BY app, month)
       GROUP BY app, month ORDER BY month DESC`,
    ).bind(month),
  ]);
  const of = (r, app) => r.results.filter((x) => x.app === app).map(({ app: _, ...rest }) => rest);
  return {
    today,
    apps: apps.map((app) => {
      const s = of(systems, app);
      const d = of(daily, app);
      return { app, today: d.find((x) => x.day === today)?.devices ?? 0, month: s.reduce((n, x) => n + x.devices, 0), systems: s, versions: of(versions, app), daily: d, months: of(months, app).slice(0, 12) };
    }),
  };
}

async function isOwner(request, key) {
  if (!key) return false;
  const hash = async (s) => new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(s)));
  const [a, b] = await Promise.all([hash(request.headers.get('authorization') ?? ''), hash(`Bearer ${key}`)]);
  return a.reduce((diff, x, i) => diff | (x ^ b[i]), 0) === 0;
}

async function json(request, most) {
  const text = await request.text();
  if (text.length > most) return null;
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

/** The paths under /v1/drive/. */
async function drive(path, request, env) {
  if (path === 'request' && request.method === 'POST') {
    // the address only slows a flood down; it is not stored
    if (env.LIMIT && !(await env.LIMIT.limit({ key: request.headers.get('cf-connecting-ip') ?? '' })).success) return reply(429, { error: 'too many requests' });
    const body = await json(request, 2000);
    if (!access.validRequest(body)) return reply(400, { error: 'bad request' });
    const token = await access.request(env.DB, body, new Date());
    return token ? reply(201, { token }) : reply(429, { error: 'too many requests' });
  }
  if (path === 'status' && request.method === 'GET') {
    const token = /^Bearer ([0-9a-f]{64})$/.exec(request.headers.get('authorization') ?? '')?.[1];
    return token ? reply(200, await access.status(env.DB, token, env)) : reply(400, { error: 'bad request' });
  }
  if (path !== 'requests' && path !== 'answer') return reply(404, { error: 'not found' });
  if (!(await isOwner(request, env.OWNER_KEY))) return reply(401, { error: 'wrong password' });
  if (path === 'requests' && request.method === 'GET') return reply(200, { requests: await access.list(env.DB), ownProject: Boolean(env.DRIVE_CLIENT_ID && env.DRIVE_CLIENT_SECRET) });
  if (path === 'answer' && request.method === 'POST') {
    const b = await json(request, 500);
    if (!b || typeof b.id !== 'string' || ![...access.STATES, 'forget'].includes(b.state)) return reply(400, { error: 'bad request' });
    return (await access.answer(env.DB, b.id, b.state, new Date())) ? reply(200, { ok: true }) : reply(404, { error: 'not found' });
  }
  return reply(404, { error: 'not found' });
}

export default {
  async fetch(request, env) {
    const { pathname, searchParams } = new URL(request.url);
    const apps = env.APPS.split(',').map((s) => s.trim()).filter(Boolean);
    if (pathname === '/v1/count' && request.method === 'POST') {
      const body = await json(request, 500);
      if (!valid(body, apps)) return reply(400, { error: 'bad request' });
      await count(env.DB, body, new Date());
      return new Response(null, { status: 204, headers: { 'access-control-allow-origin': '*' } }); // Reefora Scan asks from its page
    }
    if (pathname.startsWith('/v1/github/repos/') && request.method === 'GET') return github.answer(request, pathname.slice('/v1/github/repos/'.length), searchParams, env);
    if (pathname.startsWith('/v1/drive/')) return drive(pathname.slice('/v1/drive/'.length), request, env);
    if (pathname === '/v1/stats' && request.method === 'GET') {
      if (!(await isOwner(request, env.OWNER_KEY))) return reply(401, { error: 'wrong password' });
      return reply(200, await stats(env.DB, apps, new Date()));
    }
    if (pathname === '/' && request.method === 'GET') {
      return new Response(PAGE, {
        headers: {
          'content-type': 'text/html; charset=utf-8', 'x-robots-tag': 'noindex', 'referrer-policy': 'no-referrer',
          'content-security-policy': "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'",
        },
      });
    }
    return reply(404, { error: 'not found' });
  },
  async scheduled(_event, env) {
    await closeMonths(env.DB, new Date());
    await access.forgetOld(env.DB, new Date());
    await github.forgetOld(env.DB, new Date());
  },
};
