// Szenario-Vektoren für services/eebus/index.js @84694cce (deterministisch).
// node tools/eebus-service-scenarios.mjs <node-dvhub-dir> <out.jsonl>
//
// Der Dienst läuft mit einem Ersatz-Kindprozess wie in test/eebus-service.test.js: Befehle mit `id` beantwortet er
// sofort mit `reply ok` (oder `write failed`, solange `fail` für den Befehl zählt; gar nicht, solange `hold` zählt).
// Zeitgeber laufen nicht von selbst. Je Schritt wird aufgezeichnet, was danach zu sehen ist: neue Befehle ans Kind,
// neue Protokollzeilen, Aufrufe an Begrenzer/§14a/Benachrichtigung/Telemetrie, neue Zeitgeber, Rückgabe des Aufrufs,
// status(), summary(), Geräte- und Störungslisten, state.ctrl (EEBUS-Felder) und die Dateien unter <data>/eebus.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { PassThrough } from 'node:stream';
import { pathToFileURL } from 'node:url';

const [dir, outPath] = process.argv.slice(2);
const E = await import(pathToFileURL(path.join(dir, 'services/eebus/index.js')).href);

const SKI = { box: 'a'.repeat(40), hp: 'b'.repeat(40), other: 'c'.repeat(40), wb: 'e'.repeat(40), box2: 'f'.repeat(40) };
const ENT = { hp: 'd:_n:HP/1', hpOhpcf: 'd:_n:HP/2', wb: 'd:_n:WB/1', wbEv: 'd:_n:WB/3' };
let seed = 90210;
const rnd = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
const pick = (a) => a[Math.floor(rnd() * a.length)];
const int = (a, b) => a + Math.floor(rnd() * (b - a + 1));
const clone = (v) => (v === undefined ? '__undefined__' : JSON.parse(JSON.stringify(v)));

function fakeChild(ctl) {
  const child = new EventEmitter();
  child.stdin = new PassThrough();
  child.stdout = new PassThrough();
  child.stderr = new PassThrough();
  child.commands = [];
  let buf = '';
  child.stdin.on('data', (c) => {
    buf += c;
    let i;
    while ((i = buf.indexOf('\n')) >= 0) {
      const cmd = JSON.parse(buf.slice(0, i));
      buf = buf.slice(i + 1);
      child.commands.push(cmd);
      ctl.cmds.push(cmd);
      if (cmd.id == null) continue;
      if (ctl.hold > 0) { ctl.hold -= 1; continue; }
      const fail = ctl.fail[cmd.cmd] > 0 ? (ctl.fail[cmd.cmd] -= 1, true) : false;
      const err = ctl.unknown[cmd.cmd] > 0 ? (ctl.unknown[cmd.cmd] -= 1, 'unknown command') : (fail ? 'write failed' : null);
      child.emitEvent({ ev: 'reply', id: cmd.id, cmd: cmd.cmd, ok: !err, ...(err ? { error: err } : {}) });
    }
  });
  child.emitEvent = (ev) => child.stdout.write(`${JSON.stringify(ev)}\n`);
  child.kill = () => { setImmediate(() => child.emit('exit', 0, null)); };
  return child;
}

const tick = () => new Promise((r) => setImmediate(r));
async function settle() { for (let i = 0; i < 25; i++) await tick(); }

function baseCfg(o) {
  const trusted = [{ ski: SKI.box, name: 'Steuerbox', role: 'grid' }, { ski: SKI.hp, name: 'Wärmepumpe', role: 'device' }];
  if (o.wb) trusted.push({ ski: SKI.wb, name: 'Wallbox', role: 'device' });
  if (o.noBox) trusted.shift();
  const cfg = {
    gridPositiveMeans: o.gridImport ? 'grid_import' : 'feed_in',
    eebus: {
      enabled: true, port: 4799, binaryPath: null, trusted,
      ...(o.grid ? { grid: o.grid } : {}),
      ...(o.devices ? { devices: o.devices } : {}),
      ...(o.ohpcf ? { ohpcf: { mode: o.ohpcf } } : {}),
    },
    ...(o.mainWallbox ? { wallbox: { type: 'eebus', eebus: { ski: SKI.wb.toUpperCase() } } } : {}),
    ...(o.feedInWritable ? { controlWrite: { dvFeedInLimitW: { enabled: true } } } : {}),
    ...(o.pvKwp ? { userEnergyPricing: { pvPlants: [{ kwp: o.pvKwp }] } } : {}),
    ...(o.relay ? { paragraph14a: { relay: { enabled: true } } } : {}),
  };
  return cfg;
}

async function run(sc) {
  const d = fs.mkdtempSync(path.join(os.tmpdir(), 'eebus-sc-'));
  const bin = path.join(d, 'dvhub-eebus');
  if (!sc.opts.noBinary) { fs.writeFileSync(bin, '#!/bin/sh\n'); fs.chmodSync(bin, 0o755); }
  fs.mkdirSync(path.join(d, 'eebus'), { recursive: true });
  // Seriennummer fest (sonst der Hostname des Rechners in den Startargumenten).
  fs.writeFileSync(path.join(d, 'appliance-id'), 'dvhub-test-01\n');
  fs.writeFileSync(path.join(d, 'eebus', 'cert.pem'), 'x');
  fs.writeFileSync(path.join(d, 'eebus', 'key.pem'), 'x');
  for (const [name, v] of Object.entries(sc.opts.files || {})) fs.writeFileSync(path.join(d, 'eebus', name), JSON.stringify(v));
  let cfg = baseCfg(sc.opts);
  cfg.eebus.binaryPath = sc.opts.noBinary ? path.join(d, 'missing') : bin;
  const state = { ctrl: {}, meter: { ok: true, grid_total_w: -2500, updatedAt: 0 }, energy: { importWh: 0, exportWh: 0 }, epex: { data: [] } };
  const ctl = { cmds: [], hold: 0, fail: {}, unknown: {} };
  const rec = { logs: [], feedIn: [], p14a: [], notify: [], telemetry: [], timers: [] };
  const children = [];
  const timers = [];
  const intervals = new Map();
  let nextInterval = 1;
  let t = 1_796_000_000_000;
  const ctx = {
    state,
    getCfg: () => cfg,
    pushLog: (e, data, level) => rec.logs.push([e, clone(data ?? null), level ?? null]),
    notifyDirect: (n) => { rec.notify.push(clone(n)); return Promise.resolve(); },
    telemetrySafeWrite: (fn) => fn(),
    telemetryStore: { writeControlEvent: (e) => rec.telemetry.push(clone(e)) },
  };
  if (sc.opts.feedIn !== 'none') {
    ctx.feedInLimit = { set: async (src, w) => { rec.feedIn.push([src, w]); if (sc.opts.feedIn === 'fail') throw new Error('Begrenzer nicht schreibbar'); } };
  }
  if (sc.opts.p14a) ctx.p14a = { pminW: () => sc.opts.pminW ?? null, update: () => { rec.p14a.push('update'); } };
  if (sc.opts.capW != null) ctx.gridConnection = { capW: (k) => (k === 'wallbox' ? sc.opts.capW : null) };
  if (sc.opts.readOnly) process.env.DVHUB_READ_ONLY = '1'; else delete process.env.DVHUB_READ_ONLY;
  const svc = E.createEebusService(ctx, {
    dataDir: d,
    now: () => t,
    spawn: (b, args) => { const c = fakeChild(ctl); c.bin = b; c.args = args; children.push(c); rec.spawn = [path.basename(b), args.map((a) => a.replace(d, '<data>'))]; return c; },
    setInterval: (fn, ms) => { const id = nextInterval++; intervals.set(id, { fn, ms }); return id; },
    clearInterval: (id) => { intervals.delete(id); },
    setTimeout: (fn, ms) => { timers.push({ fn, ms, done: false }); rec.timers.push(ms); return timers.length; },
    clearTimeout: (id) => { if (timers[id - 1]) timers[id - 1].done = true; },
  });
  const out = [];
  const files = () => {
    const o = {};
    for (const n of ['grid-state.json', 'controlled.json', 'energy.json']) {
      try { o[n] = JSON.parse(fs.readFileSync(path.join(d, 'eebus', n), 'utf8')); } catch { o[n] = null; }
    }
    return o;
  };
  const ctrlKeys = () => {
    const o = {};
    for (const k of ['eebusConsumptionLimitW', 'eebusConsumptionLimitUntil', 'eebusProductionBlock', 'eebusWallboxCapW']) o[k] = clone(state.ctrl[k]);
    return o;
  };
  // Sichtbarer Zustand nur, wenn er sich gegenüber dem Schritt davor geändert hat (sonst fehlt der Schlüssel).
  const prev = {};
  const view = () => ({
    status: clone(svc.status()),
    summary: clone(svc.summary()),
    consumption: clone(svc.consumptionDevices()),
    lost: clone(svc.lostConsumptionDevices()),
    issues: clone(svc.controlIssues()),
    known: svc.gridLimitKnown(),
    info: { hp: clone(svc.deviceInfo(SKI.hp)), wb: clone(svc.deviceInfo(SKI.wb)) },
    evMinA: svc.evMinCurrentA(SKI.wb),
    ctrl: ctrlKeys(),
    files: files(),
  });
  for (const step of sc.steps) {
    const mark = { cmds: ctl.cmds.length, logs: rec.logs.length, feedIn: rec.feedIn.length, p14a: rec.p14a.length, notify: rec.notify.length, telemetry: rec.telemetry.length, timers: rec.timers.length };
    rec.spawn = null;
    let ret = '__none__';
    let p = null;
    const child = children.at(-1);
    switch (step.do) {
      case 'start': p = svc.start(); break;
      case 'stop': p = svc.stop(); break;
      case 'reload': p = svc.reload(); break;
      case 'ev': if (child) child.emitEvent(step.ev); break;
      case 'advance': t += step.ms; break;
      case 'tick': for (const iv of [...intervals.values()]) if (iv.ms === 1000) iv.fn(); break;
      case 'gcp': for (const iv of [...intervals.values()]) if (iv.ms === 5000) iv.fn(); break;
      case 'timer': { // jüngster offener Zeitgeber außer den Anfrage-Fristen
        const tm = [...timers].reverse().find((x) => !x.done && x.ms !== 10_000);
        if (tm) { tm.done = true; p = Promise.resolve(tm.fn()); }
        break;
      }
      case 'timeouts': for (const tm of timers) if (!tm.done && tm.ms === 10_000) { tm.done = true; tm.fn(); } break;
      case 'exit': if (child) child.emit('exit', step.code ?? 1, null); break;
      case 'hold': ctl.hold = step.n; break;
      case 'fail': ctl.fail[step.cmd] = step.n; break;
      case 'unknown': ctl.unknown[step.cmd] = step.n; break;
      case 'ctrl': Object.assign(state.ctrl, step.set); break;
      case 'meter': state.meter = { ...step.meter, updatedAt: t + (step.ageMs ? -step.ageMs : 0) }; break;
      case 'energy': state.energy = { ...step.energy }; break;
      case 'epex': state.epex = { data: step.data }; break;
      case 'cfg': {
        const e = { ...cfg.eebus, ...step.eebus };
        cfg = { ...cfg, eebus: e, ...(step.top || {}) };
        break;
      }
      case 'call': {
        const fn = svc[step.fn];
        p = Promise.resolve(fn(...step.args));
        break;
      }
      case 'stderr': if (child) child.stderr.write(step.text); break;
      default: throw new Error(`unbekannt ${step.do}`);
    }
    let resolved = false;
    if (p) p.then((v) => { ret = clone(v); resolved = true; }, (e) => { ret = { __error__: String(e?.message || e) }; resolved = true; });
    await settle();
    if (p && !resolved) ret = '__pending__';
    const o = {
      ret,
      cmds: clone(ctl.cmds.slice(mark.cmds)),
      logs: rec.logs.slice(mark.logs),
      feedIn: rec.feedIn.slice(mark.feedIn),
      p14a: rec.p14a.length - mark.p14a,
      notify: rec.notify.slice(mark.notify),
      telemetry: rec.telemetry.slice(mark.telemetry),
      timers: rec.timers.slice(mark.timers),
      spawn: rec.spawn,
    };
    for (const [k, v] of Object.entries(view())) {
      const j = JSON.stringify(v);
      if (prev[k] !== j) { o[k] = v; prev[k] = j; }
    }
    out.push(o);
  }
  for (const c of children) c.removeAllListeners();
  fs.rmSync(d, { recursive: true, force: true });
  return out;
}

// --- Szenarien --------------------------------------------------------------------------------------------------
const ev = (e) => ({ do: 'ev', ev: e });
const READY = ev({ ev: 'ready', ski: 'd'.repeat(40), ship_id: 'DVhub-x', qr: 'SHIP;SKI:dd;ENDSHIP;', port: 4799 });
const call = (fn, ...args) => ({ do: 'call', fn, args });

function randomStep(o) {
  const r = rnd();
  if (r < 0.04) return { do: 'advance', ms: pick([1000, 5000, 60_000, 120_000, 300_001, 600_000, 7_200_000]) };
  if (r < 0.10) return { do: 'tick' };
  if (r < 0.13) return { do: 'multi', steps: [{ do: 'meter', meter: { ok: true, grid_total_w: pick([-2500, 1800, 0]) }, ageMs: 0 }, { do: 'gcp' }] };
  if (r < 0.15) return { do: 'meter', meter: pick([{ ok: true, grid_total_w: pick([-2500, 1800, 0, 'x']) }, { ok: false, grid_total_w: 100 }]), ageMs: pick([0, 0, 40_000]) };
  if (r < 0.16) return { do: 'energy', energy: { importWh: int(0, 9000), exportWh: pick([int(0, 9000), null]) } };
  if (r < 0.19) return ev({ ev: pick(['connected', 'disconnected']), ski: pick([SKI.box, SKI.hp, SKI.hp, SKI.wb, SKI.other]) });
  if (r < 0.22) return ev({ ev: pick(['device_added', 'device_added', 'device_removed']), uc: pick(['lpc', 'lpc', 'ohpcf', 'mpc']), ski: pick([SKI.hp, SKI.wb, SKI.other]), entity: pick([ENT.hp, ENT.wb, ENT.hpOhpcf]) });
  if (r < 0.24) return ev({ ev: 'device_nominal_max', uc: 'lpc', ski: pick([SKI.hp, SKI.wb]), w: pick([3000, 11000, 0, 'x']) });
  if (r < 0.27) return ev({ ev: 'device_limit', uc: pick(['lpc', 'lpc', 'lpp']), ski: pick([SKI.hp, SKI.wb]), w: pick([0, 1500, 4200, 1530]), active: pick([true, false]) });
  if (r < 0.30) return ev({ ev: 'device_measurement', ski: pick([SKI.hp, SKI.wb]), name: pick(['power_w', 'power_w', 'energy_wh']), value: pick([500, 2000, 6000, 80]) });
  if (r < 0.31) return ev({ ev: pick(['device_failsafe_limit', 'device_failsafe_duration']), uc: 'lpc', ski: pick([SKI.hp, SKI.wb]), w: pick([4200, 1000]), duration_s: 7200 });
  if (r < 0.36) {
    const uc = pick(['lpc', 'lpc', 'lpp']);
    const kind = pick(['limit', 'limit', 'failsafe_limit', 'failsafe_duration']);
    const w = pick([7000, 4200, 0, -4200, -12000, 30000]);
    const approved = rnd() < 0.85;
    return { do: 'multi', steps: [ev({ ev: 'grid_write', uc, kind, ski: pick([SKI.box, SKI.box, SKI.hp]), w, duration_s: pick([7200, 0, 3600, 10800]), active: pick([true, true, false]), approved }),
      ...(kind === 'limit' && approved ? [ev({ ev: 'grid_limit', uc, w, duration_s: pick([7200, 0, 3600]), active: pick([true, true, false]) })] : [])] };
  }
  if (r < 0.40) return ev({ ev: 'grid_heartbeat_state', lpc_ok: rnd() < 0.7, lpp_ok: rnd() < 0.7 });
  if (r < 0.41) return ev({ ev: 'write_result', id: int(1, 30), ok: rnd() < 0.5 });
  if (r < 0.43) return ev({ ev: 'ohpcf_announce', ski: SKI.hp, entity: ENT.hpOhpcf, earliest_start_s: pick([0, 900]), latest_end_s: pick([0, 14400, 43200]), min_duration_s: pick([1800, 3600]) });
  if (r < 0.445) return ev({ ev: 'ev_connected', ski: SKI.wb, entity: ENT.wbEv });
  if (r < 0.45) return ev({ ev: pick(['ohpcf_state', 'ohpcf_clear']), ski: SKI.hp, state: pick(['running', 'scheduled']), start_in_s: 600 });
  if (r < 0.50) {
    const e = pick(['ev_connected', 'ev_disconnected', 'ev_data', 'ev_measurement', 'ev_soc', 'ev_limits', 'ev_limits', 'ev_charge_plan']);
    const base = { ev: e, ski: pick([SKI.wb, SKI.wb, SKI.wb, SKI.hp]), entity: pick([ENT.wbEv, ENT.wbEv, 'd:_n:WB/4']) };
    if (e === 'ev_data') Object.assign(base, { charge_state: 'active', comm_standard: 'iso15118-2ed1', asymmetric: pick([true, false]), ids: ['x'], manufacturer: 'VW', power_min_w: pick([1380, 4140, null]), power_max_w: 11000, sleep: false });
    if (e === 'ev_measurement') Object.assign(base, { phases: 3, current_a: [10, 10, pick([10, null])], power_w: [2300, 2300, 2300], power_total_w: pick([6900, 0]), energy_wh: 1234 });
    if (e === 'ev_soc') Object.assign(base, { soc: pick([55, 'x', null]) });
    if (e === 'ev_limits') Object.assign(base, { uc: pick(['opev', 'oscev', 'other']), min_a: pick([[6, 6, 6], [], [6, 'x'], [6, 10, 8]]), max_a: pick([[16, 16, 16], []]), default_a: pick([[0, 0, 0], [16, 16, 16]]), limits: [{ phase: 'a', active: true, value_a: 16, changeable: pick([true, false]) }] });
    if (e === 'ev_charge_plan') Object.assign(base, { strategy: 'direct', demand: pick([null, { min_wh: 0, opt_wh: 5000, max_wh: 10000, start_in_s: 0, end_in_s: 3600 }]), plan: [{ start_ms: 0, end_ms: 900000, w: 3000, min_w: 0, max_w: 11000 }] });
    return ev(base);
  }
  if (r < 0.52) return ev({ ev: pick(['ship_id', 'ship_state', 'mdns']), ski: pick([SKI.other, SKI.hp]), ship_id: 'S1', label: pick(['waiting_trust', 'x']), services: [{ ski: SKI.other.toUpperCase(), name: 'GCPH Box', type: 'GridGuard', model: 'x', register: 'true' }, { ski: 'd'.repeat(40) }] });
  if (r < 0.60) {
    const sh = {};
    if (rnd() < 0.8) sh[`eebus:${SKI.hp}`] = pick([1500, 0, null, 3000]);
    if (rnd() < 0.5) sh[`eebus:${SKI.wb}`] = pick([4140, null]);
    return call('applyConsumptionShares', sh, pick([null, 1_796_000_000_000 + int(1, 50) * 600_000]), pick([null, { [`eebus:${SKI.hp}`]: null }]));
  }
  if (r < 0.64) return call('setEmsLimit', pick([SKI.wb, SKI.hp]), pick([null, 4140, 0, 7000.4]));
  if (r < 0.67) return call('setDeviceLimit', pick([SKI.hp, SKI.wb]), pick([2000, -1, 'x', 5000]), pick([0, 600]));
  if (r < 0.69) return call('setEvCurrentLimits', SKI.wb, pick([null, [16], [16, 16, 16], [], ['x']]), pick([{}, { uc: 'oscev' }, { uc: 'bad' }]));
  if (r < 0.70) return call('setPairing', pick([true, false]));
  if (r < 0.73) {
    return pick([
      { do: 'multi', steps: [{ do: 'ctrl', set: { discretionaryWritesPaused: true, _notHaltNeutralizing: true } }, call('emergencyStop'), { do: 'ctrl', set: { _notHaltNeutralizing: false } }] },
      { do: 'multi', steps: [{ do: 'ctrl', set: { discretionaryWritesPaused: false } }, call('resumeAfterEmergencyStop')] },
    ]);
  }
  if (r < 0.75) return { do: 'fail', cmd: pick(['device_limit', 'ohpcf', 'device_heartbeat', 'grid_config']), n: int(1, 2) };
  if (r < 0.76) return { do: 'unknown', cmd: 'device_heartbeat', n: 1 };
  if (r < 0.77) return { do: 'hold', n: int(1, 3) };
  if (r < 0.78) return { do: 'timeouts' };
  if (r < 0.80) return { do: 'cfg', eebus: pick([
    { devices: { forwardGridLimit: false } }, { devices: { forwardGridLimit: true, defaultNominalW: 5000 } },
    { ohpcf: { mode: pick(['off', 'immediate', 'cheapest']) } },
    { trusted: [{ ski: SKI.box2, name: 'Neue Box', role: 'grid' }, { ski: SKI.hp, name: 'WP', role: 'device' }, { ski: SKI.wb, name: 'WB', role: 'device' }] },
    { trusted: [{ ski: SKI.hp, name: 'WP', role: 'device' }] },
    { grid: { failsafeConsumptionW: 5000 } },
  ]) };
  if (r < 0.81) {
    // Wechselnde Preise (frühes Minimum) oder fallende Preise (das späteste erlaubte Fenster ist am billigsten).
    const fallend = rnd() < 0.5;
    return { do: 'epex', data: Array.from({ length: 48 }, (_, k) => ({ ts: 1_796_000_000_000 + k * 900_000, ct_kwh: fallend ? 50 - k * 0.5 : [20, 5, 30, 12][k % 4] + k * 0.1 })) };
  }
  if (r < 0.82) return { do: 'exit', code: 1 };
  if (r < 0.83) return { do: 'timer' };
  if (r < 0.84) return { do: 'stderr', text: 'dvhub-eebus: something\nzweite Zeile\n' };
  if (r < 0.85) return pick([{ do: 'reload' }, { do: 'multi', steps: [{ do: 'stop' }, { do: 'start' }, READY] }]);
  return { do: 'tick' };
}

const flat = (steps) => steps.flatMap((s) => (s.do === 'multi' ? s.steps : [s]));
const scenarios = [];
for (let i = 0; i < 160; i++) {
  const opts = {
    wb: rnd() < 0.6, mainWallbox: rnd() < 0.4, noBox: rnd() < 0.15, p14a: rnd() < 0.6, pminW: pick([null, 4200, 6000]),
    feedIn: pick(['ok', 'ok', 'none', 'fail']), feedInWritable: rnd() < 0.6, pvKwp: pick([null, 9.5, 36.08]),
    relay: rnd() < 0.1, gridImport: rnd() < 0.3, capW: pick([null, null, 3000]), ohpcf: pick([null, 'immediate', 'off']),
    grid: pick([null, null, { failsafeProductionW: 5000 }, { failsafeConsumptionW: 6000, productionNominalMaxW: 20000 }]),
    readOnly: rnd() < 0.05, noBinary: rnd() < 0.04,
    files: rnd() < 0.2 ? { 'grid-state.json': { lpc: { failsafeW: 3800, failsafeDurationS: 10800, limit: { w: 6000, active: true, receivedAt: 1_795_999_990_000, until: 1_796_000_600_000 }, failsafeSince: null }, lpp: null, production: { blockedLimitW: pick([null, 4200]) } }, 'controlled.json': { skis: [SKI.hp] } } : undefined,
  };
  const pre = [{ do: 'start' }, READY];
  if (rnd() < 0.85) pre.push(ev({ ev: 'connected', ski: SKI.box }), ev({ ev: 'grid_heartbeat_state', lpc_ok: true, lpp_ok: true }));
  if (rnd() < 0.85) pre.push(ev({ ev: 'connected', ski: SKI.hp }), ev({ ev: 'device_added', uc: 'lpc', ski: SKI.hp, entity: ENT.hp }));
  if (opts.wb && rnd() < 0.8) pre.push(ev({ ev: 'connected', ski: SKI.wb }), ev({ ev: 'device_added', uc: 'lpc', ski: SKI.wb, entity: ENT.wb }));
  const steps = [...pre];
  const n = int(10, 45);
  for (let k = 0; k < n; k++) steps.push(randomStep(opts));
  scenarios.push({ opts, steps: flat(steps) });
}

// Feste Fälle, die der Zufall selten trifft.
const BASIS = { wb: true, mainWallbox: true, noBox: false, p14a: false, pminW: null, feedIn: 'ok', feedInWritable: false, pvKwp: null,
  relay: false, gridImport: false, capW: null, ohpcf: null, grid: null, readOnly: false, noBinary: false };
const FALLEND = Array.from({ length: 48 }, (_, k) => ({ ts: 1_796_000_000_000 + k * 900_000, ct_kwh: 50 - k * 0.5 }));
const ANFANG = [{ do: 'start' }, READY, ev({ ev: 'connected', ski: SKI.hp }), ev({ ev: 'device_added', uc: 'lpc', ski: SKI.hp, entity: ENT.hp }),
  ev({ ev: 'connected', ski: SKI.wb }), ev({ ev: 'device_added', uc: 'lpc', ski: SKI.wb, entity: ENT.wb })];
// OHPCF „cheapest“: Ende des Fensters minus Mindestdauer begrenzt den Start (fallende Preise).
for (const [end, dur] of [[14400, 3600], [43200, 1800], [7200, 3600]]) {
  scenarios.push({ opts: { ...BASIS }, steps: [...ANFANG, { do: 'epex', data: FALLEND },
    ev({ ev: 'device_added', uc: 'ohpcf', ski: SKI.hp, entity: ENT.hpOhpcf }),
    ev({ ev: 'ohpcf_announce', ski: SKI.hp, entity: ENT.hpOhpcf, earliest_start_s: 0, latest_end_s: end, min_duration_s: dur }),
    { do: 'tick' }, { do: 'advance', ms: 60_000 }, { do: 'tick' }, { do: 'timer' }, { do: 'tick' }] });
}
// Wallbox: kleinster Ladestrom über alle Phasen (größter Mindestwert).
scenarios.push({ opts: { ...BASIS }, steps: [...ANFANG, ev({ ev: 'ev_connected', ski: SKI.wb, entity: ENT.wbEv }),
  ev({ ev: 'ev_limits', ski: SKI.wb, entity: ENT.wbEv, uc: 'opev', min_a: [6, 10, 8], max_a: [16, 16, 16], default_a: [0, 0, 0], limits: [{ phase: 'a', active: true, value_a: 16, changeable: true }] }),
  { do: 'tick' }, call('setEvCurrentLimits', SKI.wb, [12, 12, 12], { uc: 'opev' }), { do: 'tick' }] });

const lines = [];
for (const sc of scenarios) {
  const out = await run(sc);
  lines.push(JSON.stringify({ opts: sc.opts, steps: sc.steps, out }));
}
delete process.env.DVHUB_READ_ONLY;
fs.writeFileSync(outPath, lines.join('\n') + '\n');
console.log(lines.length);
