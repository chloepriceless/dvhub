// test/helpers/wallbox-devices.js — Geräte-Attrappen für alle Wallbox-Anbindungen.
//
// Echt ist der Treibercode, nachgebaut nur das Gerät (Register, HTTP auf
// 127.0.0.1, WebSocket/MQTT/OCPP/EEBUS im Speicher). amps() = was die Attrappe
// gerade erlaubt, nach der Beschreibung im Kopf des Treibers. Kein Nachweis für
// echte Geräte.
//
// Jedes Gerät führt mit: steps = [{ cmd, amps }] — jeder Befehl in der
// Reihenfolge und der danach erlaubte Strom. fault(mode, match):
//   'reject' nichts übernommen, Fehler · 'lost' übernommen, Antwort fehlt ·
//   'ignored' Antwort „ok“, nichts übernommen. match (RegExp) trifft nur
//   passende Befehle, once nur den ersten.
import http from 'node:http';
import { EventEmitter } from 'node:events';
import * as A from '../../services/wallbox/adapters.js';
import * as WP from '../../services/wallbox/wattpilot.js';
import { createAblAdapter } from '../../services/wallbox/abl.js';
import { createBenderAdapter } from '../../services/wallbox/bender.js';
import { createCharxAdapter } from '../../services/wallbox/charx.js';
import { createEm2goAdapter, createDaheimladenAdapter } from '../../services/wallbox/em2go.js';
import { createHeidelbergAdapter } from '../../services/wallbox/heidelberg.js';
import { createKebaAdapter } from '../../services/wallbox/keba.js';
import { createNexblueAdapter, encodeDcba32, decodeDcbaFloat } from '../../services/wallbox/nexblue.js';
import { createNrgkickAdapter } from '../../services/wallbox/nrgkick.js';
import { createOcppAdapter } from '../../services/wallbox/ocpp.js';
import { createOpenWbAdapter, _resetOpenWbConnections } from '../../services/wallbox/openwb.js';
import { createEebusWallboxAdapter } from '../../services/wallbox/eebus-wallbox.js';
import { createPeblarAdapter } from '../../services/wallbox/peblar.js';
import { createPhoenixAdapter } from '../../services/wallbox/phoenix.js';
import { createSaliaAdapter } from '../../services/wallbox/salia.js';
import { createSchneiderAdapter } from '../../services/wallbox/schneider.js';
import { createSmartevseAdapter } from '../../services/wallbox/smartevse.js';
import { createSmartwbAdapter } from '../../services/wallbox/smartwb.js';
import { createWarpAdapter } from '../../services/wallbox/warp.js';

export const EEBUS_SKI = 'e'.repeat(40);

function base() {
  const d = { steps: [], faults: [], amps: () => 0, onStep: null };
  d.fault = (mode, match = null, once = false) => { d.faults = mode ? [{ mode, match, once }] : []; };
  d.modeFor = (cmd) => {
    const f = d.faults.find((x) => !x.match || x.match.test(cmd));
    if (f?.once) d.faults = d.faults.filter((x) => x !== f);
    return f?.mode ?? null;
  };
  // Befehl ausführen; liefert den Fehlermodus (null = normal quittiert).
  d.run = (cmd, apply) => {
    const mode = d.modeFor(cmd);
    if (mode !== 'reject' && mode !== 'ignored') apply();
    const step = { cmd, amps: d.amps(), mode };
    d.steps.push(step);
    d.onStep?.(step);
    return mode;
  };
  d.cmds = (from = 0) => d.steps.slice(from).map((s) => s.cmd);
  return d;
}

// --- Modbus im Speicher ------------------------------------------------------
function modbus(init, { onWrite } = {}) {
  const d = base();
  d.regs = new Map(Object.entries(init).map(([k, v]) => [Number(k), v]));
  d.coils = new Map();
  const write = async (fc, address, vals, map = d.regs) => {
    const mode = d.run(`FC${fc} ${address}=${vals.join(',')}`, () => vals.forEach((v, i) => {
      const old = map.get(address + i);
      map.set(address + i, v);
      onWrite?.(address + i, v, old, d);
    }));
    if (mode === 'reject') throw new Error('modbus exception 4');
    if (mode === 'lost') throw new Error('modbus timeout');
  };
  d.transport = {
    type: 'modbus',
    mbRequest: async ({ address, quantity }) => Array.from({ length: quantity }, (_, i) => d.regs.get(address + i) ?? 0),
    mbWriteSingle: ({ address, value }) => write(6, address, [value]),
    mbWriteMultiple: ({ address, values }) => write(16, address, values),
    mbWriteCoil: ({ address, value }) => write(5, address, [value], d.coils),
  };
  return d;
}
const g = (d, a) => d.regs.get(a) ?? 0;
// Vor jedem Lesen Lade-Zustand und Leistung der Attrappe eintragen.
function report(d, fill) {
  const real = d.transport.mbRequest;
  d.transport.mbRequest = async (q) => { fill(d.regs, d.amps()); return real(q); };
  return d;
}

function mbDevice(type, d, make, amps, { stop, set, ...extra } = {}) {
  d.amps = () => amps(d);
  return (clock) => Object.assign(d, {
    type, makeAdapter: () => make({ getTransport: () => d.transport, now: clock }),
    handStop: () => stop(d), handSet: (a) => set(d, a), close: async () => {}, ...extra,
  });
}

// --- HTTP auf 127.0.0.1 ------------------------------------------------------
export async function localServer(handler) {
  const s = http.createServer((req, res) => {
    let raw = '';
    req.on('data', (c) => { raw += c; });
    req.on('end', () => handler(req, res, raw));
  });
  await new Promise((r) => s.listen(0, '127.0.0.1', r));
  return { host: `127.0.0.1:${s.address().port}`, close: () => new Promise((r) => { s.closeAllConnections?.(); s.close(r); }) };
}

async function web(d, { isWrite, read, apply, reply = () => ({}), ignored = () => ({}) }) {
  const srv = await localServer((req, res, raw) => {
    const u = new URL(req.url, 'http://x');
    const send = (code, body) => { res.writeHead(code, { 'content-type': 'application/json' }); res.end(JSON.stringify(body ?? {})); };
    if (!isWrite(req, u)) return send(200, read(req, u));
    const mode = d.run(`${req.method === 'GET' ? '' : `${req.method} `}${req.url}${raw ? ` ${raw}` : ''}`, () => apply(u, raw, req));
    if (mode === 'reject') return send(500, {});
    if (mode === 'lost') return res.destroy();
    return send(200, mode === 'ignored' ? ignored(u) : reply(u, raw));
  });
  Object.assign(d, { host: srv.host, close: srv.close });
  return d;
}
const webDevice = (type, d, makeAdapter, extra) => () => Object.assign(d, { type, makeAdapter, ...extra });

async function em2go(type, make) {
  const d = modbus({ 0: 4, 2: 1, 32: 160, 91: 160, 93: 0 }, {
    onWrite: (a, v, _old, b) => {
      if (a === 95 && g(b, 93) === 1) b.regs.set(0, v === 1 ? 4 : 6);
      if (a === 93 && v === 0) b.regs.set(0, 4);
    },
  });
  // 2 Kabel, 6/8/10 Strom (0,1 A), 12/13 Leistung
  const real = d.transport.mbRequest;
  d.transport.mbRequest = async (q) => {
    for (const r of [6, 8, 10]) d.regs.set(r, d.amps() * 10);
    d.regs.set(13, d.amps() * 690);
    return real(q);
  };
  return mbDevice(type, d, (x) => make(() => ({ host: 'x' }), x), (b) => (g(b, 0) === 4 ? g(b, 91) / 10 : 0), {
    stop: (b) => { b.regs.set(93, 1); b.regs.set(0, 6); },
    set: (b, a) => { b.regs.set(0, 4); b.regs.set(91, a * 10); },
  });
}

function eebusDevice(opev) {
  return async () => {
    const d = base();
    const b = { lpc: null, opev: null };
    d.box = b;
    d.amps = () => Math.min(16, b.opev ?? 16, b.lpc == null ? 16 : Math.floor(b.lpc / 690));
    const write = async (cmd, fn) => {
      const mode = d.run(cmd, fn);
      if (mode === 'reject') return { ok: false, error: 'write failed' };
      return mode === 'lost' ? { ok: false, error: 'timeout' } : { ok: true };
    };
    const service = {
      deviceInfo: (s) => (s === EEBUS_SKI ? {
        connected: true, hasLpc: true, powerW: 5000,
        ev: d.opevOn ? { connected: true, opev: true, opevStop: true, maxA: 16 } : null,
      } : null),
      evMinCurrentA: () => d.minA ?? null,
      setEmsLimit: (_s, w) => write(`LPC ${w ?? 'frei'}`, () => { b.lpc = w; }),
      setEvCurrentLimits: (_s, a) => write(`OPEV ${a ?? 'frei'}`, () => { b.opev = a ? a[0] : null; }),
    };
    d.opevOn = opev;
    return () => Object.assign(d, {
      type: 'eebus', makeAdapter: () => createEebusWallboxAdapter(() => ({ ski: EEBUS_SKI, phases: 3 }), { getEebus: () => service }),
      handStop: null, handSet: null, close: async () => {},
    });
  };
}

/** Name → Fabrik: async () => (clock) => Gerät. */
export const WALLBOX_DEVICES = {
  // frc: 0 neutral (lädt, wenn das Auto steckt), 1 aus, 2 an
  goe: async () => {
    const d = base();
    const b = { amp: 16, frc: 0 };
    d.box = b;
    d.amps = () => (b.frc === 1 ? 0 : b.amp);
    // partial: Schlüssel, die die Box in einer Anfrage ablehnt (die übrigen nimmt sie an)
    d.partial = new Set();
    await web(d, {
      isWrite: (_r, u) => u.pathname === '/api/set',
      read: () => ({ ...b, car: b.frc === 1 ? 4 : 2, alw: b.frc !== 1, nrg: Array(12).fill(0).fill(d.amps() * 690, 11) }),
      apply: (u) => { for (const [k, v] of u.searchParams) if (!d.partial.has(k)) b[k] = Number(v); },
      reply: (u) => Object.fromEntries([...u.searchParams.keys()].map((k) => [k, d.partial.has(k) ? 'abgelehnt' : true])),
    });
    return webDevice('goe', d, () => A.createGoeAdapter(() => ({ url: `http://${d.host}` })), {
      handStop: () => { b.frc = 1; }, handSet: (a) => { b.frc = 2; b.amp = a; },
    });
  },
  // Je Feld gilt der Auftrag mit dem höchsten Vorrang; der kleinere der beiden
  // Ströme begrenzt. Handbedienung: Client 1, Vorrang 1000; DVhub 500.
  openevse: async () => {
    const d = base();
    const claims = new Map();
    Object.assign(d, { claims, defaultState: 'active' });
    const top = (f) => [...claims.values()].filter((c) => c[f] !== undefined).sort((x, y) => y.priority - x.priority)[0]?.[f];
    d.amps = () => ((top('state') ?? d.defaultState) === 'disabled' ? 0 : Math.min(16, top('charge_current') ?? 99, top('max_current') ?? 99));
    await web(d, {
      isWrite: (r) => r.method === 'POST' || r.method === 'DELETE',
      read: (_r, u) => (u.pathname === '/claims' ? [...claims].map(([client, c]) => ({ client, ...c }))
        : { status: d.amps() > 0 ? 'active' : 'disabled', vehicle: 1, pilot: d.amps(), amp: d.amps() * 1000, power: d.amps() * 690 }),
      apply: (u, raw, r) => {
        const client = Number(u.pathname.split('/')[2]);
        if (r.method === 'DELETE') claims.delete(client);
        else claims.set(client, { priority: 500, ...JSON.parse(raw) });
      },
    });
    return webDevice('openevse', d, () => A.createOpenEvseAdapter(() => ({ url: `http://${d.host}` })), {
      handStop: () => claims.set(1, { priority: 1000, state: 'disabled' }),
      handSet: (a) => claims.set(1, { priority: 1000, state: 'active', charge_current: a }),
    });
  },
  wattpilot: async () => () => {
    const d = base();
    const st = { car: 2, amp: 16, frc: 0, ama: 16, nrg: Array(16).fill(0) };
    d.box = st;
    d.amps = () => (st.frc === 1 ? 0 : Math.min(st.amp, st.ama));
    let key;
    let ws = null;
    const byHand = (x) => { Object.assign(st, x); ws?.emit({ type: 'deltaStatus', status: x }); };
    class FakeWs {
      constructor() {
        this.l = {};
        ws = this;
        setImmediate(async () => {
          key = await WP.wattpilotPasswordKey('testpw', '1');
          this.emit({ type: 'hello', serial: '1' });
          this.emit({ type: 'authRequired', hash: 'pbkdf2', token1: 'a', token2: 'b' });
        });
      }
      addEventListener(n, f) { (this.l[n] ||= []).push(f); }
      emit(m) { for (const f of this.l.message || []) f({ data: JSON.stringify(m) }); }
      close() {}
      send(raw) {
        const m = JSON.parse(raw);
        if (m.type === 'auth') { this.emit({ type: 'authSuccess' }); this.emit({ type: 'fullStatus', status: { ...st } }); return; }
        const i = JSON.parse(m.data);
        if (m.hmac !== WP.wattpilotHmac(key, m.data)) { this.emit({ type: 'response', requestId: m.requestId, success: false, message: 'hmac' }); return; }
        const mode = d.run(`${i.key}=${i.value}`, () => { st[i.key] = i.value; });
        if (mode === 'lost') { this.emit({ type: 'response', requestId: m.requestId, success: false, message: 'timeout' }); return; }
        this.emit(mode === 'reject'
          ? { type: 'response', requestId: m.requestId, success: false, message: 'abgelehnt' }
          : { type: 'response', requestId: m.requestId, success: true, status: { [i.key]: st[i.key] } });
      }
    }
    WP._resetWattpilotConnections();
    return Object.assign(d, {
      type: 'wattpilot', makeAdapter: () => A.createWattpilotAdapter(() => ({ host: '192.0.2.8', password: 'testpw' }), { WebSocketImpl: FakeWs }),
      handStop: () => byHand({ frc: 1 }), handSet: (a) => byHand({ frc: 2, amp: a }), close: async () => WP._resetWattpilotConnections(),
    });
  },
  victron: async () => {
    const d = modbus({ 3814: 32, 3815: 1, 3825: 16, 3826: 1, 3824: 2 });
    // Meldung: 3821 Leistung, 3823 Strom, 3824 Status (2 = lädt, 1 = verbunden)
    const real = d.transport.mbRequest;
    d.transport.mbRequest = async (q) => {
      const a = d.amps();
      d.regs.set(3821, a * 690); d.regs.set(3823, a); d.regs.set(3824, a > 0 ? 2 : 1);
      return real(q);
    };
    return mbDevice('victron', d, (x) => A.createVictronEvcsAdapter(() => ({ unitId: 40 }), { getTransport: x.getTransport, getVictron: () => ({ host: '192.0.2.1' }) }),
      (b) => (g(b, 3815) === 0 ? (g(b, 3826) === 1 ? Math.min(g(b, 3825), g(b, 3814)) : 0) : Math.min(16, g(b, 3814))), {
        stop: (b) => { b.regs.set(3815, 0); b.regs.set(3826, 0); },
        set: (b, a) => { b.regs.set(3815, 0); b.regs.set(3826, 1); b.regs.set(3825, a); },
      });
  },
  'openwb-pro': async () => {
    const d = base();
    const b = { a: 16 };
    d.box = b;
    d.amps = () => b.a;
    await web(d, {
      isWrite: (r) => r.method === 'POST',
      read: () => ({ plug_state: true, charge_state: b.a > 0, power_all: b.a * 690, offered_current: b.a }),
      apply: (_u, raw) => { b.a = Number(new URLSearchParams(raw).get('ampere')); },
    });
    return webDevice('openwb', d, () => createOpenWbAdapter(() => ({ host: d.host, mode: 'pro' })), { handStop: () => { b.a = 0; }, handSet: (a) => { b.a = a; } });
  },
  'openwb-ladepunkt': async () => (clock) => {
    const d = base();
    const b = { a: 16 };
    d.box = b;
    d.amps = () => b.a;
    const connect = () => Object.assign(new EventEmitter(), {
      connected: true, subscribe() {}, end() {},
      publish(topic, value, _o, cb) {
        if (!topic.endsWith('set_current')) return cb();
        const mode = d.run(`set_current=${value}`, () => { b.a = Number(value); });
        return mode === 'reject' || mode === 'lost' ? cb(new Error(mode)) : cb();
      },
    });
    _resetOpenWbConnections();
    return Object.assign(d, {
      type: 'openwb', makeAdapter: () => createOpenWbAdapter(() => ({ host: '192.0.2.9', mode: 'secondary' }), { mqttConnect: connect, now: clock }),
      handStop: () => { b.a = 0; }, handSet: (a) => { b.a = a; }, close: async () => _resetOpenWbConnections(),
    });
  },
  'eebus-lpc': eebusDevice(false),
  'eebus-opev': eebusDevice(true),
  charx: async () => mbDevice('charx', report(modbus({ 1101: 16, 1300: 1, 1301: 16 }), (regs, a) => {
    regs.set(1299, a > 0 ? 0x4332 : 0x4231); regs.set(1244, Math.floor((a * 690_000) / 65536)); regs.set(1245, (a * 690_000) % 65536); regs.set(1297, a);
  }), (x) => createCharxAdapter(() => ({ host: 'x', chargePoint: 1 }), x),
    (b) => (g(b, 1300) ? g(b, 1301) : 0), { stop: (b) => b.regs.set(1300, 0), set: (b, a) => { b.regs.set(1300, 1); b.regs.set(1301, a); } }),
  // Ohne „externe Steuerung“ gelten die übrigen Ladeslots (hier 16 A).
  warp: async () => {
    const d = base();
    const b = { en: false, cur: 16000 };
    d.box = b;
    d.amps = () => (b.en ? Math.min(16, b.cur / 1000) : 16);
    await web(d, {
      isWrite: (r) => r.method === 'POST',
      read: (_r, u) => (u.pathname.endsWith('evse/state') ? { charger_state: d.amps() > 0 ? 3 : 1, allowed_charging_current: d.amps() * 1000 }
        : u.pathname.endsWith('external_enabled') ? { enabled: b.en } : { power: d.amps() * 690 }),
      apply: (u, raw) => {
        const o = JSON.parse(raw);
        if (u.pathname.endsWith('external_enabled')) b.en = o.enabled; else b.cur = o.current;
      },
    });
    return webDevice('warp', d, () => createWarpAdapter(() => ({ host: d.host })), { handStop: () => { b.en = true; b.cur = 0; }, handSet: (a) => { b.en = true; b.cur = a * 1000; } });
  },
  ocpp: async () => () => {
    const d = base();
    const b = { limit: null, tx: 1 };
    d.box = b;
    d.amps = () => (b.tx ? Math.min(16, b.limit ?? 16) : 0);
    const server = {
      list: () => [{ id: 'CP', connected: true }],
      chargePoint: () => ({ connected: true, connectors: { 1: { status: b.tx ? 'Charging' : 'Preparing', transactionId: b.tx, powerW: d.amps() * 690 } } }),
      callAction: async (_id, action, p) => {
        const lim = p.csChargingProfiles?.chargingSchedule.chargingSchedulePeriod[0].limit;
        const mode = d.run(`${action}${lim == null ? '' : ` ${lim}`}`, () => {
          if (action === 'SetChargingProfile') b.limit = lim;
          if (action === 'ClearChargingProfile') b.limit = null;
          if (action === 'RemoteStartTransaction') b.tx = 1;
        });
        if (mode === 'reject') return { ok: true, payload: { status: 'Rejected' } };
        return mode === 'lost' ? { ok: false, error: 'timeout' } : { ok: true, payload: { status: 'Accepted' } };
      },
    };
    return Object.assign(d, {
      type: 'ocpp', makeAdapter: () => createOcppAdapter(() => ({}), { getServer: () => server }),
      handStop: () => { b.tx = null; }, handSet: null, close: async () => {},
    });
  },
  // Ladeleistung in mW (1020/1021), Zustand 1000/1001: 3 = lädt, 5 = unterbrochen
  keba: async () => {
    const d = modbus({ 1110: 0, 1111: 16000, 5004: 16000, 5014: 1 });
    const real = d.transport.mbRequest;
    d.transport.mbRequest = async (q) => {
      const mw = d.amps() * 690_000;
      d.regs.set(1001, d.amps() > 0 ? 3 : 5); d.regs.set(1005, 7);
      d.regs.set(1020, Math.floor(mw / 65536)); d.regs.set(1021, mw % 65536);
      return real(q);
    };
    return mbDevice('keba', d, (x) => createKebaAdapter(() => ({ host: 'x', model: 'p30' }), x),
      (b) => (g(b, 5014) ? Math.min(16, g(b, 5004) / 1000) : 0),
      { stop: (b) => b.regs.set(5014, 0), set: (b, a) => { b.regs.set(5014, 1); b.regs.set(5004, a * 1000); } });
  },
  // 5: 7 = lädt, 5 = verbunden; 6–8 Strom (0,1 A); 14 Leistung
  heidelberg: async () => {
    const d = modbus({ 100: 16, 261: 160 });
    const real = d.transport.mbRequest;
    d.transport.mbRequest = async (q) => {
      const a = d.amps();
      d.regs.set(5, a > 0 ? 7 : 5); for (const r of [6, 7, 8]) d.regs.set(r, a * 10); d.regs.set(14, a * 690);
      return real(q);
    };
    return mbDevice('heidelberg', d, (x) => createHeidelbergAdapter(() => ({ host: 'x' }), x), (b) => Math.min(16, g(b, 261) / 10),
      { stop: (b) => b.regs.set(261, 0), set: (b, a) => b.regs.set(261, a * 10) });
  },
  // 122: 3 = lädt, 2 = verbunden; 220/221 Leistung (W)
  bender: async () => {
    const d = modbus({ 1000: 16 });
    const real = d.transport.mbRequest;
    d.transport.mbRequest = async (q) => {
      d.regs.set(122, d.amps() > 0 ? 3 : 2); d.regs.set(221, d.amps() * 690);
      return real(q);
    };
    return mbDevice('bender', d, (x) => createBenderAdapter(() => ({ host: 'x' }), x), (b) => Math.min(16, g(b, 1000)),
      { stop: (b) => b.regs.set(1000, 0), set: (b, a) => b.regs.set(1000, a) });
  },
  // Annahme: ECO/POWER lädt mit 16 A, ein Moduswechsel setzt die Grenze auf
  // 16 A, Start/Stopp (202) wirkt in jedem Modus, wenn stopAnyMode gesetzt ist.
  salia: async () => {
    const d = modbus({ 106: 1, 201: 16, 202: 1 }, { onWrite: (a, v, old, b) => { if (a === 106 && v !== old) b.regs.set(201, 16); } });
    d.stopAnyMode = false;
    const real = d.transport.mbRequest;
    d.transport.mbRequest = async (q) => {
      const f = Buffer.alloc(4); f.writeFloatBE(d.amps() * 690);
      d.regs.set(0, d.amps() > 0 ? 2 : 3); d.regs.set(1014, f.readUInt16BE(0)); d.regs.set(1015, f.readUInt16BE(2));
      return real(q);
    };
    return mbDevice('salia', d, (x) => createSaliaAdapter(() => ({ host: 'x' }), x), (b) => {
      if (g(b, 106) !== 2) return d.stopAnyMode && !g(b, 202) ? 0 : 16;
      return g(b, 202) ? Math.min(16, g(b, 201)) : 0;
    }, { stop: (b) => { b.regs.set(106, 2); b.regs.set(202, 0); }, set: (b, a) => { b.regs.set(106, 2); b.regs.set(202, 1); b.regs.set(201, a); } });
  },
  peblar: async () => mbDevice('peblar', report(modbus({ 40000: 0, 40001: 16000 }), (regs, a) => {
    regs.set(30110, a > 0 ? 0x4300 : 0x4200); regs.set(30015, a * 690);
  }), (x) => createPeblarAdapter(() => ({ host: 'x' }), x),
    (b) => Math.min(16, (g(b, 40000) * 65536 + g(b, 40001)) / 1000),
    { stop: (b) => { b.regs.set(40000, 0); b.regs.set(40001, 0); }, set: (b, a) => { b.regs.set(40000, 0); b.regs.set(40001, a * 1000); } }),
  nrgkick: async () => {
    const d = base();
    const b = { current_set: 16, charge_pause: 0 };
    d.box = b;
    d.amps = () => (b.charge_pause ? 0 : b.current_set);
    d.partial = new Set();
    await web(d, {
      isWrite: (_r, u) => u.pathname === '/control',
      read: (_r, u) => (u.pathname === '/info' ? { general: { rated_current: 16 } }
        : { general: { status: b.charge_pause ? 2 : 3 }, powerflow: { total_active_power: d.amps() * 690 } }),
      apply: (u) => { for (const [k, v] of u.searchParams) if (!d.partial.has(k)) b[k] = Number(v); },
    });
    return webDevice('nrgkick', d, () => createNrgkickAdapter(() => ({ host: d.host })), {
      handStop: () => { b.charge_pause = 1; }, handSet: (a) => { b.charge_pause = 0; b.current_set = a; },
    });
  },
  abl: async () => mbDevice('abl', report(modbus({ 0x0124: 160, 0x3032: 160 }), (regs, a) => {
    regs.set(0x3031, a > 0 ? 0xc2 : 0xb1); regs.set(0x300e, a * 690);
  }), (x) => createAblAdapter(() => ({ host: 'x' }), x),
    (b) => g(b, 0x3032) / 10, { stop: (b) => b.regs.set(0x3032, 0), set: (b, a) => b.regs.set(0x3032, a * 10) }),
  smartwb: async () => {
    const d = base();
    const b = { cur: 16, active: true };
    d.box = b;
    d.amps = () => (b.active ? b.cur : 0);
    await web(d, {
      isWrite: (_r, u) => u.pathname.startsWith('/set'),
      read: () => ({ list: [{ vehicleState: b.active ? 3 : 2, actualPower: d.amps() * 0.69, actualCurrent: b.cur, maxCurrent: 16, alwaysActive: false }] }),
      apply: (u) => {
        if (u.pathname === '/setCurrent') b.cur = Number(u.searchParams.get('current'));
        if (u.pathname === '/setStatus') b.active = u.searchParams.get('active') === 'true';
      },
    });
    return webDevice('smartwb', d, () => createSmartwbAdapter(() => ({ host: d.host })), { handStop: () => { b.active = false; }, handSet: (a) => { b.active = true; b.cur = a; } });
  },
  nexblue: async () => {
    const d = report(modbus({}), (regs, a) => {
      const [lo, hi] = encodeDcba32('float', a * 690);
      regs.set(100, a > 0 ? 2 : 1); regs.set(126, lo); regs.set(127, hi);
    });
    const put = (b, a) => encodeDcba32('float', a).forEach((v, i) => b.regs.set(1000 + i, v));
    put(d, 16);
    return mbDevice('nexblue', d, (x) => createNexblueAdapter(() => ({ host: 'x' }), x),
      (b) => Math.min(16, decodeDcbaFloat(g(b, 1000), g(b, 1001))), { stop: (b) => put(b, 0), set: put });
  },
  smartevse: async () => {
    const d = base();
    const b = { mode: 1, ov: 0, min: 6, max: 16 };
    d.box = b;
    d.amps = () => (b.mode === 1 || b.mode === 3 ? (b.ov ? b.ov / 10 : b.max) : 0);
    await web(d, {
      isWrite: (r) => r.method === 'POST',
      read: () => ({
        mode_id: b.mode, evse: { state_id: d.amps() > 0 ? 2 : 1, error_id: 0 },
        ev_meter: { description: 'x', import_active_power: d.amps() * 690, currents: {} },
        settings: { override_current: b.ov, current_min: b.min, current_max: b.max },
      }),
      apply: (u) => {
        const q = u.searchParams;
        if (q.has('mode')) b.mode = Number(q.get('mode'));
        if (q.has('override_current')) b.ov = Number(q.get('override_current'));
        if (q.has('disable_override_current')) b.ov = 0;
      },
    });
    return webDevice('smartevse', d, () => createSmartevseAdapter(() => ({ host: d.host })), { handStop: () => { b.mode = 0; }, handSet: (a) => { b.mode = 1; b.ov = a * 10; } });
  },
  em2go: () => em2go('em2go', createEm2goAdapter),
  daheimladen: () => em2go('daheimladen', createDaheimladenAdapter),
  schneider: async () => mbDevice('schneider', report(modbus({ 4004: 16 }), (regs, a) => {
    const f = Buffer.alloc(4); f.writeFloatBE(a * 0.69);
    regs.set(1, a > 0 ? 8 : 7); regs.set(3059, f.readUInt16BE(2)); regs.set(3060, f.readUInt16BE(0));
  }), (x) => createSchneiderAdapter(() => ({ host: 'x' }), x),
    (b) => Math.min(16, g(b, 4004)), { stop: (b) => b.regs.set(4004, 0), set: (b, a) => b.regs.set(4004, a) }),
  // 100: 'C' = lädt, 'B' = verbunden; 120 Leistung (W, niederwertiges Wort zuerst)
  phoenix: async () => {
    const d = modbus({ 101: 32, 104: 1 << 9, 528: 16 });
    d.coils.set(400, true);
    const real = d.transport.mbRequest;
    d.transport.mbRequest = async (q) => {
      d.regs.set(100, d.amps() > 0 ? 0x43 : 0x42); d.regs.set(120, d.amps() * 690); d.regs.set(114, d.amps());
      return real(q);
    };
    return mbDevice('phoenix', d, (x) => createPhoenixAdapter(() => ({ host: 'x' }), x), (b) => (b.coils.get(400) ? Math.min(16, g(b, 528)) : 0),
      { stop: (b) => b.coils.set(400, false), set: (b, a) => { b.coils.set(400, true); b.regs.set(528, a); } });
  },
};

/** Treiber, die denselben Wert 5 min lang nicht noch einmal schreiben. */
export const MEMO_DRIVERS = Object.freeze(['keba', 'heidelberg', 'bender', 'salia', 'em2go', 'daheimladen', 'phoenix']);
/** Boxen mit reiner Strom-Obergrenze (limit/unlimit/limitState). */
export const LIMIT_DRIVERS = Object.freeze(['goe', 'openevse', 'wattpilot']);
