// Gerätekennung über ein Kennungsregister (identify.kind 'register', 04.12.2026): Schlüssel, an den eine Erkennung
// gebunden ist. Eine Erkennung gilt nur für genau dieses Profil (Hersteller + Kennungsregel) — wechselt das Profil bei
// gleicher Adresse, muss neu erkannt werden (Codex 53531634 P1).
export function registerIdentifyKey(cfg) {
  const idc = cfg?.identify || {};
  return JSON.stringify([cfg?.manufacturer ?? null, idc.fc ?? null, idc.address ?? null, idc.quantity ?? null,
    idc.accept ?? null, idc.asciiPrefix ?? null]);
}

// Passt ein erkanntes Gerät (state.victron.device) zum Profil? Sungrow (kind 'sungrow') wie bisher, Kennungsregister
// nur mit gleichem Schlüssel; ein Gerät der jeweils anderen Erkennungsart gilt nie.
export function deviceMatchesIdentify(cfg, device) {
  const kind = cfg?.identify?.kind;
  const devKind = device?.kind ?? 'sungrow';
  if (kind === 'register') return devKind === 'register' && device.identifyKey === registerIdentifyKey(cfg);
  return devKind !== 'register';
}
