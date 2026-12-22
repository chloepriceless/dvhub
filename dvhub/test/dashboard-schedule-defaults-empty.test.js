// test/dashboard-schedule-defaults-empty.test.js — Zeitplan-Standards und
// Börsenautomatik im Leitstand (Review 25.10.2026).
//
// 1. Standards (Grid/Charge/DC): Speichern schickt nur, was gegenüber dem Stand
//    der Box geändert wurde; Leeren hebt den Standard auf (T12-1, 21.12.2026:
//    vorher setzte jedes Speichern ungefragt 100 A Ladestrom).
// 2. `Number(v) || -12000` / `|| 85` ersetzte eine eingetippte 0 durch den
//    Ersatzwert. Nur ein leeres Feld fällt zurück (wie readAutomationMinSocPct).

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

function makeEl(value = '') {
  return {
    value,
    textContent: '',
    disabled: false,
    checked: false,
    classList: { add() {}, remove() {}, toggle() {}, contains: () => false },
  };
}

// Antworten je URL; Standard „nicht ok“, damit nach dem Schreibbefehl kein
// Neuladen des Dashboards im Test läuft.
function loadDashboard({ fields = {}, responses = {} } = {}) {
  const appPath = fileURLToPath(new URL('../public/app.js', import.meta.url));
  const calls = [];
  const apiFetch = async (url, init = {}) => {
    calls.push({ url, body: init.body ? JSON.parse(init.body) : null });
    const r = responses[url] || { ok: false, body: { ok: false, error: 'test' } };
    return { ok: r.ok, status: r.ok ? 200 : 500, json: async () => r.body };
  };
  const sandbox = {
    console, Date, Math, Number, JSON, Intl, Set, Map, Promise,
    window: { DVhubCommon: { apiFetch }, addEventListener() {}, setInterval() {}, clearInterval() {}, confirm: () => true, location: { pathname: '/' } },
    setInterval() {}, clearInterval() {}, setTimeout() {}, clearTimeout() {},
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(fs.readFileSync(appPath, 'utf8'), sandbox, { filename: path.basename(appPath) });
  const els = { controlMsg: makeEl() };
  // Alle Meldungen merken: loadScheduleDash überschreibt die Statuszeile danach.
  const messages = [];
  let text = '';
  Object.defineProperty(els.controlMsg, 'textContent', { get: () => text, set(v) { text = v; messages.push(v); } });
  for (const [id, value] of Object.entries(fields)) els[id] = makeEl(value);
  sandbox.document = {
    getElementById: (id) => els[id] || null,
    querySelector: () => null,
    querySelectorAll: () => [],
  };
  return { sandbox, calls, els, messages, posted: (url) => calls.filter((c) => c.url === url).map((c) => c.body) };
}

const RULES_OK = { '/api/schedule/rules': { ok: true, body: { ok: true } } };
const plain = (v) => JSON.parse(JSON.stringify(v));
const FIELDS = { defaultGridSetpointInput: '', defaultChargeCurrentInput: '', defaultFeedExcessDcPvInput: '' };

// Die Seite hat den Stand der Box geladen; `config` = Standards der Box.
async function loadedDashboard(config, fields = FIELDS) {
  const page = loadDashboard({
    fields,
    responses: { ...RULES_OK, '/api/schedule': { ok: true, body: { rules: [], config } }, '/api/schedule/config': { ok: true, body: { ok: true, config } } },
  });
  await page.sandbox.loadScheduleDash();
  return page;
}
const BOX = { defaultGridSetpointW: -40, defaultChargeCurrentA: null, defaultFeedExcessDcPv: 1 };

test('T12-1: ohne Ladestrom-Standard bleibt das Feld leer, Speichern schickt keinen Standard', async () => {
  // Vorbelegung wie früher im HTML: der geladene Stand gilt, nicht die Vorbelegung.
  const { sandbox, els, posted } = await loadedDashboard(BOX, { ...FIELDS, defaultChargeCurrentInput: '100' });
  assert.equal(els.defaultChargeCurrentInput.value, '');
  await sandbox.saveScheduleDash();
  assert.equal(posted('/api/schedule/rules').length, 1);
  assert.deepEqual(posted('/api/schedule/config'), []);
});

test('T12-1: das HTML belegt keinen Standard vor', () => {
  const html = fs.readFileSync(new URL('../public/index.html', import.meta.url), 'utf8');
  for (const id of Object.keys(FIELDS)) {
    const tag = html.match(new RegExp(`<input[^>]*id="${id}"[^>]*>`))[0];
    assert.doesNotMatch(tag, /\svalue=/, id);
  }
});

test('T12-1: nur geänderte Standards gehen mit, eine 0 ist gültig', async () => {
  const { sandbox, els, posted } = await loadedDashboard(BOX);
  els.defaultGridSetpointInput.value = '0';
  await sandbox.saveScheduleDash();
  assert.deepEqual(plain(posted('/api/schedule/config')), [{ defaultGridSetpointW: 0 }]);
});

test('T12-1: Leeren hebt den Standard auf und wird so gemeldet', async () => {
  for (const save of ['saveScheduleDash', 'saveScheduleDefaults']) {
    const { sandbox, els, posted, messages } = await loadedDashboard({ ...BOX, defaultChargeCurrentA: 100 });
    assert.equal(String(els.defaultChargeCurrentInput.value), '100', 'ein vorhandener Wert bleibt stehen');
    els.defaultChargeCurrentInput.value = '';
    await sandbox[save]();
    assert.deepEqual(plain(posted('/api/schedule/config')), [{ defaultChargeCurrentA: null }], save);
    assert.match(messages.at(-1), /Charge aufgehoben/, save);
  }
});

test('Netz-Standard: leeren wird abgelehnt, ohne etwas zu senden; das HTML verspricht kein „kein Standard“', async () => {
  for (const save of ['saveScheduleDash', 'saveScheduleDefaults']) {
    const { sandbox, els, posted, messages } = await loadedDashboard(BOX);
    els.defaultGridSetpointInput.value = '';
    await sandbox[save]();
    assert.deepEqual([posted('/api/schedule/rules'), posted('/api/schedule/config')], [[], []], save);
    assert.match(messages.at(-1), /^Nicht gespeichert: Grid.*nicht leer.*0/, save);
  }
  // Bestand ohne Standard: die Regeln lassen sich weiter speichern.
  const { sandbox, posted } = await loadedDashboard({ ...BOX, defaultGridSetpointW: null });
  await sandbox.saveScheduleDash();
  assert.equal(posted('/api/schedule/rules').length, 1);
  const html = fs.readFileSync(new URL('../public/index.html', import.meta.url), 'utf8');
  assert.doesNotMatch(html.match(/<input[^>]*id="defaultGridSetpointInput"[^>]*>/)[0], /kein Standard/);
});

test('Hinweise des Servers (Grenze bleibt am Gerät, gilt nur bis zum Neustart) stehen in der Meldung', async () => {
  const notice = 'Die Grenze von 100 A bleibt im Wechselrichter.';
  for (const save of ['saveScheduleDash', 'saveScheduleDefaults']) {
    const config = { ...BOX, defaultChargeCurrentA: 100 };
    const page = loadDashboard({ fields: FIELDS, responses: {
      '/api/schedule': { ok: true, body: { rules: [], config } },
      '/api/schedule/rules': { ok: true, body: { ok: true, persisted: false, notice: 'gilt nur bis zum Neustart' } },
      '/api/schedule/config': { ok: true, body: { ok: true, config: { ...config, defaultChargeCurrentA: null }, notice } } } });
    await page.sandbox.loadScheduleDash();
    page.els.defaultChargeCurrentInput.value = '';
    await page.sandbox[save]();
    assert.match(page.messages.at(-1), /bleibt im Wechselrichter/, save);
    if (save === 'saveScheduleDash') {
      assert.match(page.messages.at(-1), /nur bis zum Neustart/);
      assert.doesNotMatch(page.messages.at(-1), /^Gespeichert/);
    }
  }
});

test('Standards: unlesbare Eingabe hebt nichts auf, DC nur 0 oder 1', async () => {
  const { sandbox, els, posted, messages } = await loadedDashboard({ ...BOX, defaultChargeCurrentA: 100 });
  els.defaultChargeCurrentInput.value = '';
  els.defaultChargeCurrentInput.validity = { badInput: true };
  await sandbox.saveScheduleDash();
  els.defaultChargeCurrentInput.validity = undefined;
  els.defaultChargeCurrentInput.value = '100';
  els.defaultFeedExcessDcPvInput.value = '2';
  await sandbox.saveScheduleDefaults();
  assert.deepEqual([posted('/api/schedule/rules'), posted('/api/schedule/config')], [[], []]);
  assert.equal(messages.filter((m) => m.startsWith('Nicht gespeichert')).length, 2);
});

test('Knopf „Defaults speichern“: ohne Änderung bzw. ohne geladenen Stand geht nichts raus', async () => {
  const geladen = await loadedDashboard(BOX);
  await geladen.sandbox.saveScheduleDefaults();
  assert.equal(geladen.els.controlMsg.textContent, 'Keine geänderten Standards.');
  const nie = loadDashboard({ fields: { ...FIELDS, defaultGridSetpointInput: '-40' } });
  await nie.sandbox.saveScheduleDefaults();
  assert.match(nie.els.controlMsg.textContent, /noch nicht geladen/);
  assert.deepEqual([...geladen.posted('/api/schedule/config'), ...nie.posted('/api/schedule/config')], []);
});

test('Börsenautomatik: eine eingetippte 0 bei Max-Entladung bleibt 0', async () => {
  const { sandbox, posted } = loadDashboard({
    fields: { automationMaxDischargeW: '0', automationInverterEfficiency: '0', automationMinSocPct: '30', automationSafetyMargin: '1.5' },
  });
  await sandbox.saveAutomationConfig();
  const [body] = posted('/api/schedule/automation/config');
  assert.equal(body.maxDischargeW, 0);
  assert.equal(body.inverterEfficiencyPct, 0, 'eingetippter Wert geht an den Server (der klemmt auf 1–100)');
});

test('Börsenautomatik: leere Felder fallen auf -12000 W und 85 % zurück', async () => {
  const { sandbox, posted } = loadDashboard({
    fields: { automationMaxDischargeW: '', automationInverterEfficiency: '' },
  });
  await sandbox.saveAutomationConfig();
  const [body] = posted('/api/schedule/automation/config');
  assert.equal(body.maxDischargeW, -12000);
  assert.equal(body.inverterEfficiencyPct, 85);
});
