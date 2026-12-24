// Full Drive access in Reefora Drop: a person asks in the app, the owner accepts or declines on the page.
// Google lets only 100 people into a project it has not verified, so the project's keys go to accepted
// devices only. Signing in and every file stay between the device and Google; no Google token comes here.
export const STATES = ['accepted', 'declined'];
const MOST_WAITING = 300; // a flood of made-up requests stops here
const MOST_PER_EMAIL = 3;
const KEEP_DECLINED = 90; // days

const hex = (b) => [...new Uint8Array(b)].map((x) => x.toString(16).padStart(2, '0')).join('');
export const idOf = async (token) => hex(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(token)));

export function validRequest(b) {
  return Boolean(
    b && typeof b === 'object' && typeof b.email === 'string' && b.email.length <= 254 && /^[^\s@<>"]+@[^\s@<>"]+\.[^\s@<>"]+$/.test(b.email) &&
    (b.note === undefined || (typeof b.note === 'string' && b.note.length <= 300)),
  );
}

/** A new request: the secret its device asks for the answer with, or null when too many wait. */
export async function request(db, b, now) {
  const email = b.email.toLowerCase();
  const [all, mine] = await db.batch([
    db.prepare("SELECT COUNT(*) AS n FROM access WHERE state = 'waiting'"),
    db.prepare("SELECT COUNT(*) AS n FROM access WHERE state = 'waiting' AND email = ?1").bind(email),
  ]);
  if (all.results[0].n >= MOST_WAITING || mine.results[0].n >= MOST_PER_EMAIL) return null;
  const token = hex(crypto.getRandomValues(new Uint8Array(32)));
  await db.prepare('INSERT INTO access (id, email, note, asked) VALUES (?1, ?2, ?3, ?4)').bind(await idOf(token), email, (b.note ?? '').trim(), now.toISOString()).run();
  return token;
}

/** What the device with this secret may know. `keys` only after the owner accepted. */
export async function status(db, token, env) {
  const { results } = await db.prepare('SELECT state FROM access WHERE id = ?1').bind(await idOf(token)).run();
  const state = results[0]?.state ?? 'unknown';
  const keys = state === 'accepted' && env.DRIVE_CLIENT_ID && env.DRIVE_CLIENT_SECRET ? { clientId: env.DRIVE_CLIENT_ID, clientSecret: env.DRIVE_CLIENT_SECRET } : {};
  return { state, ...keys };
}

export async function list(db) {
  const { results } = await db.prepare("SELECT id, email, note, asked, state, answered FROM access ORDER BY state = 'waiting' DESC, asked DESC LIMIT 500").run();
  return results;
}

/** `state`: accepted, declined, or forget to delete the request. False when there is no such request. */
export async function answer(db, id, state, now) {
  const q = state === 'forget'
    ? db.prepare('DELETE FROM access WHERE id = ?1').bind(id)
    : db.prepare('UPDATE access SET state = ?2, answered = ?3 WHERE id = ?1').bind(id, state, now.toISOString());
  return (await q.run()).meta.changes > 0;
}

export async function forgetOld(db, now) {
  await db.prepare("DELETE FROM access WHERE state = 'declined' AND answered < ?1").bind(new Date(now.getTime() - KEEP_DECLINED * 86_400_000).toISOString()).run();
}
