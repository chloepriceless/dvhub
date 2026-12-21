// Anfrage-Taktung E7 auf Transportebene: echter `createModbusTransport` (transport-modbus.js der gepinnten Referenz)
// mit Fake-Socket und virtueller Uhr (sim.mjs). Je Szenario eine Taktung, eine Folge von Aufrufen zu festen Zeiten
// (Lesen mit/ohne `atomic`, Schreiben, Not-Halt-Sperre, dropConnections) und ein Gerät mit fester Latenz. Aufgezeichnet:
// Verbindungsaufbauten, jeder Rahmen auf dem Draht (Zeit, TID, Unit, FC, Adresse, Menge, Antwort) und das Ergebnis
// jedes Aufrufs mit Zeit. Dazu die Normalisierung `normalizeModbusPacing` und der Config-Auflöser
// `modbusPacingFromConfig` als Tabellen.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/point-read/pacing.mjs > testdata/vectors/point-read/pacing.json
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { install, reset, advanceTo, advanceUntil, rel, device } from './sim.mjs';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'transport-modbus.js'))) throw new Error('DVHUB_NODE_REF (Ordner dvhub/ der gepinnten Ref) fehlt');
if (process.env.DVHUB_READ_ONLY) throw new Error('DVHUB_READ_ONLY darf nicht gesetzt sein (Schreib-Szenarien)');
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
install();
const { createModbusTransport, normalizeModbusPacing, modbusPacingFromConfig, fenceModbusWrites, normalizeModbusFraming, modbusFramingFromConfig } = await import(path.join(REF, 'transport-modbus.js'));

const word = (n, a) => {
  let h = (n * 2654435761 + a * 40503) >>> 0;
  h ^= h >>> 13; h = Math.imul(h, 0x5bd1e995) >>> 0; h = (h ^ (h >>> 15)) >>> 0;
  return h & 0xffff;
};

// Gerät: Latenz 7 ms, Verbindungsaufbau 3 ms; `none`/`exception`/`close` je Rahmen-Nummer, `refuse` je Aufbau-Nummer.
function script({ none = [], exception = {}, close = [], refuse = [], latency = 7, connectLatency = 3 } = {}) {
  return {
    connect: (k, host, port) => (refuse.includes(k) ? { latency: 5, error: `connect ECONNREFUSED ${host}:${port}` } : { latency: connectLatency }),
    respond: (req, n) => {
      if (none.includes(n)) return { none: true };
      if (close.includes(n)) return { close: true, latency };
      if (exception[n] != null) return { exception: exception[n], latency };
      if (req.fc > 4) return { latency };
      const count = req.fc <= 2 ? Math.ceil(req.quantity / 8) : req.quantity;
      if (req.fc <= 2) {
        // Bits: Byte-Anzahl ⌈q/8⌉ – als Wörter verpackt nur für FC 3/4; FC 1/2 bekommen ein eigenes Rohformat.
        const bytes = Array.from({ length: count }, (_, i) => word(n, req.address + i) & 0xff);
        const b = Buffer.alloc(9 + bytes.length);
        b.writeUInt16BE(req.tid, 0); b.writeUInt16BE(0, 2); b.writeUInt16BE(3 + bytes.length, 4);
        b.writeUInt8(req.unitId, 6); b.writeUInt8(req.fc, 7); b.writeUInt8(bytes.length, 8);
        bytes.forEach((x, i) => b.writeUInt8(x, 9 + i));
        return { raw: [...b], latency };
      }
      return { words: Array.from({ length: count }, (_, i) => word(n, req.address + i)), latency };
    },
  };
}

// E12: RTU über TCP – Anfrage zerlegen (Unit, FC, Adresse, Menge/Wert, CRC) und Antworten als Bytes bauen
// (`bad[n]`: 'crc' falsche Prüfsumme, 'unit' fremde Unit-ID, 'extra' ein Byte zu viel).
const crc16 = (bytes) => {
  let crc = 0xffff;
  for (const b of bytes) { crc ^= b; for (let k = 0; k < 8; k += 1) crc = (crc & 1) ? ((crc >>> 1) ^ 0xa001) : (crc >>> 1); }
  return crc;
};
const rtuFrame = (bytes) => { const c = crc16(bytes); return [...bytes, c & 0xff, c >> 8]; };
function rtuScript({ none = [], exception = {}, close = [], bad = {}, latency = 7, extra = {}, closeAfter = {}, connectClose = {} } = {}) {
  return {
    parse: (b) => {
      const r = { tid: 0, unitId: b[0], fc: b[1], address: b.readUInt16BE(2) };
      if (r.fc <= 4 || r.fc === 15 || r.fc === 16) r.quantity = b.readUInt16BE(4); else r.value = b.readUInt16BE(4);
      r.crcOk = b.readUInt16LE(b.length - 2) === crc16(b.subarray(0, b.length - 2));
      return r;
    },
    connect: (k) => ({ latency: 3, closeAfter: connectClose[k] }),
    respond: (req, n) => {
      if (none.includes(n)) return { none: true };
      if (close.includes(n)) return { close: true, latency };
      let bytes;
      if (exception[n] != null) bytes = rtuFrame([req.unitId, req.fc | 0x80, exception[n]]);
      else if (req.fc > 4) { const v = req.value ?? req.quantity; bytes = rtuFrame([req.unitId, req.fc, req.address >> 8, req.address & 0xff, v >> 8, v & 0xff]); }
      else {
        const words = Array.from({ length: req.quantity }, (_, i) => word(n, req.address + i));
        bytes = rtuFrame([req.unitId, req.fc, words.length * 2, ...words.flatMap((w) => [w >> 8, w & 0xff])]);
      }
      if (bad[n] === 'crc') bytes[bytes.length - 1] ^= 0xff;
      if (bad[n] === 'unit') bytes = rtuFrame([(bytes[0] + 1) & 0xff, ...bytes.slice(1, -2)]);
      if (bad[n] === 'extra') bytes.push(0);
      // Fremde Bytes ohne offene Anfrage (späte Antwort an einen anderen Master über ein transparentes Gateway).
      const x = extra[n] ? { delay: extra[n], raw: rtuFrame([req.unitId, req.fc, 2, 0x12, 0x34]) } : undefined;
      return { raw: bytes, latency, extra: x, closeAfter: closeAfter[n] };
    },
  };
}

const R = (at, address, quantity, o = {}) => ({ at, op: 'read', args: { host: 'gx', port: 502, unitId: 1, fc: 3, address, quantity, timeoutMs: 1000, ...o.args }, atomic: o.atomic === true });
const W = (at, address, value, o = {}) => ({ at, op: 'write', args: { host: 'gx', port: 502, unitId: 1, address, value, timeoutMs: 1000, ...o.args } });

const SCENARIOS = [
  {
    id: 'ohne-taktung', pacing: null, device: {},
    ops: [R(0, 100, 2), R(0, 200, 1), R(0, 300, 2, { args: { fc: 4 } })],
  },
  {
    id: 'abstand-400', pacing: { minRequestGapMs: 400 }, device: {},
    ops: [R(0, 100, 2), R(0, 200, 1), R(0, 300, 2, { args: { fc: 4 } }), R(5000, 400, 1), R(5100, 500, 1), R(40000, 600, 2)],
  },
  {
    id: 'verbindungspause-1000', pacing: { connectDelayMs: 1000 }, device: { none: [2] },
    ops: [R(0, 100, 1), R(0, 101, 1), R(3000, 102, 1, { args: { timeoutMs: 500 } }), R(3000, 103, 1), R(40000, 104, 1)],
  },
  {
    id: 'abstand-ueber-neuaufbau', pacing: { minRequestGapMs: 10000 }, device: { none: [0] },
    ops: [R(0, 100, 1, { args: { timeoutMs: 2000 } }), R(0, 101, 1), { at: 12500, op: 'drop' }, R(13000, 102, 1)],
  },
  {
    // drop_connections, während eine Anfrage auf dem Draht ist: ihr Ende zählt ab dem Abbau (Node destroy()).
    id: 'abbau-waehrend-anfrage', pacing: { minRequestGapMs: 1000 }, device: { latency: 7 },
    ops: [R(0, 100, 1), { at: 5, op: 'drop' }, R(6, 101, 1), R(6, 102, 1)],
  },
  {
    id: 'zerlegen', pacing: { maxRegistersPerRequest: 10, minRequestGapMs: 100 }, device: { exception: { 8: 2 } },
    ops: [
      R(0, 1000, 25),
      R(0, 1000, 25, { args: { fc: 1 } }),
      R(0, 2000, 25, { atomic: true, args: { fc: 4 } }),
      R(0, 3000, 10, { atomic: true }),
      R(0, 65530, 11, { args: { fc: 4 } }),
      R(0, 4000, 10),
      R(2000, 5000, 30),
      R(2000, 6000, 11, { atomic: true }),
    ],
  },
  {
    id: 'andere-verbindung-ungetaktet', pacing: { minRequestGapMs: 1000, maxRegistersPerRequest: 4 }, device: {},
    ops: [
      R(0, 100, 8, { args: { port: 1502 } }), R(0, 101, 1, { args: { port: 1502 } }),
      R(0, 200, 8, { args: { host: 'wallbox' } }), R(0, 201, 1, { args: { host: 'wallbox' } }),
      R(0, 300, 8), R(0, 301, 1),
    ],
  },
  {
    id: 'schreiben-getaktet', pacing: { minRequestGapMs: 400 }, device: {},
    ops: [R(0, 100, 1), W(0, 2700, 5), W(1000, 2701, 6), R(1000, 101, 1), R(2000, 102, 1), W(2000, 2702, 7), { at: 2100, op: 'fence' }, W(2200, 2703, 8)],
  },
  {
    id: 'sma-takt', pacing: { minRequestGapMs: 10000, maxRegistersPerRequest: 10, minPollIntervalMs: 10000 }, device: { none: [3] },
    ops: [
      R(0, 30865, 4, { atomic: true, args: { unitId: 3, timeoutMs: 5000 } }),
      R(0, 30845, 2, { atomic: true, args: { unitId: 3, timeoutMs: 5000 } }),
      R(0, 31393, 4, { atomic: true, args: { unitId: 3, timeoutMs: 5000 } }),
      R(0, 30773, 2, { atomic: true, args: { unitId: 3, timeoutMs: 5000 } }),
      R(0, 30961, 2, { atomic: true, args: { unitId: 3, timeoutMs: 5000 } }),
      R(0, 30775, 12, { args: { unitId: 3, timeoutMs: 5000 } }),
      R(0, 30775, 12, { atomic: true, args: { unitId: 3, timeoutMs: 5000 } }),
    ],
  },
  {
    id: 'verbindung-verweigert', pacing: { connectDelayMs: 500, minRequestGapMs: 200 }, device: { refuse: [0] },
    ops: [R(0, 100, 1), R(0, 101, 1), R(1000, 102, 1), R(1000, 103, 1)],
  },
  {
    id: 'verbindung-zu-mitten-im-takt', pacing: { minRequestGapMs: 300 }, device: { close: [1] },
    ops: [R(0, 100, 1), R(0, 101, 1), R(0, 102, 1), R(2000, 103, 1)],
  },
];

// E12: RTU über TCP an gx:502.
SCENARIOS.push(
  { id: 'rtu-lesen', rtu: true, pacing: null, device: {}, ops: [R(0, 100, 2), R(0, 200, 1, { args: { fc: 4 } }), W(0, 2700, 5), R(500, 300, 3)] },
  { id: 'rtu-taktung', rtu: true, pacing: { minRequestGapMs: 400, maxRegistersPerRequest: 2 }, device: {}, ops: [R(0, 100, 5), R(0, 110, 1)] },
  { id: 'rtu-crc-falsch', rtu: true, pacing: null, device: { bad: { 1: 'crc' } }, ops: [R(0, 100, 1), R(0, 101, 1), R(0, 102, 1)] },
  { id: 'rtu-fremde-unit', rtu: true, pacing: null, device: { bad: { 0: 'unit' } }, ops: [R(0, 100, 1, { args: { timeoutMs: 2500 } }), R(0, 101, 1)] },
  { id: 'rtu-byte-zu-viel', rtu: true, pacing: null, device: { bad: { 0: 'extra' } }, ops: [R(0, 100, 2), R(100, 101, 1)] },
  { id: 'rtu-ausnahme', rtu: true, pacing: null, device: { exception: { 0: 2 } }, ops: [R(0, 100, 1), R(0, 101, 1)] },
  { id: 'rtu-zeitueberschreitung', rtu: true, pacing: null, device: { none: [0] }, ops: [R(0, 100, 1, { args: { timeoutMs: 1500 } }), R(0, 101, 1)] },
  { id: 'rtu-unit-0', rtu: true, pacing: null, device: {}, ops: [R(0, 100, 1), R(0, 101, 1, { args: { unitId: 0 } }), R(0, 102, 1)] },
  { id: 'rtu-verbindung-zu', rtu: true, pacing: null, device: { close: [0] }, ops: [R(0, 100, 1, { args: { timeoutMs: 3000 } }), R(0, 101, 1), R(5000, 102, 1)] },
  // Codex a160fbf: fremde Bytes im Leerlauf bzw. in der Wartezeit (verwerfen, Ruhezeit ab Eintreffen), Gerät schließt im
  // Leerlauf (neu verbinden, keine Ruhezeit), Not-Halt während der Ruhezeit (Write geht nicht raus).
  { id: 'rtu-fremde-bytes-leerlauf', rtu: true, pacing: null, device: { extra: { 0: 30 } }, ops: [R(0, 100, 1), R(100, 101, 1)] },
  { id: 'rtu-fremde-bytes-wartezeit', rtu: true, pacing: { minRequestGapMs: 400 }, device: { extra: { 0: 30 } }, ops: [R(0, 100, 1), R(0, 101, 1)] },
  { id: 'rtu-geraet-schliesst-leerlauf', rtu: true, pacing: null, device: { closeAfter: { 0: 30 } }, ops: [R(0, 100, 1), R(100, 101, 1)] },
  // Codex a916ca5: Gerät schließt in der Wartezeit (Pause nach dem Aufbau) – Anfrage und Schlange scheitern wie Node _fail.
  { id: 'rtu-schliesst-in-wartezeit', rtu: true, pacing: { connectDelayMs: 1000 }, device: { connectClose: { 0: 300 } }, ops: [R(0, 100, 1), R(0, 101, 1), R(2000, 102, 1)] },
  { id: 'rtu-fremde-bytes-not-halt', rtu: true, pacing: null, device: { extra: { 0: 30 } }, ops: [R(0, 100, 1), W(0, 2700, 1), { at: 500, op: 'fence' }, R(1500, 102, 1)] },
);

const out = [];
for (const sc of SCENARIOS) {
  reset();
  device.script = sc.rtu ? rtuScript(sc.device) : script(sc.device);
  const transport = createModbusTransport({
    pacingFor: (host, port) => (host === 'gx' && Number(port) === 502 ? sc.pacing : null),
    framingFor: (host, port) => (sc.rtu && host === 'gx' && Number(port) === 502 ? ' RTU-over-TCP ' : null),
  });
  const results = sc.ops.map(() => null);
  let open = 0;
  for (const [i, op] of sc.ops.entries()) {
    await advanceTo(op.at);
    if (op.op === 'fence') { fenceModbusWrites(); results[i] = { at: rel() }; continue; }
    if (op.op === 'drop') { results[i] = { at: rel(), dropped: transport.dropConnections() }; continue; }
    open += 1;
    const p = op.op === 'read'
      ? transport.mbRequest({ ...op.args }, op.atomic ? { atomic: true } : undefined)
      : transport.mbWriteSingle({ ...op.args });
    p.then(
      (v) => { open -= 1; results[i] = { at: rel(), ok: op.op === 'read' ? v : true }; },
      (e) => { open -= 1; results[i] = { at: rel(), error: String(e?.message ?? e), code: e?.code ?? null }; },
    );
  }
  await advanceUntil(() => open === 0);
  // Was nach dem letzten Ergebnis noch in der Schlange steht (Teil-Anfragen nach einem Fehler), geht trotzdem raus.
  await advanceTo(rel() + 70_000);
  await transport.destroy();
  out.push({ id: sc.id, rtu: sc.rtu === true, pacing: sc.pacing, ops: sc.ops, results, connects: device.connects, wire: device.log });
}
reset();

// normalizeModbusPacing: Rohwerte → { minRequestGapMs, connectDelayMs, maxRegistersPerRequest } oder null.
const RAW = [
  null, 5, 'x', [], {}, { minRequestGapMs: 400 }, { minRequestGapMs: '400' }, { minRequestGapMs: 399.5 }, { minRequestGapMs: 0.4 },
  { minRequestGapMs: -1 }, { minRequestGapMs: 700000 }, { minRequestGapMs: true }, { minRequestGapMs: 'zehn' }, { minRequestGapMs: null },
  { connectDelayMs: 1000 }, { connectDelayMs: 70000 }, { connectDelayMs: '1e3' }, { connectDelayMs: Infinity },
  { maxRegistersPerRequest: 10 }, { maxRegistersPerRequest: 124 }, { maxRegistersPerRequest: 125 }, { maxRegistersPerRequest: 0 },
  { maxRegistersPerRequest: 2.5 }, { maxRegistersPerRequest: '10' }, { maxRegistersPerRequest: 1 }, { maxRegistersPerRequest: -3 },
  { minPollIntervalMs: 10000 }, { minRequestGapMs: 10000, maxRegistersPerRequest: 10, minPollIntervalMs: 10000 },
  { minRequestGapMs: 400, _comment: 'x' }, { minRequestGapMs: [400] }, { minRequestGapMs: '' }, { minRequestGapMs: ' 12 ' },
];
const normalize = RAW.map((raw) => ({ raw: raw === Infinity ? 'Infinity' : raw, out: normalizeModbusPacing(raw) }));
for (const n of normalize) {
  if (n.raw && typeof n.raw === 'object' && n.raw.connectDelayMs === Infinity) n.raw = { connectDelayMs: 'Infinity' };
}

// modbusPacingFromConfig: gilt nur für victron.host:victron.port, nie bei MQTT.
const P = { minRequestGapMs: 400 };
const CFGS = [
  { victron: { host: 'gx', port: 502, requestPacing: P } },
  { victron: { host: 'gx', port: '502', requestPacing: P } },
  { victron: { host: 'gx', requestPacing: P } },
  { victron: { host: 'gx', port: 502, transport: 'mqtt', requestPacing: P } },
  { victron: { host: 'gx', port: 502, transport: 'modbus', requestPacing: P } },
  { victron: { host: 'gx', port: 502 } },
  { victron: { port: 502, requestPacing: P } },
  { victron: { host: 'gx', port: 502, requestPacing: null } },
  { victron: { host: 'gx', port: 502, requestPacing: 0 } },
  {},
];
const ASK = [['gx', 502], ['gx', 1502], ['GX', 502], ['', 502], ['wallbox', 502]];
const resolve = [];
for (const cfg of CFGS) {
  const f = modbusPacingFromConfig(() => cfg);
  for (const [host, port] of ASK) resolve.push({ cfg, host, port, out: f(host, port) ?? null });
}

// E12: modbusFramingFromConfig + normalizeModbusFraming → 'rtu-over-tcp' oder 'tcp' (null = keine Angabe).
const FCFGS = [
  { victron: { host: 'gx', port: 502, framing: 'rtu-over-tcp' } },
  { victron: { host: 'gx', port: 502, framing: ' RTU-over-TCP ' } },
  { victron: { host: 'gx', port: '502', framing: 'rtu-over-tcp' } },
  { victron: { host: 'gx', port: 502, framing: 'rtu' } },
  { victron: { host: 'gx', port: 502, framing: 5 } },
  { victron: { host: 'gx', port: 502, framing: null } },
  { victron: { host: 'gx', port: 502, transport: 'mqtt', framing: 'rtu-over-tcp' } },
  { victron: { host: 'gx', framing: 'rtu-over-tcp' } },
  { victron: { port: 502, framing: 'rtu-over-tcp' } },
  {},
];
const framing = [];
for (const cfg of FCFGS) {
  const f = modbusFramingFromConfig(() => cfg);
  for (const [host, port] of ASK) {
    const raw = f(host, port);
    framing.push({ cfg, host, port, raw: raw ?? null, out: raw == null ? null : normalizeModbusFraming(raw) });
  }
}

process.stdout.write(JSON.stringify({ source: 'transport-modbus.js createModbusTransport + Fake-Socket, virtuelle Uhr (sim.mjs)', refCommit, scenarios: out, normalize, resolve, framing }) + '\n');
