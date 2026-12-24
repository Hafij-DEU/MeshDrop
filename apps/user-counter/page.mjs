// The owner's page: asks for the password, then shows the numbers.
export const PAGE = `<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>App users</title>
<style>
:root { color-scheme: light dark; --bg: light-dark(#f6f7f9, #14161a); --card: light-dark(#fff, #1d2026); --line: light-dark(#dfe3e8, #323741); --text: light-dark(#1b1f24, #e9ecf0); --soft: light-dark(#5b6470, #a2abb8); --bar: light-dark(#d9573f, #f0806a); }
* { box-sizing: border-box; }
body { margin: 0; background: var(--bg); color: var(--text); font: 15px/1.5 system-ui, sans-serif; }
main { max-width: 860px; margin: 0 auto; padding: 32px 16px 64px; }
h1 { font-size: 24px; margin: 0 0 4px; } h2 { font-size: 18px; margin: 0; } h3 { font-size: 13px; margin: 0 0 6px; color: var(--soft); font-weight: 600; }
p { margin: 0; color: var(--soft); }
section { background: var(--card); border: 1px solid var(--line); border-radius: 12px; padding: 20px; margin-top: 20px; }
.big { display: flex; flex-wrap: wrap; gap: 32px; margin: 14px 0 18px; } .big b { display: block; font-size: 32px; line-height: 1.2; font-variant-numeric: tabular-nums; }
.days { display: flex; align-items: end; gap: 3px; height: 90px; border-bottom: 1px solid var(--line); } .days i { flex: 1; background: var(--bar); border-radius: 3px 3px 0 0; min-height: 0; }
.cols { display: grid; grid-template-columns: repeat(auto-fit, minmax(190px, 1fr)); gap: 20px; margin-top: 18px; }
table { width: 100%; border-collapse: collapse; } td { padding: 3px 0; border-top: 1px solid var(--line); } td:last-child { text-align: right; font-variant-numeric: tabular-nums; }
form { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 20px; } input, button { font: inherit; padding: 8px 12px; border-radius: 8px; border: 1px solid var(--line); background: var(--card); color: inherit; } button { cursor: pointer; }
.ask { display: flex; flex-wrap: wrap; gap: 8px 16px; align-items: center; padding: 12px 0; border-top: 1px solid var(--line); } .ask > div { flex: 1 1 260px; min-width: 0; overflow-wrap: anywhere; } .ask span { display: block; color: var(--soft); font-size: 13px; }
#asks p { margin-bottom: 10px; } #asks h3 { margin: 18px 0 8px; }
button.yes { background: #1f7a4d; border-color: #1f7a4d; color: #fff; }
[hidden] { display: none !important; }
</style>
<main>
<h1>App users</h1>
<p id="note">Devices that used each app. One device counts once, however often it is installed.</p>
<form id="login"><input id="key" type="password" aria-label="Password" placeholder="Password" autocomplete="current-password" required><button>Show</button></form>
<div id="asks"></div>
<div id="out"></div>
</main>
<script>
const $ = (id) => document.getElementById(id);
const el = (tag, text, ...kids) => { const e = document.createElement(tag); if (text != null) e.textContent = text; e.append(...kids); return e; };
const table = (title, rows, name) => { const t = el('table'); for (const r of rows.slice(0, 12)) t.append(el('tr', null, el('td', r[name]), el('td', r.devices.toLocaleString()))); return el('div', null, el('h3', title), rows.length ? t : el('p', 'Nothing yet')); };
const answer = async (key, id, state) => {
  const r = await fetch('/v1/drive/answer', { method: 'POST', headers: { authorization: 'Bearer ' + key }, body: JSON.stringify({ id, state }) }).catch(() => null);
  if (!r || !r.ok) alert('That did not work. Try again.');
  await asks(key);
};
async function asks(key) {
  const r = await fetch('/v1/drive/requests', { headers: { authorization: 'Bearer ' + key } }).catch(() => null);
  if (!r || !r.ok) { $('asks').replaceChildren(el('section', null, el('h2', 'Full Drive access requests (Reefora Drop)'), el('p', 'The requests could not be loaded. Reload the page.'))); return; }
  const { requests, ownProject } = await r.json(); const of = (s) => requests.filter((q) => q.state === s); const waiting = of('waiting'), yes = of('accepted'), no = of('declined');
  document.title = (waiting.length ? '(' + waiting.length + ') ' : '') + 'App users';
  const button = (text, q, state, cls) => { const b = el('button', text); b.type = 'button'; if (cls) b.className = cls; b.setAttribute('aria-label', text + ' ' + q.email); b.onclick = () => { b.disabled = true; void answer(key, q.id, state); }; return b; };
  const row = (q, ...buttons) => { const d = el('div', null, el('div', null, el('b', q.email), el('span', q.asked.slice(0, 10) + (q.note ? ' · ' + q.note : ''))), ...buttons); d.className = 'ask'; return d; };
  const part = (title, rows) => (rows.length ? [el('h3', title), ...rows] : []);
  $('asks').replaceChildren(el('section', null, el('h2', 'Full Drive access requests (Reefora Drop)'),
    el('p', yes.length + ' accepted. Google lets in 100 people for the whole life of a project.' + (ownProject ? '' : ' Accepted people use the project that is built into the app.')),
    ...(waiting.length ? waiting.map((q) => row(q, button('Accept', q, 'accepted', 'yes'), button('Decline', q, 'declined'))) : [el('p', 'Nobody is waiting.')]),
    ...part('Accepted', [...(yes.length ? [el('p', 'Take back stops new sign-ins. People who are signed in stay signed in.')] : []), ...yes.map((q) => row(q, button('Take back', q, 'declined')))]), ...part('Declined', no.map((q) => row(q, button('Accept', q, 'accepted'), button('Delete', q, 'forget'))))));
}
async function show(key) {
  const r = await fetch('/v1/stats', { headers: { authorization: 'Bearer ' + key } }).catch(() => null);
  if (!r || !r.ok) { $('login').hidden = false; $('note').textContent = r && r.status === 401 ? 'Wrong password.' : 'The counter does not answer. Try again.'; return; }
  sessionStorage.setItem('key', key); $('login').hidden = true; void asks(key);
  const s = await r.json(); $('note').textContent = 'Devices that used each app. One device counts once, however often it is installed. ' + s.today + ' (UTC)';
  const quiet = s.apps.filter((a) => !a.month && !a.months.length).map((a) => a.app.replace(/-/g, ' '));
  $('out').replaceChildren(...s.apps.filter((a) => a.month || a.months.length).sort((a, b) => b.month - a.month).map((a) => {
    const most = Math.max(1, ...a.daily.map((d) => d.devices)); const days = el('div'); days.className = 'days';
    for (let i = 29; i >= 0; i--) { const day = new Date(Date.parse(s.today) - i * 864e5).toISOString().slice(0, 10); const n = a.daily.find((d) => d.day === day)?.devices ?? 0; const b = el('i'); b.style.height = (n / most) * 100 + '%'; b.title = day + ': ' + n; days.append(b); }
    const big = el('div', null, el('div', null, el('b', a.month.toLocaleString()), el('span', 'this month')), el('div', null, el('b', a.today.toLocaleString()), el('span', 'today'))); big.className = 'big';
    const cols = el('div', null, table('System, this month', a.systems, 'os'), table('Version, this month', a.versions, 'version'), table('Earlier months', a.months, 'month')); cols.className = 'cols';
    return el('section', null, el('h2', a.app.replace(/-/g, ' ').replace(/\\b[a-z]/g, (c) => c.toUpperCase()).replace('Pdf', 'PDF')), big, el('h3', 'Devices per day, last 30 days'), days, cols);
  }), ...(quiet.length ? [el('section', null, el('h2', 'No device counted yet'), el('p', quiet.join(', ')))] : []));
}
$('login').addEventListener('submit', (e) => { e.preventDefault(); void show($('key').value); });
if (sessionStorage.getItem('key')) void show(sessionStorage.getItem('key'));
</script>
</html>`;
