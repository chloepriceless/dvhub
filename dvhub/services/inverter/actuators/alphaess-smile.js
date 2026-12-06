// services/inverter/actuators/alphaess-smile.js — Akku-Steuerung AlphaESS SMILE (SMILE5/B3/T10/G3) über den
// Dispatch-Block ab 0x0880 (Beta, am Gerät ungeprüft).
//
// Quellen:
//   • [COMM] Alpha2MQTT (github.com/dxoverdy/Alpha2MQTT, Definitions.h „// Dispatch“ und Alpha2MQTT.ino setCharge/
//     setDischarge/setNormal; abgerufen 06.12.2026). Laut README bestätigt an SMILE5, SMILE-B3, SMILE-T10, Storion T30,
//     SMILE-B3-PLUS; der Autor schreibt die Dispatch-Register an seinem SMILE-B3.
//       0x0880 Dispatch Start (U16, 1 Start, 0 Stop) · 0x0881/0x0882 Active Power (32 Bit, High-Wort zuerst, 1 W,
//       Offset 32000: < 32000 Laden, > 32000 Entladen) · 0x0885 Dispatch Mode (2 = State of Charge control, Note 7)
//       · 0x0886 Dispatch SOC (0,4 %/Bit) · 0x0887/0x0888 Dispatch Time (32 Bit, s).
//     Ablauf wie Alpha2MQTT: Start = 1, Leistung, Dauer, SoC, Modus 2 — jeweils FC 0x10 (FC 0x06 beantwortet das Gerät
//     laut README nie). Beenden: Start = 0.
//   • [SPEC] AlphaESS „Modbus_RTU/TCP Protocol“ V1.17 (2020) beschreibt denselben Dispatch (Offset 32000, Note 7, SoC
//     0,4 %/Bit) noch bei 0x0722 und ohne Dauer. Das Profil liest schon die neuere Registerliste (Netz 0x21), zu der der
//     0x0880-Block gehört; ein Gerät mit V1.17-Firmware antwortet auf 0x0880 nicht → DVhub schreibt nichts.
// Geräteeigener Rückfall: Die Dauer 0x0887 (Vorgabe 300 s) gibt die Steuerung nach Ablauf frei (Alpha2MQTT: „After the
// 15000 seconds control will be released“); DVhub erneuert die Dauer alle 60 s. Stirbt DVhub, regelt der Wechselrichter
// nach spätestens 5 min wieder selbst.
// Freigabe: zuerst Start = 0 (wie Alpha2MQTT „setNormal“), dann Leistung, Dauer, SoC und Modus auf die vorher
// gesicherten Werte, wo sie abweichen (DVhub hat sie gesetzt; ein anderes EMS findet seinen Stand wieder).
//
// Bewusst NICHT geschrieben: 0x0883/0x0884 Blindleistung, 0x072C User Mode, 0x072D Battery Mode (V1.17; ob die neuere
// Firmware ihn gleich belegt, ist unbelegt), SoC-Grenzen, Ladestrom, Entladegrenze.

import { registerBatteryActuator, createRegulatedBatteryActuator, readbackMismatch } from '../battery-actuators.js';

export const ALPHA_DISPATCH = Object.freeze({ START: 0x0880, POWER: 0x0881, MODE: 0x0885, SOC: 0x0886, TIME: 0x0887 });
export const ALPHA_DISPATCH_SOC_CONTROL = 2;   // Note 7: State of Charge control
const OFFSET = 32000;
const POWER_MAX_W = 30000;                      // unter dem Offset bleiben (Rohwert ≥ 2000)
const SOC_STEP = 0.4;                           // %/Bit

const hi = (v) => (v >>> 16) & 0xffff;
const lo = (v) => v & 0xffff;
const u32 = (h, l) => ((Number(h) & 0xffff) * 65536) + (Number(l) & 0xffff);

/** Befehl des Reglers → Rohwerte des Dispatch (Leistung mit Offset, Ziel-SoC in 0,4-%-Schritten). */
export function alphaDispatch(cmd, { dischargeSocPct = 10 } = {}) {
  const p = Math.min(POWER_MAX_W, Math.max(0, Math.round(Number(cmd.powerW) || 0)));
  const socWord = (pct) => Math.round(Math.min(100, Math.max(0, pct)) / SOC_STEP);
  if (cmd.command === 'discharge') return { power: OFFSET + p, soc: socWord(dischargeSocPct) };
  if (cmd.command === 'charge') return { power: OFFSET - p, soc: socWord(100) };
  return { power: OFFSET, soc: socWord(100) }; // Halten: 0 W
}

function vendor() {
  async function readDevice(io) {
    const r = (await io.read(3, ALPHA_DISPATCH.START, 9)).map((w) => Number(w) & 0xffff); // 0x0880…0x0888
    return { start: r[0], power: u32(r[1], r[2]), mode: r[5], soc: r[6], time: u32(r[7], r[8]) };
  }
  async function writeChecked(io, point, address, words, extra = {}) {
    await io.submit({ point, value: words.length === 2 ? u32(words[0], words[1]) : words[0], fn: 'mbWriteMultiple', args: [{ address, values: words }], ...extra });
    const back = (await io.read(3, address, words.length)).map((w) => Number(w) & 0xffff);
    if (back.some((w, i) => w !== words[i])) throw readbackMismatch('alphaess-smile', `0x${address.toString(16)}`, words, back);
  }
  const timeS = (opts) => Math.max(60, Math.min(3600, Math.round(Number(opts?.dispatchTimeS) || 300)));
  // strict (cleanup nach Ablauf der Dauer): nur zurück, was noch genau DVhubs Werte trägt (H-8).
  async function restoreParams(io, saved, cur, strict = null) {
    if (!saved) return;
    const n = (v) => Number(v) >>> 0;
    const ds = strict ? (strict.recent || []).map((c) => alphaDispatch(c, { dischargeSocPct: Number(strict.opts?.dispatchDischargeSocPct) || 10 })) : [];
    const ours = {
      power: !strict || ds.some((d) => d.power === cur.power),
      time: !strict || cur.time === timeS(strict.opts),
      soc: !strict || ds.some((d) => d.soc === cur.soc),
      mode: !strict || cur.mode === ALPHA_DISPATCH_SOC_CONTROL,
    };
    if (ours.power && cur.power !== n(saved.power)) await writeChecked(io, 'alphaDispatchPower', ALPHA_DISPATCH.POWER, [hi(n(saved.power)), lo(n(saved.power))]);
    if (ours.time && cur.time !== n(saved.time)) await writeChecked(io, 'alphaDispatchTime', ALPHA_DISPATCH.TIME, [hi(n(saved.time)), lo(n(saved.time))]);
    if (ours.soc && cur.soc !== (n(saved.soc) & 0xffff)) await writeChecked(io, 'alphaDispatchSoc', ALPHA_DISPATCH.SOC, [n(saved.soc) & 0xffff]);
    if (ours.mode && cur.mode !== (n(saved.mode) & 0xffff)) await writeChecked(io, 'alphaDispatchMode', ALPHA_DISPATCH.MODE, [n(saved.mode) & 0xffff]);
  }
  return {
    name: 'alphaess-smile',
    // Dauer 300 s, Lebenszeichen alle 60 s (erneuert Leistung und Dauer).
    defaults: { maxPowerW: POWER_MAX_W, deviceRecheckMs: 30000, keepaliveMs: 60000, dispatchTimeS: 300, dispatchDischargeSocPct: 10 },
    readDevice,
    classify(dev, { owned }) {
      if (dev.start === 0) return 'neutral';
      if (owned && dev.start === 1 && dev.mode === ALPHA_DISPATCH_SOC_CONTROL) return 'ours';
      return 'foreign'; // ein anderes EMS führt den Dispatch
    },
    async capture(io, dev) { return { start: dev.start, power: dev.power, mode: dev.mode, soc: dev.soc, time: dev.time }; },
    async apply(io, cmd, { entering, keepalive, opts }) {
      const d = alphaDispatch(cmd, { dischargeSocPct: Number(opts?.dispatchDischargeSocPct) || 10 });
      const t = timeS(opts);
      if (entering) {
        // Reihenfolge wie Alpha2MQTT setCharge/setDischarge.
        await writeChecked(io, 'alphaDispatchStart', ALPHA_DISPATCH.START, [1]);
        await writeChecked(io, 'alphaDispatchPower', ALPHA_DISPATCH.POWER, [hi(d.power), lo(d.power)]);
        await writeChecked(io, 'alphaDispatchTime', ALPHA_DISPATCH.TIME, [hi(t), lo(t)]);
        await writeChecked(io, 'alphaDispatchSoc', ALPHA_DISPATCH.SOC, [d.soc]);
        await writeChecked(io, 'alphaDispatchMode', ALPHA_DISPATCH.MODE, [ALPHA_DISPATCH_SOC_CONTROL]);
      } else {
        await writeChecked(io, 'alphaDispatchPower', ALPHA_DISPATCH.POWER, [hi(d.power), lo(d.power)]);
        await writeChecked(io, 'alphaDispatchSoc', ALPHA_DISPATCH.SOC, [d.soc]);
        if (keepalive) await writeChecked(io, 'alphaDispatchTime', ALPHA_DISPATCH.TIME, [hi(t), lo(t)]);
      }
      return undefined;
    },
    async restore(io, saved) {
      await writeChecked(io, 'alphaDispatchStart', ALPHA_DISPATCH.START, [0]);
      await restoreParams(io, saved, await readDevice(io));
    },
    // Gerät hat selbst freigegeben (Dauer abgelaufen, Start 0): nur die Parameter zurück.
    async cleanup(io, saved, dev, ctx = {}) { await restoreParams(io, saved, dev, { recent: ctx.recent, opts: ctx.opts }); },
  };
}

/** Vertrag: create<Name>Actuator(deps). */
export function createAlphaessSmileActuator(deps) {
  return createRegulatedBatteryActuator(deps, vendor());
}

registerBatteryActuator('alphaess-smile', createAlphaessSmileActuator);
