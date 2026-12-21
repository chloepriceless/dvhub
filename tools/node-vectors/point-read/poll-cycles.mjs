// Poll-Takte der Herstellerprofile: echter Node-`createPoller` (polling.js der gepinnten Referenz) mit Fake-Transport
// und Fake-Uhr, je Profil über das echte `loadConfigFile` (effektive Config). Der Fake beantwortet die Anfragen wie ein
// Modbus-Transport der Reihe nach (eine zur Zeit, Antwort per setImmediate): so ist die Reihenfolge auf dem Draht
// eindeutig – erste Anfragen aller Punkte in Listenreihenfolge, jede weitere, sobald die vorige Antwort da ist.
// Je Takt: Anfragen mit Antwort/Fehler, Zählerzustand, dvRegs, gelesene Werte, Stempel, Fehler, unknownFields,
// abgeleitete Größen, nächste Verzögerung.
//   DVHUB_NODE_REF=<worktree>/dvhub TMPDIR=… node tools/node-vectors/point-read/poll-cycles.mjs > testdata/vectors/point-read/poll_cycles.json
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'polling.js'))) throw new Error('DVHUB_NODE_REF (Ordner dvhub/ der gepinnten Ref) fehlt');
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
let fakeNow = 1_763_600_000_000;
const realNow = Date.now;
Date.now = () => fakeNow;
// A24/A26 (84694cce): Takte, Wiederholungen und Frische misst polling.js monoton (services/mono-clock.js monoNow =
// performance.now). Die Fake-Uhr stellt sie mit: läuft mit der Wanduhr weiter, ein Uhrsprung (sc.jumps) bewegt sie nicht.
let fakeMono = 50_000;
const realPerfNow = performance.now.bind(performance);
performance.now = () => fakeMono;
const { createPoller } = await import(path.join(REF, 'polling.js'));
const { createSungrowSecond } = await import(path.join(REF, 'services/inverter/sungrow-second.js'));
const { loadConfigFile } = await import(path.join(REF, 'config-model.js'));

function effective(manufacturer, extra) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-rs-p3b-'));
  fs.mkdirSync(path.join(dir, 'hersteller'));
  fs.copyFileSync(path.join(REF, 'hersteller', `${manufacturer}.json`), path.join(dir, 'hersteller', `${manufacturer}.json`));
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ manufacturer, ...extra }));
  const loaded = loadConfigFile(path.join(dir, 'config.json'));
  fs.rmSync(dir, { recursive: true, force: true });
  if (!loaded.valid) throw new Error(`config ungültig: ${loaded.parseError}`);
  return loaded.effectiveConfig;
}

// Register, deren Wert eine Bedeutung hat (Richtung, Skalenfaktor), mit gültigen Werten belegen.
function specialRegs(cfg) {
  const dirs = new Map();
  const sfs = new Set();
  const walk = (c) => {
    if (!c || typeof c !== 'object') return;
    if (c.direction?.address != null) dirs.set(c.direction.address, Object.keys(c.direction.values || {}).map(Number));
    if (c.sfAddress != null) sfs.add(c.sfAddress);
    for (const t of Array.isArray(c.combine) ? c.combine : []) walk(t);
    for (const t of Array.isArray(c.phases) ? c.phases : []) walk(t);
  };
  for (const p of Object.values(cfg.points || {})) walk(p);
  walk(cfg.meter);
  return { dirs, sfs };
}

// E10: Register der Kennungsprobe mit dem erwarteten Wert (equals[0], range[0], prefix als Text) – je Szenario
// „passt“, „passt nicht“ (Zufallswort) oder „nicht lesbar“ (Zeitüberschreitung), auch wechselnd nach Takt.
function identityRegs(cfg) {
  const map = new Map();
  for (const c of cfg.victron?.identityProbe?.checks || []) {
    if (c.prefix != null) {
      const b = Buffer.alloc(c.quantity * 2);
      b.write(c.prefix, 'latin1');
      for (let i = 0; i < c.quantity; i += 1) map.set(c.address + i, b.readUInt16BE(i * 2));
    } else if (Array.isArray(c.equals)) map.set(c.address, c.equals[0] & 0xffff);
    else if (Array.isArray(c.range)) map.set(c.address, c.range[0] & 0xffff);
  }
  return map;
}

// Geräteerkennung über ein Kennungsregister (identify.kind 'register', register-identify.js): im Modus „ok“ ein passender
// Wert (accept[0], Text mit asciiPrefix/asciiContains, Wert in range[0] / scale), sonst Zufall bzw. stumm.
function registerIdentRegs(cfg) {
  const map = new Map();
  const idc = cfg.identify;
  if (idc?.kind !== 'register' || idc.address == null) return map;
  const a = Number(idc.address);
  const text = typeof idc.asciiPrefix === 'string' ? idc.asciiPrefix
    : idc.asciiContains != null ? `x${[].concat(idc.asciiContains)[0]}y` : null;
  if (Array.isArray(idc.accept)) map.set(a, Number(idc.accept[0]) & 0xffff);
  else if (text != null) {
    const n = Math.max(Number(idc.quantity) || 0, Math.ceil(text.length / 2));
    const b = Buffer.alloc(n * 2);
    b.write(text, 'latin1');
    for (let i = 0; i < n; i += 1) map.set(a + i, b.readUInt16BE(i * 2));
  } else if (Array.isArray(idc.range)) {
    const [lo, hi] = idc.range[0].map(Number);
    map.set(a, Math.round(((lo + hi) / 2) / (Number(idc.scale) || 1)) & 0xffff);
  }
  return map;
}

// SunSpec-Modellkette (Scan, Auflösung, M160) für Fronius und SolarEdge: „SunS“ bei 40000, dann Modellköpfe
// [id, Länge] bis 0xFFFF. `without` lässt Modelle weg (fehlendes Modell → Punkt abgeschaltet, erneuter Scan nach 60 s).
function sunspecChain(manufacturer, without = []) {
  const MODELS = {
    fronius: [[1, 66], [113, 60], [120, 26], [123, 24], [124, 24], [160, 88]],
    'solaredge-storedge': [[1, 66], [103, 50], [203, 105]],
  }[manufacturer];
  const map = new Map();
  if (!MODELS) return map;
  map.set(40000, 0x5375); map.set(40001, 0x6e53);
  let cursor = 40002;
  const data = {};
  for (const [id, len] of MODELS.filter(([id]) => !without.includes(id))) {
    map.set(cursor, id); map.set(cursor + 1, len);
    data[id] = cursor + 2;
    cursor += 2 + len;
  }
  map.set(cursor, 0xffff); map.set(cursor + 1, 0);
  if (data[160]) { map.set(data[160] + 2, 0xffff); map.set(data[160] + 6, 4); } // DCW_SF −1, N = 4 Module
  // 84694cce: M160-Skalenfaktoren DCA/DCV/DCWH (+0/+1/+3) gültig, damit die MPPT-Zusatzwerte rechenbar sind.
  if (data[160]) { map.set(data[160], 0xfffe); map.set(data[160] + 1, 0xffff); map.set(data[160] + 3, 0); }
  if (data[203]) map.set(data[203] + 20, 0xffff); // W_SF des Zählers −1
  return map;
}

function word(seed, cycle, unit, addr, i, special) {
  let h = (seed * 7 + cycle * 2654435761 + unit * 40503 + addr * 97 + i * 7919) >>> 0;
  h ^= h >>> 13; h = Math.imul(h, 0x5bd1e995) >>> 0; h = (h ^ (h >>> 15)) >>> 0; // vorzeichenlos (Codex da386b6 P2)
  const a = addr + i;
  if (special.ident?.has(a) && special.identMode?.(cycle) === 'ok') return special.ident.get(a);
  if (special.regIdent?.has(a) && special.identMode?.(cycle) === 'ok') return special.regIdent.get(a);
  if (special.chain?.has(a) && (!special.chainUnits || special.chainUnits.includes(unit))) return special.chain.get(a);
  // Sungrow: Typcode 5000 (Draht 4999) eines unterstützten Hybrid-WR (SH10RT), sonst Zufall (fremdes Gerät).
  if (special.sungrowType != null && a === 4999) return special.sungrowType;
  if (special.dirs.has(a)) {
    const vals = special.dirs.get(a);
    return h % 17 === 0 ? 7 : vals[h % vals.length];
  }
  if (special.sfs.has(a)) return [0xfffe, 0xffff, 0, 1][h % 4];
  const r = h % 100;
  if (r < 4) return 0xffff;
  if (r < 7) return 0;
  if (r < 9) return 0x7fff;
  if (r < 11) return 0x8000;
  if (r < 60) return h % 3000;
  return h & 0xffff;
}

const MANUFACTURERS = ['alphaess-smile', 'e3dc', 'foxess-h1', 'fronius', 'goodwe-et', 'growatt-sph', 'huawei-sun2000', 'kostal-plenticore', 'lg-ess-home', 'sma-speedwire', 'sofar', 'solaredge-storedge', 'solax-g4', 'solis', 'sungrow', 'deye-hp3', 'deye-lp1', 'deye-lv', 'victron'];
const scenarios = [];
for (const m of MANUFACTURERS) {
  scenarios.push({ id: `${m}-einspeisung`, manufacturer: m, cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' } }, seed: 1, fail: 'none', ident: () => 'ok' });
  scenarios.push({ id: `${m}-bezug-fehler`, manufacturer: m, cfg: { gridPositiveMeans: 'grid_import', victron: { host: '127.0.0.1' } }, seed: 2, fail: 'some', ident: () => 'zufall' });
}
// Sungrow: erkannter Hybrid-WR (SH10RT) mit zweitem WR (nur lesend, Aggregation an); Takt 5 s.
for (const s of scenarios) if (s.id === 'sungrow-einspeisung') s.sungrowType = 0xe03;
scenarios.push({
  id: 'sungrow-zwei-wr', manufacturer: 'sungrow', seed: 4, fail: 'none', step: 5000, ident: () => 'zufall', sungrowType: 0xe03,
  cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' }, optimizer: { batteryCapacityWh: 9600 },
    sungrow: { secondInverter: { host: '127.0.0.2', aggregateTelemetry: true, batteryCapacityWh: 4800 } } },
  second: { failTicks: [6, 7, 8, 9] },
});
// M37: zwei WR, Master-SoC nur alle 12 s gelesen (pollEveryMs, Takt 5 s) und mit Lesefehlern – ausgelassene Takte
// behalten den zuletzt geprüften Wert, ein Takt ohne Wert macht den Master „unbekannt“.
scenarios.push({
  id: 'sungrow-zwei-wr-soc-takt', manufacturer: 'sungrow', seed: 15, fail: 'some', step: 5000, ident: () => 'zufall', sungrowType: 0xe03,
  cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' }, optimizer: { batteryCapacityWh: 9600 },
    sungrow: { secondInverter: { host: '127.0.0.2', aggregateTelemetry: true, batteryCapacityWh: 4800 } } },
  mutate: (c) => { c.points.soc.pollEveryMs = 12000; },
  second: { failTicks: [3] },
});
// SunSpec: fehlendes Modell 124 (SoC) bzw. 160 (Akku) – Punkt abgeschaltet, Scan alle 60 s erneut (Takt 20 s).
scenarios.push({ id: 'fronius-modell-fehlt', manufacturer: 'fronius', cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' } }, seed: 5, fail: 'none', step: 20000, ident: () => 'ok', sunspecWithout: [124] });
scenarios.push({ id: 'fronius-ohne-m160', manufacturer: 'fronius', cfg: { gridPositiveMeans: 'grid_import', victron: { host: '127.0.0.1' } }, seed: 6, fail: 'some', ident: () => 'ok', sunspecWithout: [160] });
scenarios.push({ id: 'solaredge-storedge-ohne-zaehler', manufacturer: 'solaredge-storedge', cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' } }, seed: 7, fail: 'none', step: 20000, ident: () => 'ok', sunspecWithout: [203] });
// SunSpec-Skalenfaktor außerhalb des Modells (sfOffset 200 ≥ Länge 105): Zählerfehler statt falscher Skala.
scenarios.push({ id: 'solaredge-storedge-sf-ausserhalb', manufacturer: 'solaredge-storedge', cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' } }, seed: 8, fail: 'none', ident: () => 'ok', mutate: (c) => { c.meter.sunspec.sfOffset = 200; } });
// SunSpec je Verbindung (E11): SoC auf Unit 126 mit eigener Frist (eigene Scan-Gruppe vor victron.*), einmal mit und
// einmal ohne Modellkette auf Unit 126 (Scan scheitert dort, alle 60 s erneut; Takt 20 s).
// minSocPct dazu auf Unit 126 mit längerer Frist: die Gruppe scannt mit der längsten (5000 ms, Codex 11a346f P3).
const soc126 = (c) => { c.points.soc.unitId = 126; c.points.soc.timeoutMs = 3000; c.points.minSocPct.unitId = 126; c.points.minSocPct.timeoutMs = 5000; };
scenarios.push({ id: 'fronius-zweite-unit', manufacturer: 'fronius', cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' } }, seed: 9, fail: 'none', ident: () => 'ok', mutate: soc126 });
scenarios.push({ id: 'fronius-zweite-unit-ohne-kette', manufacturer: 'fronius', cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' } }, seed: 10, fail: 'none', step: 20000, ident: () => 'ok', mutate: soc126, chainUnits: [1] });
// SunSpec-Zählerphasen (E3c): zwei Phasen im Modell 203 (eine mit eigenem sfOffset), eine mit fehlendem Modell.
scenarios.push({
  id: 'solaredge-storedge-phasen', manufacturer: 'solaredge-storedge', cfg: { gridPositiveMeans: 'grid_import', victron: { host: '127.0.0.1' } }, seed: 11, fail: 'some', ident: () => 'ok',
  mutate: (c) => { c.meter.phases = [{ sunspec: { model: 203, offset: 17 } }, { sunspec: { model: 203, offset: 18, sfOffset: 20 } }, { sunspec: { model: 999, offset: 1 } }]; },
});
// A24 (84694cce): Wanduhr springt zurück (Takt 6: −1 h) bzw. vor (Takt 14: +2 h) – Takte mit pollEveryMs, SunSpec-Suche
// und Kennungsregister laufen monoton weiter. Takt 20 s, damit pollEveryMs-Punkte (30–60 s) mehrfach fällig werden.
for (const m of ['alphaess-smile', 'solaredge-storedge', 'victron']) {
  scenarios.push({
    id: `${m}-uhrsprung`, manufacturer: m, cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' } }, seed: 12, fail: 'none', step: 20000,
    ident: () => 'ok', jumps: { 6: -3_600_000, 14: 7_200_000 },
  });
}
// Kennungsregister (identify.kind 'register'): passt, passt nicht (Zufall, endgültig bzw. Wiederholung bei range), stumm.
for (const m of ['deye-hp3', 'huawei-sun2000', 'goodwe-et', 'solis']) {
  scenarios.push({
    id: `${m}-kennungsregister`, manufacturer: m, cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' } }, seed: 13, fail: 'none', step: 30000,
    ident: (c) => (c < 3 ? 'zufall' : c < 6 ? 'stumm' : 'ok'),
  });
}
// MPPT mit Zusatzreihen (logExtras) und ausgeschlossenem Modul 2.
scenarios.push({
  id: 'fronius-mppt-extras', manufacturer: 'fronius', cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' } }, seed: 14, fail: 'some', ident: () => 'ok',
  mutate: (c) => { c.points.mppt.logExtras = true; c.points.mppt.excludeModules = [2]; },
});

// E10: Kennungsprobe wechselt (Takt 60 s, everyMs 10 min): passt, passt nicht, nicht lesbar (Nachtest hält das Ergebnis), passt wieder.
for (const m of ['e3dc', 'kostal-plenticore', 'solaredge-storedge']) {
  scenarios.push({
    id: `${m}-kennung`, manufacturer: m, cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' } }, seed: 3, fail: 'none', step: 60000,
    ident: (c) => (c < 6 ? 'ok' : c < 12 ? 'zufall' : c < 16 ? 'stumm' : 'ok'),
  });
}

const out = [];
for (const sc of scenarios) {
  fakeNow = 1_763_600_000_000;
  fakeMono = 50_000;
  const cfg = effective(sc.manufacturer, sc.cfg);
  if (sc.mutate) sc.mutate(cfg);
  // Vor dem ersten Takt festhalten: der SunSpec-Scan löst Adressen in der Config auf (Node mutiert sie).
  const cfgBefore = structuredClone(cfg);
  const special = specialRegs(cfg);
  special.ident = identityRegs(cfg);
  special.regIdent = registerIdentRegs(cfg);
  special.identMode = sc.ident;
  special.sungrowType = sc.sungrowType ?? null;
  special.chain = sunspecChain(sc.manufacturer, sc.sunspecWithout);
  special.chainUnits = sc.chainUnits ?? null;
  const state = {
    meter: { ok: false, updatedAt: 0, raw: [], grid_l1_w: 0, grid_l2_w: 0, grid_l3_w: 0, grid_total_w: 0, error: null },
    victron: { errors: {}, updatedAt: 0 },
    dvRegs: new Array(8).fill(0),
    energy: { day: '', importWh: 0, exportWh: 0, costEur: 0, revenueEur: 0, lastTs: 0 },
    ctrl: {},
  };
  let cycle = 0;
  let reqs = [];
  const queue = [];
  let busy = false;
  const pump = () => {
    if (busy || !queue.length) return;
    busy = true;
    const job = queue.shift();
    setImmediate(() => {
      busy = false;
      const r = job.r;
      let error = null;
      // Fehlerbild: jeder 5. Takt eine Zeitüberschreitung am Zähler, jeder 7. an der zweiten Anfrage des Takts.
      if (sc.fail === 'some' && cycle % 5 === 3 && r.address === cfg.meter?.address && r.unitId === (cfg.meter?.unitId ?? r.unitId)) error = 'modbus timeout';
      if (sc.fail === 'some' && cycle % 7 === 4 && job.index === 1) error = 'modbus timeout';
      if (sc.fail === 'some' && cycle % 9 === 6 && job.index === 2) error = 'modbus exception 2';
      if ((special.ident.has(r.address) || special.regIdent.has(r.address)) && sc.ident(cycle) === 'stumm') error = 'modbus timeout';
      const words = error ? null : Array.from({ length: Number(r.quantity) }, (_, i) => word(sc.seed, cycle, Number(r.unitId) || 0, Number(r.address), i, special));
      const t = Number(r.timeoutMs);
      reqs[job.index] = { unitId: Number(r.unitId), fc: Number(r.fc), address: Number(r.address), quantity: Number(r.quantity), atomic: job.atomic,
        timeoutMs: Number.isFinite(t) && t > 0 ? t : null, words, error };
      if (error) job.reject(new Error(error)); else job.resolve(words);
      pump();
    });
  };
  const transport = {
    type: 'modbus',
    mbRequest: (r, opts) => {
      if (![1, 2, 3, 4].includes(Number(r.fc))) return Promise.reject(new Error(`modbus read: fc ${r.fc} ist keine Lese-Funktion`));
      return new Promise((resolve, reject) => {
        const index = reqs.length;
        reqs.push(null);
        queue.push({ r: { ...r }, atomic: opts?.atomic === true, index, resolve, reject });
        pump();
      });
    },
  };
  // Zweiter Sungrow-WR: eigener Lesedienst mit eigenem (Fake-)Transport, je Takt einmal vor dem Poll.
  let reqs2 = [];
  const second = sc.second ? createSungrowSecond({ state, getCfg: () => cfg, pushLog: () => {} }, {
    now: () => fakeNow,
    transport: {
      type: 'modbus',
      mbRequest: async (r) => {
        const req = { host: r.host, port: r.port, unitId: r.unitId, fc: r.fc, address: r.address, quantity: r.quantity, timeoutMs: r.timeoutMs };
        const error = sc.second.failTicks.includes(cycle) ? 'modbus timeout' : null;
        const words = error ? null : Array.from({ length: Number(r.quantity) }, (_, i) => word(sc.seed + 100, cycle, Number(r.unitId) || 0, Number(r.address), i, special));
        reqs2.push({ ...req, words, error });
        if (error) throw new Error(error);
        return words;
      },
    },
  }) : null;
  const poller = createPoller({
    state, getCfg: () => cfg, transport, pushLog: () => {},
    energyPath: path.join(os.tmpdir(), `dvhub-rs-p3b-energy-${process.pid}.json`),
    onPollComplete: () => {}, epexNowNext: () => ({ current: { ct_kwh: 0 } }),
  });
  const cycles = [];
  const NAMES = ['soc', 'batteryPowerW', 'pvPowerW', 'acPvL1W', 'acPvL2W', 'acPvL3W', 'acPv2L1W', 'acPv2L2W', 'acPv2L3W', 'gridSetpointW', 'minSocPct',
    'activeSocLimitPct', 'maxDischargeW', 'acInputLimitA', 'selfConsumptionW', 'deviceMaxChargeW', 'deviceMaxDischargeW', 'deviceMaxChargeA',
    'deviceMaxDischargeA', 'feedExcessDcPv', 'dontFeedExcessAcPv'];
  for (cycle = 0; cycle < 24; cycle += 1) {
    reqs = [];
    reqs2 = [];
    if (second) await second.tick();
    await poller.requestPoll();
    for (let i = 0; i < 20; i += 1) await new Promise((r) => setImmediate(r));
    const v = state.victron;
    const pick = (o, ks) => Object.fromEntries(ks.filter((k) => o[k] !== undefined).map((k) => [k, o[k]]));
    const num = (x) => (typeof x === 'number' && Number.isNaN(x) ? 'NaN' : x);
    cycles.push({
      now: fakeNow,
      mono: fakeMono,
      requests: reqs,
      meter: pick(state.meter, ['ok', 'raw', 'grid_l1_w', 'grid_l2_w', 'grid_l3_w', 'grid_total_w', 'error', 'consecutiveErrors', 'source']),
      dvRegs: state.dvRegs.slice(0, 5),
      victron: {
        values: Object.fromEntries(NAMES.filter((k) => v[k] !== undefined).map((k) => [k, num(v[k])])),
        fieldUpdatedAt: { ...(v.fieldUpdatedAt || {}) },
        errors: { ...(v.errors || {}) },
        unknownFields: v.unknownFields ?? [],
        identityProbe: v.identityProbe ?? null,
        device: sc.manufacturer !== 'sungrow' ? (v.device ?? null) : undefined,
        mppt: v.mppt === undefined ? undefined : v.mppt,
        sungrow: sc.manufacturer === 'sungrow' ? (() => {
          const o = pick(v, ['device', 'runningState', 'runningStateText', 'emergencyCharge', 'sungrowMasterBatteryW', 'sungrowMasterPvW',
            'sungrowMasterSocPct', 'socFloorPct', 'sungrowMasterLoadW', 'sungrowSystemPvW', 'sungrowSystemBatteryW', 'sungrowSystemLoadW',
            'sungrowSecond', 'gridVoltage', 'sungrowSocUncertain', 'sungrowMasterSocRawPct']);
          if (o.sungrowSecond) { const { health, ...rest } = o.sungrowSecond; o.sungrowSecond = rest; }
          return o;
        })() : undefined,
        derived: pick(v, ['pvAcW', 'pvTotalW', 'gridImportW', 'gridExportW', 'batteryChargeW', 'batteryDischargeW', 'selfConsumptionDerived',
          'solarDirectUseW', 'solarToBatteryW', 'solarToGridW', 'gridDirectUseW', 'gridToBatteryW', 'batteryDirectUseW', 'batteryToGridW']),
      },
      nextDelayMs: state.meter.nextRetryAt != null ? state.meter.nextRetryAt - fakeNow : null,
      secondRequests: second ? reqs2 : undefined,
    });
    fakeNow += sc.step ?? 2000;
    fakeMono += sc.step ?? 2000;
    if (sc.jumps?.[cycle + 1] != null) fakeNow += sc.jumps[cycle + 1];
  }
  out.push({ id: sc.id, manufacturer: sc.manufacturer, effectiveConfig: cfgBefore, cycles });
}
Date.now = realNow;
performance.now = realPerfNow;
process.stdout.write(JSON.stringify({ source: 'polling.js createPoller, FIFO-Fake-Transport (eine Anfrage zur Zeit), Fake-Uhr +2 s/Takt, monotone Uhr (performance.now) mit, Uhrsprünge nur an der Wanduhr', refCommit, scenarios: out }) + '\n');
