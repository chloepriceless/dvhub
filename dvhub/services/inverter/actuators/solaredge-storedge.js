// services/inverter/actuators/solaredge-storedge.js — Akku-Steuerung SolarEdge StorEdge (Beta, am Gerät ungeprüft).
//
// Quelle (einzige): SolarEdge „Technical Note – Power Control Protocol for SolarEdge Inverters“, Version 1.3,
// Nov. 2017, Abschnitt „StorEdge Control and Status Block“ (S. 16–18), „Battery Status and Information Block“
// (S. 19–20) und „Appendix B – Configuration of the Storage Control for Remote Control mode“ (S. 26). Das Original
// liegt hinter einer Cloudflare-Prüfung (https://knowledge-center.solaredge.com/sites/kc/files/
// application_note_power_control_configuration.pdf); gelesen wurde die unveränderte SolarEdge-PDF (Autor „SolarEdge
// Ltd.“, erstellt 05.11.2017) aus https://github.com/nmakel/solaredge_modbus/tree/master/documents.
//
// Vorbedingungen (gelesen; DVhub schreibt sie nie):
//   0xF142 AdvancedPwrControlEn = 1 und 0xF104 ReactivePwrConfig = 4 (S. 16: „To enable StorEdge control …“, Commit
//   0xF100) — macht der Installateur. 0xE000 Export Control Mode = 0: Remote Control verlangt laut Appendix B
//   ausgeschaltete Export-Konfiguration; DVhub schaltet eine Einspeisebegrenzung im Gerät NIE ab und übernimmt dann
//   nicht. 0xE004 ≠ 4: steht das Gerät schon auf Remote Control, regelt jemand anderes — DVhub übernimmt nicht.
// Eintritt (Konfiguration, persistent → je Tag gezählt, höchstens configWritesPerDay):
//   0xE00A Storage Charge/Discharge Default Mode := 7 „Maximize self-consumption“, wenn der Kunde Eigenverbrauch
//   (E004 = 1) fuhr, sonst 1 „Charge excess PV power only“ (Empfehlung Appendix B) — das ist der Rückfall des Geräts,
//   wenn DVhub keine Befehle mehr schickt („default fallback mode in case of communication interruption“).
//   0xE004 Storage Control Mode := 4 „Remote Control“. Beide vorher gesichert, bei der Freigabe genau zurück.
// Befehle (S. 17–18; „Remote Control Command Timeout … When expired, it reverts to the default mode“):
//   0xE00B Command Timeout (Uint32, s) — DVhub 60 s, erneuert alle 20 s („can be renewed at each write cycle“)
//   0xE00E Charge Limit / 0xE010 Discharge Limit (Float32, W) — Leistung des Befehls
//   0xE00D Command Mode: 0 Off (Akku steht) · 2 Charge from PV first · 3 Charge from PV+AC (Netzladen; nur mit
//   0xE005 AC Charge Policy = 1) · 4 Maximize export (Akku entlädt auch ins Netz) · 5 Discharge to meet loads
//   (kein Akku-Export) · 7 Maximize self-consumption (Band um 0 W = Eigenverbrauch des Geräts).
//   Reihenfolge: Timeout, Leistungsgrenze, Modus (die Grenze vor dem Modus, damit kein Modus kurz mit der alten Grenze
//   läuft).
// Wortreihenfolge der 32-bit-Register: das Dokument nennt sie nicht. DVhub ermittelt sie am Gerät aus 0xE144 (Battery 1
// Max Charge Continues Power, Float32): genau eine Lesart muss 100 W … 100 kW ergeben, sonst schreibt DVhub nichts.
//
// Bewusst NICHT geschrieben:
//   - 0xE005 AC Charge Policy, 0xE006 AC Charge Limit, 0xE008 Backup Reserved: Kundeneinstellung. Ohne Policy 1 lädt
//     DVhub nur aus PV (Modus 2), Netzladen gibt es dann nicht (Meldung ac_charge_policy_off).
//   - 0xE000–0xE002 Export Control: nie (siehe oben).
//   - Min-SoC: kein Register (0xE008 gilt nur Backup-Geräten). Ladestrom: kein Register in A. Entladegrenze außerhalb
//     eines Befehls: 0xE010 wirkt nur im Remote-Befehl — Entladesperre, Halten und Peak Shaving laufen über den
//     Netz-Sollwert (wie Sungrow).
//   - 0xF142/0xF104/0xF100: Installateur.

import { registerBatteryActuator } from '../battery-actuators.js';
import { decodeSunspecFloat32, encodeSunspecFloat32 } from '../sunspec.js';
import { createBatteryActuator } from './battery-core.js';
import { detectWordOrder, decode32, encode32 } from './battery-words.js';

export const SE_REG = Object.freeze({
  ADVANCED_PWR_CONTROL_EN: 0xf142,
  REACTIVE_PWR_CONFIG: 0xf104,
  EXPORT_CONTROL_MODE: 0xe000,
  STORAGE_CONTROL_MODE: 0xe004,
  AC_CHARGE_POLICY: 0xe005,
  DEFAULT_MODE: 0xe00a,
  COMMAND_TIMEOUT: 0xe00b,
  COMMAND_MODE: 0xe00d,
  CHARGE_LIMIT: 0xe00e,
  DISCHARGE_LIMIT: 0xe010,
  BATTERY1_MAX_CHARGE: 0xe144,
});
export const SE_CONTROL_MODE = Object.freeze({ DISABLED: 0, MSC: 1, TOU: 2, BACKUP: 3, REMOTE: 4 });
export const SE_CMD_MODE = Object.freeze({ OFF: 0, PV_EXCESS: 1, PV_FIRST: 2, PV_AC: 3, MAX_EXPORT: 4, LOAD: 5, MSC: 7 });

const decodeFloat = (regs, order) => decodeSunspecFloat32(regs, order);
const plausibleBatteryW = (v) => v >= 100 && v <= 100000;
const near = (a, b, tol) => a != null && Math.abs(Number(a) - Number(b)) <= tol;

/** Befehl → Modus und Leistungsregister (rein, für Tests). */
export function solaredgeCommand(cmd, { acChargeAllowed }) {
  if (cmd.kind === 'self') return { mode: SE_CMD_MODE.MSC };
  if (cmd.kind === 'idle') return { mode: SE_CMD_MODE.OFF };
  const p = Math.max(0, Math.round(Number(cmd.powerW) || 0));
  if (cmd.kind === 'charge') {
    return { mode: cmd.gridCharge && acChargeAllowed ? SE_CMD_MODE.PV_AC : SE_CMD_MODE.PV_FIRST, limitReg: SE_REG.CHARGE_LIMIT, limitPoint: 'solaredgeChargeLimitW', limitW: p };
  }
  return { mode: cmd.toGrid ? SE_CMD_MODE.MAX_EXPORT : SE_CMD_MODE.LOAD, limitReg: SE_REG.DISCHARGE_LIMIT, limitPoint: 'solaredgeDischargeLimitW', limitW: p };
}

async function wordOrder(ctx) {
  if (ctx.saved.wordOrder === 'be' || ctx.saved.wordOrder === 'le') return ctx.saved.wordOrder;
  const regs = await ctx.read(SE_REG.BATTERY1_MAX_CHARGE, 2);
  const order = detectWordOrder(regs, decodeFloat, plausibleBatteryW);
  if (order) { ctx.saved.wordOrder = order; ctx.persist(); }
  return order;
}

async function readU32(ctx, address, order) {
  return decode32(await ctx.read(address, 2), order);
}

async function writeU16(ctx, point, address, value, opts = {}) {
  await ctx.write({ point, address, words: [value & 0xffff], value, ...opts });
}

export const solaredgeStoredgeDriver = Object.freeze({
  name: 'solaredge-storedge',
  selfNative: true,
  defaults: Object.freeze({ commandTimeoutS: 60, renewEveryMs: 20000, regulateEveryMs: 10000, configWritesPerDay: 20 }),

  // Lade-/Entladegrenze des Akkus 1 (0xE144/0xE146 „Max Charge/Discharge Continues Power“, Float32, S. 20) in der am
  // Gerät ermittelten Wortreihenfolge.
  async limits(ctx) {
    const order = await wordOrder(ctx);
    if (!order) throw Object.assign(new Error('solaredge_word_order_unknown (0xE144 nicht plausibel)'), { code: 'blocked' });
    const regs = await ctx.read(SE_REG.BATTERY1_MAX_CHARGE, 4);
    return { maxChargeW: decodeFloat(regs.slice(0, 2), order), maxDischargeW: decodeFloat(regs.slice(2, 4), order) };
  },

  async prepare(ctx) {
    const order = await wordOrder(ctx);
    if (!order) return { ok: false, blocked: true, error: 'solaredge_word_order_unknown (0xE144 nicht plausibel)' };
    const adv = await readU32(ctx, SE_REG.ADVANCED_PWR_CONTROL_EN, order);
    const react = await readU32(ctx, SE_REG.REACTIVE_PWR_CONFIG, order);
    if (adv !== 1 || react !== 4) {
      return { ok: false, blocked: true, error: `solaredge_power_control_not_enabled (F142 = ${adv}, F104 = ${react})` };
    }
    const [exportMode] = await ctx.read(SE_REG.EXPORT_CONTROL_MODE, 1);
    if (exportMode !== 0) return { ok: false, blocked: true, error: `solaredge_export_control_active (E000 = ${exportMode})` };
    const [ctrlMode] = await ctx.read(SE_REG.STORAGE_CONTROL_MODE, 1);
    if (ctrlMode === SE_CONTROL_MODE.REMOTE) return { ok: false, blocked: true, error: 'solaredge_foreign_control (E004 = 4)' };
    const [defaultMode] = await ctx.read(SE_REG.DEFAULT_MODE, 1);
    const [acPolicy] = await ctx.read(SE_REG.AC_CHARGE_POLICY, 1);
    const budget = Number(ctx.opts.configWritesPerDay);
    if (ctx.configWritesLeft(budget) < 2) return { ok: false, blocked: true, error: `solaredge_config_write_budget (${budget}/Tag)` };
    ctx.saved.storageControlMode = ctrlMode;
    ctx.saved.defaultMode = defaultMode;
    ctx.saved.acChargePolicy = acPolicy;
    const fallback = ctrlMode === SE_CONTROL_MODE.MSC ? SE_CMD_MODE.MSC : SE_CMD_MODE.PV_EXCESS;
    ctx.saved.defaultModeSet = fallback;
    ctx.claim(); // Besitz vor dem ersten Write: bricht der Eintritt ab, stellt die Freigabe trotzdem zurück
    // Merker VOR dem Write (der Write kann wirken, auch wenn die Antwort verloren geht): die Freigabe stellt dann
    // sicher zurück — den gesicherten Wert erneut zu schreiben schadet nicht.
    if (defaultMode !== fallback) {
      ctx.intend('defaultModeWritten');
      ctx.countConfigWrite();
      await writeU16(ctx, 'solaredgeDefaultMode', SE_REG.DEFAULT_MODE, fallback);
    }
    ctx.intend('storageControlModeWritten');
    ctx.countConfigWrite();
    await writeU16(ctx, 'solaredgeStorageControlMode', SE_REG.STORAGE_CONTROL_MODE, SE_CONTROL_MODE.REMOTE);
    if (acPolicy !== 1) ctx.log('ac_charge_policy_off', { acChargePolicy: acPolicy }, 'warn');
    return { ok: true };
  },

  async apply(cmd, ctx, { prev, renew }) {
    const order = await wordOrder(ctx);
    if (!order) throw Object.assign(new Error('solaredge_word_order_unknown'), { code: 'blocked' });
    const want = solaredgeCommand(cmd, { acChargeAllowed: ctx.saved.acChargePolicy === 1 });
    const had = prev ? solaredgeCommand(prev, { acChargeAllowed: ctx.saved.acChargePolicy === 1 }) : null;
    const modeChanged = !had || had.mode !== want.mode;
    const timeoutS = Math.max(10, Math.min(86400, Math.round(Number(ctx.opts.commandTimeoutS) || 60)));
    if (renew || modeChanged) {
      await ctx.write({
        point: 'solaredgeCommandTimeoutS', address: SE_REG.COMMAND_TIMEOUT, words: encode32(timeoutS, order), value: timeoutS,
        keepalive: !modeChanged,
        // Der Zähler darf schon laufen: 0 < Rest ≤ geschrieben.
        verify: (regs) => { const v = decode32(regs, order); return v > 0 && v <= timeoutS; },
      });
    }
    if (want.limitReg != null && (modeChanged || had.limitW !== want.limitW)) {
      await ctx.write({
        point: want.limitPoint, address: want.limitReg, words: encodeSunspecFloat32(want.limitW, order), value: want.limitW,
        verify: (regs) => near(decodeFloat(regs, order), want.limitW, 0.5),
      });
    }
    if (renew || modeChanged) await writeU16(ctx, 'solaredgeCommandMode', SE_REG.COMMAND_MODE, want.mode, { keepalive: !modeChanged });
  },

  // Noch DVhubs Betrieb? Nur wenn 0xE004 wirklich auf Remote Control steht. Ist der Eintritt nicht bis dahin gekommen,
  // steht das Gerät im Betrieb des Kunden ('neutral'). Hat der Kunde/Installateur nach dem Eintritt umgestellt (App,
  // SetApp), 'foreign' — der Akku-Betrieb wird dann nicht zurückgeschrieben (H-8). Nach Ablauf des Zeitlimits bleibt
  // das Gerät auf Remote und fährt 0xE00A: weiter DVhubs Betrieb.
  async inspect(ctx) {
    const [ctrlMode] = await ctx.read(SE_REG.STORAGE_CONTROL_MODE, 1);
    if (ctrlMode === SE_CONTROL_MODE.REMOTE) return 'ours';
    return ctx.saved.storageControlModeWritten === true ? 'foreign' : 'neutral';
  },

  // Nicht (mehr) in DVhubs Betrieb: nur den Rückfallmodus 0xE00A zurück — ihn hat DVhub selbst gesetzt (H-8 erlaubt
  // das Zurückstellen eigener Werte); Steuermodus und Befehl bleiben, wie sie sind.
  async cleanup(ctx) {
    await restoreDefaultMode(ctx);
  },

  // Freigabe (auch die eine Rücknahme im Not-Halt und der Abbruch des Eintritts): steht das Gerät auf Remote, den
  // Befehl auf Eigenverbrauch (7); dann 0xE004 und 0xE00A genau auf die gesicherten Kundenwerte — nur, was DVhub
  // geschrieben hat (H-8).
  async release(ctx) {
    const saved = ctx.saved;
    if (saved.storageControlModeWritten === true) {
      const [ctrlMode] = await ctx.read(SE_REG.STORAGE_CONTROL_MODE, 1);
      if (ctrlMode === SE_CONTROL_MODE.REMOTE) await writeU16(ctx, 'solaredgeCommandMode', SE_REG.COMMAND_MODE, SE_CMD_MODE.MSC);
      // Nur DVhubs eigenen Wert (4) zurückstellen; ein anderer Wert stammt vom Kunden/Installateur (H-8).
      if (ctrlMode === SE_CONTROL_MODE.REMOTE && Number.isInteger(saved.storageControlMode) && saved.storageControlMode !== SE_CONTROL_MODE.REMOTE) {
        ctx.countConfigWrite();
        await writeU16(ctx, 'solaredgeStorageControlMode', SE_REG.STORAGE_CONTROL_MODE, saved.storageControlMode);
      }
      saved.storageControlModeWritten = false;
      ctx.persist();
    }
    await restoreDefaultMode(ctx);
  },
});

async function restoreDefaultMode(ctx) {
  const saved = ctx.saved;
  if (saved.defaultModeWritten !== true || !Number.isInteger(saved.defaultMode)) return;
  // Nur zurück, solange noch DVhubs Rückfallwert drinsteht; hat der Kunde ihn inzwischen geändert, bleibt seiner (H-8).
  const [cur] = await ctx.read(SE_REG.DEFAULT_MODE, 1);
  if (cur === saved.defaultModeSet) {
    ctx.countConfigWrite();
    await writeU16(ctx, 'solaredgeDefaultMode', SE_REG.DEFAULT_MODE, saved.defaultMode);
  } else if (cur !== saved.defaultMode) {
    ctx.log('default_mode_changed_by_customer', { value: cur }, 'warn');
  }
  saved.defaultModeWritten = false;
  ctx.persist();
}

export function createSolaredgeStoredgeActuator(deps) {
  return createBatteryActuator({ name: solaredgeStoredgeDriver.name, deps, driver: solaredgeStoredgeDriver });
}

registerBatteryActuator('solaredge-storedge', createSolaredgeStoredgeActuator);
