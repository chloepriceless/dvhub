// test/leitstand-nothalt-fehler.test.js — Scheitert der Not-Halt oder das Fortsetzen, steht das direkt unter dem Knopf.
// Bis 1.1.0 stand es nur in controlMsg; dieser Abschnitt ist in der Ansicht „Einfach“ ausgeblendet (Prüfung 30.12.2026).

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const read = (p) => fs.readFileSync(new URL(`../public/${p}`, import.meta.url), 'utf8');

function board(answer) {
  const els = {};
  for (const id of ['emergencyStopBtn', 'emergencyResumeBtn', 'emergencyStopMeta', 'controlMsg', 'emergencyStopBanner', 'emergencyStopBannerText']) {
    els[id] = { hidden: true, textContent: '', classList: { add() {}, remove() {}, toggle() {}, contains: () => false }, remove() {} };
  }
  const box = { answer };
  const apiFetch = async (url) => {
    if (!url.startsWith('/api/control/')) return { ok: false, status: 500, json: async () => ({ ok: false }) };
    return box.answer();
  };
  const sandbox = {
    console, Date, Math, Number, JSON, Intl, Set, Map, Promise,
    window: { DVhubCommon: { apiFetch }, addEventListener() {}, setInterval() {}, clearInterval() {}, confirm: () => true, location: { pathname: '/' } },
    setInterval() {}, clearInterval() {}, setTimeout() {}, clearTimeout() {},
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(read('app.js'), sandbox, { filename: 'app.js' });
  sandbox.document = { getElementById: (id) => els[id] || null, querySelector: () => null, querySelectorAll: () => [] };
  return { box, els, sandbox, poll: (active) => sandbox.renderEmergencyStop({ active }) };
}

const offline = () => { throw new TypeError('Failed to fetch'); };
const denied = () => ({ ok: false, status: 503, json: async () => ({ ok: false, error: 'busy' }) });
const done = () => ({ ok: true, status: 200, json: async () => ({ ok: true }) });

test('Not-Halt scheitert: Meldung unter dem Knopf, bleibt über die 3-s-Abfrage stehen', async () => {
  for (const [answer, why] of [[offline, /keine Antwort von der DVhub-Box/], [denied, /busy/]]) {
    const b = board(answer);
    b.poll(false);
    assert.equal(b.els.emergencyStopMeta.hidden, true);
    await b.sandbox.handleEmergencyStop();
    for (let i = 0; i < 2; i++) {
      assert.equal(b.els.emergencyStopMeta.hidden, false);
      assert.match(b.els.emergencyStopMeta.textContent, /Not-Halt nicht bestätigt/);
      assert.match(b.els.emergencyStopMeta.textContent, why);
      assert.match(b.els.emergencyStopMeta.textContent, /noch einmal/);
      b.poll(false);
    }
  }
});

test('Kommt der Not-Halt doch noch an oder klappt der zweite Druck, verschwindet die Meldung', async () => {
  const b = board(offline);
  b.poll(false);
  await b.sandbox.handleEmergencyStop();
  b.poll(true);
  assert.match(b.els.emergencyStopMeta.textContent, /^Not-Halt aktiv/);

  const c = board(offline);
  c.poll(false);
  await c.sandbox.handleEmergencyStop();
  c.box.answer = done;
  await c.sandbox.handleEmergencyStop();
  assert.equal(c.els.emergencyStopMeta.hidden, true);
  c.poll(true);
  assert.match(c.els.emergencyStopMeta.textContent, /^Not-Halt aktiv/);
});

test('Fortsetzen scheitert: Meldung im Banner und unter dem Knopf, der Not-Halt bleibt genannt', async () => {
  const b = board(offline);
  b.poll(true);
  await b.sandbox.handleEmergencyResume();
  b.poll(true);
  for (const id of ['emergencyStopMeta', 'emergencyStopBannerText']) {
    assert.match(b.els[id].textContent, /Fortsetzen nicht bestätigt/);
    assert.match(b.els[id].textContent, /NOT-HALT aktiv|Not-Halt aktiv/);
  }
  b.poll(false);
  assert.equal(b.els.emergencyStopMeta.hidden, true);
});

test('Die Zeile unter dem Knopf ist auch in der Ansicht „Einfach“ zu sehen', () => {
  const html = read('index.html');
  const block = html.slice(html.indexOf('<div class="nothalt-block"'), html.indexOf('id="emergencyStopMeta"') + 60);
  assert.doesNotMatch(block, /data-leit="adv"/);
});
