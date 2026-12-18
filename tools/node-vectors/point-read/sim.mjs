// Virtuelle Zeit und Fake-Socket für den echten Node-Transport (transport-modbus.js) – Grundlage der Vektoren für
// die Anfrage-Taktung (E7) und RTU über TCP (E12).
//
// * Uhr: setTimeout/setInterval/clearTimeout/clearInterval, Date.now und performance.now laufen auf einer virtuellen Zeitachse
//   (Start T0). Ein Zeitgeber feuert wie in Node bei start + trunc(after) (after < 1 → 1; Node `internal/timers`
//   `insert` schneidet ab, Codex 45f686e). Zwischen zwei Zeitgebern
//   laufen alle Mikroaufgaben und setImmediate-Runden (echte Zeit wird nie gewartet).
// * Socket: `net.Socket` wird durch FakeSocket ersetzt. Ein Skript (`device.script`) bestimmt je Verbindungsaufbau
//   Latenz/Fehler und je Anfrage auf dem Draht die Antwort (Wörter, Ausnahme, keine Antwort, Verbindung zu) samt
//   Latenz. Aufgezeichnet werden alle Verbindungsaufbauten und alle Rahmen auf dem Draht mit virtueller Zeit – Rust
//   spielt genau diese Antworten in derselben Reihenfolge ab und muss dieselben Rahmen zur selben Zeit senden.
import net from 'node:net';
import { EventEmitter } from 'node:events';

export const T0 = 1_763_600_000_000;
const realSetImmediate = globalThis.setImmediate;

export const clock = { now: T0 };
const timers = new Map();
let timerSeq = 0;

class VTimer {
  constructor(id) { this.id = id; }
  unref() { return this; }
  ref() { return this; }
  hasRef() { return true; }
  refresh() { return this; }
  [Symbol.toPrimitive]() { return this.id; }
}

function addTimer(fn, ms, args, repeat) {
  let after = Number(ms);
  if (!(after >= 1 && after <= 2147483647)) after = 1;
  const id = ++timerSeq;
  const handle = new VTimer(id);
  timers.set(id, { id, at: clock.now + Math.trunc(after), fn, args, repeat: repeat ? Math.trunc(after) : 0 });
  return handle;
}

function clearTimer(h) {
  if (h == null) return;
  timers.delete(typeof h === 'object' ? h.id : Number(h));
}

export function install() {
  globalThis.setTimeout = (fn, ms, ...args) => addTimer(fn, ms, args, false);
  globalThis.clearTimeout = clearTimer;
  globalThis.setInterval = (fn, ms, ...args) => addTimer(fn, ms, args, true);
  globalThis.clearInterval = clearTimer;
  Date.now = () => clock.now;
  // A24/A26 (84694cce): polling.js misst Takte monoton (performance.now) – läuft auf derselben virtuellen Achse.
  performance.now = () => clock.now - T0 + 50_000;
  net.Socket = FakeSocket;
}

export function reset() {
  timers.clear();
  clock.now = T0;
  device.log = [];
  device.connects = [];
  device.script = null;
  sockSeq = 0;
}

export async function settle(rounds = 4) {
  for (let i = 0; i < rounds; i += 1) await new Promise((r) => realSetImmediate(r));
}

function nextTimer() {
  let next = null;
  for (const t of timers.values()) if (!next || t.at < next.at || (t.at === next.at && t.id < next.id)) next = t;
  return next;
}

function fire(t) {
  if (t.at > clock.now) clock.now = t.at;
  if (t.repeat) t.at += t.repeat;
  else timers.delete(t.id);
  t.fn(...t.args);
}

// Alle Zeitgeber bis einschließlich `at` (relativ zu T0) ausführen, dann die Uhr auf `at` stellen.
export async function advanceTo(at) {
  const until = T0 + at;
  for (;;) {
    await settle();
    const t = nextTimer();
    if (!t || t.at > until) break;
    fire(t);
  }
  if (clock.now < until) clock.now = until;
  await settle();
}

// Zeitgeber abarbeiten, bis `pred()` gilt (höchstens `maxMs` virtuell).
export async function advanceUntil(pred, maxMs = 3_600_000) {
  const limit = clock.now + maxMs;
  for (;;) {
    await settle();
    if (pred()) return;
    const t = nextTimer();
    if (!t) throw new Error(`Simulation steht bei ${clock.now - T0} ms`);
    if (t.at > limit) throw new Error(`Simulation: Zeitlimit bei ${clock.now - T0} ms`);
    fire(t);
  }
}

export const rel = () => clock.now - T0;

// --- Fake-Gerät ------------------------------------------------------------------------------------------------

export const device = { log: [], connects: [], script: null };
let sockSeq = 0;

// MBAP-Anfrage zerlegen (Felder, die Rust vergleicht).
export function parseMbap(b) {
  const r = { tid: b.readUInt16BE(0), unitId: b.readUInt8(6), fc: b.readUInt8(7), address: b.readUInt16BE(8) };
  if (r.fc <= 4) r.quantity = b.readUInt16BE(10);
  else if (r.fc === 5 || r.fc === 6) r.value = b.readUInt16BE(10);
  else if (r.fc === 16) {
    r.quantity = b.readUInt16BE(10);
    r.values = Array.from({ length: r.quantity }, (_, i) => b.readUInt16BE(13 + i * 2));
  }
  return r;
}

export function mbapResponse(req, plan) {
  if (plan.exception != null) return Buffer.from([req.tid >> 8, req.tid & 0xff, 0, 0, 0, 3, req.unitId, req.fc | 0x80, plan.exception]);
  if (req.fc <= 4) {
    const words = plan.words;
    const b = Buffer.alloc(9 + words.length * 2);
    b.writeUInt16BE(req.tid, 0);
    b.writeUInt16BE(0, 2);
    b.writeUInt16BE(3 + words.length * 2, 4);
    b.writeUInt8(req.unitId, 6);
    b.writeUInt8(req.fc, 7);
    b.writeUInt8(words.length * 2, 8);
    words.forEach((w, i) => b.writeUInt16BE(w & 0xffff, 9 + i * 2));
    return b;
  }
  const b = Buffer.alloc(12);
  b.writeUInt16BE(req.tid, 0);
  b.writeUInt16BE(0, 2);
  b.writeUInt16BE(6, 4);
  b.writeUInt8(req.unitId, 6);
  b.writeUInt8(req.fc, 7);
  b.writeUInt16BE(req.address, 8);
  b.writeUInt16BE(req.fc === 16 ? req.quantity : req.value, 10);
  return b;
}

class FakeSocket extends EventEmitter {
  constructor() {
    super();
    this.sid = ++sockSeq;
    this.destroyed = false;
    this.writable = false;
  }

  setKeepAlive() { return this; }
  setNoDelay() { return this; }

  connect(port, host) {
    const k = device.connects.length;
    const plan = device.script?.connect?.(k, String(host), Number(port)) ?? { latency: 3 };
    device.connects.push({ at: rel(), sid: this.sid, host: String(host), port: Number(port), latency: plan.latency, error: plan.error ?? null,
      closeAfter: plan.closeAfter ?? null });
    setTimeout(() => {
      if (this.destroyed) return;
      if (plan.error) {
        this.destroyed = true;
        this.emit('error', new Error(plan.error));
        process.nextTick(() => this.emit('close', true));
        return;
      }
      this.writable = true;
      this.emit('connect');
      // Gerät schließt die Verbindung `closeAfter` ms nach dem Aufbau (z. B. Gateway mit Client-Grenze).
      if (plan.closeAfter != null) {
        setTimeout(() => {
          if (this.destroyed) return;
          this.destroyed = true;
          this.writable = false;
          this.emit('close', false);
        }, plan.closeAfter);
      }
    }, plan.latency);
    return this;
  }

  write(buf) {
    const b = Buffer.from(buf);
    const n = device.log.length;
    const req = device.script?.parse ? device.script.parse(b) : parseMbap(b);
    const plan = device.script.respond(req, n);
    const rec = { n, at: rel(), sid: this.sid, ...req, latency: plan.latency ?? null };
    if (plan.none) rec.response = { kind: 'none' };
    else if (plan.close) rec.response = { kind: 'close' };
    else if (plan.raw) rec.response = { kind: 'raw', bytes: [...plan.raw] };
    else if (plan.exception != null) rec.response = { kind: 'exception', code: plan.exception };
    else if (req.fc > 4) rec.response = { kind: 'ack' };
    else rec.response = { kind: 'words', words: plan.words };
    // Nach der Antwort (ohne offene Anfrage): fremde Bytes `extra` nach `delay` bzw. Gerät schließt nach `closeAfter`.
    if (plan.extra) rec.response.extra = { delay: plan.extra.delay, bytes: [...plan.extra.raw] };
    if (plan.closeAfter != null) rec.response.closeAfter = plan.closeAfter;
    device.log.push(rec);
    if (plan.none) return true;
    setTimeout(() => {
      if (this.destroyed) {
        rec.dropped = true;
        return;
      }
      if (plan.close) {
        this.destroyed = true;
        this.writable = false;
        this.emit('close', false);
        return;
      }
      const out = plan.raw ? Buffer.from(plan.raw) : (device.script.build ? device.script.build(req, plan) : mbapResponse(req, plan));
      this.emit('data', out);
      if (plan.extra) {
        setTimeout(() => { if (!this.destroyed) this.emit('data', Buffer.from(plan.extra.raw)); }, plan.extra.delay);
      }
      if (plan.closeAfter != null) {
        setTimeout(() => {
          if (this.destroyed) return;
          this.destroyed = true;
          this.writable = false;
          this.emit('close', false);
        }, plan.closeAfter);
      }
    }, plan.latency);
    return true;
  }

  destroy() {
    if (this.destroyed) return this;
    this.destroyed = true;
    this.writable = false;
    process.nextTick(() => this.emit('close', false));
    return this;
  }

  end() {
    return this.destroy();
  }
}
