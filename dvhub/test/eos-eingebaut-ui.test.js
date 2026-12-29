// Issue #58: In 1.1 läuft der EOS-Planer im DVhub-Prozess. Es gibt weder einen
// EOS-Dienst noch EOSdash. Bei aktivem Not-Halt muss überall beim EOS-Plan
// stehen, dass nichts gesteuert wird.

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import vm from 'node:vm';

const pub = new URL('../public/', import.meta.url);
const read = (f) => readFileSync(new URL(f, pub), 'utf8');

test('#58: keine EOSdash-Reste und kein Port 8503 in der Oberfläche', () => {
  const files = readdirSync(pub).filter((f) => /\.(html|js|css)$/.test(f) && !f.includes('.min.'));
  const hits = files.filter((f) => /eosdash|127\.0\.0\.1:8503/i.test(read(f)));
  assert.deepEqual(hits, []);
});

test('#58: die 1.1-Route nennt keine EOSdash-Adresse mehr', () => {
  const rs = readFileSync(new URL('../../crates/dvhub-optimizer/src/routes.rs', import.meta.url), 'utf8');
  assert.doesNotMatch(rs, /eosdashUrl/);
});

/** Inhalt ab der Marke bis zur nächsten Marke. */
function between(src, from, to) {
  const a = src.indexOf(from);
  const b = src.indexOf(to, a + from.length);
  assert.ok(a >= 0 && b > a, `Abschnitt ${from} nicht gefunden`);
  return src.slice(a, b);
}

const HINWEIS = /data-nothalt-hinweis>[^<]*Not-Halt[^<]*steuert gerade nichts[^<]*nur eine Anzeige/;

test('#58: Not-Halt-Hinweis beim Fahrplan, in den EOS-Einstellungen und auf den Integrationen', () => {
  assert.match(between(read('index.html'), 'id="eosPlanCard"', 'id="optimizerPlanCard"'), HINWEIS);
  assert.match(between(read('settings.html'), 'id="tab-eos"', 'id="tab-vpn"'), HINWEIS);
  assert.match(between(read('integrations.html'), 'id="dv-drawer-dveos"', 'id="dv-drawer-logs"'), HINWEIS);
  // Die EOS-Karte wird per Skript gebaut.
  assert.match(between(read('integrations.js'), 'function buildCard(', 'function renderAll('), HINWEIS);
  assert.match(read('dvhub-app.css'), /body\.not-halt-aktiv \[data-nothalt-hinweis\]/);
});

test('#58: eine Quelle für den Not-Halt: /api/status.emergencyStop', async () => {
  const classes = new Set();
  let status = { emergencyStop: { active: true } };
  const asked = [];
  const document = {
    body: { classList: { toggle: (c, on) => (on ? classes.add(c) : classes.delete(c)) } },
    documentElement: {},
    addEventListener() {},
    querySelector: () => null,
    querySelectorAll: () => [],
    getElementById: () => null
  };
  const storage = { getItem: () => '', setItem() {}, removeItem() {} };
  const window = {
    location: { href: 'http://box/', origin: 'http://box', pathname: '/' },
    localStorage: storage, sessionStorage: storage, history: { replaceState() {} },
    addEventListener() {}, dispatchEvent() {}
  };
  const timers = [];
  vm.runInNewContext(read('common.js'), {
    window, document, URL, Headers, console,
    setInterval: (fn) => timers.push(fn), setTimeout: () => 0, clearTimeout() {},
    fetch: async (path) => { asked.push(path); return { status: 200, ok: true, headers: { get: () => null }, json: async () => status }; }
  });
  const api = window.DVhubCommon;
  await api.watchNotHalt();
  assert.deepEqual(asked, ['/api/status']);
  assert.equal(api.notHaltActive(), true);
  assert.ok(classes.has('not-halt-aktiv'));
  status = { emergencyStop: { active: false } };
  await timers[timers.length - 1]();
  assert.equal(api.notHaltActive(), false);
  assert.ok(!classes.has('not-halt-aktiv'));
  // Der Leitstand fragt den Status schon selbst und reicht ihn nur weiter.
  assert.match(read('app.js'), /setNotHalt\?\.\(active\)/);
  for (const f of ['integrations.js', 'settings.js']) assert.match(read(f), /watchNotHalt\?\.\(\)/, f);
});

test('#58: wirkungslose EOS-Felder sind ausgeblendet, gespeicherte Werte bleiben im Schema', () => {
  const def = JSON.parse(readFileSync(new URL('../../crates/dvhub-api/data/config-definition.json', import.meta.url), 'utf8'));
  const field = (p) => def.definition.fields.find((f) => f.path === p);
  assert.equal(field('optimizer.eosProxy.url').hidden, true);
  assert.equal(field('optimizer.eosProxy.timeoutMs').hidden, true);
  // Diese beiden wirken und bleiben sichtbar.
  assert.ok(!field('optimizer.eosProxy.enabled').hidden);
  assert.ok(!field('optimizer.eosProxy.mode').hidden);
  const doc = readFileSync(new URL('../../docs/DOCKER-EINSTIEG.md', import.meta.url), 'utf8');
  assert.doesNotMatch(doc, /Adresse des Optimierers|EOSdash|8503/);
});
