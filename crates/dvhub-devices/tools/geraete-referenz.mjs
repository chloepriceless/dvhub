// Node-Aufnahme der reinen Geräte-/Fahrzeug-Bausteine (P08 Rest) @84694cce.
// Aufruf: node geraete-referenz.mjs <node-root>/dvhub > tests/data/geraete-84694cce.jsonl
// Jede Zeile: { mod, fn, in, out } – Rust (`tests/geraete_vektoren.rs`) rechnet dieselben Eingaben nach.
const root = process.argv[2];
const sched = await import(`${root}/services/devices/schedulable.js`);
const heaterRes = await import(`${root}/services/devices/heater-load-reservation.js`);
const modHeater = await import(`${root}/services/devices/modulating-heater.js`);
const mypv = await import(`${root}/services/devices/mypv.js`);
const reg = await import(`${root}/services/devices/mypv-regulator.js`);
const ml = await import(`${root}/managed-load.js`);
const vm = await import(`${root}/services/mqtt/vehicle-mqtt.js`);
const vp = await import(`${root}/services/vehicle-pull/index.js`);
const ve = await import(`${root}/services/vehicle-evcc/index.js`);
const act = await import(`${root}/services/devices/actuator.js`);

const out = (mod, fn, input, result) => console.log(JSON.stringify({ mod, fn, in: input, out: result === undefined ? '__undefined__' : result }));

// ── schedulable ──
const schedCases = [
  null, 5, [], {},
  { id: 'spuel', name: 'Spülmaschine', kind: 'deferrable', plan: { energyWh: 1200, durationH: 2, deadline: '7:30', earliestStart: '22:00' }, endpoint: { type: 'shelly', shellyDeviceId: 'plug1' } },
  { id: 'spuel', name: '  S  ', kind: 'deferrable', plan: { energyWh: '1200', durationH: '2.5', deadline: '', earliestStart: null }, endpoint: { type: 'mqtt_expose' }, enabled: false, managed: true },
  { id: 'bad id!', name: '', kind: 'x', plan: {}, endpoint: {} },
  { id: 'a'.repeat(65), name: 'n', kind: 'deferrable', plan: { energyWh: 0, durationH: 25, deadline: '24:00', earliestStart: '9:5' }, endpoint: { type: 'mqtt_publish' } },
  { id: 'a', name: 'n'.repeat(90), kind: 'deferrable', plan: { energyWh: 100001, durationH: 0 }, endpoint: { type: 'mqtt_publish', commandTopic: ' home/sw/set ', onPayload: 1, offPayload: null } },
  { id: 'a', name: 'n', kind: 'deferrable', plan: { energyWh: 10, durationH: 1 }, endpoint: { type: 'mqtt_publish', commandTopic: 'home/+/set' } },
  { id: 'a', name: 'n', kind: 'deferrable', plan: { energyWh: 10, durationH: 1 }, endpoint: { type: 'mypv', host: 'x' } },
  { id: 'a', name: 'n', kind: 'deferrable', plan: { energyWh: 10, durationH: 1 }, endpoint: { type: 'shelly', shellyDeviceId: '  ' } },
  { id: 'a', name: 'n', kind: 'deferrable', plan: { energyWh: 10, durationH: 1 }, endpoint: { type: 'shelly', shellyDeviceId: 'a b' } },
  { id: 'a', name: 'n', kind: 'deferrable', plan: { energyWh: 10, durationH: 1 }, endpoint: 'shelly' },
  { id: 'a', name: 'n', kind: 'deferrable', plan: [1], endpoint: { type: 'mqtt_expose' } },
  { id: 'h1', name: 'Heizstab', kind: 'modulating', plan: { maxPowerW: 3000, minPowerW: 500, capacityWh: 6000, targetPct: 80, deadline: '18:00', pauseWhileEvCharging: true, reserveInForecast: false, exportReserveW: 800, startThresholdW: 100, rampUpWps: 200, minSocPct: 20, carSettleS: 30, carWaitTimeoutMin: 10, intervalS: 5 }, endpoint: { type: 'mypv', host: ' http://192.168.1.50/x ', port: '1502', unit: 3 } },
  { id: 'h2', name: 'H', kind: 'modulating', plan: { maxPowerW: 3000, minPowerW: 3000, capacityWh: 0, targetPct: 101, exportReserveW: -1, intervalS: 1, rampUpWps: 'x', pauseWhileEvCharging: 'yes', reserveInForecast: true }, endpoint: { type: 'mypv', host: 'bad host', port: 70000, unit: 300 } },
  { id: 'h3', name: 'H', kind: 'modulating', plan: { maxPowerW: 30001 }, endpoint: { type: 'shelly', shellyDeviceId: 'p' } },
  { id: 'h4', name: 'H', kind: 'modulating', plan: { maxPowerW: 2000, minPowerW: -5 }, endpoint: { type: 'mqtt_publish', powerTopic: 'h/p', powerTemplate: '' } },
  { id: 'h5', name: 'H', kind: 'modulating', plan: { maxPowerW: 2000, minPowerW: null, capacityWh: '300' }, endpoint: { type: 'mqtt_publish', powerTopic: ' h/#/p ', powerTemplate: '{"w":{value}}' } },
  { id: 'h6', name: 'H', kind: 'modulating', plan: { maxPowerW: 2000 }, endpoint: { type: 'mqtt_publish', commandTopic: 'c' } },
  { id: 'h7', name: 'H', kind: 'modulating', plan: { maxPowerW: 2000 }, endpoint: { type: 'mypv', host: 'tcp://acthor.local:502' }, adapter: 'shelly-http', shelly: { host: '192.168.1.2' } },
  { id: 'h8', name: 'H', kind: 'modulating', plan: { maxPowerW: 2000 }, endpoint: { type: 'mypv', host: '' }, adapter: 'mqtt-generic', mqtt: { topic: 't' } },
  { id: 'h9', name: 'H', kind: 'modulating', plan: { maxPowerW: 2000 }, endpoint: { type: 'mqtt_expose' }, adapter: 'mqtt-generic', mqtt: 'x' },
  { id: 7, name: 8, kind: 'deferrable', plan: { energyWh: 1, durationH: 0.1 }, endpoint: { type: 'mqtt_expose' } },
  { id: 'x', name: 'y', kind: 'deferrable', plan: { energyWh: 1, durationH: 1, deadline: 730 }, endpoint: { type: 'mqtt_expose' } },
];
for (const c of schedCases) out('schedulable', 'validate', c, sched.validateSchedulableDevice(c));
for (const k of ['deferrable', 'modulating', 'x']) out('schedulable', 'allowed', k, sched.allowedEndpointsForKind(k));
const loadCfgs = [
  null, {}, { devices: 'x' },
  { devices: [{ id: 'plug1', adapter: 'shelly-http', shelly: { host: '192.168.1.9' } }, schedCases[4], { schedulable: true, id: '' }, { ...schedCases[14], schedulable: true }, { ...schedCases[5], schedulable: 'true' }, null] },
];
for (const c of loadCfgs) out('schedulable', 'load', c, sched.loadSchedulableDevices(c));

// ── heater-load-reservation (localDateOf: UTC+1 fest) ──
const ld = (ms) => new Date(ms + 3600_000).toISOString().slice(0, 10);
const H = 3600_000;
const t0 = Date.UTC(2026, 5, 1, 4, 0, 0); // 06:00 lokal
const loadSlots = Array.from({ length: 30 }, (_, i) => ({ start: new Date(t0 + i * H).toISOString(), powerW: 400 + (i % 5) * 100 }));
const pvSlots = [];
for (let i = 0; i < 30 * 4; i++) pvSlots.push({ ts: t0 + i * 900_000, watts: Math.max(0, 5000 - Math.abs((i / 4) - 8) * 700) });
const feedIn = Array.from({ length: 30 }, (_, i) => ({ start: new Date(t0 + i * H), powerW: (i * 7) % 11 }));
const resCases = [
  { loadSlots, pvSlots, heaters: [{ id: 'h1', maxPowerW: 2000, minPowerW: 300, capacityWh: 5000 }], feedInSlots: feedIn, nowMs: t0 + 30 * 60_000 },
  { loadSlots, pvSlots, heaters: [{ id: 'h1', maxPowerW: 2000, capacityWh: 5000 }, { id: 'h2', maxPowerW: 1500, minPowerW: 1000, capacityWh: 2500 }], nowMs: t0 + 2 * H, deliveredToday: { h1: { date: ld(t0), wh: 1800 }, h2: { date: '2000-01-01', wh: 99 } } },
  { loadSlots, pvSlots, heaters: [{ id: 'h1', maxPowerW: 0, capacityWh: 5000 }, { id: 'h2', maxPowerW: 100, capacityWh: 0 }], nowMs: t0 },
  { loadSlots: [], pvSlots, heaters: [{ id: 'h1', maxPowerW: 100, capacityWh: 100 }], nowMs: t0 },
  { loadSlots: loadSlots.slice(0, 5).map((s) => ({ ts: Date.parse(s.start), watts: s.powerW })), pvSlots: pvSlots.slice(0, 20), heaters: [{ id: 'h', maxPowerW: '900', capacityWh: '1500', minPowerW: 'x' }], feedInSlots: [{ start: 'kaputt', powerW: 1 }], nowMs: t0 + H + 5, deliveredToday: { h: { date: ld(t0), wh: -50 } } },
];
for (const c of resCases) out('heater_reservation', 'reserve', c, heaterRes.reserveHeaterLoad({ ...c, localDateOf: ld }));
out('heater_reservation', 'reserve_no_fn', resCases[0], heaterRes.reserveHeaterLoad({ ...resCases[0], localDateOf: null }));

// ── modulating-heater ──
const now = 1_780_000_000_000;
const heatCases = [
  { maxPowerW: 0, surplusW: 1000, nowMs: now },
  { maxPowerW: 3000, surplusW: 1200, nowMs: now },
  { maxPowerW: 3000, surplusW: 5000, nowMs: now },
  { maxPowerW: 3000, minPowerW: 1500, surplusW: 1200, nowMs: now },
  { maxPowerW: 3000, minPowerW: 5000, surplusW: 2500.6, nowMs: now },
  { maxPowerW: 3000, surplusW: 1000, socPct: 80, targetPct: 80, nowMs: now },
  { maxPowerW: 3000, surplusW: 200, socPct: 40, targetPct: 80, capacityWh: 10000, deadlineMs: now + 2 * H, nowMs: now },
  { maxPowerW: 3000, minPowerW: 2500, surplusW: 0, socPct: 79, targetPct: 80, capacityWh: 10000, deadlineMs: now + 2 * H, nowMs: now },
  { maxPowerW: 3000, surplusW: 2500, socPct: 79, targetPct: 80, capacityWh: 10000, deadlineMs: now + 2 * H, nowMs: now },
  { maxPowerW: 3000, surplusW: -50, socPct: null, targetPct: 80, capacityWh: 10000, deadlineMs: now - 1, nowMs: now },
  { maxPowerW: '2000', surplusW: '700.4', minPowerW: 'x', nowMs: now },
];
for (const c of heatCases) out('modulating_heater', 'compute', c, modHeater.computeHeaterPowerW(c));
for (const c of [{}, { socPct: 20, targetPct: 60, capacityWh: 5000 }, { socPct: 70, targetPct: 60, capacityWh: 5000 }, { socPct: '10', targetPct: '15', capacityWh: '1000' }]) out('modulating_heater', 'expected', c, modHeater.expectedHeaterEnergyWh(c));

// ── mypv ──
for (const r of [[1500, 523, 0, 9], [0, 'x', 0, 201], [], null, [10, 200, 0, 3], [10, null, 0, null]]) out('mypv', 'parse', r, mypv.parseMypvRegisters(r));
for (const s of [null, { charging: true }, { carState: 'waiting' }, { carState: 'complete', connected: true }, { connected: true, carState: 'connected' }, { connected: true }, { connected: false, carState: 'x' }]) out('mypv_regulator', 'car', s, reg.carStateFromCharger(s));
const base = { heaterPowerW: 0, exportW: 3000, importW: 0, dischargeW: 0, socPct: 60, dataAgeMs: 1000, car: null };
const decide = [
  [{ maxPowerW: 0 }, base, 0],
  [{ maxPowerW: 3000 }, { ...base, deviceOff: true }, 0],
  [{ maxPowerW: 3000 }, { ...base, dataAgeMs: null }, 0],
  [{ maxPowerW: 3000 }, { ...base, dataAgeMs: 15001 }, 0],
  [{ maxPowerW: 3000 }, base, 0],
  [{ maxPowerW: 3000 }, base, 600],
  [{ maxPowerW: 3000 }, { ...base, exportW: 1100 }, 0],
  [{ maxPowerW: 3000 }, { ...base, exportW: 1100 }, 900],
  [{ maxPowerW: 3000 }, { ...base, exportW: 0, importW: 300, heaterPowerW: 1500 }, 1500],
  [{ maxPowerW: 3000, minPowerW: 1000 }, { ...base, exportW: 1500 }, 600],
  [{ maxPowerW: 3000, minSocPct: 70 }, base, 0],
  [{ maxPowerW: 3000, pauseWhileEvCharging: true, carWaitTimeoutMin: 0 }, { ...base, car: { state: 'waiting', sinceMs: now - 10 * 60_000 } }, 0],
  [{ maxPowerW: 3000, pauseWhileEvCharging: true, carWaitTimeoutMin: 5 }, { ...base, car: { state: 'waiting', sinceMs: now - 10 * 60_000 } }, 0],
  [{ maxPowerW: 3000, pauseWhileEvCharging: true }, { ...base, car: { state: 'charging', sinceMs: now - 30_000 } }, 0],
  [{ maxPowerW: 3000, pauseWhileEvCharging: true }, { ...base, car: { state: 'charging', sinceMs: now - 90_000 } }, 0],
  [{ maxPowerW: 3000, pauseWhileEvCharging: true, exportReserveW: null, intervalS: 10, rampUpWps: 20 }, { ...base, exportW: 9000, heaterPowerW: 200 }, 200],
  [{ maxPowerW: 3000 }, { ...base, exportW: 0, heaterPowerW: 2000, dischargeW: 500 }, 2000],
  [{ maxPowerW: 3000 }, { ...base, exportW: 1050, heaterPowerW: 30 }, 30],
  [{ maxPowerW: '2500', startThresholdW: '0', exportReserveW: '0' }, { ...base, exportW: '40', heaterPowerW: 'x' }, '0'],
];
for (const [p, l, prev] of decide) out('mypv_regulator', 'decide', { plan: p, live: l, prev, now }, reg.decideMypvSetpoint(p, l, prev, now));

// ── managed-load ──
const n0 = 1_780_000_000_000;
const iso = (ms) => new Date(ms).toISOString();
const fresh = { chargingState: iso(n0 - 10_000), geofence: iso(n0 - 10_000), chargerPower: iso(n0 - 10_000) };
const tesla = { chargingState: 'Charging', geofence: 'Zuhause', chargerPower: 11 };
const dev = (o) => ({ id: 'd', managed: true, online: true, powerW: 500, lastSeen: n0 - 5000, ...o });
const mlCases = [
  { loadW: 12000, tesla, teslaUpdatedAt: fresh, nowMs: n0 },
  { loadW: 12000, tesla: { ...tesla, chargingState: 'Stopped' }, teslaUpdatedAt: fresh, nowMs: n0 },
  { loadW: 12000, tesla, teslaUpdatedAt: { ...fresh, chargingState: iso(n0 - 121_000) }, nowMs: n0 },
  { loadW: 12000, tesla: { ...tesla, geofence: 'Arbeit' }, teslaUpdatedAt: fresh, nowMs: n0 },
  { loadW: 12000, tesla, teslaUpdatedAt: { ...fresh, geofence: null }, nowMs: n0 },
  { loadW: 12000, tesla: { ...tesla, chargerPower: '' }, teslaUpdatedAt: fresh, nowMs: n0 },
  { loadW: 12000, tesla: { ...tesla, chargerPower: 0 }, teslaUpdatedAt: fresh, nowMs: n0 },
  { loadW: 12000, tesla, teslaUpdatedAt: { ...fresh, chargerPower: iso(n0 + 2000) }, nowMs: n0 },
  { loadW: 12000, tesla, teslaUpdatedAt: { ...fresh, chargerPower: iso(n0 + 500) }, nowMs: n0 },
  { loadW: 5000, tesla, teslaUpdatedAt: fresh, nowMs: n0 },
  { loadW: null, tesla, teslaUpdatedAt: fresh, nowMs: n0 },
  { loadW: '', nowMs: n0 },
  { loadW: '3000', nowMs: n0, devices: [dev(), dev({ id: 'e', managed: false }), dev({ id: 'f', online: false }), dev({ id: 'g', powerW: null }), dev({ id: 'h', powerW: -1 }), dev({ id: 'i', lastSeen: n0 - 200_000 }), dev({ id: 'j', powerW: '250' }), dev({ id: 'k', powerW: true }), null] },
  { loadW: 3000, nowMs: n0, devices: [dev({ lastSeen: 0 })], freshnessSeconds: 'x' },
  { loadW: 3000, nowMs: n0, devices: [dev({ lastSeen: n0 - 200_000 })], freshnessSeconds: 300 },
  { loadW: 13000, tesla, teslaUpdatedAt: fresh, nowMs: n0, devices: [dev()], homeGeofence: 'Zuhause' },
  { loadW: 13000, tesla, teslaUpdatedAt: fresh, nowMs: n0, homeGeofence: 'Daheim' },
  { loadW: 13000, tesla: null, nowMs: n0 },
  { loadW: 400, nowMs: n0, devices: [dev()] , freshnessSeconds: -5 },
];
for (const c of mlCases) out('managed_load', 'compute', c, ml.computeManagedLoad(c));

// ── vehicle-mqtt ──
for (const [raw, f] of [[null, ''], ['', ''], ['  ', ''], ['73', ''], ['"73"', ''], ['{"soc":55}', 'soc'], ['{"soc":55}', ''], ['{"soc":null}', 'soc'], ['[1,2]', '0'], ['abc', ''], ['true', ''], ['null', ''], [' 42.5 ', 'x'], ['{"a":{"b":1}}', 'a']]) out('vehicle_mqtt', 'extract', { raw, field: f }, vm.extractMqttValue(raw, f));
for (const v of [null, true, 50, -1, 101, 100, '73 %', '73,5', 'x', '', ' 12 ', {}, [], ['5'], '1e2', '0x10']) out('vehicle_mqtt', 'soc', v, vm.parseSocPct(v));
for (const v of [null, true, false, 0, 2, 'ON', ' plugged_in ', 'Getrennt', 'maybe', '', [], {}]) out('vehicle_mqtt', 'plugged', v, vm.parsePlugged(v));

// ── vehicle-pull ──
for (const u of ['http://192.168.1.5:8123', 'http://10.0.0.1/x', 'http://172.16.0.1', 'http://172.32.0.1', 'http://127.0.0.1:3000', 'http://8.8.8.8', 'https://8.8.8.8', 'http://169.254.169.254/latest', 'https://169.254.169.254', 'http://0.0.0.0', 'https://224.0.0.1', 'http://homeassistant.local:8123', 'http://localhost', 'http://example.com', 'https://example.com/a?b=1', 'https://user:pw@example.com', 'ftp://x', '', 'not a url', 'http://[::1]:8123', 'http://[fd00::1]', 'https://[fe80::1]', 'https://[ff02::1]', 'http://[2001:db8::1]', 'https://[::]', 'http://192.168.1.300', 'HTTP://LOCALHOST', ' http://10.1.1.1 ', 'http://1.2.3', 'https://exa mple.com']) out('vehicle_pull', 'allowed', u, vp.isAllowedVehicleUrl(u));
const doc = { data: { vehicles: [{ soc: 55, plug: 'on' }, { soc: '60' }] }, top: 1, 'a.b': 2, nul: null };
for (const p of ['', '  ', 'top', 'data.vehicles[0].soc', 'data.vehicles.1.soc', 'data.vehicles[2].soc', 'data.__proto__', 'constructor', 'data..vehicles.0.plug', 'nul', 'nul.x', 'top.x', 'data.vehicles.length']) out('vehicle_pull', 'path', { doc, path: p }, vp.readJsonPath(doc, p));
out('vehicle_pull', 'path', { doc: 5, path: '' }, vp.readJsonPath(5, ''));

// ── vehicle-evcc ──
const cat = ve.loadCatalog();
out('vehicle_evcc', 'catalog_meta', null, { evccVersion: cat.evccVersion, n: cat.templates.length, products: (cat.products || []).length, excluded: (cat.excluded || []).length });
const tesla_t = cat.templates.find((t) => t.template === 'tesla') ? 'tesla' : cat.templates[1].template;
const tpl = cat.templates.find((t) => t.params.some((p) => p.type === 'int' || p.type === 'bool')) || cat.templates[0];
const evSettings = [
  {}, { template: 'gibtsnicht' },
  { template: 'aiways', params: { user: 'u@x.de', password: 'geheim1', vin: '' } },
  { template: 'aiways', params: { user: ' ', password: 'p' } },
  { template: 'aiways', params: { user: 'a"b\nc', password: 'p: x', vin: 'W123', extra: 'x' } },
  { template: tpl.template, params: Object.fromEntries(tpl.params.map((p, i) => [p.name, p.type === 'int' ? '42' : p.type === 'bool' ? (i % 2 ? true : 'false') : p.type === 'float' ? 'x1' : `v${i}`])) },
  { template: tesla_t, params: { foo: 1 } },
];
for (const s of evSettings) out('vehicle_evcc', 'validate', s, ve.validateVehicleSettings(s));
for (const s of evSettings) { let r; try { r = ve.buildEvccYaml(s); } catch (e) { r = { throws: e.message }; } out('vehicle_evcc', 'yaml', s, r); }
const outputs = [
  '', '.Soc:            55%    1.2s\nLimit Soc:      80%\nCapacity:       77kWh\nCharge status:  B\nRange:          312km\nOdometer:       12345.6km\n',
  '...Soc:  error: unauthorized\nRange: n/a  0.1s\nFoo: 1\n  Charge status:   X   \n',
  'Soc: -5%\nCapacity: 77 kWh\nSoc: 61%\n',
  'garbage\n:\nSoc:\n',
];
for (const o of outputs) out('vehicle_evcc', 'parse', o, ve.parseVehicleOutput(o));
const scrubs = [
  ['GET https://x/api/cookie?username=me&password=geheim1&x=1 failed', evSettings[2]],
  ['login u@x.de failed token=abc;code=zz key=1 apikey=2', evSettings[2]],
  ['W123 vin too short for ab', { template: 'aiways', params: { vin: 'W123', user: 'ab' } }],
  ['x'.repeat(400), {}],
  [null, null],
];
for (const [t, v] of scrubs) out('vehicle_evcc', 'scrub', { text: t, v }, ve.scrubEvccError(t, v));
for (const s of [...evSettings, { enabled: true, template: 'aiways', params: { password: '' }, intervalMin: '30' }, null]) out('vehicle_evcc', 'mask', s, ve.maskVehicleSettings(s));
const merges = [
  [{}, {}],
  [{ template: 'aiways', params: { user: 'a', password: 'old' }, enabled: true, intervalMin: 30 }, { template: 'aiways', params: { user: ' b ', password: '***', vin: '' } }],
  [{ template: 'aiways', params: { password: 'old' } }, { template: 'aiways', params: { password: '' }, enabled: false, intervalMin: 1 }],
  [{ template: 'myalpine', params: { password: 'old' } }, { template: 'aiways', params: { password: null }, intervalMin: 999.6 }],
  [{ template: 'aiways', params: { password: 'old' }, intervalMin: 45 }, { template: 'aiways', params: { password: 'neu', user: 5 }, enabled: 'true', intervalMin: 'x' }],
  [null, { template: 'gibtsnicht', params: { a: 1 }, enabled: true }],
];
for (const [a, b] of merges) out('vehicle_evcc', 'merge', { stored: a, input: b }, ve.mergeVehicleSettings(a, b));
for (const [p, a] of [['linux', 'arm64'], ['linux', 'x64'], ['linux', 'arm'], ['darwin', 'arm64'], ['linux', 'ia32']]) out('vehicle_evcc', 'asset', { platform: p, arch: a }, ve.evccAsset(p, a));

// ── actuator ──
const actCases = [
  [{ kind: 'deferrable' }, { on: true }],
  [{ id: 'd1', kind: 'deferrable', endpoint: { type: 'shelly', shellyDeviceId: 'plug1' } }, { on: true }],
  [{ id: 'd1', kind: 'deferrable', endpoint: { type: 'shelly', shellyDeviceId: 'plugX' } }, { on: false }],
  [{ id: 'd1', kind: 'deferrable', endpoint: { type: 'mqtt_publish', commandTopic: 'c/set', onPayload: 'AN', offPayload: 'AUS' } }, { on: 'true' }],
  [{ id: 'd1', kind: 'deferrable', endpoint: { type: 'mqtt_publish', commandTopic: 'c/set', onPayload: 'AN', offPayload: 'AUS' } }, { on: true }],
  [{ id: 'h1', kind: 'modulating', endpoint: { type: 'mqtt_publish', powerTopic: 'p/set', powerTemplate: '{"w":{value},"v":"{value}"}' } }, { powerW: 1234.5 }],
  [{ id: 'h1', kind: 'modulating', endpoint: { type: 'mqtt_publish', powerTopic: 'p/set' } }, { powerW: -5 }],
  [{ id: 'h1', kind: 'modulating', endpoint: { type: 'mqtt_expose' } }, { powerW: 800 }],
  [{ id: 'h1', kind: 'modulating', endpoint: { type: 'mqtt_expose' } }, { powerW: 'x' }],
  [{ id: 'd2', kind: 'deferrable', endpoint: { type: 'mqtt_expose' } }, { on: true }],
  [{ id: 'd2', kind: 'deferrable', endpoint: { type: 'mypv' } }, { on: true }],
];
for (const hubMode of ['ok', 'disconnected', 'none']) {
  for (const prefix of [undefined, 'haus']) {
    for (const [d, c] of actCases) {
      const calls = [];
      const hub = hubMode === 'none' ? null : { connected: hubMode === 'ok' ? undefined : false, publish: (t, p, o) => calls.push(['pub', t, p, o]) };
      const deviceService = { setDeviceOutput: async (id, on) => { calls.push(['set', id, on]); return id === 'plug1' ? { ok: true, output: on } : { ok: false, error: 'device_not_found_or_not_switchable' }; } };
      const a = act.createDeviceActuator({ hub, deviceService, getCfg: () => (prefix ? { mqtt: { topicPrefix: prefix } } : {}), pushLog: () => {} });
      const r = await a.apply(d, c);
      out('actuator', 'apply', { hub: hubMode, prefix: prefix ?? null, device: d, command: c }, { r, calls, key: d.kind ? a.commandKey(d, c) : null });
    }
  }
}
