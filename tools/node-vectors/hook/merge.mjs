// Rohdateien (je Testprozess) zu testdata/vectors/<modul>.jsonl zusammenführen.
//   * Duplikate fallen weg (Hash über den kanonischen Vektor).
//   * Je Funktion höchstens N reine und ceil(N/4) unreine Vektoren: die mit den kleinsten Hashes — damit hängt die
//     Auswahl nicht von Testreihenfolge oder Parallelität ab.
//   * Jeder reine Vektor wird gegen das Original abgespielt (verify.mjs); was sich nicht reproduzieren lässt
//     (versteckter Eingang), fällt weg und wird gezählt — nachrückende Vektoren füllen auf.
//   * PIN.txt: Stand, Node-Version, Anzahl und SHA-256 je Datei, Zahlen je Funktion.

import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { canonical } from './serialize.mjs';
import { createVerifier } from './verify.mjs';

export const fileNameOf = (modul) => `${modul.replace(/\.(m?js)$/, '').replaceAll('/', '.')}.jsonl`;

/** Alle Rohdateien lesen. */
export function readRaw(rawDir) {
  const fns = new Map(); // `${modul}\0${fn}` → { modul, fn, pure: Map(h → e), impure: Map, stats }
  const get = (modul, fn) => {
    const k = `${modul}\u0000${fn}`;
    if (!fns.has(k)) fns.set(k, { modul, fn, pure: new Map(), impure: new Map(), stats: { calls: 0, oversize: 0 } });
    return fns.get(k);
  };
  for (const f of fs.readdirSync(rawDir).filter((x) => x.endsWith('.jsonl')).sort()) {
    for (const line of fs.readFileSync(path.join(rawDir, f), 'utf8').split('\n')) {
      if (!line.trim()) continue;
      let d;
      try {
        d = JSON.parse(line);
      } catch {
        continue; // abgebrochene Zeile (Prozess beendet beim Schreiben)
      }
      if (d.stats) {
        const b = get(d.stats.modul, d.stats.fn);
        b.stats.calls += d.stats.calls;
        b.stats.oversize += d.stats.oversize;
        continue;
      }
      const b = get(d.vec.modul, d.vec.fn);
      const m = d.vec.impure?.length ? b.impure : b.pure;
      const have = m.get(d.h);
      if (have) {
        have.n += d.n;
        have.srcs.add(d.src); // alle Herkünfte für den Vorrang (Codex 5f2782c P2)
        if (d.src < have.src) have.src = d.src;
      } else {
        m.set(d.h, { vec: d.vec, src: d.src, srcs: new Set([d.src]), n: d.n });
      }
    }
  }
  return fns;
}

/**
 * Auswahl je Funktion, Prüfung, Ausgabe.
 * @param {{ rawDir: string, outDir: string, dvhubDir: string, modules: {id: string, emit?: boolean}[], max: number,
 *           pin: Record<string, string>, log?: (s: string) => void, reportPath?: string }} o
 */
export async function mergeAndWrite(o) {
  const log = o.log || ((s) => console.log(s));
  const fns = readRaw(o.rawDir);
  const verifier = createVerifier({ dvhubDir: o.dvhubDir, modules: o.modules }); // mit ambient-Kennzeichen
  const report = [];
  const perModule = new Map();
  for (const m of o.modules.filter((x) => x.emit !== false)) perModule.set(m.id, { lines: [], fns: [], prefer: m.prefer || [], max: m.max || o.max });

  for (const b of [...fns.values()].sort((x, y) => (x.modul + x.fn < y.modul + y.fn ? -1 : 1))) {
    const mod = perModule.get(b.modul);
    if (!mod) continue;
    // Vorrang (modules.json `prefer`): Vektoren aus diesen Testdateien zuerst (z. B. die Tor-Tests für den Kreuztest
    // T5), danach nach Hash — weiter unabhängig von der Testreihenfolge.
    const prefer = mod.prefer;
    const rank = (h) => ([...b.pure.get(h).srcs].some((x) => prefer.some((p) => x.startsWith(p))) ? 0 : 1);
    const pureSorted = [...b.pure.keys()].sort((x, y) => rank(x) - rank(y) || (x < y ? -1 : x > y ? 1 : 0));
    const kept = [];
    let dropped = 0;
    for (const h of pureSorted) {
      if (kept.length >= mod.max) break; // modules.json `max` (je Modul) vor --n
      const e = b.pure.get(h);
      const r = await verifier.verify(e.vec);
      if (r.ok) kept.push({ h, ...e });
      else {
        dropped += 1;
        report.push({ modul: b.modul, fn: b.fn, src: e.src, why: r.why ?? r.skip });
      }
    }
    const impKept = [...b.impure.keys()].sort().slice(0, Math.max(5, Math.ceil(mod.max / 4))).map((h) => ({ h, ...b.impure.get(h) }));
    for (const e of [...kept, ...impKept]) mod.lines.push(canonical({ ...e.vec, src: e.src }));
    mod.fns.push({
      fn: b.fn,
      rein: kept.length,
      unrein: impKept.length,
      verworfen: dropped,
      eindeutig: b.pure.size + b.impure.size,
      aufrufe: b.stats.calls,
      zugross: b.stats.oversize,
    });
  }

  fs.mkdirSync(o.outDir, { recursive: true });
  for (const f of fs.readdirSync(o.outDir)) if (f.endsWith('.jsonl')) fs.rmSync(path.join(o.outDir, f));
  const pinLines = [
    '# Golden-Vektoren aus der Node-Testsuite (tools/node-vectors/hook, PLAN §2.6 Weg 2).',
    '# Neu ziehen: node tools/node-vectors/hook/run.mjs (Anleitung: tools/node-vectors/hook/README.md).',
    '# Gilt nur für die *.jsonl-Dateien in diesem Ordner (die *.json stammen aus den Einzel-Generatoren).',
    ...Object.entries(o.pin).map(([k, v]) => `${k}=${v}`),
  ];
  let total = 0;
  for (const [id, mod] of perModule) {
    const name = fileNameOf(id);
    const body = mod.lines.length ? `${mod.lines.join('\n')}\n` : '';
    fs.writeFileSync(path.join(o.outDir, name), body);
    const sha = createHash('sha256').update(body).digest('hex');
    const rein = mod.fns.reduce((s, f) => s + f.rein, 0);
    const unrein = mod.fns.reduce((s, f) => s + f.unrein, 0);
    total += mod.lines.length;
    pinLines.push(`modul ${id} datei=${name} vektoren=${mod.lines.length} rein=${rein} unrein=${unrein} sha256=${sha}`);
    for (const f of mod.fns) {
      pinLines.push(`  fn ${id}#${f.fn} rein=${f.rein} unrein=${f.unrein} verworfen=${f.verworfen} eindeutig=${f.eindeutig} aufrufe=${f.aufrufe} zugross=${f.zugross}`);
    }
    log(`${mod.lines.length ? '✓' : '·'} ${name}: ${mod.lines.length} Vektoren (${rein} rein, ${unrein} unrein)`);
  }
  pinLines.push(`summe=${total}`);
  fs.writeFileSync(path.join(o.outDir, 'PIN.txt'), `${pinLines.join('\n')}\n`);
  if (o.reportPath) fs.writeFileSync(o.reportPath, `${report.map((r) => JSON.stringify(r)).join('\n')}\n`);
  return { total, report, perModule };
}
