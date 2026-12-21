#!/usr/bin/env node
// tools/parity/schreib-vergleich.mjs <lauf-ordner> [--ignoriere-start N]
// Vergleicht die Schreibzugriffe, die die beiden Simulatoren abgelehnt und protokolliert haben: Node (sim.log) gegen Rust
// (B-container.log). Je Zeile `SCHREIBVERSUCH fc=<fc> unit=<u> pdu=<hex>` = FC, Einheit, Register und Wert; die Reihenfolge zählt.
// Ausgabe OK oder ROT (Exit 0/1) und schreibt schreibvergleich.md in den Lauf-Ordner.
import fs from 'node:fs';
import path from 'node:path';
const dir = process.argv[2];
const lines = (f) => fs.readFileSync(path.join(dir, f), 'utf8').split('\n').filter((l) => l.startsWith('SCHREIBVERSUCH'));
const a = lines('sim.log'), b = lines('B-container.log');
const dec = (l) => {
  const m = /fc=(\d+) unit=(\d+) pdu=([0-9a-f]*)/.exec(l); if (!m) return l;
  const pdu = m[3]; const reg = parseInt(pdu.slice(2, 6), 16);
  return `fc=${m[1]} unit=${m[2]} reg=${reg} ${pdu.slice(6)}`;
};
const n = Math.max(a.length, b.length); const diffs = [];
for (let i = 0; i < n; i++) if (a[i] !== b[i]) diffs.push(`#${i + 1}: Node ${a[i] ? dec(a[i]) : '–'} | Rust ${b[i] ? dec(b[i]) : '–'}`);
const ok = diffs.length === 0 && a.length > 0;
const md = `# Schreibvergleich\n\nNode: ${a.length} Zugriffe, Rust: ${b.length}\n\n**${ok ? 'OK' : 'ROT'}**\n\n${diffs.slice(0, 50).join('\n')}\n`;
fs.writeFileSync(path.join(dir, 'schreibvergleich.md'), md);
console.log(`Schreibvergleich: Node ${a.length}, Rust ${b.length} → ${ok ? 'OK' : 'ROT'}${a.length === 0 ? ' (Node schrieb nichts: Bank prüft nichts)' : ''}`);
for (const d of diffs.slice(0, 10)) console.log('  ' + d);
process.exit(ok ? 0 : 1);
