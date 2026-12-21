#!/usr/bin/env node
// tools/parity/schatten/vergleich.mjs — Schatten-Vergleich (BAUPLAN §4.5 Stufe 1, VORBEREITET, nicht gestartet):
// Schreibabsichten des lesenden Rust-Schattens (dvhub.write/2, NDJSON aus dvhub_shadow) gegen die control_events, die
// Node auf derselben Anlage ohnehin schreibt (gleicher Stand 84694cce).
//
//   node tools/parity/schatten/vergleich.mjs --node control_events.ndjson --rust schatten-write.ndjson
//        [--fenster-ms 15000] [--wert-abs 1] [--out DIR]
//
// control_events.ndjson entsteht NUR LESEND (Schatten gegen die .60 erst mit Christins OK, BAUPLAN §4.5):
//   psql … -v ON_ERROR_STOP=1 -c "BEGIN READ ONLY; SET LOCAL statement_timeout = '30s';
//     COPY (SELECT row_to_json(c) FROM control_events c WHERE ts_utc >= :'von' AND ts_utc < :'bis' ORDER BY ts_utc)
//     TO STDOUT; COMMIT;" > control_events.ndjson
// (Beispiel und Selbsttest laufen gegen die lokale Bank-DB parity_a, siehe P20.md.)
//
// Zuordnung je Sollwert-Punkt (`target` ↔ `point`): eine Node-Zeile (control_write / control_write_error) und eine
// Rust-Absicht (outcome ok, error, blocked_readonly, shadow_suppressed — im Schatten schreibt Rust nie) gehören
// zusammen, wenn sie innerhalb des Zeitfensters liegen; Werte gleich (|Δ| ≤ wert-abs) → gleich, sonst abweichend.
// Übrig gebliebene Zeilen sind „nur Node“ bzw. „nur Rust“. Klasse sicherheit (Not-Halt, §51/Negativpreis, DV, §14a,
// Netzanschluss, SoC-Boden): jede Abweichung macht den Lauf rot (Exit 1).
import fs from 'node:fs';
import path from 'node:path';

const SICHERHEIT = /emergency|negative_price|paragraph14a|p14a|^dv|dv_|grid_connection|soc_floor|nothalt/i;
const NODE_ABSICHT = new Set(['control_write', 'control_write_error']);
const RUST_ABSICHT = new Set(['ok', 'error', 'blocked_readonly', 'shadow_suppressed']);

export function readNdjson(file) {
  return fs.readFileSync(file, 'utf8').split('\n').filter((l) => l.trim()).map((l, i) => {
    try { return JSON.parse(l); } catch (e) { throw new Error(`${file}:${i + 1}: ${e.message}`); }
  });
}

export function nodeAbsichten(rows) {
  return rows.filter((r) => NODE_ABSICHT.has(r.event_type) && r.target).map((r) => ({
    ts: Date.parse(r.ts_utc), punkt: r.target, wert: r.value_num ?? r.value_text ?? null,
    quelle: r.reason || r.source || '', ok: r.event_type === 'control_write',
  }));
}

export function rustAbsichten(events) {
  return events.filter((e) => e.kind === 'write' && e.layer !== 'wire' && RUST_ABSICHT.has(e.outcome)).map((e) => ({
    ts: e.ts_ms, punkt: e.point, wert: e.value?.eng ?? null, quelle: e.cause?.source || '', outcome: e.outcome,
  }));
}

export function vergleiche(node, rust, { fensterMs = 15_000, wertAbs = 1 } = {}) {
  const frei = rust.map((r) => ({ ...r, belegt: false }));
  const zeilen = [];
  for (const n of [...node].sort((a, b) => a.ts - b.ts)) {
    let best = null;
    for (const r of frei) {
      if (r.belegt || r.punkt !== n.punkt || Math.abs(r.ts - n.ts) > fensterMs) continue;
      if (!best || Math.abs(r.ts - n.ts) < Math.abs(best.ts - n.ts)) best = r;
    }
    const klasse = SICHERHEIT.test(n.quelle) || (best && SICHERHEIT.test(best.quelle)) ? 'sicherheit' : 'sollwert';
    if (!best) { zeilen.push({ urteil: 'nur-node', klasse, node: n, rust: null }); continue; }
    best.belegt = true;
    const gleich = typeof n.wert === 'number' && typeof best.wert === 'number' ? Math.abs(n.wert - best.wert) <= wertAbs : n.wert === best.wert;
    zeilen.push({ urteil: gleich ? 'gleich' : 'abweichend', klasse, node: n, rust: best, dtMs: best.ts - n.ts });
  }
  for (const r of frei.filter((x) => !x.belegt)) zeilen.push({ urteil: 'nur-rust', klasse: SICHERHEIT.test(r.quelle) ? 'sicherheit' : 'sollwert', node: null, rust: r });
  const z = (u, k) => zeilen.filter((x) => x.urteil === u && (!k || x.klasse === k)).length;
  const bericht = {
    node: node.length, rust: rust.length, gleich: z('gleich'), abweichend: z('abweichend'), nurNode: z('nur-node'), nurRust: z('nur-rust'),
    sicherheitAbweichend: zeilen.filter((x) => x.klasse === 'sicherheit' && x.urteil !== 'gleich').length,
  };
  return { bericht, zeilen };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const a = process.argv.slice(2);
  const opt = (k, d) => { const i = a.indexOf(k); return i >= 0 ? a[i + 1] : d; };
  const nodeFile = opt('--node');
  const rustFile = opt('--rust');
  if (!nodeFile || !rustFile) { console.error('--node control_events.ndjson --rust schatten-write.ndjson'); process.exit(2); }
  const { bericht, zeilen } = vergleiche(nodeAbsichten(readNdjson(nodeFile)), rustAbsichten(readNdjson(rustFile)), {
    fensterMs: Number(opt('--fenster-ms', 15000)), wertAbs: Number(opt('--wert-abs', 1)),
  });
  const out = opt('--out', null);
  if (out) { fs.mkdirSync(out, { recursive: true }); fs.writeFileSync(path.join(out, 'schatten-vergleich.json'), JSON.stringify({ bericht, zeilen }, null, 1)); }
  console.log(JSON.stringify(bericht));
  process.exit(bericht.sicherheitAbweichend > 0 || bericht.abweichend > 0 ? 1 : 0);
}
