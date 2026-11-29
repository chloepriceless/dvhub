// M30, Regel von main (29.11.2026): nie schlechter als die Basis 6bdbc5c5 und im normalen Aufbau richtig.
// Jeder Fall läuft an DENSELBEN Dateien mit dem unveränderten Basis-Watchdog und mit dem heutigen. Erwartet wird je
// Watchdog, ob er zurücknimmt. Die Fälle D, E und F2 (Watchdog mit anderem Datenordner) sind bekannte Grenzen: Sie
// gehen auf beiden Ständen gleich falsch aus. A am alten Pfad ist ein eigener Befund der Basis.
import test, { after } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';

import { box, guard } from './helpers/sungrow-m30-rig.js';
import { oldWatchdog } from './helpers/sungrow-m30-old-watchdog.js';

const base = oldWatchdog('6bdbc5c5');
after(() => base.remove());

/** Beide Watchdogs am selben Zustand; der Wechselrichter wird dazwischen zurückgestellt. */
async function both(b, { cwd = b.root, ...opts } = {}) {
  const saved = new Map(b.image.holding);
  const basis = await b.watchdog({ ...opts, cwd, scriptRoot: base.root });
  b.image.holding.clear();
  for (const [k, v] of saved) b.image.holding.set(k, v);
  const m30 = await b.watchdog({ ...opts, cwd });
  for (const r of [basis, m30]) assert.match(r.out, /kein Eingriff|zurückgenommen/, r.out); // beide kamen bis zur Entscheidung
  return { basis: basis.writes.length > 0, m30: m30.writes.length > 0 };
}
const same = (release) => ({ basis: release, m30: release });
const compare = (name, expected, fn) => test(name, async () => {
  const b = await box();
  try {
    const got = await fn(b);
    // Auf dem Basisstand selbst (ohne M30-Modul) muss der heutige Watchdog wie der Basis-Watchdog entscheiden.
    assert.deepEqual(got, guard ? expected : same(expected.basis));
  } finally { delete process.env.DVHUB_READ_ONLY; await b.close(); }
});
const full = (b, ...dirs) => { for (const d of dirs) b.fail.set(path.join(d), 'ENOSPC'); };
const readOnly = async (inst, ms) => {
  process.env.DVHUB_READ_ONLY = '1';
  try { await inst.drive(ms); } finally { delete process.env.DVHUB_READ_ONLY; }
};
const copyState = (from, to) => { for (const f of ['sungrow_ems_state.json', 'sungrow_forced_heartbeat.json']) fs.copyFileSync(path.join(from, f), path.join(to, f)); };

compare('A (Befund der Basis): DVhub hängt, Lese-Modus-Instanz mit GLEICHEM Datenordner, Platte frei → keine Rücknahme', same(false), async (b) => {
  await b.drive(10_000);
  await readOnly(b.dvhub(), 200_000);
  return both(b);
});
compare('A bei voller Platte: Lese-Modus-Instanz schreibt nie nach /run → Rücknahme wie auf der Basis', same(true), async (b) => {
  await b.drive(10_000);
  full(b, b.dir.data);
  const shadow = b.dvhub();
  await readOnly(shadow, 200_000);
  return both(b);
});
for (const [name, ro] of [['B: Lese-Modus', true], ['C: schreibend', false]]) {
  compare(`${name}e Instanz mit ANDEREM Datenordner, DVhub hängt → Rücknahme`, same(true), async (b) => {
    await b.drive(10_000);
    const other = path.join(b.root, 'data2');
    fs.mkdirSync(other);
    const inst = b.dvhub({ dataDir: other });
    if (ro) await readOnly(inst, 200_000); else await inst.drive(200_000);
    return both(b);
  });
}
compare('D (bekannte Grenze): Watchdog mit anderem Datenordner ohne Merker, DVhub hängt → keine Rücknahme', same(false), async (b) => {
  const other = path.join(b.root, 'wd'); fs.mkdirSync(other);
  await b.drive(10_000);
  b.hang(200_000);
  return both(b, { extraEnv: { DATA_DIR: other } });
});
for (const isFull of [false, true]) {
  compare(`E (bekannte Grenze): Watchdog mit anderem Datenordner und alter Merker-Kopie, DVhub läuft${isFull ? ', Platte voll' : ''} → Rücknahme`, same(true), async (b) => {
    const other = path.join(b.root, 'wd'); fs.mkdirSync(other);
    await b.drive(10_000);
    copyState(b.dir.data, other);
    if (isFull) full(b, b.dir.data);
    await b.drive(200_000);
    return both(b, { extraEnv: { DATA_DIR: other } });
  });
}
for (const [isFull, hangs, release] of [[false, false, false], [false, true, true], [true, false, true], [true, true, true]]) {
  compare(`F2: Ziel hinter dem Verweis gewechselt (Merker mitkopiert), ${hangs ? 'hängt' : 'läuft'}, Platte ${isFull ? 'voll' : 'frei'}${isFull && !hangs ? ' (bekannte Grenze)' : ''}`, same(release), async (b) => {
    const [link, t1, t2] = ['link', 'ziel1', 'ziel2'].map((n) => path.join(b.root, n));
    fs.mkdirSync(t1); fs.mkdirSync(t2); fs.symlinkSync(t1, link);
    const inst = b.dvhub({ dataDir: link });
    await inst.drive(10_000);
    copyState(t1, t2);
    fs.unlinkSync(link); fs.symlinkSync(t2, link);
    if (isFull) full(b, link);
    if (hangs) b.hang(200_000); else await inst.drive(200_000);
    return both(b, { extraEnv: { DATA_DIR: link } });
  });
}

// Schreibweisen desselben Ordners: M30 berechnet überall denselben Namen. Voll + läuft ist der Fehler, den M30 behebt.
const spellings = {
  'Verweis nur bei DVhub': (b) => { const l = path.join(b.root, 'link'); fs.symlinkSync(b.dir.data, l); return { own: l, wd: b.dir.data }; },
  'Verweis nur beim Watchdog': (b) => { const l = path.join(b.root, 'link'); fs.symlinkSync(b.dir.data, l); return { own: b.dir.data, wd: l }; },
  'Schrägstrich am Ende': (b) => ({ own: b.dir.data, wd: `${b.dir.data}/` }),
  'relativ, gleicher Arbeitsordner': (b) => { const rel = path.relative(process.cwd(), b.dir.data); return { own: rel, wd: rel, cwd: process.cwd() }; },
};
for (const [name, make] of Object.entries(spellings)) {
  for (const [isFull, hangs, expected] of [
    [false, false, same(false)], [false, true, same(true)],
    [true, false, { basis: true, m30: false }], [true, true, same(true)],
  ]) {
    compare(`Pfad ${name}: ${hangs ? 'hängt' : 'läuft'}, Platte ${isFull ? 'voll' : 'frei'}`, expected, async (b) => {
      const p = make(b);
      const inst = b.dvhub({ dataDir: p.own });
      await inst.drive(10_000);
      if (isFull) full(b, p.own);
      if (hangs) b.hang(200_000); else await inst.drive(200_000);
      return both(b, { extraEnv: { DATA_DIR: p.wd }, ...(p.cwd ? { cwd: p.cwd } : {}) });
    });
  }
}
compare('Pfad relativ, anderer Arbeitsordner (bekannte Grenze wie D): DVhub hängt → keine Rücknahme', same(false), async (b) => {
  const elsewhere = path.join(b.root, 'woanders'); fs.mkdirSync(elsewhere);
  await b.drive(10_000);
  b.hang(200_000);
  return both(b, { extraEnv: { DATA_DIR: 'data' }, cwd: elsewhere });
});
compare('Ohne DATA_DIR sucht der Watchdog im Ordner der Konfiguration (bekannte Grenze wie D): DVhub hängt → keine Rücknahme', same(false), async (b) => {
  await b.drive(10_000);
  b.hang(200_000);
  return both(b, { extraEnv: { DATA_DIR: undefined } });
});
compare('Volle Platte, echter Hänger: Basis sofort, M30 erst nach der vollen Frist (gewollt, weil die Basis dort auch ein laufendes DVhub zurücknimmt)', { basis: true, m30: false }, async (b) => {
  await b.drive(10_000);
  full(b, b.dir.data);
  await b.drive(200_000);
  b.hang(119_000);
  return both(b);
});
