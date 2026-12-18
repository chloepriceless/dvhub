// Prüfwerte P17 für die Familien-Routen aus dem ECHTEN Node-Handler @84694cce (createApiRoutes, fake ctx):
//   cd ~/.worktrees/node-84694cce-17/dvhub && TZ=Europe/Berlin node ~/.worktrees/rs-17/tools/p17/vektoren-familie-routen.mjs \
//     > ~/.worktrees/rs-17/testdata/mobile/familie-routen.json
// Lauscht nur kurz auf 127.0.0.1:31710 (P17-Bereich). Je Anfrage: Status, Antwort, gespeicherte Konfig, Protokoll,
// Dienst-Aufrufe. Die Uhr ist fest.
import path from 'node:path';
import { createServer } from 'node:http';
const base = process.cwd();

const RealDate = Date;
const NOW = RealDate.UTC(2026, 11, 8, 14, 37, 12);
class FakeDate extends RealDate {
  constructor(...a) { if (a.length === 0) super(NOW); else super(...a); }
  static now() { return NOW; }
}
globalThis.Date = FakeDate;

const { createApiRoutes } = await import(path.join(base, 'routes-api.js'));
const TOKEN = 'x'.repeat(64);
const PORT = 31710;

let raw = {};
let saved = [];
let logs = [];
let calls = [];
let opts = {};

const ctx = {
  state: {},
  pushLog: (ev, d, x) => logs.push({ ev, d: d ?? null, x: typeof x === 'string' ? x : (x ? 'actor' : null) }),
  getCfg: () => ({ ...raw, apiToken: TOKEN, allowedHosts: [], corsAllowedOrigins: [] }),
  getRawCfg: () => JSON.parse(JSON.stringify(raw)),
  saveAndApplyConfig: (next) => {
    if (opts.saveFails) throw new Error('disk full');
    saved.push(JSON.parse(JSON.stringify(next)));
    raw = JSON.parse(JSON.stringify(next));
    return { ok: true, restartRequired: !!opts.restartRequired };
  },
  needsSetup: () => false,
  getAppDir: () => process.cwd(),
  getAppVersion: () => ({ versionLabel: 'test' }),
  licenseService: { requirePro: () => true, getStatus: () => ({ pro: true }) },
};

function install(o) {
  opts = o || {};
  delete ctx.deviceService; delete ctx.eosEvccBridge; delete ctx.mainWallbox; delete ctx.evccIntegration;
  delete ctx.telemetryStore; delete ctx.mqttHub; delete ctx.mqttPublisher; delete ctx.mqttCommandSubscriber;
  if (opts.devices) ctx.deviceService = { setDeviceOutput: async (id, on) => { calls.push(['device', id, on]); return id === 'sh1' ? { ok: true, output: on } : opts.deviceEstop ? { ok: false, error: 'emergency_stop_active' } : { ok: false, error: 'unknown_device' }; } };
  if (opts.bridge) ctx.eosEvccBridge = {
    setOverride: async (o) => { calls.push(['setOverride', o]); return opts.stopFails ? { ok: false, error: 'emergency_stop_active' } : opts.stopSoft ? { ok: true, error: 'wallbox_unreachable', override: { kind: 'stop' } } : { ok: true, override: { kind: 'stop' }, result: { ok: true } }; },
    getOverride: () => (opts.override ? { kind: opts.override } : null),
    clearOverride: async () => { calls.push(['clearOverride']); return opts.clearFails ? { ok: false, error: 'emergency_stop_active' } : { ok: true }; },
  };
  if (opts.main) ctx.mainWallbox = { setMode: async (mode, lp) => { calls.push(['mode', mode, Number.isNaN(lp) ? 'NaN' : lp]); return opts.modeError ? { ok: false, error: opts.modeError } : { ok: true, mode }; } };
  if (opts.store) ctx.telemetryStore = { querySeries: async (q) => { calls.push(['query', q]); if (opts.storeFails) throw new Error('db down'); return opts.rows || []; } };
  if (opts.hub) {
    ctx.mqttHub = { restart: async () => { calls.push(['hubRestart']); if (opts.hubFails) throw new Error('no broker'); } };
    ctx.mqttPublisher = { restart: async () => { calls.push(['publisherRestart']); } };
    ctx.mqttCommandSubscriber = { resubscribe: () => { calls.push(['resubscribe']); } };
  }
}

const routes = createApiRoutes(ctx);
const srv = createServer((req, res) => {
  const url = new URL(req.url, `http://${req.headers.host}`);
  Promise.resolve(routes.handleRequest(req, res, url)).catch((e) => { res.writeHead(599); res.end(String(e)); });
});
await new Promise((r) => srv.listen(PORT, '127.0.0.1', r));

async function call(method, p, body) {
  const headers = { authorization: 'Bearer ' + TOKEN };
  if (body !== undefined) headers['content-type'] = 'application/json';
  const r = await fetch(`http://127.0.0.1:${PORT}${p}`, { method, headers, body: body === undefined ? undefined : (typeof body === 'string' ? body : JSON.stringify(body)) });
  const t = await r.text();
  let j; try { j = JSON.parse(t); } catch { j = t; }
  return { status: r.status, body: j };
}

const out = { now: NOW, cases: [] };
async function cas(name, o, rawCfg, method, p, body) {
  raw = JSON.parse(JSON.stringify(rawCfg)); saved = []; logs = []; calls = [];
  install(o);
  const r = await call(method, p, body);
  out.cases.push({ name, opts: o || {}, raw: rawCfg, method, path: p, body: body === undefined ? null : body, status: r.status, response: r.body, saved, logs, calls });
}

const T = '/api/family/';
// Einstellungen
await cas('settings ok', {}, { family: { screensaver: { extra: 1 } } }, 'POST', T + 'settings', { screensaver: { enabled: 0, defaultTimeoutSec: '90.6' }, weather: { detail: 'detailed', size: 'xl' } });
await cas('settings nur wetter', {}, { family: 'kaputt' }, 'POST', T + 'settings', { weather: { detail: 1 } });
await cas('settings zeit falsch', {}, {}, 'POST', T + 'settings', { screensaver: { defaultTimeoutSec: 29 } });
await cas('settings leer', {}, {}, 'POST', T + 'settings', { screensaver: [] });
await cas('settings arr', {}, {}, 'POST', T + 'settings', { screensaver: [1] });
await cas('settings json', {}, {}, 'POST', T + 'settings', '{x');
await cas('settings speichern scheitert', { saveFails: true }, {}, 'POST', T + 'settings', { weather: {} });
// Wallbox
const wb = { bridge: true, main: true };
await cas('evcc aus', wb, {}, 'POST', T + 'evcc/mode', { mode: 'off', loadpoint: '2' });
await cas('evcc aus weich', { ...wb, stopSoft: true }, {}, 'POST', T + 'evcc/mode', { mode: 'off', loadpoint: 1 });
await cas('evcc aus not-halt', { ...wb, stopFails: true }, {}, 'POST', T + 'evcc/mode', { mode: 'off' });
await cas('evcc pv nach stopp', { ...wb, override: 'stop' }, {}, 'POST', T + 'evcc/mode', { mode: 'pv', loadpoint: 1 });
await cas('evcc pv stopp bleibt', { ...wb, override: 'stop', clearFails: true }, {}, 'POST', T + 'evcc/mode', { mode: 'pv', loadpoint: 1 });
await cas('evcc grenze', { ...wb, modeError: 'power_limit_active' }, {}, 'POST', T + 'evcc/mode', { mode: 'now', loadpoint: 1 });
await cas('evcc anderer fehler', { ...wb, modeError: 'bad_mode' }, {}, 'POST', T + 'evcc/mode', { mode: 'x' });
await cas('evcc ohne box', {}, {}, 'POST', T + 'evcc/mode', { mode: 'pv' });
await cas('evcc aus ohne bruecke', { main: true }, {}, 'POST', T + 'evcc/mode', { mode: 'off', loadpoint: 'a' });
// Geräte
await cas('geraet ohne dienst', {}, {}, 'POST', T + 'device-output', { id: 'sh1', on: true });
await cas('geraet ohne id', { devices: true }, {}, 'POST', T + 'device-output', { on: true });
await cas('geraet an', { devices: true }, {}, 'POST', T + 'device-output', { id: 'sh1', on: 'true' });
await cas('geraet unbekannt', { devices: true }, {}, 'POST', T + 'device-output', { id: 'x'.repeat(70), on: 1 });
await cas('geraet not-halt', { devices: true, deviceEstop: true }, {}, 'POST', T + 'device-output', { id: 'zz', on: false });
// Kacheln
const tilesIn = [
  { id: 'a b!', topic: '  home/temp  ', label: '', unit: '°C', icon: '🌡️', color: '#F7B731' },
  { id: 'a b!', topic: 'x/y', label: 'L'.repeat(90), field: ' val ', icon: '💀', color: '#f7b731', enabled: false },
  { topic: '' }, null, 'str', { topic: 5, id: 7, unit: 'kWhkWhkWhkWhkWhkWh' },
  { topic: 'z', id: '' },
];
await cas('kacheln speichern', {}, { family: { mqttTiles: [{ id: 'old' }] } }, 'POST', T + 'mqtt-tiles', { tiles: tilesIn });
await cas('kacheln zu viele', {}, {}, 'POST', T + 'mqtt-tiles', { tiles: Array.from({ length: 51 }, (_, i) => ({ topic: 't' + i })) });
await cas('kacheln kein array', {}, {}, 'POST', T + 'mqtt-tiles', { tiles: {} });
await cas('kacheln lesen', {}, { family: { mqttTiles: [{ id: 'a', topic: 'b' }] } }, 'GET', T + 'mqtt-tiles');
await cas('kacheln lesen leer', {}, { family: { mqttTiles: 'x' } }, 'GET', T + 'mqtt-tiles');
// Verläufe
const fam = { family: { mqttTiles: [{ id: 'a-1', topic: 'b' }] } };
await cas('verlauf ohne speicher', {}, fam, 'GET', T + 'tile-history?id=a-1');
await cas('verlauf ohne id', { store: true }, fam, 'GET', T + 'tile-history?id=%21%21');
await cas('verlauf unbekannt', { store: true }, fam, 'GET', T + 'tile-history?id=zz');
await cas('verlauf ok', { store: true, rows: [{ ts: '2026-12-08T10:00:00.000Z', key: 'mqtt_tile_a-1', value: 3 }] }, fam, 'GET', T + 'tile-history?id=a-1%3F');
await cas('verlauf fehler', { store: true, storeFails: true }, fam, 'GET', T + 'tile-history?id=a-1');
for (const d of ['', '0', '40', 'abc', '3x']) {
  await cas('tesla verlauf ' + d, { store: true }, {}, 'GET', T + 'tesla-history' + (d ? '?days=' + d : ''));
}
const H = (m) => new RealDate(NOW - m * 60000).toISOString();
const rows = [
  { ts: H(600), key: 'tesla_battery_level', value: 40 },
  { ts: H(590), key: 'tesla_charger_power', value: 0.05 },
  { ts: H(580), key: 'tesla_charger_power', value: 11 },
  { ts: H(570), key: 'tesla_charger_power', value: 11.2 },
  { ts: H(560), key: 'tesla_charger_power', value: 7.333 },
  { ts: H(500), key: 'tesla_charger_power', value: 0 },
  { ts: H(490), key: 'tesla_battery_level', value: 55 },
  { ts: H(300), key: 'tesla_charger_power', value: 3.7 },
  { ts: H(299), key: 'tesla_charger_power', value: null },
  { ts: 'kaputt', key: 'tesla_charger_power', value: 4 },
  { ts: H(290), key: 'tesla_charger_power', value: 3.6 },
  { ts: H(100), key: 'tesla_charger_power', value: 0 },
];
await cas('tesla sitzungen', { store: true, rows }, {}, 'GET', T + 'tesla-sessions?days=2');
await cas('tesla sitzungen leer', { store: true, rows: [] }, {}, 'GET', T + 'tesla-sessions');
await cas('tesla sitzungen fehler', { store: true, storeFails: true }, {}, 'GET', T + 'tesla-sessions');
// Tesla-Konfig
await cas('tesla konfig', {}, { integrations: { tesla: { enabled: false, topicPrefix: 'alt' } } }, 'POST', T + 'tesla-config',
  { enabled: true, teslamateCarId: 120.7, snapshotIntervalSec: 5, name: '  ', topicPrefix: '/tm/+#cars/' });
await cas('tesla konfig 2', {}, { integrations: 'x' }, 'POST', T + 'tesla-config', { enabled: 'ja', teslamateCarId: '3', name: 'Mein Auto', topicPrefix: '#' });
await cas('tesla konfig kein objekt', {}, {}, 'POST', T + 'tesla-config', '5');
await cas('tesla konfig json', {}, {}, 'POST', T + 'tesla-config', '{');
// Shelly
const shCfg = { devices: [{ id: 'k', adapter: 'keba' }, { id: 's0', adapter: 'shelly-http' }, null] };
await cas('shelly lesen', {}, shCfg, 'GET', T + 'shelly-devices');
await cas('shelly speichern', { restartRequired: true }, shCfg, 'POST', T + 'shelly-devices', { devices: [
  { id: 'Küche 1', name: ' Küche ', host: '192.168.1.20:80', pollIntervalSec: 1 },
  { id: 'Küche 1', name: 'B', shelly: { host: '10.0.0.5', pollIntervalSec: '30.9' }, enabled: false },
  { name: 'C', host: '172.16.4.4', pollIntervalSec: 'x' }, null,
] });
await cas('shelly fehler', {}, shCfg, 'POST', T + 'shelly-devices', { devices: [
  { name: '', host: '1.2.3.4' }, { name: 'a' }, { name: 'b', host: '8.8.8.8' }, { name: 'c', host: '172.32.0.1:99' }, { name: 'd', host: 'localhost' },
] });
await cas('shelly zu viele', {}, {}, 'POST', T + 'shelly-devices', { devices: Array.from({ length: 51 }, () => ({})) });
await cas('shelly kein array', {}, {}, 'POST', T + 'shelly-devices', {});
// MQTT-Broker
const mq = { mqtt: { brokerUrl: 'mqtt://alt:1883', username: 'u', password: 'geheim', topicPrefix: 'dvhub', enabled: true } };
await cas('mqtt gleiches ziel', { hub: true }, mq, 'POST', T + 'mqtt-config', { brokerUrl: ' mqtt://ALT ', password: '***', topicPrefix: ' h a/+# ', publishIntervalMs: '2000', applyNow: true });
await cas('mqtt neues ziel', { hub: true }, mq, 'POST', T + 'mqtt-config', { brokerUrl: 'mqtts://neu:8883', clientId: 'dv.hub:1', rejectUnauthorized: false, embeddedPort: 2883 });
await cas('mqtt tls-upgrade', {}, mq, 'POST', T + 'mqtt-config', { brokerUrl: 'mqtts://alt' });
await cas('mqtt neues ziel neue daten', {}, mq, 'POST', T + 'mqtt-config', { brokerUrl: 'mqtt://neu', username: ' neu ', password: 'pw2' });
await cas('mqtt leeren', { hub: true, hubFails: true }, mq, 'POST', T + 'mqtt-config', { brokerUrl: '', username: '', password: '', topicPrefix: '+#', clientId: '', applyNow: true });
await cas('mqtt eingebettet', { restartRequired: true }, { mqtt: { embeddedBroker: { port: 'x' } } }, 'POST', T + 'mqtt-config', { embedded: true, enabled: false, keepaliveSec: 60, reconnectPeriodMs: '', connectTimeoutMs: null });
await cas('mqtt port ohne eb', {}, {}, 'POST', T + 'mqtt-config', { embeddedPort: '1884' });
for (const [n, b] of [
  ['schema', { brokerUrl: 'http://x' }], ['leerzeichen', { brokerUrl: 'mqtt://a b' }], ['kaputt', { brokerUrl: 'mqtt://' }],
  ['backslash', { brokerUrl: 'mqtt://a\\b' }], ['lang', { brokerUrl: 'mqtt://' + 'a'.repeat(260) }],
  ['intervall', { publishIntervalMs: 999 }], ['intervall bruch', { publishIntervalMs: 1500.5 }], ['keepalive', { keepaliveSec: 4 }],
  ['reconnect', { reconnectPeriodMs: 'x' }], ['timeout', { connectTimeoutMs: 120001 }], ['port', { embeddedPort: 1023 }],
  ['client', { clientId: 'a b' }], ['client lang', { clientId: 'a'.repeat(65) }], ['kein objekt', 'null'], ['json', '{'],
]) await cas('mqtt ' + n, {}, mq, 'POST', T + 'mqtt-config', b);

srv.close();
process.stdout.write(JSON.stringify(out, null, 1) + '\n');
