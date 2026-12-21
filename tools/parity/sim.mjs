#!/usr/bin/env node
// tools/parity/sim.mjs — Modbus-TCP-Attrappe mit dem Registerbild von crates/dvhub-sim (Victron GX).
//
// Gleiche Formeln wie dvhub-sim `reg(addr, t)`, aber mit EINGEFRORENER Zeit (Standard t = 1234,5 s): beide
// Instanzen der Vergleichsbank lesen damit dieselben Wörter, egal wann sie pollen. `--live` lässt die Zeit laufen
// wie dvhub-sim. FC 3/4 lesen; jeder andere Funktionscode wird mit Ausnahme 1 abgelehnt und gezählt (Schreibversuche
// stehen im Protokoll). Lauscht nur auf 127.0.0.1.
//
//   node tools/parity/sim.mjs --port 19402 [--t-s 1234.5 | --live] [--stats FILE]
//
// Sobald dvhub-sim selbst eine eingefrorene Zeit kann (WUNSCH-P20-1), nimmt die Bank ihn statt dieser Attrappe.
import net from 'node:net';
import fs from 'node:fs';

export function reg(addr, t) {
  const s = Math.sin(t / 600);
  const c = Math.cos(t / 97);
  // Rust: (v.round() as i32 as i16) as u16 — round() rundet .5 von der Null weg, `as i16` schneidet ab.
  const rnd = (v) => (v < 0 ? -Math.round(-v) : Math.round(v));
  const i16w = (v) => ((rnd(v) | 0) << 16 >> 16) & 0xffff;
  const u16 = (v) => Math.min(0xffff, Math.max(0, rnd(v)));
  if (addr >= 820 && addr <= 822) return i16w(-1200 * s + 150 * (addr - 820));
  if (addr === 842) return i16w(2500 * c);
  if (addr === 843) return u16(50 + 30 * s);
  if (addr === 850) return u16(Math.max(0, 3000 + 2000 * s));
  if (addr >= 808 && addr <= 813) return u16(800 + 300 * c);
  if (addr >= 817 && addr <= 819) return u16(600 + 200 * s);
  switch (addr) {
    case 2716: return 0xffff;
    case 2717: return 65536 - 40;
    case 2901: return 100;
    case 2903: return 150;
    case 2704: return 0xffff;
    case 2714: return 40;
    case 2707: return 1;
    case 2708: return 0;
    case 2616: case 2618: case 2620: return u16(2300 + 20 * s);
    case 2644: return 5000;
    case 35011: return 0x4757;
    case 35012: return 0x3130;
    case 35013: return 0x4b2d;
    case 35014: return 0x4554;
    default: return 0;
  }
}

/** Eine Modbus-TCP-Anfrage (ADU) beantworten. Rückgabe: Antwort-Puffer. */
export function answer(adu, t, stats) {
  const tid = adu.subarray(0, 2);
  const unit = adu[6];
  const fc = adu[7];
  if (fc === 3 || fc === 4) {
    const addr = adu.readUInt16BE(8);
    const qty = Math.min(125, adu.readUInt16BE(10));
    const out = Buffer.alloc(9 + 2 * qty);
    tid.copy(out, 0);
    out.writeUInt16BE(0, 2);
    out.writeUInt16BE(3 + 2 * qty, 4);
    out[6] = unit; out[7] = fc; out[8] = 2 * qty;
    for (let i = 0; i < qty; i++) out.writeUInt16BE(reg((addr + i) & 0xffff, t), 9 + 2 * i);
    stats.reads++;
    return out;
  }
  const out = Buffer.alloc(9);
  tid.copy(out, 0);
  out.writeUInt16BE(0, 2);
  out.writeUInt16BE(3, 4);
  out[6] = unit; out[7] = fc | 0x80; out[8] = 1;
  if ([5, 6, 15, 16, 22, 23].includes(fc)) {
    stats.writesRejected++;
    process.stderr.write(`SCHREIBVERSUCH fc=${fc} unit=${unit} pdu=${adu.subarray(7).toString('hex')}\n`);
  }
  return out;
}

function main() {
  const args = process.argv.slice(2);
  const opt = (k, d) => { const i = args.indexOf(k); return i >= 0 ? args[i + 1] : d; };
  const port = Number(opt('--port', '19402'));
  const live = args.includes('--live');
  const frozen = Number(opt('--t-s', '1234.5'));
  const statsFile = opt('--stats', '');
  const start = process.hrtime.bigint();
  const stats = { reads: 0, writesRejected: 0, conns: 0 };
  const now = () => (live ? Number(process.hrtime.bigint() - start) / 1e9 : frozen);
  const srv = net.createServer((sock) => {
    stats.conns++;
    sock.setNoDelay(true);
    let buf = Buffer.alloc(0);
    sock.on('data', (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      while (buf.length >= 7) {
        const len = buf.readUInt16BE(4);
        if (len < 2 || len > 254) { sock.destroy(); return; }
        if (buf.length < 6 + len) break;
        const adu = buf.subarray(0, 6 + len);
        buf = buf.subarray(6 + len);
        sock.write(answer(adu, now(), stats));
      }
    });
    sock.on('error', () => {});
  });
  srv.listen(port, '127.0.0.1', () => {
    process.stderr.write(`parity-sim lauscht auf 127.0.0.1:${port}, Zeit ${live ? 'läuft' : `eingefroren bei ${frozen} s`}\n`);
  });
  if (statsFile) setInterval(() => fs.writeFileSync(statsFile, JSON.stringify(stats)), 1000).unref();
  const stop = () => { if (statsFile) fs.writeFileSync(statsFile, JSON.stringify(stats)); process.exit(0); };
  process.on('SIGTERM', stop);
  process.on('SIGINT', stop);
}

if (import.meta.url === `file://${process.argv[1]}`) main();
