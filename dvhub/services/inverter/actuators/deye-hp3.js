// services/inverter/actuators/deye-hp3.js — Akku-Steuerung Deye SUN-…SG01HP3 (Hochvolt, 3-phasig) über den
// Remote mode des offiziellen Deye-Protokolls (Beta, am Gerät ungeprüft).
//
// Quelle (einzige Registerquelle): Deye „MODBUS RTU 三相储能通信规约“ V105 (2025-01-13, LP3 + HP3), Spiegel
// https://download.axilogi.com/DEYE/Other/MODBUS_RTU.pdf — zitiert als [V105 S. n]:
//   0        Gerätetyp: 0x0600/0x0601 = HV 3-phasig (S. 3, Anhang 6.2)
//   20/21    Rated power low/high word, 0,1 W (S. 4)
//   1100     Remote mode: 0 aus, 1/2/3 Remote mode 1/2/3 (S. 40)
//   1101     Remote mode watch dog time [10, 18000] s, 0xFFFF = aus (Standard); läuft er ab, verlässt der WR den
//            Remote mode (S. 40)
//   1104     Inverter output power control mode: 0 AC-Seite, 1 Akku-Seite, 2 Netz-Seite (S. 40)
//   1105     Battery side control: „Only control battery output power, PV power is depend the solar (free-running).
//            So INV output = batt + pv“; 2 = power (S. 40)
//   1109     Batt constant-power mode, S16 [−1200, +1200], 0,1 % (S. 40)
//   Schreiben nur FC 16 (V105 Abschn. 3: „currently only 03H and 10H opened“).
//
// Was V105 NICHT sagt und hier als Lesart gilt (Feldtest!):
//   • Vorzeichen 1109: „battery output power“ und „INV output = batt + pv“ ⇒ + = Akku gibt ab (Entladen), − = Laden.
//     Umkehrbar ohne Code: controlWrite.gridSetpointW.batteryActuator.batteryPowerSign = −1.
//   • Bezug der 0,1 %: Nennleistung aus 20/21.
//   • Auffrischen des Watchdogs: DVhub schreibt 1101 regelmäßig neu (keepaliveEveryMs).
//   • Flüchtig oder EEPROM: nicht genannt. Die Mindestfrist 10 s des Watchdogs setzt häufiges Schreiben voraus; DVhub
//     schreibt trotzdem sparsam: 1109 nur bei Änderung ≥ stepW und höchstens alle powerMinIntervalMs (Stopp und
//     Richtungswechsel sofort), 1101 alle 20 s, 1100/1104/1105 nur beim Eintritt bzw. 1100 bei der Freigabe.
//
// Netz-Sollwert: DVhub regelt wie beim Sungrow-EMS selbst auf den Netzpunkt (Regler decideEmsCommand, Messwerte des
// Profils: Netz 622–624, Akku 590, PV 672–675, Last 653) und gibt die Akku-Leistung über 1109 vor (Akku-Seite, PV läuft
// frei). Die Netz-Seite (1104 = 2, 1111) nutzt DVhub nicht: V105 beschreibt die Bedeutung von 1111 dort nicht.
// Nicht geschrieben: Work mode 142, TOU 146–177, Ströme 108/109, Netzladen 128/130, Min-SoC/Low-Batt 115–120,
// Max Solar 1115 (H-8; alles dauerhafte Kundeneinstellungen). Min-SoC und Entladegrenze wirken nur im DVhub-Regler.

import { registerBatteryActuator } from '../battery-actuators.js';
import { createBatteryActuator } from './battery-core.js';
import { s16 } from '../../../server-utils.js';

export const DEYE_REG = Object.freeze({
  TYPE: 0, RATED_LO: 20, RATED_HI: 21,
  REMOTE: 1100, WATCHDOG: 1101, OUTPUT_MODE: 1104, BATT_MODE: 1105, BATT_POWER: 1109,
});
// Manche Deye-Firmware liefert Register 0 mit vertauschten Bytes (0x0006/0x0106 statt 0x0600/0x0601), die übrigen
// Register aber normal — so führt es auch der Plexlog-Treiber (DeviceType …_LE, Plexlog-Dump 14.11.2026). Beide gelten.
export const DEYE_HP3_TYPES = Object.freeze([0x0600, 0x0601, 0x0006, 0x0106]);
// Plausible Nennleistung (Register 20/21): Deye-3-phasig 5–50 kW; außerhalb schreibt DVhub nichts (falsche Lesart).
export const DEYE_RATED_W_RANGE = Object.freeze([1000, 60000]);
const REMOTE_ON = 1;
const OUTPUT_BATTERY_SIDE = 1;
const BATT_MODE_POWER = 2;

/** Akku-Leistung (W, + = Laden) → Register 1109 (0,1 % der Nennleistung, + = Entladen × sign). */
export function deyeBatteryPowerWord(batteryW, ratedW, sign = 1) {
  if (!(Number(ratedW) > 0)) throw new Error('deye_rated_power_unknown');
  const pct10 = Math.round((-Number(batteryW) / Number(ratedW)) * 1000) * (Number(sign) < 0 ? -1 : 1);
  return Math.max(-1000, Math.min(1000, pct10)); // nie über 100 % (V105 erlaubt bis 120 %)
}

/** Treiber für den Kern. @param {{ acceptTypes?: number[], label?: string }} [o] */
export function createDeyeRemoteDriver({ acceptTypes = DEYE_HP3_TYPES, label = 'Deye HP3' } = {}) {
  const sign = (opts) => (Number(opts?.batteryPowerSign) < 0 ? -1 : 1);
  const wd = (opts) => Math.max(10, Math.min(18000, Math.round(Number(opts?.watchdogS) || 60)));
  const fc16 = (io, point, address, words, extra = {}) => io.write(point, { fc: 16, address, words, ...extra });

  async function readInfo(io) {
    const [type] = await io.read(3, DEYE_REG.TYPE, 1);
    if (!acceptTypes.includes(type)) {
      const e = new Error(`${label}: Gerätetyp 0x${type.toString(16).padStart(4, '0')} (Register 0) ist kein ${label} — DVhub schreibt nichts.`);
      e.code = 'device_not_supported';
      throw e;
    }
    const [lo, hi] = await io.read(3, DEYE_REG.RATED_LO, 2);
    const ratedW = Math.round((lo + hi * 65536) / 10);
    const plausible = ratedW >= DEYE_RATED_W_RANGE[0] && ratedW <= DEYE_RATED_W_RANGE[1];
    return { type, ratedW: plausible ? ratedW : null, ratedRawW: ratedW };
  }

  // Nur zurück, was noch genau DVhubs Stand trägt (Watchdog-Wert, Akku-Seite/Leistungsmodus, Leistung); ein Wert, den
  // jemand inzwischen anders gesetzt hat, bleibt. 0xFFFF liefert Deye für „nie gesetzt“ — das schreibt DVhub nicht
  // zurück (kein Kundenwert).
  async function restoreSaved(io, saved) {
    if (!saved) return;
    const [w] = await io.read(3, DEYE_REG.WATCHDOG, 1);
    const r = await io.read(3, DEYE_REG.OUTPUT_MODE, 6);
    const n = (v) => Number(v) & 0xffff;
    const real = (v) => v != null && n(v) !== 0xffff;
    const opts = { restore: { kind: 'restore', action: 'autoRestore' } };
    if (real(saved.watchdog) && w === n(saved.dvhubWatchdog) && w !== n(saved.watchdog)) {
      await fc16(io, 'deyeWatchdog', DEYE_REG.WATCHDOG, [n(saved.watchdog)], opts.restore);
    }
    if (real(saved.outputMode) && real(saved.battMode) && r[0] === OUTPUT_BATTERY_SIDE && r[1] === BATT_MODE_POWER
      && (r[0] !== n(saved.outputMode) || r[1] !== n(saved.battMode))) {
      await fc16(io, 'deyeControlMode', DEYE_REG.OUTPUT_MODE, [n(saved.outputMode), n(saved.battMode)], opts.restore);
    }
    // 1109 wirkt nur im Remote mode; den hat DVhub geführt. Läuft inzwischen eine andere Fernsteuerung (1100 ≠ 0),
    // bleibt 1109 deren Wert.
    const [remote] = await io.read(3, DEYE_REG.REMOTE, 1);
    if (real(saved.power) && remote === 0 && r[5] !== n(saved.power)) {
      await fc16(io, 'deyeBatteryPower', DEYE_REG.BATT_POWER, [n(saved.power)], opts.restore);
    }
  }

  return {
    label,
    defaults: { watchdogS: 60, keepaliveMs: 20000, batteryPowerSign: 1 },
    keepaliveEveryMs: (opts) => Math.max(5000, Math.min(Number(opts.keepaliveMs) || 20000, wd(opts) * 1000 / 3)),
    readInfo,
    async probe(io, { opts } = {}) {
      let regs;
      try { regs = await io.read(3, DEYE_REG.REMOTE, 2); } catch (e) {
        if (/exception [12]\b/.test(String(e?.message))) {
          return { ok: false, error: 'remote_mode_unsupported', text: `${label}: Register 1100/1101 fehlen — Firmware ohne Remote mode (V105).` };
        }
        return { ok: false, readError: true, error: `read_1100: ${e?.message || e}` };
      }
      const mode = regs[0];
      if (mode >= 1 && mode <= 3) {
        return { ok: false, error: 'foreign_control', text: `${label}: Remote mode ist schon aktiv (1100 = ${mode}) — eine andere Steuerung führt den Wechselrichter.` };
      }
      const info = await readInfo(io);
      if (!info.ratedW) return { ok: false, error: 'rated_power_unknown', text: `${label}: Nennleistung (Register 20/21) fehlt oder ist unplausibel (${info.ratedRawW} W).` };
      // Kundenwerte der Fernsteuer-Register sichern (H-8): V105 sagt nicht, ob 1101/1104/1105/1109 dauerhaft sind —
      // DVhub stellt sie bei der Freigabe zurück (Prüfung akku-sammel P3).
      const [w] = await io.read(3, DEYE_REG.WATCHDOG, 1);
      const r = await io.read(3, DEYE_REG.OUTPUT_MODE, 6); // 1104…1109
      return { ok: true, info, saved: { watchdog: w, outputMode: r[0], battMode: r[1], power: r[5], dvhubWatchdog: wd(opts) } };
    },
    async enter(io, cmd, { info, opts }) {
      // Reihenfolge: Watchdog, Betriebsart (Akku-Seite, Leistung), Leistung, dann Remote mode an.
      await fc16(io, 'deyeWatchdog', DEYE_REG.WATCHDOG, [wd(opts)]);
      await fc16(io, 'deyeControlMode', DEYE_REG.OUTPUT_MODE, [OUTPUT_BATTERY_SIDE, BATT_MODE_POWER]);
      await fc16(io, 'deyeBatteryPower', DEYE_REG.BATT_POWER, [deyeBatteryPowerWord(cmd.batteryW, info.ratedW, sign(opts)) & 0xffff]);
      await fc16(io, 'deyeRemoteMode', DEYE_REG.REMOTE, [REMOTE_ON]);
    },
    async update(io, cmd, prev, { info, opts }) {
      await fc16(io, 'deyeBatteryPower', DEYE_REG.BATT_POWER, [deyeBatteryPowerWord(cmd.batteryW, info.ratedW, sign(opts)) & 0xffff]);
      return { written: true };
    },
    async keepalive(io, { opts }) {
      await fc16(io, 'deyeWatchdog', DEYE_REG.WATCHDOG, [wd(opts)], { kind: 'heartbeat', action: 'keepalive' });
    },
    async exit(io, { halt, saved } = {}) {
      // Zurück in den Eigenverbrauch: zuerst Remote mode aus (im Not-Halt nur das), dann die gesicherten Werte.
      await fc16(io, 'deyeRemoteMode', DEYE_REG.REMOTE, [0], { kind: 'neutralize', action: 'haltNeutralize' });
      if (!saved) return {};
      if (halt) return { pendingRestore: { cleanup: true, saved, cmd: null } };
      await restoreSaved(io, saved);
      return {};
    },
    // Watchdog abgelaufen oder Freigabe nach dem Not-Halt: nur zurück, was noch DVhubs Werte trägt.
    async cleanup(io, saved) { await restoreSaved(io, saved); },
    async verify(io, cmd, { info, opts }) {
      const [mode] = await io.read(3, DEYE_REG.REMOTE, 1);
      if (mode === 0 || mode === 0xffff) return { state: 'idle', text: `${label}: Remote mode aus (1100 = ${mode}) — Watchdog abgelaufen oder Neustart.` };
      if (mode !== REMOTE_ON) return { state: 'foreign', text: `${label}: Remote mode ${mode} statt ${REMOTE_ON}.` };
      const r = await io.read(3, DEYE_REG.OUTPUT_MODE, 6); // 1104…1109
      if (r[0] !== OUTPUT_BATTERY_SIDE || r[1] !== BATT_MODE_POWER) return { state: 'foreign', text: `${label}: Betriebsart 1104/1105 = ${r[0]}/${r[1]}.` };
      const want = cmd ? deyeBatteryPowerWord(cmd.batteryW, info?.ratedW, sign(opts)) : null;
      if (want != null && s16(r[5]) !== want) return { state: 'mismatch', got: s16(r[5]), text: `${label}: 1109 = ${s16(r[5])} statt ${want}.` };
      return { state: 'ours' };
    },
  };
}

export const DEYE_HP3_DRIVER = createDeyeRemoteDriver();

export function createDeyeHp3Actuator(deps) {
  return createBatteryActuator({ name: 'deye-hp3', deps, driver: DEYE_HP3_DRIVER });
}

registerBatteryActuator('deye-hp3', createDeyeHp3Actuator);
