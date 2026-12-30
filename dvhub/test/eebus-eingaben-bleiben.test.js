// test/eebus-eingaben-bleiben.test.js — EEBUS-Kopplung: Das Neuzeichnen alle 5 s löscht keine Eingabe und stellt die Rolle nicht zurück.
// Bis 1.1.0 sprang „Steuerbox“ auf „Gerät“ zurück; so gekoppelt kommt eine §14a-Grenze nicht als solche an (Prüfung 30.12.2026).

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const src = fs.readFileSync(new URL('../public/eebus-drawer.js', import.meta.url), 'utf8');
const SKI = 'a'.repeat(40);

// Kleine Nachbildung: Jedes innerHTML legt die Felder neu an, wie im Browser.
function page() {
  const box = {
    nodes: [],
    get innerHTML() { return ''; },
    set innerHTML(html) {
      box.nodes = [];
      for (const [, name, options] of html.matchAll(/<select class="input eebus-role" data-name="([^"]*)">(.*?)<\/select>/g)) {
        const std = /value="(\w+)" selected/.exec(options)[1];
        box.nodes.push({ tagName: 'SELECT', id: '', name, value: std, std });
      }
      for (const [, id] of html.matchAll(/<input type="text" class="input" id="([^"]+)"/g)) box.nodes.push({ tagName: 'INPUT', id, name: null, value: '', std: '' });
      for (const n of box.nodes) {
        n.getAttribute = (a) => (a === 'data-name' ? n.name : null);
        n.querySelector = () => ({ value: n.std });
      }
    },
    contains: (n) => box.nodes.includes(n),
    querySelectorAll: () => box.nodes,
  };
  const els = { 'eebus-content': box, 'dv-drawer-eebus': { hidden: false } };
  const document = {
    activeElement: null, addEventListener() {},
    getElementById: (id) => els[id] || box.nodes.find((n) => n.id === id) || null,
  };
  const status = { ok: true, status: 'running', ski: SKI, discovered: [{ ski: SKI, brand: 'X', suggestedRole: 'device' }], trusted: [] };
  const apiFetch = async (url) => ({ ok: url === '/api/eebus/status' || url === '/api/eebus/trust', status: 200, json: async () => status, text: async () => JSON.stringify(status) });
  const window = { DVhubCommon: { apiFetch }, apiFetch };
  vm.runInNewContext(src, { window, document, apiFetch, console, Date, Math, JSON, String, Number, setTimeout() {}, clearTimeout() {}, navigator: {} });
  const field = (key) => box.nodes.find((n) => n.id === key || n.name === key);
  return { document, field, load: () => window.DVhubEebus.load() };
}

test('gewählte Rolle, SKI und Name überstehen das Neuzeichnen', async () => {
  const p = page();
  await p.load();
  assert.equal(p.field(SKI).value, 'device');
  p.field(SKI).value = 'grid';
  p.field('manual').value = 'device';
  p.field('eebus-manual-ski').value = 'abcd';
  p.field('eebus-manual-name').value = 'Keller';
  for (let i = 0; i < 3; i++) await p.load();
  assert.deepEqual([SKI, 'manual', 'eebus-manual-ski', 'eebus-manual-name'].map((k) => p.field(k).value), ['grid', 'device', 'abcd', 'Keller']);
});

test('beim Tippen und bei offener Auswahl wird gar nicht neu gezeichnet', async () => {
  const p = page();
  await p.load();
  const input = p.field('eebus-manual-ski');
  p.document.activeElement = input;
  await p.load();
  assert.equal(p.field('eebus-manual-ski'), input);
  p.document.activeElement = null;
  await p.load();
  assert.notEqual(p.field('eebus-manual-ski'), input);
});
