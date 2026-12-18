// Node-Seite der PV-Strings-Vektoren (services/pv-strings/index.js @84694cce): reine Funktionen über synthetische
// Eingaben und der Dienst gegen Attrappen (Abrufe nach Regeln, Ablage im Speicher, Pausen sofort, Uhr gestellt).
// Aufgezeichnet je Schritt: Ergebnis, Abrufe (URL + Kopfzeilen), Ablage-Aufrufe, Protokoll, Pausen. Nur erfundene
// Werte, keine Netzanfrage. Aufruf:
//   TZ=Europe/Berlin node pv-strings-node.mjs <node-dvhub-dir> ../data/pv-strings-node.json.gz
import fs from 'node:fs';
import zlib from 'node:zlib';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const [dir, outFile] = process.argv.slice(2);
const pv = await import(pathToFileURL(path.join(dir, 'services/pv-strings/index.js')).href);

function rng(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const rnd = rng(1208);
const pick = (a) => a[Math.floor(rnd() * a.length)];
const clone = (v) => JSON.parse(JSON.stringify(v));

// ── reine Funktionen ──────────────────────────────────────────────────────────────────────────────────────────────
const pure = [];
const hosts = ['192.168.1.50', '192.168.1.50:8080', '10.0.0.1', '172.16.0.1', '172.32.0.1', '169.254.1.1', '8.8.8.8',
  'symo.local', 'Symo.Local', ' fronius.lan ', 'fronius', 'localhost', 'localhost:80', 'a.home.arpa', 'home.arpa', 'x.fritz.box',
  'fritz.box', 'example.com', 'http://192.168.1.5', '192.168.1.5/x', '256.1.1.1', '192.168.1', '192.168.01.050', '-a.local',
  'a-.local', 'a..local', '', null, 7, 'a:', 'a:123456', 'a:1:2', 'x.internal', 'my-box', 'ÄÖ.local', '192.168.1.1:0',
  '10.0.0.1:65535', 'a.box', '.box', 'A.LAN', '0.0.0.0', '127.0.0.1', '192.168.1.255.1'];
for (const h of hosts) pure.push({ f: 'normalizeFroniusHost', in: h, out: pv.normalizeFroniusHost(h) });

const srcSamples = [
  { id: 'Sued-A', label: 'Süd A', kind: 'victron_vrm_tracker', instance: 288, tracker: 0, kwp: 4.5 },
  { id: 'sued-b', kind: 'victron_vrm_tracker', instance: '288', tracker: '1', kwp: '3,2' },
  { id: 'sued-b', kind: 'victron_vrm_tracker', instance: 288, tracker: 2 },
  { id: 'nord', kind: 'fronius_mppt', host: '192.168.1.50', mppt: 1, kwp: 9 },
  { id: 'nord2', kind: 'fronius_mppt', host: 'example.com', mppt: 2 },
  { id: 'nord3', kind: 'fronius_mppt', host: 'symo.local', mppt: 5 },
  { id: 'nord4', kind: 'fronius_mppt', host: 'symo.local', mppt: 2.0, kwp: -1 },
  { id: 'x', kind: 'victron_vrm_tracker', instance: -1, tracker: 0 },
  { id: 'y', kind: 'victron_vrm_tracker', instance: 1.5, tracker: 0 },
  { id: 'z', kind: 'victron_vrm_tracker', instance: 1, tracker: 8 },
  { id: '_bad', kind: 'victron_vrm_tracker', instance: 1, tracker: 0 },
  { id: 'a'.repeat(33), kind: 'victron_vrm_tracker', instance: 1, tracker: 0 },
  { id: 'a'.repeat(32), kind: 'victron_vrm_tracker', instance: 1, tracker: 0, label: 'L'.repeat(90) },
  { id: 'w', kind: 'other', instance: 1, tracker: 0 },
  { id: 5, kind: 'victron_vrm_tracker', instance: true, tracker: null, kwp: true },
  { id: 'emoji', kind: 'victron_vrm_tracker', instance: 0, tracker: 7, label: '☀️'.repeat(50) },
  null, 'text', [1, 2],
  { id: 'v2', kind: 'victron_vrm_tracker', instance: [3], tracker: '0x1', kwp: '1e1' },
];
for (let i = 0; i < 60; i += 1) {
  const n = Math.floor(rnd() * 8);
  const sources = Array.from({ length: n }, () => clone(pick(srcSamples)));
  const groups = Array.from({ length: Math.floor(rnd() * 4) }, () => ({
    id: pick(['g1', 'G2', 'sued-a', 'nord', 'gruppe', '', 'g1']),
    label: pick([undefined, 'Gruppe', 12]),
    members: Array.from({ length: Math.floor(rnd() * 4) }, () => pick(['sued-a', 'SUED-A', 'sued-b', 'nord', 'nord4', 'emoji', 'fehlt', 5, null])),
  }));
  const cfg = { pvStrings: { sources, groups: rnd() < 0.1 ? 'kaputt' : groups } };
  const s = pv.resolvePvStringSources(cfg);
  pure.push({ f: 'resolve', in: cfg, out: { sources: s, groups: pv.resolvePvStringGroups(cfg, s) } });
}
pure.push({ f: 'resolve', in: {}, out: { sources: pv.resolvePvStringSources({}), groups: pv.resolvePvStringGroups({}) } });

for (let i = 0; i < 40; i += 1) {
  const pts = [];
  const step = pick([60, 60, 60, 120, 300, 30, 61]);
  const start = 1781244000 + Math.floor(rnd() * 600);
  for (let t = start; t < start + 3600; t += step) {
    if (rnd() < 0.15) continue;
    pts.push(rnd() < 0.05 ? pick([[t, null], [t], 'x', [String(t), '12.5'], [t, 'abc'], [t, -40]]) : [t, Math.round(rnd() * 3000 * 10) / 10]);
  }
  if (rnd() < 0.3) pts.reverse();
  pure.push({ f: 'aggregateToSlots', in: pts, out: pv.aggregateToSlots(pts) });
}
pure.push({ f: 'aggregateToSlots', in: [], out: pv.aggregateToSlots([]) });

const zones = ['Europe/Berlin', 'UTC', 'Europe/London', 'Europe/Helsinki', 'Europe/Lisbon'];
const instants = [Date.UTC(2026, 2, 29, 0, 59, 59), Date.UTC(2026, 2, 29, 1, 0, 0), Date.UTC(2026, 9, 25, 0, 30), Date.UTC(2026, 9, 25, 1, 0),
  Date.UTC(2026, 9, 25, 1, 30), Date.UTC(2026, 11, 31, 23, 59, 59, 999), Date.UTC(2026, 5, 15, 10, 7, 33, 500), Date.UTC(2000, 0, 1)];
for (const tz of zones) {
  for (const ms of instants) pure.push({ f: 'isoWithOffset', in: [ms, tz], out: pv.isoWithOffset(ms, tz) });
  for (const d of ['2026-03-29', '2026-03-30', '2026-10-25', '2026-10-26', '2026-06-15', '2024-02-29', '2026-12-31']) {
    pure.push({ f: 'localMidnightS', in: [d, tz], out: pv.localMidnightS(d, tz) });
    pure.push({ f: 'localDate', in: [pv.localMidnightS(d, tz) - 1, tz], out: pv.localDate(pv.localMidnightS(d, tz) - 1, tz) });
  }
}
for (const [d, n] of [['2026-03-28', 1], ['2026-12-31', 1], ['2024-03-01', -1], ['2026-01-01', -730], ['2026-06-15', 0]]) {
  pure.push({ f: 'shiftDate', in: [d, n], out: pv.shiftDate(d, n) });
}
for (const tz of ['Europe/Berlin', 'UTC']) {
  const rows = [];
  for (let i = 0; i < 30; i += 1) {
    const ms = Date.UTC(2026, 9, 24, 23, 0) + i * 900_000;
    rows.push({ ts: new Date(ms).toISOString(), value: pick([0, 12.5, 12.4999, -3, 1500.5, null, 'x', 2.5]) });
  }
  rows.push({ ts: 'kaputt', value: 1 });
  pure.push({ f: 'buildPvnodeCsv', in: [rows, tz], out: pv.buildPvnodeCsv(rows, { timeZone: tz }) });
  const slots = rows.map((r) => ({ ts: r.ts, kWh: r.value === null ? null : (typeof r.value === 'number' ? r.value / 100 : r.value) }));
  pure.push({ f: 'buildMpptPvnodeCsv', in: [slots, tz], out: pv.buildMpptPvnodeCsv(slots, { timeZone: tz }) });
}
for (const v of [0, 1, 999, 1000, 1.5, -1, '3', null, 'x', 12]) pure.push({ f: 'isMpptModule', in: v, out: pv.isMpptModule(v) });
for (const v of [0, 0.25, -1, null, 'x', '1.5', 1e-9]) pure.push({ f: 'slotKwhToAvgW', in: v, out: pv.slotKwhToAvgW(v) });

// ── Attrappen ─────────────────────────────────────────────────────────────────────────────────────────────────────
function makeEnv(sc) {
  const rec = [];
  let now = Date.parse(sc.now);
  let cfg = clone(sc.cfg);
  const samples = new Map(); // `${key}|${ms}|${res}` -> {key, ms, value, res}
  const put = (key, ms, value, res) => samples.set(`${key}|${ms}|${res}`, { key, ms, value, res });
  for (const [key, ts, value, res] of sc.data?.samples || []) put(key, Date.parse(ts), value, res);
  const slots = clone(sc.data?.slots || []);
  const rules = clone(sc.rules || []).map((r) => ({ ...r, used: 0 }));
  const fetchImpl = async (url, opts) => {
    rec.push(['fetch', url, opts?.headers || {}]);
    const rule = rules.find((r) => url.includes(r.contains));
    if (!rule) throw new Error(`keine Regel: ${url}`);
    const reply = rule.replies[Math.min(rule.used, rule.replies.length - 1)];
    rule.used += 1;
    if (reply.throw) throw new Error(reply.throw);
    return { ok: reply.status >= 200 && reply.status < 300, status: reply.status,
      json: async () => { if ('text' in reply) return JSON.parse(reply.text); return clone(reply.body); } };
  };
  const store = {
    async writeSamples(rows) {
      rec.push(['writeSamples', clone(rows)]);
      for (const r of rows) put(r.seriesKey, Date.parse(r.ts), r.value, r.resolutionSeconds);
    },
    async querySeries(args) {
      rec.push(['querySeries', clone(args)]);
      const s = Date.parse(args.start); const e = Date.parse(args.end);
      const keys = new Set(args.seriesKeys);
      return [...samples.values()].filter((x) => keys.has(x.key) && x.ms >= s && x.ms < e && x.res <= (args.maxResolution ?? 900))
        .sort((a, b) => a.ms - b.ms || (a.key < b.key ? -1 : a.key > b.key ? 1 : 0))
        .map((x) => ({ key: x.key, ts: new Date(x.ms), value: Number(x.value), unit: 'W', resolution: x.res }));
    },
    async seriesStats(args) {
      rec.push(['seriesStats', clone(args)]);
      const out = Object.fromEntries(args.seriesKeys.map((k) => [k, { count: 0, firstTs: null, lastTs: null }]));
      const s = args.start ? Date.parse(args.start) : -Infinity; const e = args.end ? Date.parse(args.end) : Infinity;
      for (const x of [...samples.values()].sort((a, b) => a.ms - b.ms)) {
        if (!(x.key in out) || x.res !== args.resolution || x.ms < s || x.ms >= e) continue;
        const o = out[x.key];
        o.count += 1;
        o.firstTs = o.firstTs || new Date(x.ms).toISOString();
        o.lastTs = new Date(x.ms).toISOString();
      }
      return out;
    },
    async readMaterializedSeries(args) {
      rec.push(['readMaterializedSeries', clone(args)]);
      const s = Date.parse(args.start); const e = Date.parse(args.end);
      const kinds = args.sourceKinds;
      const rows = slots.filter((r) => args.seriesKeys.includes(r.seriesKey) && Date.parse(r.ts) >= s && Date.parse(r.ts) < e
        && r.kWh !== null && kinds.includes(r.sourceKind))
        .sort((a, b) => Date.parse(a.ts) - Date.parse(b.ts) || (a.seriesKey < b.seriesKey ? -1 : a.seriesKey > b.seriesKey ? 1 : 0));
      const rank = (k) => kinds.indexOf(k);
      const best = new Map();
      for (const r of rows) { const k = `${r.ts}|${r.seriesKey}`; const c = best.get(k); if (!c || rank(r.sourceKind) < rank(c.sourceKind)) best.set(k, r); }
      const seen = new Set(); const out = [];
      for (const r of rows) { const k = `${r.ts}|${r.seriesKey}`; if (seen.has(k)) continue; seen.add(k); const b = best.get(k);
        out.push({ seriesKey: b.seriesKey, ts: new Date(Date.parse(b.ts)).toISOString(), sourceKind: b.sourceKind, kWh: Number(b.kWh), unit: 'kWh' }); }
      return out;
    },
  };
  const ctx = {
    getCfg: () => cfg,
    pushLog: (ev, d) => rec.push(['log', ev, clone(d)]),
    fetchImpl,
    sleep: async (ms) => { rec.push(['sleep', ms]); },
    now: () => now,
    telemetryStore: sc.noStore ? null : store,
  };
  return { rec, ctx, setNow: (v) => { now = Date.parse(v); }, setCfg: (c) => { cfg = clone(c); } };
}

const settle = async () => { for (let i = 0; i < 20; i += 1) await new Promise((r) => setImmediate(r)); };

async function runScenario(sc) {
  const env = makeEnv(sc);
  const svc = pv.createPvStringsService(env.ctx);
  const out = [];
  for (const st of sc.steps) {
    const from = env.rec.length;
    let result;
    try {
      switch (st.op) {
        case 'setNow': env.setNow(st.now); result = null; break;
        case 'setCfg': env.setCfg(st.cfg); result = null; break;
        case 'syncWindow': result = await svc.syncWindow(st.start, st.end, { skip: new Set(st.skip || []) }); break;
        case 'syncRecent': result = await svc.syncRecent(); break;
        case 'backfill': result = await svc.backfill(st.days === undefined ? {} : { days: st.days }); break;
        case 'overview': result = await svc.overview({ days: st.days ?? 14, wait: st.wait ?? true }); await settle(); break;
        case 'readSeries': result = await svc.readSeries(st.id, { start: st.start, end: st.end }); break;
        case 'exportCsv': {
          const r = await svc.readSeries(st.id, { start: st.start, end: st.end });
          result = r ? pv.buildPvnodeCsv(r.rows, { timeZone: env.ctx.getCfg().schedule?.timezone || 'Europe/Berlin' }) : null;
          break;
        }
        case 'mpptOverview': result = await svc.mpptOverview(st.active || [], st.days === undefined ? {} : { days: st.days }); break;
        case 'readMpptSeries': {
          const r = await svc.readMpptSeries(st.n, { start: st.start, end: st.end });
          result = r ? { ...r, csv: pv.buildMpptPvnodeCsv(r.rows, { timeZone: env.ctx.getCfg().schedule?.timezone || 'Europe/Berlin' }) } : null;
          break;
        }
        case 'discover': result = await svc.discover(); break;
        case 'discoverFronius': result = await svc.discoverFronius(st.host); break;
        case 'getStatus': result = svc.getStatus(); break;
        default: throw new Error(`op ${st.op}`);
      }
      out.push({ result: result === undefined ? null : clone(result), rec: clone(env.rec.slice(from)) });
    } catch (e) {
      out.push({ throw: e.message, rec: clone(env.rec.slice(from)) });
    }
  }
  return out;
}

// ── Szenarien (erfundene Daten) ─────────────────────────────────────────────────────────────────────────────────────
const DAY = '2026-06-15';
function vrmGraph(attrs, startS, endS, seed) {
  const r = rng(seed);
  const meta = {}; const data = {};
  attrs.forEach(([attrId, code, name], i) => {
    meta[attrId] = { code, ...(name ? { customName: [name] } : {}) };
    const pts = [];
    for (let t = startS; t < endS; t += 60) {
      if (r() < 0.04) continue;
      pts.push([t, r() < 0.01 ? null : Math.round(r() * 2500 * (i + 1)) / 10]);
    }
    data[attrId] = pts;
  });
  return { success: true, records: { meta, data } };
}
function froniusDay(date, mppts, seed, { tz = 'Europe/Berlin', from = 5 * 3600, to = 21 * 3600 } = {}) {
  const r = rng(seed);
  const off = pv.isoWithOffset(pv.localMidnightS(date, tz) * 1000, tz).slice(19);
  const ch = {};
  for (const m of mppts) {
    const cur = {}; const volt = {};
    for (let k = from; k <= to; k += 300) {
      if (r() < 0.03) continue;
      cur[String(k)] = Math.round(r() * 900) / 100;
      volt[String(k)] = r() < 0.02 ? null : Math.round(300 + r() * 200);
    }
    ch[`Current_DC_String_${m}`] = { Unit: 'A', Values: cur };
    ch[`Voltage_DC_String_${m}`] = { Unit: 'V', Values: volt };
  }
  return { Head: { Status: { Code: 0, Reason: '' } }, Body: { Data: { 'inverter/1': { Start: `${date}T00:00:00${off}`, End: `${date}T23:59:59${off}`, Data: ch } } } };
}
const t0 = pv.localMidnightS('2026-06-13');
const t1 = pv.localMidnightS('2026-06-16');
const baseCfg = {
  schedule: { timezone: 'Europe/Berlin' },
  telemetry: { historyImport: { vrmPortalId: '123456', vrmToken: 'tok-erfunden' } },
  pvStrings: {
    enabled: true,
    sources: [
      { id: 'sued-a', label: 'Süd A', kind: 'victron_vrm_tracker', instance: 288, tracker: 0, kwp: 4.5 },
      { id: 'sued-b', kind: 'victron_vrm_tracker', instance: 288, tracker: 1, kwp: 4.5 },
      { id: 'garten', kind: 'victron_vrm_tracker', instance: 289, tracker: 0 },
      { id: 'nord-1', kind: 'fronius_mppt', host: '192.168.1.50', mppt: 1, kwp: 9 },
      { id: 'nord-2', kind: 'fronius_mppt', host: '192.168.1.50', mppt: 2 },
    ],
    groups: [{ id: 'sued', label: 'Süd gesamt', members: ['sued-a', 'sued-b'] }, { id: 'mix', members: ['sued-a', 'nord-1'] }],
  },
};
const graph288 = vrmGraph([['442', 'PVP0', 'Süd A'], ['443', 'PVP1'], ['999', 'X']], t0, t1, 1);
const graph289 = vrmGraph([['500', 'PVP0']], t0, t1, 2);
const froniusRules = ['2026-06-13', '2026-06-14', '2026-06-15'].map((d, i) => ({
  contains: `GetArchiveData.cgi?Scope=System&StartDate=${d}`, replies: [{ status: 200, body: froniusDay(d, [1, 2], 10 + i) }] }));
const scenarios = [];
scenarios.push({
  name: 'laufend',
  now: '2026-06-15T10:07:31Z',
  cfg: baseCfg,
  rules: [
    { contains: 'instance=288', replies: [{ status: 200, body: graph288 }] },
    { contains: 'instance=289', replies: [{ status: 200, body: graph289 }] },
    // Heute liefert der Wechselrichter nur bis 10:00 (Ortszeit) – danach Lücke, kein 0-W-Auffüllen (Tag läuft noch).
    { contains: `StartDate=${DAY}`, replies: [{ status: 200, body: froniusDay(DAY, [1, 2], 12, { to: 10 * 3600 }) }] },
    ...froniusRules,
  ],
  steps: [
    { op: 'syncWindow', start: pv.localMidnightS(DAY), end: 1781518800 },
    { op: 'syncRecent' },
    { op: 'getStatus' },
    { op: 'syncRecent' },
    { op: 'overview', days: 14, wait: true },
    { op: 'setNow', now: '2026-06-15T11:07:31Z' },
    { op: 'overview', days: 14, wait: true },
    { op: 'overview', days: 3, wait: true },
    { op: 'readSeries', id: 'sued', start: '2026-06-15T00:00:00.000Z', end: '2026-06-15T12:00:00.000Z' },
    { op: 'readSeries', id: 'fehlt', start: '2026-06-15T00:00:00.000Z', end: '2026-06-15T12:00:00.000Z' },
    { op: 'exportCsv', id: 'nord-1', start: '2026-06-14T00:00:00.000Z', end: '2026-06-16T00:00:00.000Z' },
    { op: 'setNow', now: '2026-06-16T08:00:00Z' },
    { op: 'overview', days: 14, wait: true },
  ],
});
scenarios.push({
  name: 'nachladen',
  now: '2026-06-15T10:07:31Z',
  cfg: baseCfg,
  rules: [
    { contains: 'instance=288', replies: [{ status: 429 }, { throw: 'fetch failed' }, { status: 200, body: graph288 },
      { status: 200, body: { success: true, records: { meta: { 1: { code: 'PVP0' } }, data: { 1: [] } } } }] },
    { contains: 'instance=289', replies: [{ status: 200, body: { success: true, records: { meta: {}, data: {} } } }] },
    { contains: 'StartDate=2026-06-15', replies: [{ status: 200, body: froniusDay('2026-06-15', [1, 2], 20) }] },
    { contains: 'StartDate=2026-06-14', replies: [{ status: 500 }, { status: 200, text: 'kaputt' }, { status: 200, body: { Head: { Status: { Code: 8, Reason: 'Kanal fehlt' } } } }, { status: 200, body: froniusDay('2026-06-14', [1], 21) }] },
    { contains: 'StartDate=', replies: [{ status: 200, body: { Head: { Status: { Code: 0 } }, Body: { Data: {} } } }] },
  ],
  steps: [
    { op: 'backfill', days: 9 },
    { op: 'getStatus' },
    { op: 'overview', days: 14, wait: true },
    { op: 'backfill', days: '2' },
  ],
});
scenarios.push({
  name: 'nachladen-abbruch',
  now: '2026-06-15T10:07:31Z',
  cfg: { ...baseCfg, pvStrings: { ...baseCfg.pvStrings, backfillDays: 3, sources: baseCfg.pvStrings.sources.slice(0, 2) } },
  rules: [{ contains: 'instance=288', replies: [{ status: 200, body: graph288 }, { status: 503 }] }],
  steps: [{ op: 'backfill' }, { op: 'getStatus' }, { op: 'backfill', days: 0 }, { op: 'getStatus' }],
});
scenarios.push({
  name: 'ohne-strings',
  now: '2026-06-15T10:07:31Z',
  cfg: { pvStrings: { enabled: true } },
  rules: [],
  steps: [
    { op: 'syncWindow', start: t0, end: t1 }, { op: 'syncRecent' }, { op: 'backfill', days: 2 }, { op: 'getStatus' },
    { op: 'overview', days: 14, wait: false }, { op: 'discover' },
    { op: 'setCfg', cfg: { pvStrings: { enabled: false } } }, { op: 'syncRecent' },
    { op: 'setCfg', cfg: { pvStrings: { enabled: 'true', sources: baseCfg.pvStrings.sources } } }, { op: 'syncRecent' },
  ],
});
scenarios.push({
  name: 'vrm-fehlt-und-ungueltig',
  now: '2026-06-15T10:07:31Z',
  cfg: { ...baseCfg, telemetry: {}, pvStrings: { ...baseCfg.pvStrings, sources: baseCfg.pvStrings.sources.slice(0, 3) } },
  rules: [],
  steps: [
    { op: 'syncWindow', start: t0, end: t1 }, { op: 'discover' },
    { op: 'setCfg', cfg: { ...baseCfg, telemetry: { historyImport: { vrmPortalId: 'kein gültiger wert!', vrmToken: 't' } } } },
    { op: 'syncWindow', start: t0, end: t1 }, { op: 'discover' }, { op: 'syncRecent' }, { op: 'getStatus' },
  ],
});
scenarios.push({
  name: 'erkennen',
  now: '2026-06-15T10:07:31Z',
  cfg: baseCfg,
  rules: [
    { contains: '/diagnostics', replies: [
      { status: 200, body: { success: true, records: [
        { instance: 289, code: 'PVn1', Device: 'Solar Charger', formattedValue: 'Garten' },
        { instance: 288, code: 'PVe0', Device: 'Solar Charger', formattedValue: 'Enabled' },
        { instance: 288, code: 'PVn0', Device: 'Solar Charger', formattedValue: 'Süd A' },
        { instance: 288, code: 'PVP1', Device: 'Solar Charger' },
        { instance: 288, code: 'PVe1', Device: 'Solar Charger', formattedValue: 'Disabled' },
        { instance: 12, code: 'PVn0', Device: 'Battery Monitor', formattedValue: 'nix' },
        { instance: 288, code: 'PVX0', Device: 'Solar Charger' },
        { instance: '7', code: 'PVe3', Device: 'MPPT solar', formattedValue: 'enabled' },
        { code: 'PVn2', Device: 'Solar' },
      ] } },
      { status: 401 }, { throw: 'fetch failed' }] },
    { contains: '192.168.1.50/components', replies: [
      { status: 200, body: { Body: { Data: { 'inverter/1': { attributes: { 'Nameplate.cnt-dc': '3' }, channels: { Power_DC_String_1: 1234.6, Power_DC_String_2: null } } } } } },
      { status: 200, body: { Body: { Data: {} } } }, { status: 404 }, { throw: 'connect ECONNREFUSED' },
      { status: 200, body: { Body: { Data: { 0: { attributes: { 'Nameplate.cnt-dc': 9 }, channels: {} } } } } },
      { status: 200, body: { Body: { Data: { 0: { channels: { Power_DC_String_1: '12.5' } } } } } }] },
  ],
  steps: [
    { op: 'discover' }, { op: 'discover' }, { op: 'discover' },
    { op: 'discoverFronius', host: '192.168.1.50' }, { op: 'discoverFronius', host: '192.168.1.50' },
    { op: 'discoverFronius', host: '192.168.1.50' }, { op: 'discoverFronius', host: '192.168.1.50' },
    { op: 'discoverFronius', host: '192.168.1.50' }, { op: 'discoverFronius', host: '192.168.1.50' },
    { op: 'discoverFronius', host: 'example.com' },
  ],
});
const mpptSlots = [];
for (let i = 0; i < 400; i += 1) {
  const ms = Date.UTC(2026, 2, 27, 0, 0) + i * 900_000;
  for (const [k, kinds] of [['pv_mppt_1_w', ['local_live']], ['pv_mppt_2_w', ['local_live', 'vrm_import']], ['pv_mppt_3_w', ['vrm_import']]]) {
    if (rnd() < 0.05) continue;
    for (const kind of kinds) mpptSlots.push({ seriesKey: k, ts: new Date(ms).toISOString(), sourceKind: kind, kWh: rnd() < 0.02 ? null : Math.round(rnd() * 2000) / 1000 });
  }
}
scenarios.push({
  name: 'mppt',
  now: '2026-03-31T12:00:00Z',
  cfg: { schedule: { timezone: 'Europe/Berlin' }, pvStrings: { mppt: { labels: { 2: 'Ost', 10: 'Zehn', 1000: 'zu groß' }, kwp: { 1: 4.2, 3: '0', 5: 'x' } } } },
  data: { slots: mpptSlots },
  rules: [],
  steps: [
    { op: 'mpptOverview', active: [1, 2, '4', 0, 2.5] },
    { op: 'mpptOverview', active: [], days: 2 },
    { op: 'readMpptSeries', n: 2, start: '2026-03-28T00:00:00.000Z', end: '2026-03-30T00:00:00.000Z' },
    { op: 'readMpptSeries', n: 1000, start: '2026-03-28T00:00:00.000Z', end: '2026-03-30T00:00:00.000Z' },
    { op: 'setCfg', cfg: { pvStrings: { mppt: { labels: { 1: '' } } } } },
    { op: 'mpptOverview', active: [] },
  ],
});
scenarios.push({
  name: 'umstellung',
  now: '2026-10-26T09:00:00Z',
  cfg: { ...baseCfg, pvStrings: { ...baseCfg.pvStrings, sources: baseCfg.pvStrings.sources.slice(3), groups: [{ id: 'nord', members: ['nord-1', 'nord-2'] }] } },
  rules: ['2026-10-24', '2026-10-25', '2026-10-26', '2026-03-28', '2026-03-29'].map((d, i) => ({
    contains: `StartDate=${d}`, replies: [{ status: 200, body: froniusDay(d, [1, 2], 30 + i, { from: 7 * 3600, to: 17 * 3600 }) }] })),
  steps: [
    { op: 'syncWindow', start: pv.localMidnightS('2026-10-24'), end: Date.parse('2026-10-26T09:00:00Z') / 1000 },
    { op: 'overview', days: 3, wait: true },
    { op: 'exportCsv', id: 'nord', start: '2026-10-25T00:00:00.000Z', end: '2026-10-26T00:00:00.000Z' },
    { op: 'setNow', now: '2026-03-29T12:00:00Z' },
    { op: 'syncWindow', start: pv.localMidnightS('2026-03-28'), end: Date.parse('2026-03-29T12:00:00Z') / 1000 },
  ],
});
scenarios.push({
  name: 'abdeckung-wartet',
  now: '2026-06-15T10:07:31Z',
  cfg: baseCfg,
  data: { samples: [['pv_string_sued-a_w', '2026-06-01T10:00:00Z', 100, 300], ['pv_string_sued-a_w', '2026-06-14T10:00:00Z', 200, 300],
    ['pv_string_sued-a_w', '2026-06-15T09:00:00Z', 300, 300], ['pv_string_sued-a_w', '2026-06-15T09:00:00Z', 300, 900],
    ['pv_string_nord-1_w', '2026-06-15T09:05:00Z', 33.3, 300]] },
  rules: [],
  steps: [
    { op: 'overview', days: 14, wait: false },
    { op: 'overview', days: 14, wait: false },
    { op: 'setNow', now: '2026-06-16T11:07:31Z' },
    { op: 'overview', days: 14, wait: false },
    { op: 'setCfg', cfg: { ...baseCfg, pvStrings: { ...baseCfg.pvStrings, groups: [] } } },
    { op: 'overview', days: 14, wait: false },
  ],
});
scenarios.push({
  name: 'ohne-ablage',
  noStore: true,
  now: '2026-06-15T10:07:31Z',
  cfg: baseCfg,
  rules: [
    { contains: 'instance=288', replies: [{ status: 200, body: graph288 }] },
    { contains: 'instance=289', replies: [{ status: 200, body: graph289 }] },
    ...froniusRules,
  ],
  steps: [{ op: 'syncRecent' }, { op: 'overview', days: 14, wait: true }, { op: 'readSeries', id: 'sued', start: '2026-06-15T00:00:00.000Z', end: '2026-06-16T00:00:00.000Z' },
    { op: 'mpptOverview', active: [1] }],
});

for (const sc of scenarios) sc.out = await runScenario(sc);
fs.writeFileSync(outFile, zlib.gzipSync(JSON.stringify({ pure, scenarios })));
console.log(`rein ${pure.length}, Szenarien ${scenarios.length}, Schritte ${scenarios.reduce((a, s) => a + s.steps.length, 0)}`);
