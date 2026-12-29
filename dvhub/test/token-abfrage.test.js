// test/token-abfrage.test.js — Oberfläche zum Zugriffsschutz 1.1.1: Was Geheimnisse herausgibt oder Daten ersetzt,
// braucht das API-Token der Box, auch im Heimnetz. Die Seite fragt einmal danach, merkt sich nur ein richtiges und
// zeigt sonst den Satz der Box. Dazu Datenbank-Download über Einmal-Link, Handy, Lizenz, Portal, Melde-Adressen.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import { loadSettingsPage, makeElement } from './helpers/settings-page.js';

const src = (n) => fs.readFileSync(fileURLToPath(new URL(`../public/${n}`, import.meta.url)), 'utf8');
const TOKEN = 'ATTRAPPE-richtig';
const DETAIL = 'Dafür ist das API-Token dieser DVhub-Box nötig, auch im Heimnetz.';
const plain = (v) => JSON.parse(JSON.stringify(v));

/** common.js mit einer Box, die nur TOKEN annimmt. prompts: Eingaben der Reihe nach (null = abgebrochen). */
function loadCommon({ stored = '', prompts = [], answer, noToken = false, denied = false } = {}) {
  const store = new Map(stored ? [['dvhub.apiToken', stored]] : []);
  const storage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v), removeItem: (k) => store.delete(k) };
  const asked = [];
  const calls = [];
  const events = [];
  const win = {
    location: { href: 'http://box.local/settings.html', origin: 'http://box.local' },
    localStorage: storage, sessionStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    addEventListener() {}, dispatchEvent: (e) => events.push(e.type), setTimeout, clearTimeout,
    dvPrompt: async (msg, opts) => { asked.push({ msg, opts }); return prompts.shift() ?? null; }
  };
  const json = (status, body) => ({ ok: status < 300, status, headers: new Headers(), json: async () => body });
  const context = vm.createContext({
    console, window: win, URL, Headers, setTimeout, clearTimeout, navigator: {},
    CustomEvent: class { constructor(t) { this.type = t; } },
    document: { readyState: 'loading', addEventListener() {}, querySelector: () => null, querySelectorAll: () => [], getElementById: () => null },
    fetch: async (url, opts) => {
      const auth = opts.headers.get('authorization');
      calls.push({ url, auth, body: opts.body });
      if (noToken) return json(503, { ok: false, error: 'api_token_not_configured', detail: 'Diese DVhub-Box hat noch kein API-Token.' });
      if (denied && auth !== `Bearer ${TOKEN}`) return json(401, { error: 'unauthorized' });
      if (auth !== `Bearer ${TOKEN}`) {
        return json(401, { ok: false, error: 'token_required', reason: auth ? 'bearer_invalid' : 'bearer_missing', detail: auth ? `Das eingegebene API-Token stimmt nicht. ${DETAIL}` : DETAIL });
      }
      return answer ? answer(json) : json(200, { ok: true });
    }
  });
  vm.runInContext(src('common.js'), context);
  return { c: win.DVhubCommon, store, asked, calls, events };
}

test('fehlt das Token, wird einmal gefragt, der Aufruf wiederholt und das richtige gemerkt', async () => {
  const p = loadCommon({ prompts: [`  ${TOKEN}\n`] });
  const file = { groesse: 'Datei' };
  const res = await p.c.tokenFetch('/api/db/restore', { method: 'POST', body: file }, 'Datenbank wiederherstellen');
  assert.equal(res.ok, true);
  assert.equal(p.asked.length, 1);
  assert.match(p.asked[0].msg, /Datenbank wiederherstellen/);
  assert.match(p.asked[0].msg, /Einstellungen → System/, 'sagt, wo man es findet');
  assert.match(p.asked[0].msg, /config\.json/);
  assert.equal(p.asked[0].opts.inputType, 'password');
  assert.equal(p.calls.length, 2);
  assert.equal(p.calls[1].body, file);
  assert.equal(p.store.get('dvhub.apiToken'), TOKEN);
  assert.deepEqual(p.events, [], 'keine zweite, unverständliche Meldung');
});

test('falsches Token: nicht gemerkt, keine Endlos-Frage, Satz der Box', async () => {
  const p = loadCommon({ stored: 'alt', prompts: ['daneben', TOKEN] });
  const res = await p.c.tokenFetch('/api/config/export', { method: 'POST' }, 'Export');
  assert.equal(res.status, 401);
  assert.match(p.asked[0].msg, /gespeicherte.*stimmt nicht/i);
  assert.equal(p.asked.length, 1);
  assert.equal(p.store.get('dvhub.apiToken'), 'alt');
  assert.match(p.c.tokenErrorText(await res.json()), /stimmt nicht/);
});

test('Eingabe, die kein Token sein kann (Umlaut), geht nicht an die Box und wirft nicht', async () => {
  const p = loadCommon({ prompts: ['mein Schlüßel'] });
  const res = await p.c.tokenFetch('/api/config/export', { method: 'POST' }, 'Export');
  assert.equal(res.status, 401);
  assert.equal(p.calls.length, 1);
  assert.match(p.c.tokenErrorText(await res.json()), /stimmt nicht/);
  assert.equal(p.store.size, 0);
});

test('abgebrochen oder Box ohne Token: Satz der Box, nichts gemerkt', async () => {
  const p = loadCommon({ prompts: [null] });
  const res = await p.c.tokenFetch('/api/config/export', { method: 'POST' }, 'Export');
  assert.equal(p.c.tokenErrorText(await res.json()), DETAIL);
  assert.equal(p.calls.length, 1);
  const q = loadCommon({ noToken: true });
  const r = await q.c.tokenFetch('/api/config/export', { method: 'POST' }, 'Export');
  assert.equal(q.asked.length, 0);
  assert.match(q.c.tokenErrorText(await r.json()), /noch kein API-Token/);
  assert.equal(q.c.tokenErrorText({ error: 'anderes', detail: 'x' }), null);
});

test('richtiges Token, aber anderer Fehler: gemerkt, Fehler durchgereicht', async () => {
  const p = loadCommon({ prompts: [TOKEN], answer: (json) => json(400, { ok: false, error: 'invalid_dump' }) });
  const res = await p.c.tokenFetch('/api/db/restore', { method: 'POST' }, 'x');
  assert.equal(res.status, 400);
  assert.equal(p.store.get('dvhub.apiToken'), TOKEN);
});

// ── Einstellungen ───────────────────────────────────────────────────────────
function settings(tokenFetch, extra = {}) {
  const page = loadSettingsPage({ apiFetch: async () => { throw new Error('apiFetch statt tokenFetch'); } });
  const c = page.context;
  Object.assign(c.window.DVhubCommon, { tokenFetch, tokenErrorText: loadCommon().c.tokenErrorText });
  Object.assign(c.window, extra);
  const links = [];
  c.document.body = { appendChild: (a) => links.push(a) };
  c.document.createElement = (t) => Object.assign(makeElement(t), { click() { this.clicked = true; }, remove() {} });
  return { ...page, links };
}
const res = (status, body) => ({ ok: status < 300, status, json: async () => body });

test('Datenbank-Download: Einmal-Link über das Token, kein Puffern im Browser', async () => {
  const calls = [];
  const p = settings(async (url, o, was) => { calls.push([url, o.method, was]); return res(200, { ok: true, url: '/api/db/backup/file?ticket=abc' }); });
  p.context.__msg = [];
  await vm.runInContext("downloadDbBackup('full', (t, k) => __msg.push([t, k]))", p.context);
  assert.equal(calls[0][0], '/api/db/backup/ticket?scope=full');
  assert.equal(calls[0][1], 'POST');
  assert.equal(p.links.length, 1);
  assert.equal(p.links[0].href, '/api/db/backup/file?ticket=abc');
  assert.equal(p.links[0].clicked, true);
  assert.match(p.context.__msg.at(-1)[0], /Download/);
});

test('Datenbank-Download ohne Token: kein Link, Satz der Box', async () => {
  const p = settings(async () => res(401, { ok: false, error: 'token_required', detail: DETAIL }));
  p.context.__msg = [];
  await vm.runInContext("downloadDbBackup('full', (t, k) => __msg.push([t, k]))", p.context);
  assert.equal(p.links.length, 0);
  assert.deepEqual(plain(p.context.__msg.at(-1)), [DETAIL, 'err']);
});

test('Wiederherstellen prüft das Token, bevor die große Datei hochgeht', async () => {
  const run = async (first) => {
    const bodies = [];
    const p = settings(async (url, o) => { bodies.push(o.body); return bodies.length === 1 ? first : res(200, { ok: true }); }, { dvConfirm: async () => true });
    p.context.__msg = [];
    p.context.__file = { name: 'x.dump', size: 5e8 };
    await vm.runInContext("restoreDbBackup(__file, (t, k) => __msg.push([t, k]))", p.context);
    return { bodies, msg: p.context.__msg.at(-1), file: p.context.__file };
  };
  const nein = await run(res(401, { ok: false, error: 'token_required', detail: DETAIL }));
  assert.equal(nein.bodies.length, 1);
  assert.equal(nein.bodies[0] || '', '', 'Probe ohne Datei');
  assert.deepEqual(plain(nein.msg), [DETAIL, 'err']);
  const ja = await run(res(400, { ok: false, error: 'invalid_dump' }));
  assert.equal(ja.bodies.length, 2);
  assert.equal(ja.bodies[1], ja.file);
  assert.equal(ja.msg[1], 'ok');
  const aus = await run(res(403, { ok: false, error: 'service actions disabled' }));
  assert.equal(aus.bodies.length, 1, 'gesperrt: nicht erst hochladen');
});

test('Speichern eines neuen Sicherungsziels fragt nach dem Token und nennt den Grund', async () => {
  const seen = [];
  const p = settings(async (url, o, was) => { seen.push([url, was]); return res(401, { ok: false, error: 'token_required', path: 'dbBackup', detail: DETAIL }); });
  const banner = makeElement('div');
  p.inputs.set('settingsBanner', banner);
  const ok = await vm.runInContext("saveConfig({ dbBackup: { targetType: 'smb' } })", p.context);
  assert.equal(ok, false);
  assert.equal(seen[0][0], '/api/config');
  const { c } = loadCommon();
  assert.match(c.configTokenAction({ path: 'dbBackup' }), /Ziel der automatischen Sicherung/);
  assert.match(c.configTokenAction({ path: 'security' }), /Zugriffsschutz/);
  assert.match(c.configTokenAction({}), /API-Token/);
  for (const n of ['settings.js', 'setup.js']) assert.match(src(n), /await tokenFetch\(source === 'import'[^;]*common\.configTokenAction\)/, n);
  assert.match(banner.textContent, /API-Token/);
});

// R2-2-3: Der Assistent zeigt kein Token-Feld, aber sein Import kann das Token der Box ändern.
test('Assistent: nach einer Token-Änderung kennt der Browser das neue Token und schreibt nie „***“', async () => {
  const NEU = 'Ab7#kq2Lm9Pz4Rt8Vb3Nc6Hd1Fg5Js0Zz';
  const run = async (changedPaths, config, boxToken = '***') => {
    const stored = [];
    const events = [];
    const answer = { ok: true, changedPaths, config: { apiToken: boxToken }, effectiveConfig: { apiToken: boxToken }, meta: {} };
    const window = {
      DVhubCommon: { apiFetch: async () => res(200, answer), setStoredApiToken: (t) => stored.push(t) },
      addEventListener() {}, setTimeout() {}, location: {}, dispatchEvent: (e) => events.push(e.type),
    };
    const sandbox = { console, window, document: { getElementById: () => null }, CustomEvent: class { constructor(type) { this.type = type; } } };
    sandbox.globalThis = sandbox;
    vm.runInNewContext(src('connection-setup.js'), sandbox);
    vm.runInNewContext(src('setup.js'), sandbox);
    sandbox.__config = config;
    assert.equal(await vm.runInContext('saveSetup(__config, "import")', sandbox), true);
    return { stored, events };
  };
  assert.deepEqual(await run(['apiToken'], { apiToken: NEU }), { stored: [NEU], events: ['dvhub:token-changed'] });
  // Token aus dem verschlüsselten Teil einer Sicherung: unbekannt, das alte wird vergessen.
  assert.deepEqual(await run(['apiToken'], { apiToken: '***' }), { stored: [''], events: ['dvhub:token-changed'] });
  // Unverändert: nichts anfassen. Box ohne Token: ein altes gemerktes wird wie bisher entfernt.
  assert.deepEqual(await run(['meterPollMs'], { apiToken: '***' }), { stored: [], events: [] });
  assert.deepEqual(await run([], {}, ''), { stored: [''], events: [] });
});

test('Lizenz: vorübergehendes Prüfproblem und abgelehnter neuer Schlüssel', () => {
  const { context } = loadSettingsPage();
  const L = context.DVhubSettingsLicense;
  const until = '2027-01-04T12:00:00.000Z';
  const t = L.licenseCheckProblemMessage({ status: 'active', check_problem: { code: 'x', since: '2026-12-21T12:00:00.000Z', until } });
  assert.match(t, /04\.01\.2027/);
  assert.match(t, /laufen weiter/);
  assert.doesNotMatch(L.licenseCheckProblemMessage({ status: 'active', check_problem: { code: 'x', until: null } }), /Invalid|null/);
  assert.equal(L.licenseCheckProblemMessage({ status: 'active' }), null);
  assert.equal(L.licenseCheckProblemMessage({ status: 'active', effective_status: 'unverified_offline', check_problem: { until } }), null, 'dann gilt der Hinweis zur Pause');
  assert.equal(L.licenseKeptText({ error: 'key_rejected', status: 'invalid', keptLicense: true, detail: 'Alte Lizenz gilt weiter.' }), 'Alte Lizenz gilt weiter.');
  assert.equal(L.licenseKeptText({ error: 'server_error', keptLicense: true, detail: 'D' }), 'D');
  assert.equal(L.licenseKeptText({ status: 'invalid' }), null);
});

// ── Handy, Portal, Melde-Adressen ───────────────────────────────────────────
test('Handy: Entkoppeln, das noch nicht gespeichert ist, steht da', () => {
  const window = { DVhubCommon: { apiFetch: () => new Promise(() => {}) } };
  const context = vm.createContext({ window, document: { readyState: 'loading', addEventListener() {}, getElementById: () => null }, setTimeout, clearTimeout });
  vm.runInContext(src('mobile-link.js'), context);
  const M = window.DVhubMobileLinkUi;
  assert.deepEqual(plain(M.removeResult({ ok: true })), { text: '✓ Entkoppelt.', warn: false });
  const r = M.removeResult({ ok: true, saved: false, detail: 'Getrennt, aber noch nicht gespeichert.' });
  assert.equal(r.warn, true);
  assert.match(r.text, /noch nicht gespeichert/);
  assert.equal(M.pendingText([]), null);
  assert.equal(M.pendingText(undefined), null);
  assert.match(M.pendingText(['a']), /1 Handy .*getrennt/);
  assert.match(M.pendingText(['a', 'b']), /2 Handys/);
});

test('Portal: Box wird gerade nicht erkannt – mit Seit-wann und Frist statt technischem Fehler', () => {
  const s = src('tools.js');
  const fn = s.slice(s.indexOf('function portalAuthRejectedText'), s.indexOf('async function refreshPortalClientState'));
  const text = vm.runInNewContext(`${fn}; portalAuthRejectedText`);
  const t = text({ authRejected: { since: '2026-12-21T10:00:00.000Z', count: 3, endsAt: '2026-12-28T10:00:00.000Z' } });
  assert.match(t, /21\.12\.2026/);
  assert.match(t, /28\.12\.2026/);
  assert.match(t, /versucht es weiter/);
  assert.equal(text({}), null);
  assert.doesNotMatch(text({ authRejected: { since: null, count: 1, endsAt: null } }), /Invalid|1970/);
});

test('Uptime Kuma: geschwärzte Adresse lässt sich unverändert speichern', () => {
  const s = src('integrations.js');
  const fn = s.slice(s.indexOf('function kumaUrlError'), s.indexOf('async function saveKumaTab'));
  const err = vm.runInNewContext(`${fn}; kumaUrlError`);
  assert.equal(err('https://kuma.example/***', 'https://kuma.example/***'), null);
  assert.equal(err('https://kuma.example/api/push/x', ''), null);
  assert.ok(err('https://anders.example/***', 'https://kuma.example/***'));
  assert.ok(err('http://kuma.example/api/push/x', ''));
});

test('Zugriff ganz abgelehnt: Die Einstellungen fragen nach dem Token, keine Seite schickt mehr zu ?token=', async () => {
  const p = loadCommon({ prompts: [TOKEN], denied: true });
  const res = await p.c.tokenFetch('/api/config', {}, 'Einstellungen öffnen');
  assert.equal(res.ok, true);
  assert.equal(p.asked.length, 1);
  assert.doesNotMatch(p.asked[0].msg, /stimmt nicht/);
  assert.equal(p.store.get('dvhub.apiToken'), TOKEN);
  const q = loadCommon({ stored: 'ATTRAPPE-alt', prompts: ['ATTRAPPE-falsch'], denied: true });
  assert.equal((await q.c.tokenFetch('/api/config', {}, 'x')).status, 401);
  assert.match(q.asked[0].msg, /stimmt nicht/);
  assert.equal(q.store.get('dvhub.apiToken'), 'ATTRAPPE-alt', 'falsches nicht gespeichert');
  assert.match(p.c.ACCESS_DENIED, /Einstellungen/);
  assert.match(src('settings.js'), /tokenFetch\('\/api\/config', \{\}, 'Einstellungen öffnen'\)/);
  for (const n of ['app.js', 'setup.js', 'settings.js', 'tools.js']) assert.doesNotMatch(src(n), /\?token=(DEIN_TOKEN|…)/, n);
});

// G-3: Der genannte Pfad muss zum Image passen. Das Docker-Image (install.sh, compose.yml) entsteht mit DB=extern.
test('„Token vergessen“: der genannte Pfad stimmt für Docker, Debian-Paket und Kombi-Container', () => {
  const repo = (n) => fs.readFileSync(new URL(`../../${n}`, import.meta.url), 'utf8');
  const docker = /DB=extern --build-arg APP_CONFIG=(\S+)/.exec(repo('docker/energylink/build.sh'))[1];
  const kombi = /^ARG APP_CONFIG=(\S+)/m.exec(repo('docker/energylink/Dockerfile'))[1];
  for (const [name, text] of [['common.js', src('common.js')], ['auth.rs', repo('crates/dvhub-api/src/auth.rs')]]) {
    const hint = text.split('\n').find((line) => line.includes('unter „apiToken“'));
    assert.ok(hint.includes(`${docker}`) && hint.includes('auch bei Docker'), `${name}: ${hint}`);
    assert.ok(hint.includes(`Kombi-Container ${kombi}`), `${name}: ${hint}`);
    assert.ok(hint.includes('Debian-Paket /var/lib/dvhub/config/config.json'), `${name}: ${hint}`);
  }
});
