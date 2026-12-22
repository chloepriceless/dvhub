// services/optimizer/grid-share.js — Netzstrom-Zähler im Akku (Christin 01./02.11.2026).
//
// Netzladen (dynamischer Tarif, §14a Modul 3) an einer PV-Anlage in der
// Direktvermarktung: Es darf rechnerisch NIE Netzstrom mit Marktprämie verkauft
// werden. Dazu führt DVhub einen virtuellen Zähler, wie viel Netzstrom im Akku
// steckt, und sperrt die Akku-Einspeisung, solange es mehr als eine kleine
// Schwelle ist.
//
// Zählregel (Energieflüsse aus polling.js, Gleichstromseite des Akkus):
//   Netz→Akku          erhöht den Netzstrom-Anteil G um die geladene Energie —
//                      höchstens um den gemessenen Netzbezug (bei Fronius ist
//                      die PV-Leistung die AC-Leistung NACH dem Laden). Es zählt
//                      JEDE tatsächliche Netzladung, egal wer sie auslöst (EOS,
//                      Handeingabe, Zeitplan, fremde Steuerung) und ob Netzlade-
//                      oder MiSpeL-Freigabe gesetzt ist (Christin 03.11.2026:
//                      „dass wir rechnerisch nie Netzstrom verkaufen und
//                      Marktprämie dafür kassieren, will ich ausschließen“;
//                      Gegenprüfung Release 1.0.9, P2 — vorher zählte nur
//                      Netzladen mit Freigabe, 6 kW per Handeingabe blieben
//                      ungezählt). Regelrauschen filtert ein gleitendes
//                      30-s-Fenster (filterGridInflow): Netzladung liegt an,
//                      wenn dort im Mittel mindestens 150 W und mindestens 10 s
//                      lang Werte ab 150 W anlagen — dann zählt sie ab ihrem
//                      ersten Wert ab 150 W (Anlauf und kurze Einbrüche). So
//                      sperren Pendeln um den Sollwert (einige 10 W,
//                      Gegenprüfungen 8465a540 und f4bcc3ba) und kurze
//                      Regelvorgänge (Wolke, Laststoß) keine Anlage, eine
//                      stockende Ladung zählt trotzdem (Gegenprüfung 52a6c756).
//                      Verworfenes steht in der Tageszeile.
//   Akku→Haus          senkt G 1:1: Netzstrom zuerst ins Haus (Entscheidung
//                      Christin 20.11.2026: „Netzstrom zuerst ins Haus“). Bis
//                      dahin anteilig (G / Inhalt × Entladung) — auf Prod
//                      gingen in einer Nacht 12,9 kWh aus dem Akku ins Haus, G
//                      sank nur von 2,29 auf 1,63 kWh, die Sperre stand seit
//                      05.11. ohne Unterbrechung.
//   Akku→Netz          nimmt zuerst den Teil des Inhalts, der kein Netzstrom ist
//                      (PV: Inhalt über dem Boden − G), Netzstrom erst, wenn der
//                      aufgebraucht ist. Rechnerisch wird so nie Netzstrom
//                      verkauft, solange PV im Akku steckt; was danach als
//                      „Akku→Netz aus Netzstrom“ zählt, ist echter Netzstrom-
//                      Export (Nachweis).
//                      Inhalt für den PV-Teil: Victron meldet den Ladestand
//                      ganzzahlig, der Inhalt laut Lesung bleibt über viele
//                      Messungen gleich. „Lesung − G“ hielte jede schon
//                      gebuchte Ausfuhr für neuen PV (Codex 885ac894, P2), ein
//                      nur sinkender PV-Teil übersähe PV-Ladung (Codex
//                      df71923b, P1: Ausfuhr und Ladung im Wechsel ließen G bis
//                      0 sinken). Darum führt der Zähler den Inhalt zwischen
//                      zwei Lesungen mit: plus jede Akkuladung (PV und Netz,
//                      beide Akkus), minus Akku→Haus und Akku→Netz, begrenzt auf
//                      den Akku über dem Boden; was die Kappung (M21) aus G
//                      nimmt, nimmt sie auch aus dem Inhalt (Codex 6cad67cb,
//                      P2). Eine neue Lesung setzt ihn wieder auf die Messung;
//                      sie zeigt den Stand NACH dem Schritt, der Inhalt davor
//                      ist Messung − Laden + Entladung dieses Schritts (Codex
//                      6cad67cb, P2: sonst zählte das Laden doppelt). Genauer
//                      als die Lesung geht es nicht: an der Grenze PV/Netzstrom
//                      entscheidet ihre Rundung (Victron: halber
//                      Prozentschritt), wie bei der Kappung (M21). Laden zählt
//                      erst ab dem nächsten Schritt (deckt keine Ausfuhr im
//                      selben Schritt); Netzladung, die der Filter (siehe oben)
//                      erst später bestätigt, steht bis dahin im PV-Teil.
//   Reihenfolge        innerhalb eines Zählschritts: erst Haus, dann Netz.
//                      Reicht der Inhalt vor dem Schritt für die Entladung im
//                      Schritt, kommt umgekehrt dasselbe heraus. Nur wenn nicht
//                      (der mitgeführte Inhalt hinkt hinterher), weicht es ab:
//                      „erst Haus“ bucht dann mehr Netzstrom ins Haus und
//                      weniger ins Netz (rechnerisch weniger verkauft).
//                      Ohne sicheren Ladestand oder ohne Kapazität bucht
//                      Entladen nichts ab (siehe unten).
//   Verluste           G kann nie größer sein als der Akku-Inhalt über dem
//                      Boden: nach JEDEM Abgleich G = min(G, Inhalt), der
//                      Überschuss ist Verlust (M21, Entscheidung Christin
//                      19.11.2026: „wie im Feld gemessen“). Vorher galt
//                      (Ladestand + 1 %) × Kapazität, gekappt erst nach 60 s —
//                      der Rest blieb als Netzstrom stehen und hielt die Sperre
//                      (Sungrow 0,926 kWh bei 0,77 kWh Inhalt, Nebeling 1,875
//                      bei 1,0). Gekappt wird nur mit sicherem Ladestand und
//                      bekannter Kapazität (sonst: siehe unten).
//                      Gezählt wird an der Gleichstromseite des Akkus (Akku-
//                      leistung: Victron 842, Sungrow 5213, Fronius Model 160,
//                      Deye 590), höchstens der Netzbezug: der Wandlungsverlust
//                      des Wechselrichters beim Laden steckt NICHT in inWh.
//                      Was der Akku selbst verliert (DC rein > Inhalt), nimmt
//                      die Kappung am Inhalt heraus.
//   Unsichere Akkuwerte (gridShareBatteryUncertain: Lesefehler, alter Stempel,
//                      Einfrier-Wächter bzw. -Verdacht, Kreuzprobe; zweite
//                      Anlage veraltet) buchen NIE ab: Entladung gilt als 0.
//                      polling.js behält bei Fehlern den letzten Wert — sonst
//                      fiele die Sperre, ohne dass jemand weiß, ob der Akku
//                      entladen hat (Gegenprüfung Release 1.0.9, P2). Ist der
//                      Ladestand selbst unsicher, wird er nicht benutzt (keine
//                      Kappung). Zubuchen zählt weiter (vorsichtige Richtung:
//                      läuft Netzladen während eines Ausfalls weiter, fehlte es
//                      sonst), wird aber in der Tageszeile eigens ausgewiesen
//                      und ist immer durch die Akkukapazität begrenzt
//                      (Gegenprüfung 4cf16a5a, P2). Log einmal je Episode, die
//                      Tageszeile nennt die Minuten ohne Abbuchung.
// Akku-Inhalt = Ladestand × Kapazität (beide GX-Anlagen zusammen, wie EOS plant).
// Die Kapazität kommt nur aus der Einstellung (grid-share-poll.js); fehlt sie,
// ist der Inhalt unbekannt: keine Kappung, keine Abbuchung (capacityMissing).
//
// Sperre: gilt an einer PV-Anlage ohne MiSpeL-Option. An bei mehr als 100 Wh,
// frei erst wieder bei höchstens 50 Wh (Hysterese: sonst schaltet EOS bei
// jedem Pendeln um die Schwelle um und plant neu). Im reinen Netzspeicher gibt es keine geförderte
// Erzeugung, mit Pauschal- oder Abgrenzungsoption regelt die Option die
// Vermischung. Gesperrt heißt:
//   - Ausführung (schedule-eval): jeder diskretionäre negative Netz-Sollwert
//     wird auf den Live-PV-Überschuss gedeckelt (DC-PV mit Wandlungsverlust);
//     PV-Einspeisung bleibt, der Standard-Puffer (schedule.defaultGridSetpointW)
//     auch, aber höchstens 100 W.
//   - Planung: EOS bekommt die Akku-Netzeinspeisung abgeschaltet
//     (feedintariff/direct_marketing_enabled = false, eos-config-sync), der
//     eingebaute Planer allowGridDischarge = false.
//
// Persistenz: <DATA_DIR>/battery_grid_share.json (atomar, je Minute und bei
// jedem Sperrwechsel). Protokoll als Nachweis für die Direktvermarktung:
// <DATA_DIR>/battery_grid_share_log.jsonl — Sperrwechsel und eine Tageszeile je
// Kalendertag (Ortszeit), als CSV über /api/battery/grid-share/protocol.csv.

import fs from 'node:fs';
import path from 'node:path';

import { isGridStorageOnly, isGridChargeLicensed } from './grid-storage.js';
import { monoNow, monoStampAge } from '../mono-clock.js';
// isGridChargeLicensed nur noch für die Anzeige (summary.gridChargeEnabled) —
// gezählt wird jede Netzladung.

/** Ab mehr als 100 Wh Netzstrom im Akku ist die Akku-Einspeisung gesperrt … */
export const GRID_SHARE_LOCK_THRESHOLD_WH = 100;
/** … und erst bei höchstens 50 Wh wieder frei. */
export const GRID_SHARE_RELEASE_WH = 50;
/** Standard-Puffer während der Sperre höchstens 100 W (Christin: −100 W vernachlässigbar). */
export const GRID_SHARE_BUFFER_MAX_W = 100;
/** DC-PV kommt nur nach dem Wechselrichter ins Netz (vorsichtig 92 %, wie dcExportMode). */
export const GRID_SHARE_DC_PV_AC_FACTOR = 0.92;
/** Sicherheitsabstand zum Live-PV-Überschuss, damit die Regelung nicht aus dem Akku nachschiebt. */
export const GRID_SHARE_EXPORT_MARGIN_W = 100;
/** Längste Lücke zwischen zwei Messungen, die noch gezählt wird. */
export const GRID_SHARE_MAX_STEP_MS = 60_000;
/**
 * Höchstes Alter von Akkuleistung und Ladestand, mit dem noch abgebucht wird:
 * DVhubs Frische-Frist victron.telemetryMaxAgeMs (Standard 90 s, wie der
 * Entlade-Boden in schedule-eval), aber nie länger als 90 s — ein Zähler
 * integriert jeden alten Wert zu Energie.
 */
export const GRID_SHARE_FIELD_MAX_AGE_MS = 90_000;
/**
 * Netzladung gegen Regelrauschen: Netz→Akku zählt erst ab dieser Leistung …
 * Pendeln um den Sollwert liegt bei einigen 10 W (Victron-Standard-Sollwert
 * +50 W, Messrauschen ~40 W); echte Netzladung — EOS, Handeingabe, Victrons
 * eigenes Nachladen an der SoC-Grenze (5 A ≈ 250 W) — liegt darüber.
 */
export const GRID_SHARE_MIN_CHARGE_W = 150;
/**
 * … beurteilt über ein gleitendes Fenster dieser Länge: im Mittel mindestens
 * GRID_SHARE_MIN_CHARGE_W und mindestens ein Drittel der Fensterzeit ab dieser
 * Leistung. Kurze Regelvorgänge (Wolke: der Akku lädt einige Sekunden weiter
 * aus dem Netz, bis die Regelung nachzieht) bleiben darunter.
 */
export const GRID_SHARE_MIN_CHARGE_MS = 30_000;
/**
 * M36 (Feld 30.11.2026): Zählweise 2. Der Akku-Inhalt wird zwischen den Lesungen durchgehend fortgeschrieben; eine
 * neue Lesung setzt ihn nicht mehr neu. Liegt die Lesung innerhalb dieses Bands um den fortgeschriebenen Inhalt
 * (Stufen des Ladestands, beim Slave ganze Prozent), bleibt der Inhalt. Darüber hinaus gleicht er sich langsam an
 * (GRID_SHARE_CONTENT_PULL_MS), ab GRID_SHARE_CONTENT_REANCHOR_PCT sofort. So erzeugt eine gestufte Lesung weder
 * PV-Strom, der nie geladen wurde, noch wird verkaufter Netzstrom zu „Verlust“.
 */
export const GRID_SHARE_COUNT_VERSION = 2;
export const GRID_SHARE_CONTENT_BAND_PCT = 1;
export const GRID_SHARE_CONTENT_BAND_MIN_WH = 100;
export const GRID_SHARE_CONTENT_PULL_MS = 15 * 60_000;
export const GRID_SHARE_CONTENT_REANCHOR_PCT = 5;
/** Erst so lange sichere Werte beenden eine Unsicherheits-Episode im Log (kein Flattern). */
export const GRID_SHARE_UNCERTAIN_CLEAR_MS = 60_000;
/** Felder, aus denen polling.js Akkuflüsse und Akku-Inhalt rechnet. */
const BATTERY_FIELDS = [['batteryPowerW', 'battery_power'], ['soc', 'soc']];
/** Gründe, bei denen auch der Ladestand nicht benutzt wird (sonst nur die Akkuleistung unsicher). */
const SOC_UNCERTAIN_REASONS = new Set(['telemetry_frozen', 'source_mismatch', 'soc_error', 'soc_stale', 'second_battery_stale', 'soc_implausible', 'second_inverter_missing']);
export const GRID_SHARE_STATE_FILE = 'battery_grid_share.json';
export const GRID_SHARE_PROTOCOL_FILE = 'battery_grid_share_log.jsonl';

const PERSIST_INTERVAL_MS = 60_000;
const READ_ONLY_REFRESH_MS = 5_000;
const PROTOCOL_MAX_LINES = 5_000;

/** Gilt die Sperre für diese Anlage? PV-Anlage ohne MiSpeL-Option. */
export function gridShareLockApplies(cfg) {
  if (isGridStorageOnly(cfg)) return false;
  const mode = cfg?.optimizer?.mispel?.mode;
  return mode !== 'pauschal' && mode !== 'abgrenzung';
}

const pos = (v) => {
  const n = Number(v);
  return v != null && Number.isFinite(n) && n > 0 ? n : 0;
};
const finiteOrNull = (v) => (v != null && v !== '' && Number.isFinite(Number(v)) ? Number(v) : null);

/**
 * Sind Akkuleistung oder Ladestand unsicher? Gibt die Gründe zurück (leer = sicher).
 *   - Einfrier-Wächter (freeze.active) oder Kreuzprobe (sourceMismatch.active):
 *     dieselben Wachen wie der Entlade-Boden in schedule-eval und multi-gx;
 *     dazu der Einfrier-Verdacht (freezeSuspect.active) — ist der Wächter aus
 *     (ab Werk), läuft die Erkennung trotzdem (Gegenprüfung 4cf16a5a);
 *   - Lesefehler (errors.batteryPowerW / errors.soc): polling.js behält dann den alten Wert;
 *   - fieldUpdatedAt (letzte erfolgreiche Abfrage) älter als maxAgeMs
 *     (victron.telemetryMaxAgeMs, höchstens 90 s);
 *   - nur MQTT: fieldSourceAt (Empfangszeit des Werts; die Abfrage stempelt
 *     „jetzt“, auch wenn der Wert aus dem Cache kommt) älter als 90 s — eigene
 *     Frist, weil Venus ruhende Werte nur per Keepalive (30 s) neu schickt.
 * Ein fehlender Stempel heißt „nie gelesen“: dann ist der Wert null und es gibt
 * ohnehin keinen Fluss bzw. keinen Ladestand (polling.js setzt Wert und Stempel
 * zusammen) — kein Grund.
 */
export function gridShareBatteryUncertain(victron, { nowMs = Date.now(), maxAgeMs, clock = monoNow } = {}) {
  const v = victron || {};
  const reasons = [];
  if (v.freeze?.active === true || v.freezeSuspect?.active === true) reasons.push('telemetry_frozen');
  if (v.sourceMismatch?.active === true) reasons.push('source_mismatch');
  // M37 (Feld 02.12.): Ladestand eines Sungrow-WR unplausibel gesprungen (z. B. 0 beim Wiederverbinden) — polling.js
  // hält dann den letzten geprüften Wert; der Zähler bucht nichts ab und kappt nicht.
  if (v.sungrowSocUncertain && (v.sungrowSocUncertain.master || v.sungrowSocUncertain.slave)) reasons.push('soc_implausible');
  const cfgMax = Number(maxAgeMs);
  const max = Number.isFinite(cfgMax) && cfgMax > 0 ? Math.min(cfgMax, GRID_SHARE_FIELD_MAX_AGE_MS) : GRID_SHARE_FIELD_MAX_AGE_MS;
  for (const [field, tag] of BATTERY_FIELDS) {
    if (v.errors?.[field]) reasons.push(`${tag}_error`);
    // A26: Alter aus der monotonen Marke des Erzeugers (A24, Poller/MQTT-Empfang); ohne Marke Wanduhr wie bisher.
    const old = (box, limit) => {
      const at = Number(box?.[field]);
      if (!(at > 0)) return false;
      return (monoStampAge(box, field, clock) ?? (nowMs - at)) > limit;
    };
    if (old(v.fieldUpdatedAt, max) || old(v.fieldSourceAt, GRID_SHARE_FIELD_MAX_AGE_MS)) reasons.push(`${tag}_stale`);
  }
  return reasons;
}

/**
 * Ein Zählschritt (rein, ohne Zustand).
 * Entladung (Christin 20.11.2026, „Netzstrom zuerst ins Haus“): erst Akku→Haus, das G 1:1 senkt, dann Akku→Netz,
 * das zuerst den PV-Teil des Inhalts nimmt und erst danach Netzstrom. Ohne sicheren Ladestand oder Kapazität bucht
 * Entladen nichts ab.
 * @param {number} gridWh Netzstrom im Akku vor dem Schritt
 * @param {{dtMs:number, gridToBatteryW?:number, batteryToHomeW?:number, batteryToGridW?:number,
 *          batteryChargeW?:number, socPct?:number|null, capacityWh?:number|null, floorPct?:number,
 *          extraInWh?:number, contentCarry?:{storedWh:number, contentWh:number, movedSinceChangeWh?:number}|null}} p
 *   socPct: nur ein SICHERER Ladestand (der Tracker gibt bei unsicherem null) — ohne ihn keine Kappung am Inhalt
 *   und keine Abbuchung.
 *   batteryChargeW: jede Akkuladung (PV und Netz, beide Akkus) — nur für den mitgeführten Inhalt; G wächst allein
 *   über gridToBatteryW/extraInWh.
 *   contentCarry: mitgeführter Inhalt nach dem letzten Schritt (M36: gilt auch bei geänderter Lesung, abgeglichen
 *   über das Band GRID_SHARE_CONTENT_BAND_PCT; storedWh nur zur Information). Bis Zählweise 1 galt er nur
 *   bei unveränderter Lesung; sonst (oder ohne) zählt die Messung.
 * @returns {{gridWh:number, inWh:number, toHomeWh:number, toGridWh:number, lossWh:number, capLossWh:number, share:number,
 *            storedWh:number|null, contentWh:number|null}}
 */
export function stepGridShare(gridWh, { dtMs, gridToBatteryW, batteryToHomeW, batteryToGridW, batteryChargeW, socPct, capacityWh, floorPct = 0, extraInWh = 0, contentCarry = null } = {}) {
  const h = Math.max(0, Number(dtMs) || 0) / 3_600_000;
  const soc = finiteOrNull(socPct);
  const cap = finiteOrNull(capacityWh);
  const known = soc != null && cap != null && cap > 0;
  // M10 (Feld 16.11.): der nutzbare Akku-Inhalt — und damit die Obergrenze für den Netzstrom-Anteil — ist NUR die
  // Energie ÜBER der wirksamen Entlade-Grenze (DVhub-Boden). Unter dem Boden kann DVhub nicht entladen, also kann
  // dort auch kein „Netzstrom, der die Einspeisung sperrt" liegen. Bei Sungrow ist `soc` der ECHTE SoC (real %),
  // `floorPct` der wirksame Boden (max(hardFloor, geräteMin+Puffer)). Erreicht der Akku den Boden (soc ≤ floor), ist
  // der nutzbare Inhalt 0 → der Netzanteil wird gedeckelt auf 0, der Rest als Verlust gebucht, die Sperre fällt.
  const floor = Math.max(0, finiteOrNull(floorPct) ?? 0);
  const aboveFloorPct = known ? Math.max(0, Math.min(100, soc) - floor) : null;
  const storedWh = known ? aboveFloorPct / 100 * cap : null;
  let g = Math.max(0, Number(gridWh) || 0);
  // extraInWh: Netzladung aus früheren Schritten, die erst jetzt als echte
  // Ladung bestätigt ist (filterGridInflow).
  const inWh = pos(gridToBatteryW) * h + pos(extraInWh);
  // Entladung in diesem Schritt. Ohne sicheren Ladestand oder ohne Kapazität nimmt sie nichts weg — der Zähler bleibt
  // dann eher zu hoch als zu niedrig (Sperre im Zweifel an).
  const homeWh = known ? pos(batteryToHomeW) * h : 0;
  const exportWh = known ? pos(batteryToGridW) * h : 0;
  // Inhalt über dem Boden vor dem Schritt (PV-Teil = Inhalt − G): mitgeführt und mit der Lesung abgeglichen (M36,
  // unten), ohne mitgeführten Inhalt aus der Messung zurückgerechnet.
  const chargeWh = known ? pos(batteryChargeW) * h : 0;
  const maxContentWh = known ? Math.max(0, 100 - floor) / 100 * cap : null;
  // M36 (Zählweise 2): Der mitgeführte Inhalt gilt auch bei geänderter Lesung. Die Lesung zeigt den Stand NACH dem
  // Schritt, also minus Laden, plus Entladung dieses Schritts (Codex 6cad67cb P2). Innerhalb des Bands bleibt der
  // mitgeführte Inhalt, darüber gleicht er sich langsam an, bei großem Abstand sofort (Messung gilt).
  const measuredBeforeWh = known ? storedWh - chargeWh + homeWh + exportWh : null;
  const carried = known && contentCarry ? finiteOrNull(contentCarry.contentWh) : null;
  let contentBeforeRawWh = measuredBeforeWh;
  // Auch bei unveränderter Lesung abgleichen (Codex 54257b03 P2), sonst bliebe ein einmal falscher Inhalt stehen. Eine
  // gerundete Lesung (Victron, Slave: ganze Prozent) bleibt aber über viele Abfragen gleich, obwohl Energie fließt
  // (Codex 885ac894 P2 / df71923b P1). Darum zählt bei unveränderter Lesung die seit der letzten Änderung bewegte Energie
  // (Laden + Entladen) zur Toleranz: Fließt Energie, bleibt der mitgeführte Inhalt; im Leerlauf gleicht er sich an.
  const readingUnchanged = carried != null && contentCarry.storedWh === storedWh;
  const stepMovedWh = chargeWh + homeWh + exportWh;
  const movedSinceChangeWh = readingUnchanged ? Math.max(0, Number(contentCarry.movedSinceChangeWh) || 0) + stepMovedWh : 0;
  if (carried != null) {
    const diff = measuredBeforeWh - carried;
    const band = Math.max(GRID_SHARE_CONTENT_BAND_MIN_WH, GRID_SHARE_CONTENT_BAND_PCT / 100 * cap)
      + (readingUnchanged ? movedSinceChangeWh : 0);
    if (Math.abs(diff) <= band) contentBeforeRawWh = carried;
    else if (Math.abs(diff) <= GRID_SHARE_CONTENT_REANCHOR_PCT / 100 * cap) {
      const k = Math.min(1, (Math.max(0, Number(dtMs) || 0)) / GRID_SHARE_CONTENT_PULL_MS);
      contentBeforeRawWh = carried + Math.sign(diff) * (Math.abs(diff) - band) * k;
    }
  }
  // Am Boden ist der nutzbare Inhalt 0 — unabhängig vom mitgeführten Wert (M10/M21: dort fällt die Sperre).
  const atFloor = known && aboveFloorPct <= 0;
  const contentBeforeWh = known
    ? (atFloor ? 0 : Math.max(0, Math.min(maxContentWh, contentBeforeRawWh)))
    : null;
  const pvBeforeWh = known ? Math.max(0, contentBeforeWh - g) : 0;
  // 1. Akku→Haus: Netzstrom zuerst ins Haus, 1:1 (Christin 20.11.2026); nur was darüber hinausgeht, kommt aus PV.
  const toHomeWh = Math.min(g, homeWh);
  const pvAfterHomeWh = Math.max(0, pvBeforeWh - (homeWh - toHomeWh));
  // 2. Akku→Netz: zuerst der PV-Teil, Netzstrom erst danach.
  const exportFromPvWh = Math.min(pvAfterHomeWh, exportWh);
  const toGridWh = Math.min(g - toHomeWh, exportWh - exportFromPvWh);
  // Mitgeführter Inhalt nach dem Schritt: plus Laden, minus Entladung (Laden deckt erst ab dem nächsten Schritt).
  let contentWh = known ? Math.max(0, Math.min(maxContentWh, contentBeforeWh + chargeWh - homeWh - exportWh)) : null;
  g = g - toHomeWh - toGridWh + inWh;
  let lossWh = 0;
  // M21 (Entscheidung Christin 19.11.2026, „wie im Feld gemessen“): nach jedem Abgleich nie mehr Netzstrom als der
  // Inhalt über dem Boden — sofort, ohne Reserve und ohne Wartezeit. Der Überschuss (Ladeverluste im Akku,
  // nicht abgebuchte Entladung aus einer unsicheren Phase) ist Verlust. Vorher (Ladestand + 1 %) × Kapazität nach
  // 60 s — der Rest blieb stehen und hielt die Sperre.
  // M36: gekappt wird am abgeglichenen Inhalt (mitgeführt, höchstens um das Band neben der Lesung), am Boden auf 0.
  let capLossWh = 0;
  const capRefWh = known ? (atFloor ? 0 : contentWh) : null;
  if (capRefWh != null && g > capRefWh) {
    capLossWh = g - capRefWh;
    g = capRefWh;
    // Was die Kappung aus G nimmt, ist auch nicht mehr im mitgeführten Inhalt — sonst würde es zu PV (Codex 6cad67cb
    // P2: Netzladung bei unveränderter Lesung, gekappt, danach Ausfuhr als PV gezählt). Der PV-Teil bleibt gleich.
    if (contentWh != null) contentWh = Math.max(g, contentWh - capLossWh);
  }
  lossWh += capLossWh;
  // Nie mehr Netzstrom als der ganze Akku fasst — auch ohne Ladestand
  // (Zubuchen aus unsicheren Werten, Gegenprüfung 4cf16a5a, P2).
  if (cap != null && cap > 0 && g > cap) {
    lossWh += g - cap;
    g = cap;
  }
  const share = !known ? null : (g <= 0 ? 0 : (storedWh > 0 ? Math.min(1, g / storedWh) : 1));
  return { gridWh: g, inWh, toHomeWh, toGridWh, lossWh, capLossWh, share, storedWh, contentWh, movedSinceChangeWh: known ? movedSinceChangeWh : null };
}

/**
 * Höchste erlaubte Einspeisung (W, ≥ 0) während der Sperre: Live-PV-Überschuss
 * (AC-PV + DC-PV × 0,92 − Hauslast) minus Sicherheitsabstand, mindestens der
 * Standard-Puffer (höchstens 100 W). Unbekannte PV oder Last → nur der Puffer.
 */
export function gridShareExportCapW({ pvAcW, pvDcW, loadW, bufferW = 0, marginW = GRID_SHARE_EXPORT_MARGIN_W } = {}) {
  const buffer = Math.min(GRID_SHARE_BUFFER_MAX_W, Math.max(0, Math.abs(Number(bufferW) || 0)));
  const ac = finiteOrNull(pvAcW);
  const dc = finiteOrNull(pvDcW);
  const load = finiteOrNull(loadW);
  if (ac == null || dc == null || load == null) return Math.round(buffer);
  const pv = Math.max(0, ac) + Math.max(0, dc) * GRID_SHARE_DC_PV_AC_FACTOR;
  const surplus = pv - Math.max(0, load) - Math.max(0, Number(marginW) || 0);
  return Math.round(Math.max(buffer, surplus, 0));
}

/**
 * Regelrauschen von echter Netzladung trennen — über ein gleitendes Fenster
 * (GRID_SHARE_MIN_CHARGE_MS = 30 s) statt „am Stück“ (Gegenprüfung 52a6c756:
 * eine stockende Ladung — 25 s 500 W, 1 s 0 W — wurde nie bestätigt, und eine
 * bestätigte endete bei Rauschen mit einzelnen Spitzen nie).
 * Netzladung liegt an, solange im Fenster
 *   - der Mittelwert mindestens minW beträgt und
 *   - mindestens ein Drittel der Zeit (minAboveMs, 10 s) ein Wert ab minW
 *     anlag. Regelvorgänge nach einer Wolke dauern nur Sekunden; die halbe
 *     Fensterzeit verwarf eine stockende Ladung mit 12 s an / 18 s aus
 *     (Gegenprüfung 018dc85f, P3).
 * Liegt sie an, wird alles noch nicht Gebuchte im Fenster ab dem ersten Wert
 * ab minW gebucht (die ersten Sekunden einer Ladung und kurze Einbrüche),
 * danach jeder neue Wert.
 * Liegt sie nicht an, werden neue Werte nur vorgemerkt; was ungebucht aus dem
 * Fenster fällt, ist verworfen (Rauschen, kurze Regelvorgänge).
 * @param {{samples: Array<{endMs:number, dtMs:number, w:number, booked:boolean}>}|null} filter
 * @param {{nowMs:number, dtMs:number, inflowW:number, minW?:number, windowMs?:number, minAboveMs?:number}} p
 * @returns {{filter: object, inWh:number, droppedWh:number, active:boolean}}
 */
export function filterGridInflow(filter, { nowMs, dtMs, inflowW, minW = GRID_SHARE_MIN_CHARGE_W, windowMs = GRID_SHARE_MIN_CHARGE_MS, minAboveMs = GRID_SHARE_MIN_CHARGE_MS / 3 }) {
  const samples = filter?.samples ? filter.samples.slice() : [];
  const dt = Math.max(0, Number(dtMs) || 0);
  const whOf = (s) => s.w * s.dtMs / 3_600_000;
  if (dt > 0) samples.push({ endMs: nowMs, dtMs: dt, w: pos(inflowW), booked: false });
  const fromMs = nowMs - windowMs;
  let droppedWh = 0;
  while (samples.length && samples[0].endMs <= fromMs) {
    const s = samples.shift();
    if (!s.booked) droppedWh += whOf(s);
  }
  let energyWs = 0;
  let aboveMs = 0;
  for (const s of samples) {
    const overlapMs = Math.min(s.dtMs, s.endMs - fromMs);
    energyWs += s.w * overlapMs / 1000;
    if (s.w >= minW) aboveMs += overlapMs;
  }
  const active = energyWs * 1000 / windowMs >= minW && aboveMs >= minAboveMs;
  let inWh = 0;
  if (active) {
    // Beim Anlaufen erst ab dem ersten Wert ab minW buchen — Rauschen davor ist
    // keine Ladung. Ein schon gebuchter Wert heißt: die Ladung läuft weiter.
    let started = false;
    for (const s of samples) {
      if (s.booked) { started = true; continue; }
      s.booked = true;
      if (!started && s.w < minW) { droppedWh += whOf(s); continue; }
      started = true;
      inWh += whOf(s);
    }
  }
  return { filter: { samples }, inWh, droppedWh, active };
}

function localDate(ms, timeZone) {
  try {
    return new Intl.DateTimeFormat('en-CA', { timeZone: timeZone || 'Europe/Berlin', year: 'numeric', month: '2-digit', day: '2-digit' })
      .format(new Date(ms));
  } catch {
    return new Date(ms).toISOString().slice(0, 10);
  }
}

const r3 = (v) => Math.round(Number(v) * 1000) / 1000;
const emptyDay = (date) => ({ date, countVersion: GRID_SHARE_COUNT_VERSION, inWh: 0, toHomeWh: 0, toGridWh: 0, lossWh: 0, lockedMs: 0, maxGridWh: 0, uncertainMs: 0, uncertainInWh: 0, filteredInWh: 0 });

/**
 * @param {object} opts
 * @param {() => object} opts.getCfg
 * @param {(event:string, data?:object, level?:string) => void} [opts.pushLog]
 * @param {string} opts.dataDir Verzeichnis für Zustand und Protokoll
 * @param {(locked:boolean, summary:object) => void} [opts.onLockChange]
 * @param {boolean} [opts.readOnly] nur lesen (Web-Prozess neben dem Runtime-Worker)
 * @param {number} [opts.thresholdWh]
 * @param {() => number} [opts.monoNow] monotone Uhr für Abstände (A26); Zeitpunkte (Tag, Protokoll) bleiben Wanduhr
 */
export function createGridShareTracker({ getCfg, pushLog, dataDir, onLockChange, readOnly = false, thresholdWh = GRID_SHARE_LOCK_THRESHOLD_WH, monoNow: monoClock = monoNow } = {}) {
  const statePath = dataDir ? path.join(dataDir, GRID_SHARE_STATE_FILE) : null;
  const protocolPath = dataDir ? path.join(dataDir, GRID_SHARE_PROTOCOL_FILE) : null;
  const log = (event, data, level) => { try { pushLog?.(event, data, level); } catch { /* nie werfen */ } };
  const cfgNow = () => { try { return getCfg?.() || {}; } catch { return {}; } };

  // A26 (Christin 24.11.2026): Abstände (Zählschritt dt, Fenster der Netzladung, Speichertakt, Lese-Takt des
  // Web-Prozesses, Ende einer Unsicherheits-Episode) monoton — ein Sprung der Systemzeit bucht weder 60 s Phantom-
  // Netzladung noch verschluckt er einen Schritt. Zeitpunkte (Tageswechsel, Protokoll, since/updatedAt) bleiben Wanduhr.
  let st = null;
  let lastTickMono = null;
  let lastPersistMono = null;
  let dirty = false;
  let lastReadMono = null;
  let live = { toHomeW: 0, toGridW: 0 };
  // Unsicherheits-Episode fürs Log: { sinceMs (Wanduhr, Anzeige), sinceMono, reasons:Set }, endet erst nach
  // GRID_SHARE_UNCERTAIN_CLEAR_MS sicherer Werte (monoton gemessen).
  let uncertainEpisode = null;
  let certainSinceMono = null;
  // Fenster der Netzladung (filterGridInflow) — nur im Speicher: ein Neustart
  // mitten in den ersten Sekunden einer Ladung verliert höchstens diese.
  let inflowFilter = null;
  // Akkukapazität fehlt (grid-share-poll.js): einmal je Prozess und Episode melden.
  let capacityMissingLogged = false;
  // Mitgeführter Akku-Inhalt zwischen zwei Ladestands-Lesungen und die Lesung, zu der er gehört (stepGridShare
  // contentCarry, Codex 885ac894 P2 / df71923b P1). Nur im Speicher: nach einem Neustart zählt wieder die Messung.
  let contentCarry = null;

  function fresh() {
    return {
      version: 1,
      gridWh: 0,
      locked: false,
      since: new Date().toISOString(),
      updatedAt: null,
      storedWh: null,
      share: null,
      day: emptyDay(null),
      totals: { inWh: 0, toHomeWh: 0, toGridWh: 0, lossWh: 0 },
      countVersionSince: new Date().toISOString(),
      lockChangedAt: null,
      floorResetAt: null, // M10: wann zuletzt der Boden-Reset lief (Kachel-Hinweis)
    };
  }

  function load() {
    if (!statePath) return fresh();
    let text;
    try { text = fs.readFileSync(statePath, 'utf8'); } catch { return fresh(); }   // erster Start
    try {
      const raw = JSON.parse(text);
      if (!raw || typeof raw !== 'object' || !Number.isFinite(Number(raw.gridWh))) throw new Error('kein Zählerstand');
      const base = fresh();
      return {
        ...base,
        ...raw,
        gridWh: Math.max(0, Number(raw.gridWh)),
        // M36: ein angefangener Tag aus Zählweise 1 bleibt als solcher gekennzeichnet (gemischt = alte Zählweise).
        day: { ...base.day, ...(raw.day || {}), countVersion: raw.day ? (raw.day.countVersion ?? 1) : base.day.countVersion },
        totals: { ...base.totals, ...(raw.totals || {}) },
        // Seit wann Zählweise 2 läuft (Summen davor enthalten Zählweise 1).
        countVersionSince: raw.countVersionSince ?? new Date().toISOString(),
      };
    } catch (e) {
      // Datei da, aber unlesbar: laut melden — der Zähler fängt bei 0 an.
      log('grid_share_state_unreadable', { error: e?.message || String(e) }, 'error');
      return fresh();
    }
  }

  function persist(nowMs = Date.now(), mono = monoClock()) {
    if (readOnly || !statePath) return true;
    try {
      const tmp = statePath + '.tmp';
      const fd = fs.openSync(tmp, 'w');
      try {
        fs.writeSync(fd, JSON.stringify(st) + '\n');
        fs.fsyncSync(fd);   // Stromausfall auf SD-Karte: lieber alt als leer
      } finally {
        fs.closeSync(fd);
      }
      fs.renameSync(tmp, statePath);
      lastPersistMono = mono;
      dirty = false;
      return true;
    } catch (e) {
      log('grid_share_persist_error', { error: e?.message || String(e) }, 'warn');
      return false;
    }
  }

  function appendProtocol(entry) {
    if (readOnly || !protocolPath) return;
    try {
      fs.appendFileSync(protocolPath, JSON.stringify(entry) + '\n');
    } catch (e) {
      log('grid_share_protocol_error', { error: e?.message || String(e) }, 'warn');
    }
  }

  // limit: die jüngsten Einträge für die Anzeige (höchstens PROTOCOL_MAX_LINES);
  // Infinity nur für den Nachweis (CSV) — der braucht jede Zeile.
  function readProtocol(limit = 500) {
    if (!protocolPath) return [];
    let text;
    try { text = fs.readFileSync(protocolPath, 'utf8'); } catch { return []; }
    const lines = text.split('\n').filter(Boolean);
    const out = [];
    const n = limit === Infinity ? lines.length : Math.min(PROTOCOL_MAX_LINES, Math.max(1, Number(limit) || 1));
    for (const l of lines.slice(-n)) {
      try { out.push(JSON.parse(l)); } catch { /* kaputte Zeile überspringen */ }
    }
    return out;
  }

  function ensureLoaded() {
    if (!st) { st = load(); lastReadMono = monoClock(); return; }
    if (readOnly && monoClock() - lastReadMono > READ_ONLY_REFRESH_MS) { st = load(); lastReadMono = monoClock(); }
  }

  function lockFor(cfg) {
    if (!gridShareLockApplies(cfg)) return false;
    return st.locked ? st.gridWh > Math.min(GRID_SHARE_RELEASE_WH, thresholdWh) : st.gridWh > thresholdWh;
  }

  function closeDay(nowMs, cfg) {
    const d = st.day;
    if (d?.date) {
      appendProtocol({
        ts: new Date(nowMs).toISOString(),
        event: 'day',
        date: d.date,
        gridToBatteryKwh: r3(d.inWh / 1000),
        batteryToHomeFromGridKwh: r3(d.toHomeWh / 1000),
        batteryToGridFromGridKwh: r3(d.toGridWh / 1000),
        lossFromGridKwh: r3(d.lossWh / 1000),
        maxGridKwh: r3(d.maxGridWh / 1000),
        endGridKwh: r3(st.gridWh / 1000),
        endSharePct: st.share == null ? null : Math.round(st.share * 1000) / 10,
        lockedMinutes: Math.round(d.lockedMs / 60_000),
        uncertainMinutes: Math.round((d.uncertainMs || 0) / 60_000),
        uncertainGridToBatteryKwh: r3((d.uncertainInWh || 0) / 1000),
        filteredGridToBatteryKwh: r3((d.filteredInWh || 0) / 1000),
        lockApplies: gridShareLockApplies(cfg),
        // M36: Zählweise der Tageswerte. Zeilen ohne dieses Feld stammen aus Zählweise 1 (verkaufter Netzstrom bei
        // gestuftem Ladestand zu niedrig, „Verlust“ zu hoch) und werden nicht umgeschrieben.
        countVersion: d.countVersion ?? 1,
      });
    }
  }

  /**
   * Ein Messwert (jede Abfrage). Gibt die Live-Werte für Telemetrie und Status zurück.
   * secondBatteryStale: die zweite GX-Anlage steckt im Ladestand (planningSocPct),
   * ihre Werte sind aber nicht aktuell (server.js, multi-gx/planning.js).
   * capacityMissing: keine Akkukapazität eingestellt (grid-share-poll.js) —
   * capacityWh ist dann null: keine Kappung am Ladestand, keine Abbuchung
   * (Sperre im Zweifel an); Log und Leitstand melden es (Gesamtprüfung
   * Release 1.0.9, Befund 3).
   * monoMs (A26): monotone Zeit des Schritts. Fehlt sie, misst ein übergebenes nowMs (eingespielte Uhr, Tests) auch die
   * Abstände wie bisher; ohne beides die monotone Uhr des Zählers.
   * @param {{nowMs?:number, monoMs?:number, victron?:object, socPct?:number|null, capacityWh?:number|null, capacityMissing?:boolean, secondBatteryStale?:boolean}} p
   */
  function tick({ nowMs, monoMs, victron = {}, socPct = null, capacityWh = null, floorPct = 0, capacityMissing = false, secondBatteryStale = false, secondInverterMissing = false } = {}) {
    if (!Number.isFinite(Number(monoMs))) monoMs = nowMs != null ? Number(nowMs) : monoClock();
    if (nowMs == null) nowMs = Date.now();
    ensureLoaded();
    if (readOnly) return summaryLive();
    const cfg = cfgNow();
    trackCapacity(capacityMissing === true);
    const tz = cfg?.schedule?.timezone || 'Europe/Berlin';
    const today = localDate(nowMs, tz);
    if (st.day?.date !== today) {
      if (st.day?.date) closeDay(nowMs, cfg);
      st.day = emptyDay(today);
      dirty = true;
    }
    const dtMs = lastTickMono == null ? 0 : Math.min(GRID_SHARE_MAX_STEP_MS, Math.max(0, monoMs - lastTickMono));
    lastTickMono = monoMs;
    const v = victron || {};
    // Zufluss: jede tatsächliche Netzladung, höchstens der echte Netzbezug —
    // ohne Rücksicht auf Netzlade- oder MiSpeL-Freigabe (Christin 03.11.2026,
    // Gegenprüfung Release 1.0.9, P2; damit ist auch die offene Frage
    // „manuelle positive Sollwerte ohne MiSpeL“ beantwortet: zählen).
    // Regelrauschen filtert filterGridInflow (Mindestleistung und -dauer) —
    // das war der Grund für die frühere Freigabe-Bedingung (Gegenprüfung f4bcc3ba).
    const filtered = filterGridInflow(inflowFilter, {
      nowMs: monoMs, dtMs,
      inflowW: Math.min(pos(v.gridToBatteryW) + pos(v.secondGridToBatteryW), pos(v.gridImportW)),
    });
    inflowFilter = filtered.filter;
    if (filtered.droppedWh > 0) {
      st.day.filteredInWh = (st.day.filteredInWh || 0) + filtered.droppedWh;
      dirty = true;
    }
    // Unsichere Akkuwerte: nichts abbuchen — Entladung beider Akkus gilt als 0
    // (die Aufteilung auf Akku 2 rechnet polling.js aus denselben Werten). Ist
    // der Ladestand unsicher, wird er nicht benutzt (keine Kappung); bei nur
    // unsicherer Akkuleistung kappt der frische Ladestand das Zubuchen.
    const reasons = gridShareBatteryUncertain(v, { nowMs, maxAgeMs: cfg?.victron?.telemetryMaxAgeMs, clock: monoClock });
    if (secondBatteryStale) reasons.push('second_battery_stale');
    if (secondInverterMissing) reasons.push('second_inverter_missing');
    const uncertain = reasons.length > 0;
    const flows = {
      gridToBatteryW: 0,
      batteryToHomeW: uncertain ? 0 : pos(v.batteryDirectUseW) + pos(v.secondBatteryDirectUseW),
      batteryToGridW: uncertain ? 0 : pos(v.batteryToGridW) + pos(v.secondBatteryToGridW),
      // Jede Akkuladung (PV und Netz, beide Akkus, ohne Umladen zwischen ihnen — polling.js) nur für den
      // mitgeführten Inhalt; G wächst allein über die gefilterte Netzladung.
      batteryChargeW: uncertain ? 0 : pos(v.solarToBatteryW) + pos(v.secondSolarToBatteryW) + pos(v.gridToBatteryW) + pos(v.secondGridToBatteryW),
    };
    trackUncertainty(nowMs, monoMs, reasons);
    if (uncertain) {
      st.day.uncertainMs = (st.day.uncertainMs || 0) + dtMs;
      if (dtMs > 0) dirty = true;
    }
    // Kappung am Inhalt nur mit sicherem Ladestand: ist er unsicher, geht null hinein (keine Kappung, kein Abbuchen).
    const socUncertain = reasons.some((x) => SOC_UNCERTAIN_REASONS.has(x));
    const gridBefore = st.gridWh;
    const r = stepGridShare(st.gridWh, { dtMs, ...flows, extraInWh: filtered.inWh, socPct: socUncertain ? null : socPct, capacityWh, floorPct, contentCarry });
    // Mit unsicheren Akkuwerten (Flüsse als 0 gezählt) lässt sich der Inhalt nicht fortschreiben: dann wieder messen.
    contentCarry = !uncertain && r.storedWh != null && r.contentWh != null ? { storedWh: r.storedWh, contentWh: r.contentWh, movedSinceChangeWh: r.movedSinceChangeWh } : null;
    if (uncertain) st.day.uncertainInWh = (st.day.uncertainInWh || 0) + r.inWh;
    st.gridWh = r.gridWh;
    if (r.storedWh != null) { st.storedWh = r.storedWh; st.share = r.share; }
    else if (st.storedWh > 0) st.share = Math.min(1, st.gridWh / st.storedWh);
    // M10: Netzanteil am/unter dem Entlade-Boden (Inhalt 0) gelöscht → Kachel-Hinweis „Netzanteil verbraucht“
    // (floorResetAt), bei jedem Rest > 0 (Codex e7a3d914 P3). Eine laufende Netzladung bei noch nicht gestiegener
    // Lesung (Stand vorher 0) setzt ihn nicht je Takt neu.
    if (r.storedWh != null && r.storedWh <= 0 && gridBefore > 0 && r.gridWh <= 0) {
      st.floorResetAt = new Date(nowMs).toISOString();
      dirty = true;
    }
    // M21: spürbare Kappungen (ab GRID_SHARE_RELEASE_WH) als Nachweis ins Log; am Boden wie bisher als Boden-Reset.
    if (r.capLossWh >= GRID_SHARE_RELEASE_WH) {
      const data = {
        lostKwh: r3(r.capLossWh / 1000),
        fromKwh: r3(gridBefore / 1000),
        toKwh: r3(r.gridWh / 1000),
        storedKwh: r3(r.storedWh / 1000),
        socPct: finiteOrNull(socPct),
        floorPct: finiteOrNull(floorPct),
      };
      if (r.storedWh <= 0) {
        log('grid_share_floor_reset', { ...data, note: 'Akku am Entlade-Boden — Netzanteil verbraucht/verloren, Sperre fällt' });
      } else {
        log('grid_share_capped', { ...data, note: 'Netzstrom auf den Akku-Inhalt über dem Boden gekappt (Ladestand), Rest als Verlust' });
      }
      dirty = true;
    }
    for (const k of ['inWh', 'toHomeWh', 'toGridWh', 'lossWh']) {
      st.day[k] += r[k];
      st.totals[k] += r[k];
    }
    st.day.maxGridWh = Math.max(st.day.maxGridWh || 0, st.gridWh);
    if (st.locked) st.day.lockedMs += dtMs;
    if (r.inWh || r.toHomeWh || r.toGridWh || r.lossWh) dirty = true;
    st.updatedAt = new Date(nowMs).toISOString();

    // Live-Leistung aus Netzstrom (für Telemetrie und Leitstand): nach derselben Regel wie die Abbuchung — die in
    // diesem Schritt abgebuchte Energie als mittlere Leistung (Hausentladung ganz, solange Netzstrom drin ist;
    // Einspeisung erst, wenn kein PV-Teil mehr im Akku ist). Ohne Schrittlänge (erster Messwert) 0.
    const stepH = dtMs / 3_600_000;
    live = stepH > 0
      ? { toHomeW: Math.round(r.toHomeWh / stepH), toGridW: Math.round(r.toGridWh / stepH) }
      : { toHomeW: 0, toGridW: 0 };

    const locked = lockFor(cfg);
    if (locked !== st.locked) {
      st.locked = locked;
      st.lockChangedAt = st.updatedAt;
      const entry = {
        ts: st.updatedAt,
        event: locked ? 'lock_on' : 'lock_off',
        gridKwh: r3(st.gridWh / 1000),
        sharePct: st.share == null ? null : Math.round(st.share * 1000) / 10,
        thresholdKwh: r3(thresholdWh / 1000),
      };
      appendProtocol(entry);
      log('grid_share_lock', { locked, gridKwh: entry.gridKwh, sharePct: entry.sharePct });
      persist(nowMs, monoMs);
      try { onLockChange?.(locked, summary(nowMs)); } catch (e) { log('grid_share_lock_hook_error', { error: e?.message || String(e) }, 'warn'); }
    } else if (dirty && (lastPersistMono == null || monoMs - lastPersistMono >= PERSIST_INTERVAL_MS)) {
      persist(nowMs, monoMs);
    }
    return summaryLive();
  }

  /** Fehlende Akkukapazität: Zustand für Leitstand/Status, Log einmal je Episode. */
  function trackCapacity(missing) {
    if (missing) {
      // Ohne Kapazität ist der Akku-Inhalt unbekannt — kein alter Anteil aus
      // einer früheren Kapazität anzeigen.
      if (st.capacityMissing !== true || st.storedWh != null || st.share != null) {
        st.capacityMissing = true;
        st.storedWh = null;
        st.share = null;
        dirty = true;
      }
      if (!capacityMissingLogged) {
        capacityMissingLogged = true;
        log('grid_share_capacity_missing', {
          gridKwh: r3(st.gridWh / 1000),
          note: 'Akkukapazität fehlt (Meine Anlage → Akku-Grenzen bzw. Ausbaustufen): Netzstrom im Akku wird nur zugebucht, '
            + 'nicht am Ladestand gekappt und beim Entladen nicht abgebucht — die Sperre bleibt, bis die Kapazität eingetragen ist',
        }, 'warn');
      }
      return;
    }
    if (st.capacityMissing === true) { st.capacityMissing = false; dirty = true; }
    if (capacityMissingLogged) {
      capacityMissingLogged = false;
      log('grid_share_capacity_known', { gridKwh: r3(st.gridWh / 1000) });
    }
  }

  /** Log einmal je Episode: Beginn sofort, Ende nach GRID_SHARE_UNCERTAIN_CLEAR_MS sicherer Werte. */
  function trackUncertainty(nowMs, monoMs, reasons) {
    if (reasons.length) {
      certainSinceMono = null;
      if (!uncertainEpisode) {
        uncertainEpisode = { sinceMs: nowMs, sinceMono: monoMs, reasons: new Set(reasons) };
        log('grid_share_uncertain', { reasons: [...reasons], gridKwh: r3(st.gridWh / 1000), note: 'Akkuwerte unsicher — keine Abbuchung' }, 'warn');
      } else {
        for (const x of reasons) uncertainEpisode.reasons.add(x);
      }
      // Feld Nebeling 19.11.: 575 min ohne Abbuchung, die Sperre fiel nie — und niemand sah, warum. Im Zustand
      // ablegen (nicht nur im Speicher), damit auch der Web-Prozess neben dem Runtime-Worker es anzeigt.
      // Beginn UND Gründe vergleichen: nach einem Neustart kann die neue Episode andere Gründe in gleicher Anzahl
      // haben (Codex cbd4195e P2).
      const shown = st.uncertain;
      const want = { since: new Date(uncertainEpisode.sinceMs).toISOString(), reasons: [...uncertainEpisode.reasons] };
      if (!shown || shown.since !== want.since || (shown.reasons || []).join('|') !== want.reasons.join('|')) {
        st.uncertain = want;
        dirty = true;
      }
      return;
    }
    if (!uncertainEpisode) {
      // Nach einem Neustart steht die alte Episode noch im Zustand, im Speicher aber keine mehr: weg damit.
      if (st.uncertain) { st.uncertain = null; dirty = true; }
      return;
    }
    if (certainSinceMono == null) certainSinceMono = monoMs;
    if (monoMs - certainSinceMono >= GRID_SHARE_UNCERTAIN_CLEAR_MS) {
      log('grid_share_uncertain_end', {
        reasons: [...uncertainEpisode.reasons],
        minutes: Math.round((certainSinceMono - uncertainEpisode.sinceMono) / 60_000),
        gridKwh: r3(st.gridWh / 1000),
      });
      uncertainEpisode = null;
      certainSinceMono = null;
      if (st.uncertain) { st.uncertain = null; dirty = true; }
    }
  }

  function summaryLive() {
    return {
      gridWh: st.gridWh,
      sharePct: st.share == null ? null : Math.round(st.share * 1000) / 10,
      toHomeW: live.toHomeW,
      toGridW: live.toGridW,
      locked: st.locked,
    };
  }

  function isLocked() {
    ensureLoaded();
    // Die Einstellung kann sich ändern, ohne dass ein Messwert kommt.
    return lockFor(cfgNow());
  }

  function summary(nowMs = Date.now()) {
    ensureLoaded();
    const cfg = cfgNow();
    const kwh = (wh) => r3((Number(wh) || 0) / 1000);
    return {
      gridWh: st.gridWh,
      gridKwh: kwh(st.gridWh),
      sharePct: st.share == null ? null : Math.round(st.share * 1000) / 10,
      storedKwh: st.storedWh == null ? null : kwh(st.storedWh),
      locked: lockFor(cfg),
      applies: gridShareLockApplies(cfg),
      gridChargeEnabled: isGridChargeLicensed(cfg),
      thresholdKwh: kwh(thresholdWh),
      releaseKwh: kwh(Math.min(GRID_SHARE_RELEASE_WH, thresholdWh)),
      toHomeW: live.toHomeW,
      toGridW: live.toGridW,
      // Akkukapazität fehlt: keine Abbuchung, keine Kappung (Befund 3).
      capacityMissing: st.capacityMissing === true,
      floorResetAt: st.floorResetAt ?? null, // M10: letzter Boden-Reset (Kachel-Hinweis „Netzanteil verbraucht")
      // Akkuwerte gerade unsicher (veraltet, Lesefehler, eingefroren): es wird nichts abgebucht, die Sperre kann so
      // nicht fallen (Feld Nebeling 19.11.). { since, reasons } oder null.
      uncertain: st.uncertain ?? null,

      countVersion: GRID_SHARE_COUNT_VERSION,
      countVersionSince: st.countVersionSince ?? null,
      today: {
        date: st.day?.date ?? null,
        countVersion: st.day?.countVersion ?? 1,
        gridToBatteryKwh: kwh(st.day?.inWh),
        batteryToHomeFromGridKwh: kwh(st.day?.toHomeWh), batteryToGridFromGridKwh: kwh(st.day?.toGridWh),
        lossFromGridKwh: kwh(st.day?.lossWh), lockedMinutes: Math.round((st.day?.lockedMs || 0) / 60_000),
        uncertainMinutes: Math.round((st.day?.uncertainMs || 0) / 60_000),
        uncertainGridToBatteryKwh: kwh(st.day?.uncertainInWh),
        filteredGridToBatteryKwh: kwh(st.day?.filteredInWh),
      },
      totals: {
        gridToBatteryKwh: kwh(st.totals.inWh), batteryToHomeFromGridKwh: kwh(st.totals.toHomeWh),
        batteryToGridFromGridKwh: kwh(st.totals.toGridWh), lossFromGridKwh: kwh(st.totals.lossWh),
      },
      since: st.since,
      updatedAt: st.updatedAt,
      lockChangedAt: st.lockChangedAt,
    };
  }

  const CSV_COLUMNS = [
    ['ts', 'Zeit'], ['event', 'Ereignis'], ['date', 'Datum'],
    ['gridToBatteryKwh', 'Netz→Akku kWh'], ['batteryToHomeFromGridKwh', 'Akku→Haus aus Netzstrom kWh'],
    ['batteryToGridFromGridKwh', 'Akku→Netz aus Netzstrom kWh'], ['lossFromGridKwh', 'Verlust Netzstrom kWh'],
    ['maxGridKwh', 'Netzstrom max kWh'], ['endGridKwh', 'Netzstrom Tagesende kWh'], ['endSharePct', 'Anteil Tagesende %'],
    ['lockedMinutes', 'Sperre min'], ['uncertainMinutes', 'Akkuwerte unsicher min (nicht abgebucht)'], ['uncertainGridToBatteryKwh', 'davon Netz→Akku bei unsicheren Werten kWh'], ['filteredGridToBatteryKwh', 'Netz→Akku verworfen (Regelrauschen, kurze Regelvorgänge) kWh'], ['gridKwh', 'Netzstrom kWh'], ['sharePct', 'Anteil %'], ['thresholdKwh', 'Schwelle kWh'],
    ['lockApplies', 'Sperre gilt'], ['reason', 'Grund'], ['actor', 'Ausgelöst von'],
  ];
  function protocolCsv() {
    const cell = (v) => {
      if (v == null) return '';
      if (typeof v === 'number') return String(v).replace('.', ',');
      if (typeof v === 'boolean') return v ? 'ja' : 'nein';
      if (typeof v === 'object') return cell(v.actor || v.ip || v.source || JSON.stringify(v));
      // Freitext (Grund) nie als Formel deuten lassen; \r bricht Zeilen wie \n
      // (Gegenprüfung f4bcc3ba, P3).
      let s = String(v);
      if (/^[=+\-@\t\r]/.test(s)) s = `'${s}`;
      return /[;"\r\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
    };
    // Alle Zeilen: das CSV ist der Nachweis für die Direktvermarktung
    // (Gesamtprüfung Release 1.0.9 — vorher nur die letzten 5000).
    const rows = readProtocol(Infinity).map((e) => CSV_COLUMNS.map(([k]) => cell(e[k])).join(';'));
    return [CSV_COLUMNS.map(([, label]) => label).join(';'), ...rows].join('\n') + '\n';
  }

  /**
   * Zähler auf 0 (nur ausdrücklich, z. B. nach einem Zählerfehler). Schreibt eine
   * Protokollzeile mit dem alten Stand; nur der zählende Prozess darf das.
   */
  function reset({ reason = '', actor = null, nowMs = Date.now() } = {}) {
    ensureLoaded();
    if (readOnly) return { ok: false, error: 'read_only_process' };
    const before = st.gridWh;
    const entry = { ts: new Date(nowMs).toISOString(), event: 'reset', gridKwh: r3(before / 1000), reason: String(reason || '').slice(0, 200), actor };
    st.gridWh = 0;
    st.share = st.storedWh ? 0 : st.share;
    // Vorgemerkte Netzladung stammt von vor dem Reset: nie mehr buchen
    // (Gegenprüfung 52a6c756, P3). Das Fenster bleibt — läuft die Ladung
    // weiter, zählt sie ab jetzt ohne neue Anlaufzeit.
    for (const x of inflowFilter?.samples || []) x.booked = true;
    appendProtocol(entry);
    log('grid_share_reset', { gridKwh: entry.gridKwh, reason: entry.reason, actor });
    const wasLocked = st.locked;
    st.locked = lockFor(cfgNow());
    st.updatedAt = entry.ts;
    persist(nowMs);
    if (wasLocked !== st.locked) {
      appendProtocol({ ts: entry.ts, event: st.locked ? 'lock_on' : 'lock_off', gridKwh: 0, sharePct: 0, thresholdKwh: r3(thresholdWh / 1000) });
      try { onLockChange?.(st.locked, summary(nowMs)); } catch { /* best effort */ }
    }
    return { ok: true, previousKwh: entry.gridKwh };
  }

  /** Nur lesend: Stand sofort neu aus der Datei (nach einem Reset im Runtime-Prozess). */
  function reload() {
    if (!readOnly) return;
    st = load();
    lastReadMono = monoClock();
  }

  // Netz → Akku → Haus im Datumsbereich [from, to) (Historie, Christin 05.12.2026): über das GANZE
  // Protokoll (nicht nur die jüngsten Zeilen, Codex 7b7de795 P2) plus der laufende Tag. firstDate = erster
  // aufgezeichneter Tag überhaupt (Hinweis „seit …“). Keine Tage im Bereich: days 0.
  function homeFromGridInRange(from, to) {
    const ok = (d) => typeof d === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(d);
    if (!ok(from) || !ok(to) || from >= to) return null;
    ensureLoaded();
    let wh = 0;
    let days = 0;
    let firstDate = null;
    const closed = new Set();
    // Abgeschlossene Protokolltage im Zeitraum (Christin 06.12.: Tabelle und Verlauf folgen der gewählten
    // Ansicht statt immer der letzten 31 Tage).
    const dayRows = [];
    for (const e of readProtocol(Infinity)) {
      if (e?.event !== 'day' || !ok(e.date)) continue;
      closed.add(e.date);
      if (firstDate == null || e.date < firstDate) firstDate = e.date;
      const v = Number(e.batteryToHomeFromGridKwh);
      if (e.date >= from && e.date < to && Number.isFinite(v)) { wh += v * 1000; days += 1; }
      // Ohne Obergrenze (Codex 1fd65d41 P2: ab 800 fehlten in „Alle“ die jüngsten Tage). Eine Tageszeile je Tag,
      // ~200 Byte: zehn Jahre sind ~0,7 MB Antwort, nur für die Ansicht „Alle“.
      if (e.date >= from && e.date < to) dayRows.push(e);
    }
    const d = st?.day;
    if (ok(d?.date) && !closed.has(d.date)) {
      if (firstDate == null || d.date < firstDate) firstDate = d.date;
      if (d.date >= from && d.date < to) { wh += Number(d.toHomeWh) || 0; days += 1; }
    }
    dayRows.sort((a, b) => (a.date < b.date ? -1 : a.date > b.date ? 1 : 0));
    return { batteryToHomeFromGridKwh: r3(wh / 1000), days, firstDate, dayRows };
  }

  ensureLoaded();
  return {
    tick,
    reset,
    reload,
    isLocked,
    summary,
    homeFromGridInRange,
    persist: () => persist(Date.now()),
    protocol: (limit) => readProtocol(limit === Infinity ? PROTOCOL_MAX_LINES : limit),
    protocolCsv,
  };
}
