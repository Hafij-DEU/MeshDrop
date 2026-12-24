// Release checks for Reefora Hub. GitHub allows 60 an hour per network without a sign-in; with a token
// 5,000. The token stays here as a secret, and one answer serves everybody for a few minutes, so many
// people cost few requests. Only releases of public repositories of the owners in REPO_OWNERS are given.
// The files themselves are downloaded from GitHub directly, which has no such limit.
const API = 'https://api.github.com';
const FRESH = 10 * 60_000; // an answer is used this long without asking again
const PUBLIC_FOR = 24 * 3600_000; // whether a repository is public is looked up again after this
const MOST = 1_800_000; // bytes; a D1 row holds 2 MB
const RELEASE = ['id', 'tag_name', 'name', 'html_url', 'body', 'draft', 'prerelease', 'created_at', 'published_at'];
const ASSET = ['name', 'url', 'browser_download_url', 'size', 'digest', 'download_count', 'content_type', 'updated_at'];

const pick = (o, keys) => Object.fromEntries(keys.filter((k) => o[k] !== undefined).map((k) => [k, o[k]]));
const slim = (r) => ({ ...pick(r, RELEASE), assets: (r.assets ?? []).map((a) => pick(a, ASSET)) });
const digest = async (s) => [...new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(s)))].slice(0, 16).map((b) => b.toString(16).padStart(2, '0')).join('');

/** The one spelling of an allowed request, e.g. "owner/repo/releases?per_page=30"; null when it is not allowed. */
export function allowed(path, query, owners) {
  const m = /^([\w-]{1,39})\/([\w.-]{1,100})\/releases(\/latest)?$/.exec(path);
  if (!m || m[2] === '.' || m[2] === '..') return null;
  const owner = owners.find((o) => o.toLowerCase() === m[1].toLowerCase());
  if (!owner) return null;
  const repo = `${owner}/${m[2].toLowerCase()}`;
  if (m[3]) return { repo, path: `${repo}/releases/latest` };
  const number = (name, most, otherwise) => Math.min(most, Math.max(1, Number.parseInt(query.get(name) ?? '', 10) || otherwise));
  const page = number('page', 20, 1);
  return { repo, path: `${repo}/releases?per_page=${number('per_page', 100, 30)}${page > 1 ? `&page=${page}` : ''}` };
}

const load = async (db, path) => (await db.prepare('SELECT status, etag, body, at FROM github WHERE path = ?1').bind(path).run()).results[0];
const save = (db, path, status, etag, body, at) => db.prepare('INSERT OR REPLACE INTO github (path, status, etag, body, at) VALUES (?1, ?2, ?3, ?4, ?5)').bind(path, status, etag, body, at).run();

async function ask(path, env, etag) {
  const headers = { accept: 'application/vnd.github+json', 'user-agent': 'app-hub', 'x-github-api-version': '2022-11-28' };
  if (env.GITHUB_TOKEN) headers.authorization = `Bearer ${env.GITHUB_TOKEN}`;
  if (etag) headers['if-none-match'] = etag;
  // A renamed repository answers with its new address. Cloudflare drops the token when it follows one by
  // itself, so that happens here, and only to GitHub's API.
  let url = `${API}/repos/${path}`;
  for (let i = 0; ; i++) {
    const r = await fetch(url, { headers, redirect: 'manual', signal: AbortSignal.timeout(15_000) });
    const to = [301, 302, 307, 308].includes(r.status) ? new URL(r.headers.get('location') ?? '', url) : null;
    if (!to || i === 3 || to.origin !== API) return r;
    url = to.href;
  }
}

/** A token can see its owner's private repositories; nothing of those may leave. */
async function isPublic(repo, env, now) {
  const key = `public:${repo}`;
  const known = await load(env.DB, key);
  if (known && now - known.at < (known.status === 200 ? PUBLIC_FOR : FRESH)) return known.status === 200;
  const r = await ask(repo, env).catch(() => ({ status: 0 }));
  if (r.status !== 200 && r.status !== 404) return null; // GitHub does not say
  const yes = r.status === 200 && (await r.json()).private === false;
  await save(env.DB, key, yes ? 200 : 404, '', '', now);
  return yes;
}

/** {status, body}: 200 with the releases, 404, or 503 when GitHub gives no answer and none is kept. */
export async function releases({ repo, path }, env, now = Date.now()) {
  const open = await isPublic(repo, env, now);
  if (!open) return { status: open === null ? 503 : 404 };
  const kept = await load(env.DB, path);
  if (kept && now - kept.at < FRESH) return kept;
  const r = await ask(path, env, kept?.status === 200 ? kept.etag : '').catch(() => null);
  if (r?.status === 304) {
    await env.DB.prepare('UPDATE github SET at = ?2 WHERE path = ?1').bind(path, now).run();
    return kept;
  }
  if (r?.status === 404) {
    await save(env.DB, path, 404, '', '', now);
    return { status: 404 };
  }
  if (r?.status === 200) {
    const data = await r.json().catch(() => null);
    if (data && typeof data === 'object') {
      const body = JSON.stringify(Array.isArray(data) ? data.map(slim) : slim(data));
      if (new TextEncoder().encode(body).length < MOST) await save(env.DB, path, 200, r.headers.get('etag') ?? '', body, now);
      return { status: 200, body };
    }
  }
  return kept?.status === 200 ? kept : { status: 503 }; // limited or down: the last answer is better than none
}

export async function answer(request, path, query, env) {
  const what = allowed(path, query, (env.REPO_OWNERS ?? '').split(',').map((s) => s.trim()).filter(Boolean));
  if (!what) return Response.json({ error: 'not found' }, { status: 404 });
  const { status, body } = await releases(what, env).catch(() => ({ status: 503 }));
  if (status !== 200) return Response.json({ error: status === 404 ? 'not found' : 'try GitHub' }, { status, headers: { 'cache-control': 'no-store' } });
  const etag = `W/"${await digest(body)}"`;
  const headers = { etag, 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-cache' };
  return request.headers.get('if-none-match') === etag ? new Response(null, { status: 304, headers }) : new Response(body, { headers });
}

export const forgetOld = (db, now) => db.prepare('DELETE FROM github WHERE at < ?1').bind(now.getTime() - 30 * PUBLIC_FOR).run();
