// services/market-premium.js — eine gemeinsame Marktprämien-Rechnung (M34, C5).
//
// Linke Karte, „Tatsächlich (DV)“ und „Gesamteinnahmen“ zeigen genau dieses Ergebnis. Rein und
// deterministisch: keine Uhr, keine Ein-/Ausgabe.
//
// Recht (EEG Anlage 1): Marktprämie = anzulegender Wert (AW) − Marktwert, nie kleiner als null
// (Nr. 3.1.2 Satz 2, Nr. 4.1.2 Satz 2), je Anlage und Abrechnungszeitraum. Jahresmodus: Jahresmarktwert,
// Monatsmodus: Monatsmarktwert. Für einige alte Zeiträume ist die Null-Grenze oder die Formel nicht belegt
// (Entwurf 12.5): Dort rechnet DVhub wie bisher (ohne Null-Grenze) und kennzeichnet das Ergebnis.
//
// Rundung: gerechnet wird mit den genauen Werten, gerundet wird erst zur Ausgabe. Der genaue Satz steht
// in premiumCtKwhExact (3 Stellen), premiumCtKwh hat wie bisher 2 Stellen.

/** Monate, für die Null-Grenze oder Formel nicht belegt sind (Entwurf 12.5). Grenzmonate zählen dazu. */
export const UNCHECKED_MONTH_RANGES = Object.freeze([
  Object.freeze({ from: '0000-01', to: '2014-07' }), // bis 13.08.2013 keine Null-Grenze belegt, bis 31.07.2014 andere Formel
  Object.freeze({ from: '2021-01', to: '2021-07' }), // 01.01.–25.07.2021 kein Archivstand
]);

import { VLVS_MONTH_TABLE } from '../eeg-extension.js';

const MONTH_RE = /^\d{4}-\d{2}$/;
const round = (v, d) => {
  const f = 10 ** d;
  return Math.round((v + Number.EPSILON * Math.sign(v)) * f) / f;
};
const finite = (v) => (v === null || v === undefined || v === '' ? null : (Number.isFinite(Number(v)) ? Number(v) : null));

/** Ist die Rechnung für diesen Monat (YYYY-MM) rechtlich geprüft? */
export function isCheckedMonth(monthKey) {
  const m = String(monthKey || '');
  if (!MONTH_RE.test(m)) return false;
  return !UNCHECKED_MONTH_RANGES.some((r) => m >= r.from && m <= r.to);
}

/** Ist ein ganzes Jahr geprüft (für den Jahresmodus)? */
export function isCheckedYear(year) {
  for (let mo = 1; mo <= 12; mo += 1) {
    if (!isCheckedMonth(`${year}-${String(mo).padStart(2, '0')}`)) return false;
  }
  return true;
}

/**
 * Marktwerte zusammenführen. Eingaben je Jahr (wie getSolarMarketValueSummary sie liefert).
 * @param {Array<{year:number, monthlyCtKwhByMonth?:object, annualCtKwhByYear?:object, runningAnnualCtKwh?:number|null}>} summaries
 */
export function mergeMarketValueSummaries(summaries) {
  const out = { monthlyCtKwhByMonth: {}, annualCtKwhByYear: {}, runningAnnualCtKwhByYear: {} };
  for (const s of Array.isArray(summaries) ? summaries : []) {
    if (!s || typeof s !== 'object') continue;
    for (const [k, v] of Object.entries(s.monthlyCtKwhByMonth || {})) {
      const ct = finite(v);
      if (MONTH_RE.test(k) && ct != null) out.monthlyCtKwhByMonth[k] = ct;
    }
    for (const [k, v] of Object.entries(s.annualCtKwhByYear || {})) {
      const ct = finite(v);
      if (/^\d{4}$/.test(String(k)) && ct != null && ct > 0) out.annualCtKwhByYear[Number(k)] = ct;
    }
    const running = finite(s.runningAnnualCtKwh);
    const year = Number(s.year);
    // Ein laufender Wert gilt nur für sein eigenes Jahr, nie für ein anderes. Eine echte 0 oder ein negativer
    // Wert bleibt (die Quelle unterscheidet sie bewusst von „fehlt“, Codex 36811eee).
    if (Number.isInteger(year) && running != null) out.runningAnnualCtKwhByYear[year] = running;
  }
  return out;
}

function storedMonthValues(mv, year) {
  const out = [];
  for (let mo = 1; mo <= 12; mo += 1) {
    const ct = finite(mv?.monthlyCtKwhByMonth?.[`${year}-${String(mo).padStart(2, '0')}`]);
    if (ct != null) out.push(ct);
  }
  return out;
}

// Ersatz-Jahreswert: gespeicherte Monatswerte, gewichtet mit der gesetzlichen Monatstabelle der
// PV-Erzeugung aus § 51a Abs. 2 EEG (VLVS_MONTH_TABLE). Mit den amtlichen Werten nachgerechnet
// (Recherche 25.11.2026, Merkel): 2025 4,664 statt amtlich 4,508 (einfaches Mittel 6,170), 2024 4,730
// statt 4,624 (5,858), 2015 3,097 statt 3,086. In jeder Ansicht gleich, immer vorläufig.
function derivedAnnual(mv, year) {
  let wSum = 0; let ct = 0;
  for (let mo = 1; mo <= 12; mo += 1) {
    const v = finite(mv?.monthlyCtKwhByMonth?.[`${year}-${String(mo).padStart(2, '0')}`]);
    if (v == null) continue;
    wSum += VLVS_MONTH_TABLE[mo - 1];
    ct += VLVS_MONTH_TABLE[mo - 1] * v;
  }
  return wSum > 0 ? ct / wSum : null;
}

/**
 * Marktwert für einen Monat in einem Modus.
 * @returns {{ ctKwh:number, kind:string, provisional:boolean, runningMonths:number|null } | null}
 */
export function resolveMarketValue({ mode, monthKey, mv }) {
  const year = Number(String(monthKey).slice(0, 4));
  const official = finite(mv?.annualCtKwhByYear?.[year]);
  const running = finite(mv?.runningAnnualCtKwhByYear?.[year]);
  const annual = () => {
    if (official != null) return { ctKwh: official, kind: 'official_annual', provisional: false, runningMonths: null };
    const stored = storedMonthValues(mv, year);
    if (running != null) return { ctKwh: running, kind: 'running_annual', provisional: true, runningMonths: stored.length };
    // Ohne laufenden Wert (dvhub.online nicht erreichbar, Quelle „Öffentlich“): Ersatz aus den Monatswerten.
    const derived = derivedAnnual(mv, year);
    if (derived != null) return { ctKwh: derived, kind: 'derived_annual', provisional: true, runningMonths: stored.length };
    return null;
  };
  if (mode === 'monthly') {
    const monthly = finite(mv?.monthlyCtKwhByMonth?.[monthKey]);
    if (monthly != null) return { ctKwh: monthly, kind: 'official_monthly', provisional: false, runningMonths: null };
    // Ersatz aus dem ganzen Jahr (E8), immer als vorläufig gekennzeichnet.
    const fallback = annual();
    return fallback ? { ...fallback, kind: `${fallback.kind}_fallback`, provisional: true } : null;
  }
  return annual();
}

/**
 * Eine Marktprämie für einen Zeitraum.
 * @param {object} p
 * @param {'annual'|'monthly'} p.mode
 * @param {Array<{month:string, eligibleKwh:number}>} p.months förderfähige kWh je Monat (YYYY-MM)
 * @param {{ status:string, plantRates?:Array<{awCtKwh:number, weight:number}>, weightedApplicableValueCtKwh?:number|null, missingMonths?:string[] }} p.applicableValue
 * @param {object} p.mv Ergebnis von mergeMarketValueSummaries
 * @param {Array<string>} [p.displayMonths] Monate, deren Marktwert angezeigt wird, auch ohne kWh (Standard: months)
 */
export function computeMarketPremium({ mode = 'annual', months = [], applicableValue = {}, mv = {}, displayMonths = null } = {}) {
  const resolvedMode = mode === 'monthly' ? 'monthly' : 'annual';
  const list = (Array.isArray(months) ? months : [])
    .filter((m) => MONTH_RE.test(String(m?.month || '')))
    .map((m) => ({ month: m.month, eligibleKwh: Math.max(0, Number(m.eligibleKwh) || 0) }));
  const showMonths = Array.isArray(displayMonths) && displayMonths.length ? displayMonths : list.map((m) => m.month);
  const rates = Array.isArray(applicableValue?.plantRates)
    ? applicableValue.plantRates.filter((r) => finite(r?.awCtKwh) != null && Number(r?.weight) > 0)
    : [];
  const weightSum = rates.reduce((s, r) => s + Number(r.weight), 0);
  const awKnown = rates.length > 0 && weightSum > 0;
  const awCtKwh = awKnown ? rates.reduce((s, r) => s + Number(r.awCtKwh) * Number(r.weight), 0) / weightSum : null;

  // Marktwert je Monat (Anzeige auch ohne kWh und ohne AW).
  const mvByMonth = new Map();
  for (const month of new Set([...showMonths, ...list.map((m) => m.month)])) {
    mvByMonth.set(month, resolveMarketValue({ mode: resolvedMode, monthKey: month, mv }));
  }
  const checkedFor = (month) => (resolvedMode === 'annual' ? isCheckedYear(Number(month.slice(0, 4))) : isCheckedMonth(month));

  let eligibleKwh = 0;
  let premiumCt = 0;
  let mvWeightedCt = 0;
  let mvWeightKwh = 0;
  let missingMarketValue = false;
  let unchecked = false;
  let provisional = false;
  const kinds = new Set();
  let runningMonths = null;

  for (const m of list) eligibleKwh += m.eligibleKwh;
  for (const month of showMonths) {
    const v = mvByMonth.get(month);
    if (!v) continue;
    kinds.add(v.kind);
    if (v.provisional) provisional = true;
    if (v.runningMonths != null) runningMonths = runningMonths == null ? v.runningMonths : Math.min(runningMonths, v.runningMonths);
    if (!checkedFor(month)) unchecked = true;
  }
  for (const m of list) {
    const v = mvByMonth.get(m.month);
    if (!v) {
      if (m.eligibleKwh > 0) missingMarketValue = true;
      continue;
    }
    if (!checkedFor(m.month)) unchecked = true;
    mvWeightedCt += m.eligibleKwh * v.ctKwh;
    mvWeightKwh += m.eligibleKwh;
    if (!awKnown) continue;
    const floor = checkedFor(m.month);
    // Null-Grenze je Anlage und Zeitraum (E6); der Marktwert ist im Zeitraum fest.
    const rate = rates.reduce((s, r) => {
      const d = Number(r.awCtKwh) - v.ctKwh;
      return s + (floor ? Math.max(0, d) : d) * Number(r.weight);
    }, 0) / weightSum;
    premiumCt += m.eligibleKwh * rate;
  }

  // Marktwert zur Anzeige: nach förderfähigen kWh gewichtet, ohne kWh der Wert des (einzigen) Zeitraums.
  let marketValueCtKwh = null;
  if (mvWeightKwh > 0 && !missingMarketValue) marketValueCtKwh = mvWeightedCt / mvWeightKwh;
  else if (!missingMarketValue) {
    const distinct = [...new Set(showMonths.map((mo) => mvByMonth.get(mo)?.ctKwh).filter((x) => x != null))];
    if (distinct.length === 1) marketValueCtKwh = distinct[0];
  }

  let reason = null;
  if (!awKnown) reason = applicableValue?.status && applicableValue.status !== 'ok' && applicableValue.status !== 'override'
    ? applicableValue.status
    : 'aw_missing';
  else if (missingMarketValue) reason = 'market_value_missing';

  const computable = awKnown && !missingMarketValue;
  let premiumCtKwhExact = null;
  if (computable) {
    if (eligibleKwh > 0) premiumCtKwhExact = premiumCt / eligibleKwh;
    else if (marketValueCtKwh != null) {
      premiumCtKwhExact = rates.reduce((s, r) => {
        const d = Number(r.awCtKwh) - marketValueCtKwh;
        return s + (unchecked ? d : Math.max(0, d)) * Number(r.weight);
      }, 0) / weightSum;
    }
  }
  return {
    mode: resolvedMode,
    applicableValueCtKwh: awCtKwh == null ? null : round(awCtKwh, 3),
    applicableValueStatus: applicableValue?.status || null,
    missingApplicableValueMonths: Array.isArray(applicableValue?.missingMonths) ? applicableValue.missingMonths : [],
    marketValueCtKwh: marketValueCtKwh == null ? null : round(marketValueCtKwh, 3),
    marketValueKind: kinds.size === 1 ? [...kinds][0] : (kinds.size > 1 ? 'mixed' : null),
    provisional,
    runningMonths: provisional ? runningMonths : null,
    eligibleKwh: round(eligibleKwh, 2),
    premiumCtKwhExact: premiumCtKwhExact == null ? null : round(premiumCtKwhExact, 3),
    premiumCtKwh: premiumCtKwhExact == null ? null : round(premiumCtKwhExact, 2),
    premiumEur: computable ? round(premiumCt / 100, 2) : null,
    unchecked,
    reason,
  };
}
