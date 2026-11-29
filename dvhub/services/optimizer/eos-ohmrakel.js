// services/optimizer/eos-ohmrakel.js -- Übersetzung für EOS mit OHMRAKEL42 (Beta).
//
// OHMRAKEL42 (Akkudoktor-EOS, Branch ohmrakel42, geprüft an d3745ea0) ersetzt
// GENETIC. Die Endpunkte heißen gleich, die Einstellungen nicht: Kapazität und
// Leistungen stehen in `profile_adjustment`, Wirkungsgrade und Kurve in
// Geräteprofilen (/v1/profile), die Netzbezugsgrenze in `grid_connection`,
// Raster und Zeiträume direkt unter `optimization`. Die alten Gerätefelder
// nimmt OHM mit HTTP 200 an und verwirft sie still — darunter die
// Netzlade-Sperre `max_ac_charge_power_w: 0`.
//
// Ein HTTP 200 beweist hier also nichts. Deshalb:
//   1. Vor jedem Lauf liest DVhub die Einstellungen zurück (verifyOhmConfig).
//      Weicht etwas ab, startet kein Lauf.
//   2. Nach dem Lauf liest DVhub noch einmal zurück und vergleicht die Werte,
//      mit denen der Lauf wirklich gerechnet hat (verifyOhmSolution).
//   3. Nur ein so geprüfter Plan wird übernommen (ohmPlanRejection). Die
//      Freigabe gehört zur Kennung dieses einen Plans.
//
// Dieses Modul rechnet nur um und vergleicht; HTTP macht eos-config-sync.js.

import { EOS_EV_CHARGE_START_FIELD, EOS_EV_SOC_VALUE_FIELD, EOS_FLAVOR } from './eos-capabilities.js';
import { eosGridImportLimitW, EOS_GRID_IMPORT_OFF_W, victronLimitExtra } from '../grid-connection/index.js';
import { eosPeakShavingTargetW } from '../peak-shaving/index.js';
import { deriveTerminalValue } from './terminal-value.js';

export const OHM_BATTERY_PROFILE = 'dvhub-battery';
export const OHM_VEHICLE_PROFILE = 'dvhub-ev';
export const OHM_INVERTER_PROFILE = 'dvhub-inverter';
// Standard beider Fassungen (PROD und OHM). DVhub sendet die Stufen bei OHM
// ausdrücklich, weil dort eine leere Liste den Verkauf sperrt.
export const OHM_GRID_EXPORT_RATES = Object.freeze([0.25, 0.5, 0.75, 1.0]);
// Werte, mit denen unser PROD-EOS rechnet (dort EOS-Standard). Die Strafe für
// die Netzbezugsgrenze steht bei OHM nicht in penalties, sondern am Anschluss.
export const OHM_PENALTIES = Object.freeze({ ev_soc_miss: 10, ac_charge_break_even: 1.0, battery_full_charge_miss: 10 });
export const OHM_IMPORT_LIMIT_PENALTY = 10;
export const OHM_NATIVE_SOLUTION_PATH = '/v1/energy-management/optimization/solution/OHMRAKEL42';
// EOS-Standard, wenn DVhub keinen Referenzpunkt mitschickt.
const DEFAULT_REFERENCE_FRACTION = 0.06;

const isObj = (v) => !!v && typeof v === 'object' && !Array.isArray(v);
const isNum = (v) => typeof v === 'number' && Number.isFinite(v);

/** Läuft laut letzter Erkennung ein OHMRAKEL42? */
export const isOhmState = (state) => state?.optimizer?.eos?.flavor === EOS_FLAVOR.OHMRAKEL42;

/** Wie isOhmState, auch bei nicht eindeutiger Erkennung: ohne Freigabe gilt kein Plan. */
export const isOhmLikeState = (state) => isOhmState(state) || state?.optimizer?.eos?.flavor === EOS_FLAVOR.OHMRAKEL42_UNCLEAR;

/** Stammt die Lösung bzw. der Plan laut eigener Kennung von OHMRAKEL42? */
export function isOhmDocument(doc) {
  return /ohmrakel42/i.test(String(doc?.id ?? '')) || /ohmrakel42/i.test(String(doc?.comment ?? ''));
}

// ── Schreiben ────────────────────────────────────────────────────────────────

const flatCurve = (eta) => ({ c_rate: [0, 1], efficiency: [eta, eta], interpolation: 'linear', out_of_range_behavior: 'clamp_to_nearest' });

/**
 * Batterieprofil mit festen Wirkungsgraden und fester Leistung, unabhängig von
 * Ladestand und Temperatur — so rechnet auch das EOS, für das DVhub die Werte
 * baut. Die Leistung steht zusätzlich in `profile_adjustment`: Es gilt der
 * kleinere Wert, ein veraltetes Profil kann also nie mehr erlauben.
 */
export function ohmBatteryProfile(dev, model) {
  const powerW = Number(dev.max_charge_power_w);
  const grid = () => ({ values: [[powerW, powerW], [powerW, powerW]] });
  return {
    schema_version: '1.1',
    battery_model: model,
    technical_min_soc_percent: 0,
    technical_max_soc_percent: 100,
    // Ausdrücklich leer: Grenzen stehen nur am Gerät, und das Rücklesen prüft es.
    nominal_capacity_wh: null,
    max_charge_power_w: null,
    max_discharge_power_w: null,
    charge_efficiency: flatCurve(dev.charging_efficiency),
    discharge_efficiency: flatCurve(dev.discharging_efficiency),
    units: { temperature: 'degC', soc: 'percent', limit: 'W' },
    interpolation: 'bilinear',
    out_of_range_behavior: 'clamp_to_nearest',
    axes: { temperature_degC: [-50, 100], soc_percent: [0, 100] },
    charge_limit_crate: grid(),
    discharge_limit_crate: grid(),
    hard_cutoffs: {
      charge_allowed_below_degC: -50, charge_allowed_above_degC: 100,
      discharge_allowed_below_degC: -50, discharge_allowed_above_degC: 100,
    },
  };
}

/** Wechselrichterprofil: gemessene Kurve oder fester Wert, ohne Temperatur-Abregelung. */
export function ohmInverterProfile(inv) {
  const points = Array.isArray(inv.dc_to_ac_efficiency_curve) && inv.dc_to_ac_efficiency_curve.length >= 2
    ? inv.dc_to_ac_efficiency_curve
    : [[0, inv.dc_to_ac_efficiency], [1, inv.dc_to_ac_efficiency]];
  return {
    schema_version: '1.0',
    inverter_model: 'DVhub',
    nominal_power_w: null,
    max_ac_charge_power_w: null,
    power_derating: null,
    ac_charge_limits_total_charge: false,
    dc_to_ac_efficiency: { load_fraction: points.map((p) => p[0]), efficiency: points.map((p) => p[1]) },
    ac_to_dc_efficiency: { load_fraction: [0, 1], efficiency: [inv.ac_to_dc_efficiency, inv.ac_to_dc_efficiency] },
  };
}

/** Wirkungsgrad der Profilkurve an einem Lastanteil (linear, außen gehalten). */
export function curveValueAt(profileCurve, x) {
  const xs = profileCurve.load_fraction;
  const ys = profileCurve.efficiency;
  if (x <= xs[0]) return ys[0];
  for (let i = 1; i < xs.length; i += 1) {
    if (x <= xs[i]) return ys[i - 1] + ((x - xs[i - 1]) / (xs[i] - xs[i - 1])) * (ys[i] - ys[i - 1]);
  }
  return ys[ys.length - 1];
}

function storageDevice(dev, profile) {
  const out = {
    device_id: dev.device_id,
    battery_profile: profile,
    profile_adjustment: {
      nominal_capacity_wh: Math.round(Number(dev.capacity_wh)),
      max_charge_power_w: dev.max_charge_power_w,
      max_discharge_power_w: dev.max_charge_power_w,
    },
    min_charge_power_w: dev.min_charge_power_w,
    charge_rates: dev.charge_rates,
    min_soc_percentage: dev.min_soc_percentage,
    max_soc_percentage: dev.max_soc_percentage,
  };
  return out;
}

/**
 * Gerätewerte (wie DVhub sie für EOS 0.4 baut) auf OHM abbilden.
 *
 * `directMarketing` ist der fertige Schalter (Spot-Vergütung UND keine
 * Netzstrom-Sperre). Bei false verhält sich OHM wie unser PROD-EOS: kein
 * Akku-Verkauf im Plan, keiner im Schwanz und keine Abregelung bei negativem
 * Preis. Der Umweg „true mit leeren grid_export_rates“ tut das nicht: Dann
 * rechnen Schwanz und Restwert weiter mit Verkauf (leere Liste wird dort zu
 * [1.0]), und negative Preise regeln ab.
 * Bei true darf das PROD-EOS das PV-Laden je Slot abschalten
 * (optimize_dc_charge). OHM hat dafür pv_charge_switchable — gleicher Schalter.
 *
 * `exportLimitW`: Einspeisegrenze am Netzanschluss
 * (system.power.gridConnectionExportLimitW), 0 = keine eingetragen.
 *
 * @returns {{tasks:Array<{section:string, body:any, path?:string}>}}
 */
export function buildOhmDeviceTasks({ batteries, inverters, vehicles = null, directMarketing, exportLimitW = 0 }) {
  const battery = batteries[0];
  const inverter = inverters[0];
  // Netzladen läuft durch den Wechselrichter: höchstens seine Leistung (Anlage
  // von Christin: 24 kW). Die Sperre (0) bleibt 0. So ist der gesendete Wert
  // auch genau der wirksame. Andere EOS-Fassungen bekommen weiter maxChargeW.
  const acChargeW = Math.min(inverter.max_ac_charge_power_w, inverter.max_power_w);
  const batteryBody = {
    ...storageDevice(battery, OHM_BATTERY_PROFILE),
    levelized_cost_of_storage_amt_kwh: battery.levelized_cost_of_storage_kwh,
    grid_export_rates: [...OHM_GRID_EXPORT_RATES],
    pv_charge_switchable: directMarketing === true,
    // DVhub führt keine Entladestufe aus: nur Entladen an/aus planen.
    adapter_supports_discharge_limit: false,
    full_charge_soc_percentage: 100,
    full_charge_allow_grid: false,
  };
  batteryBody.profile_adjustment.full_charge_detect_percentage = 99;
  const inverterBody = {
    device_id: inverter.device_id,
    inverter_profile: OHM_INVERTER_PROFILE,
    profile_adjustment: {
      nominal_power_w: inverter.max_power_w,
      max_ac_charge_power_w: acChargeW,
    },
    dc_to_ac_efficiency_reference_load_fraction:
      inverter.dc_to_ac_efficiency_reference_load_fraction ?? DEFAULT_REFERENCE_FRACTION,
    battery_id: inverter.battery_id,
  };
  const profileTask = (kind, name, body) => ({ section: `profile/${kind}/${name}`, path: `/v1/profile/${kind}/${name}`, body });
  const tasks = [
    // Profile zuerst: Ein Gerät mit unbekanntem Profil könnte OHM nicht auflösen.
    profileTask('battery', OHM_BATTERY_PROFILE, ohmBatteryProfile(battery, 'DVhub')),
    profileTask('inverter', OHM_INVERTER_PROFILE, ohmInverterProfile(inverter)),
    { section: 'devices/max_batteries', body: batteries.length },
    { section: 'devices/max_inverters', body: inverters.length },
    // Grenze und Strafe vor den Geräten: nie volle Netzladeleistung ohne Grenze.
    { section: 'devices/grid_connection/import_limit_w', body: inverter.max_grid_import_power_w ?? EOS_GRID_IMPORT_OFF_W },
    { section: 'devices/grid_connection/import_limit_penalty_eur_per_kwh', body: OHM_IMPORT_LIMIT_PENALTY },
    // Keine Einspeisegrenze eingetragen: null, es wird keine erfunden. An
    // diesem Einzelwert hebt null eine frühere Grenze auf, auch nach einem
    // Neuaufbau der Config (an d3745ea0 geprüft). Eine früher gespeicherte
    // kommt nach einem EOS-Neustart zurück — das Rücklesen vor jedem Lauf
    // bemerkt es und sendet null erneut.
    { section: 'devices/grid_connection/export_limit_w', body: exportLimitW > 0 ? exportLimitW : null },
    { section: 'devices/batteries', body: { [battery.device_id]: batteryBody } },
    { section: 'devices/inverters', body: { [inverter.device_id]: inverterBody } },
  ];
  if (vehicles && vehicles.length) {
    const ev = vehicles[0];
    tasks.push(
      { ...profileTask('battery', OHM_VEHICLE_PROFILE, ohmBatteryProfile(ev, 'DVhub E-Auto')), evRegister: true },
      { section: 'devices/max_electric_vehicles', body: 1, evRegister: true },
      { section: 'devices/electric_vehicles', body: ohmVehicleBody(ev), evRegister: true },
    );
  } else {
    tasks.push(
      { section: 'devices/max_electric_vehicles', body: 0 },
      { section: 'devices/electric_vehicles', body: {} },
    );
  }
  return { tasks };
}

/** Fahrzeug für OHM; auch für den Abgleich allein des Fahrzeugs (syncEv). */
export function ohmVehicleBody(ev) {
  const body = storageDevice(ev, OHM_VEHICLE_PROFILE);
  // Immer mitsenden, auch null (wie bei EOS 0.4).
  if ('min_soc_deadline_datetime' in ev) body.min_soc_deadline_datetime = ev.min_soc_deadline_datetime;
  // Ladestart und Wertstufen stehen nur in `ev`, wenn GET /v1/config sie zeigt
  // (buildEosElectricVehicles). Dann immer mitsenden, auch null: DVhub plant das
  // Auto vor, sobald EOS den Ladestart kennt. Ohne ihn lüde EOS vor der Ankunft.
  for (const key of [EOS_EV_CHARGE_START_FIELD, EOS_EV_SOC_VALUE_FIELD]) {
    if (key in ev) body[key] = ev[key];
  }
  return { [ev.device_id]: body };
}

/**
 * Planbare Haushaltsgeräte: OHM nimmt beim Verbrauch nur ganze Wh an und lehnt
 * sonst alle Geräte ab (HTTP 400). DVhub erlaubt Nachkommastellen.
 */
export function ohmHomeAppliances(map) {
  return Object.fromEntries(Object.entries(map).map(([id, dev]) => [id, {
    ...dev, consumption_wh: Math.max(1, Math.round(dev.consumption_wh)),
  }]));
}

/** Raster, Restwert, Strafen: bei OHM direkt unter `optimization`. */
export function buildOhmOptimizationTasks({ intervalSec, tailHours }) {
  return [
    { section: 'optimization/interval_sec', body: intervalSec },
    { section: 'optimization/terminal_value_mode', body: 'AUTO' },
    { section: 'optimization/terminal_value_window_hours', body: 24 },
    { section: 'optimization/measurement_max_age_seconds', body: 300 },
    { section: 'optimization/penalties', body: { ...OHM_PENALTIES } },
    // Die Forecast-Brücke sendet den Standard nur einmal je Start. Hier mitsenden,
    // damit eine Abweichung vor dem Lauf berichtigt wird.
    { section: 'optimization/tail_horizon_hours', body: tailHours },
  ];
}

/** Config-Pfad des Steuerzeitraums bzw. Schwanzes je Fassung. */
export function eosHorizonPath(state, key) {
  return isOhmState(state) ? `/v1/config/optimization/${key}` : `/v1/config/optimization/genetic/${key}`;
}

// ── Rücklesen ────────────────────────────────────────────────────────────────

// Gesendete Werte, mit denen OHM plant. Nicht dabei: Speicherfristen, Takt und
// Meldeadresse (measurement/historic_hours, database/*, ems/interval, ems/notify_url).
const PLANNING_SECTION = /^(optimization|feedintariff|elecprice|load|pvforecast)\/|^devices\/(grid_connection\/|max_)|^ems\/mode$|^general\/timezone_override$/;
// OHM gibt Zeitpunkte in seiner Zeitzone zurück: als Zeitpunkt vergleichen, nicht als Text.
const isInstantKey = (key) => key.endsWith('_datetime');

/**
 * Was OHM nach dem Abgleich melden muss: jeder gesendete Gerätewert und jeder
 * Planungswert, also auch jeder künftig ergänzte. Dazu `effective_*`, OHMs
 * aufgelöste Gerätewerte (Profil + Anpassung) statt nur der abgelegten Eingabe.
 * Die Profile selbst vergleicht verifyOhmProfile.
 * @returns {Array<{path:string, want:any}>}
 */
export function buildOhmExpectation(tasks) {
  const body = (section) => tasks.find((t) => t.section === section)?.body;
  const out = [];
  const add = (path, want) => out.push({ path, want });
  const sent = (path, dev) => {
    for (const [key, value] of Object.entries(dev)) {
      if (value === undefined) continue; // geht nicht mit
      if (key === 'profile_adjustment') sent(`${path}.${key}`, value);
      else add(`${path}.${key}`, isInstantKey(key) ? { instant: value } : value);
    }
  };
  const ids = (group) => {
    const map = body(`devices/${group}`) || {};
    add(`devices.${group}`, { deviceIds: Object.keys(map).sort() });
    return Object.entries(map).map(([id, dev]) => {
      sent(`devices.${group}.${id}`, dev);
      return [`devices.${group}.${id}`, dev];
    });
  };
  const storage = (p, dev) => {
    for (const key of ['nominal_capacity_wh', 'max_charge_power_w', 'max_discharge_power_w']) {
      add(`${p}.effective_${key}`, dev.profile_adjustment[key]);
    }
    add(`${p}.effective_min_soc_percentage`, dev.min_soc_percentage);
    add(`${p}.effective_max_soc_percentage`, dev.max_soc_percentage);
  };

  for (const { section, body: value } of tasks) {
    if (PLANNING_SECTION.test(section)) add(section.replaceAll('/', '.'), isObj(value) ? { exact: value } : value);
  }
  for (const [p, dev] of ids('batteries')) {
    storage(p, dev);
    const profile = body(`profile/battery/${OHM_BATTERY_PROFILE}`);
    add(`${p}.effective_charging_efficiency`, profile.charge_efficiency.efficiency[0]);
    add(`${p}.effective_discharging_efficiency`, profile.discharge_efficiency.efficiency[0]);
  }
  for (const [p, dev] of ids('inverters')) {
    const profile = body(`profile/inverter/${OHM_INVERTER_PROFILE}`);
    // Genau der gesendete Wert muss wirken, weder mehr noch weniger.
    add(`${p}.effective_max_ac_charge_power_w`, dev.profile_adjustment.max_ac_charge_power_w);
    add(`${p}.effective_max_power_w`, dev.profile_adjustment.nominal_power_w);
    add(`${p}.effective_ac_to_dc_efficiency`, profile.ac_to_dc_efficiency.efficiency[0]);
    add(`${p}.effective_dc_to_ac_efficiency`, curveValueAt(profile.dc_to_ac_efficiency, dev.dc_to_ac_efficiency_reference_load_fraction));
  }
  for (const [p, dev] of ids('electric_vehicles')) {
    storage(p, dev);
    const profile = body(`profile/battery/${OHM_VEHICLE_PROFILE}`);
    if (profile) add(`${p}.effective_charging_efficiency`, profile.charge_efficiency.efficiency[0]);
  }
  ids('home_appliances');
  return out;
}

/** Profile, die der Abgleich sendet: `{ path, body }` für GET {path}. */
export const ohmProfileTasks = (tasks) => tasks
  .filter((t) => t.section.startsWith('profile/'))
  .map(({ section, path, body }) => ({ section, path, body }));

/**
 * Gespeichertes Profil (GET /v1/profile/{Art}/{Name}) mit dem gesendeten
 * vergleichen, jeden gesendeten Wert einzeln. Die Config zeigt die Kurve nur
 * an einem Punkt, ein anderer Rest fiele dort nicht auf (Codex 10f1105c).
 * @returns {Array<{field:string, want:any, got:any}>}
 */
export function verifyOhmProfile({ section, body }, got) {
  const out = [];
  const walk = (field, want, have) => {
    if (isObj(want)) {
      if (!isObj(have)) out.push({ field, want: 'vorhanden', got: shown(have) });
      else for (const [key, value] of Object.entries(want)) walk(`${field}.${key}`, value, have[key]);
    } else if (!sameValue(want, have)) out.push({ field, want, got: shown(have) });
  };
  walk(section, body, got);
  return out;
}

function valueAt(config, path) {
  let node = config;
  for (const key of path.split('.')) {
    if (!isObj(node) || !Object.prototype.hasOwnProperty.call(node, key)) return undefined;
    node = node[key];
  }
  return node;
}

// Fehlende Werte, null und andere Typen sind nie gleich — auch nicht mit 0
// oder false. Zahlen dürfen nur um Rundung abweichen.
function sameValue(want, got) {
  if (isNum(want)) return isNum(got) && Math.abs(want - got) <= Math.max(1e-6, Math.abs(want) * 1e-9);
  if (Array.isArray(want)) return Array.isArray(got) && got.length === want.length && want.every((w, i) => sameValue(w, got[i]));
  if (isObj(want) && Array.isArray(want.deviceIds)) {
    // Keine Geräte: OHM meldet {} oder null.
    if (got === null && want.deviceIds.length === 0) return true;
    return isObj(got) && sameValue(want.deviceIds, Object.keys(got).sort());
  }
  if (isObj(want) && isObj(want.exact)) { // genau diese Schlüssel, kein fremder
    const keys = Object.keys(want.exact);
    return isObj(got) && Object.keys(got).length === keys.length && keys.every((k) => sameValue(want.exact[k], got[k]));
  }
  if (isObj(want) && 'instant' in want) {
    if (want.instant === null || want.instant === undefined) return got === null;
    const a = Date.parse(want.instant);
    const b = Date.parse(typeof got === 'string' ? got : '');
    return Number.isFinite(a) && Math.abs(a - b) < 1000;
  }
  return want !== undefined && want === got;
}

const shown = (v) => {
  if (v === undefined) return 'fehlt';
  if (isObj(v) && Array.isArray(v.deviceIds)) return v.deviceIds;
  if (isObj(v) && 'instant' in v) return v.instant;
  if (isObj(v) && isObj(v.exact)) return Object.keys(v.exact);
  // Geräte-Abbildungen nur mit ihren Kennungen nennen, nie den ganzen Inhalt.
  if (isObj(v)) return Object.keys(v);
  return v;
};

/**
 * Zurückgelesene Konfiguration (GET /v1/config) mit dem Soll vergleichen.
 * @returns {Array<{field:string, want:any, got:any}>} leer = alles gilt
 */
export function verifyOhmConfig(config, expectation, { horizonHours = null } = {}) {
  if (!Array.isArray(expectation) || !expectation.length) return [{ field: 'abgleich', want: 'abgeschlossen', got: 'fehlt' }];
  const all = isNum(horizonHours) ? [...expectation, { path: 'optimization.horizon_hours', want: horizonHours }] : expectation;
  const out = [];
  for (const { path, want } of all) {
    const got = valueAt(config, path);
    if (!sameValue(want, got)) out.push({ field: path, want: shown(want), got: shown(got) });
  }
  return out;
}

/**
 * Werte, mit denen der Lauf wirklich gerechnet hat (storage_limits der nativen
 * Lösung: „Exact model inputs“), mit dem Soll vergleichen. Dazu Kennungen und
 * Angaben, ohne die der Plan nicht zuzuordnen oder nicht auswertbar ist.
 *
 * @param {object} native  GET …/optimization/solution/OHMRAKEL42
 * @param {object} p
 * @param {Array} p.expectation  Soll, das vor dem Lauf zurückgelesen wurde
 * @param {object} p.soc         mitgeschickte Ladestände je Gerät (%)
 * @param {number} p.startedAt   Beginn des Laufs (ms)
 * @param {number} p.doneAt      Ende des Laufs (ms)
 * @param {number} p.slackMs     Uhrenspielraum
 * @returns {{mismatches:Array, approved:object|null}}
 */
export function verifyOhmSolution(native, { expectation, soc = {}, startedAt, doneAt, slackMs = 120_000 }) {
  const mismatches = [];
  const bad = (field, want, got) => mismatches.push({ field: `loesung.${field}`, want, got: shown(got) });
  if (!isObj(native)) return { mismatches: [{ field: 'loesung', want: 'vorhanden', got: 'fehlt' }], approved: null };
  const want = new Map(expectation.map((e) => [e.path, e.want]));
  const check = (id, key, wanted) => {
    const got = native.storage_limits?.[id]?.[key];
    if (!sameValue(wanted, got)) bad(`storage_limits.${id}.${key}`, wanted, got);
  };
  const batteryIds = want.get('devices.batteries')?.deviceIds || [];
  const vehicleIds = want.get('devices.electric_vehicles')?.deviceIds || [];
  if (!sameValue(batteryIds, [...(native.battery_ids || [])].sort())) bad('battery_ids', batteryIds, native.battery_ids);
  if (!sameValue(vehicleIds, [...(native.vehicle_ids || [])].sort())) bad('vehicle_ids', vehicleIds, native.vehicle_ids);
  const eff = (group, id, key) => want.get(`devices.${group}.${id}.effective_${key}`);
  const inverterId = (want.get('devices.inverters')?.deviceIds || [])[0];
  let maxGridChargeDcW = null;
  for (const id of batteryIds) {
    check(id, 'capacity_wh', eff('batteries', id, 'nominal_capacity_wh'));
    check(id, 'min_soc_percentage', eff('batteries', id, 'min_soc_percentage'));
    check(id, 'max_charge_power_w', eff('batteries', id, 'max_charge_power_w'));
    check(id, 'max_discharge_power_w', eff('batteries', id, 'max_discharge_power_w'));
    // Netzlade-Grenze: null hieße „unbegrenzt“ und ist deshalb ein Fehler.
    maxGridChargeDcW = eff('inverters', inverterId, 'max_ac_charge_power_w') * eff('inverters', inverterId, 'ac_to_dc_efficiency');
    check(id, 'max_grid_charge_power_dc_w', maxGridChargeDcW);
  }
  for (const id of vehicleIds) {
    check(id, 'capacity_wh', eff('electric_vehicles', id, 'nominal_capacity_wh'));
    check(id, 'max_charge_power_w', eff('electric_vehicles', id, 'max_charge_power_w'));
  }
  // Ohne Ladestand rechnet OHM mit 0 % und warnt nur.
  for (const id of [...batteryIds, ...vehicleIds]) {
    const sent = isObj(soc) ? soc[id] : undefined;
    if (!isNum(sent)) bad(`storage_limits.${id}.initial_soc_percentage`, 'mitgeschickter Ladestand', sent);
    else check(id, 'initial_soc_percentage', sent);
  }
  const interval = want.get('optimization.interval_sec');
  if (!sameValue(interval, native.interval_seconds)) bad('interval_seconds', interval, native.interval_seconds);

  for (const key of ['optimization_solution_id', 'energy_management_plan_id']) {
    if (typeof native[key] !== 'string' || !native[key]) bad(key, 'Kennung', native[key]);
  }
  const generatedMs = Date.parse(native.generated_at ?? '');
  if (!(generatedMs >= startedAt - slackMs && generatedMs <= doneAt + slackMs)) bad('generated_at', 'aus diesem Lauf', native.generated_at);
  const startMs = Date.parse(native.start_datetime ?? '');
  if (!Number.isFinite(startMs)) bad('start_datetime', 'Zeitpunkt', native.start_datetime);
  const fraction = native.first_slot_fraction;
  if (!(isNum(fraction) && fraction > 0 && fraction <= 1)) bad('first_slot_fraction', '0 < Wert ≤ 1', fraction);

  // Akku-Verkauf im Plan? Fehlt die Angabe, gilt sie als „ja“.
  const directMarketing = want.get('feedintariff.direct_marketing_enabled') === true;
  const exportSeries = batteryIds.map((id) => native.controls?.[`${id}_export`]);
  const batteryExport = exportSeries.length === 0
    || exportSeries.some((s) => !Array.isArray(s) || s.some((v) => !isNum(v) || v > 0));
  if (!directMarketing && batteryExport) bad('controls.battery_export', 'kein Akku-Verkauf (Sperre)', 'Akku-Verkauf oder unbekannt');
  // pv_charge_switchable folgt demselben Schalter. Ohne Direktvermarktung darf
  // kein Slot das PV-Laden abschalten — sonst galt nur einer der beiden Werte.
  const pvSeries = batteryIds.map((id) => native.controls?.[`${id}_pv_charge`]);
  const pvAlwaysOn = pvSeries.length > 0 && pvSeries.every((s) => Array.isArray(s) && s.every((v) => isNum(v) && v > 0.5));
  if (!directMarketing && !pvAlwaysOn) bad('controls.pv_charge', 'PV-Laden immer an', 'abgeschaltet oder unbekannt');

  if (mismatches.length) return { mismatches, approved: null };
  return {
    mismatches,
    approved: {
      solutionId: native.optimization_solution_id,
      planId: native.energy_management_plan_id,
      generatedAt: native.generated_at,
      startMs,
      firstSlotFraction: fraction,
      vehicleIds,
      maxGridChargeDcW,
      // Für die Netzbezugsgrenze im Plan (limitOhmSlot): Werte genau dieses Laufs.
      importLimitW: want.get('devices.grid_connection.import_limit_w') ?? null,
      applianceIds: want.get('devices.home_appliances')?.deviceIds || [],
      vehicle: vehicleIds.length === 1 ? {
        id: vehicleIds[0],
        maxW: want.get(`devices.electric_vehicles.${vehicleIds[0]}.profile_adjustment.max_charge_power_w`) ?? null,
        rates: want.get(`devices.electric_vehicles.${vehicleIds[0]}.charge_rates`) ?? null,
      } : null,
      directMarketing,
      batteryExport,
      terminalValue: deriveTerminalValue(native.terminal_value),
      warnings: (Array.isArray(native.warnings) ? native.warnings : [])
        .map((w) => ({ code: String(w?.code ?? ''), devices: Array.isArray(w?.devices) ? w.devices.map(String) : [] })),
    },
  };
}

// ── Netzbezugsgrenze im Plan ─────────────────────────────────────────────────
//
// OHM bestraft die Grenze nur und plant darüber, wenn das Auto sein Ziel sonst
// verfehlt (33 statt 28 kW, 29.11.2026). Unser GENETIC kürzt das schon beim
// Planen. DVhub holt es hier beim Einlesen nach (V1, freigegeben 29.11.2026),
// nur bei OHM. Der Netzanschluss-Wächter bleibt für alles zuständig, was
// anders kommt als geplant.

const LIMIT_TOLERANCE_W = 1; // Rundung, keine Überschreitung

/**
 * Wirksame Netzbezugsgrenze (W): die strengere aus der des geprüften Laufs und
 * der jetzt gültigen (Netzanschluss samt Victron-Grenze, Peak Shaving, gleiche
 * Rechnung wie beim Senden an EOS). §14a begrenzt Wallbox und Akku zusätzlich
 * bei der Ausführung.
 * @returns {number|null} null = nicht sicher bekannt
 */
export function ohmImportLimitW(ctx, planCfg, approved, nowMs = Date.now()) {
  if (!isNum(approved?.importLimitW)) return null;
  let current;
  try {
    const target = typeof ctx?.peakShaving?.eosTargetW === 'function' ? ctx.peakShaving.eosTargetW(planCfg) : eosPeakShavingTargetW(planCfg);
    current = eosGridImportLimitW(planCfg, { ...victronLimitExtra(ctx?.state, nowMs, planCfg), peakShavingTargetW: target });
  } catch { return null; }
  return isNum(current) ? Math.min(approved.importLimitW, current) : null;
}

/**
 * Einen Slot auf die Grenze kürzen. Wie unser GENETIC: zuerst das Netzladen des
 * Akkus, dann das Auto. Beim Auto nur nach unten, auf eine Stufe, die DVhub für
 * die Wallbox gesendet hat (`charge_rates` beginnt beim Mindeststrom). Passt
 * keine, lädt es nicht. Die gekürzte Energie fällt auch beim Netzbezug weg,
 * sonst zöge ein fester Sollwert sie in den Akku.
 *
 * @param {object} p  Energien gelten für `hours` (im angebrochenen Slot weniger)
 * @param {number} p.importWh      geplanter Netzbezug
 * @param {number} p.gridChargeWh  davon Netzladen des Akkus, unbekannt = 0
 * @param {number|null} p.evFactor geplanter Anteil des Autos, null = lädt nicht
 * @param {{maxW:number, execW:(rate:number)=>number, rates:number[]}|null} p.ev
 *   maxW = Leistung, mit der EOS gerechnet hat, execW = was die Wallbox bei
 *   einem Anteil wirklich zieht (dreiphasig, gerundet, mindestens Mindeststrom:
 *   unter einer Grenze schaltet die Brücke keine Phasen um). null = nicht
 *   eindeutig: Das Auto lädt dann nicht.
 * @returns {null|{importWh:number, evFactor:number|null, evCutWh:number|null,
 *   gridChargeCutWh:number, gridChargeLeftWh:number, unresolvedWh:number,
 *   evLimitW:number}}
 *   null = Slot hält die Grenze ein, nichts ändern. evLimitW = so viel darf
 *   das Auto in diesem Slot höchstens ziehen (setzt die Brücke durch).
 */
export function limitOhmSlot({ importWh, gridChargeWh, evFactor, ev, hours, limitW }) {
  const tolWh = LIMIT_TOLERANCE_W * hours;
  const limitWh = limitW * hours;
  const overWh = importWh - limitWh;
  if (!(overWh > tolWh)) return null;
  const gridChargeCutWh = Math.min(Math.max(0, gridChargeWh), overWh);
  const restWh = overWh - gridChargeCutWh;
  let factor = evFactor;
  let evCutWh = 0;
  if (restWh > tolWh && evFactor !== 0 && evFactor !== null) {
    const rates = Array.isArray(ev?.rates) && ev.rates.every((r) => isNum(r) && r >= 0 && r <= 1) ? ev.rates : null;
    if (!isNum(ev?.maxW) || !(ev.maxW > 0) || typeof ev.execW !== 'function' || !rates) {
      factor = null;
      evCutWh = null;
    } else {
      const plannedWh = evFactor * ev.maxW * hours;
      const allowedW = (plannedWh - restWh) / hours;
      const drawW = (r) => Math.max(r * ev.maxW, ev.execW(r)); // NaN fällt beim Vergleich heraus
      factor = Math.max(0, ...rates.filter((r) => r > 0 && r < evFactor && drawW(r) <= allowedW + LIMIT_TOLERANCE_W));
      evCutWh = plannedWh - factor * ev.maxW * hours;
    }
  }
  const leftWh = Math.max(0, importWh - gridChargeCutWh - (evCutWh ?? 0));
  const unresolvedWh = Math.max(0, leftWh - limitWh);
  const evLeftW = factor && isNum(ev?.maxW) ? factor * ev.maxW + Math.max(0, limitWh - leftWh) / hours : 0;
  return {
    evLimitW: Math.floor(evLeftW),
    importWh: leftWh, evFactor: factor, evCutWh, gridChargeCutWh,
    gridChargeLeftWh: Math.max(0, gridChargeWh) - gridChargeCutWh,
    unresolvedWh: unresolvedWh > tolWh ? unresolvedWh : 0,
  };
}

/**
 * Kürzungen in noch offenen Slots für Anzeige und Log, sonst null. Mengen in kWh
 * am Wechselstrom. `unknown`: Grenze nicht sicher bekannt, das Auto lädt nicht.
 */
export function summarizeOhmImportLimit(rows, { limitW, slotMs, vehicle, solutionId = null, nowMs = Date.now() }) {
  if (limitW === null) return vehicle || rows.some((r) => r.limited) ? { solutionId, limitW: null, unknown: true, evSlots: 0, evCutKwh: 0, gridChargeSlots: 0, gridChargeCutKwh: 0, unresolvedSlots: 0, exportSlots: 0, exportCutKwh: 0, from: null, until: null } : null;
  const open = rows.filter((r) => r.limited && Date.parse(r.ts_utc) + (slotMs > 0 ? slotMs : 0) > nowMs);
  if (!open.length) return null;
  const kwh = (key) => Math.round(open.reduce((sum, r) => sum + (r.limited[key] || 0), 0) / 10) / 100;
  const evRows = open.filter((r) => r.limited.evCutWh !== 0);
  return {
    solutionId, limitW, unknown: evRows.some((r) => r.limited.evCutWh === null),
    evSlots: evRows.length, evCutKwh: kwh('evCutWh'),
    gridChargeUnknown: open.some((r) => r.limited.gridChargeCutWh === null),
    gridChargeSlots: open.filter((r) => r.limited.gridChargeCutWh !== 0).length, gridChargeCutKwh: kwh('gridChargeCutWh'),
    unresolvedSlots: open.filter((r) => r.limited.unresolvedWh > 0).length,
    exportSlots: open.filter((r) => r.limited.exportCutWh > 0).length, exportCutKwh: kwh('exportCutWh'),
    from: open[0].ts_utc,
    until: new Date(Date.parse(open.at(-1).ts_utc) + (slotMs > 0 ? slotMs : 0)).toISOString(),
    slots: open.slice(0, 24).map((r) => ({ ts: r.ts_utc, ...r.limited, evFactor: r.evChargeFactor })),
  };
}

// ── Plan übernehmen ──────────────────────────────────────────────────────────

/** Muss diese Antwort (Lösung oder Plan) freigegeben sein, bevor DVhub sie nutzt? */
export function needsOhmApproval(doc, state) {
  return isOhmLikeState(state) || isOhmDocument(doc);
}

/**
 * Grund, warum DVhub diese Lösung bzw. diesen Plan NICHT übernimmt, sonst null.
 * Die Freigabe gilt genau für den geprüften Lauf (Kennung). Ein Plan aus einem
 * fremden Lauf, von vor einem DVhub-Neustart oder aus EOS' eigenem Takt ist
 * nicht geprüft und bleibt draußen.
 *
 * `locked` = Netzstrom-Sperre jetzt. Ein Plan mit Akku-Verkauf aus der Zeit
 * davor wird während der Sperre nicht übernommen.
 *
 * @param {'solution'|'plan'} kind
 */
export function ohmPlanRejection(doc, kind, state, { locked = false } = {}) {
  const approved = state?.optimizer?.eosOhm?.approved;
  const id = typeof doc?.id === 'string' ? doc.id : null;
  const wanted = kind === 'plan' ? approved?.planId : approved?.solutionId;
  if (!approved || !id || id !== wanted) return { reason: 'not_verified', field: 'abgleich' };
  if (locked && approved.batteryExport !== false) {
    return { reason: 'battery_export_locked', field: 'feedintariff.direct_marketing_enabled' };
  }
  return null;
}

/**
 * Freigegebenen Plan in den Monitor holen. Hat ein noch laufender Abruf ihn
 * (vor der Freigabe) verworfen, teilt sich der erste Abruf hier dessen
 * Ergebnis; dann folgt genau ein frischer. Ist er schon da: kein Abruf.
 */
export async function fetchApprovedOhmPlan(monitor, solutionId) {
  if (!solutionId || typeof monitor?.refreshSolution !== 'function' || typeof monitor.peekPlan !== 'function') return;
  for (let i = 0; i < 2 && monitor.peekPlan()?.data?.solutionId !== solutionId; i += 1) {
    await monitor.refreshSolution({ force: true });
  }
}

// ── Melden ───────────────────────────────────────────────────────────────────

/**
 * Was OHM nicht abbilden kann, solange es die Anlage gerade betrifft.
 * Nichts wird ersetzt oder still weggelassen.
 * @returns {Array<{field:string, want:any, effective:any, text:string}>}
 */
export function ohmLimitations(cfg, { inverter, peakShavingTargetW = null, triggersRuns = true, ev = null, chargeStart = false, socValue = false }) {
  const opt = cfg?.optimizer || {};
  const out = [];
  const add = (field, want, effective, text) => out.push({ field, want, effective, text });
  const limitW = inverter.max_grid_import_power_w;
  if (isNum(limitW) && limitW < EOS_GRID_IMPORT_OFF_W) {
    add('max_grid_import_power_w', limitW, 'nur Strafe',
      `Netzbezugsgrenze ${limitW} W: OHMRAKEL42 bestraft eine Überschreitung nur (${OHM_IMPORT_LIMIT_PENALTY} €/kWh) und kürzt das Netzladen nicht selbst.`);
    add('peak_shaving_threshold_w', limitW, null,
      'Spitzen kappen, während der Plan den Akku hält: OHMRAKEL42 plant das nicht und liefert dafür keine Schwelle.');
  }
  if (isNum(peakShavingTargetW)) {
    add('peak_shaving_target_w', peakShavingTargetW, null,
      'Peak Shaving: Das Ziel geht nur als Netzbezugsgrenze an OHMRAKEL42, ohne Schwelle im Plan.');
  }
  if (opt.eosOptimizeEv === true && !chargeStart) {
    add('charge_start_datetime', 'frühester Ladestart', null,
      'E-Auto: OHMRAKEL42 kennt keinen frühesten Ladestart. DVhub meldet das Auto deshalb nur an, wenn es angesteckt ist (keine Vorplanung).');
  }
  if (opt.eosOptimizeEv === true && !socValue) {
    add('soc_value_steps', 'Wertstufen', null,
      'E-Auto: OHMRAKEL42 kennt keine Wertstufen. Es plant nur bis zum Mindest-Ladestand, „günstig laden“ bis zum Max-Ladestand entfällt.');
    // „Günstig laden“ ist eingestellt, das Mindestziel schon erreicht und bis
    // zum Max-Ladestand noch Platz (Prod 29.11.: 50 ≤ 80 < 90 %): Dann gibt es
    // für OHM keinen Grund zu laden. Kein Ersatzziel, nur melden.
    if (ev && isNum(ev.minSocPct) && isNum(ev.socPct) && isNum(ev.maxSocPct)
      && ev.socPct >= ev.minSocPct && ev.socPct < ev.maxSocPct) {
      add('min_soc_percentage', ev.minSocPct, ev.socPct,
        `ACHTUNG E-Auto: Mit diesen Einstellungen lädt OHMRAKEL42 das Auto nicht günstig. Der Mindest-Ladestand (${ev.minSocPct} %) ist mit ${ev.socPct} % schon erreicht; weiter bis ${ev.maxSocPct} % lädt es nur in Ausnahmefällen, z. B. bei negativem Strompreis.`);
    }
  }
  if (Number(opt.eosGeneticGenerations) > 0) {
    add('generations', Number(opt.eosGeneticGenerations), null, 'Generationen: ohne Wirkung, OHMRAKEL42 sucht anders.');
  }
  if (Number(opt.eosFitnessCacheMaxEntries) > 0) {
    add('fitness_cache_max_entries', Number(opt.eosFitnessCacheMaxEntries), null, 'Fitness-Cache: gibt es bei OHMRAKEL42 nicht.');
  }
  if (!triggersRuns) {
    add('eosStartAfterPreviousRun', true, false,
      'EOS-eigener Takt: Bei OHMRAKEL42 gibt es so keinen Plan, weil DVhub nur selbst angestoßene Läufe prüfen kann. Bitte die Einstellung ausschalten.');
  }
  return out;
}

function importLimitText(cut) {
  if (cut.limitW === null) return 'Netzbezugsgrenze nicht sicher bekannt: Nach Plan lädt weder das E-Auto noch der Akku aus dem Netz.';
  const n = (v, digits = 1) => v.toLocaleString('de-DE', { minimumFractionDigits: digits, maximumFractionDigits: digits });
  const slots = (count) => `${count} ${count === 1 ? 'Slot' : 'Slots'}`;
  const time = (iso) => new Date(iso).toLocaleTimeString('de-DE', { timeZone: 'Europe/Berlin', hour: '2-digit', minute: '2-digit' });
  const out = [`EOS plant über der Netzbezugsgrenze (${n(cut.limitW / 1000)} kW), DVhub kürzt zwischen ${time(cut.from)} und ${time(cut.until)}:`];
  const parts = [];
  if (cut.evSlots) parts.push(`E-Auto in ${slots(cut.evSlots)} (${n(cut.evCutKwh)} kWh weniger${cut.unknown ? ', teils Menge unbekannt' : ''}), es erreicht sein Ziel eventuell nicht`);
  if (cut.gridChargeSlots) parts.push(`Netzladen des Akkus in ${slots(cut.gridChargeSlots)} (${cut.gridChargeUnknown ? (cut.gridChargeCutKwh > 0 ? `${n(cut.gridChargeCutKwh)} kWh weniger, teils Menge unbekannt` : 'Menge unbekannt') : `${n(cut.gridChargeCutKwh)} kWh weniger`})`);
  if (cut.exportSlots) parts.push(`Akku-Verkauf danach ausgesetzt (${n(cut.exportCutKwh)} kWh in ${slots(cut.exportSlots)}), bis EOS neu gerechnet hat`);
  if (cut.unresolvedSlots) parts.push(`in ${slots(cut.unresolvedSlots)} bleibt der geplante Bezug trotzdem darüber (z. B. Hauslast)`);
  return `${out[0]} ${parts.join('; ')}.`;
}

/** Text für Leitstand und Inspektor, bei OHM immer mit „(Beta)“; null, wenn kein OHM läuft. */
export function ohmNotice(state) {
  if (!isOhmState(state)) return null;
  const ohm = state.optimizer.eosOhm || {};
  const parts = ['EOS mit OHMRAKEL42 (Beta).'];
  const blocked = ohm.check?.ok === false;
  if (blocked) {
    const list = (ohm.check.mismatches || []).map((m) => `${m.field} (Soll ${JSON.stringify(m.want)}, Ist ${JSON.stringify(m.got)})`);
    parts.push(`Kein neuer Plan, Werte in EOS stimmen nicht: ${list.join('; ') || ohm.check.error || 'unbekannt'}.`);
  }
  if (ohm.rejected?.reason === 'battery_export_locked') {
    parts.push('Plan mit Akku-Verkauf nicht übernommen (Netzstrom-Sperre, feedintariff.direct_marketing_enabled).');
  }
  const cut = ohm.importLimit || null;
  if (cut) parts.push(importLimitText(cut));
  const limits = Array.isArray(ohm.limitations) ? ohm.limitations : [];
  const ordered = [...limits].sort((a, b) => (b.field === 'min_soc_percentage') - (a.field === 'min_soc_percentage'));
  if (limits.length) parts.push(`Nicht abbildbar: ${ordered.map((l) => l.text).join(' ')}`);
  const warn = Boolean(cut) || limits.some((l) => l.field === 'min_soc_percentage');
  return { text: parts.join(' '), severity: blocked ? 'error' : warn ? 'warn' : 'info' };
}
