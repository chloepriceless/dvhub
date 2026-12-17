// Node-Aufnahme der Geräte-/Fahrzeug-Dienste mit Zustand (P08 Rest) @84694cce: Schritte mit Attrappen
// (fetch, MQTT-Hub, evcc-Prozess, my-PV-Anschluss), feste Uhr. Nichts verlässt den Prozess.
// Aufruf: node geraete-szenarien.mjs <node-root>/dvhub <leeres-arbeitsverzeichnis> > tests/data/geraete-szenarien-84694cce.jsonl
import { EventEmitter } from 'node:events';
const root = process.argv[2];
const work = process.argv[3];
const vp = await import(`${root}/services/vehicle-pull/index.js`);
const vm = await import(`${root}/services/mqtt/vehicle-mqtt.js`);
const ve = await import(`${root}/services/vehicle-evcc/index.js`);
const tm = await import(`${root}/services/mqtt/teslamate.js`);
const dv = await import(`${root}/services/devices/index.js`);
const reg = await import(`${root}/services/devices/mypv-regulator.js`);

const emit = (o) => console.log(JSON.stringify(o));
let T = 1_780_000_000_000;
const realNow = Date.now;
Date.now = () => T;

// ── vehicle-pull ──
const resp = (r) => {
  if (r.throw) { const e = new Error(r.throw); if (r.code) e.cause = { code: r.code }; throw e; }
  const body = typeof r.body === 'string' ? r.body : JSON.stringify(r.body ?? null);
  return { status: r.status ?? 200, ok: (r.status ?? 200) >= 200 && (r.status ?? 200) < 300, headers: { get: (k) => (k === 'content-length' && r.len ? String(r.len) : null) }, text: async () => body };
};
const pullScen = [
  { name: 'http-pfade', cfg: { optimizer: { evHttpUrl: 'http://192.168.1.9/car', evHttpToken: 'tok', evHttpSocPath: 'data.soc', evHttpPluggedPath: 'data.plug', evHttpTimePath: 'data.t' } },
    steps: [
      { t: 0, op: 'refresh', kind: 'http', r: { body: { data: { soc: '61,5', plug: 'on', t: 1779999990 } } } },
      { t: 1000, op: 'refresh', kind: 'http', r: { body: { data: { soc: 70, plug: 'x', t: 'kaputt' } } } },
      { t: 2000, op: 'refresh', kind: 'http', r: { body: { data: { soc: '', plug: true } } } },
      { t: 3000, op: 'refresh', kind: 'http', r: { body: { other: 1 } } },
      { t: 4000, op: 'refresh', kind: 'http', r: { status: 503 } },
      { t: 5000, op: 'refresh', kind: 'http', r: { body: { data: { soc: 44, plug: 0, t: '2026-05-29T00:00:00Z' } } } },
      { t: 6000, op: 'refresh', kind: 'http', r: { status: 404 } },
      { t: 6000 + 300_000, op: 'refresh', kind: 'http', r: { status: 401 } },
      { t: 6000 + 300_001, op: 'refresh', kind: 'http', r: { status: 302 } },
      { t: 6000 + 300_002, op: 'refresh', kind: 'http', r: { body: 'kein json' } },
      { t: 6000 + 300_003, op: 'refresh', kind: 'http', r: { throw: 'fetch failed', code: 'ECONNREFUSED' } },
      { t: 6000 + 300_004, op: 'refresh', kind: 'http', r: { len: 300000, body: {} } },
    ] },
  { name: 'http-ganz-und-alt', cfg: { optimizer: { evHttpUrl: 'https://example.com/soc', evMqttMaxAgeH: 1 } },
    steps: [
      { t: 0, op: 'tick', r: { body: 55 } },
      { t: 10_000, op: 'tick' },
      { t: 60_000, op: 'tick', r: { body: '101' } },
      { t: 120_000, op: 'tick', r: { body: 12 } },
      { t: 120_000 + 3_600_001, op: 'state' },
    ] },
  { name: 'http-verboten', cfg: { optimizer: { evHttpUrl: 'http://8.8.8.8/x' } }, steps: [{ t: 0, op: 'refresh', kind: 'http' }] },
  { name: 'ha', cfg: { optimizer: { evHaUrl: 'http://homeassistant.local:8123/', evHaToken: 'llt', evHaSocEntity: 'sensor.car_soc', evHaPluggedEntity: 'binary_sensor.car_plug' } },
    steps: [
      { t: 0, op: 'refresh', kind: 'homeassistant', r: [{ body: { state: '80', last_reported: '2026-05-28T20:00:00Z' } }, { body: { state: 'on', last_updated: 1779999000 } }] },
      { t: 1000, op: 'refresh', kind: 'homeassistant', r: [{ body: { state: 'unavailable' } }, { body: { state: 'off' } }] },
      { t: 1000 + 300_000, op: 'refresh', kind: 'homeassistant', r: [{ body: { state: 'unknown' } }, { status: 404 }] },
      { t: 1000 + 600_001, op: 'refresh', kind: 'homeassistant', r: [{ status: 500 }, { status: 404 }] },
      { t: 1000 + 600_002, op: 'refresh', kind: 'homeassistant', r: [{ body: { state: 'abc' } }, { body: {} }] },
      { t: 1000 + 600_003, op: 'refresh', kind: 'homeassistant', r: [{ body: { state: 33 } }, { throw: 'down', code: 'ECONNRESET' }] },
      { t: 1000 + 600_004, op: 'cfg', cfg: { optimizer: { evHaUrl: 'http://homeassistant.local:8123', evHaToken: 'llt', evHaSocEntity: 'Sensor.Bad' } } },
      { t: 1000 + 600_005, op: 'refresh', kind: 'homeassistant' },
    ] },
  { name: 'leer', cfg: {}, steps: [{ t: 0, op: 'tick' }, { t: 1, op: 'refresh', kind: 'x' }] },
];
for (const s of pullScen) {
  let cfg = s.cfg; let queue = []; const calls = [];
  const fetch = async (url, opts) => { calls.push([url, opts.headers, opts.redirect]); const r = queue.shift(); if (!r) throw new Error('keine Antwort'); return resp(r); };
  const logs = [];
  const p = vp.createVehiclePull({ getCfg: () => cfg, pushLog: (e, d) => logs.push([e, d]) }, { fetch, now: () => T });
  const base = T; const out = [];
  for (const st of s.steps) {
    T = base + st.t; calls.length = 0; logs.length = 0;
    queue = st.r ? (Array.isArray(st.r) ? [...st.r] : [st.r]) : [];
    if (st.op === 'cfg') cfg = st.cfg;
    if (st.op === 'refresh') await p.refresh(st.kind);
    if (st.op === 'tick') { p.tick(); await new Promise((r) => setTimeout(r, 5)); }
    out.push({ step: st, calls: [...calls], logs: [...logs], http: p.getState('http'), ha: p.getState('homeassistant') });
  }
  emit({ mod: 'vehicle_pull', name: s.name, cfg: s.cfg, out, base });
  T = base;
}

// ── vehicle-mqtt ──
{
  const handlers = new Map();
  const hub = { subscribe: (t, h) => { handlers.set(t, [...(handlers.get(t) || []), h]); } };
  let cfg = { optimizer: { evMqttSocTopic: ' car/soc ', evMqttPluggedTopic: 'car/plug', evMqttPluggedField: 'v', evMqttMaxAgeH: 2 } };
  const v = vm.createVehicleMqtt(hub, { getCfg: () => cfg }, { now: () => T });
  const base = T; const out = [];
  const steps = [
    { t: 0, op: 'start' },
    { t: 10, op: 'msg', topic: 'car/soc', payload: '73 %' },
    { t: 20, op: 'msg', topic: 'car/plug', payload: '{"v":"connected"}' },
    { t: 30, op: 'state' },
    { t: 7_200_011, op: 'state' },
    { t: 7_200_021, op: 'state' },
    { t: 7_200_030, op: 'msg', topic: 'car/soc', payload: '{"soc":40}' },
    { t: 7_200_031, op: 'cfg', cfg: { optimizer: { evMqttSocTopic: 'car/soc', evMqttSocField: 'soc' } } },
    { t: 7_200_032, op: 'state' },
  ];
  for (const st of steps) {
    T = base + st.t;
    if (st.op === 'start') v.start();
    if (st.op === 'cfg') cfg = st.cfg;
    if (st.op === 'msg') for (const h of handlers.get(st.topic) || []) h(st.topic, Buffer.from(st.payload));
    out.push({ step: st, subscribed: [...handlers.keys()], state: v.getState() });
  }
  emit({ mod: 'vehicle_mqtt', name: 'ablauf', cfg: steps, out, base });
  T = base;
}

// ── vehicle-evcc ──
{
  const evScen = [
    { name: 'aus', cfg: { vehicleEvcc: { enabled: false } }, steps: [{ t: 0, op: 'refresh' }, { t: 0, op: 'tick' }] },
    { name: 'ungueltig', cfg: { vehicleEvcc: { enabled: true, template: 'aiways', params: {} } }, steps: [{ t: 0, op: 'refresh' }] },
    { name: 'ok-und-fehler', cfg: { vehicleEvcc: { enabled: true, template: 'aiways', params: { user: 'me@x.de', password: 'geheim1', vin: 'WVW123' }, intervalMin: 20 } },
      steps: [
        { t: 0, op: 'refresh', run: { code: 0, out: '.Soc:   55%   1.2s\nRange:  300km\nCharge status: C\n' } },
        { t: 1000, op: 'refresh', run: { code: 1, out: '', err: 'INFO start\nERROR login me@x.de failed ?password=geheim1&x=1\nbye' } },
        { t: 2000, op: 'refresh', run: { code: 0, out: 'Soc:  error: timeout\n' } },
        { t: 3000, op: 'refresh', run: { code: 0, out: 'Range: 5km\n' } },
        { t: 4000, op: 'refresh', run: { code: 3, out: '', err: '' } },
        { t: 5000, op: 'tick', plugged: true },
        { t: 4000 + 20 * 60_000, op: 'tick', plugged: true, run: { code: 0, out: 'Soc: 60%\n' } },
        { t: 4000 + 41 * 60_000, op: 'tick', plugged: false },
        { t: 4000 + 81 * 60_000, op: 'tick', plugged: false, run: { code: 0, out: 'Soc: 61%\nLimit Soc: 90%\nCapacity: 77kWh\nOdometer: 1000.5km\n' } },
      ] },
  ];
  for (const s of evScen) {
    let run = null; let plugged = null; const calls = []; const logs = [];
    const spawn = (bin, args) => {
      calls.push(args.map((a) => a.replace(work, '<W>')));
      const child = new EventEmitter();
      child.stdout = new EventEmitter(); child.stderr = new EventEmitter(); child.kill = () => {};
      const r = run || { code: 0, out: '' };
      setImmediate(() => { if (r.out) child.stdout.emit('data', r.out); if (r.err) child.stderr.emit('data', r.err); child.emit('close', r.code); });
      return child;
    };
    const e = ve.createVehicleEvcc({ getCfg: () => s.cfg, pushLog: (ev, d) => logs.push([ev, d]) }, { dataDir: `${work}/${s.name}`, binaryPath: '/nicht/da/evcc', spawn, now: () => T, getPlugged: () => plugged });
    const base = T; const out = [];
    for (const st of s.steps) {
      T = base + st.t; run = st.run || null; plugged = st.plugged ?? null; calls.length = 0; logs.length = 0;
      let r = null;
      if (st.op === 'refresh') r = await e.refresh('manual');
      if (st.op === 'tick') { e.tick(); await new Promise((res) => setTimeout(res, 10)); }
      out.push({ step: st, r, calls: [...calls], logs: [...logs], state: e.getState() });
    }
    emit({ mod: 'vehicle_evcc', name: s.name, cfg: s.cfg, out, base });
    T = base;
  }
}

// ── TeslaMate (Zeitstempel der Live-Werte hängen an new Date(): nur Schlüssel vergleichen) ──
{
  const scen = [
    { name: 'standard', cfg: { integrations: { tesla: { enabled: true } } }, seed: [],
      msgs: [['teslamate/cars/1/battery_level', '80'], ['teslamate/cars/1/battery_level', ' '], ['teslamate/cars/1/battery_level', 'abc'], ['teslamate/cars/1/charger_power', ' 11 '], ['teslamate/cars/1/plugged_in', 'true'], ['teslamate/cars/1/plugged_in', 'TRUE'],
        ['teslamate/cars/1/charging_state', 'Charging'], ['teslamate/cars/1/state', 'weird'], ['teslamate/cars/1/geofence', 'Zuhause'], ['teslamate/cars/1/since', '2026-01-01T00:00:00Z'], ['teslamate/cars/1/constructor', 'x'], ['teslamate/cars/2/battery_level', '5'], ['teslamate/cars/1/inside_temp', '0x10'], ['teslamate/cars/1/display_name', '']] },
    { name: 'praefix-und-saat', cfg: { integrations: { tesla: { enabled: true, teslamateCarId: 3, topicPrefix: ' home/tm/ ' } } },
      seed: [{ key: 'tesla_battery_level', ts: '2026-05-28T10:00:00.000Z', value: 60 }, { key: 'tesla_battery_level', ts: '2026-05-28T11:00:00.000Z', value: 61 }, { key: 'tesla_charging_state', ts: '2026-05-28T09:00:00.000Z', value: 2 }, { key: 'tesla_state', ts: '2026-05-28T09:30:00.000Z', value: 99 }, { key: 'tesla_plugged_in', ts: '2026-05-28T08:00:00.000Z', value: 1 }, { key: 'tesla_geofence', ts: '2026-05-28T08:00:00.000Z', value: 1 }, { key: 'tesla_charger_power', ts: null, value: 7.5 }],
      msgs: [['home/tm/3/usable_battery_level', '58.5'], ['teslamate/cars/1/battery_level', '1']] },
  ];
  for (const s of scen) {
    const rows = []; let topic = null; let handler = null; const logs = [];
    const hub = { subscribe: (t, h) => { topic = t; handler = h; } };
    const ctx = { getCfg: () => s.cfg, pushLog: (e, d) => logs.push([e, d]), db: null, telemetryStore: { writeSamples: async (r) => { rows.push(...r); }, querySeries: async () => s.seed } };
    const t = tm.createTeslamateSubscriber(hub, ctx);
    await t.start();
    const seededState = t.getState();
    const seededAt = Object.fromEntries(Object.entries(t.getFieldUpdatedAt()).map(([k, v]) => [k, v.toISOString()]));
    const steps = [];
    for (const [tp, pl] of s.msgs) { rows.length = 0; handler(tp, Buffer.from(pl)); await new Promise((r) => setImmediate(r)); steps.push({ topic: tp, payload: pl, state: t.getState(), keys: Object.keys(t.getFieldUpdatedAt()), rows: rows.map(({ ts, ...rest }) => rest) }); }
    clearInterval(undefined); t.close();
    emit({ mod: 'teslamate', name: s.name, cfg: s.cfg, seed: s.seed, topic, sub: t.getSubscriptionTopic(), seededState, seededAt, logs, steps });
  }
}

// ── Geräte-Dienst (Shelly über fetch, MQTT generisch über den Hub) ──
{
  const fetchQueue = new Map(); const fetchCalls = [];
  globalThis.fetch = async (url) => {
    fetchCalls.push(url);
    const host = new URL(url).host;
    const q = fetchQueue.get(host) || [];
    const r = q.length > 1 ? q.shift() : q[0];
    if (!r || r.throw) throw new Error(r?.throw || 'fetch failed');
    return { ok: (r.status ?? 200) < 300, status: r.status ?? 200, json: async () => { if (typeof r.body === 'string') return JSON.parse(r.body); return r.body; } };
  };
  const cfg = { devices: [
    { id: 'plug1', name: 'Kühlschrank', adapter: 'shelly-http', shelly: { host: '192.168.1.20', pollIntervalSec: 10 }, managed: true },
    { id: 'plug2', name: 'Fern', adapter: 'shelly-http', shelly: { host: '8.8.8.8' } },
    { id: 'plug3', name: 'Ohne', adapter: 'shelly-http', shelly: {} },
    { id: 'plug4', name: 'Kaputt', adapter: 'shelly-http', shelly: { host: '10.0.0.4:8080' } },
    { id: 'z1', name: 'Zigbee', adapter: 'mqtt-generic', mqtt: { topic: 'z2m/plug', powerField: 'power', energyField: 'energy' }, managed: 'yes' },
    { id: 't1', name: 'Tasmota', adapter: 'mqtt-generic', mqtt: { topic: 'tasmota/power' } },
    { id: 'x1', name: 'Fremd', adapter: 'sonstwas' },
  ] };
  fetchQueue.set('192.168.1.20', [{ body: { apower: 123.4, aenergy: { total: 5000 }, output: true } }]);
  fetchQueue.set('10.0.0.4:8080', [{ throw: 'ECONNREFUSED' }]);
  const handlers = new Map(); const logs = [];
  const hub = { subscribe: (t, h) => handlers.set(t, h) };
  const svc = dv.createDeviceService({ getCfg: () => cfg, pushLog: (e, d) => logs.push([e, d]), get db() { return null; } }, hub);
  const base = T; const out = [];
  const snap = (label, extra = {}) => out.push({ label, ...extra, devices: svc.getDevices(), logs: [...logs], fetch: [...fetchCalls] });
  await svc.start(); snap('start');
  logs.length = 0; fetchCalls.length = 0;
  handlers.get('z2m/plug')('z2m/plug', Buffer.from('{"power":"55.5","energy":null}'));
  handlers.get('tasmota/power')('tasmota/power', Buffer.from(' 77W'));
  snap('mqtt');
  T = base + 299_999; snap('fast-alt');
  T = base + 300_001; snap('alt');
  handlers.get('tasmota/power')('tasmota/power', Buffer.from('"12"'));
  handlers.get('z2m/plug')('z2m/plug', Buffer.from('[1,2]'));
  snap('mqtt2');
  // Shelly-Adapter allein: drei Fehler → offline; Antwort 500; kaputtes JSON; Unsinn-Felder
  {
    const sh = await import(`${root}/services/devices/adapters/shelly-http.js`);
    const a = sh.createShellyHttpAdapter([{ id: 'p', name: 'P', shelly: { host: '192.168.1.30' } }], () => {});
    const seq = [{ body: { apower: 10, aenergy: { total: 1 }, output: false } }, { status: 500 }, { body: 'kein json' }, { throw: 'x' }, { body: { apower: 'x', aenergy: {}, output: 'on' } }];
    const polls = [];
    for (const r of seq) { fetchQueue.set('192.168.1.30', [r]); T += 1000; await a._pollDevice('p'); polls.push({ r, devices: a.getDevices() }); }
    out.push({ label: 'shelly-folge', polls });
  }
  // Schalten
  fetchQueue.set('192.168.1.20', [{ body: {} }, { body: { apower: 1, output: false } }]);
  logs.length = 0; fetchCalls.length = 0;
  const r1 = await svc.setDeviceOutput('plug1', false); snap('set-ok', { r: r1 });
  logs.length = 0; fetchCalls.length = 0;
  fetchQueue.set('192.168.1.20', [{ status: 403 }]);
  const r2 = await svc.setDeviceOutput('plug1', true); snap('set-403', { r: r2 });
  logs.length = 0; fetchCalls.length = 0;
  const r3 = await svc.setDeviceOutput('z1', true); snap('set-mqtt', { r: r3 });
  const r4 = await svc.setDeviceOutput('nix', true); snap('set-unbekannt', { r: r4 });
  await svc.close();
  emit({ mod: 'devices', name: 'ablauf', cfg, out, base });
  T = base;
}

// ── my-PV-Regler ──
{
  const H = { id: 'h1', name: 'Heizstab', schedulable: true, kind: 'modulating', plan: { maxPowerW: 3000, minPowerW: 300, pauseWhileEvCharging: true, carSettleS: 30, intervalS: 5 }, endpoint: { type: 'mypv', host: '192.168.1.50', port: 502, unit: 1 } };
  let cfg = { devices: [H, { ...H, id: 'h2', enabled: false }, { ...H, id: 'h3', kind: 'deferrable' }] };
  const state = { victron: { gridExportW: 4000, gridImportW: 0, batteryPowerW: 0, soc: 50 }, meter: { ok: true, updatedAt: T }, ctrl: {} };
  const calls = []; let readQ = []; let failWrite = false; let charger = null; let cap = null;
  const createClient = (ep) => ({
    read: async () => { calls.push(['read', ep.host]); const r = readQ.length > 1 ? readQ.shift() : readQ[0]; if (!r || r.throw) throw new Error(r?.throw || 'keine Antwort'); return r; },
    writePower: async (w) => { calls.push(['write', ep.host, w]); if (failWrite) throw new Error('Zeitüberschreitung'); return w; },
    close: () => calls.push(['close', ep.host]),
  });
  const logs = []; let mono = 1000;
  const r = reg.createMypvRegulator({ getCfg: () => cfg, state, pushLog: (e, d) => logs.push([e, d]), getCharger: () => charger, getCapW: () => cap, createClient, now: () => T, monoNow: () => mono });
  const base = T; const out = [];
  const step = async (label, f) => { calls.length = 0; logs.length = 0; await f(); out.push({ label, calls: [...calls], logs: [...logs], status: r.getStatus(), energy: state.optimizer?.heaterEnergyToday ?? null }); };
  const adv = (ms) => { T += ms; mono += ms; state.meter.updatedAt = T; };
  const m = (p, on = true) => ({ powerW: p, tempC: 50.5, status: 9, statusText: 'Betrieb', ctrlMode: 1, deviceOn: on });
  readQ = [m(0)];
  await step('erster', () => r.tick());
  adv(1000); await step('zu-frueh', () => r.tick());
  adv(4000); readQ = [m(900)]; await step('rampe', () => r.tick());
  adv(5000); readQ = [{ throw: 'Zeitüberschreitung' }]; await step('lesefehler', () => r.tick());
  adv(5000); readQ = [m(1500)]; failWrite = true; await step('schreibfehler', () => r.tick());
  adv(5000); failWrite = false; charger = { connected: true, charging: true }; await step('auto-laedt', () => r.tick());
  adv(5000); await step('auto-laedt-2', () => r.tick());
  adv(30000); cap = 500; await step('cap', () => r.tick());
  adv(5000); cap = null; charger = null; readQ = [m(500, false)]; await step('am-geraet-aus', () => r.tick());
  adv(5000); readQ = [m(0)]; state.meter.updatedAt = T - 20_000; await step('alte-werte', () => r.tick());
  adv(5000); state.victron.gridExportW = 6000; readQ = [m(0)]; await step('wieder', () => r.tick());
  adv(5000); state.ctrl.discretionaryWritesPaused = true; await step('nothalt-lesen', () => r.tick());
  adv(1000); await step('nothalt-zu-frueh', () => r.tick());
  await step('nothalt-stopp', () => r.emergencyStop());
  adv(5000); state.ctrl.discretionaryWritesPaused = false; await step('weiter', () => r.tick());
  adv(5000); cfg = { devices: [] }; await step('entfernt', () => r.tick());
  cfg = { devices: [H] }; adv(5000); readQ = [m(0)]; state.victron.gridExportW = 9000; await step('neu', () => r.tick());
  adv(5000); await step('neu2', () => r.tick());
  await step('stopp', () => r.stop());
  emit({ mod: 'mypv_regulator', name: 'ablauf', out, base, mono0: 1000 });
}
Date.now = realNow;
