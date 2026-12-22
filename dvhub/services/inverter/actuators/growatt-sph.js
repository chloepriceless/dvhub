// services/inverter/actuators/growatt-sph.js — Akku-Steuerung Growatt SPH (Speicher-Block 1000+) über die
// Prioritäts-Zeitfenster des offiziellen Growatt-Protokolls: EINGESCHRÄNKTE Steuerung (Beta, am Gerät ungeprüft).
//
// Quelle: Growatt „Inverter Modbus RTU Protocol II“ V1.24 (Growatt New Energy), Spiegel
// https://github.com/johanmeijer/grott/raw/master/documentatie/Growatt-Inverter-Modbus-RTU-Protocol-II-V1-24-English-new.pdf
// Holding-Register (FC 03 lesen, FC 06/16 schreiben, S. 6/7), Speicher-Block S. 29–33:
//   1044  Priority (R, nur lesbar): 0 Load first (Standard), 1 Battery first, 2 Grid first
//   1070  Grid First Discharge Power Rate 0–100 %      1071  Grid First Stop Discharge SoC 0–100 %
//   1080/1081/1082  Grid First Start/Stop Time 1 (High-Byte Stunde, Low-Byte Minute) / Enable 0|1
//   1083–1088  Grid-First-Fenster 2 und 3
//   1090  Bat First Charge Power Rate 0–100 %          1091  Bat First Stop Charge SoC 0–100 %
//   1092  AC charge (Netzladen) bei Bat First, Enable 1 / Disable 0
//   1100/1101/1102  Bat First Start/Stop Time 1 / Enable    1103–1108  Bat-First-Fenster 2 und 3
//   1017–1034  Fenster 4–6 (nur SPH4–11K)
//
// Was die Doku hergibt und was nicht: Die Betriebsart (1044) ist nur lesbar; geschaltet wird über Zeitfenster.
// Es gibt keinen Leistungs-Sollwert in W und keinen Watchdog; die Bezugsgröße der Prozentwerte nennt die Doku nicht
// (DVhub rechnet gegen die eingestellte Lade-/Entladeleistung, optimizer.maxChargeW/maxDischargeW). Daraus folgt:
//   • Netzladen (Sollwert > +bandW): Battery First, ganztägiges Fenster 1 (00:00–23:59), AC charge an, Laderate in
//     10-%-Schritten, Stop-SoC = chargeStopSocPct (Standard 100).
//   • Entladen ins Netz (Sollwert < −bandW): Grid First, ganztägiges Fenster 1, Entladerate in 10-%-Schritten,
//     Stop-SoC = Entlade-Boden (optimizer.hardFloorSocPct bzw. minSocPct-Sollwert).
//   • sonst: Load First (= Eigenverbrauch, Fenster aus) — der Wechselrichter regelt selbst.
//   • „Akku halten“ (EOS, Netz deckt die Last, Akku ruht) ist mit diesen Registern nicht belegt → Eigenverbrauch.
//   DVhub regelt den Netzpunkt NICHT im Sekundentakt: die Register sind dauerhafte Einstellungen (vermutlich EEPROM).
//   Eine Betriebsart bleibt mindestens minModeDwellMs (Standard 10 min), Raten nur bei ≥ 20 %-Punkten Änderung.
//
// H-8 / Kundenwerte: DVhub übernimmt nur, wenn KEIN Prioritäts-Fenster des Kunden aktiv ist (sonst blockiert —
// überlappende Fenster lehnt der WR ab, und Kundenpläne überschreibt DVhub nicht). Vor dem ersten Write sichert DVhub
// Fenster 1 beider Listen und die Raten/SoC-Grenzen, bei der Freigabe stellt es genau sie zurück (im Not-Halt erst
// die Fenster aus, die Werte danach). Ohne Watchdog im Gerät muss die Sicherung einen Neustart überstehen
// (deps.statePath) — ohne statePath tritt der Aktuator nicht ein.

import { registerBatteryActuator } from '../battery-actuators.js';
import { createBatteryActuator } from './battery-core.js';

export const GROWATT_REG = Object.freeze({
  FREQ_INPUT: 37,
  GRID_PARAMS: 1070, GRID_SLOT1: 1080, GRID_SLOT1_EN: 1082, GRID_SLOT2_EN: 1085, GRID_SLOT3_EN: 1088,
  BAT_PARAMS: 1090, BAT_SLOT1: 1100, BAT_SLOT1_EN: 1102, BAT_SLOT2_EN: 1105, BAT_SLOT3_EN: 1108,
  SLOTS_4_6: 1017,
});
export const WHOLE_DAY = Object.freeze([0x0000, (23 << 8) | 59]);


const clamp = (v, a, b) => Math.max(a, Math.min(b, v));
const fin = (v) => v != null && Number.isFinite(Number(v));
const rate10 = (w, max) => clamp(Math.round((w / max) * 10) * 10, 10, 100);

/** Aktive Fenster (Enable ≠ 0) aus dem Gerät; Fenster 4–6 nur, wenn das Gerät sie kennt. */
async function readSlots(io) {
  const grid = await io.read(3, GROWATT_REG.GRID_SLOT1, 9); // 1080–1088
  const bat = await io.read(3, GROWATT_REG.BAT_SLOT1, 9);   // 1100–1108
  let extra = null;
  try { extra = await io.read(3, GROWATT_REG.SLOTS_4_6, 18); } catch (e) {
    if (!/exception [12]\b/.test(String(e?.message))) throw e;
  }
  return { grid, bat, extra };
}

export function createGrowattSphDriver() {
  let holdLogged = false;

  async function readAll(io) {
    const s = await readSlots(io);
    const gridParams = await io.read(3, GROWATT_REG.GRID_PARAMS, 2);
    const batParams = await io.read(3, GROWATT_REG.BAT_PARAMS, 3);
    return { ...s, gridParams, batParams };
  }
  // Fenster-Enable je Liste: 1–3 aus den 9er-Blöcken (Offset 2/5/8), 4–6 aus 1017–1034 (bat 1019/1022/1025 →
  // Offset 2/5/8, grid 1028/1031/1034 → Offset 11/14/17).
  const enables = (a) => [a.grid[2], a.grid[5], a.grid[8], a.bat[2], a.bat[5], a.bat[8], ...(a.extra ? [a.extra[2], a.extra[5], a.extra[8], a.extra[11], a.extra[14], a.extra[17]] : [])];

  // Je Liste die zuletzt von DVhub geschriebenen Raten im Befehl mitführen (übersteht Neustarts über den Store):
  // cleanup stellt nur zurück, was noch genau so steht — in BEIDEN Listen, auch nach einem Wechsel der Betriebsart.
  const paramsOf = (cmd) => (cmd.mode === 'batFirst' ? [cmd.ratePct, cmd.stopSocPct, 1] : [cmd.ratePct, cmd.stopSocPct]);
  // wrote[mode] = Liste aller Werte, die DVhub (vielleicht) in diese Liste geschrieben hat — auch aus Versuchen, deren
  // Bestätigung verloren ging (Gegenprüfung f7163cde P1). Keine Grenze: sonst fiele der Wert heraus, der noch im Gerät
  // steht (Gegenprüfung 7929534d). Alte Stores führen einen einzelnen Wert.
  const wroteList = (v) => (Array.isArray(v) ? (Array.isArray(v[0]) ? v : [v]) : []);
  const addWrote = (wrote, mode, params) => {
    const list = wroteList(wrote?.[mode]).filter((p) => !(p.length === params.length && p.every((x, i) => x === params[i])));
    return { ...(wrote || {}), [mode]: [...list, params] }; // ohne Grenze: nur ~10 Raten × wenige SoC-Werte möglich
  };
  async function writeMode(io, cmd, prev = null) {
    cmd.wrote = addWrote(prev?.wrote, cmd.mode, paramsOf(cmd));
    if (cmd.mode === 'batFirst') {
      await io.write('growattBatFirstParams', { fc: 16, address: GROWATT_REG.BAT_PARAMS, words: [cmd.ratePct, cmd.stopSocPct, 1] });
      await io.write('growattBatFirstSlot', { fc: 16, address: GROWATT_REG.BAT_SLOT1, words: [...WHOLE_DAY, 1] });
    } else {
      await io.write('growattGridFirstParams', { fc: 16, address: GROWATT_REG.GRID_PARAMS, words: [cmd.ratePct, cmd.stopSocPct] });
      await io.write('growattGridFirstSlot', { fc: 16, address: GROWATT_REG.GRID_SLOT1, words: [...WHOLE_DAY, 1] });
    }
  }
  // Fenster 1 aus: Start, Stopp und Enable zusammen per FC 16, die Zeiten unverändert so, wie sie am Gerät stehen.
  // Einzel-Writes auf das Enable-Register (1102/1082) nehmen manche SPH-Firmwares nicht an; evcc schreibt 1100–1102
  // deshalb immer als Block (docs.evcc.io „Growatt Hybrid Inverter“: 0, 5947, 0 per write multiple).
  const disable = async (io, mode, extra = {}) => {
    const bat = mode === 'batFirst';
    const address = bat ? GROWATT_REG.BAT_SLOT1 : GROWATT_REG.GRID_SLOT1;
    const [start, stop] = await io.read(3, address, 2);
    return io.write(bat ? 'growattBatFirstEnable' : 'growattGridFirstEnable', { fc: 16, address, words: [start, stop, 0], ...extra });
  };

  async function restore(io, saved) {
    if (!saved) return;
    const now = await readAll(io);
    const blocks = [
      ['growattGridFirstParams', GROWATT_REG.GRID_PARAMS, saved.gridParams, now.gridParams],
      ['growattGridFirstSlot', GROWATT_REG.GRID_SLOT1, saved.gridSlot, now.grid.slice(0, 3)],
      ['growattBatFirstParams', GROWATT_REG.BAT_PARAMS, saved.batParams, now.batParams],
      ['growattBatFirstSlot', GROWATT_REG.BAT_SLOT1, saved.batSlot, now.bat.slice(0, 3)],
    ];
    for (const [point, address, want, have] of blocks) {
      if (!Array.isArray(want)) continue;
      if (want.every((w, i) => w === have[i])) continue; // nur Abweichendes schreiben (Schreiblast)
      await io.write(point, { fc: 16, address, words: want, kind: 'restore', action: 'autoRestore' });
    }
  }

  // Gerät ist selbst aus DVhubs Fenster gefallen (App, Cloud, Neustart): nur zurückstellen, was noch genau so steht,
  // wie DVhub es geschrieben hat (H-8) — eine Änderung des Kunden bleibt.
  async function cleanup(io, saved, cmd) {
    if (!saved || !(cmd?.mode || cmd?.wrote)) return;
    const now = await readAll(io);
    const wrote = cmd.wrote || { [cmd.mode]: paramsOf(cmd) };
    const blocks = [];
    for (const mode of ['batFirst', 'gridFirst']) {
      const mine = wroteList(wrote[mode]);
      if (!mine.length) continue;
      const bat = mode === 'batFirst';
      const haveParams = bat ? now.batParams : now.gridParams;
      const haveSlot = (bat ? now.bat : now.grid).slice(0, 3);
      if (mine.some((p) => p.every((w, i) => w === haveParams[i]))) {
        blocks.push([bat ? 'growattBatFirstParams' : 'growattGridFirstParams', bat ? GROWATT_REG.BAT_PARAMS : GROWATT_REG.GRID_PARAMS, bat ? saved.batParams : saved.gridParams, haveParams]);
      }
      if (haveSlot[0] === WHOLE_DAY[0] && haveSlot[1] === WHOLE_DAY[1] && haveSlot[2] === 0) {
        blocks.push([bat ? 'growattBatFirstSlot' : 'growattGridFirstSlot', bat ? GROWATT_REG.BAT_SLOT1 : GROWATT_REG.GRID_SLOT1, bat ? saved.batSlot : saved.gridSlot, haveSlot]);
      }
    }
    for (const [point, address, want, have] of blocks) {
      if (!Array.isArray(want) || want.every((w, i) => w === have[i])) continue;
      await io.write(point, { fc: 16, address, words: want, kind: 'restore', action: 'autoRestore' });
    }
  }

  return {
    label: 'Growatt SPH',
    defaults: { minModeDwellMs: 10 * 60 * 1000, chargeStopSocPct: 100, regulateEveryMs: 30000 },
    async readInfo(io) {
      const [f] = await io.read(4, GROWATT_REG.FREQ_INPUT, 1);
      const hz = f / 100;
      if (f !== 0 && !((hz >= 47 && hz <= 53) || (hz >= 57 && hz <= 63))) {
        const e = new Error(`Growatt SPH: Netzfrequenz ${hz} Hz (Input 37) unplausibel — vermutlich kein Growatt SPH, DVhub schreibt nichts.`);
        e.code = 'device_not_supported';
        throw e;
      }
      if (f === 0) throw new Error('Growatt SPH: keine Netzfrequenz (Input 37 = 0) — Gerät im Stillstand?');
      return { freqHz: hz, ratedW: null };
    },
    async probe(io, { cfg }) {
      if (io.persistent !== true) {
        return { ok: false, error: 'no_persistence', text: 'Growatt SPH: ohne gespeicherte Sicherung (kein Watchdog im Gerät) tritt DVhub nicht ein.' };
      }
      let a;
      try { a = await readAll(io); } catch (e) {
        if (/exception [12]\b/.test(String(e?.message))) {
          return { ok: false, error: 'storage_block_unsupported', text: 'Growatt: Register 1070–1108 fehlen — kein SPH-Speicher-Block (MIN/MOD-XH haben andere Register).' };
        }
        return { ok: false, readError: true, error: `read_slots: ${e?.message || e}` };
      }
      if (enables(a).some((x) => x !== 0)) {
        return { ok: false, error: 'customer_time_slots_active', text: 'Growatt: am Gerät ist ein Prioritäts-Zeitfenster (Battery/Grid First) aktiv — DVhub überschreibt keine Kundenpläne. Fenster am Gerät abschalten, dann übernimmt DVhub.' };
      }
      void cfg;
      return {
        ok: true, info: { ratedW: null },
        saved: { gridParams: a.gridParams, gridSlot: a.grid.slice(0, 3), batParams: a.batParams, batSlot: a.bat.slice(0, 3) },
      };
    },
    decide({ setpointW: s, tel, lim, opts, target, prev, sinceCmdMs, sinceReleaseMs, log }) {
      const dwell = Number(opts.minModeDwellMs) || 0;
      const keep = (want) => {
        if (prev && (want.kind === 'self' || want.mode !== prev.mode) && sinceCmdMs < dwell && want.urgent !== true) return prev;
        if (!prev && want.kind !== 'self' && sinceReleaseMs < dwell) return { kind: 'self', reason: 'dwell' };
        return want;
      };
      if (target.noGridCharge) {
        if (!holdLogged) { holdLogged = true; log?.('growatt_hold_not_supported', { text: 'Growatt SPH: „Akku halten“ ist mit den Registern der Doku nicht belegt — der Wechselrichter bleibt im Eigenverbrauch.' }); }
        return keep({ kind: 'self', reason: 'hold_not_supported', urgent: true });
      }
      const haveLoad = fin(tel?.loadW) && fin(tel?.pvW);
      if (s > opts.bandW) {
        if (target.noCharge) return keep({ kind: 'self', reason: 'charge_blocked', urgent: true });
        if (!(Number(lim.maxChargeW) > 0)) return keep({ kind: 'self', reason: 'power_limit_unknown', urgent: true });
        const need = haveLoad ? s - (Number(tel.loadW) - Number(tel.pvW)) : s;
        if (need < opts.minPowerW) return keep({ kind: 'self', reason: 'pv_covers' });
        return keep({ kind: 'mode', mode: 'batFirst', ratePct: rate10(Math.min(need, lim.maxChargeW), lim.maxChargeW), stopSocPct: clamp(Math.round(Number(opts.chargeStopSocPct) || 100), 10, 100) });
      }
      if (s < -opts.bandW) {
        if (!(Number(lim.maxDischargeW) > 0)) return keep({ kind: 'self', reason: 'power_limit_unknown', urgent: true });
        const floor = clamp(Math.ceil(Number(lim.floorSocPct) || 0), 0, 100);
        if (fin(tel?.socPct) && Number(tel.socPct) <= floor) return keep({ kind: 'self', reason: 'discharge_floor', urgent: true });
        if (target.dischargeLoadOnly) return keep({ kind: 'self', reason: 'discharge_load_only', urgent: true });
        const need = haveLoad ? (Number(tel.loadW) - Number(tel.pvW)) - s : -s;
        if (need < opts.minPowerW) return keep({ kind: 'self', reason: 'pv_exports' });
        return keep({ kind: 'mode', mode: 'gridFirst', ratePct: rate10(Math.min(need, lim.maxDischargeW), lim.maxDischargeW), stopSocPct: floor });
      }
      // Sollwert im Band: kein Netzladen mehr gewollt — Battery First sofort beenden, nicht erst nach der Haltezeit.
      return keep({ kind: 'self', reason: 'band', urgent: prev?.mode === 'batFirst' });
    },
    changeDue(next, prev, { opts, sinceMs }) {
      if (!prev || prev.mode !== next.mode) return true;
      if (prev.stopSocPct !== next.stopSocPct) return true;
      if (Math.abs(prev.ratePct - next.ratePct) < 20) return false; // Schwankungen um eine Stufe: Schreiblast schonen
      // Deutlich weniger Leistung sofort (Netzanschluss- und Peak-Shaving-Decke senken den Sollwert); mehr gedrosselt.
      if (next.ratePct < prev.ratePct) return true;
      return sinceMs >= (Number(opts.minModeDwellMs) || 0);
    },
    // Vor jedem Schreibversuch: was gleich geschrieben wird, gilt schon als „vielleicht geschrieben“ (Kern speichert es).
    noteAttempt(known, cmd) {
      return { ...(known || {}), wrote: addWrote(known?.wrote, cmd.mode, paramsOf(cmd)) };
    },
    async enter(io, cmd, ctx = {}) {
      await writeMode(io, cmd, ctx.lastKnown ?? null);
    },
    async update(io, cmd, prev, ctx = {}) {
      const other = cmd.mode === 'batFirst' ? 'gridFirst' : 'batFirst';
      // Vorher DVhubs Fenster der anderen Liste aus. Ist der vorige Befehl unbekannt (abgebrochener Wechsel), nur wenn
      // DVhub dort geschrieben hat und Fenster 1 noch genau DVhubs Muster zeigt — ein Fenster des Kunden bleibt, die
      // Prüfung danach meldet es als fremd (Gegenprüfung 394b3f40 P3). Die Schreib-Historie (wrote) des letzten
      // bestätigten Befehls geht dabei nicht verloren (P2).
      const known = ctx.lastKnown ?? prev ?? null; // enthält auch den gerade laufenden Versuch
      if (prev && prev.mode !== cmd.mode) await disable(io, other);
      else if (!prev && (!known || known.wrote?.[other])) {
        const slot = await io.read(3, other === 'batFirst' ? GROWATT_REG.BAT_SLOT1 : GROWATT_REG.GRID_SLOT1, 3);
        if (slot[0] === WHOLE_DAY[0] && slot[1] === WHOLE_DAY[1] && slot[2] !== 0) await disable(io, other);
      }
      await writeMode(io, cmd, known);
      return { written: true };
    },
    async exit(io, { halt, saved }) {
      const cmd = io.lastCommand?.();
      const known = io.lastKnownCommand?.() ?? cmd; // trägt die Schreib-Historie (wrote) beider Listen
      const modes = cmd?.mode ? [cmd.mode] : ['batFirst', 'gridFirst']; // nach Neustart: beide (waren vorher aus)
      for (const m of modes) await disable(io, m, { kind: 'neutralize', action: 'haltNeutralize' });
      // Zurück nur, was noch genau DVhubs Werte trägt (H-8) — auch nach einem langen Not-Halt, in dem der Kunde ein
      // eigenes Fenster eingerichtet haben kann, und nicht die Liste, die DVhub nie benutzt hat (Prüfung P2-4).
      const pending = known ? { cleanup: true, saved, cmd: known } : null;
      if (halt) return { pendingRestore: pending };
      if (pending) await cleanup(io, saved, known);
      return {};
    },
    restore,
    cleanup,
    // Nur DVhubs eigenes Fenster aus (bei einer dazugekommenen fremden Einstellung); Literal 0, auch im Not-Halt.
    async exitOwn(io, { cmd }) {
      const modes = cmd?.mode ? [cmd.mode] : ['batFirst', 'gridFirst'];
      for (const m of modes) await disable(io, m, { kind: 'neutralize', action: 'haltNeutralize' });
    },
    persistCommand: true,
    verifyNeedsCommand: true,
    async verify(io, cmd) {
      const a = await readAll(io);
      const own = cmd?.mode === 'batFirst' ? a.bat : a.grid;
      if (own[2] === 0) return { state: 'idle', text: 'Growatt: DVhubs Zeitfenster ist aus (Cloud/App oder Neustart?).' };
      const ownIndex = cmd?.mode === 'batFirst' ? 3 : 0; // Stelle von Fenster 1 der eigenen Liste in enables()
      const ownIntact = own[0] === WHOLE_DAY[0] && own[1] === WHOLE_DAY[1];
      // Ein weiteres Fenster ist aktiv, DVhubs eigenes steht noch unverändert: ohne Watchdog bliebe es sonst für immer
      // an (Netzladen ohne Ende) — releaseOwn: DVhub schaltet SEIN Fenster aus und stellt die gesicherten Werte zurück.
      if (enables(a).some((x, i) => i !== ownIndex && x !== 0)) {
        return { state: 'foreign', releaseOwn: ownIntact, text: 'Growatt: ein weiteres Prioritäts-Fenster ist aktiv.' };
      }
      if (!ownIntact) return { state: 'foreign', text: 'Growatt: DVhubs Zeitfenster wurde geändert — es gehört jetzt dem Kunden.' };
      const params = cmd.mode === 'batFirst' ? [a.batParams[0], a.batParams[1], a.batParams[2]] : [a.gridParams[0], a.gridParams[1]];
      const want = cmd.mode === 'batFirst' ? [cmd.ratePct, cmd.stopSocPct, 1] : [cmd.ratePct, cmd.stopSocPct];
      if (!want.every((w, i) => w === params[i])) return { state: 'mismatch', got: params, text: `Growatt: Raten/SoC ${params.join('/')} statt ${want.join('/')}.` };
      return { state: 'ours' };
    },
  };
}

export function createGrowattSphActuator(deps) {
  return createBatteryActuator({ name: 'growatt-sph', deps, driver: createGrowattSphDriver() });
}

registerBatteryActuator('growatt-sph', createGrowattSphActuator);
