// test/leitstand-load-tile.test.js — Kachel „Erwarteter Verbrauch“ (heute/morgen)
// zeigt die eigene Verbrauchsprognose. Vorher ging die VRM-Tagessumme vor; die
// enthielt altes Autoladen (64,6 statt 43,0 kWh). VRM bleibt der Rückfall.
import test from 'node:test';
import assert from 'node:assert/strict';
import { H, runLeitstand } from './helpers/leitstand-sandbox.js';

const NOW = Date.parse('2026-12-29T10:00:00Z'); // 11:00 Berlin
const MIDNIGHT = Date.parse('2026-12-28T23:00:00Z');
const hourly = (fromMs, count, map) => Array.from({ length: count }, (_, i) => map(new Date(fromMs + i * H).toISOString()));

function responses({ slots, past, vrm = true, source = 'sql_rollup' }) {
  return {
    '/api/forecast': {
      ok: true, meta: { loadModel: source },
      pv: { resolution: '15min', slots: [] },
      load: { resolution: '1h', slots },
      dailyTotals: vrm
        ? { today: { pvSlots: 24, pvKwh: 10, loadSlots: 24, loadKwh: 64.6 }, tomorrow: { pvSlots: 24, pvKwh: 9, loadSlots: 24, loadKwh: 70.2 } }
        : null,
    },
    '/api/forecast/inspector/load': {
      ok: true,
      models: {
        sql_weekday: past,
        // Schattenlauf eines anderen Modells: darf nicht mitzählen.
        statsforecast: hourly(MIDNIGHT, 11, (ts_utc) => ({ ts_utc, power_w: 9000 })),
      },
    },
  };
}
// Eigene Reihe ab jetzt bis Ende morgen: heute Rest 13 h × 2 kW, morgen 24 h × 1,5 kW.
const slots = [
  ...hourly(NOW, 13, (start) => ({ start })).map((r, i) => ({ ...r, powerW: i === 12 ? 2000 : i % 2 ? 2100 : 1900 })),
  ...hourly(MIDNIGHT + 24 * H, 24, (start) => ({ start })).map((r, i) => ({ ...r, powerW: i % 2 ? 1600 : 1400 })),
];
// Heute vor „jetzt“: 11 h, zusammen 17 kWh. Die Stunden ab jetzt stehen auch in
// der Datenbank und zählen nicht doppelt.
const past = [
  ...hourly(MIDNIGHT, 10, (ts_utc) => ({ ts_utc, power_w: 1500 })),
  ...hourly(MIDNIGHT + 10 * H, 1, (ts_utc) => ({ ts_utc, power_w: 2000 })),
  ...hourly(NOW, 13, (ts_utc) => ({ ts_utc, power_w: 9000 })),
];

test('heute und morgen kommen aus der eigenen Prognose, nicht aus der VRM-Summe', async () => {
  const r = await runLeitstand({ now: NOW, responses: responses({ slots, past }) });
  assert.equal(r.el('load-daily-kwh').textContent, '43.0 kWh');
  assert.match(r.el('load-daily-detail').innerHTML, /Rest heute: 26\.0 kWh · Morgen: 36\.0 kWh/);
  const q = new URL(r.requests.find((u) => u.includes('inspector/load')), 'http://x');
  assert.equal(Date.parse(q.searchParams.get('from')), MIDNIGHT);
});

test('keine eigene Prognose: VRM als Rückfall', async () => {
  const r = await runLeitstand({ now: NOW, responses: responses({ slots: [], past: [] }) });
  assert.equal(r.el('load-daily-kwh').textContent, '64.6 kWh');
});

test('eigene Reihe ohne die Stunden seit Mitternacht: Tageswert bleibt VRM, morgen die eigene', async () => {
  const r = await runLeitstand({ now: NOW, responses: responses({ slots, past: [] }) });
  assert.equal(r.el('load-daily-kwh').textContent, '64.6 kWh');
  assert.match(r.el('load-daily-detail').innerHTML, /Morgen: 36\.0 kWh/);
});

test('ohne VRM und ohne Stunden seit Mitternacht: wie bisher der Rest des Tages', async () => {
  const r = await runLeitstand({ now: NOW, responses: responses({ slots, past: [], vrm: false }) });
  assert.equal(r.el('load-daily-kwh').textContent, '26.0 kWh');
});

test('Verbrauchsreihe kommt selbst aus VRM (vrm_fallback): Tagessummen von VRM', async () => {
  const r = await runLeitstand({ now: NOW, responses: responses({ slots, past, source: 'vrm_fallback' }) });
  assert.equal(r.el('load-daily-kwh').textContent, '64.6 kWh');
  assert.match(r.el('load-daily-detail').innerHTML, /Morgen: 70\.2 kWh/);
});
