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
  // Ab der vollen Stunde vor „jetzt“; höchstens 7 Tage Spanne.
  assert.equal(Date.parse(q.searchParams.get('to')) - Date.parse(q.searchParams.get('from')), 168 * H);
});

test('Tabelle der PV-Dienste bleibt bei den nächsten 24 h (Tages-Peak, Energie)', async () => {
  const r = await runLeitstand({ now: NOW, responses: responses(), stored: { 'dvhub.leitstand.forecastHorizon': '120' } });
  // Solcast 2 kW über genau 24 h = 48 kWh (nicht 100 h = 201 kWh).
  assert.match(r.el('forecastProvidersBody').innerHTML, />48,0 kWh</);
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

test('Anbieter-Energie über die echte Überlappung mit 24 h: die angebrochene Stunde zählt anteilig', async () => {
  // 10:01 Uhr; der Inspektor liefert die Viertelstunden ab der vollen Stunde.
  const now = NOW + 60000;
  const res = responses();
  res['/api/forecast/inspector/pv-providers'] = (url) => {
    const q = new URL(url, 'http://x').searchParams;
    const slots = [];
    // Stundenzeilen in [from, to], jede auf vier Viertelstunden gefüllt (inspector.rs).
    for (let t = NOW; t <= NOW + 25 * H; t += H) {
      if (t < Date.parse(q.get('from')) || t > Date.parse(q.get('to'))) continue;
      for (let i = 0; i < 4; i++) slots.push({ ts_utc: new Date(t + i * H / 4).toISOString(), power_w: 2000 });
    }
    return { ok: true, providers: { solcast: slots }, providerStatus: { solcast: { status: 'member' } }, ensembleActive: true };
  };
  const r = await runLeitstand({ now, responses: res });
  assert.match(r.el('forecastProvidersBody').innerHTML, />48,0 kWh</);
});

test('Anbieterkurve, die erst nach 24 h beginnt, bleibt im Diagramm', async () => {
  const res = responses();
  res['/api/forecast/inspector/pv-providers'].providers.pvlib = series(50, 1, (ts) => ({ ts_utc: new Date(Date.parse(ts) + 30 * H).toISOString(), power_w: 1500 }));
  const r = await runLeitstand({ now: NOW, responses: res, stored: { 'dvhub.leitstand.forecastHorizon': '120' } });
  assert.equal(lastValueH(dataset(r.chart, 'pvlib')), 80);
});

test('überholte Anbieter-Antwort wird verworfen', async () => {
  const res = responses();
  const full = res['/api/forecast/inspector/pv-providers'];
  let release;
  let calls = 0;
  res['/api/forecast/inspector/pv-providers'] = () => {
    calls += 1;
    if (calls > 1) return full;
    // Die erste, kurze Abfrage antwortet zuletzt.
    return new Promise((ok) => { release = () => ok({ ...full, providers: { solcast: full.providers.solcast.slice(0, 49) } }); });
  };
  const r = await runLeitstand({ now: NOW, responses: res });
  await r.choose('all');
  release();
  await r.settle();
  assert.equal(lastValueH(dataset(r.chart, 'Solcast')), 100);
});

test('„alles“ endet spätestens nach 7 Tagen, auch bei einem Zeitstempel weit in der Zukunft', async () => {
  const res = responses();
  res['/api/forecast'].load.slots.push({ start: '2027-03-01T00:00:00Z', powerW: 800 });
  const r = await runLeitstand({ now: NOW, responses: res, stored: { 'dvhub.leitstand.forecastHorizon': 'all' } });
  assert.equal(spanH(r.chart.options.scales.x), 168);
  assert.ok(dataset(r.chart, 'Last-Prognose').data.length <= (12 + 168) * 4 + 2);
});

test('keine PV-Daten mehr: alte Kurven kommen nicht aus dem Zwischenspeicher zurück', async () => {
  const res = responses();
  const full = res['/api/forecast'];
  const empty = { ...full, pv: { slots: [] }, rawPv: { slots: [] }, load: { slots: [] } };
  let calls = 0;
  res['/api/forecast'] = () => (calls++ ? empty : full);
  const r = await runLeitstand({ now: NOW, responses: res, stored: { 'dvhub.leitstand.forecastHorizon': 'all' } });
  r.el('forecastCompSkeleton').style.display = 'none';
  await r.refresh();
  assert.equal(r.el('forecastCompSkeleton').style.display, '');
  await r.choose('all');
  assert.equal(r.el('forecastCompSkeleton').style.display, '');
});
