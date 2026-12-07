// test/wallbox-victron-profil.test.js — Die Victron-Wallbox ist nur mit einem
// passenden Herstellerprofil steuerbar (services/wallbox/victron-host.js). Sonst
// wird sie nicht angesprochen, und die Brücke behandelt sie wie eine nicht
// erreichbare Wallbox, mit wenigen Ausnahmen. Echt sind Adapter, Brücke, §14a,
// Wächter, Route und MQTT-Befehl; nur die Geräte sind nachgebaut.
import { test, describe } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { createVictronEvcsAdapter } from '../services/wallbox/adapters.js';
import { createMainWallbox } from '../services/wallbox/main-wallbox.js';
import { createEosEvccBridge } from '../services/optimizer/eos-evcc-bridge.js';
import { createParagraph14aService } from '../services/paragraph14a/index.js';
import { createGridConnectionGuard, wallboxGridCapW } from '../services/grid-connection/index.js';
import { createMqttCommandSubscriber } from '../services/mqtt/command-subscriber.js';
import { createApiRoutes } from '../routes-api.js';
import {
  victronWallboxBlocked, unsupportedProfileIds, victronProfileListReadable, VICTRON_WALLBOX_BLOCKED_TEXT, VICTRON_WALLBOX_UNTOUCHED_TEXT
} from '../services/wallbox/victron-host.js';

const DIR = new URL('../hersteller/', import.meta.url);
const SHIPPED = fs.readdirSync(DIR).filter((f) => f.endsWith('.json') && !f.startsWith('.')).map((f) => f.slice(0, -5));
const BLOCKED = SHIPPED.filter((id) => !['victron', 'bridge-mqtt'].includes(id));
const FREE = [undefined, '', 'victron', 'bridge-mqtt', 'eigenes-profil'];
const CHARGING = { 3815: 0, 3826: 1, 3825: 16, 3816: 2, 3820: 7000, 3821: 7000, 3823: 16, 3824: 2 };

// mode: 'tot' (GX nicht erreichbar) oder 'gesperrt' (Profil passt nicht)
function plant(mode, { p14aW = null, limitKw = null, importW = 0, pro = false, opt = {}, relay = false, unitId = 40, saved = null } = {}) {
  let t = 1_700_000_000_000;
  const cfg = { manufacturer: 'victron', gridPositiveMeans: 'feed_in', victron: { host: 'gx', port: 502 },
    wallbox: { type: 'victron', victron: { unitId }, goe: { url: 'http://x' } }, optimizer: { evMaxChargeW: 11000, ...opt },
    gridConnection: { limitKw }, paragraph14a: { relay: { enabled: relay, topic: 'r' } } };
  const r = { cfg, w: [], access: 0, goe: [], logs: [], importW, pro, max: null, failWrites: false, away: false, paused: false, saved, override: null, found: unitId || 40,
    regs: { 3814: 16, 3815: 1, 3826: 0 }, onRead: null, onWrite: null };
  const state = r.state = { ctrl: { eebusConsumptionLimitW: p14aW }, schedule: {}, victron: {}, meter: { ok: true, updatedAt: t, grid_total_w: 0 } };
  Object.defineProperty(state.ctrl, 'discretionaryWritesPaused', { get: () => r.paused, enumerable: true });
  const touch = () => { if (r.away && mode === 'tot') throw new Error('timeout'); if (r.away) r.access++; };
  const transport = { type: 'modbus',
    mbRequest: async ({ address, quantity }) => { touch(); r.onRead?.(); return Array.from({ length: quantity }, (_, i) => r.regs[address + i] ?? 0); },
    mbWriteSingle: async ({ host, address, value }) => { touch(); if (r.failWrites) throw new Error('timeout'); r.w.push(`${host}:${address}=${value}`); r.regs[address] = value; r.onWrite?.(); } };
  const subs = new Map();
  const ctx = r.ctx = { state, getCfg: () => cfg, pushLog: () => {}, mqttHub: { subscribe: (topic, fn) => subs.set(topic, fn) } };
  const p14a = createParagraph14aService(ctx, { now: () => t, setInterval: () => 0, clearInterval: () => {} });
  r.guard = createGridConnectionGuard(ctx, { now: () => t });
  r.adapter = createVictronEvcsAdapter(() => cfg.wallbox.victron, { getVictron: () => cfg.victron, getTransport: () => transport,
    findUnit: () => r.found, isBlocked: () => victronWallboxBlocked(cfg) });
  const ok = (n) => async (a) => { r.goe.push(typeof a === 'number' ? `${n} ${a}` : n); return { ok: true }; };
  r.other = { type: 'goe', isConfigured: () => true, identity: () => 'goe|x', charge: ok('charge'), stop: ok('stop'), release: ok('release'), status: async () => ({ ok: true, raw: {} }) };
  r.start = () => { r.bridge = ctx.eosEvccBridge = createEosEvccBridge({
    now: () => t, getCfg: () => cfg, getSolution: async () => null, getCharger: (c, bc) => (bc.charger === 'goe' ? r.other : r.adapter),
    getGridCapW: () => wallboxGridCapW(Number.isFinite(state.ctrl.p14aWallboxCapW) ? state.ctrl.p14aWallboxCapW : null, r.guard.capW('wallbox') ?? null),
    getEvMaxStop: () => r.max, isProActive: () => r.pro, isPaused: () => r.paused,
    loadOwned: () => r.saved, saveOwned: (l) => { r.saved = l; }, loadOverride: () => r.override, saveOverride: (o) => { r.override = o; },
    pushLog: (e, d) => r.logs.push([e, d]) }); };
  r.start();
  r.ticks = async (n = 3) => { for (let i = 0; i < n; i++) {
    t += 5000; state.meter.updatedAt = t; state.meter.grid_total_w = -r.importW; p14a.update(); r.guard.tick();
    for (let k = 0; k < 4; k++) await new Promise((done) => setImmediate(done)); // Vom Wächter angestoßene Arbeit
    await r.bridge.tick({ force: true });
  } };
  r.leave = async (m = 'huawei-sun2000') => { r.w.length = 0; r.logs.length = 0; r.away = true; if (mode === 'gesperrt') cfg.manufacturer = m; await r.ticks(); };
  r.back = async () => { r.away = false; cfg.manufacturer = 'victron'; await r.ticks(4); };
  r.relay = (v) => subs.get('r')?.('r', v);
  if (relay) { p14a.update(); r.relay('1'); }
  return r;
}
const EOS = { eosOptimizeEv: true, evEvccControl: true };
const boost = (r) => r.bridge.setOverride({ kind: 'charge', powerW: 5000 });
const stop = (r) => r.bridge.setOverride({ kind: 'stop' });
const full = (r) => { r.max = { maxSocPct: 80, socPct: 85, at: 1_700_000_000_000 }; };
const halt = async (r) => { r.paused = true; r.halted = await r.bridge.emergencyStop(); await r.ticks(); r.paused = false; await r.ticks(); };
const lost = async (r, fn) => { r.failWrites = true; await fn(); r.failWrites = false; Object.assign(r.regs, { 3815: 0, 3826: 1 }); };
const end14a = (r) => { r.state.ctrl.eebusConsumptionLimitW = null; r.relay('0'); };
const records = (r) => (r.saved || []).map(({ at, ...e }) => e);

describe('welche Profile', () => {
  test('gesperrt sind alle mitgelieferten außer Victron und bridge-mqtt; leer und eigene sind frei', () => {
    assert.ok(BLOCKED.length >= 18);
    for (const id of ['huawei-sun2000', 'solis', 'sungrow', 'fronius', 'deye-lv', 'dvhub-mqtt']) assert.ok(BLOCKED.includes(id), id);
    for (const manufacturer of BLOCKED) assert.equal(victronWallboxBlocked({ manufacturer }), true, manufacturer);
    for (const manufacturer of FREE) assert.equal(victronWallboxBlocked({ manufacturer }), false, String(manufacturer));
  });
  // Dateien wie im Ordner: { Name: Inhalt }, Fehlendes wirft wie fs.
  const dir = (files) => ({ readFileSync: (url) => { const n = path.basename(url.pathname); if (!(n in files)) throw new Error('ENOENT'); return files[n]; }, readdirSync: () => Object.keys(files) });
  const real = Object.fromEntries([...SHIPPED.map((id) => `${id}.json`), '.shipped-hashes.json'].map((f) => [f, fs.readFileSync(new URL(f, DIR), 'utf8')]));
  test('ein eigenes Profil im selben Ordner bleibt frei, auch als umbenannte Kopie eines mitgelieferten', () => {
    const ids = unsupportedProfileIds(dir({ ...real, 'mein-gx.json': real['victron.json'], 'mein-wr.json': real['huawei-sun2000.json'] }));
    assert.deepEqual([...ids].sort(), [...BLOCKED].sort());
    for (const manufacturer of ['mein-gx', 'mein-wr', 'bridge-mqtt']) assert.equal(victronWallboxBlocked({ manufacturer }, ids), false, manufacturer);
    assert.equal(victronWallboxBlocked({ manufacturer: 'huawei-sun2000' }, ids), true);
  });
  for (const [name, text] of [['fehlt', null], ['ist kein JSON', '{'], ['ist leer', ''], ['ohne profiles', '{"_doc":"x"}'], ['profiles ist null', '{"profiles":null}'], ['profiles ist leer', '{"profiles":{}}'], ['profiles ist ein Text', '{"profiles":"victron.json"}']]) {
    test(`Liste ${name}: nur Victron und kein Hersteller bleiben frei`, () => {
      const files = { ...real };
      delete files['.shipped-hashes.json'];
      if (text != null) files['.shipped-hashes.json'] = text;
      const none = unsupportedProfileIds(dir(files));
      assert.equal(none, null);
      for (const manufacturer of ['huawei-sun2000', 'bridge-mqtt', 'eigenes-profil']) assert.equal(victronWallboxBlocked({ manufacturer }, none), true, manufacturer);
      for (const manufacturer of [undefined, '', 'victron', ' Victron ']) assert.equal(victronWallboxBlocked({ manufacturer }, none), false, String(manufacturer));
    });
  }
  test('eine genannte Profildatei fehlt oder ist kaputt: gesperrt, außer Victron', () => {
    for (const broken of [undefined, '{']) {
      const files = { ...real, 'bridge-mqtt.json': broken, 'victron.json': broken };
      if (broken === undefined) { delete files['bridge-mqtt.json']; delete files['victron.json']; }
      const ids = unsupportedProfileIds(dir(files));
      assert.deepEqual([victronWallboxBlocked({ manufacturer: 'bridge-mqtt' }, ids), victronWallboxBlocked({ manufacturer: 'victron' }, ids)], [true, false]);
    }
  });
  test('Groß- und Kleinschreibung und Leerzeichen zählen wie bisher nicht', () => {
    for (const manufacturer of ['Huawei-SUN2000', ' SOLIS ']) assert.equal(victronWallboxBlocked({ manufacturer }), true, manufacturer);
    for (const manufacturer of ['VICTRON', ' Bridge-MQTT ']) assert.equal(victronWallboxBlocked({ manufacturer }), false, manufacturer);
  });
  test('die Liste nennt genau die mitgelieferten Dateien', () => {
    const listed = Object.keys(JSON.parse(real['.shipped-hashes.json']).profiles).sort();
    assert.deepEqual(listed, SHIPPED.map((id) => `${id}.json`).sort());
    assert.equal(victronProfileListReadable, true);
  });
  test('eine nicht lesbare Liste steht einmal je Start im Log', () => {
    const src = fs.readFileSync(new URL('../server.js', import.meta.url), 'utf8');
    assert.equal(src.split("pushLog('wallbox_victron_profile_list_unreadable'").length, 2);
    assert.match(src, /\nif \(IS_RUNTIME_PROCESS && !victronProfileListReadable\) \{\n\s+pushLog\('wallbox_victron_profile_list_unreadable'/);
  });
});

describe('Adapter', () => {
  for (const id of BLOCKED) {
    test(`${id}: kein Zugriff, Fehler wie bei einem nicht erreichbaren GX, mit klarem Text`, async () => {
      const r = plant('gesperrt');
      await r.leave(id);
      for (const k of ['charge', 'stop', 'release', 'restoreCurrent', 'status']) {
        assert.deepEqual(await r.adapter[k](10), { ok: false, error: VICTRON_WALLBOX_BLOCKED_TEXT }, k);
      }
      assert.deepEqual(await r.adapter.dvhubState({}), { known: false });
      assert.deepEqual([r.adapter.isConfigured(), r.adapter.identity(), r.access, r.w], [true, 'victron|gx|502|40', 0, []]);
    });
  }
  test('ohne gefundene Unit-ID nennt die Meldung denselben Grund', async () => {
    const r = plant('gesperrt', { unitId: 0 });
    r.found = null; r.cfg.manufacturer = 'solis';
    assert.equal((await r.adapter.stop()).error, VICTRON_WALLBOX_BLOCKED_TEXT);
    r.cfg.manufacturer = 'victron';
    assert.match((await r.adapter.stop()).error, /keine Victron-Wallbox am GX gefunden/);
  });
  test('der Wechsel gilt sofort, auch mitten im Befehl, und zurück', async () => {
    const r = plant('gesperrt');
    r.onRead = () => { r.cfg.manufacturer = 'huawei-sun2000'; };
    assert.equal((await r.adapter.charge(10)).error, VICTRON_WALLBOX_BLOCKED_TEXT);
    assert.deepEqual(r.w, []);
    r.onRead = null; r.cfg.manufacturer = 'victron';
    r.onWrite = () => { r.cfg.manufacturer = 'huawei-sun2000'; };
    assert.equal((await r.adapter.charge(10)).error, VICTRON_WALLBOX_BLOCKED_TEXT);
    assert.deepEqual(r.w, ['gx:3815=0']);
    r.onWrite = null; r.cfg.manufacturer = 'victron';
    assert.equal((await r.adapter.charge(10)).ok, true);
  });
  test('Hauptwallbox: Zustand und Bedienung nennen den Grund', async () => {
    const cfg = { manufacturer: 'huawei-sun2000', victron: { host: 'gx' }, wallbox: { type: 'victron', victron: {} }, optimizer: {} };
    const box = createMainWallbox({ getCfg: () => cfg, chargerStatus: { fresh: () => null, raw: () => null }, getAdapter: () => ({ isConfigured: () => false }) });
    assert.equal(box.state().error, VICTRON_WALLBOX_BLOCKED_TEXT);
    assert.equal((await box.setMode('off')).error, VICTRON_WALLBOX_BLOCKED_TEXT);
    cfg.manufacturer = 'victron';
    assert.equal(box.state().error, null);
    assert.equal((await box.setMode('off')).error, 'Wallbox nicht eingerichtet');
  });
});

describe('gesperrtes Profil wie ein nicht erreichbares GX, ohne jeden Zugriff', () => {
  const P = { p14aW: 4200 }, W = { limitKw: 29, importW: 32000 }, PRO = { pro: true };
  const begin = async (r) => { await r.ticks(); };
  const idle = async (r) => { await r.ticks(); }; // DVhub hat noch nichts gesendet
  // Name → [Aufbau, vor dem Wechsel, währenddessen]
  const CASES = {
    '§14a gilt weiter': [P, begin, () => {}],
    '§14a endet': [P, begin, end14a],
    '§14a über Relais, endet': [{ relay: true }, begin, end14a],
    'Wächter gilt weiter': [W, begin, () => {}],
    'Wächter, Einstellung entfernt': [W, begin, (r) => { r.cfg.gridConnection = {}; r.importW = 0; }],
    '§14a und Wächter, nur §14a endet': [{ ...P, ...W }, begin, end14a],
    'strengere Grenze, Box von Hand hochgestellt': [{ p14aW: 9000 }, begin, (r) => { Object.assign(r.regs, CHARGING); r.state.ctrl.eebusConsumptionLimitW = 4200; }],
    '§14a endet, Box von Hand ausgestellt': [P, begin, (r) => { end14a(r); Object.assign(r.regs, { 3815: 0, 3826: 0 }); }],
    'Adresse geändert': [P, begin, async (r) => { r.cfg.victron = { host: 'host-b', port: 502 }; await r.ticks(); r.cfg.victron = { host: 'gx', port: 502 }; }],
    'Sofort laden läuft weiter': [PRO, boost, () => {}],
    'Sofort laden beendet': [PRO, boost, (r) => r.bridge.clearOverride()],
    'Pro fällt weg': [PRO, boost, (r) => { r.pro = false; }],
    'Laden stoppen': [PRO, idle, stop],
    'Laden stoppen ersetzt Sofort laden': [PRO, boost, stop],
    'Laden stoppen, Neustart': [PRO, idle, async (r) => { await stop(r); r.start(); }],
    'Laden stoppen ersetzt Sofort laden, Neustart': [PRO, boost, async (r) => { await stop(r); r.start(); }],
    'Laden stoppen ersetzt Sofort laden, unter §14a': [{ ...P, ...PRO }, boost, stop],
    'Laden stoppen vorher nicht bestätigt': [PRO, async (r) => { await boost(r); await lost(r, () => stop(r)); }, () => {}],
    'Max-Ladestand vorher nicht bestätigt': [{ ...P, ...PRO }, async (r) => { await r.ticks(); Object.assign(r.cfg.optimizer, EOS); full(r); await lost(r, () => r.bridge.tick({ force: true })); }, () => {}],
    'Plan mit Max-Ladestand': [{ ...PRO, opt: EOS }, async (r) => { full(r); await r.ticks(); }, (r) => { r.max = null; }],
    'Not-Halt an und aufgehoben': [P, begin, halt],
    'Not-Halt nach Sofort laden trotz Max-Ladestand': [{ ...PRO, opt: EOS }, async (r) => { full(r); await r.ticks(); await boost(r); }, halt],
    'Not-Halt mit offenem Stopp': [{ ...P, ...PRO }, async (r) => { await r.ticks(); Object.assign(r.cfg.optimizer, EOS); full(r); await lost(r, () => r.bridge.tick({ force: true })); }, halt],
    'Neustart mit Datensatz': [P, begin, async (r) => { r.start(); await r.ticks(); }],
    'go-e gewählt, Aus, Not-Halt': [{ ...P, ...PRO }, begin, async (r) => { r.cfg.wallbox.type = 'goe'; await r.ticks(); await r.bridge.manualMode({ mode: 'off', command: () => r.other.stop() }); await halt(r); r.cfg.wallbox.type = 'victron'; }],
    'go-e gewählt, Sofort laden': [{ ...P, ...PRO }, begin, async (r) => { r.cfg.wallbox.type = 'goe'; await r.ticks(); await boost(r); await r.ticks(); r.cfg.wallbox.type = 'victron'; }],
  };
  for (const [name, [setup, before, during]] of Object.entries(CASES)) {
    for (const profile of ['huawei-sun2000', 'dvhub-mqtt']) {
      test(`${name} (${profile})`, async () => {
        const run = async (mode) => {
          const r = plant(mode, setup);
          await before(r);
          assert.equal(r.w.length > 0, before !== idle, 'Ausgangslage: DVhub steuert die Box bzw. noch nicht');
          await r.leave(profile);
          await during(r);
          await r.ticks();
          const away = { w: [...r.w], goe: [...r.goe], access: r.access, records: records(r), override: r.override?.kind ?? null,
            lastSent: r.bridge.getStatus().lastSent?.key ?? null, cap: r.guard.capW('wallbox') ?? null, p14a: r.state.ctrl.p14aWallboxCapW ?? null };
          r.w.length = 0;
          await r.back();
          return { away, after: { w: [...r.w], goe: r.goe.length, records: records(r), override: r.override?.kind ?? null, regs: [r.regs[3815], r.regs[3826], r.regs[3825]] }, halted: r.halted };
        };
        const tot = await run('tot');
        const zu = await run('gesperrt');
        assert.deepEqual([zu.away.access, zu.away.w], [0, []]);
        assert.deepEqual(zu.away, tot.away);
        assert.deepEqual(zu.after, tot.after);
        if (zu.halted) {
          assert.equal(zu.halted.ok, false);
          assert.equal(zu.halted.error, VICTRON_WALLBOX_UNTOUCHED_TEXT);
          assert.ok(!zu.halted.stopped && !zu.halted.released, 'kein Erfolg gemeldet');
        }
      });
    }
  }

  test('Not-Halt: eine andere Wallbox wird wie sonst zurückgenommen; ohne Victron-Datensatz bleibt ihre Antwort unverändert', async () => {
    for (const own of [true, false]) {
      const r = plant('gesperrt', { p14aW: own ? 4200 : null, pro: true });
      if (own) await r.ticks(); else r.cfg.wallbox.type = 'goe';
      await r.leave();
      r.other.dvhubState = async () => ({ known: true, active: true });
      r.cfg.wallbox.type = 'goe'; await boost(r);
      r.goe.length = 0; r.paused = true;
      const res = await r.bridge.emergencyStop();
      assert.deepEqual(r.goe, ['stop']);
      assert.deepEqual(res, own ? { ok: false, stopped: true, error: VICTRON_WALLBOX_UNTOUCHED_TEXT } : { ok: true, stopped: true });
      assert.equal(r.access, 0);
    }
  });
  test('Not-Halt ohne eigenen Befehl meldet bei gewählter Victron-Wallbox trotzdem keinen Erfolg', async () => {
    const r = plant('gesperrt');
    await r.leave();
    r.paused = true;
    const res = await r.bridge.emergencyStop();
    assert.deepEqual([res.ok, res.error, r.access], [false, VICTRON_WALLBOX_UNTOUCHED_TEXT, 0]);
  });
  test('„Sofort laden“ wird abgelehnt und ändert nichts; „Automatik“ unter einer Grenze meldet keinen Erfolg', async () => {
    const r = plant('gesperrt', { p14aW: 4200, pro: true });
    await r.ticks(); await stop(r);
    await r.leave();
    const before = JSON.stringify(records(r));
    assert.deepEqual(await boost(r), { ok: false, error: VICTRON_WALLBOX_BLOCKED_TEXT });
    assert.equal(r.override.kind, 'stop');
    for (const mode of ['pv', 'minpv']) assert.deepEqual(await r.bridge.manualMode({ mode, command: () => r.adapter.release() }), { ok: false, error: VICTRON_WALLBOX_BLOCKED_TEXT });
    assert.equal(JSON.stringify(records(r)), before);
    assert.deepEqual([r.access, r.w], [0, []]);
  });
});

describe('„Laden stoppen“ ist gespeichert, aber nirgends als ausgeführt gemeldet', () => {
  const ready = async ({ unitId = 40, found = 40 } = {}) => {
    const r = plant('gesperrt', { pro: true, unitId });
    await r.ticks(); await r.leave('huawei-sun2000'); r.found = found;
    return r;
  };
  const route = async (r, method, url, body) => {
    const logs = [];
    const ctx = { state: { meter: {}, victron: {}, epex: { data: [] }, energy: {}, telemetry: {}, keepalive: { appPulse: {} }, log: [],
      schedule: { rules: [], config: {}, active: {}, lastWrite: {}, manualOverride: {} }, ctrl: {} },
      getCfg: () => ({ apiToken: null, corsAllowedOrigins: [], allowedHosts: [], gridPositiveMeans: 'grid_import' }), getRawCfg: () => ({}),
      getLoadedConfig: () => ({ exists: true, valid: true, needsSetup: false }), getAppVersion: () => ({ version: '0.0.0-test' }),
      controlValue: () => 'off', pushLog: (e, d) => logs.push([e, d]), telemetrySafeWrite: () => {}, needsSetup: () => false, expireLeaseIfNeeded: () => {}, epexNowNext: () => null,
      licenseService: { requirePro: () => true, isProActive: () => true }, eosEvccBridge: r.bridge };
    const req = { method, url, headers: { host: 'dvhub.test', 'content-type': 'application/json' }, socket: { remoteAddress: '192.168.1.20' },
      on(ev, cb) { if (ev === 'data') setTimeout(() => cb(Buffer.from(JSON.stringify(body))), 0); if (ev === 'end') setTimeout(() => cb(), 1); return req; }, destroy() {} };
    const out = { status: 0, body: '' };
    const res = { writeHead(c) { out.status = c; }, setHeader() {}, end(b) { out.body = b == null ? '' : String(b); } };
    await createApiRoutes(ctx).handleRequest(req, res, new URL(url, 'http://dvhub.test'));
    return { status: out.status, body: JSON.parse(out.body), logs };
  };

  for (const unit of [{}, { unitId: 0, found: null }]) {
    const label = unit.found === null ? ', Unit-ID unbekannt' : '';
    test(`Antwort, Ereignisse, letzter Befehl und Status${label}`, async () => {
      const r = await ready(unit);
      const before = r.bridge.getStatus().lastSent;
      const out = await stop(r);
      assert.deepEqual([out.ok, out.error, out.override.kind], [true, VICTRON_WALLBOX_UNTOUCHED_TEXT, 'stop']);
      assert.deepEqual(out.result, { ok: false, error: VICTRON_WALLBOX_UNTOUCHED_TEXT, override: true });
      assert.equal(r.override.kind, 'stop', 'gespeichert');
      await r.ticks();
      const st = r.bridge.getStatus();
      assert.deepEqual([st.lastSent, st.lastError, st.chargerBlocked], [before, VICTRON_WALLBOX_UNTOUCHED_TEXT, true]);
      assert.ok(!r.logs.some(([e]) => e === 'ev_override_command'), 'kein gesendeter Befehl');
      assert.deepEqual([r.access, r.w], [0, []]);
    });
    test(`Familien-Panel: Fehler statt Erfolg, Stopp bleibt gespeichert${label}`, async () => {
      const r = await ready(unit);
      const res = await route(r, 'POST', '/api/family/evcc/mode', { loadpoint: 1, mode: 'off' });
      assert.equal(res.status, 400);
      assert.deepEqual([res.body.ok, res.body.error, res.body.stop], [false, VICTRON_WALLBOX_UNTOUCHED_TEXT, undefined]);
      assert.ok(!res.logs.some(([e]) => e === 'family_evcc_mode'));
      assert.deepEqual([r.override.kind, r.access], ['stop', 0]);
    });
  }
  test('Kachel und App (POST /api/ev/override): gespeichert mit Fehler, Protokoll nicht als Erfolg', async () => {
    const r = await ready();
    const res = await route(r, 'POST', '/api/ev/override', { kind: 'stop' });
    assert.equal(res.status, 200);
    assert.deepEqual([res.body.ok, res.body.error, res.body.result.ok, res.body.result.skipped], [true, VICTRON_WALLBOX_UNTOUCHED_TEXT, false, undefined]);
    const [, log] = res.logs.find(([e]) => e === 'ev_override_set');
    assert.deepEqual([log.ok, log.error], [false, VICTRON_WALLBOX_UNTOUCHED_TEXT]);
    const denied = await route(r, 'POST', '/api/ev/override', { kind: 'charge', powerW: 5000 });
    assert.deepEqual([denied.status, denied.body.error, r.override.kind], [400, VICTRON_WALLBOX_BLOCKED_TEXT, 'stop']);
    assert.equal(r.access, 0);
    const tile = fs.readFileSync(new URL('../public/ev-tile.js', import.meta.url), 'utf8');
    assert.match(tile, /isStop \? \(data\.chargerBlocked \? 'Laden stoppen gespeichert' : 'Laden gestoppt'\)/);
  });
  test('MQTT cmd/ev/stop: Protokoll nicht als Erfolg', async () => {
    const r = await ready();
    const logs = [];
    const sub = createMqttCommandSubscriber({ subscribe() {}, publish() {}, get connected() { return true; } },
      { getCfg: () => ({ mqtt: { topicPrefix: 'dvhub', haDiscovery: { enabled: true } }, optimizer: {} }), pushLog: (e, d) => logs.push([e, d]), eosEvccBridge: r.bridge });
    await sub._handleMessage('dvhub/cmd/ev/stop', 'ON');
    const [, log] = logs.find(([e]) => e === 'mqtt_ev_stop');
    assert.deepEqual([log.on, log.ok, log.error, r.override.kind, r.access], [true, false, VICTRON_WALLBOX_UNTOUCHED_TEXT, 'stop', 0]);
  });
  test('mit Victron bleibt alles beim Alten: gesendet, ohne Fehler', async () => {
    const r = plant('gesperrt', { pro: true });
    await r.ticks();
    const fam = await route(r, 'POST', '/api/family/evcc/mode', { loadpoint: 1, mode: 'off' });
    assert.deepEqual([fam.status, fam.body.ok, fam.body.stop, fam.logs.some(([e]) => e === 'family_evcc_mode')], [200, true, true, true]);
    const res = await route(r, 'POST', '/api/ev/override', { kind: 'stop' });
    assert.deepEqual([res.body.ok, 'error' in res.body, res.logs.find(([e]) => e === 'ev_override_set')[1].ok], [true, false, true]);
    assert.ok(r.w.includes('gx:3826=0'));
    assert.deepEqual([r.bridge.getStatus().chargerBlocked, r.bridge.getStatus().lastError], [false, null]);
  });
});

describe('§14a: zählt nicht für Pmin,14a, die erlaubte Summe wird nie höher', () => {
  const run = (manufacturer, { others, battery, limit, allocation }) => {
    const cfg = { manufacturer, gridPositiveMeans: 'grid_import', victron: { host: 'x' }, wallbox: { type: 'victron', victron: { unitId: 40 } },
      optimizer: { evMaxChargeW: 11000, maxChargeW: battery }, paragraph14a: { allocation, relay: { enabled: limit == null, topic: 'r' } } };
    const subs = new Map();
    const state = { ctrl: { eebusConsumptionLimitW: limit }, victron: { batteryPowerW: 0 }, meter: { ok: true, updatedAt: Date.now(), grid_total_w: 0 } };
    const svc = createParagraph14aService({ state, getCfg: () => cfg, pushLog: () => {}, mqttHub: { subscribe: (t, fn) => subs.set(t, fn) },
      eebus: { consumptionDevices: () => others.map((maxW, i) => ({ id: `g${i}`, name: `g${i}`, kind: 'waermepumpe', maxW, powerW: maxW })) } }, { setInterval: () => 0, clearInterval: () => {} });
    svc.update(); subs.get('r')?.('r', '1'); svc.update();
    const u = state.p14a;
    return { active: u.active, n: u.n, pminW: svc.pminW(), eebusW: Math.max(4200, svc.pminW()), limitW: u.limitW, budgetW: u.budgetW, share: state.ctrl.p14aWallboxCapW,
      sum: Object.values(u.shares).reduce((a, w) => a + w, 0) };
  };
  for (const [name, others] of Object.entries({ 'kein weiteres Gerät': [], 'ein Gerät': [5000], 'ein großes Gerät': [14000], 'mehrere Geräte': [5000, 14000, 8000] })) {
    test(name, () => {
      for (const battery of [0, 10000]) for (const limit of [null, 3000, 4200, 9000, 20000]) for (const allocation of ['priority', 'proportional', 'equal']) {
        const o = { others, battery, limit, allocation };
        const free = run('victron', o);
        const zu = run('huawei-sun2000', o);
        const key = JSON.stringify(o);
        assert.ok(free.active && zu.active, key);
        assert.ok(zu.pminW < free.pminW && zu.n === free.n - 1, key);
        for (const k of ['eebusW', 'limitW', 'budgetW', 'sum']) assert.ok(zu[k] <= free[k], `${k} ${zu[k]} ≤ ${free[k]} ${key}`);
        assert.ok(zu.eebusW >= 4200);
        assert.ok(Number.isFinite(zu.share), 'ihr Anteil bleibt belegt');
        if (limit != null) assert.equal(zu.share, free.share, key);
      }
    });
  }
  test('eine andere Wallbox zählt mit demselben Profil', () => {
    const src = fs.readFileSync(new URL('../services/paragraph14a/index.js', import.meta.url), 'utf8');
    assert.match(src, /charger === 'victron' && victronWallboxBlocked\(cfg\) \? list\.filter/);
  });
});

describe('Hinweise', () => {
  test('Text nennt die mögliche letzte Vorgabe und die Prüfung an der Box', () => {
    assert.match(VICTRON_WALLBOX_BLOCKED_TEXT, /letzte Vorgabe kann dort noch gelten.*lädt.*gedrosselt.*gestoppt.*an der Wallbox prüfen und umstellen/);
    assert.match(VICTRON_WALLBOX_UNTOUCHED_TEXT, /nicht steuern und hat sie nicht angesprochen\. Bitte direkt an der Wallbox prüfen/);
  });
  test('der Systemhinweis hängt nur an der Config: beim Start und nach jeder neuen Config', () => {
    const src = fs.readFileSync(new URL('../server.js', import.meta.url), 'utf8');
    assert.match(src, /setSystemWarning\('wallbox_victron_blocked',\s+current\?\.wallbox\?\.type === 'victron' && victronWallboxBlocked\(current\) \? VICTRON_WALLBOX_BLOCKED_TEXT : null\);\n};\nrefreshVictronWallboxWarning\(\);\nvictronWallboxWarningRefresh = refreshVictronWallboxWarning;/);
    assert.match(src.slice(src.indexOf('function applyLoadedConfig('), src.indexOf('function refreshDerivedBatteryCapacity(')), /victronWallboxWarningRefresh\(\)/);
    assert.match(src, /isBlocked: \(\) => victronWallboxBlocked\(ctx\.getCfg\(\)\)/);
  });
});
