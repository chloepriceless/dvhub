// services/inverter/actuators/alphaess-smile.js — Akku-Steuerung AlphaESS SMILE (SMILE5/B3/G3) über den Akku-Modus
// (Beta, am Gerät ungeprüft).
//
// Quelle (offiziell): AlphaESS „Modbus_RTU/TCP Protocol“ V1.17 vom 11.08.2020
// (https://www.loxone.com/cscz/wp-content/uploads/sites/7/2021/01/Alpha-Modbus-Protocol_V1.17.pdf):
//   • S. 15: 0x0722 „Dispatch Start“ (1 start, 0 stop) mit 0x0723 ff. — der Dispatch-Weg eines anderen EMS.
//   • S. 15: 0x072D „Battery Mode“ (R/W, unsigned short): 0 Auto mode, 1 Charge mode, 2 Discharge mode, 3 Standby mode.
//   • S. 16: 0x072E „Set Battery Power“ (R/W, short, 1 W/bit): „Charge mode or Discharge mode Set Battery Power“.
// Ablauf: 0x072D/0x072E lesen und sichern (nur aus „Auto“ und ohne laufenden Dispatch) → [Modus, Leistung] in einem
// Block (FC 16) schreiben: Laden [1, P], Entladen [2, P], Halten [3, 0] → zurücklesen. Freigabe: genau die gesicherten
// Werte zurück (in der Regel [0, x] = Auto).
//
// Bewusst NICHT geschrieben:
//   • 0x0722…0x0728 Dispatch: die Werte der Dispatch-Modi stehen nur als Namen in Note 7 (S. 70–71), ohne Ablauf und
//     Rückfall — ohne Beleg kein Write. Läuft ein Dispatch (0x0722 = 1), übernimmt DVhub nicht.
//   • 0x072C User Mode, 0x0700 ff. Systemeinstellungen, SoC-Grenzen: Kundeneinstellungen.
//   • Ladestrom, Min-SoC, Entladegrenze als eigene Ziele: kein Laufzeit-Register belegt → Profil lässt sie aus.
// Die Doku nennt KEINEN geräteeigenen Rückfall (keine Frist): stirbt DVhub, bleibt der letzte Akku-Modus stehen.
// Leistung immer als Betrag (der Modus gibt die Richtung); ob 0x072E vorzeichenbehaftet gelesen wird, belegt die Doku
// nicht — DVhub schreibt nur 0…32767 W.

import { registerBatteryActuator, createRegulatedBatteryActuator, readbackMismatch } from '../battery-actuators.js';

export const ALPHA_DISPATCH_START = 0x0722;  // 1826
export const ALPHA_BATTERY_MODE = 0x072d;    // 1837 (+ 0x072E Leistung)
export const ALPHA_MODE = Object.freeze({ AUTO: 0, CHARGE: 1, DISCHARGE: 2, STANDBY: 3 });
const POWER_MAX_W = 32767; // short

/** Befehl des Reglers → Wörter für 0x072D/0x072E. */
export function alphaWords(cmd) {
  const p = Math.min(POWER_MAX_W, Math.max(0, Math.round(Number(cmd.powerW) || 0)));
  if (cmd.command === 'charge') return [ALPHA_MODE.CHARGE, p];
  if (cmd.command === 'discharge') return [ALPHA_MODE.DISCHARGE, p];
  return [ALPHA_MODE.STANDBY, 0];
}

function vendor() {
  async function readDevice(io) {
    const [dispatch] = await io.read(3, ALPHA_DISPATCH_START, 1);
    const [mode, power] = await io.read(3, ALPHA_BATTERY_MODE, 2);
    return { dispatch: Number(dispatch) & 0xffff, mode: Number(mode) & 0xffff, power: Number(power) & 0xffff };
  }
  async function writeChecked(io, words) {
    await io.submit({ point: 'alphaBatteryMode', value: words[0], fn: 'mbWriteMultiple', args: [{ address: ALPHA_BATTERY_MODE, values: words }] });
    const back = (await io.read(3, ALPHA_BATTERY_MODE, 2)).map((w) => Number(w) & 0xffff);
    if (back[0] !== words[0] || back[1] !== words[1]) throw readbackMismatch('alphaess-smile', '0x072D/0x072E', words, back);
    return back;
  }
  return {
    name: 'alphaess-smile',
    defaults: { maxPowerW: POWER_MAX_W, deviceRecheckMs: 30000 },
    readDevice,
    classify(dev, { owned }) {
      if (dev.dispatch !== 0) return 'foreign';
      if (owned && [ALPHA_MODE.CHARGE, ALPHA_MODE.DISCHARGE, ALPHA_MODE.STANDBY].includes(dev.mode)) return 'ours';
      return dev.mode === ALPHA_MODE.AUTO ? 'neutral' : 'foreign';
    },
    async capture(io, dev) { return { mode: dev.mode, power: dev.power }; },
    async apply(io, cmd) {
      const [mode, power] = await writeChecked(io, alphaWords(cmd));
      return { dispatch: 0, mode, power };
    },
    async restore(io, saved) { await writeChecked(io, [Number(saved.mode) & 0xffff, Number(saved.power) & 0xffff]); },
  };
}

/** Vertrag: create<Name>Actuator(deps). */
export function createAlphaessSmileActuator(deps) {
  return createRegulatedBatteryActuator(deps, vendor());
}

registerBatteryActuator('alphaess-smile', createAlphaessSmileActuator);
