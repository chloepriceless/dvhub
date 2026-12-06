// services/inverter/actuators/goodwe-et.js — Akku-Steuerung GoodWe ET/EH/BT/BH (Hybrid) über den EMS-Modus (Beta,
// am Gerät ungeprüft).
//
// Quelle (offiziell): GoodWe „Modbus Protocol Hybrid — For Energy Storage Inverters“, Ver. 1.2 vom 02.02.2024
// (https://en.goodwe.com/Ftp/EN/Downloads/GW_Third-Party-EMS-Protocol_MODBUS-EN.pdf):
//   • S. 133: 47511 „EMS Power Mode“ (RW, U16, Flash N) und 47512 „EMS Power Set“ (RW, U16, [0,10000], Flash N) —
//     flüchtig, also für die Regelung geeignet.
//   • S. 164–165, Tabelle 8-16 „EMS Power Mode“: 0x0001 Auto (Self-use), 0x0008 Battery standby („The battery does not
//     charge and discharge“), 0x000B Charge-BAT (PBattery = Xset, Laden; PV zuerst, sonst Netzbezug), 0x000C
//     Discharge-BAT (PBattery = Xset, Entladen). Xset = Zielwert, „the actual power must reach the set value“.
//   • S. 2: Funktionscodes 03H lesen, 06H/10H schreiben.
// Der Regler (battery-actuators.js) bildet den Netz-Sollwert nach: Akku-Leistung = Ist + 0,7 · (Soll − Netz), am
// GoodWe-Zähler gemessen. DVhub übernimmt nur aus „Auto“ (0x0001) und stellt bei der Freigabe genau die vorher
// gelesenen Werte von 47511/47512 zurück.
//
// Bewusst NICHT geschrieben:
//   • 42101 „Remote Comm Loss Time“ (S. 92): steht unter „ETC Parameter“ (Gewerbe-Reihe), Flash — für ET nicht belegt.
//   • 47117/47118 „API Remote TimeOut Enable / API time out“ (S. 132): die Wirkung bei Ablauf beschreibt die Doku
//     nicht. Ohne Beleg kein Write. Folge: GoodWe hat in DVhub KEINEN geräteeigenen Rückfall — stirbt DVhub, bleibt
//     der letzte Befehl bis zum Neustart des Wechselrichters stehen (47511 ist flüchtig).
//   • 47505 „Manufacturer Code“ („If using EMS, must set to 2“, Flash), 47000 App-Modus, 45356/47531/47532 SoC-
//     Grenzen, 47509/47510 (nur Abregelung, eigene Sequenz): keine Laufzeit-Register bzw. Kundeneinstellung.
//   • Ladestrom, Min-SoC, Entladegrenze: kein flüchtiges Register dafür in der Doku → Profil lässt sie aus.

import { registerBatteryActuator, createRegulatedBatteryActuator, readbackMismatch } from '../battery-actuators.js';

export const GOODWE_EMS_MODE = 47511;
export const GOODWE_EMS_SET = 47512;
export const GOODWE_MODE = Object.freeze({ AUTO: 0x0001, STANDBY: 0x0008, CHARGE_BAT: 0x000b, DISCHARGE_BAT: 0x000c });
const OURS = new Set([GOODWE_MODE.STANDBY, GOODWE_MODE.CHARGE_BAT, GOODWE_MODE.DISCHARGE_BAT]);
const SET_MAX_W = 10000; // 47512 Bereich [0,10000] (S. 133)

/** Befehl des Reglers → Wörter für 47511/47512. */
export function goodweWords(cmd) {
  if (cmd.command === 'charge') return [GOODWE_MODE.CHARGE_BAT, Math.min(SET_MAX_W, Math.max(0, Math.round(cmd.powerW)))];
  if (cmd.command === 'discharge') return [GOODWE_MODE.DISCHARGE_BAT, Math.min(SET_MAX_W, Math.max(0, Math.round(cmd.powerW)))];
  return [GOODWE_MODE.STANDBY, 0];
}

function vendor() {
  async function readBlock(io) {
    const r = await io.read(3, GOODWE_EMS_MODE, 2);
    return { mode: Number(r[0]) & 0xffff, set: Number(r[1]) & 0xffff };
  }
  async function writeChecked(io, words, point) {
    await io.submit({ point, value: words[0], fn: 'mbWriteMultiple', args: [{ address: GOODWE_EMS_MODE, values: words }] });
    const back = await readBlock(io);
    if (back.mode !== words[0] || back.set !== words[1]) throw readbackMismatch('goodwe-et', '47511/47512', words, [back.mode, back.set]);
    return back;
  }
  return {
    name: 'goodwe-et',
    defaults: { maxPowerW: SET_MAX_W, regulateEveryMs: 10000, deviceRecheckMs: 30000 },
    readDevice: readBlock,
    classify(dev, { owned }) {
      if (owned) return OURS.has(dev.mode) ? 'ours' : (dev.mode === GOODWE_MODE.AUTO ? 'neutral' : 'foreign');
      return dev.mode === GOODWE_MODE.AUTO ? 'neutral' : 'foreign';
    },
    async capture(io, dev) { return { mode: dev.mode, set: dev.set }; },
    apply(io, cmd) { return writeChecked(io, goodweWords(cmd), 'goodweEmsMode'); },
    async restore(io, saved) { await writeChecked(io, [Number(saved.mode) & 0xffff, Number(saved.set) & 0xffff], 'goodweEmsMode'); },
  };
}

/** Vertrag: create<Name>Actuator(deps). */
export function createGoodweEtActuator(deps) {
  return createRegulatedBatteryActuator(deps, vendor());
}

registerBatteryActuator('goodwe-et', createGoodweEtActuator);
