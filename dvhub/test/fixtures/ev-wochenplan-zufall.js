// Zufallspläne für den Vergleich alter und neuer E-Auto-Wochenplan. Aufgeteilt auf ev-wochenplan-gleich-1…8.test.js,
// weil eine einzige Datei unter Last länger als das Zeitlimit rechnete. Zusammen laufen dieselben 120 + 80 Pläne.
import assert from 'node:assert/strict';
import * as NEW from '../../services/optimizer/ev-departure.js';
import * as OLD from './ev-departure-ankunftstag-ref.js';

export const TEILE = 8;
const TZ = 'Europe/Berlin';
const H = 3600_000;

// ------------------------------------------------------------ Zufallspläne

function rng(seed) {
  let s = seed >>> 0;
  return () => { s = (s * 1664525 + 1013904223) >>> 0; return s / 2 ** 32; };
}
const pick = (r, list) => list[Math.floor(r() * list.length)];
export const hhmm = (min) => `${String(Math.floor(min / 60)).padStart(2, '0')}:${String(min % 60).padStart(2, '0')}`;

function randomOldPlan(r) {
  const rows = [];
  for (let day = 1; day <= 7; day += 1) {
    const kind = r();
    if (kind < 0.12) continue; // Tag fehlt ganz
    const row = { day, arrival: '', departure: '', minSocPct: null, tripSocPct: null };
    // Uhrzeiten meist aus einem kleinen Vorrat — so fallen oft zwei Zeilen auf
    // dieselbe Abfahrt (Folgetag der einen = Tag der anderen) —, sonst auf 5 min;
    // ab und zu Ankunft = Abfahrt (→ Folgetag, genau 24 h)
    const t = () => (r() < 0.6 ? pick(r, [5 * 60, 7 * 60, 7 * 60 + 30, 18 * 60, 23 * 60 + 55]) : Math.floor(r() * 288) * 5);
    if (kind < 0.85) row.departure = hhmm(t());
    if (r() < 0.6) row.arrival = r() < 0.08 && row.departure ? row.departure : hhmm(t());
    if (r() < 0.5) row.minSocPct = pick(r, [20, 40, 55, 60, 80, 100]);
    if (r() < 0.5) row.tripSocPct = pick(r, [0, 5, 12, 30]);
    rows.push(row);
  }
  // In gut einem Drittel der Pläne gezielt zwei Zeilen auf dieselbe Abfahrt:
  // Tag d „Ankunft abends, Abfahrt 07:00“ (→ Folgetag) und Tag d+1 „07:00“.
  if (r() < 0.35) {
    const d = 1 + Math.floor(r() * 7);
    const set = (day, patch) => {
      let row = rows.find((x) => x.day === day);
      if (!row) { row = { day, arrival: '', departure: '', minSocPct: null, tripSocPct: null }; rows.push(row); }
      Object.assign(row, patch);
    };
    set(d, { arrival: pick(r, ['18:00', '23:55']), departure: '07:00', minSocPct: pick(r, [40, 90]), tripSocPct: pick(r, [3, 33]) });
    set((d % 7) + 1, { arrival: pick(r, ['', '05:00']), departure: '07:00', minSocPct: pick(r, [55, null]), tripSocPct: pick(r, [7, null]) });
  }
  return rows;
}

function randomOnce(r, startMs) {
  const o = {};
  if (r() < 0.4) {
    o.evDepartureOnce = new Date(startMs + Math.floor(r() * 12 * 24 * 4) * 15 * 60_000).toISOString();
    if (r() < 0.5) o.evDepartureOnceMinSocPct = pick(r, [50, 85, 100]);
    if (r() < 0.5) o.evDepartureOnceTripSocPct = pick(r, [10, 40]);
    if (r() < 0.25) o.evDepartureOnceLeftAt = new Date(Date.parse(o.evDepartureOnce) - 20 * 60_000).toISOString();
  }
  if (r() < 0.25) o.evArrivalOnce = new Date(startMs + Math.floor(r() * 12 * 24 * 4) * 15 * 60_000).toISOString();
  return o;
}

// Alles bis auf `day` (alt: Tag der Ankunft-Zeile, neu: Tag der Abfahrt).
const noDay = (w) => (w ? { ...w, day: undefined } : w);
const winKey = (x) => ({ ...x, window: noDay(x.window) });
const depKey = (x) => ({ ...x, day: undefined });
const onceKey = (x) => (x.departure?.replaces ? { ...x, departure: { ...x.departure, replaces: { ...x.departure.replaces, day: undefined } } } : x);

const STARTS = [
  Date.parse('2026-11-09T05:13:00Z'), // gewöhnliche Woche
  Date.parse('2026-03-23T00:07:00Z'), // Sommerzeit beginnt So 29.03.
  Date.parse('2026-10-19T22:41:00Z'), // Winterzeit beginnt So 25.10.
];

export function pruefePlaeneGleich(teil) {
  const r = rng(20261111);
  let plans = 0; let points = 0; let windows = 0; let ties = 0;
  for (let n = 0; n < 120; n += 1) {
    const startMs = STARTS[n % STARTS.length] + Math.floor(r() * 7) * 24 * H;
    const old = randomOldPlan(r);
    const base = { evDepartureEnabled: r() < 0.9, evTargetMode: 'percent', evTargetValue: pick(r, [60, 80]), ...randomOnce(r, startMs) };
    const conv = NEW.departuresFromLegacy(old, base, { dropHelperArrivals: false, attachOrphanArrivals: false });
    const oldOpt = { ...base, evWeeklyPlan: old };
    const newOpt = { ...base, evWeeklyDepartures: conv.rows };
    const oldCfg = { optimizer: oldOpt, schedule: { timezone: TZ } };
    const newCfg = { optimizer: newOpt, schedule: { timezone: TZ } };
    plans += 1;
    // Zwei alte Zeilen mit derselben Abfahrt (Folgetag der einen = Tag der
    // anderen): dann entscheidet die Reihenfolge, wessen Ziel/Ankunft gilt.
    const depKeys = old.filter((e) => e.departure).map((e) => `${OLD.departsNextDay(e) ? (e.day % 7) + 1 : e.day} ${e.departure}`);
    if (new Set(depKeys).size < depKeys.length) ties += 1;
    if (n % TEILE !== teil) continue; // Zufallsfolge läuft in jeder Datei ganz durch, gerechnet wird nur der eigene Teil
    for (let t = startMs; t < startMs + 14 * 24 * H; t += 71 * 60_000) {
      const a = OLD.resolveEvWindow(oldOpt.evDepartureEnabled ? oldOpt : { ...oldOpt, evWeeklyPlan: [] }, TZ, t);
      const b = NEW.resolveEvWindow(newOpt.evDepartureEnabled ? newOpt : { ...newOpt, evWeeklyDepartures: [] }, TZ, t);
      assert.deepEqual(winKey(b), winKey(a), `Plan ${n} ${new Date(t).toISOString()} ${JSON.stringify(old)}`);
      assert.deepEqual(depKey(NEW.resolveEvDeparture(newCfg, t)), depKey(OLD.resolveEvDeparture(oldCfg, t)));
      assert.deepEqual(NEW.evOnceCleanupPatch(newCfg, t), OLD.evOnceCleanupPatch(oldCfg, t));
      if (a.window) windows += 1;
      points += 1;
    }
    for (let t = startMs; t < startMs + 14 * 24 * H; t += 13 * H + 11 * 60_000) {
      assert.deepEqual(NEW.buildEvTrips(newCfg, t), OLD.buildEvTrips(oldCfg, t), `Fahrten Plan ${n} ${new Date(t).toISOString()}`);
      assert.deepEqual(onceKey(NEW.describeEvOnce(newCfg, t)), onceKey(OLD.describeEvOnce(oldCfg, t)));
    }
  }
  assert.equal(plans, 120);
  // Über alle Teile sind es gut 80 % mit Fenster; ein einzelner Teil mit 15 Plänen schwankt darum.
  assert.ok(points > 30_000 / TEILE && windows > points * 0.7 && ties > 30, `${points} Zeitpunkte, ${windows} mit Fenster, ${ties} Pläne mit zwei Zeilen auf derselben Abfahrt`);
}

export function pruefeRueckumrechnung(teil) {
  const r = rng(424242);
  for (let n = 0; n < 80; n += 1) {
    const old = randomOldPlan(r);
    if (n % TEILE !== teil) continue;
    const conv = NEW.departuresFromLegacy(old, {}, { dropHelperArrivals: false, attachOrphanArrivals: false });
    const mirror = NEW.legacyFromDepartures(conv.rows);
    assert.equal(mirror.lost.length, 0);
    // 1.0.9 liest targetValue (in %), nicht minSocPct/tripSocPct
    const as109 = mirror.rows.map(({ day, arrival, departure, targetValue }) => ({ day, arrival, departure, targetValue, commuteKm: null }));
    const startMs = STARTS[n % STARTS.length];
    for (let t = startMs; t < startMs + 14 * 24 * H; t += 97 * 60_000) {
      const a = OLD.resolveEvWindow({ evWeeklyPlan: as109 }, TZ, t).window;
      const b = NEW.resolveEvWindow({ evWeeklyDepartures: conv.rows }, TZ, t).window;
      assert.deepEqual(a && { arr: a.arrivalMs, dep: a.departureMs, min: a.minSocPct }, b && { arr: b.arrivalMs, dep: b.departureMs, min: b.minSocPct }, JSON.stringify(old));
    }
  }
}
