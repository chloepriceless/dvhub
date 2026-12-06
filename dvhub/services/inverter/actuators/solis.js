// services/inverter/actuators/solis.js — Akku-Steuerung Solis Hybrid über die Fernsteuerung „Remote Control“ (Beta,
// am Gerät ungeprüft).
//
// Quelle (offiziell): Solis „Communication Protocol for Energy Storage Inverters“ Ver 3.5 (Versionsstand
// V000B000D001 vom 08.07.2026), https://oss.soliscloud.com/file/RS485_MODBUS%28ESINV-33000ID%29%20Hybrid%20Inverter.pdf
// (verlinkt auf https://solis-service.solisinverters.com/en/support/solutions/articles/44002663852-non-nda-modus-table):
//   • S. 54: 43129 „Battery Discharging Power Setting“ (U16, 10 W, wirkt nur bei 43135 = 2, nicht netzausfallfest,
//     Bereich 10 W bis Backup-Nennleistung).
//   • S. 55: 43132 „Grid Regulation via Remote Control“ (0 aus, 2 AC-Port) — anderer Fernsteuer-Weg.
//   • S. 55–56: 43135 „Battery Charge/Discharge Mode Setting“: 0 Off, 1 Battery Charging, 2 Battery Discharging;
//     „automatically turned off if no continuous enable command is received within the timeout period (defined by
//     register 43282, default 5 minutes)“; „writing 0 … will make the inverter exit remote control and restore to
//     local operation mode“; nicht netzausfallfest.
//   • S. 56: 43136 „Battery Charging Power Setting“ (U16, 10 W, wirkt nur bei 43135 = 1, 0–300 kW).
//   • S. 60: 43282 „Remote Control Timeout Setting“ (1 min, 2–30, Vorgabe 5, nicht netzausfallfest).
//   • S. 107: Fernsteuer-Register V0000 (43128, 43129, 43132, 43135, 43136, 43279, 43282) für Wohnhaus-Geräte;
//     S. 113–114: freigegebene Geräte RHI-3P(3-10)K-HVES-5G, S6-EH3P(3-12)K-H, S6-EH3P(12-20)K-H,
//     S6-EH3P(29.9-60)K-H — einphasige EH1P stehen NICHT in der Liste.
// Ablauf: 43129…43132 und 43135/43136 lesen, sichern (nur aus 43135 = 0 und 43132 = 0) → Leistung (43136 bzw.
// 43129) und dann 43135 schreiben (FC 6), jeweils zurücklesen. Lebenszeichen: 43135 alle 60 s neu — schweigt DVhub,
// fällt das Gerät nach 5 min selbst in den lokalen Betrieb zurück (geräteeigener Rückfall). Freigabe: 43135 = 0, dann
// 43136/43129 auf die gesicherten Werte, wo sie abweichen.
//
// Bewusst NICHT geschrieben:
//   • 43282 (Frist): Vorgabe 5 min bleibt; DVhub sendet weit öfter.
//   • 43132/43128 (AC-Port-Regelung): regelt die Wechselrichter-Leistung, nicht den Akku — anderer Weg.
//   • 43110 (Bitfeld, Lese-Ändern-Schreiben), 43117/43118 Lade-/Entladestrom, 43011 ff. SoC-Grenzen: Kundeneinstellungen.
//   • „Halten“ (Akku 0 W) ist Laden mit 43136 = 0 — die Doku erlaubt 0 W, die Wirkung (auch kein Entladen) ist am
//     Gerät ungeprüft.

import { registerBatteryActuator, createRegulatedBatteryActuator, readbackMismatch } from '../battery-actuators.js';

export const SOLIS_DISCHARGE_POWER = 43129;
export const SOLIS_GRID_REGULATION = 43132;
export const SOLIS_BATTERY_MODE = 43135;
export const SOLIS_CHARGE_POWER = 43136;
export const SOLIS_MODE = Object.freeze({ OFF: 0, CHARGE: 1, DISCHARGE: 2 });
const UNIT_W = 10;
const MAX_W = 300000;

/** Befehl des Reglers → { mode, powerReg, powerWord } (Leistung in 10 W). */
export function solisCommand(cmd) {
  const p = Math.min(MAX_W, Math.max(0, Math.round(Number(cmd.powerW) || 0)));
  if (cmd.command === 'discharge') return { mode: SOLIS_MODE.DISCHARGE, powerReg: SOLIS_DISCHARGE_POWER, powerWord: Math.max(1, Math.round(p / UNIT_W)) };
  if (cmd.command === 'charge') return { mode: SOLIS_MODE.CHARGE, powerReg: SOLIS_CHARGE_POWER, powerWord: Math.round(p / UNIT_W) };
  return { mode: SOLIS_MODE.CHARGE, powerReg: SOLIS_CHARGE_POWER, powerWord: 0 }; // Halten: Laden mit 0 W
}

// Gerätetyp: Input-Register 35000 „Definition of Solis inverter types“ (FC 04, Anhang 1 M35000, S. 133). Die
// Fernsteuerung V0000 ist laut Abschn. 6.1.3 (S. 113–114) nur für diese Reihen freigegeben:
//   RHI-3P(3-10)K-HVES-5G → 0x2060 · S6-EH3P(3-12)K-H → 0x2070 · S6-EH3P(12-20)K-H → 0x2071/0x2171 ·
//   S6-EH3P(29.9-60)K-H → 0x2073/0x2173/0x2273 (der Code umfasst laut Anhang 29,9–150 kW; 75–125 kW kennt V0000
//   nicht — das Gerät lehnt den Befehl dann selbst ab, DVhub meldet den Fehler).
// Einphasige Reihen (0x2030/0x2031/0x2080/0x2090 …) und alles Unbekannte bekommen keinen Write.
export const SOLIS_TYPE_REG = 35000;
export const SOLIS_V0000_TYPES = Object.freeze([0x2060, 0x2070, 0x2071, 0x2171, 0x2073, 0x2173, 0x2273]);

function vendor() {
  async function readDevice(io) {
    const a = await io.read(3, SOLIS_DISCHARGE_POWER, 4);   // 43129…43132
    const b = await io.read(3, SOLIS_BATTERY_MODE, 2);      // 43135, 43136
    return {
      dischargeWord: Number(a[0]) & 0xffff,
      gridRegulation: Number(a[3]) & 0xffff,
      mode: Number(b[0]) & 0xffff,
      chargeWord: Number(b[1]) & 0xffff,
    };
  }
  async function writeOne(io, address, word, point) {
    await io.submit({ point, value: word, fn: 'mbWriteSingle', args: [{ address, value: word }] });
    const [back] = await io.read(3, address, 1);
    if ((Number(back) & 0xffff) !== word) throw readbackMismatch('solis', String(address), word, back);
  }
  // strict (cleanup nach geräteeigenem Rückfall): nur zurück, was noch genau ein von DVhub gesendetes Wort trägt —
  // hat jemand per App inzwischen einen anderen Wert gesetzt, bleibt er (H-8).
  async function restorePower(io, saved, cur, strict = null) {
    const charge = Number(saved.chargeWord) & 0xffff;
    const discharge = Number(saved.dischargeWord) & 0xffff;
    const ours = (reg, word) => !strict || (strict.recent || []).some((c) => {
      const x = solisCommand(c);
      return x.powerReg === reg && x.powerWord === word;
    });
    if (cur.chargeWord !== charge && ours(SOLIS_CHARGE_POWER, cur.chargeWord)) await writeOne(io, SOLIS_CHARGE_POWER, charge, 'solisChargePower');
    if (cur.dischargeWord !== discharge && ours(SOLIS_DISCHARGE_POWER, cur.dischargeWord)) await writeOne(io, SOLIS_DISCHARGE_POWER, discharge, 'solisDischargePower');
  }
  return {
    name: 'solis',
    // Lebenszeichen 60 s < Geräte-Frist 5 min (43282-Vorgabe); Gerät spätestens alle 30 s nachlesen.
    defaults: { keepaliveMs: 60000, deviceRecheckMs: 30000, maxPowerW: MAX_W },
    readDevice,
    async checkDevice(io) {
      const [t] = await io.read(4, SOLIS_TYPE_REG, 1);
      const type = Number(t) & 0xffff;
      if (SOLIS_V0000_TYPES.includes(type)) return { ok: true };
      return {
        ok: false, error: 'device_not_supported',
        text: `Solis: Gerätetyp 0x${type.toString(16).padStart(4, '0')} (Register 35000) ist für die Fernsteuerung V0000 nicht freigegeben (nur RHI-3P-HVES-5G und S6-EH3P) — DVhub steuert den Akku nicht, Anzeige und Abregelung bleiben.`,
      };
    },
    classify(dev, { owned }) {
      if (dev.gridRegulation !== 0) return 'foreign';
      if (owned && (dev.mode === SOLIS_MODE.CHARGE || dev.mode === SOLIS_MODE.DISCHARGE)) return 'ours';
      return dev.mode === SOLIS_MODE.OFF ? 'neutral' : 'foreign';
    },
    async capture(io, dev) { return { mode: dev.mode, chargeWord: dev.chargeWord, dischargeWord: dev.dischargeWord }; },
    async apply(io, cmd, { keepalive }) {
      const c = solisCommand(cmd);
      if (!keepalive) await writeOne(io, c.powerReg, c.powerWord, c.powerReg === SOLIS_CHARGE_POWER ? 'solisChargePower' : 'solisDischargePower');
      // Modus immer (auch als Lebenszeichen): „continuous enable command“.
      await writeOne(io, SOLIS_BATTERY_MODE, c.mode, 'solisBatteryMode');
      return undefined;
    },
    async restore(io, saved) {
      // Zuerst raus aus der Fernsteuerung (lokaler Betrieb), dann die Leistungsregister wie vorgefunden.
      await writeOne(io, SOLIS_BATTERY_MODE, Number(saved.mode) & 0xffff, 'solisBatteryMode');
      await restorePower(io, saved, await readDevice(io));
    },
    // Gerät ist selbst zurückgefallen (Frist 43282 ohne Lebenszeichen, 43135 = 0): der Modus steht schon richtig,
    // aber 43136/43129 tragen womöglich noch DVhubs Leistung — nur diese zurück (H-8: nur, was DVhub gesetzt hat).
    async cleanup(io, saved, dev, ctx = {}) { await restorePower(io, saved, dev, { recent: ctx.recent }); },
  };
}

/** Vertrag: create<Name>Actuator(deps). */
export function createSolisActuator(deps) {
  return createRegulatedBatteryActuator(deps, vendor());
}

registerBatteryActuator('solis', createSolisActuator);
