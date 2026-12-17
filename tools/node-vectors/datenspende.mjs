// Golden-Vektoren für P16 Datenspende aus Node @84694cce (services/datenspende/{client,history,index}.js).
// Aufruf: DVHUB_NODE_REF=<node-worktree>/dvhub node tools/node-vectors/datenspende.mjs > crates/dvhub-ops/testdata/datenspende-vectors.json
// Gestellt: fetch (kein COMSYS-Server), Uhr, Zufall, Datenbank, Datenverzeichnis (Wegwerf-Ordner).
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import { pathToFileURL } from 'node:url';

const ref = process.env.DVHUB_NODE_REF;
const imp = (p) => import(pathToFileURL(path.join(ref, p)).href);
const C = await imp('services/datenspende/client.js');
const H = await imp('services/datenspende/history.js');
const D = await imp('services/datenspende/index.js');
const { isCompleteLocalSlotRow } = await imp('energy-source-rule.js');

const errInfo = (e) => (e && typeof e === 'object' ? { name: e.name, code: e.code ?? null, status: e.status ?? null, message: e.message, serverMessage: e.serverMessage ?? null, step: e.step ?? null, reason: e.reason ?? null, responseKeys: e.responseKeys ?? null } : { value: String(e) });

const classify = [
  [400, { error: 'duplicate_entry', message: 'dup' }], [400, { error: 'invalid_credentials' }], [409, { error: 'taken_username', message: 'x' }],
  [422, { error: 'invalid_credentials' }], [404, { error: 'not_found' }], [405, { error: 'method_not_allowed' }], [500, { error: 'internal_server_error' }],
  [500, { error: 'not_found' }], [401, null], [403, { error: 'x' }], [429, { message: 'slow' }], [502, 'text'], [503, []], [418, { error: 'teapot' }],
  [400, { error: 'bad_request', message: 'Invalid input format: null' }], [301, null], [401, { error: 'unauthorized', message: 12 }],
].map(([status, body]) => ({ status, body, out: errInfo(C.classifyError(status, body)) }));

const R = (meter_id, timestamp, extra) => ({ meter_id, timestamp, ...extra });
const columnar = [
  [R('m1', '2026-12-08T10:00:10Z', { power: 1 }), R('m2', '2026-12-08T10:00:10Z', { power: 2, energy: 3.5 }), R('m1', '2026-12-08T10:00:20Z', { power: 4 })],
  [R('v', '2026-12-08T10:00:20Z', { voltage: 230.1 }), R('v', '2026-12-08T10:00:05Z', { voltage: 231 }), R('m', '2026-12-08T10:00:21Z', { power: -5, energy: null })],
  [R(7, '2026-12-08T10:00:00Z', {}), R(7, '2026-12-08T10:00:01Z', { current: 1.5 }), R(7, '2026-12-08T10:00:02Z', { power: 0 })],
].map((rs) => ({ readings: rs, out: C.columnarPayload(rs) }));

const redact = [
  ['abc geheim123 und geheim123', ['geheim123']], ['kurz abc', ['abc']], ['nix', [null, undefined, '']], [null, ['x']], ['a.b*c a.b*c', ['a.b*c']], ['ÄÖÜ-pass', ['ÄÖÜ-']],
].map(([text, secrets]) => ({ text, secrets, out: D.redactSecrets(text, secrets) }));

const clientTypes = ['victron', 'dvhub', '', null, ' shelly ', 'shelly', 'unknown', 'home_assistant', 42].map((v) => ({ v, out: C.normalizeClientType(v) }));
const reasons = [
  { cause: { code: 'ECONNREFUSED' } }, { code: 'ETIMEDOUT' }, { code: 'ERR_X' }, { name: 'TimeoutError' }, { name: 'AbortError' }, { message: 'x'.repeat(130) }, null,
].map((e) => ({ e, out: C.connectionReason(e) }));

const srcCases = [undefined, null, {}, { gridVoltage: true }, { gridVoltage: 'true', pv: false }, { grid: 0, battery: false, wallbox: true }];
const sources = srcCases.map((s) => ({ sources: s ?? null, enabled: D.enabledSources(s), consented: ['gridL1', 'gridL3', 'grid', 'tile:x'].map((k) => D.readingConsented(s, k)) }));

const meta = (o) => JSON.stringify(o);
const slotRows = [
  { slot_start_utc: '2026-12-08T10:00:00Z', series_key: 'grid_import_w', source_kind: 'vrm_import', unit: 'kWh', value_num: 0.5, meta_json: null },
  { slot_start_utc: '2026-12-08T10:00:00Z', series_key: 'grid_import_w', source_kind: 'local_live', unit: 'W', value_num: 1900, meta_json: meta({ coverageS: 895, samples: 179, maxResS: 5 }) },
  { slot_start_utc: '2026-12-08T10:00:00Z', series_key: 'pv_total_w', source_kind: 'local_live', unit: 'W', value_num: 3000, meta_json: meta({ coverageS: 600, samples: 120 }) },
  { slot_start_utc: '2026-12-08T10:00:00Z', series_key: 'pv_total_w', source_kind: 'vrm_import', unit: 'kWh', value_num: 0.7, meta_json: null },
  { slot_start_utc: '2026-12-08T10:00:00Z', series_key: 'battery_charge_w', source_kind: 'vrm_import', unit: 'kWh', value_num: 0.25, meta_json: null },
  { slot_start_utc: '2026-12-08T10:15:00Z', series_key: 'grid_export_w', source_kind: 'vrm_import', unit: 'kWh', value_num: 0.33333, meta_json: null },
  { slot_start_utc: '2026-12-08T10:15:00Z', series_key: 'self_consumption_w', source_kind: 'local_live', unit: 'W', value_num: '512.36', meta_json: { coverageS: 900, samples: 10, maxResS: 120 } },
  { slot_start_utc: '2026-12-08T10:15:00Z', series_key: 'battery_discharge_w', source_kind: 'local_live', unit: 'Wh', value_num: 5, meta_json: null },
  { slot_start_utc: '2026-12-08T09:45:00Z', series_key: 'self_consumption_w', source_kind: 'other', unit: 'W', value_num: 5, meta_json: null },
  { slot_start_utc: 'kaputt', series_key: 'pv_total_w', source_kind: 'vrm_import', unit: 'W', value_num: 5, meta_json: null },
  { slot_start_utc: '2026-12-08T09:45:00Z', series_key: 'battery_charge_w', source_kind: 'local_live', unit: 'W', value_num: 'x', meta_json: 'kaputt' },
  { slot_start_utc: '2026-12-08T09:45:00.000Z', series_key: 'self_consumption_w', source_kind: 'local_live', unit: 'W', value_num: 44.44, meta_json: '{"coverageS":"880","samples":"x"}' },
];
const allSrc = { grid: true, pv: true, load: true, battery: true, mqttTiles: true };
const slotCases = [allSrc, { grid: true }, { pv: true, battery: true }].map((s) => ({ sources: s, out: H.slotRowsToReadings(slotRows, s) }));
const complete = slotRows.map((r) => isCompleteLocalSlotRow(r));
const liveRows = [
  { ts_utc: '2026-12-08T10:00:00.400Z', series_key: 'grid_import_w', value_num: 100, unit: 'W' },
  { ts_utc: '2026-12-08T10:00:00.400Z', series_key: 'grid_export_w', value_num: 30, unit: 'W' },
  { ts_utc: '2026-12-08T10:00:00.900Z', series_key: 'grid_import_w', value_num: 1, unit: 'W' },
  { ts_utc: '2026-12-08T10:00:00.900Z', series_key: 'grid_export_w', value_num: 2, unit: 'W' },
  { ts_utc: '2026-12-08T10:00:05Z', series_key: 'grid_import_w', value_num: 7, unit: 'W' },
  { ts_utc: '2026-12-08T09:59:55Z', series_key: 'pv_total_w', value_num: '2500.04', unit: 'W' },
  { ts_utc: '2026-12-08T10:00:00Z', series_key: 'self_consumption_w', value_num: 400, unit: 'W' },
  { ts_utc: '2026-12-08T10:00:00Z', series_key: 'battery_power_w', value_num: -1200.55, unit: 'W' },
  { ts_utc: '2026-12-08T10:00:00Z', series_key: 'mqtt_tile_abc', value_num: 1.5, unit: 'kW' },
  { ts_utc: '2026-12-08T10:00:00Z', series_key: 'mqtt_tile_t2', value_num: 33, unit: '%' },
  { ts_utc: '2026-12-08T10:00:00Z', series_key: 'mqtt_tile_t3', value_num: 33, unit: null },
  { ts_utc: '2026-12-08T10:00:00Z', series_key: 'pv_total_w', value_num: null, unit: 'W' },
  { ts_utc: 'x', series_key: 'pv_total_w', value_num: 1, unit: 'W' },
];
const liveCases = [allSrc, { grid: true, mqttTiles: false }, { pv: true, load: true }].map((s) => ({ sources: s, out: H.liveRowsToReadings(liveRows, s) }));
const seriesFor = [allSrc, { grid: true }, {}].map((s) => ({ sources: s, slot: H.slotSeriesFor(s), live: H.liveSeriesFor(s, ['a', 'b']) }));

// ── collectSources ───────────────────────────────────────────────────────────
const NOW = 1796724000000; // 2026-12-08T10:40:00Z
const payloadA = {
  victron: { gridImportW: 1200.04, gridExportW: 0, pvTotalW: 3456.78, selfConsumptionW: 800.05, batteryPowerW: -500.44,
    gridVoltage: { l1: 230.04, l2: 0, l3: 231.06, updatedAt: NOW - 3000, phaseAt: { l1: NOW - 1500.7 }, source: 'victron_mqtt' } },
  meter: { grid_total_w: 77 },
};
const devices = [
  { id: 'd1', name: 'Ventilator', online: true, powerW: 55.55, energyTodayWh: 12345.6 },
  { id: 'd2', name: '', online: true, powerW: 10 },
  { id: 'd3', name: 'aus', online: false, powerW: 10 },
  { id: 'd4', name: 'kein', online: true, powerW: null },
];
const tiles = [
  { id: 't1', label: 'Gebläse', online: true, value: '1.25', unit: 'kW' },
  { id: 't2', label: '', online: true, value: 300, unit: ' W ' },
  { id: 't3', label: 'leer', online: true, value: '  ', unit: 'W' },
  { id: 't4', label: 'Temp', online: true, value: 21, unit: '°C' },
  { id: 't5', label: 'off', online: false, value: 5, unit: 'W' },
  { id: 't6', label: 'null', online: true, value: null, unit: 'W' },
];
const evccLps = [{ id: 1, title: 'Hof', chargePowerW: 11000.04 }, { id: 2, chargePowerW: 0 }, { id: 3, chargePowerW: null }];
const mkCtx = (payload, extra = {}) => ({ getCachedRuntimeStatusPayload: () => payload, ...extra });
const deviceService = { getDevices: () => devices };
const familyMqttTiles = { getTiles: () => tiles };
const directWb = { isDirect: () => true, loadpoints: () => [{ id: 1, title: null, chargePowerW: 3700 }], type: () => 'goe', label: () => 'go-e' };
const collectCases = [
  { name: 'alles', payload: payloadA, cfg: { manufacturer: 'victron', devices: [{ id: 'd1', adapter: 'shelly-http' }, { id: 'd2', adapter: 'mqtt' }], datenspende: { sources: { gridVoltage: true } } }, extra: 'evcc' },
  { name: 'ohne_spannung', payload: payloadA, cfg: { devices: [] }, extra: 'direct' },
  { name: 'rueckfall_zaehler_import', payload: { victron: { gridImportW: 5 }, meter: { grid_total_w: -42.06 } }, cfg: { gridPositiveMeans: 'grid_import', datenspende: { sources: { pv: false } } } },
  { name: 'rueckfall_zaehler_export', payload: { victron: {}, meter: { grid_total_w: 42.06 } }, cfg: { gridPositiveMeans: 'feed_in' } },
  { name: 'spannung_alt', payload: { victron: { gridVoltage: { l1: 230, updatedAt: NOW - 120001 } } }, cfg: { datenspende: { sources: { gridVoltage: true } } } },
  { name: 'abgewaehlt', payload: payloadA, cfg: { datenspende: { sources: { grid: false, load: false, devices: false, mqttTiles: false, wallbox: false, battery: false, gridVoltage: true } } }, extra: 'evcc' },
  { name: 'leer', payload: {}, cfg: {} },
].map((c) => {
  const extra = { deviceService, familyMqttTiles };
  if (c.extra === 'evcc') extra.evccIntegration = { getLoadpoints: () => evccLps };
  if (c.extra === 'direct') extra.mainWallbox = directWb;
  return { ...c, out: D.collectSources(mkCtx(c.payload, extra), c.cfg, NOW) };
});

// ── Szenario: Dienst mit gestelltem Server ────────────────────────────────────
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ds-vec-'));
let now = NOW;
let cfg = { manufacturer: 'victron', datenspende: { enabled: false, sources: { gridVoltage: true } } };
let payload = JSON.parse(JSON.stringify(payloadA));
const answers = [];
const sent = [];
let autoMeterSeq = 0;
const fetchImpl = async (url, opt) => {
  let body = opt.body;
  let gz = false;
  if (Buffer.isBuffer(body) && opt.headers['content-encoding'] === 'gzip') { body = zlib.gunzipSync(body); gz = true; }
  const text = body === undefined ? null : Buffer.isBuffer(body) ? body.toString('utf8') : String(body);
  sent.push({ method: opt.method, url, headers: opt.headers, body: text === null ? null : JSON.parse(text), gzip: gz, redirect: opt.redirect });
  // { autoMeters: true }: jede Zähler-Registrierung bekommt eine erzeugte ID, bis eine andere Anfrage kommt.
  let autoN = 0;
  if (answers[0]?.autoMeters) {
    if (/\/meters$/.test(url)) { autoMeterSeq += 1; autoN = autoMeterSeq; }
    else answers.shift();
  }
  if (autoN) return { status: 201, text: async () => JSON.stringify({ meterId: `M-auto-${autoN}` }) };
  const a = answers.shift();
  if (!a) throw Object.assign(new Error('fetch failed'), { cause: { code: 'ECONNREFUSED' } });
  if (a.conn) throw Object.assign(new Error('fetch failed'), { cause: { code: a.conn } });
  return { status: a.status, text: async () => (a.body === undefined ? '' : typeof a.body === 'string' ? a.body : JSON.stringify(a.body)) };
};
const client = C.createDatenspendeClient({ baseUrl: 'http://127.0.0.1:31699/', fetchImpl });
const dbRows = { bounds: { firstSlot: '2026-12-08T09:45:00Z', liveStart: '2026-12-08T10:15:00Z' } };
const db = {
  async query(sql, params) {
    if (sql.includes('min(slot_start_utc)')) return { rows: [{ t: dbRows.bounds.firstSlot }] };
    if (sql.includes('LEAST(')) return { rows: [{ t: dbRows.bounds.liveStart }] };
    if (sql.includes('FROM energy_slots_15m')) return { rows: slotRows.filter((r) => Date.parse(r.slot_start_utc) >= Date.parse(params[0]) && Date.parse(r.slot_start_utc) < Date.parse(params[1])) };
    return { rows: liveRows.filter((r) => Date.parse(r.ts_utc) >= Date.parse(params[1]) && Date.parse(r.ts_utc) < Date.parse(params[2])) };
  },
};
const logs = [];
const ctx = {
  getDataDir: () => dir, getCfg: () => cfg, pushLog: (e, d) => logs.push([e, d]), getCachedRuntimeStatusPayload: () => payload,
  deviceService, familyMqttTiles, evccIntegration: { getLoadpoints: () => evccLps }, db,
};
const svc = D.createDatenspende(ctx, { client, now: () => now, random: () => 0.5, sleep: async () => {} });
const readF = (n) => { try { return JSON.parse(fs.readFileSync(path.join(dir, n), 'utf8')); } catch { return null; } };
const steps = [];
// Schritte als Daten, damit Rust sie genauso abspielt: pre = Liste von Aktionen, call = Aufruf.
const svcCtxDb = db;
async function act(a) {
  if ('now' in a) now = a.now;
  if ('cfg' in a) cfg = JSON.parse(JSON.stringify(a.cfg));
  if ('payload' in a) payload = JSON.parse(JSON.stringify(a.payload));
  if (a.sample) svc.sample();
  if ('db' in a) ctx.db = a.db ? svcCtxDb : null;
}
async function run(c) {
  switch (c.op) {
    case 'status': return svc.status();
    case 'settings': return svc.settings();
    case 'sample': return svc.sample();
    case 'flush': return svc.flush();
    case 'link': return svc.link(c.args);
    case 'linkApiKey': return svc.linkApiKey(c.args);
    case 'linkApiKeyCancel': { const p = svc.linkApiKey(c.args); svc.cancelPendingLink(); return p; }
    case 'unlink': return svc.unlink();
    case 'startBackfill': return svc.startBackfill();
    case 'startBackfillRun': { const r = svc.startBackfill(); await svc.runBackfill(); return r; }
    case 'stopBackfill': return svc.stopBackfill();
    default: throw new Error(c.op);
  }
}
async function step(name, { pre = [], call, ans = [] }) {
  const s = { name, pre: [], call, answers: JSON.parse(JSON.stringify(ans)) };
  for (const a0 of pre) {
    const a = typeof a0 === 'function' ? a0() : a0;
    s.pre.push(JSON.parse(JSON.stringify(a)));
    await act(a);
  }
  answers.push(...ans);
  const b = sent.length; const l = logs.length;
  try { s.result = await run(call); } catch (e) { s.error = errInfo(e); }
  s.sent = sent.slice(b);
  s.log = logs.slice(l);
  s.sidecar = readF(D.SIDECAR_NAME);
  s.queue = readF(D.QUEUE_NAME);
  s.status = svc.status();
  s.leftoverAnswers = answers.length;
  answers.length = 0;
  steps.push(s);
}
const P = () => ({ payload });
const C2 = () => ({ cfg });
const sess = { token: 'tok-ABCDEF', user: { id: 'u-1' } };
await step('status_leer', { pre: [{ now }, C2, P, { db: true }], call: { op: 'status' } });
await step('link_ohne_einwilligung', { call: { op: 'link', args: { mode: 'signup', username: 'anna', password: 'example-pw', consent: false } } });
await step('link_ohne_passwort', { call: { op: 'link', args: { mode: 'signup', username: ' ', password: 'x', consent: true } } });
await step('link_signup_haushalt_fehlt', { call: { op: 'link', args: { mode: 'signup', username: 'anna', password: 'example-pw', consent: true } }, ans: [{ status: 201, body: sess }, { status: 201, body: { name: 'example-pw' } }, { status: 200 }] });
await step('link_signup_server_spiegelt_passwort', { call: { op: 'link', args: { mode: 'signup', username: 'anna', password: 'example-pw', secret: 'sek-9999', consent: true } }, ans: [{ status: 400, body: { error: 'bad_request', message: 'example-pw sek-9999 falsch' } }] });
await step('link_signin_verbindung', { call: { op: 'link', args: { mode: 'signin', username: 'anna', password: 'example-pw', consent: true } }, ans: [{ conn: 'ENOTFOUND' }] });
await step('link_signup_ok', { call: { op: 'link', args: { mode: 'signup', username: ' anna ', password: 'example-pw', email: 'a@b.c', consent: true, household: { name: 'Haus', numberInhabitants: '3', zip: '52062', country: 'DE' } } },
  ans: [{ status: 201, body: sess }, { status: 201, body: { household: { id: 'h-1' } } }, { status: 201, body: { id: 'c-1' } }, { status: 201, body: { apiKey: { key: 'KEY-0123456789abcdef' } } }, { status: 200 }] });
await step('sample_aus', { call: { op: 'sample' } });
await step('sample_an', { pre: [() => { cfg.datenspende.enabled = true; return { cfg, now: now + 10_000 }; }], call: { op: 'sample' } });
await step('sample_gleiche_spannung', { pre: [() => { payload.victron.pvTotalW = 3000; return { payload, now: now + 10_000 }; }], call: { op: 'sample' } });
await step('flush_register_und_batch', { pre: [() => ({ now: now + 5_000 })], call: { op: 'flush' },
  ans: [{ status: 201, body: { meterId: 'M-grid' } }, { status: 201, body: { meterId: 'M-l1' } }, { status: 201, body: { meterId: 'M-l3' } }, { status: 201, body: { meterId: 'M-pv' } },
    { status: 201, body: { meterId: 'M-load' } }, { status: 201, body: { meterId: 'M-bat' } }, { status: 400, body: { error: 'bad_request' } }, { status: 201, body: { meterId: 'M-d2' } },
    { status: 201, body: { meterId: 'M-t1' } }, { status: 201, body: { meterId: 'M-t2' } }, { status: 201, body: {} }, { status: 201, body: { meterId: 'M-e2' } },
    { status: 201, body: { accepted: 12, unknownMeters: ['M-e2'] } }] });
const many = [];
for (let i = 0; i < 4; i++) { many.push(() => ({ now: now + 10_000 }), { sample: true }); }
await step('sample_viele', { pre: [...many, () => ({ now: now + 10_000 })], call: { op: 'sample' } });
await step('flush_5xx', { pre: [() => ({ now: now + 1000 })], call: { op: 'flush' }, ans: [{ status: 201, body: { meterId: 'M-evcc1b' } }, { status: 503, body: { error: 'x' } }] });
await step('flush_backoff', { pre: [() => ({ now: now + 10_000 })], call: { op: 'flush' } });
await step('flush_5xx_zu_lange', { pre: [() => ({ now: now + 16 * 60_000 })], call: { op: 'flush' }, ans: [{ status: 500, body: { error: 'internal_server_error' } }] });
await step('flush_auth', { pre: [{ sample: true }, () => ({ now: now + 31_000 })], call: { op: 'flush' }, ans: [{ status: 401, body: { error: 'unauthorized' } }] });
await step('flush_4xx_verwirft', { pre: [() => ({ now: now + 31_000 })], call: { op: 'flush' },
  ans: [{ autoMeters: true }, { status: 400, body: { error: 'bad_request', message: 'nein' } }] });
await step('spannung_zurueckgezogen', { pre: [
  () => { const n = now + 10_000; payload.victron.gridVoltage.updatedAt = n - 1000; payload.victron.gridVoltage.phaseAt = {}; return { now: n, payload }; },
  { sample: true },
  () => { cfg.datenspende.sources = { gridVoltage: false }; return { cfg, now: now + 31_000 }; }],
  call: { op: 'flush' }, ans: [{ autoMeters: true }, { status: 201, body: { accepted: 5, unknownMeters: [] } }] });
await step('settings_status', { pre: [() => { cfg.datenspende.intervalSec = 2; cfg.datenspende.clientType = 'dvhub'; return { cfg }; }], call: { op: 'settings' } });
await step('backfill_start', { call: { op: 'startBackfillRun' },
  ans: [{ status: 201, body: { accepted: 3, unknownMeters: [] } }, { status: 201, body: { accepted: 2 } }, { status: 201, body: { accepted: 1 } }] });
await step('backfill_erneut_fertig', { call: { op: 'startBackfillRun' } });
await step('backfill_stop', { call: { op: 'stopBackfill' } });
await step('unlink', { call: { op: 'unlink' } });
await step('backfill_ohne_link', { call: { op: 'startBackfill' } });
await step('apikey_format', { call: { op: 'linkApiKey', args: { apiKey: 'kurz', consent: true } } });
await step('apikey_ohne_client', { call: { op: 'linkApiKey', args: { apiKey: 'KEY-0123456789abcdef', consent: true } }, ans: [{ status: 200, body: { foo: 1 } }] });
await step('apikey_ok', { call: { op: 'linkApiKey', args: { apiKey: ' KEY-0123456789abcdef ', consent: true } }, ans: [{ status: 200, body: { clientId: 'c-2' } }] });
await step('apikey_abgebrochen', { call: { op: 'linkApiKeyCancel', args: { apiKey: 'KEY-0123456789abcdeX', consent: true } }, ans: [{ status: 200, body: { clientId: 'c-3' } }] });
await step('backfill_ohne_db', { pre: [{ db: false }], call: { op: 'startBackfillRun' } });
fs.rmSync(dir, { recursive: true, force: true });

const fixtures = { devices, tiles, evccLps, now: NOW };
process.stdout.write(JSON.stringify({ fixtures, classify, columnar, redact, clientTypes, reasons, sources, slotRows, complete, slotCases, liveRows, liveCases, seriesFor, collectCases, steps }, null, 1));
