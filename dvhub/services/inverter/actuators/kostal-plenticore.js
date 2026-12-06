// services/inverter/actuators/kostal-plenticore.js — Akku-Steuerung KOSTAL PLENTICORE (Beta, am Gerät ungeprüft).
//
// Quelle (einzige): KOSTAL „Interface description MODBUS (TCP) & SunSpec — PIKO IQ / PLENTICORE, with control
// information“, Revision 2.10, Release 12.11.2026 (gültig ab PLENTICORE G2 SW 02.22, G3 SW 3.07.10)
// https://www.kostal-solar-electric.com/fileadmin/downloadcenter/kse/BA/Protokollbeschreibung/BA_KOSTAL_Interface_MODBUS-TCP_SunSpec_with_Control.pdf
// und die KOSTAL-Online-Betriebsanleitung „External battery control via Modbus (TCP)“
// https://documents.kostal.com/PLENTICORE-MP-G3/BA/en-GB/66838283.html
//
// Was DVhub schreibt (ein Register):
//   0x40A = 1034 „Battery charge power (DC) setpoint, absolute“, Float, W, RW, FC 0x10 (§3.4 S. 25). Note 2:
//   „Negative values will charge the battery, positive values will discharge the battery.“ DVhub (+ = Laden) schreibt −P.
//   Der Regler schreibt ihn alle 5 s neu: Die Betriebsanleitung sagt, ohne externe Steuersignale über eine längere,
//   im Webserver eingestellte Zeit kehrt der Wechselrichter zur internen Akkusteuerung zurück. Diese Zeit ist per
//   Modbus nicht lesbar; sie muss über 5 s liegen.
// Vorbedingungen (gelesen, nie geschrieben):
//   0x05 = 5 „MODBUS Byte Order“ muss 0 (little-endian CDAB, Werkseinstellung) sein (§2.1.2, Note 7 S. 22) — Floats
//   sind dann Low-Wort zuerst. 0x438 = 1080 „Battery management mode“ (U8, RO) muss 0x02 „External battery
//   management via MODBUS protocol“ sein (§3.4, Note 5 S. 26); umstellen kann nur der Installateur im Webserver
//   (Batterie → Batterieeinstellungen → „Extern über Protokoll (Modbus TCP)“).
// Freigabe: Ein Register „zurück auf interne Steuerung“ gibt es nicht (0x438 ist RO). DVhub schreibt beim Freigeben
// einmal 0 W (Akku steht) und hört dann auf; nach der Rückfallzeit aus dem Webserver regelt der Wechselrichter wieder
// selbst. Konfigurationswerte schreibt DVhub keine, darum gibt es nichts zurückzustellen.
//
// Bewusst NICHT geschrieben:
//   - 0x402 (AC-Sollwert): laut Note 8 (bzw. 7) nur PLENTICORE BI/MP G3/G3; der DC-Sollwert gilt für alle Modelle.
//     Der DC-Sollwert ist in Dänemark dauerhaft und in Österreich im Gradientenfall gesperrt (Note 9) — das Gerät
//     lehnt dann ab, DVhub meldet es.
//   - 0x40E/0x410 (max. Lade-/Entladeleistung), 0x412/0x414 (Min-/Max-SoC): RW belegt, aber nicht, ob sie nach dem
//     Rückfall auf die interne Steuerung weiter gelten oder gespeichert werden (H-8: Min-SoC herstellerabhängig).
//     Entladesperre, Halten und Peak Shaving laufen deshalb über den Netz-Sollwert (wie Sungrow).
//   - 0x408 (DC-Ladestrom, absolut): ein Sollwert, keine Grenze — passt nicht zu DVhubs Ladestrom-Grenze.
//   - 0x500–0x508 (Battery limitation mit Rückfall): nur G3 ab SW 03.05; ungenutzt.

import { registerBatteryActuator } from '../battery-actuators.js';
import { decodeSunspecFloat32, encodeSunspecFloat32 } from '../sunspec.js';
import { createBatteryActuator } from './battery-core.js';

export const KOSTAL_REG = Object.freeze({
  BYTE_ORDER: 0x05,
  BATTERY_MANAGEMENT_MODE: 0x438,
  DC_POWER_SETPOINT: 0x40a,
});
export const KOSTAL_MODBUS_MANAGEMENT = 0x02;

/** U8 im 16-bit-Register: die Lage des Bytes nennt die Spec nicht — beide Lagen zulassen, nur 0x02 zählt. */
export function kostalManagementMode(raw) {
  const r = Number(raw) & 0xffff;
  if ((r & 0xff00) === 0) return r & 0xff;
  if ((r & 0x00ff) === 0) return r >> 8;
  return null;
}

const near = (a, b, tol) => a != null && Math.abs(Number(a) - Number(b)) <= tol;

export const kostalPlenticoreDriver = Object.freeze({
  name: 'kostal-plenticore',
  selfNative: false, // kein Eigenverbrauch ohne Rückfallzeit → Regler fährt immer (Sollwert 0 = Eigenverbrauch)
  defaults: Object.freeze({ bandW: 0, regulateEveryMs: 5000, renewEveryMs: 5000, stepW: 50 }),

  async prepare(ctx) {
    const [order] = await ctx.read(KOSTAL_REG.BYTE_ORDER, 1);
    if (order !== 0) return { ok: false, blocked: true, error: `kostal_byte_order_not_cdab (Register 0x05 = ${order})` };
    const [raw] = await ctx.read(KOSTAL_REG.BATTERY_MANAGEMENT_MODE, 1);
    const mode = kostalManagementMode(raw);
    if (mode !== KOSTAL_MODBUS_MANAGEMENT) {
      return { ok: false, blocked: true, error: `kostal_battery_management_not_modbus (Register 0x438 = 0x${raw.toString(16)})` };
    }
    // Fremde Steuerung (Regel 4): 0x438 = 2 heißt nur „extern erlaubt“. Steht im DC-Sollwert 0x40A schon ein Wert
    // ≠ 0, obwohl DVhub nicht führt, schreibt ein anderes EMS dort — DVhub übernimmt nicht. (DVhub selbst hinterlässt
    // 0 W: jede Freigabe schreibt 0, und sein Besitz übersteht einen Neustart.)
    const cur = decodeSunspecFloat32(await ctx.read(KOSTAL_REG.DC_POWER_SETPOINT, 2), 'le');
    if (Number.isFinite(cur) && Math.abs(cur) >= 1) {
      return { ok: false, blocked: true, error: `kostal_foreign_control (Register 0x40A = ${Math.round(cur)} W)` };
    }
    return { ok: true };
  },

  async apply(cmd, ctx) {
    let w = 0;
    if (cmd.kind === 'charge') w = -Math.abs(Number(cmd.powerW) || 0);
    else if (cmd.kind === 'discharge') w = Math.abs(Number(cmd.powerW) || 0);
    await writeSetpoint(ctx, w);
  },

  // Noch DVhubs Betrieb? Hat der Installateur die externe Batteriesteuerung abgeschaltet (0x438 ≠ 2), regelt der
  // Wechselrichter selbst — nichts zu schreiben, nichts aufzuräumen.
  async inspect(ctx) {
    const [raw] = await ctx.read(KOSTAL_REG.BATTERY_MANAGEMENT_MODE, 1);
    return kostalManagementMode(raw) === KOSTAL_MODBUS_MANAGEMENT ? 'ours' : 'neutral';
  },

  async release(ctx) {
    await writeSetpoint(ctx, 0);
  },
});

async function writeSetpoint(ctx, watts) {
  const words = encodeSunspecFloat32(watts, 'le');
  await ctx.write({
    point: 'kostalDcPowerSetpointW', address: KOSTAL_REG.DC_POWER_SETPOINT, words, value: watts,
    verify: (regs) => near(decodeSunspecFloat32(regs, 'le'), watts, 0.5),
  });
}

export function createKostalPlenticoreActuator(deps) {
  return createBatteryActuator({ name: kostalPlenticoreDriver.name, deps, driver: kostalPlenticoreDriver });
}

registerBatteryActuator('kostal-plenticore', createKostalPlenticoreActuator);
