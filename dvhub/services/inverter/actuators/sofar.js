// services/inverter/actuators/sofar.js — Akku-Steuerung SOFAR HYD 5…20K-3PH / HYD 3…6K-EP über den Passiv-Modus
// (Beta, am Gerät ungeprüft).
//
// Quelle (offiziell): SOFAR „Modbus Protocol – General“ für HYD 5…20K-3PH und HYD3…6K-EP, Stand 23.11.2020
// (Kopie: https://devicelib.my-gekko.com/download_docu.php?id_pk=75&ext=pdf&fname=Sofar+Solar+HYD%2FBTS-5K+10-10.24+Registerlist):
//   • S. 1: Schreiben nur mit Funktionscode 0x10; 32-Bit-Werte Big-Endian (High-Wort zuerst).
//   • S. 13: 0x1110 „Energy_Storage_Mode_Control“ (RW): 0 Self-use, 1 Time of Use, 2 Timing, 3 Passive, 4 Peak Shaving.
//   • S. 15: 0x1184 „Passive_Timeout“ (U16, s, 0 = aus): „if inverter does not receive any communication in this delay
//     time, inverter will execute the timeout action set in 1185“; 0x1185 „Passive_Timeout_Action“: 0 Standby,
//     1 „Enter previous storage mode set before inverter entering passive mode“.
//   • S. 15: 0x1187 Gdes (I32, W, + = Netz → Anlage), 0x1189 Blo und 0x118B Bup (I32, W, + = Laden, − = Entladen:
//     kleinste/größte Akku-Leistung im Passiv-Modus).
// Ablauf: Kundenwerte (0x1110, 0x1184/0x1185, 0x1187…0x118C) lesen und sichern → Rückfall setzen (0x1184 = 120 s,
// 0x1185 = 1, also zurück in den vorherigen Modus, wenn DVhub schweigt) → Passiv-Block mit Blo = Bup = Akku-Leistung
// des Reglers (Gdes = Netz-Sollwert) → 0x1110 = 3. Jeder Write zurückgelesen. Lebenszeichen: Passiv-Block alle 45 s
// neu (der Rückfall greift nach 120 s ohne Kommunikation). Freigabe: 0x1110 auf den gesicherten Modus, dann
// 0x1184/0x1185 und der Passiv-Block auf die gesicherten Werte. Ist das Gerät selbst in den Kundenmodus zurückgefallen,
// stellt DVhub nur 0x1184/0x1185 und den Passiv-Block zurück (cleanup), den Modus nicht.
//
// Bewusst NICHT geschrieben:
//   • 0x118D Gdzup / 0x118F Gdzlo (erlaubte Einspeisung/erlaubter Bezug im Passiv-Modus): die Doku nennt keine
//     Vorgabe und keine Wechselwirkung mit Blo/Bup — Kundenwert bleibt.
//   • 0x1104 Remote_On_Off, Zeitpläne (0x1111 ff.), SoC-Grenzen: Kundeneinstellung bzw. nicht nötig.
//   • Ladestrom, Min-SoC, Entladegrenze als eigene Ziele: kein flüchtiges Register belegt → Profil lässt sie aus.
// Übernahme nur aus Self-use (0x1110 = 0): Time of Use, Timing und Peak Shaving sind Kunden-Abläufe, Passiv ohne
// DVhub ist ein anderes EMS — dann übernimmt DVhub nicht.

import {
  registerBatteryActuator, createRegulatedBatteryActuator, readbackMismatch, s32Words, wordsS32,
} from '../battery-actuators.js';

export const SOFAR_MODE = 0x1110;          // 4368
export const SOFAR_TIMEOUT = 0x1184;       // 4484 (+ 0x1185 Aktion)
export const SOFAR_PASSIVE = 0x1187;       // 4487 (Gdes, Blo, Bup: 6 Wörter)
export const SOFAR_MODES = Object.freeze({ SELF_USE: 0, PASSIVE: 3 });
export const SOFAR_TIMEOUT_S = 120;
const TIMEOUT_ACTION_PREVIOUS = 1;

/** Befehl des Reglers → Passiv-Block [Gdes, Blo, Bup] als 6 Wörter. */
export function sofarPassiveWords(cmd) {
  const p = Math.round(Number(cmd.powerW) || 0);
  const batt = cmd.command === 'charge' ? p : (cmd.command === 'discharge' ? -p : 0);
  const gdes = Number.isFinite(Number(cmd.setpointW)) ? Math.round(Number(cmd.setpointW)) : 0;
  return [...s32Words(gdes), ...s32Words(batt), ...s32Words(batt)];
}

function vendor() {
  async function readAll(io) {
    const [mode] = await io.read(3, SOFAR_MODE, 1);
    const [timeoutS, timeoutAction] = await io.read(3, SOFAR_TIMEOUT, 2);
    const pw = await io.read(3, SOFAR_PASSIVE, 6);
    return {
      mode: Number(mode) & 0xffff,
      timeoutS: Number(timeoutS) & 0xffff,
      timeoutAction: Number(timeoutAction) & 0xffff,
      passive: pw.map((w) => Number(w) & 0xffff),
      gdesW: wordsS32(pw[0], pw[1]), bloW: wordsS32(pw[2], pw[3]), bupW: wordsS32(pw[4], pw[5]),
    };
  }
  async function writeBlock(io, address, words, point) {
    await io.submit({ point, value: words[0], fn: 'mbWriteMultiple', args: [{ address, values: words }] });
    const back = (await io.read(3, address, words.length)).map((w) => Number(w) & 0xffff);
    if (back.some((w, i) => w !== words[i])) throw readbackMismatch('sofar', `0x${address.toString(16)}`, words, back);
  }
  return {
    name: 'sofar',
    // Lebenszeichen 45 s < Rückfall 120 s; Gerät spätestens alle 30 s nachlesen (App-Eingriff, geräteeigener Rückfall).
    defaults: { keepaliveMs: 45000, deviceRecheckMs: 30000 },
    readDevice: readAll,
    classify(dev, { owned }) {
      if (owned) return dev.mode === SOFAR_MODES.PASSIVE ? 'ours' : (dev.mode === SOFAR_MODES.SELF_USE ? 'neutral' : 'foreign');
      return dev.mode === SOFAR_MODES.SELF_USE ? 'neutral' : 'foreign';
    },
    async capture(io, dev) {
      return { mode: dev.mode, timeoutS: dev.timeoutS, timeoutAction: dev.timeoutAction, passive: [...dev.passive] };
    },
    async apply(io, cmd, { entering }) {
      if (entering) await writeBlock(io, SOFAR_TIMEOUT, [SOFAR_TIMEOUT_S, TIMEOUT_ACTION_PREVIOUS], 'sofarPassiveTimeout');
      await writeBlock(io, SOFAR_PASSIVE, sofarPassiveWords(cmd), 'sofarPassiveBlock');
      if (entering) await writeBlock(io, SOFAR_MODE, [SOFAR_MODES.PASSIVE], 'sofarMode');
      return undefined;
    },
    // Gerät ist selbst zurückgefallen (Passiv-Frist, App): den Modus hat es schon; nur Rückfall-Einstellung und
    // Passiv-Block, die DVhub gesetzt hat, auf die gesicherten Werte — und nur, wo sie abweichen.
    // Streng (H-8): nur zurück, was noch genau DVhubs Werte trägt — die Rückfall-Einstellung, die DVhub schreibt, und
    // ein Passiv-Block aus einem der zuletzt gesendeten Befehle. Hat jemand per App etwas anderes gesetzt, bleibt es.
    async cleanup(io, saved, dev, ctx = {}) {
      const to = [Number(saved.timeoutS) & 0xffff, Number(saved.timeoutAction) & 0xffff];
      const oursTo = dev.timeoutS === SOFAR_TIMEOUT_S && dev.timeoutAction === TIMEOUT_ACTION_PREVIOUS;
      if (oursTo && (dev.timeoutS !== to[0] || dev.timeoutAction !== to[1])) await writeBlock(io, SOFAR_TIMEOUT, to, 'sofarPassiveTimeout');
      const pb = saved.passive.map((w) => Number(w) & 0xffff);
      const same = (a, b) => a.length === b.length && a.every((w, i) => (Number(w) & 0xffff) === (Number(b[i]) & 0xffff));
      const oursPb = (ctx.recent || []).some((c) => same(dev.passive, sofarPassiveWords(c)));
      if (oursPb && !same(dev.passive, pb)) await writeBlock(io, SOFAR_PASSIVE, pb, 'sofarPassiveBlock');
    },
    async restore(io, saved) {
      // Zuerst den Modus (Passiv endet sofort), dann Rückfall-Einstellung und Passiv-Block wie vorgefunden.
      await writeBlock(io, SOFAR_MODE, [Number(saved.mode) & 0xffff], 'sofarMode');
      await writeBlock(io, SOFAR_TIMEOUT, [Number(saved.timeoutS) & 0xffff, Number(saved.timeoutAction) & 0xffff], 'sofarPassiveTimeout');
      await writeBlock(io, SOFAR_PASSIVE, saved.passive.map((w) => Number(w) & 0xffff), 'sofarPassiveBlock');
    },
  };
}

/** Vertrag: create<Name>Actuator(deps). */
export function createSofarActuator(deps) {
  return createRegulatedBatteryActuator(deps, vendor());
}

registerBatteryActuator('sofar', createSofarActuator);
