// test/eebus-eingaben-bleiben.test.js — EEBUS-Kopplung: Das Neuzeichnen alle 5 s löscht keine Eingabe und stellt die Rolle nicht zurück,
// der Zustand (Kopplung, §14a) läuft dabei weiter. Bis 1.1.0 sprang „Steuerbox“ auf „Gerät“ zurück; so gekoppelt kommt eine
// §14a-Grenze nicht als solche an (Prüfung 30.12.2026).

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const src = fs.readFileSync(new URL('../public/eebus-drawer.js', import.meta.url), 'utf8');
const SKI = 'a'.repeat(40);

// Kleine Nachbildung: Jedes innerHTML legt die Felder und Teile neu an, wie im Browser.
function element(id, reg) {
  const e = {
    id, html: '', nodes: [], hidden: false,
    get innerHTML() { return e.html; },
    set innerHTML(html) {
      for (const n of e.nodes) if (n.id) reg.delete(n.id);
      e.html = html;
      e.nodes = [];
      for (const [, part] of html.matchAll(/<div id="(eebus-part-\w+)"><\/div>/g)) { const n = element(part, reg); reg.set(part, n); e.nodes.push(n); }
      for (const [, name, options] of html.matchAll(/<select class="input eebus-role" data-name="([^"]*)">(.*?)<\/select>/g)) {
        const std = /value="(\w+)" selected/.exec(options)[1];
        e.nodes.push({ tagName: 'SELECT', id: '', value: std, getAttribute: () => name, name, querySelector: () => ({ value: std }) });
      }
      for (const [, field] of html.matchAll(/<input type="text" class="input" id="([^"]+)"/g)) {
        const n = { tagName: 'INPUT', id: field, value: '', getAttribute: () => null };
        reg.set(field, n);
        e.nodes.push(n);
      }
    },
    contains: (n) => e.nodes.some((x) => x === n || (x.contains && x.contains(n))),
    querySelectorAll: () => e.nodes.flatMap((x) => (x.querySelectorAll ? x.querySelectorAll() : [x])),
  };
  return e;
}

function page() {
  const reg = new Map();
  const box = element('eebus-content', reg);
  reg.set('eebus-content', box);
  reg.set('dv-drawer-eebus', { hidden: false });
  const document = { activeElement: null, addEventListener() {}, getElementById: (id) => reg.get(id) || null };
  const status = { ok: true, status: 'running', ski: SKI, discovered: [{ ski: SKI, brand: 'X', suggestedRole: 'device' }], trusted: [],
    grid: { hasGridPeer: true, lpc: { state: 'unlimited_controlled' } } };
  const net = { ok: true };
  const apiFetch = async (url) => ({ ok: net.ok && url === '/api/eebus/status', status: net.ok ? 200 : 503, json: async () => (net.ok ? status : {}) });
  const window = { DVhubCommon: { apiFetch } };
  vm.runInNewContext(src, { window, document, console, Date, Math, JSON, String, Number, setTimeout() {}, clearTimeout() {}, navigator: {} });
  const field = (key) => reg.get(key) || box.querySelectorAll().find((n) => n.name === key);
  const text = () => box.html + box.nodes.map((n) => n.html || '').join('');
  return { document, field, status, net, text, load: () => window.DVhubEebus.load() };
}
const KEYS = [SKI, 'manual', 'eebus-manual-ski', 'eebus-manual-name'];
const fill = (p) => KEYS.forEach((k, i) => { p.field(k).value = ['grid', 'device', 'abcd', 'Keller'][i]; });
const values = (p) => KEYS.map((k) => p.field(k).value);

test('gewählte Rolle, SKI und Name überstehen das Neuzeichnen', async () => {
  const p = page();
  await p.load();
  assert.equal(p.field(SKI).value, 'device');
  fill(p);
  for (let i = 0; i < 3; i++) await p.load();
  assert.deepEqual(values(p), ['grid', 'device', 'abcd', 'Keller']);
});

test('beim Tippen oder in der Auswahl bleibt das Feld, eine neue §14a-Grenze erscheint trotzdem', async () => {
  const p = page();
  await p.load();
  for (const key of ['eebus-manual-ski', SKI]) {
    const input = p.field(key);
    p.document.activeElement = input;
    p.status.grid.lpc = { state: 'limited', limitW: 4200 };
    await p.load();
    assert.equal(p.field(key), input);
    assert.match(p.text(), /4,2 kW/);
    p.status.grid.lpc = { state: 'unlimited_controlled' };
    p.document.activeElement = null;
    await p.load();
    assert.notEqual(p.field(key), input);
    assert.doesNotMatch(p.text(), /4,2 kW/);
  }
});

test('eine gescheiterte Abfrage zeigt den Fehler, keinen alten Zustand, und löscht keine Eingabe', async () => {
  const p = page();
  p.status.grid.lpc = { state: 'limited', limitW: 4200 };
  await p.load();
  fill(p);
  p.net.ok = false;
  await p.load();
  assert.match(p.text(), /EEBUS-Status nicht abrufbar/);
  assert.doesNotMatch(p.text(), /4,2 kW/);
  assert.equal(p.field('eebus-part-pair').hidden, true, 'nichts Veraltetes zum Drücken');
  p.net.ok = true;
  p.status.status = 'restarting';
  await p.load();
  assert.equal(p.field('eebus-part-pair').hidden, true);
  p.status.status = 'running';
  await p.load();
  assert.equal(p.field('eebus-part-pair').hidden, false);
  assert.doesNotMatch(p.text(), /nicht abrufbar/);
  assert.deepEqual(values(p), ['grid', 'device', 'abcd', 'Keller']);
});

test('der Knopf für Kopplungsanfragen tut, was auf ihm steht, auch wenn die Zeit beim Tippen abläuft', () => {
  assert.match(src, /id="eebus-pairing" data-on="' \+ \(p\.on \? 'false' : 'true'\)/);
  assert.match(src, /post\('\/api\/eebus\/pairing', \{ on: pairing\.getAttribute\('data-on'\) === 'true' \}\)/);
});
