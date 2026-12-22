// services/optimizer/eos-capabilities.js -- antwortet ein EOS 0.4?
//
// DVhub unterstützt nur noch EOS 0.4 (Akkudoktor-EOS ab v0.4.0rc2; früher der
// eigene Fork DV-EOS dvhub-v0.4.0rc1.x = Upstream ab #1330 „complete GENETIC
// optimization", 17.09.2026). Ältere Stände (unser
// 0.3-Fork, der Maintainer-Branch, Upstream-main vor #1330) bekommen KEINE
// Konfiguration mehr geschrieben — sie werden nur noch erkannt, damit DVhub
// sagen kann, warum nichts passiert.
//
// Woran 0.4 zu erkennen ist (an v0.4.0rc1 gemessen):
//   - Intervall unter `optimization.genetic.interval_sec`, nicht unter
//     `optimization.interval`;
//   - Geräte als Abbildung nach `device_id` statt als Liste
//     (`devices.batteries` = {battery1: …}, `devices.electric_vehicles` = {}).
//
// Erkannt wird aus der Konfiguration selbst (GET /v1/config), nicht aus der
// Versionsnummer — die ist bei Entwicklungsständen nicht aussagekräftig.
// Auch nicht aus der Betriebsart (optimizer.eosProxy.mode): Python-DVhub-EOS
// und der native Dienst dvhub-optimize (local-native) sprechen dieselbe
// Schnittstelle; was der laufende Kern meldet, schickt DVhub (A14, 21.11.2026:
// dvhub-optimize ab 0.2.0 meldet D und E, 0.1.x meldete sie nicht).
// Die Fassungsnamen bleiben als Bezeichnung für Log und Status erhalten.

export const EOS_FLAVOR = Object.freeze({
  DV_FORK: 'dv-fork',
  UPSTREAM_DM: 'upstream-dm',
  UPSTREAM_MAIN: 'upstream-main',
  UPSTREAM_GENETIC: 'upstream-genetic',
  OHMRAKEL42: 'ohmrakel42',
  // Nur ein Teil der OHM-Merkmale: nichts schreiben, kein Lauf, kein Plan.
  OHMRAKEL42_UNCLEAR: 'ohmrakel42-unclear',
  UNKNOWN: 'unknown',
});

export const EOS_OHM_UNCLEAR_REASON = 'EOS sieht nach OHMRAKEL42 aus, aber nicht alle Merkmale passen. DVhub schreibt nichts und übernimmt keinen Plan.';
export const EOS_UNSUPPORTED_REASON = 'EOS-Version wird nicht mehr unterstützt — DVhub braucht EOS 0.4';

// Frühester Ladestart am Fahrzeug (Gegenstück zu min_soc_deadline_datetime):
// vorher plant EOS keine Ladung. Nur damit darf DVhub das Auto schon vor dem
// Anstecken anmelden (ev-registration.js). Der Name steht NUR hier — kommt
// das Feld in EOS unter anderem Namen, genügt diese eine Zeile.
export const EOS_EV_CHARGE_START_FIELD = 'charge_start_datetime';

// Wert der Energie über dem Mindestziel am Fahrzeug, Stufen
// [[soc_percentage, amount_per_kwh], …] (EOS-Erweiterung „Max-Ladestand wenn
// günstig“, unser E, Upstream-PR #1532). DVhub-EOS und dvhub-optimize ab 0.2.0
// kennen es; Vanilla v0.4.0rc3 und dvhub-optimize 0.1.x nicht — dann bleibt es
// beim Mindestziel (ev-targets.js). Der Name steht NUR hier: ändert er sich im
// Upstream-PR, genügt diese eine Zeile.
export const EOS_EV_SOC_VALUE_FIELD = 'soc_value_steps';

// Obergrenzen unserer OHM-Version: Darüber lehnt EOS das Auto (je Betrag) bzw.
// den ganzen Lauf ab (Kapazität × höchster Betrag). Übliche Werte liegen weit
// darunter (unter 1 €/kWh).
const SOC_VALUE_MAX_PER_KWH = 10_000;
const SOC_VALUE_MAX_TOTAL = 10_000_000;

/**
 * Wertstufen so prüfen wie EOS (PR pr/ev-soc-value 04ba0dc:
 * devicesabc.validate_soc_value_steps und der Überlauf-Check am Fahrzeug):
 * SoC endlich in ]0, 100], streng steigend; Beträge endlich, ≥ 0, nicht
 * steigend; Kapazität × erster Betrag endlich. Einheit: € je GESPEICHERTER kWh
 * (AC-Preis ÷ Ladewirkungsgrad). Ungültig oder leer → null: dann geht keine
 * Wertung an EOS, statt dass EOS das ganze Fahrzeug ablehnt.
 * @returns {Array<[number, number]>|null}
 */
export function validSocValueSteps(steps, { capacityWh = 50000 } = {}) {
  if (!Array.isArray(steps) || !steps.length) return null;
  const out = [];
  for (const st of steps) {
    if (!Array.isArray(st) || st.length !== 2) return null;
    const soc = Number(st[0]);
    const amount = Number(st[1]);
    if (!Number.isFinite(soc) || !(soc > 0 && soc <= 100)) return null;
    if (!Number.isFinite(amount) || amount < 0 || amount > SOC_VALUE_MAX_PER_KWH) return null;
    const prev = out[out.length - 1];
    if (prev && (soc <= prev[0] || amount > prev[1])) return null;
    out.push([soc, amount]);
  }
  const total = Number(capacityWh) / 1000 * out[0][1];
  if (!Number.isFinite(total) || total > SOC_VALUE_MAX_TOTAL) return null;
  return out;
}

// Netzbezugs-Grenze am Wechselrichter (W, null = aus), Netzanschluss-Grenze
// aus DVhub (services/grid-connection). Gibt es nur in unserem EOS.
export const EOS_GRID_IMPORT_LIMIT_FIELD = 'max_grid_import_power_w';

// Schwellen-Peak-Shaving (unser EOS, PR D #1531 auf der Netzbezugs-Grenze, auch
// dvhub-optimize ab 0.2.0; nicht in Vanilla v0.4.0rc3 und dvhub-optimize 0.1.x):
// optionales Feld an JEDER Akku-Instruktion des Plans
// (GET /v1/energy-management/plan, FRBCInstruction). W, null = aus. In Slots,
// in denen der Plan den Akku hält, deckt der Akku den Netzbezug über der
// Schwelle trotzdem. EOS schreibt dort `max_grid_import_power_w` hinein.
export const EOS_PEAK_SHAVING_THRESHOLD_FIELD = 'peak_shaving_threshold_w';
// Darüber ist es „aus“: DVhub hebt EOS' Grenze mit 1 GW auf
// (grid-connection EOS_GRID_IMPORT_OFF_W); ein Hausanschluss hat höchstens
// 2 MW (grid-connection MAX_LIMIT_W).
export const PEAK_SHAVING_THRESHOLD_MAX_W = 2_000_000;

// Die Abschnitte, in denen EOS Geräte führt. #1330 hat sie von Listen auf
// Abbildungen nach device_id umgestellt — an genau einer davon lässt sich die
// Fassung ablesen, ohne dass ein Gerät konfiguriert sein muss.
const DEVICE_SECTIONS = ['batteries', 'inverters', 'electric_vehicles', 'home_appliances'];

const isObj = (v) => !!v && typeof v === 'object' && !Array.isArray(v);
// `in` statt Wahrheitsprüfung: EOS liefert unbelegte Schlüssel als null aus —
// vorhanden-aber-null heißt „kennt den Schlüssel", nicht „kennt ihn nicht".
const hasKey = (o, k) => isObj(o) && Object.prototype.hasOwnProperty.call(o, k);

/**
 * EOS mit OHMRAKEL42 (Branch ohmrakel42, geprüft an d3745ea0)? Erkannt wird es
 * NUR an eigenen Merkmalen: dem `search`-Block, der Planung direkt unter
 * `optimization` und dem Netzanschluss als eigenem Abschnitt. `search` mit
 * diesen Schlüsseln und `grid_connection` gibt es weder in 0.4.0rc3 (525dad18)
 * noch in unserem af0059e5 oder in main (c563043a). Alte Felder wie
 * optimization.algorithm oder optimization.genetic.* zählen nicht: Unsere
 * OHM-Version zeigt sie als veraltet weiter an. `devices.batteries` kann bei
 * einem frischen EOS leer sein und zählt deshalb auch nicht.
 * @returns {boolean|null} true = eindeutig, false = kein Merkmal von OHM,
 *   null = nur ein Teil davon. Dann schreibt DVhub nichts: In GENETIC-Form
 *   könnte es ein OHM treffen und umgekehrt.
 */
function isOhmrakel42Config(optimization, devices, directMarketingFlag) {
  const search = optimization && optimization.search;
  const grid = devices && devices.grid_connection;
  const searchKeys = ['effort', 'time_budget_seconds'];
  const gridKeys = ['import_limit_w', 'export_limit_w', 'import_limit_penalty_eur_per_kwh'];
  if (![...searchKeys.map((k) => hasKey(search, k)), ...gridKeys.map((k) => hasKey(grid, k))].some(Boolean)) return false;
  const complete = directMarketingFlag
    && ['interval_sec', 'horizon_hours', 'tail_horizon_hours', 'terminal_value_mode', 'penalties'].every((k) => hasKey(optimization, k))
    && searchKeys.every((k) => hasKey(search, k)) && gridKeys.every((k) => hasKey(grid, k));
  return complete ? true : null;
}

/**
 * @param {object|null} config  Antwort von GET /v1/config
 * @param {{version?: string}} [health] Antwort von GET /v1/health
 * @returns {{flavor: string, version: string|null, reachable: boolean,
 *   supported: boolean|null, reason: string|null, detectedAt: number}}
 *   `supported` ist null, solange EOS nicht erreichbar war.
 */
export function detectEosCapabilities(config, health = {}) {
  const cfg = isObj(config) ? config : null;
  const optimization = cfg && isObj(cfg.optimization) ? cfg.optimization : null;
  const genetic = optimization && isObj(optimization.genetic) ? optimization.genetic : null;
  const feedintariff = cfg && isObj(cfg.feedintariff) ? cfg.feedintariff : null;
  const devices = cfg && isObj(cfg.devices) ? cfg.devices : null;

  const directMarketingFlag = hasKey(feedintariff, 'direct_marketing_enabled');
  const optimizationInterval = hasKey(optimization, 'interval');
  const geneticIntervalSec = hasKey(genetic, 'interval_sec');
  // `isObj` schließt Arrays aus, eine leere Abbildung bleibt also erkennbar.
  const deviceMap = DEVICE_SECTIONS.some((k) => isObj(devices && devices[k]));

  const ohmMatch = isOhmrakel42Config(optimization, devices, directMarketingFlag);
  const ohmrakel42 = ohmMatch === true;

  let flavor = EOS_FLAVOR.UNKNOWN;
  if (ohmrakel42) flavor = EOS_FLAVOR.OHMRAKEL42;
  else if (ohmMatch === null) flavor = EOS_FLAVOR.OHMRAKEL42_UNCLEAR;
  else if (directMarketingFlag && optimizationInterval) flavor = EOS_FLAVOR.UPSTREAM_DM;
  else if (geneticIntervalSec && !optimizationInterval) {
    flavor = (deviceMap || directMarketingFlag) ? EOS_FLAVOR.UPSTREAM_GENETIC : EOS_FLAVOR.UPSTREAM_MAIN;
  } else if (optimizationInterval) flavor = EOS_FLAVOR.DV_FORK;

  // Lastabhängige Wirkungsgradkurve (Akkudoktor-EOS PR #1375, in DV-EOS ab
  // dvhub-v0.4.0rc1.4): erkennbar am Feld im konfigurierten Wechselrichter —
  // EOS liefert unbelegte Felder als null mit aus. Ohne Wechselrichter in der
  // Config (allererster Sync) bleibt es false; der nächste Sync holt es nach.
  const inverters = devices && isObj(devices.inverters) ? Object.values(devices.inverters) : [];
  // OHMRAKEL42 nimmt sie immer an, über ein Geräteprofil (eos-ohmrakel.js).
  const inverterEfficiencyCurve = ohmrakel42 || inverters.some((inv) => hasKey(inv, 'dc_to_ac_efficiency_curve'));
  // Eigene Netzbezugs-Grenze (unser EOS, nicht Vanilla v0.4.0rc3): erkennbar am
  // Feld im konfigurierten Wechselrichter, wie die Kurve. Ohne Wechselrichter
  // (allererster Sync) false — eos-config-sync erkennt nach dem PUT neu.
  // OHMRAKEL42 führt sie am Netzanschluss (devices.grid_connection).
  const gridImportLimit = ohmrakel42 || inverters.some((inv) => hasKey(inv, EOS_GRID_IMPORT_LIMIT_FIELD));
  // Fitness-Cache-Grenze (PR #1376) und feste Zeitzone (PR #1377), DV-EOS rc1.5.
  // Reiner GENETIC-Wert: an OHMRAKEL42 nie senden, auch wenn es ihn anzeigt.
  const fitnessCacheLimit = !ohmrakel42 && hasKey(genetic, 'fitness_cache_max_entries');
  const general = cfg && isObj(cfg.general) ? cfg.general : null;
  const timezoneOverride = hasKey(general, 'timezone_override');
  // SciPy-freie Eigenverbrauchstabelle als Schalter (PR #1378, DV-EOS rc1.6).
  const selfConsumptionInterpolator = hasKey(optimization, 'self_consumption_interpolator');
  // Meldung nach jedem fertigen Lauf (ems.notify_url, DV-EOS rc1.9).
  const ems = cfg && isObj(cfg.ems) ? cfg.ems : null;
  const solutionNotify = hasKey(ems, 'notify_url');
  // Läufe zur vollen Viertelstunde starten (rc1.11).
  const startOnBoundary = hasKey(ems, 'start_on_interval_boundary');
  // Frühester Ladestart fürs Auto: Akku und Auto teilen in EOS dasselbe
  // Modell (BatteriesCommonSettings), das Feld steht also auch an battery1 —
  // erkennbar, ohne dass ein Auto angemeldet ist.
  const evDevices = ['batteries', 'electric_vehicles']
    .flatMap((k) => (devices && isObj(devices[k]) ? Object.values(devices[k]) : []));
  const evChargeStart = evDevices.some((d) => hasKey(d, EOS_EV_CHARGE_START_FIELD));
  // Wertstufen am Auto: wie der Ladestart im gemeinsamen Modell, also auch an battery1.
  const evSocValue = evDevices.some((d) => hasKey(d, EOS_EV_SOC_VALUE_FIELD));

  const reachable = !!cfg;
  const supported = reachable ? (ohmrakel42 || (flavor === EOS_FLAVOR.UPSTREAM_GENETIC && deviceMap)) : null;

  return {
    flavor,
    version: (isObj(health) && health.version) || null,
    reachable,
    supported,
    reason: supported !== false ? null : ohmMatch === null ? EOS_OHM_UNCLEAR_REASON : EOS_UNSUPPORTED_REASON,
    inverterEfficiencyCurve,
    inverterConfigured: inverters.length > 0,
    gridImportLimit,
    fitnessCacheLimit,
    timezoneOverride,
    selfConsumptionInterpolator,
    solutionNotify,
    startOnBoundary,
    evChargeStart,
    evSocValue,
    detectedAt: Date.now(),
  };
}

/**
 * Verrät die Antwort auf einen PUT /v1/config/… ein OHMRAKEL42, auch ein nicht
 * eindeutiges? EOS antwortet darauf mit seiner ganzen Config. So fällt ein
 * Wechsel hinter derselben Adresse ohne zusätzliche Anfrage auf. Danach wird
 * immer neu erkannt. Jede andere Antwort: false.
 */
export function isOhmrakel42Answer(data) {
  return isObj(data) && [EOS_FLAVOR.OHMRAKEL42, EOS_FLAVOR.OHMRAKEL42_UNCLEAR].includes(detectEosCapabilities(data).flavor);
}

/**
 * Schreibzugriff auf ein nicht eindeutiges EOS? Jede Stelle, die EOS anspricht
 * (Abgleich, Prognose-Brücke, Adapter), fragt hier vor dem Senden. Nur GET ist
 * dann erlaubt (Codex a7705378).
 * @returns {{ok:false, error:string}|null} fertige Antwort statt der Anfrage, sonst null
 */
export function blockedEosWrite(state, method) {
  return method !== 'GET' && state?.optimizer?.eos?.flavor === EOS_FLAVOR.OHMRAKEL42_UNCLEAR
    ? { ok: false, error: 'eos_ohmrakel42_unclear' } : null;
}

/**
 * Welche Felder am Auto kennt OHMRAKEL42 laut Antwort auf einen PUT? Die
 * Antwort ist die ganze Config. Ohne Akku und Auto darin ist das nicht zu
 * sehen: null. Auch bei jeder anderen Antwort: null.
 * @returns {{evChargeStart:boolean, evSocValue:boolean}|null}
 */
export function ohmEvFieldsInAnswer(data) {
  if (!isObj(data) || detectEosCapabilities(data).flavor !== EOS_FLAVOR.OHMRAKEL42) return null;
  const devices = [data.devices.batteries, data.devices.electric_vehicles].flatMap((d) => (isObj(d) ? Object.values(d) : []));
  if (!devices.length) return null;
  const { evChargeStart, evSocValue } = detectEosCapabilities(data);
  return { evChargeStart, evSocValue };
}

/**
 * Erkennung mit Gedächtnis. `request(baseUrl, method, path, body)` liefert
 * `{ ok, data, error }` (Signatur von eos-config-sync.eosHttpRequest).
 * Ein Fehlversuch wird NICHT gemerkt — sonst bliebe ein kurz nicht
 * erreichbares EOS für die ganze Frist als unerreichbar hängen.
 */
export function createEosCapabilityProbe({ request, ttlMs = 5 * 60 * 1000 } = {}) {
  let cached = null;   // { baseUrl, at, caps }

  async function get(baseUrl) {
    const now = Date.now();
    if (cached && cached.baseUrl === baseUrl && (now - cached.at) < ttlMs) return cached.caps;
    const cfgRes = await request(baseUrl, 'GET', '/v1/config');
    if (!cfgRes || !cfgRes.ok) {
      // EOS rechnet gerade (ein Kern) und antwortet nicht rechtzeitig: die
      // zuletzt erkannte Fassung gilt weiter. Sonst fiele ein Abgleich aus,
      // nur weil EOS beschäftigt ist (prod 2026-10-01).
      if (cached && cached.baseUrl === baseUrl) return cached.caps;
      return detectEosCapabilities(null, {});
    }
    let version = null;
    const healthRes = await request(baseUrl, 'GET', '/v1/health');
    if (healthRes && healthRes.ok && healthRes.data) version = healthRes.data.version || null;
    const caps = detectEosCapabilities(cfgRes.data, { version });
    cached = { baseUrl, at: now, caps };
    return caps;
  }

  return { get, reset: () => { cached = null; } };
}

const isBatteryInstruction = (e) => isObj(e) && e.type === 'FRBCInstruction'
  && (!e.actuator_id || String(e.actuator_id).startsWith('battery'));

/**
 * Schwelle einer Akku-Instruktion (W, ganzzahlig) oder null: fehlt, null,
 * ungültig, negativ oder „aus“ (über PEAK_SHAVING_THRESHOLD_MAX_W).
 */
export function peakShavingThresholdW(instruction) {
  if (!isObj(instruction)) return null;
  const raw = instruction[EOS_PEAK_SHAVING_THRESHOLD_FIELD];
  if (raw === null || raw === undefined || raw === '' || typeof raw === 'boolean') return null;
  const w = Number(raw);
  if (!Number.isFinite(w) || w < 0 || w > PEAK_SHAVING_THRESHOLD_MAX_W) return null;
  return Math.round(w);
}

/**
 * Fähigkeiten, die nur am Plan zu sehen sind (nicht an GET /v1/config):
 * `peakShavingThreshold` = mindestens eine Akku-Instruktion kennt den
 * Schlüssel (auch mit null — dann ist nur gerade keine Grenze gesetzt).
 */
export function detectPlanCapabilities(instructions) {
  const list = Array.isArray(instructions) ? instructions : [];
  return {
    peakShavingThreshold: list.some((e) => isBatteryInstruction(e) && hasKey(e, EOS_PEAK_SHAVING_THRESHOLD_FIELD)),
  };
}
