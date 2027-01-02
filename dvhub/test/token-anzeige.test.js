// test/token-anzeige.test.js — API-Token erzeugen, leeren und kopieren (Issue #64): Der Browser bleibt angemeldet, ein
// zweiter Tab zeigt nichts Veraltetes, „kopiert“ steht nur da, wenn wirklich kopiert wurde (auch über http im
// Heimnetz), und das Token steht nie in einer Adresse.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import { loadSettingsPage, makeElement } from './helpers/settings-page.js';

const src = (n) => fs.readFileSync(fileURLToPath(new URL(`../public/${n}`, import.meta.url)), 'utf8');
const ALT = 'ATTRAPPE-alt';
const NEU = 'ATTRAPPE-neu';

function element(extra = {}) {
  const on = {};
  return {
    value: '', textContent: '', className: '', type: 'password', hidden: true, dataset: {}, style: {}, children: [],
    addEventListener: (t, fn) => { on[t] = fn; }, on, select() {}, setAttribute() {}, focus() {}, scrollIntoView() {},
    remove() { this.removed = true; }, ...extra
  };
}

/** common.js + tools.js wie auf der Einstellungsseite. */
function page({ stored = ALT, execCommand = () => true, clipboard, blockedStorage = false, respond } = {}) {
  const store = new Map(stored ? [['dvhub.apiToken', stored]] : []);
  const storage = {
    getItem: (k) => store.get(k) ?? null,
    setItem: (k, v) => { if (blockedStorage) throw new Error('gesperrt'); store.set(k, v); },
    removeItem: (k) => store.delete(k)
  };
  const ids = ['tokenBanner', 'tokenMeta', 'accessTokenField', 'accessTokenHint', 'toggleTokenBtn', 'copyTokenBtn', 'rotateTokenBtn', 'revokeTokenBtn'];
  const els = Object.fromEntries(ids.map((id) => [id, element()]));
  const winOn = {};
  const calls = [];
  const copied = [];
  const win = {
    location: { href: 'http://box.local/settings.html', origin: 'http://box.local' },
    localStorage: storage, sessionStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    addEventListener: (t, fn) => { (winOn[t] ||= []).push(fn); }, dispatchEvent: () => {},
    setTimeout: () => 0, clearTimeout() {}, setInterval: () => 0, confirm: () => true
  };
  const document = {
    readyState: 'loading', addEventListener() {}, querySelector: () => null, querySelectorAll: () => [],
    getElementById: (id) => els[id] ?? null,
    createElement: () => element(),
    body: { appendChild: (e) => { copied.push(e); } },
    execCommand: (c) => execCommand(c)
  };
  const json = (status, body) => ({ ok: status < 300, status, headers: new Headers(), json: async () => body });
  const context = vm.createContext({
    console, window: win, document, URL, Headers, setTimeout: () => 0, clearTimeout() {},
    navigator: clipboard ? { clipboard } : {},
    CustomEvent: class { constructor(t) { this.type = t; } },
    fetch: async (url, opts = {}) => {
      calls.push({ url, auth: opts.headers?.get('authorization') ?? null });
      return respond ? respond(url, json) : json(200, { ok: true });
    }
  });
  vm.runInContext(src('common.js'), context);
  vm.runInContext(src('tools.js'), context);
  const tick = () => new Promise((r) => setImmediate(r));
  const click = async (id) => { els[id].on.click(); for (let i = 0; i < 20; i++) await tick(); };
  return { c: win.DVhubCommon, els, store, calls, copied, click, emit: (t, e) => (winOn[t] || []).forEach((fn) => fn(e)) };
}

test('Token neu erzeugen: angezeigt, im Feld, Browser bleibt angemeldet', async () => {
  const p = page({ respond: (url, json) => json(200, url.includes('rotate') ? { ok: true, token: NEU, fingerprint: 'f' } : { ok: true }) });
  await p.click('rotateTokenBtn');
  assert.match(p.els.tokenBanner.textContent, new RegExp(NEU));
  assert.equal(p.els.tokenBanner.hidden, false);
  assert.equal(p.els.accessTokenField.value, NEU);
  assert.equal(p.c.getStoredApiToken(), NEU);
});

test('Browser ohne Speicher: das neue Token gilt trotzdem für diese Seite', async () => {
  const p = page({ stored: '', blockedStorage: true, respond: (url, json) => json(200, { ok: true, token: NEU }) });
  await p.click('rotateTokenBtn');
  assert.equal(p.c.getStoredApiToken(), NEU);
  assert.equal(p.els.accessTokenField.value, NEU);
  await p.c.apiFetch('/api/status');
  assert.equal(p.calls.at(-1).auth, `Bearer ${NEU}`);
});

test('zweiter Tab: Feld und Meldung zeigen nicht das alte Token', async () => {
  const p = page();
  p.els.tokenBanner.textContent = `Neues API-Token: ${ALT}`;
  p.els.tokenBanner.hidden = false;
  assert.equal(p.els.accessTokenField.value, ALT);
  p.store.set('dvhub.apiToken', NEU);
  p.emit('storage', { key: 'dvhub.apiToken' });
  assert.equal(p.els.accessTokenField.value, NEU);
  assert.equal(p.els.tokenBanner.hidden, true);
  assert.doesNotMatch(p.els.tokenBanner.textContent, new RegExp(ALT));
});

test('Token zurückziehen: der Browser vergisst es', async () => {
  for (const [status, body] of [[200, { ok: true }], [503, { ok: false, error: 'service_actions_disabled' }]]) {
    const p = page({ respond: (url, json) => json(status, body) });
    await p.click('revokeTokenBtn');
    assert.equal(p.c.getStoredApiToken(), '', `Status ${status}`);
    assert.equal(p.els.accessTokenField.value, '', `Status ${status}`);
  }
});

test('Token zurückziehen abgelehnt: Satz der Box, Token bleibt', async () => {
  const detail = 'Erst den Zugriffsschutz auf „Offen“ stellen.';
  const p = page({ respond: (url, json) => json(409, { ok: false, error: 'access_would_lock_out', detail }) });
  await p.click('revokeTokenBtn');
  assert.equal(p.els.tokenBanner.textContent, detail);
  assert.equal(p.c.getStoredApiToken(), ALT);
});

test('Kopieren über http: nur „kopiert“, wenn es geklappt hat', async () => {
  const ok = page();
  await ok.click('copyTokenBtn');
  assert.match(ok.els.tokenBanner.textContent, /kopiert/);
  assert.equal(ok.copied[0].value, ALT);
  assert.equal(ok.copied[0].removed, true, 'Hilfsfeld bleibt nicht in der Seite');
  for (const opt of [
    { execCommand: () => false },
    { execCommand: () => { throw new Error('nein'); } },
    { execCommand: () => false, clipboard: { writeText: async () => { throw new Error('verboten'); } } }
  ]) {
    const p = page(opt);
    await p.click('copyTokenBtn');
    assert.match(p.els.tokenBanner.textContent, /nicht möglich/);
  }
});

test('das Token steht in keiner Adresse', () => {
  const p = page();
  assert.doesNotMatch(p.c.buildApiUrl('/api/config/export'), /token|ATTRAPPE/);
});

test('Test-Protokoll kopieren (Leitstand): keine falsche Erfolgsmeldung', async () => {
  const app = src('app.js');
  const start = app.indexOf('function copyCurtailTestRaw');
  const code = app.slice(app.lastIndexOf('\n', start) + 1, app.indexOf('/* --- Schedule', start));
  for (const ok of [true, false]) {
    const said = [];
    const context = vm.createContext({ curtailTestLastRaw: { a: 1 }, window: { DVhubCommon: { copyText: async () => ok } }, setControlMsg: (t, err) => said.push([t, !!err]) });
    await vm.runInContext(`${code}\ncopyCurtailTestRaw()`, context);
    assert.equal(said.length, 1);
    assert.equal(said[0][1], !ok);
    if (!ok) assert.doesNotMatch(said[0][0], /kopiert\./);
  }
});

// ── Einstellungen ───────────────────────────────────────────────────────────
function settings(tokenFetch) {
  const page = loadSettingsPage();
  const c = page.context;
  Object.assign(c.window.DVhubCommon, { tokenFetch, tokenErrorText: () => null, buildApiUrl: (p) => `http://box.local${p}` });
  const links = [];
  c.window.location = { href: 'http://box.local/settings.html' };
  c.document.body = { appendChild: (a) => links.push(a), removeChild() {} };
  c.document.createElement = (t) => Object.assign(makeElement(t), { click() { this.clicked = true; }, remove() {} });
  c.URL = { createObjectURL: () => 'blob:x', revokeObjectURL() {} };
  c.setTimeout = () => 0;
  return { ...page, links };
}

test('Export ohne Geheimnisse: Download ohne Token in der Adresse', async () => {
  const calls = [];
  const p = settings(async (url) => { calls.push(url); return { ok: true, status: 200, blob: async () => ({}) }; });
  await vm.runInContext('exportConfig()', p.context);
  assert.deepEqual(calls, ['/api/config/export']);
  assert.equal(p.context.window.location.href, 'http://box.local/settings.html', 'keine Navigation zur Export-Adresse');
  assert.equal(p.links.length, 1);
  assert.equal(p.links[0].href, 'blob:x');
  assert.equal(p.links[0].download, 'dvhub-config.json');
  assert.equal(p.links[0].clicked, true);
});

test('eigenes Token auf einer Box ohne Token: die Meldung nennt den Weg', () => {
  const p = settings(async () => null);
  for (const error of ['bootstrap_token_required_or_invalid', 'setup_already_completed']) {
    assert.match(vm.runInContext(`saveErrorText({ error: '${error}' }, 403)`, p.context), /Token neu erzeugen/);
  }
  assert.equal(vm.runInContext("saveErrorText({ error: 'x', detail: 'Satz' }, 400)", p.context), 'Satz');
  assert.equal(vm.runInContext('saveErrorText({}, 500)', p.context), 500);
});
