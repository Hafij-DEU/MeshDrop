// The LAN guest page (M5a): one static HTML page, a script and a stylesheet, served by guest/server.ts.
// Plain JavaScript for any phone browser; no framework, no inline script or style (the CSP forbids
// them), and DOM text is only ever set with textContent. Kept as strings here so the desktop bundle
// needs no asset files. The script avoids template literals so it can live inside this one.

const html = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="guest-token" content="{{TOKEN}}">
<title>Reefora Drop</title>
<link rel="stylesheet" href="/g/app.css">
</head>
<body>
<main>
  <header>
    <h1>Reefora Drop</h1>
    <p class="muted">Sharing with <strong id="owner">…</strong> · <span id="left"></span></p>
  </header>
  <section id="appbox" class="appbox" hidden>
    <h2>Have the Reefora Drop app?</h2>
    <p>Open this in the app to pair this phone with <strong id="appowner">this PC</strong> for good: files, clipboard, calls and messages, any time.</p>
    <a id="appopen" class="btn primary" href="#">Open in the Reefora Drop app</a>
    <a id="appget" class="btn" href="https://github.com/Hafij-DEU/MeshDrop/releases/latest" rel="noopener">Get the app</a>
    <p class="muted small">Or keep using this page below: no app needed.</p>
  </section>
  <p id="status" role="status"></p>
  <section>
    <h2>Send</h2>
    <label class="pick">Choose files<input id="files" type="file" multiple></label>
    <ul id="chosen" class="list"></ul>
    <textarea id="text" rows="3" maxlength="60000" placeholder="Or type a message"></textarea>
    <button id="send" class="primary" type="button">Send</button>
    <progress id="progress" max="1" value="0" hidden></progress>
  </section>
  <section>
    <h2>Files for you</h2>
    <ul id="shared" class="list"></ul>
    <p id="none" class="muted">Nothing shared yet.</p>
  </section>
</main>
<script src="/g/app.js"></script>
</body>
</html>
`;

const js = `(function () {
  'use strict';
  var token = document.querySelector('meta[name="guest-token"]').getAttribute('content');
  var SLICE = 4 * 1024 * 1024;
  var THUMB_MAX = 48 * 1024;
  var expiresAt = 0;
  var over = false;

  function el(id) { return document.getElementById(id); }
  function sleep(ms) { return new Promise(function (r) { setTimeout(r, ms); }); }
  function size(n) {
    var u = ['B', 'KB', 'MB', 'GB', 'TB'];
    var i = 0;
    while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
    return (i === 0 ? n : n.toFixed(1)) + ' ' + u[i];
  }
  function status(text, kind) {
    var s = el('status');
    s.textContent = text;
    s.className = kind || '';
  }
  function api(path, opts) {
    opts = opts || {};
    var h = opts.headers || {};
    h['x-guest-token'] = token;
    opts.headers = h;
    opts.credentials = 'same-origin';
    return fetch('/g/api/' + path, opts);
  }
  function end(code) {
    over = true;
    el('send').disabled = true;
    status(code === 'used' ? 'This link was opened in another browser. Ask for a new QR code.' : 'This link has expired. Ask for a new QR code.', 'error');
  }
  function checked(r) {
    if (r.status === 410 || r.status === 404) {
      return r.json().catch(function () { return {}; }).then(function (j) { end(j.error); throw new Error('gone'); });
    }
    return r;
  }

  function tick() {
    if (over) return;
    var left = Math.max(0, expiresAt - Date.now());
    el('left').textContent = left > 0 ? Math.ceil(left / 60000) + ' min left' : 'expired';
    if (left === 0) end('expired');
  }

  function loadSession() {
    return api('session').then(checked).then(function (r) { return r.json(); }).then(function (s) {
      el('owner').textContent = s.owner;
      expiresAt = s.expiresAt;
      tick();
    });
  }

  function loadShared() {
    return api('shared').then(checked).then(function (r) { return r.json(); }).then(function (list) {
      var ul = el('shared');
      ul.replaceChildren();
      el('none').hidden = list.length > 0;
      list.forEach(function (f) {
        var li = document.createElement('li');
        var a = document.createElement('a');
        a.href = '/g/api/shared/' + encodeURIComponent(f.id) + '?t=' + encodeURIComponent(token);
        a.setAttribute('download', f.name);
        a.textContent = f.name;
        var s = document.createElement('span');
        s.className = 'muted';
        s.textContent = ' ' + size(f.size);
        li.appendChild(a);
        li.appendChild(s);
        ul.appendChild(li);
      });
    });
  }

  function thumb(file) {
    if (!/^image\\/(png|jpeg|webp|gif)$/.test(file.type)) return Promise.resolve(null);
    return new Promise(function (resolve) {
      var url = URL.createObjectURL(file);
      var img = new Image();
      img.onload = function () {
        var k = Math.min(1, 96 / Math.max(img.width, img.height));
        var c = document.createElement('canvas');
        c.width = Math.max(1, Math.round(img.width * k));
        c.height = Math.max(1, Math.round(img.height * k));
        c.getContext('2d').drawImage(img, 0, 0, c.width, c.height);
        URL.revokeObjectURL(url);
        var d = c.toDataURL('image/jpeg', 0.7);
        resolve(d.length <= THUMB_MAX ? d : null);
      };
      img.onerror = function () { URL.revokeObjectURL(url); resolve(null); };
      img.src = url;
    });
  }

  function showChosen() {
    var ul = el('chosen');
    ul.replaceChildren();
    Array.prototype.forEach.call(el('files').files, function (f) {
      var li = document.createElement('li');
      li.textContent = f.name + ' · ' + size(f.size);
      ul.appendChild(li);
    });
  }

  function waitAnswer(id) {
    return api('offers/' + id).then(checked).then(function (r) { return r.json(); }).then(function (s) {
      if (s.status === 'pending') return sleep(1000).then(function () { return waitAnswer(id); });
      return s;
    });
  }

  function putSlice(id, i, offset, blob) {
    return api('offers/' + id + '/' + i + '?offset=' + offset, { method: 'PUT', body: blob }).then(checked).then(function (r) {
      return r.json().then(function (j) {
        if (r.ok) return j.received;
        if (r.status === 409 && typeof j.received === 'number') return j.received; // resume at the server's offset
        throw new Error(j.error || ('HTTP ' + r.status));
      });
    });
  }

  // After a network error: ask again with growing pauses until the device answers (or the link ends).
  function resync(id, i, wait) {
    return sleep(wait).then(function () {
      return api('offers/' + id).then(checked).then(function (r) { return r.json(); }).then(function (s) {
        return s.files[i].received;
      });
    }).catch(function (e) {
      if (over || !(e instanceof TypeError)) throw e;
      return resync(id, i, Math.min(wait * 2, 15000));
    });
  }

  // Sent means saved: wait until the device reports the whole offer as done (or failed).
  function waitSaved(id) {
    return api('offers/' + id).then(checked).then(function (r) { return r.json(); }).then(function (s) {
      if (s.status === 'done') return;
      if (s.status === 'failed') throw new Error("the owner's device could not save the files");
      if (s.status === 'rejected') throw new Error('declined by the owner');
      return sleep(500).then(function () { return waitSaved(id); });
    }, function (e) {
      if (over || !(e instanceof TypeError)) throw e;
      return sleep(2000).then(function () { return waitSaved(id); });
    });
  }

  function upload(id, files, state, done, total) {
    var p = el('progress');
    var i = 0;
    function nextFile() {
      if (i >= files.length) return Promise.resolve();
      var f = files[i];
      var received = state.files[i].received;
      function step() {
        p.value = total ? (done + received) / total : 1;
        if (received >= f.size) { done += f.size; i++; return nextFile(); }
        return putSlice(id, i, received, f.slice(received, received + SLICE)).then(function (n) {
          received = n;
          return step();
        }, function (e) {
          if (over || !(e instanceof TypeError)) throw e; // only network errors are retried
          status('Connection lost, retrying…', 'muted');
          return resync(id, i, 1000).then(function (n) {
            received = n;
            status('Sending…', '');
            return step();
          });
        });
      }
      return step();
    }
    return nextFile();
  }

  function send() {
    var files = Array.prototype.slice.call(el('files').files);
    var text = el('text').value;
    if (files.length === 0 && text.trim() === '') { status('Choose files or type a message first.', 'error'); return; }
    el('send').disabled = true;
    status('Preparing…', '');
    Promise.all(files.map(thumb)).then(function (thumbs) {
      var offer = { files: files.map(function (f, k) {
        var o = { name: f.name, size: f.size };
        if (f.type) o.type = f.type;
        if (thumbs[k]) o.thumb = thumbs[k];
        return o;
      }) };
      if (text.trim() !== '') offer.text = text;
      return api('offers', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(offer) }).then(checked);
    }).then(function (r) {
      return r.json().then(function (j) {
        if (!r.ok) throw new Error(j.error === 'too-many' ? 'Wait until the owner answers your earlier sends.' : (j.error || ('HTTP ' + r.status)));
        return j.id;
      });
    }).then(function (id) {
      status('Waiting for the owner to accept…', 'muted');
      return waitAnswer(id).then(function (s) {
        if (s.status === 'rejected') { status('Declined by the owner.', 'error'); return; }
        var total = files.reduce(function (n, f) { return n + f.size; }, 0);
        el('progress').hidden = files.length === 0;
        status('Sending…', '');
        return upload(id, files, s, 0, total).then(function () { return waitSaved(id); }).then(function () {
          el('progress').value = 1;
          status('Sent.', 'ok');
          el('files').value = '';
          el('text').value = '';
          showChosen();
        });
      });
    }).catch(function (e) {
      if (!over) status(e.message === 'gone' ? 'This link has expired.' : 'Could not send: ' + e.message, 'error');
    }).then(function () {
      if (!over) el('send').disabled = false;
    });
  }

  el('files').addEventListener('change', showChosen);
  el('send').addEventListener('click', send);
  // The Connection page's QR: '#app=' carries the PC's one-time pair link (never sent to a server).
  // On Android the button hands it to the MeshDrop app; elsewhere there is no app, so the box stays hidden.
  function appLink() {
    var m = /^#app=([^&]+)$/.exec(location.hash || '');
    if (!m) return;
    var link;
    try { link = decodeURIComponent(m[1]); } catch (e) { return; }
    if (link.indexOf('meshdrop://pair?') !== 0 || link.length > 2048) return;
    if (!/Android/i.test(navigator.userAgent)) return;
    var owner = /[?&]n=([^&]*)/.exec(link);
    if (owner) { try { el('appowner').textContent = decodeURIComponent(owner[1]); } catch (e) { /* keep the default */ } }
    var get = el('appget').href;
    el('appopen').href = 'intent://pair?' + link.slice('meshdrop://pair?'.length) +
      '#Intent;scheme=meshdrop;package=io.github.hafijbge.meshdrop;S.browser_fallback_url=' + encodeURIComponent(get) + ';end';
    el('appbox').hidden = false;
  }
  appLink();

  loadSession().then(loadShared).catch(function () {});
  setInterval(function () { if (!over) loadShared().catch(function () {}); tick(); }, 5000);
})();
`;

const css = `:root { color-scheme: light dark; --fg: #1e1b2e; --bg: #f6f4ff; --muted: #6b6880; --card: #fff; --accent: #7c3aed; --err: #ef4444; --ok: #10b981; --grad: linear-gradient(135deg, #6366f1, #a855f7 45%, #ec4899); }
@media (prefers-color-scheme: dark) { :root { --fg: #ece9f8; --bg: #0f0d1a; --muted: #a19cb8; --card: #1a1729; --accent: #a78bfa; --err: #f87171; --ok: #34d399; } }
* { box-sizing: border-box; }
body { margin: 0; font: 16px/1.5 system-ui, sans-serif; color: var(--fg); background: var(--bg); }
main { max-width: 560px; margin: 0 auto; padding: 0 16px 24px; }
header { margin: 0 -16px; padding: 18px 16px 16px; background: var(--grad); color: #fff; border-radius: 0 0 20px 20px; box-shadow: 0 6px 20px rgba(124, 58, 237, .3); }
header .muted { color: rgba(255, 255, 255, .85); }
h1 { font-size: 1.4rem; margin: 0; }
h2 { font-size: .8rem; margin: 0 0 8px; text-transform: uppercase; letter-spacing: .08em; color: var(--muted); }
section { background: var(--card); border-radius: 16px; padding: 16px; margin: 16px 0; box-shadow: 0 1px 2px rgba(76, 29, 149, .06), 0 6px 20px rgba(76, 29, 149, .08); }
.muted { color: var(--muted); }
.error { color: var(--err); }
.ok { color: var(--ok); }
.list { list-style: none; padding: 0; margin: 8px 0; word-break: break-word; }
.list li { padding: 6px 0; border-bottom: 1px solid rgba(128, 128, 128, .2); }
.pick { display: block; padding: 14px; border: 2px dashed rgba(124, 58, 237, .45); border-radius: 14px; cursor: pointer; color: var(--accent); font-weight: 600; text-align: center; }
.pick input { display: block; margin: 8px auto 0; max-width: 100%; color: var(--fg); font-weight: 400; }
textarea { width: 100%; margin: 10px 0; padding: 10px; font: inherit; border-radius: 12px; border: 1px solid rgba(128, 128, 128, .35); background: transparent; color: inherit; }
button { font: inherit; padding: 12px 18px; border-radius: 12px; border: 0; cursor: pointer; }
button.primary { display: block; width: 100%; background: var(--grad); color: #fff; font-weight: 600; box-shadow: 0 4px 14px rgba(168, 85, 247, .35); }
button:disabled { opacity: .5; cursor: default; }
progress { width: 100%; margin-top: 10px; accent-color: #a855f7; }
a { color: var(--accent); font-weight: 600; }
.appbox { border: 1px solid rgba(124, 58, 237, .35); }
.appbox p { margin: 0 0 12px; }
.btn { display: block; text-align: center; text-decoration: none; padding: 12px 18px; border-radius: 12px; margin: 0 0 8px; border: 1px solid rgba(124, 58, 237, .35); }
.btn.primary { background: var(--grad); color: #fff; border: 0; box-shadow: 0 4px 14px rgba(168, 85, 247, .35); }
.small { font-size: .85rem; margin: 4px 0 0 !important; }
`;

export const GUEST_PAGE = { html, js, css } as const;
