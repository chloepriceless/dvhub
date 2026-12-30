// test/dashboard-schedule-save-guard.test.js — „Speichern“ im Zeitplan löscht
// keine Regeln, die die Seite nicht kennt (UI-1, 21.12.2026): gesperrt nach
// gescheitertem Laden, Rückfrage bei zwischenzeitlicher Änderung anderswo.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const APP = fs.readFileSync(new URL('../public/app.js', import.meta.url), 'utf8');
const rule = (id, start, end, value, extra = {}) => ({ id, enabled: true, target: 'gridSetpointW', start, end, value, ...extra });
const json = (status, body) => ({ ok: status < 400, status, json: async () => body });

function page({ get, post = () => json(200, { ok: true }), confirm } = {}) {
  const posts = [];
  const questions = [];
  const messages = [];
  const els = { controlMsg: { classList: { add() {}, remove() {}, toggle() {} }, set textContent(v) { messages.push(v); } }, saveScheduleBtn: { disabled: false } };
  const apiFetch = async (url, init = {}) => {
    if (init.method === 'POST') { posts.push({ url, body: JSON.parse(init.body) }); return post(url); }
    return get();
  };
  const window = { DVhubCommon: { apiFetch }, addEventListener() {}, location: { pathname: '/' } };
  if (confirm !== undefined) window.dvConfirm = async (text) => { questions.push(text); return confirm; };
  const sandbox = { console, Date, Math, Number, JSON, Intl, Set, Map, Promise, window, setInterval() {}, clearInterval() {}, setTimeout() {}, clearTimeout() {} };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(APP, sandbox);
  sandbox.document = { getElementById: (id) => els[id] || null, querySelector: () => null, querySelectorAll: () => [] };
  return { sandbox, posts, questions, messages, els };
}
const rulePosts = (p) => p.posts.filter((x) => x.url === '/api/schedule/rules');

test('gescheitertes Laden: ehrliche Meldung, Speichern gesperrt, nach erfolgreichem Laden wieder frei', async () => {
  const failures = [
    () => json(503, { ok: false, error: 'starting' }),
    () => { throw new Error('fetch failed'); },
    () => json(200, { ok: true }), // Antwort ohne Regelliste
  ];
  for (const fail of failures) {
    let get = fail;
    const p = page({ get: () => get() });
    await p.sandbox.loadScheduleDash();
    assert.match(p.messages.at(-1), /nicht geladen/);
    assert.equal(p.els.saveScheduleBtn.disabled, true);
    await p.sandbox.saveScheduleDash();
    assert.deepEqual(p.posts, []);
    assert.match(p.messages.at(-1), /^Nicht gespeichert/);
    get = () => json(200, { rules: [rule('a', '18:00', '20:00', -8000)], config: {} });
    await p.sandbox.loadScheduleDash();
    assert.equal(p.els.saveScheduleBtn.disabled, false);
    await p.sandbox.saveScheduleDash();
    assert.equal(rulePosts(p)[0].body.rules.length, 1);
  }
});

test('anderswo geänderte Regeln: Rückfrage nennt sie, ohne Zustimmung wird nichts ersetzt', async () => {
  for (const confirm of [undefined, false, true]) {
    const server = [rule('a', '18:00', '20:00', -8000)];
    const p = page({ get: () => json(200, { rules: server.map((r) => ({ ...r })), config: {} }), confirm });
    await p.sandbox.loadScheduleDash();
    server.push(rule('b', '06:00', '08:00', -5000));
    await p.sandbox.saveScheduleDash();
    assert.equal(rulePosts(p).length, confirm === true ? 1 : 0, String(confirm));
    if (confirm !== undefined) assert.match(p.questions[0], /06:00–08:00/);
    if (confirm !== true) assert.match(p.messages.at(-1), /^Nicht gespeichert.*anderswo/);
  }
});

test('Plan-Regeln und Laufzeit-Merker zählen nicht als fremde Änderung', async () => {
  const server = [rule('a', '18:00', '20:00', -8000)];
  const p = page({ get: () => json(200, { rules: server.map((r) => ({ ...r })), config: {} }), confirm: false });
  await p.sandbox.loadScheduleDash();
  server[0]._wasActive = true;
  server.push(rule('opt-1', '01:00', '01:15', 0, { source: 'forecast_optimizer' }), rule('sma-1', '02:00', '02:15', 0, { source: 'small_market_automation' }));
  await p.sandbox.saveScheduleDash();
  assert.equal(p.questions.length, 0);
  assert.equal(rulePosts(p).length, 1);
});

test('Stand vor dem Speichern nicht lesbar: nichts wird ersetzt', async () => {
  let ok = true;
  const p = page({ get: () => (ok ? json(200, { rules: [rule('a', '18:00', '20:00', -8000)], config: {} }) : json(503, {})) });
  await p.sandbox.loadScheduleDash();
  ok = false;
  await p.sandbox.saveScheduleDash();
  assert.deepEqual(p.posts, []);
  assert.match(p.messages.at(-1), /^Nicht gespeichert/);
});

test('Regeln mit Zielen ohne eigene Spalte (Mindest-SoC) überstehen das Speichern, eine gelöschte Zeile nimmt sie mit', async () => {
  const soc = { id: 'soc', enabled: true, target: 'minSocPct', start: '18:00', end: '20:00', value: 40, _wasActive: true };
  const solo = { ...soc, id: 'solo', enabled: false, start: '02:00', end: '04:00' };
  const p = page({ get: () => json(200, { rules: [rule('a', '18:00', '20:00', -8000), soc, solo], config: {} }) });
  await p.sandbox.loadScheduleDash();
  await p.sandbox.saveScheduleDash();
  const sent = () => rulePosts(p).at(-1).body.rules.filter((r) => r.target === 'minSocPct').sort((x, y) => x.id.localeCompare(y.id));
  const { _wasActive, ...clean } = soc;
  assert.deepEqual(sent(), [clean, { ...clean, id: 'solo', enabled: false, start: '02:00', end: '04:00' }]);
  assert.match(p.messages.at(-1), /2 weitere/);
  vm.runInContext("scheduleRowsState = scheduleRowsState.filter((s) => s.start !== '02:00')", p.sandbox);
  await p.sandbox.saveScheduleDash();
  assert.deepEqual(sent().map((r) => r.id), ['soc']);
});

test('auf der Box abgelaufene Regel: keine Rückfrage, sie bleibt aus und wird nicht wieder eingeschaltet', async () => {
  const soc = { id: 'soc', enabled: true, target: 'minSocPct', start: '18:00', end: '20:00', value: 40 };
  const load = async () => {
    const server = [rule('a', '18:00', '20:00', -8000), soc, rule('b', '21:00', '22:00', -3000)].map((r) => ({ ...r }));
    delete server[0].enabled; // fehlt = an
    const p = page({ get: () => json(200, { rules: server.map((r) => ({ ...r })), config: {} }), confirm: false });
    await p.sandbox.loadScheduleDash();
    server[0].enabled = false;
    server[1].enabled = false;
    return { p, server };
  };
  const state = (p) => Object.fromEntries(rulePosts(p)[0].body.rules.map((r) => [`${r.start} ${r.target}`, r.enabled]));
  let { p } = await load();
  await p.sandbox.saveScheduleDash();
  assert.equal(p.questions.length, 0);
  assert.deepEqual(state(p), { '18:00 gridSetpointW': false, '18:00 minSocPct': false, '21:00 gridSetpointW': true });
  // Selbst umgeschaltet oder auf ein anderes Fenster gelegt: der Bediener entscheidet.
  ({ p } = await load());
  vm.runInContext('scheduleRowsState[0].enabledTouched = true', p.sandbox);
  await p.sandbox.saveScheduleDash();
  assert.equal(state(p)['18:00 gridSetpointW'], true);
  ({ p } = await load());
  vm.runInContext("scheduleRowsState[0].start = '19:00'", p.sandbox);
  await p.sandbox.saveScheduleDash();
  assert.equal(state(p)['19:00 gridSetpointW'], true);
  // Auf der Box eingeschaltet oder zusätzlich geändert: weiter eine Rückfrage, sie nennt nur das.
  let server;
  ({ p, server } = await load());
  server[2].value = -100;
  await p.sandbox.saveScheduleDash();
  assert.equal(rulePosts(p).length, 0);
  assert.match(p.questions[0], /21:00–22:00/);
  assert.doesNotMatch(p.questions[0], /18:00/);
});

// Leitstand und App vergeben immer eine Kennung, fremde Programme an der offenen Schnittstelle müssen das nicht.
test('auf der Box abgeschaltete Regel ohne Kennung: Rückfrage statt stillem Einschalten', async () => {
  const { id: _, ...noId } = rule('', '18:00', '19:00', -5000);
  for (const [bare, confirm] of [[noId, false], [noId, true], [{ ...noId, id: '' }, false]]) {
    let server = [bare];
    const p = page({ get: () => json(200, { rules: server.map((r) => ({ ...r })), config: {} }), confirm });
    await p.sandbox.loadScheduleDash();
    server = [{ ...bare, enabled: false }];
    await p.sandbox.saveScheduleDash();
    assert.equal(p.questions.length, 1);
    assert.match(p.questions[0], /18:00–19:00/);
    assert.equal(rulePosts(p).length, confirm ? 1 : 0);
  }
});

test('Lade-Vorrang einer DC-Export-Regel übersteht das Speichern', async () => {
  const dc = { id: 'dc', enabled: true, target: 'dcExportMode', start: '11:00', end: '13:00', value: 1, chargeReserveW: 2500 };
  const p = page({ get: () => json(200, { rules: [dc], config: {} }) });
  await p.sandbox.loadScheduleDash();
  await p.sandbox.saveScheduleDash();
  assert.equal(rulePosts(p)[0].body.rules[0].chargeReserveW, 2500);
});

// Nur so viel DOM, wie der Zeilen-Editor braucht.
function fakeElement(tag) {
  return {
    tag, children: [], listeners: {}, textContent: '', classList: { add() {}, toggle() {} },
    appendChild(child) { this.children.push(child); return child; },
    addEventListener(type, fn) { this.listeners[type] = fn; },
    setAttribute() {}, scrollIntoView() {}, focus() {},
  };
}
const findAll = (el, pred) => [...(pred(el) ? [el] : []), ...el.children.flatMap((c) => findAll(c, pred))];

test('Zeile im Editor bearbeiten und „Übernehmen“: der Lade-Vorrang bleibt', async () => {
  const dc = { id: 'dc', enabled: true, target: 'dcExportMode', start: '11:00', end: '13:00', value: 1, chargeReserveW: 3000 };
  const p = page({ get: () => json(200, { rules: [dc], config: {} }) });
  await p.sandbox.loadScheduleDash();
  const host = fakeElement('div');
  p.els.schedEditorHost = host;
  p.sandbox.document.createElement = fakeElement;
  p.sandbox.openSlotEditor(0);
  findAll(host, (e) => e.className === 'sched-end')[0].value = '14:00';
  findAll(host, (e) => e.textContent === 'Übernehmen')[0].listeners.click();
  await p.sandbox.saveScheduleDash();
  const [sent] = rulePosts(p)[0].body.rules;
  assert.equal(sent.end, '14:00');
  assert.equal(sent.chargeReserveW, 3000);
});

// D1-2: Der Aus-Zustand gehört zur Regel, nicht zur Zeile.
// Ladestrom-Regeln speichert der Leitstand nur mit einem Standard (Tests am Ende).
const CHARGE_DEFAULT = { defaultChargeCurrentA: 100 };
const WINDOW_RULES = [
  rule('grid', '18:00', '22:00', -8000, { stopSocPct: 30 }),
  { id: 'charge', enabled: true, target: 'chargeCurrentA', start: '18:00', end: '22:00', value: 20 },
  { id: 'dc', enabled: true, target: 'dcExportMode', start: '18:00', end: '22:00', value: 1 },
];
const sentState = (p) => Object.fromEntries(rulePosts(p).at(-1).body.rules.map((r) => [r.target, r.enabled]));

for (const [name, offBeforeLoad] of [['nach dem Laden', false], ['vor dem Laden', true]]) {
  for (const off of ['gridSetpointW', 'chargeCurrentA', 'dcExportMode']) {
    test(`Box schaltet ${name} nur die Regel ${off} ab: die anderen Regeln des Fensters bleiben an`, async () => {
      const server = WINDOW_RULES.map((r) => ({ ...r }));
      const switchOff = () => { server.find((r) => r.target === off).enabled = false; };
      if (offBeforeLoad) switchOff();
      const p = page({ get: () => json(200, { rules: server.map((r) => ({ ...r })), config: CHARGE_DEFAULT }), confirm: false });
      await p.sandbox.loadScheduleDash();
      if (!offBeforeLoad) switchOff();
      await p.sandbox.saveScheduleDash();
      assert.equal(p.questions.length, 0);
      assert.deepEqual(sentState(p), Object.fromEntries(WINDOW_RULES.map((r) => [r.target, r.target !== off])));
    });
  }
}

test('eine abgeschaltete Regel: Zeile bleibt an, die Regel ist als „aus“ erkennbar, Umschalten gilt für alle', async () => {
  const server = [{ ...WINDOW_RULES[0], enabled: false }, WINDOW_RULES[1]];
  const p = page({ get: () => json(200, { rules: server.map((r) => ({ ...r })), config: CHARGE_DEFAULT }) });
  await p.sandbox.loadScheduleDash();
  const row = () => vm.runInContext('scheduleRowsState[0]', p.sandbox);
  assert.equal(row().enabled, true);
  assert.equal(p.sandbox.describeSlotControl(row()), 'Einspeisen 8.000 W (aus) · Laden 20 A · Stop-SoC 30% (aus)');
  // Eine abgeschaltete Netz-Regel bringt keinen Erlös.
  assert.equal(p.sandbox.estimateSlotEconomics({ ...row(), slotTs: 0, slotEndTs: 900000 }, [{ ts: 0, ct_kwh: 10 }]).eur, null);
  const toggle = (checked) => p.sandbox.handleRowEnabledToggle(row(), { checked }, { querySelector: () => null, dataset: {}, classList: { toggle() {} }, style: {} });
  await toggle(false);
  await p.sandbox.saveScheduleDash();
  assert.deepEqual(sentState(p), { gridSetpointW: false, chargeCurrentA: false });
  await toggle(true);
  assert.doesNotMatch(p.sandbox.describeSlotControl(row()), /\(aus\)/);
});

// R2-2-1: Wer eine von der Box abgeschaltete Regel im Editor ändert, will sie benutzen. Was er nicht anfasst, bleibt aus.
function editRow(p, changes, idx = 0) {
  const host = fakeElement('div');
  p.els.schedEditorHost = host;
  p.sandbox.document.createElement = fakeElement;
  p.sandbox.openSlotEditor(idx);
  for (const [className, value] of Object.entries(changes)) findAll(host, (e) => e.className === className)[0].value = value;
  findAll(host, (e) => e.textContent === 'Übernehmen')[0].listeners.click();
}

test('Editor: eine geänderte Regel gilt wieder, unberührte bleiben aus, ein verlegtes Fenster gilt für alle', async () => {
  const cases = [
    ['Stop-SoC gesenkt (gehört zur Netz-Regel)', { 'sched-stop-soc-val': '20' }, { gridSetpointW: true, chargeCurrentA: false }],
    ['Netz-Sollwert geändert', { 'sched-grid-val': '-5000' }, { gridSetpointW: true, chargeCurrentA: false }],
    ['Ladestrom geändert', { 'sched-charge-val': '25' }, { gridSetpointW: false, chargeCurrentA: true }],
    ['nichts geändert', {}, { gridSetpointW: false, chargeCurrentA: false }],
    ['Fenster verlegt', { 'sched-end': '23:00' }, { gridSetpointW: true, chargeCurrentA: true }],
  ];
  for (const [name, changes, expected] of cases) {
    const server = [{ ...WINDOW_RULES[0], enabled: false }, { ...WINDOW_RULES[1], enabled: false }, WINDOW_RULES[2]];
    const p = page({ get: () => json(200, { rules: server.map((r) => ({ ...r })), config: CHARGE_DEFAULT }) });
    await p.sandbox.loadScheduleDash();
    editRow(p, changes);
    // Die Zeile zeigt, was gespeichert wird.
    const shown = p.sandbox.describeSlotControl(vm.runInContext('scheduleRowsState[0]', p.sandbox));
    assert.equal(/W \(aus\)/.test(shown), !expected.gridSetpointW, `${name}: ${shown}`);
    assert.equal(/A \(aus\)/.test(shown), !expected.chargeCurrentA, `${name}: ${shown}`);
    await p.sandbox.saveScheduleDash();
    assert.deepEqual(sentState(p), { ...expected, dcExportMode: true }, name);
  }
});

test('Editor: eine ganz ausgeschaltete Zeile bleibt aus, bis der Bediener sie einschaltet', async () => {
  const p = page({ get: () => json(200, { rules: [{ ...WINDOW_RULES[0], enabled: false }], config: CHARGE_DEFAULT }) });
  await p.sandbox.loadScheduleDash();
  editRow(p, { 'sched-stop-soc-val': '20' });
  assert.equal(vm.runInContext('scheduleRowsState[0].enabled', p.sandbox), false);
  await p.sandbox.saveScheduleDash();
  assert.deepEqual(sentState(p), { gridSetpointW: false });
});

// R3-2-1: Die Seite war schon offen, als die Box abgeschaltet hat; sie erfährt es erst beim Speichern.
async function editThenSave(serverRules, changes, { idx = 0, off = ['grid'] } = {}) {
  const server = serverRules.map((r) => ({ ...r }));
  const p = page({ get: () => json(200, { rules: server.map((r) => ({ ...r })), config: CHARGE_DEFAULT }), confirm: false });
  await p.sandbox.loadScheduleDash();
  for (const id of off) server.find((r) => r.id === id).enabled = false;
  for (const change of [changes].flat()) editRow(p, change, idx);
  await p.sandbox.saveScheduleDash();
  assert.equal(p.questions.length, 0);
  return { p, server, rules: rulePosts(p).at(-1).body.rules };
}

test('Box schaltet nach dem Laden ab, Bediener ändert genau diese Regel: sie wird eingeschaltet gespeichert', async () => {
  for (const rows of [[WINDOW_RULES[0]], WINDOW_RULES]) {
    const { rules } = await editThenSave(rows, { 'sched-stop-soc-val': '20' });
    const grid = rules.find((r) => r.target === 'gridSetpointW');
    assert.equal(grid.stopSocPct, 20);
    assert.equal(grid.enabled, true);
  }
});

test('Box schaltet nach dem Laden ab, Bediener ändert nur die andere Regel oder eine andere Zeile: sie bleibt aus', async () => {
  let { p } = await editThenSave(WINDOW_RULES, { 'sched-charge-val': '25' });
  assert.deepEqual(sentState(p), { gridSetpointW: false, chargeCurrentA: true, dcExportMode: true });
  const { rules } = await editThenSave([WINDOW_RULES[0], rule('b', '06:00', '08:00', -3000)], { 'sched-grid-val': '-4000' }, { idx: 1 });
  assert.deepEqual(rules.map((r) => [r.start, r.value, r.enabled]), [['18:00', -8000, false], ['06:00', -4000, true]]);
  ({ p } = await editThenSave(WINDOW_RULES, {}));
  assert.equal(sentState(p).gridSetpointW, false, '„Übernehmen“ ohne Änderung');
});

test('Box schaltet nach dem Laden ab, Fenster verlegt (auch hin und zurück): alle Regeln der Zeile gelten, auch ohne eigene Spalte', async () => {
  const own = (id, target, value) => ({ id, enabled: true, target, start: '18:00', end: '22:00', value });
  const rows = [WINDOW_RULES[0], own('charge', 'chargeCurrentA', 20), own('dc', 'feedExcessDcPv', 1), own('soc', 'minSocPct', 40)];
  const allOn = { gridSetpointW: true, chargeCurrentA: true, feedExcessDcPv: true, minSocPct: true };
  for (const changes of [{ 'sched-end': '23:00' }, [{ 'sched-end': '23:00' }, { 'sched-end': '22:00' }]]) {
    const { p } = await editThenSave(rows, changes, { off: ['grid', 'dc', 'soc'] });
    assert.deepEqual(sentState(p), allOn);
  }
  // Schon beim Laden aus: dasselbe.
  const { p } = await editThenSave(rows.map((r) => ({ ...r, enabled: r.id === 'charge' })), { 'sched-end': '23:00' }, { off: [] });
  assert.deepEqual(sentState(p), allOn);
});

// Gegenlesen zu R3-2-1: Übernimmt die Seite beim Speichern den Stand „von der Box abgeschaltet“ und scheitert das Speichern danach,
// muss die Tabelle ihn zeigen. Sonst steht der Haken noch da, obwohl die Zeile intern aus ist und so gespeichert würde.
function fakeTable(p) {
  const el = (tag) => ({ ...fakeElement(tag), dataset: {}, style: {}, querySelector: () => null, querySelectorAll: () => [] });
  const tbody = el('tbody');
  Object.defineProperty(tbody, 'textContent', { get: () => '', set: () => { tbody.children.length = 0; } });
  p.els.scheduleRowsDash = tbody;
  p.sandbox.document.createElement = el;
  return () => tbody.children.map((tr) => findAll(tr, (e) => e.className === 'sched-row-enabled')[0].checked);
}

for (const [name, opts, message] of [
  ['anderswo geändert und nicht ersetzt', { elsewhere: true }, /anderswo geändert/],
  ['die Box nimmt die Regeln nicht an', { post: () => json(500, { ok: false, error: 'voll' }) }, /Regeln nicht gespeichert: voll/],
]) {
  test(`Speichern scheitert, nachdem die Box abgeschaltet hat (${name}): die Tabelle zeigt die Zeile als aus`, async () => {
    const server = [rule('a', '18:00', '20:00', -8000)];
    const p = page({ get: () => json(200, { rules: server.map((r) => ({ ...r })), config: CHARGE_DEFAULT }), confirm: false, post: opts.post });
    const checked = fakeTable(p);
    await p.sandbox.loadScheduleDash();
    assert.deepEqual(checked(), [true]);
    server[0].enabled = false;
    if (opts.elsewhere) server.push(rule('neu', '06:00', '08:00', -3000));
    await p.sandbox.saveScheduleDash();
    assert.match(p.messages.at(-1), message);
    assert.equal(vm.runInContext('scheduleRowsState[0].enabled', p.sandbox), false);
    assert.deepEqual(checked(), [false]);
  });
}

test('neu geladen (auch nach dem Speichern) zählt eine frühere Änderung nicht mehr: die Box entscheidet wieder', async () => {
  const { p, server } = await editThenSave(WINDOW_RULES, { 'sched-stop-soc-val': '20' });
  server[0].enabled = true;
  await p.sandbox.loadScheduleDash();
  server[0].enabled = false;
  await p.sandbox.saveScheduleDash();
  assert.equal(sentState(p).gridSetpointW, false);
});

// Nach einer Ladestrom-Regel schreibt DVhub nur den Standard zurück. Ohne ihn blieb der Akku nach „0 A bis 07:15“ gesperrt.
test('Ladestrom-Regel ohne Standard: nichts wird gespeichert, die Meldung sagt, was fehlt', async () => {
  const charge = (extra = {}) => ({ id: 'c', enabled: true, target: 'chargeCurrentA', start: '06:45', end: '07:15', value: 0, ...extra });
  for (const [name, rules, config, input, saved] of [
    ['kein Standard', [charge()], {}, '', false],
    ['Standard der Box', [charge()], { defaultChargeCurrentA: 60 }, '60', true],
    ['Standard gerade eingetragen', [charge()], {}, '60', true],
    ['Standard gerade gelöscht', [charge()], { defaultChargeCurrentA: 60 }, '', false],
    ['Regel ist aus', [charge({ enabled: false })], {}, '', true],
    ['nur Netz-Regel', [rule('a', '18:00', '20:00', -8000)], {}, '', true],
  ]) {
    const p = page({ get: () => json(200, { rules, config }) });
    p.els.defaultChargeCurrentInput = { value: '' };
    await p.sandbox.loadScheduleDash();
    p.els.defaultChargeCurrentInput.value = input;
    await p.sandbox.saveScheduleDash();
    assert.equal(rulePosts(p).length, saved ? 1 : 0, name);
    if (!saved) assert.match(p.messages.at(-1), /^Nicht gespeichert.*Standards.*Charge/, name);
  }
});

test('„Defaults speichern“ löscht den Ladestrom-Standard nicht, solange eine Ladestrom-Regel an ist', async () => {
  const rules = [{ id: 'c', enabled: true, target: 'chargeCurrentA', start: '06:45', end: '07:15', value: 0 }];
  for (const [list, saved] of [[rules, 0], [[], 1]]) {
    const p = page({ get: () => json(200, { rules: list, config: { defaultChargeCurrentA: 60 } }) });
    p.els.defaultChargeCurrentInput = { value: '' };
    await p.sandbox.loadScheduleDash();
    p.els.defaultChargeCurrentInput.value = '';
    await p.sandbox.saveScheduleDefaults();
    assert.equal(p.posts.length, saved);
    if (!saved) assert.match(p.messages.at(-1), /^Nicht gespeichert.*Charge/);
    // Es zählen die Regeln der Box, nicht die ungespeicherte Tabelle.
    if (!saved) {
      p.sandbox.collectScheduleRows = () => [];
      await p.sandbox.saveScheduleDefaults();
      assert.equal(p.posts.length, 0);
    }
  }
});

test('„Defaults speichern“: Regeln der Box nach gescheitertem Laden unbekannt, der Ladestrom-Standard bleibt', async () => {
  let ok = true;
  const p = page({ get: () => (ok ? json(200, { rules: [], config: { defaultChargeCurrentA: 60 } }) : json(503, {})) });
  p.els.defaultChargeCurrentInput = { value: '' };
  await p.sandbox.loadScheduleDash();
  ok = false;
  await p.sandbox.loadScheduleDash();
  p.els.defaultChargeCurrentInput.value = '';
  await p.sandbox.saveScheduleDefaults();
  assert.deepEqual(p.posts, []);
  assert.match(p.messages.at(-1), /^Nicht gespeichert.*„Laden“/);
});
