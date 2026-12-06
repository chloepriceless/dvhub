// services/inverter/actuators/solax-g4.js — Akku-Steuerung SolaX X1/X3-Hybrid G4 über die VPP-Fernsteuerung
// (Modbus Power Control, alte Schnittstelle ab 0x7C) des offiziellen SolaX-Protokolls (Beta, am Gerät ungeprüft).
//
// Quellen:
//   [P1] SolaX „Energy Storage Inverter MODBUS Communication protocols“ V001.02 (2026-02-10, SolaX Power Network
//        Technology), Spiegel https://community.symcon.de/uploads/short-url/ecxNpsZsby8yDD7kHPxv4Gz6ENS.pdf
//        — Geräteliste S. ii (X1-Hybrid G4 = 0x0F, X3-Hybrid G4 = 0x0E, Gerätetyp FC03 0x0015), Abschn. 3.1
//        (FC 0x10 0x007C–0x008A „VPP mode control (old interface)“), Abschn. 3.5 (EEPROM nur für ★-Register; die
//        VPP-Register tragen keinen ★), Abschn. 3.5.8 (VPP-Block, Beispiel Freischaltung + Befehl, Rücklesen neu FC03
//        0x01A0 ff.), Abschn. 3.5.1 (Unlock-Passwort FC06 0x0000, Advance Password FC03 0x00E1).
//   [P2] SolaX „Hybrid-X1X3-G4-ModbusTCP/RTU“ V3.21 (06/2022, public version) — Rücklesen der alten Schnittstelle FC04
//        0x0100 ModbusPowerControl (Fallback, wenn 0x01A0 fehlt).
//
// Alter VPP-Block (FC 0x10, ein Stück, 15 Register) [P1 3.5.8]:
//   0x7C Mode (0 Disable, 4 Push Power − Positive/Negative), 0x7D ExecMode (1 = sofort), 0x7E/7F AcW, 0x80/81 AcVar,
//   0x82 ExecDuration s, 0x83 SocTarget, 0x84/85 AcWh, 0x86/87 Lade-/Entladeleistung, 0x88 WaitTimeout s,
//   0x89/8A BatWTarget S32 (LSB zuerst) „positive for discharge, negative for charge“.
//   „If no new command is received during WaitTimeout, the device will exit the current VPP mode“ ⇒ eingebauter
//   Watchdog: DVhub sendet den Block alle keepaliveMs neu; bleibt DVhub aus, fällt der WR in seinen Arbeitsmodus.
//
// Netz-Sollwert: DVhub regelt selbst auf den Netzpunkt (Regler wie Sungrow-EMS) mit dem Zähler am WR (0x46) und gibt
// die Akku-Leistung im Modus 4 vor. Nicht geschrieben: Arbeitsmodus 0x1F/Manual 0x20 (EEPROM ★), Export-Limit 0x42
// (nur Abregelung), Min-SoC, Ladeströme (H-8). Min-SoC und Entladegrenze wirken im DVhub-Regler.

import { registerBatteryActuator } from '../battery-actuators.js';
import { createBatteryActuator } from './battery-core.js';

export const SOLAX_REG = Object.freeze({
  UNLOCK: 0x0000, ADVANCE_PW: 0x00e1, TYPE: 0x0015,
  VPP_OLD: 0x007c, VPP_READBACK: 0x01a0, VPP_READBACK_V321: 0x0100,
});
export const SOLAX_G4_TYPES = Object.freeze([0x0e, 0x0f]);
const SOLAX_DEFAULT_PASSWORD = 2014;
const MODE_DISABLE = 0;
const MODE_PUSH_POWER = 4;
const EXEC_INTERRUPT = 1;


const lo = (v) => v & 0xffff;
const hi = (v) => (v >>> 16) & 0xffff;
const s32le = (l, h) => ((h << 16) | l) | 0;

/** BatWTarget aus DVhubs Akku-Leistung (+ = Laden): SolaX + = Entladen. */
export function solaxBatWTarget(batteryW) { return Math.round(-Number(batteryW)); }

/** Der 15-Register-Block ab 0x7C für Modus 4 (Push Power). */
export function solaxPushPowerBlock(batteryW, waitTimeoutS) {
  const bat = solaxBatWTarget(batteryW);
  const t = Math.max(4, Math.min(65535, Math.round(waitTimeoutS)));
  return [MODE_PUSH_POWER, EXEC_INTERRUPT, 0, 0, 0, 0, t, 0, 0, 0, 0, 0, t, lo(bat), hi(bat)];
}

/** Derselbe 15-Register-Block mit Modus 0 (Disable) und Leistung 0 — das Ende der Fernsteuerung. Die Doku beschreibt
 *  den VPP-Block nur als Ganzes (FC 0x10, 0x7C–0x8A, [P1 3.5.8]); auch Plexlog schaltet mit dem ganzen Block ab
 *  (SolaxBatteryStorageReflectionModbusDriver, EnablePowerControl = false). Ein Einzel-Write auf 0x7C allein ist nicht
 *  belegt — manche Firmware lehnt Teil-Writes eines Blocks ab (bei Growatt 1100–1102 so dokumentiert). */
export function solaxDisableBlock(waitTimeoutS = 30) {
  const t = Math.max(4, Math.min(65535, Math.round(waitTimeoutS)));
  return [MODE_DISABLE, EXEC_INTERRUPT, 0, 0, 0, 0, t, 0, 0, 0, 0, 0, t, 0, 0];
}

export function createSolaxG4Driver() {
  const wait = (opts) => Math.max(4, Math.min(600, Math.round(Number(opts?.waitTimeoutS) || 30)));
  let readback = null; // 'new' (FC03 0x01A0) oder 'v321' (FC04 0x0100), je Verbindung ermittelt

  async function readVpp(io) {
    if (readback !== 'v321') {
      try {
        const r = await io.read(3, SOLAX_REG.VPP_READBACK, 3);
        readback = 'new';
        return { mode: r[0], batW: r[0] === MODE_PUSH_POWER ? s32le(r[1], r[2]) : null };
      } catch (e) {
        if (!/exception [12]\b/.test(String(e?.message))) throw e;
        readback = 'v321';
      }
    }
    const [mode] = await io.read(4, SOLAX_REG.VPP_READBACK_V321, 1);
    return { mode, batW: null };
  }

  // Freischaltung wie im Beispiel [P1 3.5.8 Schritt 1]: Advance Password lesen und an 0x0000 schreiben. Der Wert geht
  // nie ins Protokoll: das Tor bekommt als Wert 0, nur der Draht trägt das Passwort.
  // Lässt die Firmware 0x00E1 nicht lesen (Modbus-Ausnahme), gilt das Werks-Passwort 2014 aus der SolaX-
  // Wissensdatenbank („the default is 2014“, kb.solaxpower.com, Unlock 0x0000 per FC 06) — so nutzen es auch die
  // Home-Assistant-Integrationen. Ein falsches Passwort sperrt nur wieder; der Befehl danach scheitert dann sichtbar.
  async function unlock(io) {
    let pw;
    try { [pw] = await io.read(3, SOLAX_REG.ADVANCE_PW, 1); } catch (e) {
      if (!/modbus exception/i.test(String(e?.message))) throw e;
      pw = SOLAX_DEFAULT_PASSWORD;
      io.log?.('battery_actuator_solax_default_password', { reason: 'advance_password_unreadable' }, 'info');
    }
    await io.write('solaxUnlock', { fc: 6, address: SOLAX_REG.UNLOCK, words: [pw], value: 0 });
  }

  async function sendBlock(io, cmd, opts, extra = {}) {
    await io.write('solaxVppBlock', { fc: 16, address: SOLAX_REG.VPP_OLD, words: solaxPushPowerBlock(cmd.batteryW, wait(opts)), value: solaxBatWTarget(cmd.batteryW), ...extra });
  }
  // Nach einem WR-Neustart ist die Freischaltung weg: ein abgelehnter Befehl (Modbus-Ausnahme) wird einmal nach neuer
  // Freischaltung wiederholt. Tor-Sperren und Verbindungsfehler nicht.
  async function sendBlockUnlocked(io, cmd, opts, extra) {
    try { await sendBlock(io, cmd, opts, extra); } catch (e) {
      if (!/modbus exception/i.test(String(e?.message))) throw e;
      await unlock(io);
      await sendBlock(io, cmd, opts, extra);
    }
  }

  return {
    label: 'SolaX G4',
    defaults: { waitTimeoutS: 30, keepaliveMs: 10000 },
    updateRefreshesWatchdog: true,
    keepaliveEveryMs: (opts) => Math.max(2000, Math.min(Number(opts.keepaliveMs) || 10000, wait(opts) * 1000 / 3)),
    async readInfo(io) {
      readback = null;
      const [type] = await io.read(3, SOLAX_REG.TYPE, 1);
      // V3.21 führt 0x0015 als reserviert (0); ab V001.00 ist es der Gerätetyp. Ein anderer Typ (G5, Ultra, IES …)
      // hat abweichende Register → nichts schreiben.
      if (type !== 0 && !SOLAX_G4_TYPES.includes(type)) {
        const e = new Error(`SolaX: Gerätetyp 0x${type.toString(16)} (FC03 0x0015) ist kein X1/X3-Hybrid G4 — DVhub schreibt nichts.`);
        e.code = 'device_not_supported';
        throw e;
      }
      return { type, ratedW: null };
    },
    async probe(io) {
      let v;
      try { v = await readVpp(io); } catch (e) { return { ok: false, readError: true, error: `read_vpp: ${e?.message || e}` }; }
      if (v.mode !== MODE_DISABLE) {
        return { ok: false, error: 'foreign_control', text: `SolaX: VPP-Fernsteuerung ist schon aktiv (Modus ${v.mode}) — eine andere Steuerung führt den Wechselrichter.` };
      }
      return { ok: true, info: { type: null, ratedW: null }, saved: null };
    },
    async enter(io, cmd, { opts }) {
      await unlock(io);
      await sendBlock(io, cmd, opts);
    },
    async update(io, cmd, prev, { opts }) {
      await sendBlockUnlocked(io, cmd, opts);
      return { written: true };
    },
    // Lebenszeichen = derselbe Befehl erneut (setzt WaitTimeout neu). Der Kern ruft es nur ohne Änderung auf.
    async keepalive(io, { opts }) {
      const cmd = io.lastCommand?.();
      if (!cmd) return;
      await sendBlockUnlocked(io, cmd, opts, { kind: 'keepalive', action: 'keepalive' });
    },
    async exit(io, ctx = {}) {
      // 0x7C ist ein Schreib-Block; zurückgelesen wird über 0x01A0 bzw. FC 04 0x0100 (readVpp), nicht über 0x7C.
      const off = () => io.write('solaxVppMode', { fc: 16, address: SOLAX_REG.VPP_OLD, words: solaxDisableBlock(wait(ctx.opts)), kind: 'neutralize', action: 'haltNeutralize', readback: false });
      // Nach einem WR-Neustart ist die Freischaltung weg — auch das Abschalten braucht sie dann (wie sendBlockUnlocked).
      try { await off(); } catch (e) {
        if (!/modbus exception/i.test(String(e?.message))) throw e;
        await unlock(io);
        await off();
      }
      const v = await readVpp(io);
      if (v.mode !== MODE_DISABLE) {
        const e = new Error(`SolaX: VPP-Modus nach dem Abschalten ${v.mode} statt 0.`);
        e.code = 'readback_mismatch';
        throw e;
      }
      return {};
    },
    async verify(io, cmd) {
      const v = await readVpp(io);
      if (v.mode === MODE_DISABLE) return { state: 'idle', text: 'SolaX: VPP-Modus aus — WaitTimeout abgelaufen oder Neustart.' };
      if (v.mode !== MODE_PUSH_POWER) return { state: 'foreign', text: `SolaX: VPP-Modus ${v.mode} statt ${MODE_PUSH_POWER}.` };
      if (v.batW != null && cmd && v.batW !== solaxBatWTarget(cmd.batteryW)) {
        return { state: 'mismatch', got: v.batW, text: `SolaX: BatWTarget ${v.batW} W statt ${solaxBatWTarget(cmd.batteryW)} W.` };
      }
      return { state: 'ours' };
    },
  };
}

export function createSolaxG4Actuator(deps) {
  return createBatteryActuator({ name: 'solax-g4', deps, driver: createSolaxG4Driver() });
}

registerBatteryActuator('solax-g4', createSolaxG4Actuator);
