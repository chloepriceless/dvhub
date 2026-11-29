/**
 * Zahl oder null. Anders als Number() bzw. toFiniteNumber() werden fehlende Angaben
 * (null, undefined, leerer Text, true/false) nie zu 0 oder 1 — eine echte 0 bleibt 0.
 */
export function finiteOrNull(value) {
  if (typeof value === 'string' ? value.trim() === '' : typeof value !== 'number') return null;
  return toFiniteNumber(value);
}

// Bis M34 speicherte DVhub einen fehlenden Marktwert (null) als 0 ct; dann kam der ganze anzulegende
// Wert als Marktprämie heraus. Eine echte 0 aus einer Quelle, die „fehlt“ und 0 unterscheidet, trägt
// deshalb diesen Zusatz an der Herkunft (source). Eine 0 ohne ihn ist eine Altlast.
export const CONFIRMED_ZERO_SUFFIX = ':confirmed-zero';

/** Herkunft (source) einer Marktwert-Zeile: Eine 0 wird als bestätigt gekennzeichnet. */
export function solarMarketValueSource(ctKwh, source) {
  return ctKwh === 0 ? `${source}${CONFIRMED_ZERO_SUFFIX}` : source;
}

/**
 * Gespeicherte Marktwerte eines Jahres (beide Datenbanken). Eine unbestätigte 0 gilt als fehlend: Sie
 * macht ein Jahr nicht „vollständig“ und wird nachgeholt (höchstens einmal am Tag). Nennt die Quelle
 * wirklich 0, ist sie danach bestätigt und wird nicht weiter abgefragt.
 * @param {Array<{scope: string, key: string, ctKwh: number, source?: string}>} entries
 */
export function summarizeSolarMarketValueRows(entries) {
  const summary = { monthlyCtKwhByMonth: {}, annualCtKwhByYear: {} };
  for (const { scope, key, ctKwh, source } of entries) {
    const ct = finiteOrNull(ctKwh);
    if (ct === null || (ct === 0 && !String(source || '').endsWith(CONFIRMED_ZERO_SUFFIX))) continue;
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
