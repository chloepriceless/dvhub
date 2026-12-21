// transport-mqtt.js der gepinnten Referenz: Cache, Frische (Wanduhr/monoton), Summen, Netz, Netzspannung, Alarme,
// DVhub-Schema mit HTTP-Push, Payload-Parser, Topic-Karten, Broker-Wahl, Verbindungsablauf mit Fake-Client.
// Uhren: Date.now und performance.now werden je Schritt gesetzt (Wanduhr kann springen, Monotonuhr nicht).
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/transport-mqtt.mjs > testdata/vectors/transport_mqtt.json
// Braucht node_modules (mqtt) im Referenz-Worktree (Symlink, nach dem Lauf wieder entfernen).
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { performance } from 'node:perf_hooks';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'transport-mqtt.js'))) throw new Error('DVHUB_NODE_REF fehlt');
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

let WALL = 1_765_000_000_000;
let MONO = 50_000;
Date.now = () => WALL;
performance.now = () => MONO;
delete process.env.DVHUB_READ_ONLY;
console.warn = () => {};
console.log = () => {};
console.error = () => {};

const T = await import(path.join(REF, 'transport-mqtt.js'));
const P = 'c0619ab1';
const READ_NAMES = ['meter_l1', 'meter_l2', 'meter_l3', 'meter_total', 'soc', 'batteryPowerW', 'pvPowerW', 'pvTotalInput', 'acPvL1W',
  'acPvL2W', 'acPvL3W', 'selfConsumptionW', 'gridSetpointW', 'minSocPct', 'activeSocLimitPct', 'acInputLimitA', 'chargeCurrentA',
  'maxDischargeW', 'feedExcessDcPv', 'dontFeedExcessAcPv'];
const clean = (x) => (x === undefined ? { $undefined: true } : JSON.parse(JSON.stringify(x)));

function snapshot(t) {
  const cached = Object.fromEntries(READ_NAMES.map((n) => [n, clean(t.getCached(n))]));
  return {
    cached,
    grid: clean(t.readGrid()),
    gridVoltage: clean(t.readGridVoltage()),
    alarms: clean(t.getAlarmValues()),
    inputStatus: clean(t.inputStatus()),
    inputStatusWall: clean(t.inputStatus(WALL)),
  };
}

function runCache(id, victron, steps, options = {}) {
  WALL = 1_765_000_000_000; MONO = 50_000;
  const ev = [];
  const t = T.createMqttTransport(victron, { ...options, onEvent: (e, d, l) => ev.push({ event: e, details: d, level: l }) });
  const out = [];
  for (const s of steps) {
    if (s.wall != null) WALL += s.wall;
    if (s.mono != null) MONO += s.mono;
    let r;
    if (s.op === 'msg') r = clean(t._onMessage(s.topic, Buffer.from(s.payload), { retain: !!s.retain }));
    else if (s.op === 'ingest') r = clean(t.ingest(s.input, s.value, s.nowMs ?? undefined));
    out.push({ step: s, result: r, events: ev.splice(0), after: snapshot(t) });
  }
  return { id, victron, staleMaxAgeMs: t.staleMaxAgeMs, brokerMode: t.brokerMode, schema: t.schema,
    readTopics: t._readTopics(), writeTopics: t._writeTopics(), steps: out };
}

const N = (path2) => `N/${P}/${path2}`;
const venus = { host: '192.168.1.19', transport: 'mqtt', mqtt: { portalId: P } };
const m = (topic, payload, extra = {}) => ({ op: 'msg', topic, payload: typeof payload === 'string' ? payload : JSON.stringify(payload), ...extra });

const scenarios = [];
scenarios.push(runCache('venus-basis', venus, [
  m(N('system/0/Ac/Grid/L1/Power'), { value: 1200.5 }, { mono: 10, wall: 10 }),
  m(N('system/0/Ac/Grid/L2/Power'), { value: -300 }),
  m(N('system/0/Ac/Grid/L3/Power'), '42'),
  m(N('system/0/Dc/Battery/Soc'), { value: 77.5 }),
  m(N('system/0/Dc/Battery/Power'), { value: -1500 }),
  m(N('system/0/Dc/Pv/Power'), { value: 3200 }),
  m(N('system/0/Ac/PvOnGrid/L1/Power'), { value: 100 }),
  m(N('system/0/Ac/Consumption/L1/Power'), { value: 400 }, { mono: 500, wall: 500 }),
  m(N('system/0/Ac/Consumption/L3/Power'), { value: 250 }),
  m(N('settings/0/Settings/CGwacs/AcPowerSetPoint'), { value: -40 }),
  m(N('settings/0/Settings/CGwacs/AcInputLimit'), { value: 40 }),
  m(N('settings/0/Settings/CGwacs/OvervoltageFeedIn'), { value: 1 }),
  { op: 'none', mono: 89_000, wall: 89_000 },
  { op: 'none', mono: 600, wall: 600 },
  m(N('system/0/Ac/Grid/L1/Power'), { value: 1300 }),
  { op: 'none', mono: 400, wall: 400 },
]));
scenarios.push(runCache('retained-und-formate', venus, [
  m(N('system/0/Dc/Battery/Soc'), { value: 80 }, { retain: true }),
  m(N('system/0/Dc/Battery/Soc'), '{"value":"55.5"}'),
  m(N('system/0/Dc/Battery/Power'), '"7"'),
  m(N('system/0/Dc/Battery/Power'), ' 1e3 '),
  m(N('system/0/Dc/Pv/Power'), '{"value":null}'),
  m(N('system/0/Ac/Grid/L1/Power'), 'abc'),
  m(N('system/0/Ac/Grid/L2/Power'), ''),
  m(N('system/0/Ac/Grid/L3/Power'), 'true'),
  m(N('system/0/Ac/Grid/L3/Power'), '{"value":"  "}'),
  m(N('system/0/Ac/Grid/L3/Power'), '{"v":3}'),
  m(N('system/0/Ac/Grid/L3/Power'), 'NaN'),
  m(N('system/0/Ac/Grid/L3/Power'), '[1]'),
  m(N('system/0/Ac/Grid/L3/Power'), '{"value":1e400}'),
  m(N('system/0/Ac/Grid/L3/Power'), '-0'),
  m(N('system/0/Ac/Grid/L1/Power'), '{"value": -952}'),
]));
scenarios.push(runCache('uhrsprung-monoton', venus, [
  m(N('system/0/Dc/Battery/Soc'), { value: 60 }),
  m(N('system/0/Ac/Grid/L1/Power'), { value: 10 }),
  { op: 'none', wall: -3_600_000, mono: 1000 },
  { op: 'none', wall: 7_200_000, mono: 1000 },
  { op: 'none', wall: 0, mono: 88_500 },
  { op: 'none', wall: 0, mono: 1000 },
]));
scenarios.push(runCache('verbrauch-phasen', venus, [
  m(N('system/0/Ac/Consumption/L1/Power'), { value: 100 }),
  { op: 'none', mono: 50_000, wall: 50_000 },
  m(N('system/0/Ac/Consumption/L2/Power'), { value: 200 }),
  { op: 'none', mono: 45_000, wall: 45_000 },
  m(N('system/0/Ac/Consumption/L1/Power'), { value: 110 }),
  m(N('system/0/Ac/Consumption/L2/Power'), { value: null }),
]));
scenarios.push(runCache('alarme', venus, [
  m(N('vebus/276/Alarms/HighTemperature'), { value: 1 }),
  m(N('vebus/276/Alarms/L1/Overload'), { value: 2 }),
  m(N('vebus/276/VebusError'), { value: 0 }),
  m(N('battery/512/Alarms/LowVoltage'), { value: null }),
  m(N('battery/512/Alarms/HighTemperature'), { value: 0 }),
  m(N('solarcharger/0/Alarms/LowVoltage'), { value: 1 }),
  m(N('battery/512'), { value: 1 }),
  m(`R/${P}/vebus/276/Alarms/X`, { value: 1 }),
  { op: 'none', mono: 90_001, wall: 90_001 },
  m(N('vebus/276/Alarms/HighTemperature'), { value: 0 }),
]));
scenarios.push(runCache('netzspannung', venus, [
  m(N('grid/31/Ac/L1/Voltage'), { value: 231.2 }),
  m(N('grid/31/Ac/L2/Voltage'), { value: 230.1 }),
  m(N('grid/31/Ac/Frequency'), { value: 50.01 }, { mono: 100, wall: 100 }),
  m(N('grid/30/Ac/L1/Voltage'), { value: 229.9 }),
  m(N('grid/__proto__/Ac/L1/Voltage'), { value: 1 }),
  m(N('grid/1234567/Ac/L1/Voltage'), { value: 1 }),
  m(N('grid/30/Ac/L1/Current'), { value: 5 }),
  m(N('grid/30/Ac/L1/Voltage'), { value: null }),
  m(N('grid/30/Ac/L1/Voltage'), { value: null }, { mono: 10, wall: 10 }),
  { op: 'none', mono: 90_000, wall: 90_000 },
  m(N('grid/31/Ac/L1/Voltage'), { value: null }),
  m(N('grid/31/Ac/L2/Voltage'), { value: null }),
  { op: 'none', mono: 1000, wall: 1000 },
  { op: 'none', mono: 90_000, wall: 90_000 },
]));
scenarios.push(runCache('netzspannung-einphasig', venus, [
  m(N('grid/40/Ac/L2/Voltage'), { value: null }),
  m(N('grid/40/Ac/L3/Voltage'), { value: null }),
  m(N('grid/40/Ac/L1/Voltage'), { value: 230 }),
  { op: 'none', mono: 91_000, wall: 91_000 },
  m(N('grid/40/Ac/L2/Voltage'), { value: null }),
  m(N('grid/40/Ac/L1/Voltage'), { value: null }),
]));
const dvhub = { host: '192.168.1.19', transport: 'mqtt', mqtt: { schema: 'dvhub', topicPrefix: '/myhub/', broker: 'mqtt://10.0.0.5:1884' } };
scenarios.push(runCache('dvhub-schema', dvhub, [
  m('myhub/input/grid/l1_w', '100'),
  m('myhub/input/grid/l2_w', '200'),
  m('myhub/input/grid/total_w', '{"value":350}'),
  m('myhub/input/pv/total_w', '5000'),
  m('myhub/input/consumption/total_w', '900', { retain: true }),
  m('myhub/input/consumption/l1_w', '300'),
  { op: 'ingest', input: 'battery_soc', value: 66 },
  { op: 'ingest', input: 'battery_power', value: '-1200' },
  { op: 'ingest', input: 'pv_total', value: 'x' },
  { op: 'ingest', input: 'gibtsnicht', value: 1 },
  { op: 'ingest', input: 'consumption_total', value: 950, nowMs: 1_765_000_000_000 - 30_000 },
  m('myhub/input/pv/dc_w', '4000'),
  m('myhub/input/control/grid_setpoint_w', '-40'),
  m('myhub/input/grid/total_w', 'nix'),
  { op: 'none', mono: 61_000, wall: 61_000 },
  { op: 'none', mono: 29_500, wall: 29_500 },
]));
scenarios.push(runCache('dvhub-ohne-praefix', { transport: 'mqtt', mqtt: { schema: 'dvhub', staleMaxAgeMs: 0 } }, [
  m('dvhub/input/grid/l3_w', '5'),
  { op: 'none', mono: 10_000_000, wall: 10_000_000 },
], { defaultBroker: 'mqtt://127.0.0.1:1883' }));
for (const [i, mq] of [{ keepaliveIntervalMs: 10_000 }, { keepaliveIntervalMs: 60_000 }, { staleMaxAgeMs: 5000 }, { staleMaxAgeMs: '7000' },
  { staleMaxAgeMs: null }, { keepaliveIntervalMs: 'x' }, { qos: '1' }].entries()) {
  scenarios.push(runCache(`frische-konfig-${i}`, { host: 'gx', mqtt: { portalId: P, ...mq } }, [
    m(N('system/0/Dc/Battery/Soc'), { value: 1 }),
    { op: 'none', mono: 6000, wall: 6000 },
    { op: 'none', mono: 84_000, wall: 84_000 },
    { op: 'none', mono: 90_000, wall: 90_000 },
  ]));
}

// Reine Funktionen
const payloads = ['42', '-0', ' 5 ', '', '   ', '{"value":3}', '{"value":null}', '{"value":"3.5"}', '{"value":" "}', '{"value":true}',
  '"7"', 'true', 'null', '[1]', '{}', 'abc', 'NaN', 'Infinity', '1e3', '0x10', '{"value":1e400}', '1e400', '{"value": -1.5e-3}', '  {"value":2} '];
const parse = payloads.map((p) => ({ payload: p, value: clean(T.parseMqttPayload(p)) }));
const topicMaps = {
  venus: T.buildVenusTopicMaps(P), venusEmpty: T.buildVenusTopicMaps(''),
  dvhub: ['', '/', 'haus', '/haus/', '//a/b//', null, undefined].map((p) => ({ prefix: p ?? null, maps: T.buildDvhubTopicMaps(p) })),
};
const inputKeys = T.DVHUB_INPUT_KEYS;
const fresh = [];
for (const [e, max, now] of [[{ value: 1, ts: 1000 }, 500, 1400], [{ value: 1, ts: 1000 }, 500, 1501], [{ value: null, ts: 1000 }, 500, 1000],
  [{ value: 0, ts: 1000 }, 0, 99999], [{ value: 0, ts: 1000 }, -1, 99999], [{ value: 0, ts: 1000 }, 'x', 99999], [null, 500, 1000],
  [{ value: 1, ts: 0 }, 500, 400], [{ value: '', ts: 1000 }, 500, 1000]]) fresh.push({ entry: e, maxAgeMs: max, nowMs: now, fresh: T.mqttCacheEntryFresh(e, max, now) });
const sums = [];
for (const [entries, max, now] of [[[{ value: 1, ts: 100 }, null, { value: 2, ts: 50 }], 1000, 200], [[null, null, null], 1000, 200],
  [[{ value: 1, ts: 100 }, { value: 2, ts: 10 }], 50, 100], [[{ value: '3', ts: 100 }, { value: null, ts: 90 }], 1000, 100],
  [[{ value: 'x', ts: 100 }], 1000, 100]]) sums.push({ entries, maxAgeMs: max, nowMs: now, sum: clean(T.sumConsumptionEntries(entries, max, now)) });

// Broker-Wahl und Verbindungsablauf (Fake-Client)
async function connectRun(id, victron, options = {}, script = []) {
  WALL = 1_765_000_000_000; MONO = 50_000;
  const events = [];
  const calls = [];
  let fake = null;
  const connectFn = (url, opts) => {
    const handlers = {};
    fake = {
      connected: false,
      on(ev, fn) { (handlers[ev] ??= []).push(fn); return this; },
      emit(ev, ...a) { for (const fn of handlers[ev] || []) fn(...a); },
      subscribe(topics, o, cb) { calls.push({ op: 'subscribe', topics, opts: o }); cb?.(script.includes('subscribe-error') ? new Error('not authorized') : null); },
      publish(topic, payload, o) { calls.push({ op: 'publish', topic, payload: String(payload), opts: o ?? null }); },
      end() { calls.push({ op: 'end' }); this.connected = false; },
      reconnect() { calls.push({ op: 'reconnect' }); },
      removeAllListeners() {},
    };
    calls.push({ op: 'connect', url, opts: { ...opts, password: opts.password ? '***' : undefined } });
    return fake;
  };
  const t = T.createMqttTransport(victron, { ...options, connectFn, onEvent: (e, d, l) => events.push({ event: e, details: d, level: l }) });
  let initResult = 'pending';
  const p = t.init().then(() => { initResult = 'ok'; }, (e) => { initResult = `err:${e.message}`; });
  const timeline = [];
  for (let i = 0; i < 200 && !fake && initResult === 'pending'; i++) await new Promise((r) => setTimeout(r, 1));
  for (const s of script) {
    if (s === 'subscribe-error') continue;
    if (typeof s === 'object' && s.wall) { WALL += s.wall; MONO += s.wall; continue; }
    if (!fake) break;
    if (s === 'connect') { fake.connected = true; fake.emit('connect'); }
    else if (s === 'close') { fake.connected = false; fake.emit('close'); }
    else if (s === 'error') fake.emit('error', new Error('connect ECONNREFUSED 10.0.0.5:1884'));
    else if (s === 'error2') fake.emit('error', new Error('read ECONNRESET'));
    await Promise.resolve();
    timeline.push({ after: s, initResult });
  }
  await Promise.race([p, new Promise((r) => setTimeout(r, 20))]);
  // Schreiben (nicht im Lese-Modus) – Topic und Nutzlast
  let write = null;
  try { write = clean(await t.mqttWrite('gridSetpointW', -40)); } catch (e) { write = { error: e.message }; }
  let writeUnknown = null;
  try { writeUnknown = clean(await t.mqttWrite('feedExcessDcPv', 1)); } catch (e) { writeUnknown = { error: e.message }; }
  await t.destroy();
  return { id, victron, options: { defaultBroker: options.defaultBroker ?? null, defaultBrokerAuth: options.defaultBrokerAuth ? { username: options.defaultBrokerAuth.username ?? null, password: options.defaultBrokerAuth.password ? '***' : null } : null },
    brokerMode: t.brokerMode, initResult, calls, events, timeline, write, writeUnknown };
}
const connects = [];
connects.push(await connectRun('venus-ohne-broker', { host: '192.168.1.19', mqtt: { portalId: P } }, {}, ['connect', 'close', 'connect', 'error2', 'error2']));
connects.push(await connectRun('venus-eigener-broker-mit-zugang', { host: 'gx', mqtt: { portalId: P, broker: 'mqtt://user:pass@10.0.0.5:1884/x', username: 'u', password: 'p', qos: 1 } }, {}, ['connect']));
connects.push(await connectRun('venus-mqtts', { host: 'gx', mqtt: { portalId: P, broker: 'mqtts://gx.local:8883', rejectUnauthorized: true } }, {}, ['connect']));
connects.push(await connectRun('venus-abo-fehler', { host: 'gx', mqtt: { portalId: P } }, {}, ['subscribe-error', 'connect']));
connects.push(await connectRun('venus-verbindungsfehler', { host: 'gx', mqtt: { portalId: P } }, {}, ['error']));
connects.push(await connectRun('dvhub-push-only', { mqtt: { schema: 'dvhub' } }, {}, []));
connects.push(await connectRun('dvhub-hub-broker', { mqtt: { schema: 'dvhub', topicPrefix: 'h' } }, { defaultBroker: 'mqtt://127.0.0.1:1883', defaultBrokerAuth: { username: 'hub', password: 'pw', rejectUnauthorized: false } }, ['connect']));
connects.push(await connectRun('dvhub-eigener-broker', { mqtt: { schema: 'dvhub', broker: 'mqtt://10.1.1.1', username: 'x' } }, { defaultBroker: 'mqtt://127.0.0.1:1883', defaultBrokerAuth: { username: 'hub' } }, ['connect']));
connects.push(await connectRun('venus-ohne-portal', { host: 'gx', mqtt: {} }, {}, ['connect']));

process.stdout.write(`${JSON.stringify({ refCommit, portalId: P, scenarios, parse, topicMaps, inputKeys, fresh, sums, connects }, null, 1)}\n`);
process.exit(0);
