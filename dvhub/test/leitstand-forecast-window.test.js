// test/leitstand-forecast-window.test.js — wählbare Vorschau im Forecast-Vergleich
// (GitHub-Issue #54): 24 h (Vorgabe), 48 h, 72 h, 120 h, alles; Vergangenheit
// immer 12 h. Alle Kurven wachsen mit und enden dort, wo ihre Reihe endet.
import test from 'node:test';
import assert from 'node:assert/strict';
import { H, runLeitstand } from './helpers/leitstand-sandbox.js';

const NOW = Date.parse('2026-12-29T10:00:00Z');
const series = (hours, step, make) => Array.from({ length: Math.round(hours / step) + 1 }, (_, i) => make(new Date(NOW + i * step * H).toISOString()));

function responses() {
  return {
    '/api/forecast/inspector/pv-providers': {
      ok: true,
      providers: { solcast: series(100, 0.5, (ts) => ({ ts_utc: ts, power_w: 2000 })), pvlib: series(96, 1, (ts) => ({ ts_utc: ts, power_w: 1500 })) },
      providerStatus: { solcast: { status: 'member' }, pvlib: { status: 'member' } },
      ensembleActive: true,
    },
    '/api/forecast': {
      ok: true, meta: {},
      pv: { resolution: '15min', slots: series(100, 0.25, (start) => ({ start, powerW: 3000 })) },
      rawPv: { resolution: '15min', slots: series(100, 0.25, (start) => ({ start, powerW: 3000 })) },
      load: { resolution: '1h', slots: series(72, 1, (start) => ({ start, powerW: 800 })) },
      actual: [], pastForecast: [],
    },
  };
}

const spanH = (x) => Math.round((x.max - NOW) / H);
const lastValueH = (ds) => { const p = ds.data.filter((d) => d.y !== null).at(-1); return p ? Math.round((p.x - NOW) / H) : null; };
const dataset = (chart, label) => chart.data.datasets.find((d) => d.label === label);

test('Vorgabe: 12 h zurück, 24 h voraus, Anbieter-Abfrage über 24 h', async () => {
  const r = await runLeitstand({ now: NOW, responses: responses() });
  const x = r.chart.options.scales.x;
  assert.equal(spanH(x), 24);
  assert.equal(Math.round((NOW - x.min) / H), 12);
  const q = new URL(r.requests.find((u) => u.includes('pv-providers')), 'http://x');
  assert.equal(Date.parse(q.searchParams.get('to')) - NOW, 24 * H);
  assert.equal(r.el('forecastHorizonSelect').value, '24');
});

test('gemerkte Wahl 120 h: Achse, Abfrage und alle Kurven wachsen mit; kürzere Reihen enden ohne Nullen', async () => {
  const r = await runLeitstand({ now: NOW, responses: responses(), stored: { 'dvhub.leitstand.forecastHorizon': '120' } });
  assert.equal(spanH(r.chart.options.scales.x), 120);
  assert.equal(r.el('forecastHorizonSelect').value, '120');
  assert.equal(r.el('forecastCompSubtitle').textContent, '-12h / +120h');
  const q = new URL(r.requests.find((u) => u.includes('pv-providers')), 'http://x');
  assert.equal(Date.parse(q.searchParams.get('to')) - NOW, 120 * H);
  assert.equal(lastValueH(dataset(r.chart, 'Basis-Prognose')), 100);
  assert.equal(lastValueH(dataset(r.chart, 'Last-Prognose')), 72);
  assert.equal(lastValueH(dataset(r.chart, 'Solcast')), 100);
  assert.equal(lastValueH(dataset(r.chart, 'pvlib')), 96);
  assert.equal(dataset(r.chart, 'Last-Prognose').data.at(-1).y, null);
});

test('Auswahl „alles“: Achse endet mit der längsten Reihe, Abfrage bleibt in den 7 Tagen der Schnittstelle', async () => {
  const r = await runLeitstand({ now: NOW, responses: responses() });
  await r.choose('all');
  assert.equal(spanH(r.chart.options.scales.x), 100);
  assert.equal(r.stored['dvhub.leitstand.forecastHorizon'], 'all');
  const q = new URL(r.requests.filter((u) => u.includes('pv-providers')).at(-1), 'http://x');
  assert.equal(Date.parse(q.searchParams.get('to')) - NOW, 168 * H);
});

test('Tabelle der PV-Dienste bleibt bei den nächsten 24 h (Tages-Peak, Energie)', async () => {
  const r = await runLeitstand({ now: NOW, responses: responses(), stored: { 'dvhub.leitstand.forecastHorizon': '120' } });
  // Solcast 2 kW: 49 Halbstunden-Zeilen bis +24 h = 49 kWh (nicht 100 h = 201 kWh).
  assert.match(r.el('forecastProvidersBody').innerHTML, />49,0 kWh</);
});

test('Unbekannter gemerkter Wert: Vorgabe 24 h', async () => {
  const r = await runLeitstand({ now: NOW, responses: responses(), stored: { 'dvhub.leitstand.forecastHorizon': '999' } });
  assert.equal(spanH(r.chart.options.scales.x), 24);
});

test('Achse über Tage: Ticks auf Berliner Uhrzeit, Mitternacht mit Wochentag, auch über die Zeitumstellung', async () => {
  const r = await runLeitstand({ now: NOW, responses: responses(), stored: { 'dvhub.leitstand.forecastHorizon': '120' } });
  const x = r.chart.options.scales.x;
  // 28.03.2027, 02:00 → 03:00 Uhr in Berlin.
  for (const width of [1100, 320]) {
    const axis = { min: Date.parse('2027-03-27T00:00:00Z'), max: Date.parse('2027-04-01T12:00:00Z'), width };
    x.afterBuildTicks(axis);
    assert.ok(axis.ticks.length >= 3 && axis.ticks.length <= Math.floor(width / 56) + 1, `${width}px: ${axis.ticks.length}`);
    const labels = axis.ticks.map((t) => x.ticks.callback.call({ min: axis.min, max: axis.max }, t.value));
    // Breit jeder Tag, am Handy mindestens jeder zweite.
    const days = width > 600 ? ['So 28.03.', 'Mo 29.03.'] : ['So 28.03.', 'Di 30.03.'];
    for (const day of days) assert.ok(labels.includes(day), labels.join('|'));
    assert.ok(labels.every((l) => /^\d\d:00$|^(Mo|Di|Mi|Do|Fr|Sa|So) \d\d\.\d\d\.$/.test(l)), labels.join('|'));
  }
});
