// test/leitstand-auswahl-morgen.test.js — Auswahl in der Preiskurve für morgen wird keine Regel, die schon heute läuft.
// Zeitplan-Regeln kennen nur die Uhrzeit (Prüfung 30.12.2026).

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

process.env.TZ = 'Europe/Berlin';
const H = 3600000;
const at = (day, h, m = 0) => new Date(2026, 11, day, h, m).getTime();

function chart(now, step = H, first = at(30, 0), last = at(32, 0)) {
  const el = () => ({ hidden: false, disabled: false, textContent: '', classList: { add() {}, remove() {}, toggle() {}, contains: () => false } });
  const els = { chartScheduleCallout: el(), chartSelectionSummary: el(), chartSelectionDetail: el(), createSelectionScheduleBtn: el(), controlMsg: el() };
  class FixedDate extends Date {
    constructor(...a) { super(...(a.length ? a : [now])); }
    static now() { return now; }
  }
  const sandbox = {
    console, Date: FixedDate, Math, Number, JSON, Intl, Set, Map, Promise,
    window: { DVhubCommon: { apiFetch: async () => ({ ok: false, json: async () => ({}) }) }, addEventListener() {}, setInterval() {}, clearInterval() {} },
    setInterval() {}, clearInterval() {}, setTimeout() {}, clearTimeout() {}, cancelAnimationFrame() {}, requestAnimationFrame() {},
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(fs.readFileSync(new URL('../public/app.js', import.meta.url), 'utf8'), sandbox, { filename: 'app.js' });
  sandbox.document = { getElementById: (id) => els[id] || null, querySelector: () => null, querySelectorAll: () => [] };
  const rows = [];
  sandbox.addScheduleRow = (r) => rows.push(`${r.start}-${r.end}`);
  const data = [];
  for (let ts = first; ts < last; ts += step) data.push({ ts, ct_kwh: 10 });
  const pick = (...ts) => {
    sandbox.setChartSelection(data, ts.map((t) => data.findIndex((r) => r.ts === t)));
    sandbox.createScheduleRowsFromChartSelection();
    return rows.splice(0);
  };
  return { els, pick };
}

test('morgen 19 Uhr, heute 15 Uhr: keine Regel, der Grund steht neben dem Knopf', () => {
  const c = chart(at(30, 15));
  assert.deepEqual(c.pick(at(31, 19)), []);
  assert.match(c.els.chartSelectionDetail.textContent, /würde schon früher laufen/);
  assert.match(c.els.controlMsg.textContent, /würde schon früher laufen/);
  assert.equal(c.els.createSelectionScheduleBtn.disabled, true);
});

test('auch wenn das Fenster heute gerade läuft oder nur ein Teil noch kommt', () => {
  assert.deepEqual(chart(at(30, 19, 30)).pick(at(31, 19)), []);
  assert.deepEqual(chart(at(30, 15)).pick(at(31, 14), at(31, 15)), []);
});

test('erlaubt: heute, und morgen, wenn die Uhrzeit heute vorbei ist', () => {
  assert.deepEqual(chart(at(30, 15)).pick(at(30, 19)), ['19:00-20:00']);
  const c = chart(at(30, 15));
  assert.deepEqual(c.pick(at(31, 10), at(31, 11)), ['10:00-12:00']);
  assert.equal(c.els.createSelectionScheduleBtn.disabled, true, 'nach dem Anlegen ist nichts mehr markiert');
  assert.deepEqual(chart(at(30, 20)).pick(at(31, 19)), ['19:00-20:00'], 'Ende genau jetzt');
  assert.deepEqual(chart(at(30, 23, 30)).pick(at(31, 0)), ['00:00-01:00']);
  assert.deepEqual(chart(at(30, 15)).pick(at(30, 23), at(31, 0)), ['23:00-01:00'], 'über Mitternacht');
  assert.deepEqual(chart(at(30, 0, 30)).pick(at(30, 23), at(31, 0)), [], 'über Mitternacht, liefe jetzt schon');
});

test('Zeitumstellung im Herbst: 02:45–02:00 gibt es als Regel nicht', () => {
  const first = new Date(2026, 9, 24, 0).getTime();
  const c = chart(new Date(2026, 9, 24, 15).getTime(), H / 4, first, first + 49 * H);
  const quarter = new Date(2026, 9, 25, 1, 45).getTime() + H;
  assert.deepEqual(c.pick(quarter), []);
});

test('mehr als ein Tag passt in keine Regel: 16 Uhr bis morgen 17 Uhr würde nur eine Stunde laufen', () => {
  const span = (from, to) => { const list = []; for (let ts = from; ts < to; ts += H) list.push(ts); return list; };
  for (const end of [at(31, 16), at(31, 17)]) {
    const c = chart(at(30, 15));
    assert.deepEqual(c.pick(...span(at(30, 16), end)), []);
    assert.match(c.els.controlMsg.textContent, /weniger als 24 Stunden/);
  }
  assert.deepEqual(chart(at(30, 15)).pick(...span(at(30, 16), at(31, 15))), ['16:00-15:00']);
});
