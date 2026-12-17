// node tools/dv-server-scenarios.mjs <node-dvhub-dir> <out.jsonl>
//
// Szenarien für den DV-Modbus-Server (modbus-server.js @84694cce) über echtes TCP auf 127.0.0.1: Rahmen (auch
// zerstückelt oder mehrere in einem Stück), Profile Plexlog/LUOX, Not-Halt, Positivliste, Prüfung gegen das Profil.
// Nach jedem Schritt schickt der Rekorder einen Abschluss-Rahmen (FC4, Adresse 0, 1 Register, tid 0xBEEF) und liest bis
// zu dessen Antwort; alles davor ist die Antwort des Schritts. Aufgezeichnet: Antwort-Bytes, Protokoll, Aufrufe an den
// Kern (setForcedOff, clearForcedOff, expireLeaseIfNeeded, luoxWatchdogRefresh, setDvLimitPct), dvRegs, keepalive,
// Systemwarnungen, dvUnknown, dvLuox. Zeit fest (Date.now), Seed 777.
import path from 'node:path';
import fs from 'node:fs';
import net from 'node:net';
import { pathToFileURL } from 'node:url';

const [dir, outPath] = process.argv.slice(2);
const { createModbusServer } = await import(pathToFileURL(path.join(dir, 'modbus-server.js')).href);

let seed = 777;
const rnd = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
const pick = (a) => a[Math.floor(rnd() * a.length)];
const int = (a, b) => a + Math.floor(rnd() * (b - a + 1));

let T = 1_796_000_000_000;
Date.now = () => T;

const PORT = 15800 + (process.pid % 100);
const SENTINEL_TID = 0xbeef;

function mbap(tid, pid, unit, pdu, lenOverride) {
  const b = Buffer.alloc(7 + pdu.length);
  b.writeUInt16BE(tid, 0);
  b.writeUInt16BE(pid, 2);
  b.writeUInt16BE(lenOverride ?? pdu.length + 1, 4);
  b.writeUInt8(unit, 6);
  pdu.copy(b, 7);
  return b;
}
const u16 = (v) => { const b = Buffer.alloc(2); b.writeUInt16BE(v & 0xffff); return b; };
const read = (fc, addr, qty) => Buffer.concat([Buffer.from([fc]), u16(addr), u16(qty)]);
const w6 = (addr, v) => Buffer.concat([Buffer.from([6]), u16(addr), u16(v)]);
const w16 = (addr, vals, bc) => Buffer.concat([Buffer.from([16]), u16(addr), u16(vals.length), Buffer.from([bc ?? vals.length * 2]), ...vals.map(u16)]);
const SENTINEL = mbap(SENTINEL_TID, 0, 1, read(4, 0, 1));

function randomFrame() {
  const tid = int(0, 0xffff);
  const unit = pick([1, 1, 0, 100, 255]);
  const r = rnd();
  const word = () => pick([0, 1, 0xff, 0xffff, 50, 100, 101, int(0, 0xffff)]);
  if (r < 0.18) return mbap(tid, 0, unit, read(pick([3, 4]), pick([0, 0, 1, 2, 3, 5, 6, int(0, 20)]), pick([0, 1, 2, 3, 5, 7, 125, 126, int(1, 10)])));
  if (r < 0.36) return mbap(tid, 0, unit, w6(pick([0, 2, 3, 3, 4, 5, int(0, 20)]), word()));
  if (r < 0.62) {
    const addr = pick([0, 0, 0, 2, 3, 3, int(0, 10)]);
    let vals;
    if (addr === 0 && rnd() < 0.7) { const v = pick([0, 0xff, 0xffff, 1, 0x1234]); vals = [v, pick([v, v, 0])]; }
    else vals = Array.from({ length: pick([1, 2, 3]) }, word);
    const bad = rnd() < 0.06;
    return mbap(tid, 0, unit, w16(addr, vals, bad ? vals.length * 2 + 1 : undefined));
  }
  if (r < 0.68) return mbap(tid, 0, unit, Buffer.from([pick([1, 2, 5, 15, 22, 23, 43]), 0, 1, 0, 1]));
  if (r < 0.72) return mbap(tid, pick([1, 7]), unit, read(3, 0, 1)); // falsche Protokollkennung → keine Antwort
  if (r < 0.76) return mbap(tid, 0, unit, Buffer.from([3, 0]), 3); // zu kurz
  if (r < 0.79) return mbap(tid, 0, unit, Buffer.from([16, 0, 0, 0, 1]), 6); // FC16 ohne Bytezahl
  if (r < 0.81) return mbap(tid, 0, unit, Buffer.from([]), 1); // nur Gerät
  return mbap(tid, 0, unit, read(3, int(0, 6), int(1, 4)));
}

function connect() {
  return new Promise((resolve, reject) => {
    const s = net.connect({ host: '127.0.0.1', port: PORT }, () => resolve(s));
    s.on('error', reject);
  });
}

async function exchange(sock, chunks) {
  return new Promise((resolve) => {
    let buf = Buffer.alloc(0);
    let done = false;
    const finish = (closed) => {
      if (done) return;
      done = true;
      sock.removeListener('data', onData);
      sock.removeListener('close', onClose);
      clearTimeout(timer);
      resolve({ resp: buf.toString('hex'), closed });
    };
    const onData = (c) => {
      buf = Buffer.concat([buf, c]);
      // Abschluss: letzte 11 Bytes = Antwort auf den Abschluss-Rahmen.
      if (buf.length >= 11 && buf.readUInt16BE(buf.length - 11) === SENTINEL_TID && buf.readUInt8(buf.length - 4) === 4) {
        buf = buf.subarray(0, buf.length - 11);
        finish(false);
      }
    };
    const onClose = () => finish(true);
    const timer = setTimeout(() => finish(false), 2000);
    sock.on('data', onData);
    sock.on('close', onClose);
    (async () => {
      for (const c of chunks) {
        sock.write(c);
        await new Promise((r) => setTimeout(r, 2));
      }
      sock.write(SENTINEL);
    })();
  });
}

async function run(sc) {
  T = 1_796_000_000_000;
  const calls = [];
  const logs = [];
  const state = {
    dvRegs: {}, keepalive: {}, systemWarnings: [],
    ctrl: { forcedOff: false, discretionaryWritesPaused: sc.paused },
    meter: { grid_total_w: sc.gridW }, victron: { pvTotalW: sc.pvW },
  };
  let cfg = {
    modbusListenPort: PORT, modbusListenHost: '127.0.0.1', gridPositiveMeans: sc.gridImport ? 'grid_import' : 'feed_in',
    dvInterface: { profile: sc.profile, luox: { referencePowerW: sc.refW } },
    ...(sc.allow ? { modbusAllowedClients: sc.allow } : {}),
    ...(sc.tz ? { timeZone: sc.tz } : {}),
  };
  const ctx = {
    state, getCfg: () => cfg,
    pushLog: (event, data, level) => logs.push([event, data ?? null, level ?? null]),
    setForcedOff: (reason) => { calls.push(['setForcedOff', reason]); state.ctrl.forcedOff = true; },
    clearForcedOff: (reason) => { calls.push(['clearForcedOff', reason]); state.ctrl.forcedOff = false; },
    expireLeaseIfNeeded: () => calls.push(['expireLeaseIfNeeded']),
    luoxWatchdogRefresh: () => calls.push(['luoxWatchdogRefresh']),
    setDvLimitPct: (pct, reason) => calls.push(['setDvLimitPct', pct, reason]),
    onModbusListen: (x) => calls.push(['onModbusListen', x.requestedPort === PORT, x.fallback]),
  };
  const srv = createModbusServer(ctx);
  srv.start();
  await new Promise((r) => setTimeout(r, 30));
  const out = [];
  let sock = null;
  try { sock = await connect(); } catch { sock = null; }
  await new Promise((r) => setTimeout(r, 30));
  for (const st of sc.steps) {
    if (st.do === 'advance') T += st.ms;
    if (st.do === 'pause') state.ctrl.discretionaryWritesPaused = st.on;
    if (st.do === 'profile') cfg = { ...cfg, dvInterface: { ...cfg.dvInterface, profile: st.profile } };
    const mark = { calls: calls.length, logs: logs.length };
    let r = { resp: '', closed: true };
    if (st.do === 'send' && sock && !sock.destroyed) {
      const all = Buffer.concat(st.frames.map((h) => Buffer.from(h, 'hex')));
      const chunks = [];
      if (st.split) { let i = 0; for (const n of st.split) { chunks.push(all.subarray(i, i + n)); i += n; } if (i < all.length) chunks.push(all.subarray(i)); } else chunks.push(all);
      r = await exchange(sock, chunks.filter((c) => c.length));
    }
    out.push({
      resp: r.resp, closed: r.closed,
      calls: calls.slice(mark.calls), logs: logs.slice(mark.logs),
      dvRegs: { ...state.dvRegs }, keepalive: JSON.parse(JSON.stringify(state.keepalive)),
      warnings: JSON.parse(JSON.stringify(state.systemWarnings)), dvUnknown: JSON.parse(JSON.stringify(state.dvUnknown ?? null)),
      dvLuox: JSON.parse(JSON.stringify(state.dvLuox ?? null)), forcedOff: state.ctrl.forcedOff,
      listen: state.modbusListen ? { ok: state.modbusListen.ok, fallback: state.modbusListen.fallback } : null,
    });
  }
  if (sock) sock.destroy();
  srv.close();
  await new Promise((r) => setTimeout(r, 20));
  return out;
}

const scenarios = [];
for (let i = 0; i < 140; i++) {
  const sc = {
    profile: pick(['plexlog', 'plexlog', 'luox', 'luox', 'x']), paused: rnd() < 0.15,
    gridW: pick([-2500, 1800, 0, 2147483648, 'x']), pvW: pick([0, 3456.5, 70000, null]), gridImport: rnd() < 0.3,
    refW: pick([undefined, 27000, 4294967296]),
    allow: pick([null, null, null, null, ['127.0.0.1'], ['10.0.0.1']]), tz: pick([null, null, 'Europe/Berlin', 'UTC', 'Europe/London']),
    steps: [],
  };
  const n = int(6, 22);
  for (let k = 0; k < n; k++) {
    const r = rnd();
    if (r < 0.08) sc.steps.push({ do: 'advance', ms: pick([1000, 60_000, 3_600_000, 86_400_001]) });
    else if (r < 0.12) sc.steps.push({ do: 'pause', on: rnd() < 0.5 });
    else if (r < 0.14) sc.steps.push({ do: 'profile', profile: pick(['plexlog', 'luox']) });
    else {
      const frames = Array.from({ length: pick([1, 1, 1, 2, 3]) }, () => randomFrame().toString('hex'));
      const total = frames.reduce((a, h) => a + h.length / 2, 0);
      const split = rnd() < 0.25 ? Array.from({ length: int(1, 3) }, () => int(1, Math.max(1, total - 1))) : null;
      sc.steps.push({ do: 'send', frames, ...(split ? { split } : {}) });
    }
  }
  scenarios.push(sc);
}

const lines = [];
for (const sc of scenarios) lines.push(JSON.stringify({ sc, out: await run(sc) }));
fs.writeFileSync(outPath, lines.join('\n') + '\n');
console.log(lines.length);
