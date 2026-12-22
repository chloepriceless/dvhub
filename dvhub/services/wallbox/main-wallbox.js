// services/wallbox/main-wallbox.js — die eine Hauptwallbox.
//
// Unter Integrationen → Wallbox wählt man, WELCHE Wallbox DVhub hat: evcc
// (mit Ladepunkt), eine OpenEVSE, einen go-e Charger oder einen Fronius
// Wattpilot. Diese Wahl gilt überall — Anzeige, Abfrage und Steuerung:
// Leitstand und Familien-Dashboard, Lademodus, MQTT/Home Assistant, Ladestand
// und Steckzustand für EOS, Datenspende, §14a und der Auto-Vorrang des
// Heizstabs. Vorher fragten einige Stellen evcc, obwohl eine Box direkt
// angebunden war (2026-10-10).
//
// Ist eine Box direkt gewählt, wird evcc nicht mehr gefragt — auch nicht
// ersatzweise, wenn die Box schweigt. Dann ist der Zustand „unbekannt“.

import { victronWallboxBlocked, VICTRON_WALLBOX_BLOCKED_TEXT } from './victron-host.js';
import { resolveEvccBridgeConfig } from '../optimizer/eos-evcc-bridge.js';

import { WALLBOX_TYPES } from './types.js';
import { notHaltActive } from '../emergency-stop/policy.js';

export { WALLBOX_TYPES };
export const WALLBOX_LABELS = Object.freeze({
  evcc: 'evcc',
  openevse: 'OpenEVSE',
  goe: 'go-e Charger',
  wattpilot: 'Fronius Wattpilot',
  victron: 'Victron EV Charging Station',
  openwb: 'openWB',
  eebus: 'EEBUS-Wallbox',
  charx: 'Phoenix Contact CHARX',
  warp: 'TinkerForge WARP',
  ocpp: 'OCPP-Wallbox',
  keba: 'KEBA KeContact',
  heidelberg: 'Amperfied / Heidelberg / Elli Gen 2',
  bender: 'Bender / Mennekes Professional / SMA EV Charger Business',
  salia: 'Hardy Barth Salia',
  peblar: 'Peblar',
  nrgkick: 'NRGkick',
  abl: 'ABL eM4',
  smartwb: 'EVSE-WiFi / smartWB',
  nexblue: 'Nexblue',
  smartevse: 'SmartEVSE',
  em2go: 'EM2GO',
  daheimladen: 'DaheimLaden',
  schneider: 'Schneider EVlink Pro AC',
  phoenix: 'Phoenix EV Charge Control'
});

// Lademodi. evcc kennt vier; eine direkt angebundene Box drei — „PV“ heißt
// dort: DVhub gibt die Vorgabe zurück, die Box (bzw. der EOS-Plan) entscheidet.
export const EVCC_MODES = Object.freeze([
  { mode: 'off', label: 'Aus' },
  { mode: 'pv', label: 'PV' },
  { mode: 'minpv', label: 'Min+PV' },
  { mode: 'now', label: 'Schnell' }
]);
export const DIRECT_MODES = Object.freeze([
  { mode: 'off', label: 'Aus' },
  { mode: 'pv', label: 'Automatisch' },
  { mode: 'now', label: 'Schnell' }
]);

export function wallboxType(cfg) {
  const t = cfg?.wallbox?.type;
  return WALLBOX_TYPES.includes(t) ? t : 'evcc';
}

/** Lademodus einer direkten Box aus ihrem Rohzustand (go-e/Wattpilot: frc; Victron: mode). */
export function directModeFromRaw(raw) {
  if (['off', 'pv', 'now'].includes(raw?.mode)) return raw.mode;
  const frc = Number(raw?.frc);
  if (frc === 1) return 'off';
  if (frc === 2) return 'now';
  if (frc === 0) return 'pv';
  return null;
}

/**
 * @param {object} deps
 * @param {()=>object} deps.getCfg
 * @param {object} [deps.evccIntegration]   getStatus()/getLoadpoints()/setMode()
 * @param {object} [deps.chargerStatus]     fresh()/raw() (charger-status.js)
 * @param {(type:string)=>object|null} deps.getAdapter  direkte Box (adapters.js)
 * @param {()=>object|null} [deps.getBridge]  EOS-Brücke: Jeder Moduswechsel läuft
 *   durch ihr Schloss (manualMode) — dort gilt die Leistungsgrenze.
 */
export function createMainWallbox({ getCfg, evccIntegration, chargerStatus, getAdapter, getBridge = () => null }) {
  const type = () => wallboxType(getCfg());
  const isDirect = () => type() !== 'evcc';

  function evccLoadpoints() {
    try { return evccIntegration?.getLoadpoints?.() || []; } catch { return []; }
  }

  function selectedLoadpointId() {
    const cfg = getCfg() || {};
    return Number(cfg.optimizer?.evEvccLoadpoint) || Number(cfg.evcc?.dashboardLoadpoint) || null;
  }

  function evccLoadpoint() {
    const lps = evccLoadpoints();
    const id = selectedLoadpointId();
    return lps.find((l) => Number(l.id) === id) || lps[0] || null;
  }

  /**
   * Einheitlicher Zustand (ohne Netzabfrage, aus den Caches).
   * @returns {{type:string,label:string,available:boolean,title:string|null,connected:boolean|null,
   *   charging:boolean|null,carState:string|null,powerW:number|null,currentA:number|null,
   *   vehicleSocPct:number|null,vehicleTitle:string|null,rangeKm:number|null,mode:string|null,
   *   modes:Array, loadpointId:number|null, source:string}}
   */
  function state() {
    const t = type();
    const label = WALLBOX_LABELS[t];
    if (t !== 'evcc') {
      const d = chargerStatus?.fresh?.() || null;
      const last = chargerStatus?.raw?.() || null;
      return {
        type: t, label, available: Boolean(d), title: label,
        connected: d ? d.connected === true : null,
        connectedKnown: d ? d.connectedKnown !== false : null,
        // Zeitpunkt der Abfrage, aus der der Zustand stammt.
        sampleAt: d?.at ?? null,
        charging: d ? d.charging === true : null,
        carState: d?.carState || null,
        powerW: d?.powerW ?? null,
        currentA: d?.currentA ?? null,
        vehicleSocPct: d?.vehicleSocPct ?? null,
        vehicleTitle: null,
        rangeKm: null,
        mode: d ? directModeFromRaw(d.raw) : null,
        modes: DIRECT_MODES,
        loadpointId: 1,
        source: t,
        error: d ? null : (t === 'victron' && victronWallboxBlocked(getCfg()) ? VICTRON_WALLBOX_BLOCKED_TEXT : last?.error || null)
      };
    }
    const lp = evccLoadpoint();
    return {
      type: 'evcc', label, available: Boolean(lp), title: lp?.title || null,
      connected: lp ? lp.connected === true : null,
      charging: lp ? lp.charging === true : null,
      carState: null,
      powerW: Number.isFinite(Number(lp?.chargePowerW)) ? Math.round(Number(lp.chargePowerW)) : null,
      currentA: null,
      vehicleSocPct: lp?.connected === true && Number.isFinite(Number(lp?.vehicleSocPct)) ? Number(lp.vehicleSocPct) : null,
      vehicleTitle: lp?.vehicleTitle || null,
      rangeKm: Number.isFinite(Number(lp?.vehicleRangeKm)) ? Math.round(Number(lp.vehicleRangeKm)) : null,
      mode: lp?.mode || null,
      modes: EVCC_MODES,
      loadpointId: lp ? Number(lp.id) : null,
      source: 'evcc',
      error: null
    };
  }

  /**
   * Ladepunkte im Format der evcc-Integration — das Familien-Dashboard und die
   * Datenspende arbeiten damit. Eine direkte Box ist genau ein Ladepunkt.
   */
  function loadpoints() {
    if (!isDirect()) return evccLoadpoints();
    const s = state();
    if (!s.available) return [];
    return [{
      id: 1, title: s.label, connected: s.connected, charging: s.charging,
      chargePowerW: s.powerW, vehicleSocPct: s.vehicleSocPct, vehicleTitle: null, mode: s.mode
    }];
  }

  /** Lademodus setzen. evcc: wie bisher; direkte Box: Aus / Automatisch / Schnell. */
  async function setMode(mode, loadpoint) {
    // Not-Halt „als ob aus“: auch von Hand steuert DVhub die Wallbox nicht —
    // wer laden will, stellt es an der Box (bzw. in evcc) selbst ein.
    if (notHaltActive()) return { ok: false, error: 'emergency_stop_active' };
    const m = String(mode || '').trim().toLowerCase();
    const viaBridge = (req) => {
      const bridge = getBridge();
      return bridge?.manualMode ? bridge.manualMode({ mode: m, ...req }) : req.command({});
    };
    if (!isDirect()) {
      if (!evccIntegration || typeof evccIntegration.setMode !== 'function') return { ok: false, error: 'evcc not available' };
      const lp = Number(loadpoint) || state().loadpointId || 1;
      const command = () => evccIntegration.setMode(lp, m);
      return EVCC_MODES.some((x) => x.mode === m) ? viaBridge({ loadpoint: lp, command }) : command();
    }
    const adapter = getAdapter?.(type());
    if (!adapter || adapter.isConfigured?.() === false) return { ok: false, error: type() === 'victron' && victronWallboxBlocked(getCfg()) ? VICTRON_WALLBOX_BLOCKED_TEXT : 'Wallbox nicht eingerichtet' };
    if (m === 'off') return viaBridge({ command: () => adapter.stop() });
    if (m === 'pv' || m === 'minpv') return viaBridge({ command: () => adapter.release() });
    if (m === 'now') {
      // Schnell: mit dem höchsten Strom, den die E-Auto-Einstellungen erlauben.
      return viaBridge({ command: (opts) => adapter.charge(resolveEvccBridgeConfig(getCfg()).maxCurrentA, opts) });
    }
    return { ok: false, error: `mode must be one of ${DIRECT_MODES.map((x) => x.mode).join('|')}` };
  }

  return { type, isDirect, state, loadpoints, setMode, label: () => WALLBOX_LABELS[type()] };
}
