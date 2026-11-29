/**
 * Zahl oder null. Anders als Number() bzw. toFiniteNumber() werden fehlende Angaben
 * (null, undefined, leerer Text, true/false) nie zu 0 oder 1 — eine echte 0 bleibt 0.
 */
export function finiteOrNull(value) {
  if (typeof value === 'string' ? value.trim() === '' : typeof value !== 'number') return null;
  return toFiniteNumber(value);
}

/**
 * Marktwert Solar (ct/kWh) oder null. Genau 0 gilt als „fehlt“: Bis M34 wurde ein fehlender Wert (null)
 * als 0 gespeichert, und dann kam der ganze anzulegende Wert als Marktprämie heraus. Amtliche Werte haben
 * drei Nachkommastellen; negative Monatswerte bleiben gültig.
 */
export function solarMarketValueOrNull(value) {
  return finiteOrNull(value) || null;
}

/**
 * Gespeicherte Marktwerte eines Jahres (beide Datenbanken). Alte Nullen fehlen hier: Sie gelten nicht,
 * zählen nicht als „Jahr vollständig“ und werden deshalb nachgeholt.
 * @param {Array<{scope: string, key: string, ctKwh: number}>} entries
 */
export function summarizeSolarMarketValueRows(entries) {
  const summary = { monthlyCtKwhByMonth: {}, annualCtKwhByYear: {} };
  for (const { scope, key, ctKwh } of entries) {
    const ct = solarMarketValueOrNull(ctKwh);
    if (ct === null) continue;
    if (scope === 'monthly') summary.monthlyCtKwhByMonth[key] = ct;
    else if (scope === 'annual') summary.annualCtKwhByYear[key] = ct;
    else if (scope === 'running') summary.runningAnnualCtKwh = ct;
  }
  return summary;
}

export function toFiniteNumber(value, fallback = null) {
  const numericValue = Number(value);
  return Number.isFinite(numericValue) ? numericValue : fallback;
}
