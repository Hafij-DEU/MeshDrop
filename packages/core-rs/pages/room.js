(() => {
  const token = document.body.dataset.token;
  const api = '/r/api/' + token + '/posts';
  const $ = (id) => document.getElementById(id);
  const by = $('by');
  try { by.value = localStorage.getItem('meshdrop-room-name') || ''; } catch (e) {}
  by.addEventListener('change', () => { try { localStorage.setItem('meshdrop-room-name', by.value); } catch (e) {} });
  const size = (n) => n < 1024 ? n + ' B' : n < 1048576 ? (n / 1024).toFixed(0) + ' KB' : (n / 1048576).toFixed(1) + ' MB';
  let shown = '';
  async function load() {
    let r;
    try { r = await fetch(api); } catch (e) { return; }
    if (r.status === 410 || r.status === 404) { $('left').textContent = 'This room has ended.'; $('files').disabled = true; return; }
    const j = await r.json();
    $('title').textContent = j.title;
    const min = Math.max(0, Math.round((j.expiresAt - Date.now()) / 60000));
    $('left').textContent = 'Open for ' + (min >= 60 ? Math.floor(min / 60) + ' h ' + (min % 60) + ' min' : min + ' min') + ' more · everyone here sees what is posted';
    const sig = j.posts.map((p) => p.id).join(',');
    if (sig === shown) return;
    shown = sig;
    const ul = $('posts');
    ul.textContent = '';
    $('empty').hidden = j.posts.length > 0;
    for (const p of j.posts) {
      const li = document.createElement('li');
      if (p.image) {
        const img = document.createElement('img');
        img.src = api + '/' + p.id + '?inline=1';
        img.alt = p.name;
        img.loading = 'lazy';
        li.appendChild(img);
      }
      const row = document.createElement('div');
      row.className = 'row';
      const name = document.createElement('span');
      name.textContent = p.name + ' · ' + size(p.size) + ' · ' + p.by;
      const a = document.createElement('a');
      a.href = api + '/' + p.id;
      a.textContent = 'Download';
      a.setAttribute('download', p.name);
      row.appendChild(name);
      row.appendChild(a);
      li.appendChild(row);
      ul.appendChild(li);
    }
  }
  $('files').addEventListener('change', async (e) => {
    const files = Array.from(e.target.files || []);
    for (const [i, f] of files.entries()) {
      $('status').textContent = 'Posting ' + (i + 1) + ' of ' + files.length + '…';
      const q = new URLSearchParams({ name: f.name, by: by.value || 'Someone' });
      const r = await fetch(api + '?' + q, { method: 'POST', headers: { 'x-room': '1' }, body: f }).catch(() => null);
      if (!r || r.status !== 201) { $('status').textContent = r && r.status === 413 ? f.name + ' is too large (200 MB at most).' : 'Could not post ' + f.name + '.'; return; }
    }
    $('status').textContent = files.length ? 'Posted.' : '';
    e.target.value = '';
    load();
  });
  load();
  setInterval(load, 3000);
})();