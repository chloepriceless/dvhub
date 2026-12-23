// test/settings-save-rejected.test.js — „Speichern“ sagt nur dann „gespeichert“,
// wenn wirklich gespeichert wurde (T9-1/T13-1/T13-3, 21.12.2026). Lehnt der
// Server einen Wert ab (400 invalid_config_values), steht die Meldung am Feld.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';
import { loadSettingsPage, makeElement } from './helpers/settings-page.js';

const MSG = 'Bezugsgrenze am Netzanschluss: 25 W ist nicht erlaubt. Erlaubt sind 1.000 bis 10.000.000 W.';
const REJECT = {
  ok: false,
  error: 'invalid_config_values',
  detail: `Es wurde nichts gespeichert, die bisherigen Einstellungen gelten weiter. ${MSG}`,
  fields: [{ path: 'peakShaving.gridImportLimitW', label: 'Bezugsgrenze am Netzanschluss', unit: 'W', min: 1000, max: 10000000, value: 25, message: MSG }]
};

function page(status, answer) {
  const sent = [];
  const apiFetch = async (url, opts) => {
    if (opts?.method === 'POST') sent.push({ url, body: JSON.parse(opts.body) });
    return { ok: status < 300, status, json: async () => answer };
  };
  const { context, inputs } = loadSettingsPage({ apiFetch });
  inputs.set('configMeta', makeElement('p'));

  const banner = makeElement('div');
  inputs.set('settingsBanner', banner);
  const field = { path: 'peakShaving.gridImportLimitW', type: 'number', label: 'Bezugsgrenze (W)' };
  context.__payload = { config: { peakShaving: { gridImportLimitW: 25000 } }, effectiveConfig: {}, definition: { fields: [field], areas: [] }, meta: {} };
  vm.runInContext('loadConfigPayloadState(__payload)', context);
  const row = makeElement('div');
  const input = context.createConfigInput(field, 25, null);
  const attrs = {};
  input.setAttribute = (k, v) => { attrs[k] = v; };
  input.removeAttribute = (k) => { delete attrs[k]; };
  input.closest = () => row;
  inputs.set(input.id, input);
  return { context, inputs, banner, row, input, attrs, sent };
}

test('abgelehnter Wert: Meldung am Feld, Banner nennt den Bereich, nie „gespeichert“', async () => {
  const p = page(400, REJECT);
  const ok = await vm.runInContext('saveCurrentForm()', p.context);
  assert.equal(p.sent.length, 1);
  assert.equal(p.sent[0].body.config.peakShaving.gridImportLimitW, 25);
  assert.equal(ok, false, 'Kopfknopf meldet sonst „Einstellungen gespeichert“');
  assert.match(p.banner.textContent, /nichts gespeichert/i);
  assert.match(p.banner.textContent, /1\.000 bis 10\.000\.000 W/);
  assert.match(p.banner.className, /error/);
  assert.equal(p.attrs['aria-invalid'], 'true');
  assert.deepEqual(p.row.children.map((c) => c.textContent), [MSG]);
  assert.equal(p.row.children[0].className, 'config-field-error');
});

test('jeder Abbruch vor dem Speichern liefert false', async () => {
  const p = page(200, { ok: true });
  vm.runInContext("pricingPeriodsDraft = [{ id: 'p', mode: 'fixed', startDate: '', endDate: '' }]", p.context);
  assert.equal(await vm.runInContext('saveCurrentForm()', p.context), false);
  assert.equal(p.sent.length, 0);
});

test('gespeichert heißt true', async () => {
  const p = page(200, { ok: true, config: { peakShaving: { gridImportLimitW: 1000 } }, effectiveConfig: {}, meta: {} });
  assert.equal(await vm.runInContext('saveCurrentForm()', p.context), true);
});

test('bereinigte Werte beim Laden stehen im Klartext in der Kopfzeile', () => {
  const p = page(200, {});
  const text = p.context.buildMetaText({ path: '/x', exists: true, valid: true, warnings: ['gridConnection.limitKw: out of range, protective value 2 is used'] });
  assert.match(text, /gridConnection\.limitKw/);
});

test('Ersatzwert einer Schutzgrenze: Hinweis am Feld, bestätigt wird nur ausdrücklich', async () => {
  const note = 'Bezugsgrenze am Netzanschluss: 25 W ist nicht erlaubt. Zum Schutz gilt 1.000 W.';
  const saved = { ok: true, config: { peakShaving: { gridImportLimitW: 1000 } }, effectiveConfig: {}, meta: {} };
  const open = (p) => {
    p.context.__meta = { review: [{ path: 'peakShaving.gridImportLimitW', message: note }] };
    vm.runInContext('currentMeta = __meta; showOpenFields()', p.context);
    return p.row.children.find((c) => c.className.includes('config-field-open'));
  };
  // Fremdes Speichern: nichts bestätigt.
  let p = page(200, saved);
  assert.match(open(p).textContent + open(p).children.map((c) => c.textContent).join(''), /Zum Schutz gilt 1\.000 W/);
  await vm.runInContext('saveCurrentForm()', p.context);
  assert.equal('confirmFields' in p.sent[0].body, false);
  // Knopf „Wert übernehmen“.
  p = page(200, saved);
  const button = open(p).children.find((c) => c.tagName === 'BUTTON' || c.type === 'button');
  button.listeners.click[0]();
  await vm.runInContext('saveCurrentForm()', p.context);
  assert.deepEqual(p.sent[0].body.confirmFields, ['peakShaving.gridImportLimitW']);
  // Nach dem Speichern ist die Bestätigung verbraucht.
  await vm.runInContext('saveCurrentForm()', p.context);
  assert.equal('confirmFields' in p.sent[1].body, false);
  // Feld angefasst, auch mit demselben Wert.
  p = page(200, saved);
  open(p);
  p.input.listeners.input.forEach((f) => f());
  await vm.runInContext('saveCurrentForm()', p.context);
  assert.deepEqual(p.sent[0].body.confirmFields, ['peakShaving.gridImportLimitW']);
});

test('„Verwerfen“ nimmt auch die Bestätigung eines Ersatzwerts zurück', async () => {
  const p = page(200, { ok: true, config: {}, effectiveConfig: {}, meta: {} });
  const discard = makeElement('button');
  p.inputs.set('discardBtn', discard);
  p.context.document.addEventListener = () => {};
  p.context.__meta = { review: [{ path: 'peakShaving.gridImportLimitW', message: 'Zum Schutz gilt 1.000 W.' }] };
  vm.runInContext('initSettingsPage(); currentMeta = __meta; showOpenFields()', p.context);
  p.input.fire('input');
  assert.equal(vm.runInContext('confirmedFields.size', p.context), 1);
  // Beim Neuzeichnen muss die Bestätigung schon weg sein, sonst steht am Feld „Wird beim Speichern übernommen“.
  vm.runInContext('renderSettingsShell = () => { globalThis.__beimZeichnen = confirmedFields.size; }', p.context);
  discard.fire('click');
  assert.equal(p.context.__beimZeichnen, 0);
  await vm.runInContext('saveCurrentForm()', p.context);
  assert.equal('confirmFields' in p.sent.at(-1).body, false);
  // „Neu laden“ verwirft den Entwurf genauso.
  p.input.fire('input');
  vm.runInContext('loadConfigPayloadState(__payload)', p.context);
  assert.equal(vm.runInContext('confirmedFields.size', p.context), 0);
});

test('Import: nicht gespeicherte Regeln stehen in der Meldung', async () => {
  const p = page(200, { ok: true, persisted: false, notice: 'Die Regeln gelten nur bis zum Neustart.', config: {}, effectiveConfig: {}, meta: {} });
  await vm.runInContext("saveConfig({}, 'import')", p.context);
  assert.match(p.banner.textContent, /nur bis zum Neustart/);
  assert.match(p.banner.className, /error|warn/);
});

// R2-2-5: Ein Hinweis der Box zum Import ist kein Fehler. Er steht im Banner und in der Import-Meldung.
test('Import: Hinweis der Box steht in beiden Meldungen, als Hinweis und nicht als Fehler', async () => {
  const hint = 'In der Sicherung fehlt der Netz-Standard. Der Wert dieser Box bleibt: -50 W.';
  const run = async (answer) => {
    const p = page(200, { ok: true, config: {}, effectiveConfig: {}, meta: {}, ...answer });
    const importBanner = makeElement('div');
    p.inputs.set('importBanner', importBanner);
    Object.assign(p.context.window, { dvPrompt: async () => 'eingabe', dvConfirm: async () => true, dispatchEvent() {} });
    p.context.__file = { text: async () => JSON.stringify({ meterPollMs: 3000 }) };
    await vm.runInContext('importConfigFromFile(__file)', p.context);
    return { banner: p.banner, importBanner };
  };
  const mit = await run({ hint });
  assert.match(mit.banner.textContent, /^Konfiguration gespeichert\. In der Sicherung fehlt der Netz-Standard.*-50 W\.$/);
  assert.match(mit.banner.className, /warn/);
  assert.match(mit.importBanner.textContent, /^Config importiert.*Der Wert dieser Box bleibt: -50 W\.$/);
  assert.match(mit.importBanner.className, /warn/);
  const ohne = await run({});
  assert.match(ohne.importBanner.className, /success/);
  // Zusammen mit nicht gespeicherten Regeln bleibt es ein Fehler, der Hinweis steht trotzdem da.
  const beides = await run({ hint, persisted: false, notice: 'Die Regeln gelten nur bis zum Neustart.' });
  assert.match(beides.importBanner.textContent, /nur bis zum Neustart.*Netz-Standard/);
  assert.match(beides.importBanner.className, /error/);
});

test('Hinweis zu einem ganzen Abschnitt mit falschem Typ lässt sich bestätigen', async () => {
  for (const [section, fieldPath] of [['security', 'security.lanTrust'], ['gridConnection', 'gridConnection.limitKw'],
    ['peakShaving', 'peakShaving.gridImportLimitW'], ['feedInCap', 'feedInCap.mode']]) {
    const p = page(200, { ok: true, config: {}, effectiveConfig: {}, meta: {} });
    const row = makeElement('div');
    const input = makeElement('input');
    input.closest = () => row;
    p.inputs.set(vm.runInContext(`fieldId(${JSON.stringify(fieldPath)})`, p.context), input);
    p.context.__payload = { config: {}, effectiveConfig: {}, definition: { fields: [{ path: fieldPath, type: 'text', label: 'x' }], areas: [] },
      meta: { review: [{ path: section, message: `Abschnitt ${section} ist unlesbar.` }] } };
    vm.runInContext('loadConfigPayloadState(__payload); showOpenFields()', p.context);
    const note = row.children.find((c) => c.className.includes('config-field-open'));
    assert.ok(note, `${section}: Hinweis mit Knopf am ersten Feld des Abschnitts`);
    note.children.find((c) => c.type === 'button').listeners.click[0]();
    await vm.runInContext('saveConfig({}, "settings")', p.context);
    assert.deepEqual(p.sent[0].body.confirmFields, [section]);
  }
});

test('nach einer Token-Änderung kennt der Browser das neue Token, die Karte „Zugang“ wird neu geladen', async () => {
  const NEU = 'Ab7#kq2Lm9Pz4Rt8Vb3Nc6Hd1Fg5Js0Zz';
  const answer = (changedPaths) => ({ ok: true, changedPaths, config: { apiToken: '***' }, effectiveConfig: { apiToken: '***' }, meta: {} });
  const run = async (status, body, config) => {
    const p = page(status, body);
    const stored = [];
    const events = [];
    p.context.window.DVhubCommon.setStoredApiToken = (t) => stored.push(t);
    p.context.window.dispatchEvent = (e) => events.push(e.type);
    p.context.CustomEvent = class { constructor(type) { this.type = type; } };
    p.context.__config = config;
    await vm.runInContext('saveConfig(__config)', p.context);
    return { stored, events };
  };
  assert.deepEqual(await run(200, answer(['apiToken']), { apiToken: NEU }), { stored: [NEU], events: ['dvhub:token-changed'] });
  assert.deepEqual(await run(200, answer(['apiToken']), { apiToken: '' }), { stored: [''], events: ['dvhub:token-changed'] });
  // Geräte-Tausch (R2-2-3): Das Token der Box kam aus dem verschlüsselten Teil, in der Datei steht „***“. Der Browser
  // kennt das neue nicht und vergisst das alte, sonst zeigte „Zugang“ weiter ein ungültiges.
  assert.deepEqual(await run(200, answer(['apiToken']), { apiToken: '***' }), { stored: [''], events: ['dvhub:token-changed'] });
  assert.deepEqual(await run(200, answer(['apiToken']), {}), { stored: [''], events: ['dvhub:token-changed'] });
  // Unverändert zurückgeschickt, von der Box nicht übernommen oder abgelehnt: nichts merken.
  for (const [status, body, config] of [[200, answer(['meterPollMs']), { apiToken: '***' }], [200, answer([]), { apiToken: NEU }],
    [400, REJECT, { apiToken: NEU }]]) {
    assert.deepEqual(await run(status, body, config), { stored: [], events: [] });
  }
});

test('Geräte-Tausch: der Import sagt, dass dieser Browser das Token der alten Box noch nicht kennt', async () => {
  const run = async (changedPaths) => {
    const p = page(200, { ok: true, changedPaths, config: { apiToken: '***' }, effectiveConfig: { apiToken: '***' }, meta: {} });
    const banner = makeElement('div');
    p.inputs.set('importBanner', banner);
    Object.assign(p.context.window, { dvPrompt: async () => 'eingabe', dvConfirm: async () => true, dispatchEvent() {} });
    p.context.CustomEvent = class { constructor(type) { this.type = type; } };
    p.context.__file = { text: async () => JSON.stringify({ apiToken: '***', _encryptedSecrets: { paths: ['apiToken'] } }) };
    await vm.runInContext('importConfigFromFile(__file)', p.context);
    return banner;
  };
  const changed = await run(['apiToken']);
  assert.match(changed.textContent, /^Geräte-Tausch importiert.*API-Token dieser Box ist jetzt das der alten Box/);
  assert.match(changed.className, /success/);
  assert.doesNotMatch((await run(['meterPollMs'])).textContent, /API-Token/);
});

test('Karte „Zugang“ liest das Token nach der Änderung neu', () => {
  const listeners = {};
  const field = { value: '', dataset: {}, type: 'password' };
  let token = 'alt';
  const sandbox = {
    console,
    window: { DVhubCommon: { getStoredApiToken: () => token, apiFetch: () => new Promise(() => {}) }, addEventListener: (type, fn) => { listeners[type] = fn; } },
    document: { getElementById: (id) => (id === 'accessTokenField' ? field : null), querySelector: () => null, addEventListener() {} },
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(fs.readFileSync(new URL('../public/tools.js', import.meta.url), 'utf8'), sandbox);
  token = 'neu';
  listeners['dvhub:token-changed']();
  assert.equal(field.value, 'neu');
});
