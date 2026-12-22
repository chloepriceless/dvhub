// services/paragraph14a/index.js — netzorientierte Steuerung nach § 14a EnWG.
//
// Führt die Vorgaben des Netzbetreibers zusammen und setzt sie um (Steuerung
// mittels EMS, BK6-22-300 Anlage 1 Ziffer 4.4.b):
//
//   Quellen   EEBUS-Steuerbox (LPC, Wert vom Netzbetreiber, services/eebus)
//             Relaiskontakt einer FNN-Steuerbox (nur „gedimmt ja/nein“) — dann
//             gilt die Mindestleistung Pmin,14a nach Ziffer 4.5.2
//   Budget    Grenze + PV-Überschuss (begrenzt ist nur der netzwirksame Bezug)
//   Geräte    Wallbox (Obergrenze über die EOS-evcc-Brücke), Stromspeicher
//             (Netzladen über den Grid-Setpoint, schedule-eval.js) und
//             EEBUS-Geräte (LPC-Grenze über dvhub-eebus)
//
// Die Geräteliste (für Pmin,14a) kommt aus dem, was DVhub kennt, plus Einträgen
// von Hand (paragraph14a.devices) für Anlagen, die DVhub nicht selbst steuert.

import fs from 'node:fs';
import path from 'node:path';

import { parseMqttPayload } from '../../transport-mqtt.js';
import { resolveEvccBridgeConfig } from '../optimizer/eos-evcc-bridge.js';
import { directWallboxConfigured } from '../wallbox/types.js';
import { victronWallboxBlocked } from '../wallbox/victron-host.js';
import { mergeDeviceCaps, meterImport } from '../import-limit/core.js';
import { monoStampAge } from '../mono-clock.js';
import {
  P14A_MIN_W, STEUVE_KINDS, DEFAULT_PRIORITY, computePmin14a, budgetW, allocateBudget, demandW, setShare, ownShare,
} from './rules.js';

export const PRIORITY_PRESETS = Object.freeze({
  heat_first: ['waermepumpe', 'klima', 'ladepunkt', 'speicher'],
  ev_first: ['ladepunkt', 'waermepumpe', 'klima', 'speicher'],
  storage_first: ['speicher', 'waermepumpe', 'klima', 'ladepunkt'],
});

const TICK_MS = 5_000;
// Kleine Schwankungen des PV-Überschusses nicht an die Geräte weitergeben.
const SHARE_STEP_W = 100;
const SHARE_HYSTERESIS_W = 300;
// Sinkender Bedarf wird erst nach dieser Zeit weitergegeben: eine Wärmepumpe,
// die kurz abtaut oder taktet, behält ihren Anteil (kein Flattern).
const DEMAND_HOLD_MS = 60_000;
// Wallbox bestätigt ihre kleinere Grenze nicht: erst dann ins Protokoll.
const HOLD_LOG_AFTER_MS = 30_000;
// Gegenrichtung: so lange muss ein Gerät unter seinem Anteil (+ Toleranz)
// bleiben, bis sein Überhang nicht mehr zählt (gegen Flattern).
const OVER_HOLD_MIN_MS = 30_000;
// „Läuft an der Grenze“: Messwert höchstens so weit unter dem letzten Anteil.
const AT_CAP_TOL_MIN_W = 200;
const AT_CAP_TOL_SHARE = 0.1;
// Budget (PV-Überschuss) und Akku-Hilfe nur mit gültigem Zählerwert, höchstens
// so alt (Rückkopplung; der Zähler wird alle paar Sekunden gelesen).
const METER_MAX_AGE_MS = 30_000;
// Geplanter Netzbezug des Speichers (schedule-eval) gilt so lange als aktuell.
const BATTERY_WANT_MAX_AGE_MS = 120_000;
// Messwert der Wallbox über evcc: höchstens so alt (mindestens drei Abfragen),
// sonst unbekannt — evcc lässt bei einem Fehler den letzten Stand stehen.
const EVCC_MEASUREMENT_MIN_AGE_MS = 60_000;
// Zuletzt gemeldeter Relais-Zustand (übersteht einen Neustart, Fable R2 P2-4).
const RELAY_STATE_FILE = 'p14a_relay.json';
/**
 * Eine gespeicherte Dimmung von vor dem Neustart gilt höchstens so lange nach
 * der letzten echten Meldung (Fable R5 P3-1): Boxen, die nur bei einem Wechsel
 * senden, hielten Wallbox und Wärmepumpe sonst bis zur nächsten Dimmung — also
 * Tage — auf 4,2 kW. Danach frei, mit einer Warnung. Eine Meldung in der
 * laufenden Verbindung gilt wie bisher bis zur nächsten.
 */
export const RELAY_RESTORED_MAX_MS = 24 * 3600_000;
// Wiederholte gleiche Relais-Meldungen höchstens so oft speichern.
const RELAY_CONFIRM_PERSIST_MS = 10 * 60_000;
// Nach dem Start ohne jede Relais-Meldung: so lange gilt die Vorgabe als unbekannt.
const RELAY_UNKNOWN_MS = 60_000;

/** Konfiguration mit Vorgaben; ungültige Geräte fallen raus. */
export function resolveParagraph14aConfig(cfg) {
  const p = cfg?.paragraph14a || {};
  const relay = p.relay || {};
  // Nur eigene Schlüssel und nur Texte (A8, Christin 21.11.2026): PRIORITY_PRESETS['toString'] wäre eine Funktion,
  // ['__proto__'] Object.prototype, ["ev_first"] träfe über die Umwandlung in Text — keine Vorrangliste, später TypeError.
  const presetKey = typeof p.priorityPreset === 'string' && Object.hasOwn(PRIORITY_PRESETS, p.priorityPreset) ? p.priorityPreset : null;
  const devices = (Array.isArray(p.devices) ? p.devices : [])
    .filter((d) => d && STEUVE_KINDS.includes(d.kind) && Number(d.powerW) > 0)
    .map((d, i) => ({
      id: String(d.id || `manual-${i + 1}`),
      name: String(d.name || '').slice(0, 60),
      kind: d.kind,
      powerW: Math.round(Number(d.powerW)),
      control: d.control === 'direct' ? 'direct' : 'ems',
    }));
  return {
    autoDevices: p.autoDevices !== false,
    devices,
    allocation: p.allocation === 'proportional' ? 'proportional' : 'priority',
    // Zuerst nach aktuellem Bedarf (ab 1.0.10 Standard; ältere Konfigurationen
    // ohne den Schlüssel bekommen ihn damit automatisch).
    demandFirst: p.demandFirst !== false,
    priority: presetKey ? PRIORITY_PRESETS[presetKey] : DEFAULT_PRIORITY,
    priorityPreset: presetKey || 'heat_first',
    usePvSurplus: p.usePvSurplus !== false,
    // Hausspeicher deckt zuerst (Akku-Hilfe über ctx.batteryAssist), gekürzt wird nur der Rest.
    batteryAssist: p.batteryAssist !== false,
    relay: {
      enabled: relay.enabled === true && typeof relay.topic === 'string' && relay.topic.trim() !== '',
      topic: typeof relay.topic === 'string' ? relay.topic.trim() : '',
      activeWhen: relay.activeWhen === 'low' ? 'low' : 'high',
    },
  };
}

/**
 * Schaltzustand aus einer MQTT-Nachricht: 1/true/on/closed = high,
 * 0/false/off/open = low, sonst null (unbekannt).
 */
export function parseRelayPayload(payload) {
  const text = String(payload ?? '').trim().toLowerCase();
  if (['on', 'true', 'closed', 'high', 'yes'].includes(text)) return 'high';
  if (['off', 'false', 'open', 'low', 'no'].includes(text)) return 'low';
  let v = parseMqttPayload(payload);
  if (v === undefined) {
    try {
      const o = JSON.parse(text);
      if (typeof o?.value === 'boolean') v = o.value ? 1 : 0;
      if (typeof o === 'boolean') v = o ? 1 : 0;
    } catch { /* kein JSON */ }
  }
  if (v === undefined || v === null) return null;
  return Number(v) !== 0 ? 'high' : 'low';
}

export function createParagraph14aService(ctx, deps = {}) {
  const { state, getCfg, pushLog = () => {} } = ctx;
  const now = deps.now || (() => Date.now());
  const setIntervalFn = deps.setInterval || setInterval;
  const clearIntervalFn = deps.clearInterval || clearInterval;
  const fsImpl = deps.fs || fs;
  // Ohne Datenverzeichnis (Tests) wird der Relais-Zustand nicht gespeichert.
  const dataDir = deps.dataDir || ctx.dataDir || null;

  // restored: Zustand stammt aus der Zeit vor dem Neustart (noch keine neue Nachricht).
  const relay = { level: null, at: null, subscribedTopic: null, restored: false, restoredAt: null, restoredExpired: false, persistedAt: null };
  let timer = null;
  let lastShares = {};
  let lastActiveKey = null;
  // Gehaltener Bedarf je Gerät: id → { w, at }
  const heldNeed = new Map();
  // Akku-Hilfe: zuletzt gewünscht (W), zuletzt vom Anbieter bestätigt (W,
  // null = unbekannt/gescheitert), laufende Anfrage und die danach fällige.
  let assistRequestedW = 0;
  let assistAckedW = 0;
  let assistReply = null;
  let assistInflight = false;
  let assistInflightW = null;
  let assistInflightUntil = null;
  let assistQueued = null;

  const ui = (state.p14a = {
    active: false,
    limitW: null,
    source: null,
    belowPmin: false,
    sources: { eebus: null, relay: null },
    pminW: 0,
    n: 0,
    gzf: 1,
    formula: 'none',
    devices: [],
    ignored: [],
    budgetW: null,
    shares: {},
    reserved: {},
    batteryAssist: { neededW: 0, requestedW: 0, acceptedW: null, reason: null },
    batteryGridW: null,
    wallboxCapW: null,
    wallboxHoldW: null,
    wallboxHoldReason: null,
    consumerHoldW: null,
    relay: { enabled: false, topic: '', level: null, at: null },
  });
  let holdSince = null;
  let holdLogged = false;
  let holdLoggedReason = null;
  let consumerHoldSince = null;
  let consumerHoldLogged = false;
  let lastWallboxCapW = null;
  let wallboxHoldActive = false;

  const cfgNow = () => resolveParagraph14aConfig(getCfg());
  let firstUpdateAt = null;

  // --- Geräte ------------------------------------------------------------------

  // Messwert der Wallbox (null = unbekannt) und ob ein Auto steckt (false = sicher keins).
  function wallboxState(cfg, bc) {
    const fin = (v) => (v != null && Number.isFinite(Number(v)) ? Math.max(0, Number(v)) : null);
    if (bc.charger === 'evcc') {
      const st = ctx.evccIntegration?.getStatus?.();
      // evcc lässt bei einem Abfragefehler den letzten Stand stehen: ein altes
      // „lädt 11 kW“ machte den Zähler um 11 kW zu klein und das Budget um 11 kW
      // zu groß (Fable R2 P2-5). Ohne frische Antwort: unbekannt.
      const pollMs = Math.max(5_000, Number(cfg?.evcc?.pollIntervalMs) || 15_000);
      const maxAge = Math.max(EVCC_MEASUREMENT_MIN_AGE_MS, 3 * pollMs);
      const polledAt = Number(st?.lastPolledAt) || 0;
      // A26: Alter monoton aus der Marke der evcc-Anbindung (getStatus), ohne Marke Wanduhr.
      const fresh = st?.lastError == null && polledAt > 0 && (monoStampAge(st, 'lastPolledAt') ?? (now() - polledAt)) <= maxAge;
      if (!fresh) return { measuredW: null, available: true };
      const lp = st?.loadpoints?.[bc.loadpoint - 1];
      return { measuredW: fin(lp?.chargePowerW), available: lp?.connected !== false };
    }
    const st = ctx.chargerStatus?.fresh?.();
    return { measuredW: fin(st?.powerW), available: st?.connected !== false };
  }

  /** SKI der EEBUS-Hauptwallbox, wenn sie oben schon als „wallbox“ steht. */
  function mainEebusWallboxSki(cfg, bc, list) {
    return bc.charger === 'eebus' && list.some((d) => d.id === 'wallbox')
      ? String(cfg.wallbox?.eebus?.ski || '').trim().toLowerCase() : '';
  }

  /**
   * Alle SteuVE: was DVhub kennt (steuerbar) plus Einträge von Hand.
   * currentW: Leistung fürs Budget (unbekannt = 0); measuredW: Messwert für den
   * Bedarf (null = unbekannt → volle Leistung); startW: Anlaufstufe; available:
   * false, wenn das Gerät sicher nichts braucht (kein Auto an der Wallbox).
   * @returns {Array<{id,name,kind,powerW,control,controllable,currentW,measuredW,startW,available,source}>}
   */
  function devices() {
    const c = cfgNow();
    const cfg = getCfg() || {};
    const list = [];
    if (c.autoDevices) {
      const bc = resolveEvccBridgeConfig(cfg);
      // Eine direkt angebundene Wallbox (OpenEVSE, go-e) ist eine steuerbare
      // Verbrauchseinrichtung, sobald sie eingerichtet ist — auch wenn EOS sie
      // nicht plant. Über evcc nur, wenn DVhub evcc auch steuert.
      const direct = bc.charger !== 'evcc' && directWallboxConfigured(cfg);
      if (bc.enabled || direct) {
        const wb = wallboxState(cfg, bc);
        list.push({ id: 'wallbox', name: 'Wallbox', kind: 'ladepunkt', powerW: bc.maxChargeW, control: 'ems',
          controllable: true, currentW: wb.measuredW ?? 0, measuredW: wb.measuredW, available: wb.available,
          // Anlaufstufe: Mindeststrom (6 A) auf allen Phasen
          startW: Math.round(bc.minCurrentA * bc.phases * bc.voltageV), source: 'auto' });
      }
      const batW = Number(cfg.optimizer?.maxChargeW);
      if (batW > 0) {
        const bp = state.victron?.batteryPowerW;
        const measuredW = bp != null && Number.isFinite(Number(bp)) ? Math.max(0, Number(bp)) : null;
        // Bedarf des Speichers = was der Plan gerade aus dem Netz laden will, als
        // Sollwert am Anschlusspunkt — dieselbe Größe, die sein Anteil in
        // schedule-eval deckelt (nicht die Akkuleistung: sonst bliebe ein
        // gedeckelter Akku bei 0 W stehen und sein Bedarf stiege nie).
        // Ohne aktuellen Planwert: unbekannt → volle Leistung.
        const want = state.ctrl?.p14aBatteryWantW;
        const wantFresh = want && Number.isFinite(Number(want.w)) && now() - Number(want.at) <= BATTERY_WANT_MAX_AGE_MS;
        list.push({ id: 'speicher', name: 'Stromspeicher', kind: 'speicher', powerW: batW, control: 'ems',
          controllable: true, currentW: measuredW ?? 0, measuredW,
          fixedNeedW: wantFresh ? Math.max(0, Number(want.w)) : null, fixedNeedKnown: true, source: 'auto' });
      }
      // Die EEBUS-Hauptwallbox steht oben schon als „wallbox“ (ihr Anteil geht
      // über die Wallbox-Steuerung an dieselbe Box): nicht doppelt zählen —
      // sonst zählte sie zweimal für Pmin,14a und bekäme zweimal Budget.
      const mainEebusSki = mainEebusWallboxSki(cfg, bc, list);
      for (const d of ctx.eebus?.consumptionDevices?.() || []) {
        if (mainEebusSki && d.ski === mainEebusSki) {
          // Nennleistung laut Gerät zählt (Pmin, Höchstleistung), auch wenn EOS weniger plant.
          const wb = list.find((x) => x.id === 'wallbox');
          wb.powerW = Math.max(Number(wb.powerW) || 0, Number(d.maxW) || 0);
          wb.lpcId = d.id;
          continue;
        }
        const measuredW = d.powerW != null && Number.isFinite(Number(d.powerW)) ? Math.max(0, Number(d.powerW)) : null;
        list.push({ id: d.id, name: d.name || 'EEBUS-Gerät', kind: d.kind, powerW: d.maxW, control: 'ems',
          controllable: true, currentW: measuredW ?? 0, measuredW,
          startW: Number.isFinite(Number(d.startW)) && d.startW != null ? Number(d.startW) : null,
          available: d.available !== false, source: 'eebus' });
      }
      // Gesteuerte EEBUS-Geräte, die DVhub gerade nicht erreicht: sie ziehen bis
      // zu ihrem eigenen Failsafe-Wert (ohne Angabe: Nennleistung). Sie zählen
      // weiter für Pmin,14a, bekommen keinen Anteil, und ihr Wert ist im Budget
      // belegt — sonst könnten die übrigen Geräte die ganze Grenze ausschöpfen.
      for (const d of ctx.eebus?.lostConsumptionDevices?.() || []) {
        if (mainEebusSki && d.ski === mainEebusSki) {
          // Auch die EEBUS-Hauptwallbox zieht, solange DVhub sie nicht erreicht,
          // bis zu ihrem Failsafe-Wert: belegt, kein Anteil (Fable R2 P3-3).
          const wb = list.find((x) => x.id === 'wallbox');
          if (wb) {
            Object.assign(wb, { controllable: false, unreachable: true, currentW: 0, measuredW: null,
              reserveW: Math.min(Number(wb.powerW) || d.maxW, d.failsafeW ?? (Number(wb.powerW) || d.maxW)) });
          }
          continue;
        }
        if (list.some((x) => x.id === d.id)) continue;
        list.push({ id: d.id, name: d.name || 'EEBUS-Gerät', kind: d.kind, powerW: d.maxW, control: 'ems',
          controllable: false, unreachable: true, reserveW: Math.min(d.maxW, d.failsafeW ?? d.maxW),
          currentW: 0, measuredW: null, source: 'eebus' });
      }
    }
    // Einträge von Hand kann DVhub nicht begrenzen. „Über DVhub (EMS)“ zählen
    // sie für Pmin,14a (Ziffer 4.5.2: alle SteuVE hinter dem EMS) — dann muss
    // die Summe aller dieser SteuVE unter der Vorgabe bleiben, auch ihre eigene
    // Leistung. Ohne Messwert ist ihre Nennleistung belegt (wie bei einem nicht
    // erreichbaren Gerät), der Rest geht an die steuerbaren (Fable R2 P2-1).
    // Direktsteuerung (Ziffer 4.4.a) hat eine eigene Vorgabe vom Netzbetreiber.
    for (const d of c.devices) {
      list.push({ ...d, controllable: false, currentW: 0, source: 'manual',
        ...(d.control === 'ems' ? { reserveW: d.powerW } : {}) });
    }
    return list;
  }

  // --- Relais ------------------------------------------------------------------

  // Relais-Zustand speichern: viele Steuerboxen/Brücken senden nur bei einem
  // Wechsel und nicht „retained“ — nach einem Neustart wäre eine laufende
  // Dimmung sonst bis zum nächsten Schalten vergessen (Fable R2 P2-4). Der
  // gespeicherte Zustand gilt, bis eine neue Nachricht kommt (im Zweifel
  // weiter gedimmt); der Leitstand zeigt ihn als „vor dem Neustart“.
  function loadRelayState(topic) {
    if (!dataDir) return null;
    try {
      const saved = JSON.parse(fsImpl.readFileSync(path.join(dataDir, RELAY_STATE_FILE), 'utf8'));
      if (saved?.topic !== topic || (saved.level !== 'high' && saved.level !== 'low')) return null;
      return { level: saved.level, at: Number(saved.at) || null };
    } catch { return null; }
  }

  function saveRelayState(topic) {
    if (!dataDir) return;
    try {
      const file = path.join(dataDir, RELAY_STATE_FILE);
      fsImpl.mkdirSync(dataDir, { recursive: true });
      fsImpl.writeFileSync(`${file}.tmp`, JSON.stringify({ topic, level: relay.level, at: relay.at }));
      fsImpl.renameSync(`${file}.tmp`, file);
      relay.persistedAt = relay.at;
    } catch (e) {
      pushLog('paragraph14a_relay_persist_error', { error: e?.message || String(e) }, 'warn');
    }
  }

  function syncRelaySubscription(c) {
    const hub = ctx.mqttHub;
    const topic = c.relay.enabled ? c.relay.topic : null;
    if (topic === relay.subscribedTopic) return;
    relay.subscribedTopic = topic;
    const saved = topic ? loadRelayState(topic) : null;
    relay.level = saved?.level ?? null;
    relay.at = saved?.at ?? null;
    relay.restored = saved != null;
    relay.restoredAt = saved ? now() : null;
    relay.persistedAt = saved?.at ?? null;
    relay.restoredExpired = false;
    if (saved) pushLog('paragraph14a_relay_restored', { topic, level: saved.level, at: saved.at });
    if (!topic || !hub?.subscribe) return;
    hub.subscribe(topic, (t, payload) => {
      // Nachrichten eines inzwischen abbestellten Themas nicht mehr werten.
      if (relay.subscribedTopic !== topic) return;
      const level = parseRelayPayload(payload);
      if (level == null) return;
      const changed = level !== relay.level;
      const wasRestored = relay.restored;
      relay.level = level;
      relay.at = now();
      relay.restored = false;
      relay.restoredExpired = false;
      // Auch eine wiederholte gleiche Meldung ist die letzte Meldung — für den
      // Ablauf nach einem Neustart zählt ihr Zeitpunkt (Codex 5d8eafad).
      // Gedrosselt: höchstens alle RELAY_CONFIRM_PERSIST_MS.
      if (changed || wasRestored || relay.persistedAt == null || relay.at - relay.persistedAt >= RELAY_CONFIRM_PERSIST_MS) saveRelayState(topic);
      if (changed) pushLog('paragraph14a_relay', { topic: t, level });
      // Auch eine Bestätigung des Zustands von vor dem Neustart wirkt sofort
      // (er kann inzwischen abgelaufen sein, RELAY_RESTORED_MAX_MS).
      if (changed || wasRestored) update();
    });
  }

  function relayActive(c) {
    if (!c.relay.enabled || relay.level == null) return false;
    if (relay.level !== c.relay.activeWhen) return false;
    // Nur von vor dem Neustart: höchstens RELAY_RESTORED_MAX_MS nach der
    // letzten Meldung (ohne Zeitstempel: ab dem Neustart).
    if (relay.restored) {
      const since = Number.isFinite(Number(relay.at)) && relay.at != null ? Number(relay.at) : relay.restoredAt;
      if (since != null && now() - since > RELAY_RESTORED_MAX_MS) {
        if (!relay.restoredExpired) {
          relay.restoredExpired = true;
          pushLog('paragraph14a_relay_restored_expired', { topic: relay.subscribedTopic, level: relay.level, at: relay.at, maxH: RELAY_RESTORED_MAX_MS / 3600_000 }, 'warn');
        }
        return false;
      }
    }
    return true;
  }

  // --- Umsetzung ---------------------------------------------------------------

  function stable(next, budget) {
    // Kleine Änderungen nicht weitergeben (PV-Überschuss schwankt ständig);
    // ein Wechsel auf/von 0 oder auf null geht immer durch.
    const out = {};
    const rounded = {};
    for (const [id, w] of Object.entries(next)) {
      const prev = ownShare(lastShares, id); // A13: eigene Einträge (auch id „__proto__“)
      const r = setShare(rounded, id, Math.floor(w / SHARE_STEP_W) * SHARE_STEP_W);
      setShare(out, id, prev != null && r !== 0 && prev !== 0 && Math.abs(r - prev) < SHARE_HYSTERESIS_W ? prev : r);
    }
    // Die Summe darf nie über dem Budget liegen (Vorgabe des Netzbetreibers):
    // sonst gilt für alle, die über ihrem neuen Anteil gehalten würden, der neue.
    const sum = Object.values(out).reduce((a, w) => a + w, 0);
    if (Number.isFinite(budget) && sum > budget) {
      for (const id of Object.keys(out)) if (out[id] > rounded[id]) out[id] = rounded[id];
    }
    return out;
  }

  // Bedarf mit Halten: steigt er, gilt er sofort; sinkt er, erst nach DEMAND_HOLD_MS.
  function heldDemand(id, w) {
    const t = now();
    const h = heldNeed.get(id);
    if (!h || w >= h.w || t - h.at >= DEMAND_HOLD_MS) {
      heldNeed.set(id, { w, at: t });
      return w;
    }
    return h.w;
  }

  // § 14a: Was die Wallbox noch ziehen darf, bis eine kleinere
  // Grenze an ihr quittiert ist (Wallbox-Steuerung, eos-evcc-bridge
  // gridCapBoundW). Ohne bestätigte Grenze ihre volle Leistung, mindestens
  // aber, was sie gerade zieht. Ohne Wallbox-Steuerung (Tests, alte
  // Aufrufer): nichts zurückhalten.
  let measuredHoldOn = false;
  // Warum zurückgehalten wird (Anzeige, Protokoll): 'unconfirmed' (Grenze
  // unterwegs oder nicht quittiert), 'not_steerable' (Box eingerichtet, aber
  // DVhub kann sie gerade nicht steuern — z. B. Victron vor dem GX-Scan),
  // 'measured' (sie zieht mehr, als DVhub ihr vorgegeben hat).
  let holdReason = null;
  function wallboxHoldW(wb) {
    const bridge = ctx.eosEvccBridge;
    holdReason = null;
    if (typeof bridge?.gridCapBoundW !== 'function') return 0;
    const maxW = Math.max(0, Number(wb.powerW) || 0);
    const bound = bridge.gridCapBoundW();
    const unknown = bound == null || !Number.isFinite(Number(bound));
    const base = unknown ? maxW : Math.min(maxW, Math.max(0, Number(bound)));
    let steerable = null;
    if (unknown && typeof bridge.chargerSteerable === 'function') {
      try { steerable = bridge.chargerSteerable(); } catch { steerable = null; }
    }
    holdReason = steerable === false ? 'not_steerable' : 'unconfirmed';
    // Untergrenze: was die Box gerade zieht. Von Hand umgestellt, Rückfallstrom
    // der Box, eingestellte Höchstleistung unter der Leistung der Box — der
    // Nachweis kennt nur DVhubs eigene Befehle. Kleine Abweichungen (Messung,
    // Netzspannung, Rundung) zählen nicht. Mit Hysterese: Liegt die Messung
    // einmal über der Toleranz, zählt sie ganz, bis sie unter die halbe
    // Toleranz fällt — kein Flattern, keine Unterdeckung.
    const measured = wb.measuredW == null ? NaN : Number(wb.measuredW);
    if (!Number.isFinite(measured)) { measuredHoldOn = false; return base; }
    const tol = Math.max(300, base * 0.05);
    if (measured > base + tol) measuredHoldOn = true;
    else if (measured < base + tol / 2) measuredHoldOn = false;
    if (measuredHoldOn && measured > base) holdReason = 'measured';
    return measuredHoldOn ? Math.max(base, Math.round(measured)) : base;
  }

  // Gegenrichtung: Ein Gerät mit kleinerem Anteil (Wärmepumpe, Klima, weitere
  // EEBUS-Geräte) setzt seine Grenze erst nach und nach um. Was es messbar noch
  // über seinem Anteil zieht, zählt als belegt — die Wallbox bekommt es erst,
  // wenn es angekommen ist. Kleine Abweichungen zählen nicht; mit Hysterese wie
  // beim Rückhalt der Wallbox.
  // Einmal erkannt, gilt der größte Überhang, bis die Messung OVER_HOLD_MIN_MS
  // lang nicht mehr über der Toleranz lag — eine schwankende Messung ließe die
  // übrigen Anteile sonst bei jedem Takt springen (und jede Senkung stößt
  // einen Befehl an die Wallbox an). Im Zweifel bleibt etwas mehr belegt.
  const overOn = new Map();
  function consumerOverW(d, shareW) {
    const measured = d.measuredW == null ? NaN : Number(d.measuredW);
    if (!Number.isFinite(measured)) { overOn.delete(d.id); return 0; }
    const tol = Math.max(300, shareW * 0.05);
    const over = Math.max(0, Math.round(measured) - shareW);
    const h = overOn.get(d.id);
    if (measured > shareW + tol) {
      overOn.set(d.id, { lastHighAt: now(), peakW: Math.max(over, h?.peakW ?? 0) });
      return Math.max(over, h?.peakW ?? 0);
    }
    if (!h) return 0;
    if (measured < shareW + tol / 2 && now() - h.lastHighAt >= OVER_HOLD_MIN_MS) { overOn.delete(d.id); return 0; }
    return h.peakW;
  }

  function consumersFor(controllable, c) {
    return controllable.map((d) => {
      const base = { id: d.id, kind: d.kind, maxW: d.powerW };
      if (!c.demandFirst) return base;
      const raw = d.fixedNeedKnown
        ? Math.min(d.powerW, d.fixedNeedW ?? d.powerW)
        : demandW({ kind: d.kind, maxW: d.powerW, currentW: d.measuredW, startW: d.startW, available: d.available });
      // Auf den 100-W-Schritt aufrunden: stable() rundet die Anteile ab — ein
      // Bedarf von genau 4140 W (6 A × 3) würde sonst 4100 W und reichte nicht
      // zum Anlaufen (Codex e2877dc9).
      const need = heldDemand(d.id, Math.min(d.powerW, Math.ceil(raw / SHARE_STEP_W) * SHARE_STEP_W));
      const prev = ownShare(lastShares, d.id);
      const atCap = d.measuredW != null && prev != null && prev > 0
        && d.measuredW >= prev - Math.max(AT_CAP_TOL_MIN_W, AT_CAP_TOL_SHARE * prev);
      return { ...base, needW: need, atCap };
    });
  }

  // --- Akku-Hilfe ---------------------------------------------------------------
  //
  // Rechtsgrundlage: BK6-22-300 Anlage 1 — begrenzt ist der netzwirksame
  // Leistungsbezug der SteuVE (Ziffer 2.3); bei Steuerung mittels EMS gilt die
  // Vorgabe für ihren gemeinsamen Bezug, gemessen am Netzanschlusspunkt, und der
  // Betreiber teilt sie nach eigener Maßgabe auf (Ziffer 4.5.2). Deckt der
  // Hausspeicher die Last der SteuVE, sinkt deren netzwirksamer Bezug — DVhub
  // lässt den Speicher deshalb zuerst entladen und kürzt nur den Rest.
  // Gekürzt wird weiter nach dem GEMESSENEN Netzbezug (budgetW rechnet laufende
  // Entladung und PV als Überschuss mit), nicht nach der Zusage des Speichers.
  //
  // Benötigte Akku-Hilfe = Bedarf der SteuVE − (Grenze − belegt) + Haushalt
  // ohne Speicher (Bezug − SteuVE + laufende Entladung; negativ = PV-Überschuss).
  // Die laufende Entladung wird herausgerechnet: sonst sänke die Anforderung,
  // sobald der Speicher liefert, und die Hilfe schwänge.
  //
  // Schnittstelle (die Akku-Steuerung baut der Netzanschluss-Akku-Zweig bzw.
  // bei Victron der positive Netz-Sollwert):
  //   ctx.batteryAssist.request({ source: 'p14a', coverW, untilMs })
  //     → { ok: boolean, acceptedW?: number, reason?: string } (auch als Promise)
  //   coverW = 0 gibt die Anforderung frei.
  function assistNeededW({ consumers, limitW, reservedW, gridImportW, steuveW }) {
    const bp = Number(state.victron?.batteryPowerW);
    const dischargeW = Number.isFinite(bp) ? Math.max(0, -bp) : 0;
    const houseW = gridImportW - steuveW + dischargeW;
    const needSum = consumers.filter((x) => x.kind !== 'speicher')
      .reduce((a, x) => a + (x.needW ?? x.maxW), 0);
    const w = needSum - (limitW - reservedW) + houseW;
    return w > 0 ? Math.ceil(w / SHARE_STEP_W) * SHARE_STEP_W : 0;
  }

  // Anfragen nacheinander: eine ältere Anforderung darf eine spätere Freigabe
  // nicht überholen (asynchrone Anbieter); während einer laufenden Anfrage zählt
  // nur der jeweils neueste Wunsch. Eine Freigabe gilt erst als erledigt, wenn
  // der Anbieter sie bestätigt — sonst wird sie wiederholt (Codex 0fc9c779).
  function requestAssist(coverW, untilMs) {
    if (typeof ctx.batteryAssist?.request !== 'function') return;
    assistRequestedW = coverW;
    if (coverW === 0 && assistAckedW === 0 && !assistInflight && assistQueued == null) return;
    if (assistInflight) {
      // Gleicher Wunsch (Leistung und Frist) wie die laufende Anfrage: nichts nachschieben.
      assistQueued = coverW === assistInflightW && untilMs === assistInflightUntil ? null : { coverW, untilMs };
      return;
    }
    sendAssist(coverW, untilMs);
  }

  function sendAssist(coverW, untilMs) {
    const done = (r) => {
      assistReply = r || null;
      assistAckedW = r?.ok === true ? coverW : null;
      assistInflight = false;
      assistInflightW = null;
      assistInflightUntil = null;
      const next = assistQueued;
      assistQueued = null;
      // Über requestAssist: eine bestätigte Freigabe wird nicht wiederholt (Codex 85412691).
      if (next) requestAssist(next.coverW, next.untilMs);
    };
    let res;
    try {
      res = ctx.batteryAssist.request({ source: 'p14a', coverW, untilMs });
    } catch (e) {
      done({ ok: false, reason: e?.message || String(e) });
      return;
    }
    if (res && typeof res.then === 'function') {
      assistInflight = true;
      assistInflightW = coverW;
      assistInflightUntil = untilMs;
      res.then(done, (e) => done({ ok: false, reason: e?.message || String(e) }));
    } else {
      done(res);
    }
  }

  function update() {
    const c = cfgNow();
    firstUpdateAt ??= now();
    syncRelaySubscription(c);
    const list = devices();
    const pmin = computePmin14a(forPmin(list));
    const eebusW = Number.isFinite(state.ctrl?.eebusConsumptionLimitW) ? state.ctrl.eebusConsumptionLimitW : null;
    // Relais meldet nur „gedimmt“: es gilt die Mindestleistung, mindestens 4,2 kW.
    const relayW = relayActive(c) ? Math.max(P14A_MIN_W, pmin.pminW) : null;
    const candidates = [['eebus', eebusW], ['relay', relayW]].filter(([, w]) => w != null);
    const [source, limitW] = candidates.length
      ? candidates.reduce((a, b) => (b[1] < a[1] ? b : a))
      : [null, null];
    const active = limitW != null;
    // Not-Halt („als ob die Kiste aus ist“, Christin 10.11.2026): § 14a ist
    // ausgesetzt — keine Aufteilung, keine Grenzen an Wallbox, Speicher und
    // EEBUS-Geräte, keine Akku-Hilfe. Die Vorgabe des Netzbetreibers wird weiter
    // gelesen, angezeigt und protokolliert.
    const suspended = state.ctrl?.discretionaryWritesPaused === true;

    let budget = null;
    let shares = {};
    let wallboxHold = null;
    let consumerHold = null;
    let consumers = [];
    const reserved = {};
    const assist = { neededW: 0, requestedW: 0, acceptedW: null, reason: null };
    if (active && !suspended) {
      const controllable = list.filter((d) => d.controllable);
      const steuveW = controllable.reduce((s, d) => s + d.currentW, 0);
      // Zählerwert nur gültig und frisch (BK6-22-300: die Vorgabe darf nur um
      // einen gemessenen PV-Überschuss wachsen). Beim Start steht grid_total_w
      // schon auf 0, meter.ok aber auf false; bei einem Lesefehler bleibt der
      // alte Wert stehen (polling.js) — beides ergäbe einen erfundenen
      // Überschuss (Fable R2 P1-1: 4,2 kW Vorgabe → 21,2 kW verteilt). Ohne
      // gültigen Wert gilt die Vorgabe ohne Zuschlag (im Zweifel strenger).
      const meter = meterImport(state, getCfg(), { now: now(), maxAgeMs: METER_MAX_AGE_MS });
      const gridImportW = meter.fresh ? meter.importW : null;
      budget = budgetW({ limitW, gridImportW, steuveW, usePvSurplus: c.usePvSurplus });
      // Belegt: nicht erreichbare Geräte (Failsafe-Wert) und von Hand
      // eingetragene EMS-Geräte (Nennleistung), die DVhub nicht begrenzen kann.
      let free = budget;
      for (const d of list.filter((x) => !x.controllable && x.reserveW > 0)) {
        // A13: eigener Eintrag — bei id „__proto__“ ging die Reservierung sonst verloren und free wurde NaN.
        free -= setShare(reserved, d.id, Math.min(free, d.reserveW));
      }
      consumers = consumersFor(controllable, c);
      // Akku-Hilfe: nur mit Messwert am Anschlusspunkt (Rückkopplung) und mit
      // PV-Überschuss-Rechnung, nie im Not-Halt (dort nur die Pflicht-Reduzierung);
      // derselbe gültige, frische Zählerwert wie fürs Budget.
      const provider = typeof ctx.batteryAssist?.request === 'function';
      const reservedW = Object.values(reserved).reduce((a, w) => a + w, 0);
      assist.neededW = Number.isFinite(gridImportW)
        ? assistNeededW({ consumers, limitW, reservedW, gridImportW, steuveW }) : 0;
      if (!c.batteryAssist) assist.reason = 'off';
      else if (!provider) assist.reason = 'no_provider';
      else if (state.ctrl?.discretionaryWritesPaused === true) assist.reason = 'not_halt';
      else if (!c.usePvSurplus || !Number.isFinite(gridImportW)) assist.reason = 'no_measurement';
      else assist.reason = null;
      const assisting = assist.reason == null && assist.neededW > 0;
      requestAssist(assist.reason == null ? assist.neededW : 0, state.ctrl?.eebusConsumptionLimitUntil ?? null);
      // Solange der Speicher hilft, lädt er nicht aus dem Netz (Anteil 0).
      const allocConsumers = assisting ? consumers.filter((x) => x.kind !== 'speicher') : consumers;
      const allocOpts = { mode: c.allocation, priority: c.priority, demand: c.demandFirst };
      const alloc = allocateBudget(free, allocConsumers, allocOpts);
      // Erst senken, dann anheben: Solange die Wallbox ihre kleinere Grenze
      // nicht quittiert hat, darf sie mit der alten weiterladen. Ihr neuer
      // Anteil geht trotzdem raus; die übrigen Geräte teilen sich nur, was neben
      // der alten Grenze frei ist — sonst lägen beide zusammen über der Vorgabe.
      let holdExtraW = 0;
      const wbDev = controllable.find((d) => d.id === 'wallbox');
      if (wbDev && allocConsumers.some((x) => x.id === 'wallbox')) {
        const holdW = wallboxHoldW(wbDev);
        const wbShare = Math.floor((ownShare(alloc, 'wallbox') ?? 0) / SHARE_STEP_W) * SHARE_STEP_W;
        holdExtraW = Math.max(0, holdW - wbShare);
        if (holdExtraW > 0) {
          const others = allocConsumers.filter((x) => x.id !== 'wallbox');
          const rest = allocateBudget(Math.max(0, free - holdW), others, allocOpts);
          for (const x of others) setShare(alloc, x.id, Math.min(ownShare(alloc, x.id) ?? 0, ownShare(rest, x.id) ?? 0));
        }
        wallboxHold = holdExtraW > 0 ? { holdW, shareW: wbShare, reason: holdReason } : null;
      }
      shares = stable(alloc, free - holdExtraW);
      // Die Hysterese kann die Wallbox unter ihrem neuen Anteil und die übrigen
      // darüber halten: dann gelten für alle die neuen, abgerundeten Werte.
      if (wallboxHold) {
        const othersW = Object.entries(shares).reduce((a, [id, w]) => a + (id === 'wallbox' ? 0 : w), 0);
        if (othersW + Math.max(ownShare(shares, 'wallbox') ?? 0, wallboxHold.holdW) > free) {
          for (const id of Object.keys(shares)) setShare(shares, id, Math.floor((ownShare(alloc, id) ?? 0) / SHARE_STEP_W) * SHARE_STEP_W);
        }
      }
      // Gegenrichtung (siehe consumerOverW): Der Speicher zählt nicht — sein
      // Messwert ist die Akkuleistung, nicht sein Netzbezug.
      // Liegt die Summe aus Anteilen und diesem Überhang über dem freien
      // Budget, wird zuerst zurückgenommen, was andere Geräte gerade mehr
      // bekommen hätten (Speicher, weitere EEBUS-Geräte, Wallbox), dann die
      // Wallbox, dann die übrigen.
      let overW = 0;
      for (const d of controllable) {
        if (d.id === 'wallbox' || d.kind === 'speicher') continue;
        const share = ownShare(shares, d.id) ?? 0;
        const over = consumerOverW(d, share);
        if (over > 0) {
          overW += over;
          consumerHold ??= {};
          setShare(consumerHold, d.id, share + over);
        }
      }
      for (const id of overOn.keys()) if (!controllable.some((d) => d.id === id)) overOn.delete(id);
      if (overW > 0) {
        let excess = Object.values(shares).reduce((a, w) => a + (Number(w) || 0), 0) + overW - free;
        const cut = (id, maxCut) => {
          if (excess <= 0 || maxCut <= 0) return;
          const cur = ownShare(shares, id) ?? 0;
          const c = Math.min(cur, maxCut, Math.ceil(excess / SHARE_STEP_W) * SHARE_STEP_W);
          setShare(shares, id, cur - c);
          excess -= c;
        };
        const ids = Object.keys(shares).filter((id) => ownShare(consumerHold, id) == null);
        for (const id of ids) cut(id, (ownShare(shares, id) ?? 0) - (ownShare(lastShares, id) ?? 0));
        if (ids.includes('wallbox')) cut('wallbox', Infinity);
        for (const id of ids) cut(id, Infinity);
      } else if (!consumerHold) overOn.clear();
      if (assisting) for (const x of consumers) if (x.kind === 'speicher') shares[x.id] = 0;
      // Nicht erreichbare EEBUS-Hauptwallbox: ausdrücklich 0 statt „kein
      // Anteil“ — null hieße für die Wallbox-Steuerung „keine Grenze“.
      if (list.some((d) => d.id === 'wallbox' && d.unreachable)) shares.wallbox = 0;
    } else {
      heldNeed.clear();
      overOn.clear();
      requestAssist(0, null);
      assist.reason = suspended && active ? 'not_halt' : null;
    }
    assist.requestedW = assistRequestedW;
    assist.acceptedW = assistRequestedW > 0 && assistAckedW === assistRequestedW && assistReply?.ok === true
      && Number.isFinite(Number(assistReply.acceptedW))
      ? Number(assistReply.acceptedW) : null;
    lastShares = shares;
    const needById = Object.fromEntries(consumers.filter((x) => x.needW != null).map((x) => [x.id, x.needW]));

    // Der Netzbetreiber muss mindestens Pmin,14a gewähren (Ziffer 4.5). Eine
    // kleinere Vorgabe setzt DVhub trotzdem um (Ziffer 4.6), meldet sie aber.
    const belowPmin = active && pmin.pminW > 0 && limitW < pmin.pminW;
    const key = `${active ? `${source}:${limitW}` : 'off'}${suspended ? ':not_halt' : ''}`;
    if (key !== lastActiveKey) {
      lastActiveKey = key;
      if (suspended) pushLog('paragraph14a_suspended_nothalt', { source, limitW }, 'warn');
      else pushLog(active ? 'paragraph14a_limited' : 'paragraph14a_released', active
        ? { source, limitW, pminW: pmin.pminW, budgetW: budget, shares }
        : {});
      if (belowPmin) pushLog('paragraph14a_below_minimum', { source, limitW, pminW: pmin.pminW }, 'warn');
    }

    Object.assign(ui, {
      active,
      suspended: suspended ? 'not_halt' : null,
      limitW,
      source,
      belowPmin,
      sources: { eebus: eebusW, relay: relayW },
      pminW: pmin.pminW,
      n: pmin.n,
      gzf: pmin.gzf,
      formula: pmin.formula,
      devices: list.map(({ id, name, kind, powerW, control, controllable, measuredW, unreachable, source: src }) => ({
        id, name, kind, powerW, control, controllable, source: src, unreachable: unreachable === true,
        currentW: controllable ? measuredW ?? null : null,
        needW: ownShare(needById, id) ?? null,
        reservedW: ownShare(reserved, id) ?? null,
      })),
      ignored: pmin.ignored,
      budgetW: budget,
      shares,
      reserved,
      batteryAssist: assist,
      batteryGridW: active && !suspended ? (shares.speicher ?? 0) : null,
      wallboxCapW: active && !suspended && shares.wallbox != null ? shares.wallbox : null,
      // Die Wallbox hat ihre kleinere Grenze noch nicht bestätigt —
      // bis dahin bleibt so viel für sie belegt.
      wallboxHoldW: wallboxHold ? wallboxHold.holdW : null,
      wallboxHoldReason: wallboxHold ? wallboxHold.reason : null,
      // Geräte, die ihren kleineren Anteil noch nicht umgesetzt haben: was sie
      // noch ziehen (id → W); so viel bekommt die Wallbox noch nicht.
      consumerHoldW: consumerHold,
      relay: { enabled: c.relay.enabled, topic: c.relay.topic, level: relay.level, at: relay.at, activeWhen: c.relay.activeWhen, restored: relay.restored, restoredExpired: relay.restoredExpired === true },
    });
    state.ctrl.p14aBatteryGridW = ui.batteryGridW;
    state.ctrl.p14aWallboxCapW = ui.wallboxCapW;
    wallboxHoldActive = wallboxHold != null;
    // Protokoll erst, wenn die Bestätigung länger ausbleibt (eine erreichbare
    // Box quittiert meist in Sekunden; sonst stünde jede Absenkung doppelt drin).
    if (wallboxHold) {
      if (holdSince == null) holdSince = now();
      // Wechselt der Grund (z. B. nicht steuerbar → nicht bestätigt), noch einmal.
      if ((!holdLogged && now() - holdSince >= HOLD_LOG_AFTER_MS) || (holdLogged && holdLoggedReason !== wallboxHold.reason)) {
        holdLogged = true;
        holdLoggedReason = wallboxHold.reason;
        pushLog('paragraph14a_wallbox_hold', { shareW: wallboxHold.shareW, holdW: wallboxHold.holdW, reason: wallboxHold.reason }, 'warn');
      }
    } else {
      if (holdLogged) pushLog('paragraph14a_wallbox_hold_end', {});
      holdSince = null;
      holdLogged = false;
    }
    // Gegenrichtung ebenso: erst protokollieren, wenn ein Gerät länger über
    // seinem kleineren Anteil bleibt (setzt die Grenze nicht um).
    if (consumerHold) {
      if (consumerHoldSince == null) consumerHoldSince = now();
      if (!consumerHoldLogged && now() - consumerHoldSince >= HOLD_LOG_AFTER_MS) {
        consumerHoldLogged = true;
        pushLog('paragraph14a_consumer_hold', { drawW: { ...consumerHold }, shares: { ...shares } }, 'warn');
      }
    } else {
      if (consumerHoldLogged) pushLog('paragraph14a_consumer_hold_end', {});
      consumerHoldSince = null;
      consumerHoldLogged = false;
    }
    // Kleinerer Anteil (oder neue Grenze): die Wallbox-Steuerung gleich setzen
    // lassen statt erst im nächsten Takt — bis zur Quittung warten die übrigen
    // Geräte. Ohne Zwang: ein unveränderter Befehl geht nicht noch
    // einmal raus.
    const capNow = ui.wallboxCapW;
    if (capNow != null && (lastWallboxCapW == null || capNow < lastWallboxCapW)) {
      // Nach der Quittung gleich neu aufteilen, nicht erst im nächsten Takt.
      Promise.resolve().then(() => ctx.eosEvccBridge?.tick?.())
        .then(() => { if (timer != null && wallboxHoldActive) update(); })
        .catch(() => {});
    }
    lastWallboxCapW = capNow;
    // Im Not-Halt bekommen die Geräte nichts — das Aufheben schreibt neu
    // (services/eebus resumeAfterEmergencyStop).
    if (suspended) return;

    const eebusShares = {};
    for (const d of list) if (d.source === 'eebus' && !d.unreachable) eebusShares[d.id] = active ? (shares[d.id] ?? 0) : null;
    // EEBUS-Hauptwallbox: ihr Anteil geht über die Wallbox-Steuerung (Ampere)
    // und zusätzlich direkt als LPC-Grenze in Watt ans Gerät — die Umrechnung
    // über Phasen und Spannung kann sonst mehr erlauben (Codex e579fc30).
    const wbEntry = list.find((d) => d.id === 'wallbox' && d.lpcId);
    if (wbEntry) eebusShares[wbEntry.lpcId] = active ? (shares.wallbox ?? 0) : null;
    // Netzanschluss (services/grid-connection): dessen Grenzen je EEBUS-Gerät
    // kommen dazu — je Gerät gilt die kleinste (auch ohne §14a-Vorgabe).
    const gcCaps = ctx.gridConnection?.eebusCaps?.() || null;
    const merged = mergeDeviceCaps(eebusShares, gcCaps);
    // Eine Netzanschluss-Grenze hat keine Ablaufzeit — DVhub nimmt sie selbst
    // zurück. Bestimmt sie ein Gerät, geht die Grenze ohne §14a-Dauer raus.
    // Je Gerät: nur wo sie bindet, sonst gilt die §14a-Dauer (Codex fb52348a, P2).
    const untilById = {};
    for (const [id, w] of Object.entries(gcCaps || {})) {
      if (w != null && merged[id] === w) untilById[id] = null;
    }
    ctx.eebus?.applyConsumptionShares?.(merged, state.ctrl?.eebusConsumptionLimitUntil ?? null, untilById);
    // Eine neue oder strengere Grenze gilt an der Wallbox sofort (Brücke).
    Promise.resolve(ctx.eosEvccBridge?.limitsChanged?.())
      .catch((e) => pushLog('paragraph14a_wallbox_error', { error: e?.message || String(e) }, 'warn'));
  }

  function start() {
    if (timer) return;
    update();
    timer = setIntervalFn(update, TICK_MS);
  }

  function stop() {
    if (timer) clearIntervalFn(timer);
    timer = null;
  }

  /**
   * Ist die Vorgabe nach dem Start schon bekannt? Steuerbox: bis sie sich meldet
   * oder der Failsafe gilt (höchstens 120 s, services/eebus). Relais ohne
   * gespeicherten Zustand: bis zur ersten Meldung, höchstens 60 s — viele
   * melden nur Wechsel, dann gilt wie bisher „keine Vorgabe“.
   */
  function limitsKnown() {
    if (firstUpdateAt == null) return false;
    const c = cfgNow();
    if (c.relay.enabled && relay.level == null && now() - firstUpdateAt < RELAY_UNKNOWN_MS) return false;
    return ctx.eebus?.gridLimitKnown?.() !== false;
  }

  /** Mindestleistung der aktuellen Geräteliste (für den Failsafe-Vorgabewert). */
  // Eine Victron-Wallbox, die mit diesem Profil nicht steuerbar ist
  // (wallbox/victron-host.js), zählt nicht für Pmin,14a.
  function forPmin(list) {
    const cfg = getCfg() || {};
    return resolveEvccBridgeConfig(cfg).charger === 'victron' && victronWallboxBlocked(cfg) ? list.filter((d) => d.id !== 'wallbox') : list;
  }

  function pminW() {
    return computePmin14a(forPmin(devices())).pminW;
  }

  /** Kurzfassung für Leitstand und Installateurportal. */
  function summary() {
    return {
      active: ui.active,
      suspended: ui.suspended ?? null,
      limitW: ui.limitW,
      source: ui.source,
      belowPmin: ui.belowPmin,
      pminW: ui.pminW,
      n: ui.n,
      gzf: ui.gzf,
      formula: ui.formula,
      allocation: cfgNow().allocation,
      demandFirst: cfgNow().demandFirst,
      budgetW: ui.budgetW,
      shares: { ...ui.shares },
      reserved: { ...ui.reserved },
      // für die Wallbox belegt, bis sie ihre kleinere Grenze bestätigt (null = nichts).
      wallboxHoldW: ui.wallboxHoldW ?? null,
      wallboxHoldReason: ui.wallboxHoldReason ?? null,
      consumerHoldW: ui.consumerHoldW ? { ...ui.consumerHoldW } : null,
      batteryAssist: { ...ui.batteryAssist },
      // Störungen der Gerätesteuerung (nicht erreichbar, nicht umgesetzt …)
      issues: ctx.eebus?.controlIssues?.() || [],
      devices: ui.devices.map((d) => ({ ...d })),
      relay: { ...ui.relay },
    };
  }

  return { start, stop, update, pminW, summary, limitsKnown, _relay: relay };
}
