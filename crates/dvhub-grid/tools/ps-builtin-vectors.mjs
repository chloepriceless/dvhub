#!/usr/bin/env node
// Vektoren für die eingebaute Peak-Shaving-Funktion (services/peak-shaving/builtin.js `createBuiltinPeakShaving`
// @84694cce): zufällige (fester Samen) Folgen von Takten mit nachgebildetem Transport, Tor und Sicherungsdatei. Je Takt:
// Uhren, Konfig, Not-Halt, Sperrgrund, Ziel, Datei vorher; Aufrufe (Lesen, Freigabe, Schreiben) mit Antworten in
// Reihenfolge; Protokoll; `state.ctrl._peakShaving.builtin` und Datei danach. Vergleich:
// `crates/dvhub-grid/tests/ps_builtin_vectors.rs`.
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node crates/dvhub-grid/tools/ps-builtin-vectors.mjs \
//     --dvhub <…/dvhub> --out crates/dvhub-grid/tests/data/ps-builtin.json && gzip -9 -f crates/dvhub-grid/tests/data/ps-builtin.json
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const a = process.argv.slice(2);
const opt = (k) => (a.includes(k) ? a[a.indexOf(k) + 1] : undefined);
const dvhub = path.resolve(opt('--dvhub'));
const { createBuiltinPeakShaving } = await import(pathToFileURL(path.join(dvhub, 'services/peak-shaving/builtin.js')).href);
const { unwrapLegacyWrite } = await import(pathToFileURL(path.join(dvhub, 'services/gate/legacy.js')).href);

let seed = 5150;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (xs) => xs[Math.floor(rnd() * xs.length)];
const chance = (p) => rnd() < p;
const clean = (o) => (o === undefined ? null : JSON.parse(JSON.stringify(o)));
let wall = 1_800_000_000_000;
const RealDate = Date;
globalThis.Date = class extends RealDate {
  constructor(...x) { super(...(x.length ? x : [wall])); }
  static now() { return wall; }
};

const sessions = [];
const tmp = fs.mkdtempSync(path.join(process.env.TMPDIR || os.tmpdir(), 'ps-builtin-'));
for (let s = 0; s < 150; s += 1) {
  wall = 1_800_000_000_000 + Math.floor(rnd() * 1e9);
  let mono = 50_000 + Math.floor(rnd() * 1e7);
  const noise = chance(0.4) ? 0.2 : 1;
  const odd = (p) => chance(p * noise);
  const spec = () => {
    const sp = {};
    if (chance(0.85)) sp.limit = { address: pick([40100, 40100, 300, '40100']), ...(chance(0.4) ? { writeType: 'uint32', wordOrder: pick(['be', 'le']) } : {}),
      ...(chance(0.5) ? { scale: pick([10, 100, 1]) } : {}), ...(chance(0.2) ? { readAddress: 40200, readFc: 4 } : {}), ...(chance(0.2) ? { fc: 16 } : {}),
      ...(chance(0.1) ? { max: 5000 } : {}) };
    if (chance(0.7)) sp.mode = { address: pick([40110, 41000]), ...(chance(0.5) ? { value: pick([2, 3]) } : { setBits: pick([4, 0x10]) }) };
    if (chance(0.4)) sp.reserveSoc = { address: 40120, ...(chance(0.5) ? { scale: pick([1, 10]) } : {}) };
    return sp;
  };
  const cfg = {
    manufacturer: pick(['fronius', 'fronius', 'huawei']), updateChannel: chance(0.95) ? 'dev' : 'stable',
    victron: { host: pick(['192.0.2.20', '192.0.2.21']), port: pick([502, 1502, undefined]), unitId: pick([1, 3, undefined]), timeoutMs: pick([undefined, 2000]) },
    peakShaving: { enabled: chance(0.9), gridImportLimitW: pick([10000, 12000, 30000]), marginW: pick([300, 500]),
      builtin: { enabled: chance(0.9), ...(chance(0.5) ? { reserveSocPct: pick([20, 35, '', 120, null, '15']) } : {}) } },
    peakShavingBuiltin: spec(),
  };
  const statePath = chance(0.9) ? path.join(tmp, `s${s}.json`) : null;
  if (statePath) {
    fs.rmSync(statePath, { force: true });
    if (chance(0.3)) fs.writeFileSync(statePath, pick([
      JSON.stringify({ limitRaw: 900, modeRaw: 1, at: wall - 3_600_000, identity: 'fronius|192.0.2.20|502|1|40100|40110', lastWriteWall: { limit: wall - 600_000 } }),
      JSON.stringify({ limitRaw: null, modeRaw: '7', at: 0, identity: null }),
      '{kaputt', JSON.stringify({ limitRaw: 1.5, modeRaw: 2, at: wall - 10, identity: 'anders', lastWriteWall: { mode: wall + 5000, reserve: wall - 2_000_000 } }),
    ]));
  }
  const regs = new Map();
  let calls = [];
  let readFail = 0; let writeFail = 0; let saveFail = false;
  const transport = {
    mbRequest: async (args) => {
      const call = ['read', clean(args)]; calls.push(call);
      if (readFail > 0 && chance(0.7)) { call.push('throw'); throw new Error('Zeitüberschreitung'); }
      let r = [];
      for (let i = 0; i < args.quantity; i += 1) r.push(regs.get(args.address + i) ?? pick([0, 900, 1200, 1, 65535]));
      if (odd(0.05)) r = pick([[], null, ['x']]);
      call.push(clean(r));
      return r;
    },
  };
  const gate = {
    attachSink: () => {}, setDevicePolicies: () => {}, admitLegacyRun: () => 'tok',
    setRelease: (dev, st) => calls.push(['release', dev, st]),
    submit: async (op) => {
      const res = writeFail > 0 && chance(0.7)
        ? pick([{ error: new Error('Modbus weg') }, { outcome: 'blocked_readonly' }, { outcome: 'blocked_gate', detail: 'x' }])
        : { result: { ok: true } };
      let err = null;
      try { unwrapLegacyWrite(res, op); } catch (e) { err = e?.message || String(e); }
      const { device, point, value, source, kind, action, tick, step, legacy } = op;
      calls.push(['submit', clean({ device, point, value, source, kind, action, tick, step, fn: legacy.fn, args: legacy.args[0] }), err]);
      if (!err) {
        const ad = Number(legacy.args[0].address);
        if (legacy.fn === 'mbWriteMultiple') legacy.args[0].values.forEach((w, i) => regs.set(ad + i, w)); else regs.set(ad, legacy.args[0].value);
      }
      return res;
    },
  };
  const state = { ctrl: {} };
  const logs = [];
  let paused = false; let blocked = null; let target = null;
  const fileNow = () => { try { return statePath ? fs.readFileSync(statePath, 'utf8') : null; } catch { return null; } };
  const file0 = fileNow();
  const origWrite = fs.writeFileSync;
  const ctx = {
    state, getCfg: () => cfg, transport, gate, pushLog: (e, d, l) => logs.push([e, clean(d ?? null), l ?? null]),
    deviceWriteGate: () => blocked, targetW: () => target, statePath, monoNow: () => mono,
  };
  const bi = createBuiltinPeakShaving(ctx);
  const init = { now: wall, mono, file: file0, logs: logs.splice(0) };
  const ticks = [];
  for (let k = 0; k < 25; k += 1) {
    const dt = pick([5000, 5000, 60_000, 600_000, 900_000, 1_000_000]);
    mono += dt; wall += chance(0.03) ? pick([-3_600_000, 3_600_000]) : dt;
    readFail = odd(0.12) ? 1 : 0; writeFail = odd(0.12) ? 1 : 0;
    paused = odd(0.06); blocked = odd(0.06) ? pick(['device_not_identified', 'manufacturer_profile_error']) : null;
    target = chance(0.9) ? pick([9700, 9500, 11500, 29700, 8000, 12345]) : pick([null, 'x', undefined]);
    if (odd(0.05)) cfg.peakShaving.enabled = !cfg.peakShaving.enabled;
    if (odd(0.04)) cfg.peakShaving.builtin.enabled = !cfg.peakShaving.builtin.enabled;
    if (odd(0.03)) cfg.victron.host = pick(['192.0.2.20', '192.0.2.22']);
    if (odd(0.03)) cfg.peakShavingBuiltin = spec();
    if (odd(0.03)) cfg.peakShaving.builtin.reserveSocPct = pick([25, 40, undefined]);
    if (odd(0.03) && cfg.writeSafety == null) cfg.writeSafety = { ok: false, reason: pick(['manufacturer_profile_error', 'setup']) };
    else if (cfg.writeSafety && chance(0.3)) delete cfg.writeSafety;
    saveFail = statePath && odd(0.05);
    const before = { now: wall, mono, cfg: clean(cfg), paused, blocked, target: target === undefined ? '__undefined' : target, file: fileNow(), saveFail };
    state.ctrl.discretionaryWritesPaused = paused;
    calls = [];
    if (saveFail) fs.writeFileSync = () => { throw new Error('EROFS: read-only file system'); };
    try { await bi.tick(); } finally { fs.writeFileSync = origWrite; }
    ticks.push({ ...before, calls, logs: logs.splice(0), after: clean(state.ctrl._peakShaving?.builtin ?? null), hasPs: state.ctrl._peakShaving != null, fileAfter: fileNow() });
  }
  sessions.push({ statePath: statePath != null, init, ticks });
}
fs.rmSync(tmp, { recursive: true, force: true });
fs.writeFileSync(path.resolve(opt('--out')), JSON.stringify(sessions) + '\n');
const ev = {}; let wr = 0; for (const x of sessions) for (const t of x.ticks) { for (const l of t.logs) ev[l[0]] = (ev[l[0]] || 0) + 1; wr += t.calls.filter((c) => c[0] === 'submit').length; }
console.log(`${sessions.length} Folgen, Schreibversuche ${wr}`, JSON.stringify(ev));
