// ansichten-testdaten.mjs — gemeinsame Testdaten für iOS und Android.
//
// Schreibt ios/docs/testdaten/*.json: je Datei `input` (Antwort der Box) und
// `expected`. Die erwarteten Werte rechnet der echte Server- bzw. Web-Code
// aus dvhub/ — nie eine der Apps. Beschreibung: ios/docs/ANSICHTEN.md.
//
//   node ios/tools/ansichten-testdaten.mjs           schreiben
//   node ios/tools/ansichten-testdaten.mjs --check   nur vergleichen
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const dvhub = path.join(here, '../../dvhub');
const outDir = path.join(here, '../docs/testdaten');
const load = (p) => import(path.join(dvhub, p));

/** Eine Funktion wörtlich aus einer Web-Datei holen (bis zur schließenden Klammer auf derselben Einrückung). */
function webFunction(file, name, context = {}, indent = '') {
  const src = fs.readFileSync(path.join(dvhub, 'public', file), 'utf8');
  const from = src.indexOf(`\n${indent}function ${name}(`);
  if (from < 0) throw new Error(`${file}: ${name} nicht gefunden`);
  const end = src.indexOf(`\n${indent}}\n`, from);
  return vm.runInNewContext(`(${src.slice(from + 1, end + indent.length + 2)})`, context);
}
/** Ergebnis aus dem vm in gewöhnliche Objekte (und wie über die Leitung). */
const plain = (v) => JSON.parse(JSON.stringify(v));

const files = {};

// ── Bezugspreis-Prognose (GET /api/price/outlook) ───────────────────────────
{
  const { buildPriceOutlookPayload } = await load('services/optimizer/price-outlook.js');
  const bandSeries = webFunction('app.js', 'priceChartImportBandSeries');
  const H = 3_600_000, Q = 900_000;
  const nowMs = Date.parse('2026-11-29T13:07:00Z');
  const realEnd = Date.parse('2026-11-29T23:00:00Z');
  const data = [];
  for (let ts = nowMs - (nowMs % H); ts < realEnd; ts += Q) data.push({ ts, ct_kwh: 9 });
  const hour = (i, p50, p10, p90) => ({ ms: realEnd + i * H, p50, p10, p90, leadDays: 1 });
  // EUR/MWh. Die erste Stunde liegt vor realEnd (fester Preis gewinnt), eine ist negativ, eine ohne Spanne.
  const outlook = { hours: [hour(-1, 99, 90, 110), hour(0, 80, 60, 105), hour(1, -12, -40, 5), hour(2, 70, null, null)] };
  const answer = (userEnergyPricing, svc) => plain(buildPriceOutlookPayload({
    state: { epex: { data } }, cfg: { epex: { bzn: 'DE-LU' }, optimizer: { timezone: 'Europe/Berlin' }, userEnergyPricing },
    priceOutlook: svc === undefined ? { current: () => ({ status: 'live', reason: null, outlook, issuedAt: '2026-11-29T09:15:00.000Z', fetchedAt: '2026-11-29T09:20:00.000Z', unavailableSince: null }) } : svc,
    nowMs,
  }));
  const dynamic = { mode: 'dynamic', dynamicComponents: { energyMarkupCtKwh: 2, gridChargesCtKwh: 10, leviesAndFeesCtKwh: 3, vatPct: 19 } };
  const expectedOf = (p) => {
    const rows = p.importSlots.map((s) => ({ forecast: true, importP50: s.p50, importP10: s.p10, importP90: s.p90 }));
    const band = plain(bandSeries(rows));
    return {
      status: p.status, issuedAt: p.issuedAt, realUntil: p.realUntil,
      slots: p.importSlots.map((s, i) => ({ ts: s.ts, p50: s.p50, bandLow: band.lo[i], bandHigh: band.hi[i] })),
    };
  };
  const cases = [
    ['dynamischer Tarif, negative Stunde und Stunde ohne Spanne', answer(dynamic)],
    ['Festpreis: Spanne fällt zusammen und wird nicht gezeichnet', answer({ mode: 'fixed', fixedGrossImportCtKwh: 26.9 })],
    ['kein Bezugspreis auflösbar: null, nie der Börsenpreis', answer({ mode: 'fixed' })],
    ['Prognose nicht verfügbar', answer(dynamic, { current: () => ({ status: 'unavailable', reason: 'fetch_failed', outlook: null, issuedAt: null, fetchedAt: null, unavailableSince: '2026-11-29T06:00:00.000Z' }) })],
  ];
  files['bezugspreis-prognose.json'] = {
    source: 'dvhub/services/optimizer/price-outlook.js buildPriceOutlookPayload; dvhub/public/app.js priceChartImportBandSeries',
    cases: cases.map(([name, input]) => ({ name, http: 200, input, expected: expectedOf(input) })).concat([
      { name: 'ältere DVhub-Version ohne Freigabe (403): keine Bezugspreis-Prognose, keine Fehlermeldung', http: 403, input: { ok: false, error: 'forbidden' }, expected: null },
    ]),
  };
}

// ── EOS-Plan (GET /api/eos/plan) ────────────────────────────────────────────
{
  const series = webFunction('leitstand-charts.js', 'eosPlanSeries', {}, '  ');
  const row = (ts, o) => ({ ts_utc: ts, socPct: null, pvWh: null, loadWh: null, gridFeedinWh: null, gridConsumptionWh: null, priceCtKwh: null, ...o });
  const answer = (slotMinutes, rows, extra = {}) => ({
    ok: true, available: true, reason: null, output: { slotMinutes, generatedAt: '2026-11-29T12:58:00.000Z', rows },
    plan: { fetchedAt: '2026-11-29T13:00:00.000Z', current: true }, control: null, ...extra,
  });
  const cases = [
    ['15 Minuten: fehlende Werte sind Lücken, 0 bleibt 0', answer(15, [
      row('2026-11-29T13:00:00.000Z', { socPct: 40, pvWh: 500, loadWh: 250, gridFeedinWh: 0, gridConsumptionWh: 1000, priceCtKwh: 24.5 }),
      row('2026-11-29T13:15:00.000Z', { socPct: null, loadWh: 125, priceCtKwh: -1.5 }),
      row('2026-11-29T13:30:00.000Z', { socPct: 42, pvWh: 100, loadWh: 125, gridFeedinWh: 50, gridConsumptionWh: 0 })])],
    ['60 Minuten, ab 14 Uhr UTC geschätzte Preise, EOS rechnet neu', answer(60, [
      row('2026-11-29T13:00:00.000Z', { socPct: 40, pvWh: 1200, loadWh: 800, gridFeedinWh: 400, gridConsumptionWh: 0, priceCtKwh: 20 }),
      row('2026-11-29T14:00:00.000Z', { socPct: 38, pvWh: 0, loadWh: 900, gridFeedinWh: 0, gridConsumptionWh: 900, priceCtKwh: 22, priceEstimated: true, priceSource: 'residual_load' })],
    { control: { reason: 'price_forecast', estimatedFrom: '2026-11-29T14:00:00.000Z' }, plan: { fetchedAt: '2026-11-29T13:00:00.000Z', current: false } })],
  ];
  files['eos-plan.json'] = {
    source: 'dvhub/public/leitstand-charts.js eosPlanSeries',
    cases: cases.map(([name, input]) => ({ name, http: 200, input, expected: { ...plain(series(input.output)), estimatedFrom: input.control?.estimatedFrom ?? null } })),
  };
}

// ── E-Auto: Ladeplan (GET /api/ev → plan) ───────────────────────────────────
{
  const { summarizeEvPlan } = await load('services/optimizer/ev-departure.js');
  const evSteps = webFunction('ev-tile.js', 'evSteps', {}, '  ');
  const Q = 900_000;
  const t0 = Date.parse('2026-11-29T19:00:00Z');
  const nowMs = t0 + 60_000;
  const factors = [0, 0, 1, 1, 0.3, 0, 0, 1, 0];
  const rows = factors.map((f, i) => ({ ts_utc: new Date(t0 + i * Q).toISOString(), evChargeFactor: f, evSocPct: 40 + i * 5 }));
  const opts = { maxChargeW: 11000, slotMinutes: 15, nowMs, departureAt: '2026-11-30T06:00:00.000Z', targetSocPct: 60 };
  const cases = [
    ['mehrere Ladefenster, Ziel wird erreicht', rows, opts],
    ['Abfahrt während des Plans, Ziel wird nicht erreicht', rows, { ...opts, departureAt: new Date(t0 + 4 * Q + 300_000).toISOString(), targetSocPct: 95 }],
    ['EOS plant kein Auto: null ist nicht 0 W', rows.map((r) => ({ ...r, evChargeFactor: null, evSocPct: null })), opts],
  ];
  files['eauto-ladeplan.json'] = {
    source: 'dvhub/services/optimizer/ev-departure.js summarizeEvPlan; dvhub/public/ev-tile.js evSteps',
    cases: cases.map(([name, r, o]) => {
      const plan = plain(summarizeEvPlan(r, o));
      return {
        name, now: new Date(nowMs).toISOString(),
        input: { ok: true, optimizeEv: true, maxChargeW: 11000, plan, planError: null,
          departure: { enabled: true, resolved: { enabled: true, arrivalAt: null, departureAt: o.departureAt, targetSocPct: o.targetSocPct } },
          vehicle: { connected: true, plugged: true, registered: true, registrationMode: 'plugged' } },
        expected: { hasEv: plan.hasEv, energyKwh: plan.energyKwh, socAtDeparture: plan.socAtDeparture, targetReachedAt: plan.targetReachedAt,
          windows: plan.windows, steps: plain(evSteps(plan.slots, Q)) },
      };
    }),
  };
}

// ── E-Auto: Plan passt nicht zur Ankunft (Regel der Apps) ───────────────────
{
  // Die Eingaben rechnet der Server. Er kennt die Ankunft beim Zusammenfassen
  // nicht und kann deshalb Ladung davor liefern. Welcher Zustand gilt, ist von
  // Hand nach ANSICHTEN.md eingetragen — dafür gibt es kein Vorbild im Web.
  const { summarizeEvPlan } = await load('services/optimizer/ev-departure.js');
  const Q = 900_000;
  const now = '2026-11-30T07:00:00.000Z';
  const first = Date.parse('2026-11-30T08:00:00.000Z');
  const departureAt = '2026-11-30T18:00:00.000Z';
  // 08:00–08:45 mit 11 kW; die zweite Reihe beginnt erst um 08:15.
  const rowsFrom = (from) => Array.from({ length: 12 }, (_, i) => {
    const ts = Date.parse(now) + Q * 4 + i * Q;
    return { ts_utc: new Date(ts).toISOString(), evChargeFactor: ts >= from && ts < first + 3 * Q ? 1 : 0, evSocPct: 50 + i };
  });
  const build = (rows, arrivalAt, vehicle) => ({ ok: true, optimizeEv: true, maxChargeW: 11000, planError: null,
    plan: plain(summarizeEvPlan(rows, { maxChargeW: 11000, slotMinutes: 15, nowMs: Date.parse(now), departureAt, targetSocPct: 60 })),
    departure: { enabled: true, resolved: { enabled: true, arrivalAt, departureAt, targetSocPct: 60 } },
    vehicle: { registered: true, ...vehicle } });
  const away = { connected: false, plugged: false, registrationMode: 'always' };
  const early = rowsFrom(first), later = rowsFrom(first + Q);
  files['eauto-ankunft.json'] = {
    source: 'Regel der Apps (ios/docs/ANSICHTEN.md); Eingaben: summarizeEvPlan, erwarteter Zustand von Hand',
    cases: [
      { name: 'Ladung 08:00–08:45, Ankunft 08:15: der ganze Plan ist nicht verlässlich', input: build(early, '2026-11-30T08:15:00.000Z', away), expected: 'unreliable' },
      { name: 'Ladung beginnt genau mit der Ankunft', input: build(later, '2026-11-30T08:15:00.000Z', away), expected: 'plan' },
      { name: 'Ankunft mitten im ersten Ladeabschnitt (EOS rundet den Ladestart auf)', input: build(later, '2026-11-30T08:20:00.000Z', away), expected: 'unreliable' },
      { name: 'Auto ist schon da: die Ankunft spielt keine Rolle', input: build(early, '2026-11-30T08:15:00.000Z', { connected: true, plugged: true, registrationMode: 'plugged' }), expected: 'plan' },
      { name: 'keine Ankunft bekannt: nie „nicht verlässlich“', input: build(early, null, away), expected: 'plan' },
      { name: 'Ankunft ist vorbei (verspätet)', input: build(early, '2026-11-30T06:45:00.000Z', away), expected: 'plan' },
    ].map((c) => ({ now, ...c })),
  };
}

// ── Historie: Arbeitspreis (kpis und kpis.tariff) ───────────────────────────
{
  const { createTariffSums, addSlotToTariffSums, finalizeTariffRow } = await load('history-tariff.js');
  const hasFiniteNumber = (v) => v !== null && v !== undefined && v !== '' && Number.isFinite(Number(v));
  const round2 = (v) => Math.round((Number(v) + Number.EPSILON) * 100) / 100;
  // Die Karte der Weboberfläche ausführen und mitschreiben, was sie anzeigt (Zahlen mit Einheit, unformatiert).
  const web = (summary) => {
    const shown = {};
    const ctx = {
      TARIFF_CARD_VIEWS: new Set(['week', 'month', 'year', 'all']), hasFiniteNumber, round2,
      // Die Ersparnis setzt die Karte direkt am Element (textContent), nicht über setText.
      byId: (id) => ({ style: {}, set hidden(_) {}, set textContent(text) { shown[id] = text; } }), setHidden: () => {}, setText: (id, text) => { shown[id] = text; }, renderTariffTable: () => {},
      fmtCt: (v) => `${Number(v)} ct`, fmtKwh: (v) => `${Number(v)} kWh`, fmtEur: (v) => `${Number(v)} EUR`,
      importCostEur: (k) => Number(k.gridCostEur ?? k.importCostEur ?? 0),
    };
    ctx.tariffSavingsText = webFunction('history.js', 'tariffSavingsText', ctx);
    ctx.tariffSourceText = webFunction('history.js', 'tariffSourceText', ctx);
    webFunction('history.js', 'renderTariffCard', ctx)(summary);
    return Object.fromEntries(['historyTariffAvg', 'historyTariffImportCost', 'historyTariffDynAvg', 'historyTariffDynTimeAvg',
      'historyTariffShift', 'historyTariffSavings', 'historyTariffFixedCost', 'historyTariffActualCost', 'historyTariffCompareText'].map((id) => [id, shown[id]]));
  };
  const slot = (importKwh, p, s, o = {}) => ({ tariffVariable: true, tariffPriced: true, importPriceKnown: true, priceSource: 'provider',
    userImportPriceCtKwh: p, marketPriceCtKwh: s, importKwh, gridDirectUseKwh: importKwh, ...o });
  const build = (slots) => {
    const sums = createTariffSums();
    let kwh = 0, ct = 0;
    for (const x of slots) { addSlotToTariffSums(sums, x); kwh += x.importKwh; ct += x.importKwh * x.userImportPriceCtKwh; }
    const variable = slots.filter((x) => x.tariffVariable).length;
    return { view: 'month', meta: { unresolved: { slotCount: slots.length } }, rows: [], kpis: {
      importKwh: round2(kwh), userImportPriceWeightKwh: round2(kwh), importPricedCostEur: round2(ct / 100),
      userImportPriceWeightedCtKwh: kwh > 0 ? round2(ct / kwh) : null, marketPremiumEur: 12.34,
      variableTariffSlotCount: variable, variablePriceSlotCount: variable, fixedCompareSources: [], tariff: finalizeTariffRow(sums) } };
  };
  const cases = [
    ['dynamisch günstiger als Festpreis, ein Viertel geschätzt', build([
      slot(3, 20, 5, { tariffCompareCtKwh: 30 }), slot(1, 40, 25, { tariffCompareCtKwh: 30, priceSource: 'estimate' })])],
    ['dynamisch teurer: Ersparnis und Lastverschiebung sind negativ', build([
      slot(1, 20, 5, { tariffCompareCtKwh: 25 }), slot(3, 40, 25, { tariffCompareCtKwh: 25 })])],
    ['kein Vergleichspreis: keine Ersparnis, nicht 0', build([slot(2, 25, 8)])],
    ['nur Festtarif im Zeitraum', build([slot(2, 26.9, 8, { tariffVariable: false })])],
    ['kein Netzbezug: kein Durchschnitt, nicht 0', build([slot(0, 25, 8, { tariffCompareCtKwh: 30 })])],
  ];
  files['arbeitspreis.json'] = {
    source: 'dvhub/history-tariff.js finalizeTariffRow; dvhub/public/history.js renderTariffCard (Formatierer durch Zahl + Einheit ersetzt)',
    cases: cases.map(([name, input]) => ({ name, input: plain(input), expected: web(input) })),
  };
}

// ── Schreiben / Vergleichen ─────────────────────────────────────────────────
const check = process.argv.includes('--check');
let stale = 0;
for (const [name, body] of Object.entries(files)) {
  const target = path.join(outDir, name);
  const text = `${JSON.stringify(body, null, 1)}\n`;
  if (check) {
    const same = fs.existsSync(target) && fs.readFileSync(target, 'utf8') === text;
    if (!same) { stale += 1; console.error(`veraltet: ${name}`); }
  } else {
    fs.writeFileSync(target, text);
    console.log(`geschrieben: ${name}`);
  }
}
if (stale) process.exit(1);
