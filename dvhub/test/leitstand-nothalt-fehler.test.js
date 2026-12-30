// test/leitstand-nothalt-fehler.test.js — Scheitert der Not-Halt oder das Fortsetzen, steht das direkt unter dem Knopf.
// Bis 1.1.0 stand es nur in controlMsg; dieser Abschnitt ist in der Ansicht „Einfach“ ausgeblendet (Prüfung 30.12.2026).

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const read = (p) => fs.readFileSync(new URL(`../public/${p}`, import.meta.url), 'utf8');

function board(answer) {
  const els = {};
  for (const id of ['emergencyStopBtn', 'emergencyResumeBtn', 'emergencyStopMeta', 'emergencyStopError', 'emergencyStopBannerError', 'controlMsg', 'emergencyStopBanner', 'emergencyStopBannerText']) {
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
    assert.equal(b.els.emergencyStopError.hidden, true);
    await b.sandbox.handleEmergencyStop();
    for (let i = 0; i < 2; i++) {
      const line = b.els.emergencyStopError;
      assert.equal(line.hidden, false);
      assert.match(line.textContent, /Not-Halt nicht bestätigt/);
      assert.match(line.textContent, why);
      assert.match(line.textContent, /noch einmal/);
      b.poll(false);
    }
  }
});

test('Kommt der Not-Halt doch noch an oder klappt der zweite Druck, verschwindet die Meldung', async () => {
  const b = board(offline);
  b.poll(false);
  await b.sandbox.handleEmergencyStop();
  b.poll(true);
  assert.equal(b.els.emergencyStopError.hidden, true);
  assert.match(b.els.emergencyStopMeta.textContent, /^Not-Halt aktiv/);

  const c = board(offline);
  c.poll(false);
  await c.sandbox.handleEmergencyStop();
  c.box.answer = done;
  await c.sandbox.handleEmergencyStop();
  assert.equal(c.els.emergencyStopError.hidden, true);
});

test('Die Abfrage bestätigt den Not-Halt, bevor der Druck scheitert: keine Meldung', async () => {
  const b = board(() => { b.poll(true); return offline(); });
  b.poll(false);
  await b.sandbox.handleEmergencyStop();
  assert.equal(b.els.emergencyStopError.hidden, true);
});

test('Fortsetzen scheitert: Meldung im Banner und unter dem Knopf, der Not-Halt bleibt genannt', async () => {
  const b = board(offline);
  b.poll(true);
  await b.sandbox.handleEmergencyResume();
  b.poll(true);
  for (const id of ['emergencyStopError', 'emergencyStopBannerError']) {
    assert.equal(b.els[id].hidden, false);
    assert.match(b.els[id].textContent, /Fortsetzen nicht bestätigt/);
  }
  assert.match(b.els.emergencyStopBannerText.textContent, /NOT-HALT aktiv/);
  b.poll(false);
  assert.equal(b.els.emergencyStopError.hidden, true);
});

test('Erneuter Not-Halt scheitert, während jemand fortsetzt: Meldung bleibt, bis der Not-Halt wirklich gilt', async () => {
  const b = board(() => { b.poll(false); return offline(); });
  b.poll(true);
  await b.sandbox.handleEmergencyStop();
  assert.equal(b.els.emergencyStopError.hidden, false);
  assert.match(b.els.emergencyStopError.textContent, /Not-Halt nicht bestätigt/);
  b.poll(false);
  assert.equal(b.els.emergencyStopError.hidden, false);
  b.poll(true);
  assert.equal(b.els.emergencyStopError.hidden, true);

  const c = board(offline);
  c.poll(true);
  await c.sandbox.handleEmergencyStop();
  c.poll(false);
  assert.equal(c.els.emergencyStopError.hidden, false, 'fortgesetzt heißt nicht, dass der Not-Halt ankam');
});

test('Ein überholtes Fortsetzen, das spät scheitert, hält die Meldung zum neueren Not-Halt nicht fest', async () => {
  let late;
  const b = board(() => new Promise((_, reject) => { late = reject; }));
  b.poll(true);
  const resume = b.sandbox.handleEmergencyResume();
  b.poll(false);
  b.box.answer = offline;
  await b.sandbox.handleEmergencyStop();
  assert.equal(b.els.emergencyStopError.hidden, false);
  late(new TypeError('Failed to fetch'));
  await resume;
  assert.match(b.els.emergencyStopError.textContent, /Not-Halt nicht bestätigt/);
  b.poll(true);
  assert.equal(b.els.emergencyStopError.hidden, true);
});

test('Die Warnung zu einem nicht zurückgesetzten Gerät bleibt neben der Meldung stehen', async () => {
  const b = board(offline);
  b.poll(true);
  const warning = 'Akku nicht zurückgesetzt! Bitte am Gerät selbst abschalten';
  for (const id of ['emergencyStopMeta', 'emergencyStopBannerText']) b.els[id].textContent = warning;
  await b.sandbox.handleEmergencyResume();
  for (const id of ['emergencyStopMeta', 'emergencyStopBannerText']) assert.equal(b.els[id].textContent, warning);
});

test('Gründe der Box: jüngerer Not-Halt rät nicht zum nochmal Drücken, eigener Text der Box wird gezeigt', async () => {
  const answer = (status, body) => () => ({ ok: false, status, json: async () => ({ ok: false, ...body }) });
  const b = board(answer(409, { error: 'newer_emergency_stop' }));
  b.poll(true);
  await b.sandbox.handleEmergencyResume();
  assert.match(b.els.emergencyStopError.textContent, /erneut Not-Halt/);
  assert.doesNotMatch(b.els.emergencyStopError.textContent, /noch einmal drücken|newer_emergency_stop/);
  b.box.answer = answer(500, { error: 'resume_not_saved', text: 'Der Not-Halt besteht weiter: Speicherplatz prüfen.' });
  await b.sandbox.handleEmergencyResume();
  assert.match(b.els.emergencyStopError.textContent, /Speicherplatz prüfen\./);
  assert.doesNotMatch(b.els.emergencyStopError.textContent, /resume_not_saved/);
});

test('Die Zeile unter dem Knopf ist auch in der Ansicht „Einfach“ zu sehen', () => {
  const html = read('index.html');
  const block = html.slice(html.indexOf('<div class="nothalt-block"'), html.indexOf('id="emergencyStopMeta"') + 60);
  assert.match(block, /id="emergencyStopError"/);
  assert.doesNotMatch(block, /data-leit="adv"/);
});
