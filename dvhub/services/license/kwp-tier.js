// services/license/kwp-tier.js
//
// Für die Lizenzstufe zählt nur die Zahl vor dem Komma (Christin 2026-11-29):
// 24,2 und 24,99 kWp passen in eine 24-kWp-Lizenz, 25 kWp nicht. Vorher gab es
// eine Lücke: Pro XS endet bei 24 kWp, Pro XL beginnt bei 25 kWp, und eine Anlage
// mit 24,2 kWp verlor sofort alle Pro-Funktionen.
// public/settings.js (pvPlantsLicenseCapWarning) rechnet gleich; beide anpassen.

/** Entfernt binäre Reste vom Addieren (0.2 + 20.9 + 3.9 = 24.999999999999996 → 25). */
export function cleanKwp(kwp) {
  return Math.round(Number(kwp) * 1e6) / 1e6;
}

/** Passt die Anlage in die Lizenzstufe? */
export function fitsLicensedKwp(systemKwp, maxKwp) {
  return Math.floor(cleanKwp(systemKwp)) <= maxKwp;
}
