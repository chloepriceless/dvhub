// Prüfregeln und Einhängen von ui-1.1/zeitzonen.js (Zeitzonen-Tarife, Paket Z4) ohne Browser.
// Regeln wie der Sanitizer (crates/dvhub-config/src/sanitize.rs, sanitize_time_band; Fälle aus tests/zeitbaender.rs),
// Treffer wie TimeBand::matches (crates/dvhub-prices/src/time_bands.rs). Aufruf: node scripts/test-ui-zeitzonen.js
const fs = require('fs'), vm = require('vm'), path = require('path'), assert = require('assert');
// ZV_SRC: andere Fassung prüfen (Nachweis „vorher rot“, z. B. git show <commit>:ui-1.1/zeitzonen.js > datei).
const SRC = fs.readFileSync(process.env.ZV_SRC || path.join(__dirname, '../ui-1.1/zeitzonen.js'), 'utf8')
  // Editor für den Bedien-Test freilegen (nur hier; im Browser bleibt er im IIFE).
  .replace("if (typeof window !== 'undefined') window.DVhubZeitzonen = logic;",
    "logic._test = { buildEditor: buildEditor, flush: flush }; if (typeof window !== 'undefined') window.DVhubZeitzonen = logic;");

// Nachbau der Teile von settings.js, die zeitzonen.js umhüllt: Node verwirft timeBands beim Serialisieren.
const SETTINGS_STUB = `
let pricingPeriodsDraft = [];
let currentDraftConfig = { userEnergyPricing: {} };
let currentRawConfig = { userEnergyPricing: {} };
function serializePricingPeriods(periods = []) {
  return periods.map((p) => {
    const n = { id: p.id, mode: p.mode || 'fixed', fixedGrossImportCtKwh: p.fixedGrossImportCtKwh };
    for (const k of ['module3Windows', 'costs']) if (p[k] !== undefined) n[k] = p[k];
    return n;
  });
}
function validatePricingPeriods(periods = []) {
  const serialized = serializePricingPeriods(periods);
  return { valid: true, messages: [], periods: serialized };
}
function collectConfigFromForm() {
  const next = JSON.parse(JSON.stringify(currentDraftConfig));
  next.userEnergyPricing.periods = serializePricingPeriods(pricingPeriodsDraft);
  return next;
}
function updateSaveBar() { globalThis.saveBarCalls = (globalThis.saveBarCalls || 0) + 1; }
`;

// Kleinstes DOM für den Bedien-Test des Editors (Baum, Ereignisse, einfache Selektoren).
class FakeNode {
  constructor(tag, doc) { Object.assign(this, { tagName: String(tag).toUpperCase(), doc, children: [], parentNode: null, dataset: {}, style: {}, listeners: {}, attrs: {}, className: '', value: '', hidden: false, disabled: false, _text: '' }); }
  get textContent() { return this._text + this.children.map((c) => c.textContent).join(''); }
  set textContent(v) { this.children.forEach((c) => { c.parentNode = null; }); this.children = []; this._text = v == null ? '' : String(v); }
  appendChild(c) { return this.insertBefore(c, null); }
  insertBefore(c, ref) {
    if (c.parentNode) c.parentNode.removeChild(c);
    const i = ref ? this.children.indexOf(ref) : -1;
    if (i < 0) this.children.push(c); else this.children.splice(i, 0, c);
    c.parentNode = this; c._removed = false; return c;
  }
  removeChild(c) { this.children.splice(this.children.indexOf(c), 1); c.parentNode = null; c._removed = true; return c; }
  // Wie im Browser: ein entfernter Teilbaum ist nicht mehr im Dokument, seine Kinder behalten aber ihren parentNode.
  get isConnected() { let e = this; while (e.parentNode) e = e.parentNode; return !e._removed; }
  replaceChild(n, o) { this.insertBefore(n, o); return this.removeChild(o); }
  get firstChild() { return this.children[0] || null; }
  get nextSibling() { const p = this.parentNode; return p ? p.children[p.children.indexOf(this) + 1] || null : null; }
  addEventListener(t, f) { (this.listeners[t] = this.listeners[t] || []).push(f); }
  fire(t) { (this.listeners[t] || []).forEach((f) => f({ target: this })); }
  setAttribute(k, v) { this.attrs[k] = String(v); }
  focus() { this.doc.activeElement = this; }
  contains(x) { for (let e = x; e; e = e.parentNode) if (e === this) return true; return false; }
  all() { return this.children.flatMap((c) => [c, ...c.all()]); }
  matches(sel) {
    const m = /^([a-z]*)((?:\.[\w-]+)*)(?:\[data-([\w-]+)="([^"]*)"\])?$/.exec(sel);
    if (!m) throw new Error('Selektor nicht nachgebaut: ' + sel);
    const ds = m[3] ? m[3].replace(/-(\w)/g, (_, c) => c.toUpperCase()) : null;
    return (!m[1] || this.tagName === m[1].toUpperCase())
      && m[2].split('.').filter(Boolean).every((c) => this.className.split(' ').includes(c))
      && (!ds || this.dataset[ds] === m[4]);
  }
  querySelectorAll(sel) { return this.all().filter((e) => e.matches(sel)); }
  querySelector(sel) { return this.querySelectorAll(sel)[0] || null; }
}

function context(withSettings) {
  const document = {
    readyState: 'complete', getElementById: () => null, querySelector: () => null, querySelectorAll: () => [],
    addEventListener() {}, activeElement: null
  };
  document.createElement = (t) => new FakeNode(t, document);
  document.createTextNode = (t) => { const n = new FakeNode('#text', document); n._text = String(t); return n; };
  document.body = new FakeNode('body', document);
  const ctx = { document, MutationObserver: class { observe() {} }, requestAnimationFrame() {}, setTimeout, console };
  ctx.window = ctx;
  vm.createContext(ctx);
  if (withSettings) vm.runInContext(SETTINGS_STUB, ctx);
  vm.runInContext(SRC, ctx);
  return ctx;
}

// Werte aus dem vm-Kontext haben fremde Prototypen: für deepStrictEqual über JSON angleichen.
const J = (x) => (x === undefined ? x : JSON.parse(JSON.stringify(x)));
const eq = (a, b, m) => assert.deepStrictEqual(J(a), J(b), m);
const T = [];
const test = (n, f) => T.push([n, f]);
const Z = context(false).DVhubZeitzonen;
const heat = () => [
  { id: 'n1', label: 'Niedrig', start: '02:00', end: '06:00', priceCtKwh: 25.91 },
  { id: 'n2', label: 'Niedrig', start: '12:00', end: '16:00', priceCtKwh: 25.91 },
  { id: 'h1', label: 'Hoch', start: '18:00', end: '21:00', priceCtKwh: 37.91 }
];

test('ct mit Komma oder Punkt, Fehleingaben als null', () => {
  assert.strictEqual(Z.parseCt('25,91'), 25.91);
  assert.strictEqual(Z.parseCt(' 25.91 '), 25.91);
  assert.strictEqual(Z.parseCt('-1,2'), -1.2);
  assert.strictEqual(Z.parseCt('30'), 30);
  assert.strictEqual(Z.parseCt(''), '');
  for (const bad of ['abc', '25,9,1', '1.234,5', '12ct', '--1', '2 5,91', '25, 91']) assert.strictEqual(Z.parseCt(bad), null, bad);
});

test('gültige Bänder ohne Fehler, Heat-Vorlage nur Zeiten und Namen', () => {
  for (const b of heat()) eq(Z.checkBand(b), { errors: [], warnings: [], timeOk: true });
  const p = Z.presetBands('heat');
  eq(p.map((b) => [b.label, b.start, b.end, b.priceCtKwh]),
    [['Niedrig', '02:00', '06:00', ''], ['Niedrig', '12:00', '16:00', ''], ['Hoch', '18:00', '21:00', '']]);
  assert.strictEqual(new Set(p.map((b) => b.id)).size, 3);
  eq(Z.presetBands('go').map((b) => [b.label, b.start, b.end]), [['Go', '00:00', '05:00']]);
  eq(Z.presetBands('own'), []);
  // Vorlage ohne Preise lässt sich nicht speichern, die Zeiten zeigt die Leiste aber schon.
  const c = Z.checkBands(p);
  assert.strictEqual(c.ok, false);
  assert.ok(c.perBand.every((r) => r.timeOk && /Preis fehlt/.test(r.errors[0])));
  assert.strictEqual(Z.checkBand({ start: '02:00', end: '02:00', priceCtKwh: '' }).timeOk, false);
});

test('Fehlerfälle wie der Sanitizer (tests/zeitbaender.rs)', () => {
  const cases = [
    'kein Objekt',
    { start: '2:00', end: '06:00', priceCtKwh: 1 },
    { start: '24:00', end: '06:00', priceCtKwh: 1 },
    { start: '02:00', end: '25:00', priceCtKwh: 1 },
    { start: '02:00', end: '02:00', priceCtKwh: 1 },
    { start: '02:00', end: '06:00' },
    { start: '02:00', end: '06:00', priceCtKwh: '' },
    { start: '02:00', end: '06:00', priceCtKwh: '25,91' },
    { start: '02:00', end: '06:00', priceCtKwh: false },
    { start: '02:00', end: '06:00', priceCtKwh: true },
    { start: '02:00', end: '06:00', priceCtKwh: [] },
    { start: '02:00', end: '06:00', priceCtKwh: '   ' },
    { start: '02:05', end: '06:00', priceCtKwh: 1 },
    { start: '02:00', end: '06:10', priceCtKwh: 1 },
    { start: '02:00', end: '06:00', priceCtKwh: 1, days: [] },
    { start: '02:00', end: '06:00', priceCtKwh: 1, days: [0] },
    { start: '02:00', end: '06:00', priceCtKwh: 1, days: ['mo'] },
    { start: '02:00', end: '06:00', priceCtKwh: 1, months: [13] },
    { start: '02:00', end: '06:00', priceCtKwh: 1, months: [1.5] },
    { start: '02:00', end: '06:00', priceCtKwh: 1, months: '1' }
  ];
  for (const c of cases) assert.ok(Z.checkBand(c).errors.length >= 1, JSON.stringify(c));
  // Erlaubt: über Mitternacht, Ende 24:00, Preis als Zahl-Text mit Punkt, negativ.
  for (const ok of [{ start: '22:00', end: '24:00', priceCtKwh: '21.5', days: [7, 5, 5], months: [12, 1] },
    { start: '21:00', end: '02:00', priceCtKwh: -1.2 }, { start: '00:00', end: '24:00', priceCtKwh: 0 }]) {
    eq(Z.checkBand(ok).errors, [], JSON.stringify(ok));
  }
});

test('über 99 ct warnt, sperrt aber nicht; mehr als 24 Bänder sperrt', () => {
  assert.strictEqual(Z.checkBand({ start: '10:00', end: '11:00', priceCtKwh: 120 }).warnings.length, 1);
  assert.strictEqual(Z.checkBand({ start: '10:00', end: '11:00', priceCtKwh: 99 }).warnings.length, 0);
  assert.strictEqual(Z.checkBands([{ start: '10:00', end: '11:00', priceCtKwh: 120 }]).ok, true);
  const many = Array.from({ length: 25 }, (_, i) => ({ id: 'b' + i, start: '00:00', end: '00:15', priceCtKwh: i }));
  const c = Z.checkBands(many);
  assert.strictEqual(c.ok, false);
  assert.match(c.general[0], /höchstens 24/);
});

test('Heat: alle 96 Viertelstunden, Grenzen genau', () => {
  const b = heat();
  const s = Z.daySlots(b, [true, true, true], 1, 1, 7, 1);
  const at = (h, m) => s[(h * 60 + m) / 15].owner;
  assert.strictEqual(at(1, 45), -1);
  assert.strictEqual(at(2, 0), 0);
  assert.strictEqual(at(5, 45), 0);
  assert.strictEqual(at(6, 0), -1, '06:00 Standard');
  assert.strictEqual(at(12, 0), 1);
  assert.strictEqual(at(18, 0), 2);
  assert.strictEqual(at(20, 45), 2);
  assert.strictEqual(at(21, 0), -1, '21:00 Standard');
  assert.strictEqual(s.filter((x) => x.owner === 0).length + s.filter((x) => x.owner === 1).length, 32);
  assert.strictEqual(s.filter((x) => x.owner === 2).length, 12);
  assert.ok(s.every((x) => x.also.length === 0));
});

test('Überlappung: erstes Band gewinnt, sichtbar als Warnung; ganz verdeckt = nie verwendet', () => {
  const b = heat().concat([{ id: 'x', label: 'Mittag', start: '11:00', end: '13:00', priceCtKwh: 20 },
    { id: 'y', label: 'Doppelt', start: '02:00', end: '03:00', priceCtKwh: 1 }]);
  const s = Z.daySlots(b, b.map(() => true), 1, 1, 7, 1);
  assert.strictEqual(s[48].owner, 1, '12:00 Niedrig (steht oben)');
  eq(s[48].also, [3]);
  assert.strictEqual(s[44].owner, 3, '11:00 nur Mittag');
  const c = Z.checkBands(b);
  assert.strictEqual(c.ok, true, 'Überlappung sperrt nicht');
  assert.match(c.perBand[3].warnings[0], /überschneidet sich mit Zeitzone 2/);
  assert.match(c.perBand[4].warnings[0], /nie verwendet/);
  eq(c.perBand[0].warnings, []);
});

test('Wochentage über Mitternacht: es zählt der Tag des Beginns', () => {
  const b = [{ id: 'fr', start: '22:00', end: '02:00', priceCtKwh: 10, days: [5] }];
  const sa = Z.dayInfo('2027-01-16'); // Samstag
  eq([sa.wd, sa.wdPrev, sa.mo], [6, 5, 1]);
  const s = Z.daySlots(b, [true], sa.wd, sa.mo, sa.wdPrev, sa.moPrev);
  assert.strictEqual(s[4].owner, 0, 'Sa 01:00 gehört zu Fr 22:00');
  assert.strictEqual(s[88].owner, -1, 'Sa 22:00 nicht');
  const fr = Z.dayInfo('2027-01-15');
  assert.strictEqual(Z.daySlots(b, [true], fr.wd, fr.mo, fr.wdPrev, fr.moPrev)[88].owner, 0);
  assert.strictEqual(Z.summaryOf({ days: [1, 2, 3, 4, 5] }), 'Mo–Fr');
  assert.strictEqual(Z.summaryOf({ days: [1, 3], months: [1, 2, 3] }), 'Mo, Mi · Jan–Mär');
  assert.strictEqual(Z.summaryOf({}), 'täglich');
});

test('Monatswechsel: Band über Mitternacht aus dem Vormonat zählt nicht (Prüfung am Ersten)', () => {
  const b = [{ id: 'a', start: '22:00', end: '02:00', priceCtKwh: 10, months: [1] },
    { id: 'b', start: '00:00', end: '02:00', priceCtKwh: 11, months: [1] }];
  const c = Z.checkBands(b);
  assert.ok(!c.perBand[1].warnings.some((w) => /nie verwendet/.test(w)), c.perBand[1].warnings.join());
  assert.match(c.perBand[1].warnings[0], /überschneidet sich mit Zeitzone 1/);
  const j1 = Z.dayInfo('2027-01-01');
  eq([j1.mo, j1.moPrev], [1, 12]);
  assert.strictEqual(Z.daySlots(b, [true, true], j1.wd, j1.mo, j1.wdPrev, j1.moPrev)[0].owner, 1, '01.01. 00:00 gehört b');
});

test('§14a Modul 3: Fenster wie der Auflöser, Zeitraum erbt und überschreibt', () => {
  const std = { usesParagraph14aModule3: true, module3Windows: {
    window1: { enabled: true, label: 'NT', start: '2:00', end: '03:00', priceCtKwh: 5 },
    window2: { enabled: false, label: 'HT', start: '17:00', end: '22:00', priceCtKwh: 40 },
    window3: { enabled: true, label: '', start: '22:00', end: '01:00', priceCtKwh: '' } } };
  // Leerer Preis zählt wie im Auflöser (js::number) als 0 ct; Bezeichnung fehlt → Schlüssel.
  eq(Z.m3Windows(std), [{ label: 'NT', start: 120, end: 180, price: 5 }, { label: 'window3', start: 1320, end: 60, price: 0 }]);
  eq(Z.m3Windows({ usesParagraph14aModule3: true, module3Windows: { w: { enabled: true, start: '02:00', end: '03:00', priceCtKwh: 'x' } } }), []);
  assert.deepStrictEqual(J(Z.m3Windows({ ...std, usesParagraph14aModule3: false })), []);
  const merged = Z.mergedModule3(std, { module3Windows: { window2: { enabled: true } } });
  eq(Z.m3Windows(merged).map((w) => w.label), ['NT', 'HT', 'window3']);
  eq(Z.m3Windows(Z.mergedModule3(std, { usesParagraph14aModule3: false })), []);
  assert.ok(Z.m3Hits({ start: 1320, end: 60 }, 30) && !Z.m3Hits({ start: 120, end: 120 }, 120));
});

test('Leitstand: Zeiten in der Zeitzone der Anlage, nicht des Browsers', () => {
  const now = Date.parse('2027-01-15T01:30:00Z'); // Berlin 02:30
  const z = Z.zoned(now, 'Europe/Berlin');
  eq([z.date, z.h, z.mi, z.wd], ['2027-01-15', 2, 30, 5]);
  assert.strictEqual(Z.fmtWhen('2027-01-15T02:00:00Z', now, 'Europe/Berlin'), '03:00');
  assert.strictEqual(Z.fmtWhen('2027-01-16T01:00:00Z', now, 'Europe/Berlin'), 'morgen 02:00');
  assert.strictEqual(Z.fmtWhen('2027-01-17T17:00:00Z', now, 'Europe/Berlin'), 'So 17.01. 18:00');
  // Umstellung auf Sommerzeit: 28.03.2027 01:00Z = 03:00 CEST
  assert.strictEqual(Z.fmtWhen('2027-03-28T01:00:00Z', Date.parse('2027-03-27T22:00:00Z'), 'Europe/Berlin'), 'morgen 03:00');
});

test('Speichern über settings.js: timeBands bleiben im Zeitraum, Komma-Preis als Zahl, ohne Festpreis weg', () => {
  const ctx = context(true);
  vm.runInContext(`pricingPeriodsDraft = [
    { id: 'heat', mode: 'fixed', fixedGrossImportCtKwh: 32.92, timeBands: [{ id: 'n1', label: 'Niedrig', start: '02:00', end: '06:00', priceCtKwh: '25,91' }] },
    { id: 'dyn', mode: 'dynamic', timeBands: [{ id: 'a', start: '02:00', end: '06:00', priceCtKwh: 1 }] },
    { id: 'ohne', mode: 'fixed', fixedGrossImportCtKwh: 30 }
  ];
  currentDraftConfig = { userEnergyPricing: { mode: 'fixed', fixedGrossImportCtKwh: 30,
    timeBands: [{ id: 'go', label: 'Go', start: '00:00', end: '05:00', priceCtKwh: '22,5', days: [1, 2] }] } };`, ctx);
  const next = vm.runInContext('collectConfigFromForm()', ctx);
  const u = next.userEnergyPricing;
  eq(u.periods[0].timeBands, [{ id: 'n1', label: 'Niedrig', start: '02:00', end: '06:00', priceCtKwh: 25.91 }]);
  assert.strictEqual(u.periods[1].timeBands, undefined, 'nur im Modus fest');
  assert.strictEqual('timeBands' in u.periods[2], false, 'kein Feld, wo keins war');
  eq(u.timeBands, [{ id: 'go', label: 'Go', start: '00:00', end: '05:00', priceCtKwh: 22.5, days: [1, 2] }]);
  assert.strictEqual(vm.runInContext('validatePricingPeriods(pricingPeriodsDraft).valid', ctx), true);
  // Standard-Tarif dynamisch: Bänder fallen weg.
  vm.runInContext(`currentDraftConfig.userEnergyPricing.mode = 'dynamic'`, ctx);
  assert.strictEqual(vm.runInContext('collectConfigFromForm()', ctx).userEnergyPricing.timeBands, undefined);
});

test('Zeitraum mit Bändern und Kosten: Schlüssel in der Reihenfolge des Sanitizers', () => {
  const ctx = context(true);
  vm.runInContext(`pricingPeriodsDraft = [{ id: 'h', mode: 'fixed', fixedGrossImportCtKwh: 30, module3Windows: {}, costs: { pvCtKwh: 1 },
    timeBands: [{ id: 'n1', label: 'N', start: '02:00', end: '06:00', priceCtKwh: 25 }] }];`, ctx);
  const out = vm.runInContext('serializePricingPeriods(pricingPeriodsDraft)', ctx);
  eq(Object.keys(out[0]), ['id', 'mode', 'fixedGrossImportCtKwh', 'module3Windows', 'timeBands', 'costs']);
});

test('Preis tippen, dann sofort „+ Zeitzone“: der neue Preis bleibt (Sammelreview zu bd227317)', async () => {
  const ctx = context(false);
  const T2 = ctx.DVhubZeitzonen._test;
  let bands = [{ id: 'a', label: 'Niedrig', start: '02:00', end: '06:00', priceCtKwh: 10 }];
  const c = { key: 'x', getBands: () => bands, setBands: (l) => { bands = l; }, basePrice: () => 30 };
  const host = ctx.document.createElement('div');
  host.appendChild(T2.buildEditor(c));
  const price = host.querySelector('[data-zv-key="0-price"]');
  price.value = '20';
  price.fire('input');
  price.fire('change'); // Feld wird durch den Klick verlassen; Neuzeichnen wartet bis nach dem Klick
  host.querySelector('button.zv-add').fire('click');
  await new Promise((r) => setTimeout(r, 20));
  T2.flush();
  eq(bands.map((b) => b.priceCtKwh), [20, '']);
  eq(host.querySelectorAll('input.zv-price').map((x) => x.value), ['20', '']);
});

test('Vorlage wählen, während ein Neuzeichnen ansteht: nach „Ersetzen“ zeigt der Editor die Vorlage, altes Feld überschreibt sie nicht (Codex 20261216 P2)', async () => {
  const ctx = context(false);
  const T2 = ctx.DVhubZeitzonen._test;
  let answer;
  ctx.dvConfirm = () => new Promise((r) => { answer = r; });
  let bands = [{ id: 'a', label: 'Niedrig', start: '02:00', end: '06:00', priceCtKwh: 10 }];
  const c = { key: 'x', getBands: () => bands, setBands: (l) => { bands = l; }, basePrice: () => 30 };
  const host = ctx.document.createElement('div');
  host.appendChild(T2.buildEditor(c));
  const price = host.querySelector('[data-zv-key="0-price"]');
  price.value = '20';
  price.fire('input');
  price.fire('change'); // Neuzeichnen steht an
  const sel = host.querySelector('select.zv-preset-select');
  sel.value = 'heat';
  sel.fire('change'); // Rückfrage offen
  await new Promise((r) => setTimeout(r, 20));
  T2.flush(); // Editor wird währenddessen ersetzt
  answer(true);
  await new Promise((r) => setTimeout(r, 20));
  T2.flush();
  assert.strictEqual(bands.length, 3);
  eq(host.querySelectorAll('input.zv-price').map((x) => x.value), ['', '', '']);
  // Sichtbares Feld ändern: die Vorlage bleibt dreiteilig.
  const p0 = host.querySelector('[data-zv-key="0-price"]');
  p0.value = '25,91';
  p0.fire('input');
  p0.fire('change');
  await new Promise((r) => setTimeout(r, 20));
  T2.flush();
  assert.strictEqual(bands.length, 3);
  eq(bands.map((b) => b.priceCtKwh), [25.91, '', '']);
});

test('Seite wird neu aufgebaut, während die Rückfrage zur Vorlage offen ist: „Ersetzen“ zeichnet den sichtbaren Editor (Review 17.12.)', async () => {
  // settings.js leert beim Neuzeichnen den ganzen Bereich (z. B. Cmd+S bei offener Rückfrage). Der alte Editor
  // hängt dann weiter an seinem abgelösten Block, sein parentNode ist also nicht null.
  const ctx = context(false);
  const T2 = ctx.DVhubZeitzonen._test;
  let answer;
  ctx.dvConfirm = () => new Promise((r) => { answer = r; });
  let bands = [{ id: 'a', label: 'Alt', start: '02:00', end: '06:00', priceCtKwh: 10 }];
  const c = { key: 'x', getBands: () => bands, setBands: (l) => { bands = l; }, basePrice: () => 30 };
  const host = ctx.document.createElement('div');
  const block = ctx.document.createElement('div');
  host.appendChild(block);
  block.appendChild(T2.buildEditor(c));
  const sel = host.querySelector('select.zv-preset-select');
  sel.value = 'heat';
  sel.fire('change'); // Rückfrage offen
  await new Promise((r) => setTimeout(r, 20));
  host.removeChild(block); // Neuaufbau der Seite
  const fresh = ctx.document.createElement('div');
  host.appendChild(fresh);
  fresh.appendChild(T2.buildEditor(c));
  answer(true);
  await new Promise((r) => setTimeout(r, 20));
  T2.flush();
  assert.strictEqual(bands.length, 3);
  eq(host.querySelectorAll('input.zv-price').map((x) => x.value), ['', '', '']);
  // Im sichtbaren Editor tippen: die Vorlage bleibt dreiteilig.
  const p0 = host.querySelector('[data-zv-key="0-price"]');
  p0.value = '25,91';
  p0.fire('input');
  p0.fire('change');
  await new Promise((r) => setTimeout(r, 20));
  T2.flush();
  eq(bands.map((b) => b.priceCtKwh), [25.91, '', '']);
});

test('Speichern gesperrt bei Fehlern, mit deutlicher Meldung je Zeitzone', () => {
  const ctx = context(true);
  vm.runInContext(`pricingPeriodsDraft = [
    { id: 'heat', label: 'Octopus Heat', mode: 'fixed', fixedGrossImportCtKwh: 32.92, timeBands: [
      { id: 'n1', label: 'Niedrig', start: '02:00', end: '06:00', priceCtKwh: '' },
      { id: 'n2', label: 'Hoch', start: '18:00', end: '18:00', priceCtKwh: '3x' }] }];
  currentDraftConfig = { userEnergyPricing: { mode: 'fixed', fixedGrossImportCtKwh: null,
    timeBands: [{ id: 'go', label: 'Go', start: '00:00', end: '05:00', priceCtKwh: 22 }] } };`, ctx);
  const r = vm.runInContext('validatePricingPeriods(pricingPeriodsDraft)', ctx);
  assert.strictEqual(r.valid, false);
  const all = r.messages.join('\n');
  assert.match(all, /Zeitraum „Octopus Heat“, Zeitzone 1 „Niedrig“: Preis fehlt/);
  assert.match(all, /Zeitzone 2 „Hoch“: Beginn und Ende sind gleich/);
  assert.match(all, /Zeitzone 2 „Hoch“: Preis „3x“ ist keine Zahl/);
  assert.match(all, /Standard-Tarif: Fester Bruttopreis fehlt/);
  // Ohne Bänder bleibt das Ergebnis von settings.js unverändert.
  const ok = vm.runInContext(`(pricingPeriodsDraft = [{ id: 'p', mode: 'fixed', fixedGrossImportCtKwh: 30 }],
    currentDraftConfig = { userEnergyPricing: { mode: 'fixed', fixedGrossImportCtKwh: 30 } }, validatePricingPeriods(pricingPeriodsDraft))`, ctx);
  eq(JSON.parse(JSON.stringify(ok)), { valid: true, messages: [], periods: [{ id: 'p', mode: 'fixed', fixedGrossImportCtKwh: 30 }] });
});

test('Standardpreis mit Zeitzonen: negativ gesperrt (Feldgrenze min 0), Bandpreise dürfen negativ sein (Codex dev/1.1 P3)', () => {
  const ctx = context(true);
  vm.runInContext(`pricingPeriodsDraft = [];
  currentDraftConfig = { userEnergyPricing: { mode: 'fixed', fixedGrossImportCtKwh: -5,
    timeBands: [{ id: 'go', label: 'Go', start: '00:00', end: '05:00', priceCtKwh: -2 }] } };`, ctx);
  const r = vm.runInContext('validatePricingPeriods(pricingPeriodsDraft)', ctx);
  assert.strictEqual(r.valid, false);
  assert.match(r.messages.join('\n'), /Standard-Tarif: Fester Bruttopreis darf nicht negativ sein/);
  assert.doesNotMatch(r.messages.join('\n'), /Zeitzone 1/);
  // Als Text (wie aus dem Feld) ebenso; 0 und ein negativer Bandpreis sind erlaubt.
  vm.runInContext(`currentDraftConfig.userEnergyPricing.fixedGrossImportCtKwh = '-0.5'`, ctx);
  assert.strictEqual(vm.runInContext('validatePricingPeriods(pricingPeriodsDraft).valid', ctx), false);
  vm.runInContext(`currentDraftConfig.userEnergyPricing.fixedGrossImportCtKwh = 0`, ctx);
  assert.strictEqual(vm.runInContext('validatePricingPeriods(pricingPeriodsDraft).valid', ctx), true);
  // Zeitraum: Festpreis hat dort keine Untergrenze, bleibt unberührt.
  vm.runInContext(`pricingPeriodsDraft = [{ id: 'p', mode: 'fixed', fixedGrossImportCtKwh: -1,
    timeBands: [{ id: 'n', start: '02:00', end: '06:00', priceCtKwh: -3 }] }]`, ctx);
  assert.strictEqual(vm.runInContext('validatePricingPeriods(pricingPeriodsDraft).valid', ctx), true);
});

(async () => {
  let bad = 0;
  for (const [n, f] of T) {
    try { await f(); console.log('ok', n); } catch (e) { bad++; console.log('ROT', n, '|', e.message.split('\n').slice(0, 6).join(' / ')); }
  }
  process.exit(bad ? 1 : 0);
})();
