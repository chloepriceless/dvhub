// node tools/dv-vectors.mjs <node-dvhub-dir> <out.jsonl>
//
// Vektoren für die reinen DV-Bausteine @84694cce: dv-profile-check.js (classifyDvRequest) und die Exporte von
// dv-interface-luox.js ohne Zustand (Profil, Register, Fenster, Schreibauswertung, Einspeisung, Referenzleistung).
// Deterministisch (eigener Zufall, Seed 4711). Eine Zeile je Fall: {fn, args, out}.
import path from 'node:path';
import fs from 'node:fs';
import { pathToFileURL } from 'node:url';

const [dir, outPath] = process.argv.slice(2);
const imp = (f) => import(pathToFileURL(path.join(dir, f)).href);
const { classifyDvRequest } = await imp('dv-profile-check.js');
const luox = await imp('dv-interface-luox.js');

let seed = 4711;
const rnd = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
const pick = (a) => a[Math.floor(rnd() * a.length)];
const int = (a, b) => a + Math.floor(rnd() * (b - a + 1));
const word = () => pick([0, 1, 2, 3, 50, 99, 100, 101, 255, 256, 1000, 0x7fff, 0x8000, 0xfffe, 0xffff, int(0, 0xffff)]);

const lines = [];
const rec = (fn, args, out) => lines.push(JSON.stringify({ fn, args, out: out === undefined ? '__undefined__' : out }));

// classifyDvRequest: alle Profile, Funktionscodes, Fenstergrenzen.
for (const profile of ['plexlog', 'luox', 'x']) {
  for (const fc of [1, 2, 3, 4, 5, 6, 15, 16, 22, 23, 43]) {
    for (let addr = 0; addr <= 8; addr++) {
      for (const qty of [0, 1, 2, 3, 5, 7, 8, 125]) {
        if (fc === 3 || fc === 4) rec('classify', [profile, { fc, addr, qty }], classifyDvRequest(profile, { fc, addr, qty }));
      }
    }
  }
}
for (let i = 0; i < 3000; i++) {
  const profile = pick(['plexlog', 'luox']);
  const fc = pick([3, 4, 6, 6, 16, 16, 16, 5, 23]);
  const addr = pick([0, 0, 1, 2, 2, 3, 3, 4, 5, int(0, 40), 65535]);
  const n = fc === 6 ? 1 : pick([1, 2, 2, 3, 4]);
  const values = Array.from({ length: n }, word);
  if (rnd() < 0.3 && fc === 16) { const v = pick([0, 255, 0xffff, 1]); values.length = 2; values[0] = v; values[1] = pick([v, v, 0]); }
  const req = fc === 3 || fc === 4 ? { fc, addr, qty: int(0, 10) } : fc === 6 || fc === 16 ? { fc, addr, values } : { fc };
  rec('classify', [profile, req], classifyDvRequest(profile, req));
}

// Profil aus der Konfig.
for (const p of [undefined, null, 'plexlog', 'luox', 'LUOX', 'x', 3]) {
  const cfg = p === undefined ? {} : { dvInterface: { profile: p } };
  rec('profile', [cfg], luox.dvInterfaceProfile(cfg));
}
rec('profile', [null], luox.dvInterfaceProfile(null));

// Einspeisung, Referenzleistung, Input- und Holding-Register.
const totals = [0, 1, -1, 2500.4, -2500.5, 2500.5, 7.5e9, -7.5e9, 2147483647, -2147483648, 2147483648, 'x', null, '42'];
const plants = [undefined, [], [{ kwp: 9.5 }], [{ kwp: 18 }, { kwp: 11.7 }], [{ kwp: 'x' }], [{ kwp: 36.08, enabled: false }, { kwp: 5 }]];
for (let i = 0; i < 600; i++) {
  const state = { meter: { grid_total_w: pick(totals) }, victron: { pvTotalW: pick([0, -5, 1234.5, 5e9, 'x', null, 70000]) } };
  if (rnd() < 0.05) delete state.meter;
  const cfg = {
    gridPositiveMeans: pick(['feed_in', 'grid_import', undefined]),
    dvInterface: { luox: { referencePowerW: pick([undefined, 0, -1, 27000.4, 27000.5, 27000.7, 'x', 5e9, 4294967296]) } },
    userEnergyPricing: { pvPlants: pick(plants) },
  };
  rec('feedIn', [state, cfg], luox.luoxFeedInW(state, cfg));
  rec('refW', [cfg], luox.luoxReferencePowerW(cfg));
  rec('input', [state, cfg], luox.luoxInputRegisters(state, cfg));
}
for (const l of [undefined, null, {}, { setpointPct: 42 }, { setpointPct: 'x' }, { setpointPct: 100, watchdog: [70000, -1] }, { watchdog: 'x' }, { setpointPct: 0, watchdog: [1, 2] }]) {
  rec('holding', [l], luox.luoxHoldingRegisters(l));
}
for (let i = 0; i < 300; i++) {
  const regs = Array.from({ length: int(0, 8) }, () => pick([0, 1, 65535, 65536, -1, 70000, 3.7]));
  const addr = int(0, 9);
  const qty = int(0, 6);
  rec('window', [regs, addr, qty], luox.readWindow(regs, addr, qty));
}
for (let i = 0; i < 1500; i++) {
  const l = pick([undefined, {}, { watchdog: [5, 6] }, { watchdog: 'x' }]);
  const addr = pick([0, 1, 2, 2, 3, 3, 4, 5, int(0, 10)]);
  const values = Array.from({ length: pick([1, 1, 2, 3, 4]) }, () => pick([0, 1, 50, 100, 101, 255, 65535, int(0, 65535)]));
  rec('apply', [l, addr, values], luox.luoxApplyWrite(l, addr, values));
}
for (const [lo, hi] of [[0, 0], [1, 0], [0, 1], [65535, 65535], [70000, 3], [-1, -1], ['5', '1']]) {
  rec('u32', [lo, hi], luox.wordsToU32(lo, hi));
}

fs.writeFileSync(outPath, lines.join('\n') + '\n');
console.log(lines.length);
