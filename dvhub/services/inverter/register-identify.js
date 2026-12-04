// Gerätekennung über ein Kennungsregister (identify.kind 'register', 04.12.2026): Schlüssel, an den eine Erkennung
// gebunden ist. Eine Erkennung gilt nur für genau dieses Profil (Hersteller + Kennungsregel) — wechselt das Profil bei
// gleicher Adresse, muss neu erkannt werden (Codex 53531634 P1).
export function registerIdentifyKey(cfg) {
  const idc = cfg?.identify || {};
  return JSON.stringify([cfg?.manufacturer ?? null, idc.fc ?? null, idc.address ?? null, idc.quantity ?? null,
    idc.accept ?? null, idc.asciiPrefix ?? null, idc.asciiContains ?? null, idc.range ?? null, idc.scale ?? null]);
}

// Passt ein erkanntes Gerät (state.victron.device) zum Profil? Sungrow (kind 'sungrow') wie bisher, Kennungsregister
// nur mit gleichem Schlüssel; ein Gerät der jeweils anderen Erkennungsart gilt nie.
export function deviceMatchesIdentify(cfg, device) {
  const kind = cfg?.identify?.kind;
  const devKind = device?.kind ?? 'sungrow';
  if (kind === 'register') return devKind === 'register' && device.identifyKey === registerIdentifyKey(cfg);
  return devKind !== 'register';
}

// Wie viele Register die Kennung lesen muss.
export function identifyQuantity(idc = {}) {
  const asciiLen = typeof idc.asciiPrefix === 'string' ? Math.ceil(idc.asciiPrefix.length / 2) : 0;
  return Math.max(1, Number(idc.quantity) || 0, asciiLen);
}

const asciiOf = (regs, swap = false) => (regs || []).map((w) => {
  const hi = (Number(w) >> 8) & 0xff; const lo = Number(w) & 0xff;
  return String.fromCharCode(swap ? lo : hi, swap ? hi : lo);
}).join('');
const squash = (s) => s.replace(/[\s\0]+/g, '').toUpperCase();

// Kennung auswerten (05.12.2026, Plausibilitätsprüfung nach Plexlog-Art für Hersteller ohne eigenes Kennungsregister):
// - accept:        Zahl im ersten Register (Deye-Gerätetyp)
// - asciiPrefix:   Text beginnt mit … (Huawei, SolarEdge)
// - asciiContains: Text enthält …, Groß/Klein und Leerzeichen egal, auch mit vertauschten Bytes je Register (SolaX
//                  „Solax“, GoodWe „GW“, Kostal „KOSTAL“) — so prüft auch Plexlog
// - range:         Wert × scale liegt in einem der Fenster [[min, max], …] (Netzfrequenz 47–53 / 57–63 Hz)
// retry: true heißt „noch nicht plausibel, später neu lesen“ (z. B. 0 Hz im Stillstand) — ein fremder Text ist dagegen
// endgültig, bis Profil oder Adresse wechseln.
export function evaluateIdentify(idc = {}, regs = []) {
  const raw = Number(regs?.[0]);
  const idRaw = Number.isFinite(raw) ? raw : null;
  if (Array.isArray(idc.range)) {
    const value = idRaw == null ? null : idRaw * (Number(idc.scale) || 1);
    const supported = value != null && idc.range.some(([lo, hi]) => value >= Number(lo) && value <= Number(hi));
    return { supported, retry: !supported, idRaw, idText: value == null ? null : String(Math.round(value * 100) / 100) };
  }
  const ascii = asciiOf(regs);
  const idText = (typeof idc.asciiPrefix === 'string' || idc.asciiContains != null) ? ascii.replace(/\0+$/, '').trim() : null;
  if (Array.isArray(idc.accept)) return { supported: idc.accept.map(Number).includes(raw), retry: false, idRaw, idText };
  if (typeof idc.asciiPrefix === 'string') return { supported: ascii.startsWith(idc.asciiPrefix), retry: false, idRaw, idText };
  if (idc.asciiContains != null) {
    const wanted = (Array.isArray(idc.asciiContains) ? idc.asciiContains : [idc.asciiContains]).map((s) => squash(String(s)));
    const texts = [squash(ascii), squash(asciiOf(regs, true))];
    return { supported: wanted.some((w) => w && texts.some((t) => t.includes(w))), retry: false, idRaw, idText };
  }
  return { supported: false, retry: false, idRaw, idText };
}
