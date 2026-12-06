// services/inverter/actuators/huawei-sun2000.js — Akku-Steuerung Huawei SUN2000 + LUNA2000 (Beta, am Gerät ungeprüft).
//
// Quelle (einzige): Huawei „Solar Inverter Modbus Interface Definitions“, Issue 05 (2023-02-16), Kapitel 3 „Register
// Definitions“, Tabelle der Energiespeicher-Register (S. 60–67). Huawei verteilt das Dokument nur über Partner/
// Support (support.huawei.com, Anmeldung); gelesen wurde die unveränderte Huawei-PDF (Autor „Huawei Technologies
// Co., Ltd.“, erstellt 25.02.2023) aus https://forum.iobroker.net/assets/uploads/files/1699119419919-solar-inverter-
// modbus-interface-definitions-v5.pdf.
//
// Was DVhub schreibt — „Forcible charge/discharge“ (Zwangsladen/-entladen für eine Dauer):
//   47100 [Energy storage] Forcible charge/discharge, U16, RW: 0 Stop · 1 Charge · 2 Discharge (S. 64)
//   47246 Forcible charge/discharge setting mode, U16, RW: 0 Duration (S. 67) — muss 0 sein; steht es anders, setzt
//         DVhub 0 und stellt den gesicherten Wert bei der Freigabe zurück
//   47247 Forcible charge power / 47249 Forcible discharge power, U32, Einheit kW mit Gain 1000 (= W), Bereich
//         [0, maximale Lade- bzw. Entladeleistung] (S. 67)
//   47083 Forced charging and discharging period, U16, Minuten, [0, 1440], „The value is not stored.“ (S. 61) —
//         DVhub schreibt 5 min und erneuert jede Minute. Bleibt DVhub weg, endet das Zwangsladen nach höchstens dieser
//         Dauer, und der Akku läuft wieder im Arbeitsmodus des Kunden (47086, unberührt).
// Akku halten (Regler will 0 W): Zwangsladen mit 0 W (0 liegt im Bereich von 47247).
// Eigenverbrauch (Band um 0 W, Freigabe): 47100 = 0 (Stop) — der Wechselrichter fährt seinen eigenen Arbeitsmodus.
// Wortreihenfolge der U32-Register: das Dokument nennt sie nicht. DVhub ermittelt sie am Gerät aus 47075 (Maximum
// charging power, U32, Werkswert 3500 W, S. 61): genau eine Lesart muss 100 W … 100 kW ergeben, sonst schreibt DVhub
// nichts. Vorher prüft DVhub, dass kein fremdes Zwangsladen läuft (47100 = 0), sonst übernimmt es nicht.
//
// Bewusst NICHT geschrieben:
//   - 47086 Working mode, 47088 Grid charge cutoff SOC, 47242/47244 Netzladeleistung: Kunden-
//     und Installateureinstellungen. 47087 Charge from grid nur beim Netzladen, gesichert und zurück (siehe unten).
//   - 47075/47077 (maximale Lade-/Entladeleistung): Konfiguration, nur gelesen. 47081/47082 (Lade-/Entlade-
//     Abschaltkapazität = Min-/Max-SoC): Kundeneinstellung, H-8. Ladestrom: kein Register in A.
//     Entladesperre, Halten und Peak Shaving laufen über den Netz-Sollwert (wie Sungrow).
//   - 47084 Forced charging and discharging power (I32, „Do not store“): das Dokument beschreibt nicht, welcher Befehl
//     oder Arbeitsmodus diesen Wert nutzt — unbelegt, darum nicht geschrieben.

import { registerBatteryActuator } from '../battery-actuators.js';
import { createBatteryActuator } from './battery-core.js';
import { detectWordOrder, decode32, encode32 } from './battery-words.js';

export const HUAWEI_REG = Object.freeze({
  MAX_CHARGING_POWER: 47075,
  FORCED_PERIOD_MIN: 47083,
  CHARGE_FROM_GRID: 47087,
  FORCIBLE_CMD: 47100,
  FORCIBLE_SETTING_MODE: 47246,
  FORCIBLE_CHARGE_W: 47247,
  FORCIBLE_DISCHARGE_W: 47249,
});
export const HUAWEI_FORCIBLE = Object.freeze({ STOP: 0, CHARGE: 1, DISCHARGE: 2 });
export const HUAWEI_SETTING_DURATION = 0;

const plausibleBatteryW = (v) => v >= 100 && v <= 100000;

/** Befehl → Zwangsbefehl und Leistungsregister (rein, für Tests). */
export function huaweiCommand(cmd) {
  if (cmd.kind === 'self') return { forcible: HUAWEI_FORCIBLE.STOP };
  const p = Math.max(0, Math.round(Number(cmd.powerW) || 0));
  if (cmd.kind === 'discharge') return { forcible: HUAWEI_FORCIBLE.DISCHARGE, powerReg: HUAWEI_REG.FORCIBLE_DISCHARGE_W, powerPoint: 'huaweiForcibleDischargeW', powerW: p };
  // charge und idle (0 W)
  return { forcible: HUAWEI_FORCIBLE.CHARGE, powerReg: HUAWEI_REG.FORCIBLE_CHARGE_W, powerPoint: 'huaweiForcibleChargeW', powerW: cmd.kind === 'idle' ? 0 : p };
}

async function wordOrder(ctx) {
  if (ctx.saved.wordOrder === 'be' || ctx.saved.wordOrder === 'le') return ctx.saved.wordOrder;
  const regs = await ctx.read(HUAWEI_REG.MAX_CHARGING_POWER, 2);
  const order = detectWordOrder(regs, (r, o) => decode32(r, o), plausibleBatteryW);
  if (order) { ctx.saved.wordOrder = order; ctx.persist(); }
  return order;
}

async function writeU16(ctx, point, address, value, opts = {}) {
  await ctx.write({ point, address, words: [value & 0xffff], value, ...opts });
}

// „Charge from grid“ 47087 (U16, RW, 0 Disable · 1 Enable; Energiespeicher-Tabelle der Huawei-Doku, Seite ungeprüft). Ob Zwangsladen ohne 47087 = 1 aus dem Netz lädt,
// sagt die Huawei-Doku nicht; Plexlog (SmartLogger- und Hybrid-Treiber) und die Community (openHAB „Sveasolar
// powershifter“, Homey FusionSolar) setzen 47087 = 1 vor dem Zwangsladen. DVhub tut das nur, wenn Netzladen in DVhub
// erlaubt ist und wirklich geladen wird, sichert den Kundenwert vorher und stellt ihn bei der Freigabe zurück — nur
// solange noch DVhubs 1 drinsteht (H-8). Eigenes Tagesbudget mit 47246 (configWritesPerDay).
async function ensureChargeFromGrid(ctx) {
  if (ctx.cfg?.optimizer?.allowGridCharge !== true || ctx.saved.chargeFromGridWritten === true) return;
  const [cur] = await ctx.read(HUAWEI_REG.CHARGE_FROM_GRID, 1);
  if (cur !== 0) return; // schon an (oder unbekannter Wert): nichts schreiben
  const budget = Number(ctx.opts.configWritesPerDay);
  if (ctx.configWritesLeft(budget) < 2) {
    ctx.log('charge_from_grid_budget', { budget }, 'warn');
    return;
  }
  ctx.saved.chargeFromGrid = cur;
  ctx.intend('chargeFromGridWritten');
  ctx.countConfigWrite();
  await writeU16(ctx, 'huaweiChargeFromGrid', HUAWEI_REG.CHARGE_FROM_GRID, 1);
}

async function restoreChargeFromGrid(ctx) {
  if (ctx.saved.chargeFromGridWritten !== true) return;
  const [cur] = await ctx.read(HUAWEI_REG.CHARGE_FROM_GRID, 1);
  if (cur === 1) {
    ctx.countConfigWrite();
    await writeU16(ctx, 'huaweiChargeFromGrid', HUAWEI_REG.CHARGE_FROM_GRID, Number(ctx.saved.chargeFromGrid) || 0);
  } else {
    ctx.log('charge_from_grid_changed_by_customer', { value: cur }, 'warn');
  }
  ctx.saved.chargeFromGridWritten = false;
  ctx.persist();
}

async function restoreSettingMode(ctx) {
  if (ctx.saved.settingModeWritten !== true || !Number.isInteger(ctx.saved.settingMode)) return;
  // Nur zurück, solange noch DVhubs Wert (0) drinsteht; hat der Kunde ihn inzwischen geändert, bleibt seiner (H-8).
  const [cur] = await ctx.read(HUAWEI_REG.FORCIBLE_SETTING_MODE, 1);
  if (cur === HUAWEI_SETTING_DURATION) {
    ctx.countConfigWrite();
    await writeU16(ctx, 'huaweiForcibleSettingMode', HUAWEI_REG.FORCIBLE_SETTING_MODE, ctx.saved.settingMode);
  } else if (cur !== ctx.saved.settingMode) {
    ctx.log('setting_mode_changed_by_customer', { value: cur }, 'warn');
  }
  ctx.saved.settingModeWritten = false;
  ctx.persist();
}

export const huaweiSun2000Driver = Object.freeze({
  name: 'huawei-sun2000',
  selfNative: true,
  defaults: Object.freeze({ forcibleMinutes: 5, renewEveryMs: 60000, regulateEveryMs: 10000, configWritesPerDay: 20 }),

  // Maximale Lade-/Entladeleistung 47075/47077 (U32, W, S. 61) in der am Gerät ermittelten Wortreihenfolge.
  async limits(ctx) {
    const order = await wordOrder(ctx);
    if (!order) throw Object.assign(new Error('huawei_word_order_unknown (47075 nicht plausibel)'), { code: 'blocked' });
    const regs = await ctx.read(HUAWEI_REG.MAX_CHARGING_POWER, 4);
    return { maxChargeW: decode32(regs.slice(0, 2), order), maxDischargeW: decode32(regs.slice(2, 4), order) };
  },

  async prepare(ctx) {
    const order = await wordOrder(ctx);
    if (!order) return { ok: false, blocked: true, error: 'huawei_word_order_unknown (47075 nicht plausibel)' };
    const [forcible] = await ctx.read(HUAWEI_REG.FORCIBLE_CMD, 1);
    if (forcible !== HUAWEI_FORCIBLE.STOP) return { ok: false, blocked: true, error: `huawei_foreign_control (47100 = ${forcible})` };
    const [settingMode] = await ctx.read(HUAWEI_REG.FORCIBLE_SETTING_MODE, 1);
    if (settingMode !== HUAWEI_SETTING_DURATION) {
      const budget = Number(ctx.opts.configWritesPerDay);
      if (ctx.configWritesLeft(budget) < 2) return { ok: false, blocked: true, error: `huawei_config_write_budget (${budget}/Tag)` };
      ctx.saved.settingMode = settingMode;
      ctx.claim();
      // Merker VOR dem Write: wirkt er trotz verlorener Antwort, stellt die Freigabe 47246 sicher zurück.
      ctx.intend('settingModeWritten');
      ctx.countConfigWrite();
      await writeU16(ctx, 'huaweiForcibleSettingMode', HUAWEI_REG.FORCIBLE_SETTING_MODE, HUAWEI_SETTING_DURATION);
    }
    return { ok: true };
  },

  async apply(cmd, ctx, { prev, renew }) {
    const order = await wordOrder(ctx);
    if (!order) throw Object.assign(new Error('huawei_word_order_unknown'), { code: 'blocked' });
    const want = huaweiCommand(cmd);
    const had = prev ? huaweiCommand(prev) : null;
    if (want.forcible === HUAWEI_FORCIBLE.STOP) {
      if (had && had.forcible === HUAWEI_FORCIBLE.STOP) return; // Gerät regelt schon selbst
      await writeU16(ctx, 'huaweiForcibleCmd', HUAWEI_REG.FORCIBLE_CMD, HUAWEI_FORCIBLE.STOP);
      return;
    }
    const cmdChanged = !had || had.forcible !== want.forcible;
    if (want.forcible === HUAWEI_FORCIBLE.CHARGE && want.powerW > 0) await ensureChargeFromGrid(ctx);
    if (cmdChanged || had.powerW !== want.powerW) {
      await ctx.write({ point: want.powerPoint, address: want.powerReg, words: encode32(want.powerW, order), value: want.powerW });
    }
    const minutes = Math.max(1, Math.min(1440, Math.round(Number(ctx.opts.forcibleMinutes) || 5)));
    if (cmdChanged || renew) {
      await ctx.write({
        point: 'huaweiForcedPeriodMin', address: HUAWEI_REG.FORCED_PERIOD_MIN, words: [minutes], value: minutes, keepalive: !cmdChanged,
        // Die Dauer darf schon ablaufen: 0 < Rest ≤ geschrieben.
        verify: (regs) => regs[0] > 0 && regs[0] <= minutes,
      });
    }
    // Befehl nach Leistung und Dauer — auch bei geänderter Leistung neu, damit das Gerät sie sicher übernimmt.
    await writeU16(ctx, 'huaweiForcibleCmd', HUAWEI_REG.FORCIBLE_CMD, want.forcible, { keepalive: !cmdChanged });
  },

  // Noch DVhubs Betrieb? 47100 ≠ 0: ein Zwangsbefehl läuft (von DVhub — ein Zwangsbefehl aus der App ist am Register
  // nicht zu unterscheiden). 47100 = 0, obwohl DVhub zuletzt laden/entladen ließ (oder nach einem Neustart): die Dauer
  // ist abgelaufen, das Gerät fährt wieder den Arbeitsmodus des Kunden.
  async inspect(ctx, { cmd }) {
    const [forcible] = await ctx.read(HUAWEI_REG.FORCIBLE_CMD, 1);
    if (forcible !== HUAWEI_FORCIBLE.STOP) return 'ours';
    return cmd && cmd.kind === 'self' ? 'ours' : 'neutral';
  },

  // Selbst zurückgefallen (oder Eintritt abgebrochen): nur den von DVhub geänderten Einstellmodus 47246 zurück.
  async cleanup(ctx) {
    await restoreSettingMode(ctx);
    await restoreChargeFromGrid(ctx);
  },

  // Freigabe (auch die eine Rücknahme im Not-Halt): Zwangsbefehl Stop, danach ein von DVhub geänderter Einstellmodus
  // 47246 genau zurück. Nichts sonst (H-8).
  async release(ctx) {
    await writeU16(ctx, 'huaweiForcibleCmd', HUAWEI_REG.FORCIBLE_CMD, HUAWEI_FORCIBLE.STOP);
    await restoreSettingMode(ctx);
    await restoreChargeFromGrid(ctx);
  },
});

export function createHuaweiSun2000Actuator(deps) {
  return createBatteryActuator({ name: huaweiSun2000Driver.name, deps, driver: huaweiSun2000Driver });
}

registerBatteryActuator('huawei-sun2000', createHuaweiSun2000Actuator);
