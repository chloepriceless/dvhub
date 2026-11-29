// M30 (Feld 20./21.11.2026, Übergabe 29.11.): Ein voller Datenträger darf den Box-Watchdog nicht dazu bringen, einem
// LAUFENDEN DVhub den Forced mode wegzunehmen. Hängt DVhub wirklich, muss er weiter nach 120 s zurücknehmen.
// Echter Regler + echte Skripte als eigene Prozesse, gestellte Uhren, Modbus-Attrappe an 127.0.0.1 (sungrow-m30-rig.js).
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';

import { box, MODE, EMS_MODE, CMD, EMS_CMD } from './helpers/sungrow-m30-rig.js';
import { oldWatchdog } from './helpers/sungrow-m30-old-watchdog.js';
import { setBoot } from './helpers/sungrow-m30-clock.mjs';

const readJson = (p) => JSON.parse(fs.readFileSync(p, 'utf8'));
const inBox = (name, fn, opts) => test(name, async () => {
  const b = await box(opts);
  try { await fn(b); } finally { await b.close(); }
});

inBox('T1: DVhub läuft, Datenordner voll (ENOSPC) seit > 120 s → keine Rücknahme', async (b) => {
  await b.drive(10_000);
  assert.equal(b.mode(), EMS_MODE.FORCED, 'Vorbedingung: DVhub fährt Forced');
  assert.equal(readJson(b.paths.marker).ownMode, EMS_MODE.FORCED, 'Vorbedingung: Besitz-Merker steht');
  b.fail.set(b.dir.data, 'ENOSPC');
  await b.drive(200_000);
  assert.ok(b.c.bootMs - readJson(b.paths.dataHb).bootMs > 120_000, 'Vorbedingung: die Datei im Datenordner ist älter als 120 s');
  const r = await b.watchdog();
  assert.equal(r.code, 0, r.out);
  assert.deepEqual(r.writes, [], `kein Write an den Wechselrichter: ${r.out}`);
  assert.match(r.out, /kein Eingriff.*heartbeat_fresh/, r.out);
  assert.equal(b.image.holding.get(MODE), EMS_MODE.FORCED);
});

// --- Erwartung an einen Watchdog-Lauf -----------------------------------------------------------------------------
const untouched = (r, b, msg) => {
  assert.equal(r.code, 0, r.out);
  assert.match(r.out, /kein Eingriff.*heartbeat_fresh/, `${msg}: ${r.out}`);
  assert.deepEqual(r.writes, [], `${msg}: kein Write`);
  assert.equal(b.mode(), EMS_MODE.FORCED, msg);
};
const released = (r, b, msg) => {
  assert.equal(r.code, 0, r.out);
  assert.match(r.out, /orphaned_forced/, `${msg}: ${r.out}`);
  assert.deepEqual(r.writes, [{ address: CMD, value: EMS_CMD.STOP }, { address: MODE, value: EMS_MODE.SELF }], `${msg}: 0xCC, dann Modus 0`);
  assert.equal(b.mode(), EMS_MODE.SELF, msg);
};

inBox('T2a: DVhub hängt, Datenordner voll, Merker steht → bis 119 s nichts, ab 120 s Rücknahme', async (b) => {
  await b.drive(10_000);
  b.fail.set(b.dir.data, 'ENOSPC');
  await b.drive(200_000);
  b.hang(119_000);
  untouched(await b.watchdog(), b, '119 s nach dem letzten Lebenszeichen');
  b.hang(1_000);
  released(await b.watchdog(), b, '120 s nach dem letzten Lebenszeichen');
});

inBox('T3a: Update — alter DVhub (bootId, nur alter Pfad) läuft, neuer Watchdog → keine Rücknahme; Hänger → Rücknahme', async (b) => {
  const old = b.dvhub({ runPath: false });
  await old.drive(300_000);
  assert.equal(fs.existsSync(b.paths.runHb ?? ''), false, 'Vorbedingung: kein Lebenszeichen in /run');
  untouched(await b.watchdog(), b, 'alter DVhub läuft');
  b.hang(120_000);
  released(await b.watchdog(), b, 'alter DVhub hängt');
});

inBox('T3b: Update von v1.0.11 (Datei nur mit at) → keine Rücknahme; Hänger → Rücknahme', async (b) => {
  const old = b.dvhub({ runPath: false });
  setBoot({ none: true }); // ohne /proc schreibt der Regler genau das Format von v1.0.11
  for (let i = 0; i < 60; i += 1) { b.elapse(5000); setBoot({ none: true }); await old.step(); }
  b.sync();
  assert.deepEqual(Object.keys(readJson(b.paths.dataHb)).sort(), ['at', 'endpointKey'], 'Vorbedingung: Format von v1.0.11');
  untouched(await b.watchdog(), b, 'v1.0.11 läuft');
  b.hang(120_000);
  released(await b.watchdog(), b, 'v1.0.11 hängt');
});

inBox('T3c: Rest in /run aus einem früheren neuen DVhub + alter DVhub läuft → keine Rücknahme; Hänger → Rücknahme', async (b) => {
  await b.drive(10_000);
  const old = b.dvhub({ runPath: false });
  await old.drive(300_000);
  untouched(await b.watchdog(), b, 'alter DVhub läuft, /run ist 300 s alt');
  b.hang(120_000);
  released(await b.watchdog(), b, 'beide alt');
});

inBox('T4c: Datei mit bootId — beide Pfade alt → Rücknahme, auch wenn die Wanduhr zurückgestellt ist', async (b) => {
  await b.drive(10_000);
  b.hang(120_000);
  b.c.wall -= 3_600_000;
  released(await b.watchdog(), b, 'beide 120 s alt');
});

for (const [name, spoil] of [
  ['fehlt', (b) => fs.rmSync(b.dir.run, { recursive: true })],
  ['ist eine Datei', (b) => { fs.rmSync(b.dir.run, { recursive: true }); fs.writeFileSync(b.dir.run, ''); }],
  ['ist nicht beschreibbar', (b) => b.fail.set(b.dir.run, 'EACCES')],
]) {
  inBox(`T5a: Ordner in /run ${name}, Datenordner in Ordnung → DVhub läuft weiter, keine Rücknahme; Hänger → Rücknahme`, async (b) => {
    spoil(b);
    await b.drive(300_000);
    assert.equal(b.mode(), EMS_MODE.FORCED, 'der Regler läuft trotz /run-Fehler');
    untouched(await b.watchdog(), b, 'läuft');
    b.hang(120_000);
    released(await b.watchdog(), b, 'hängt');
  });
}

inBox('T5b (bekannte Grenze wie vor M30): weder /run noch Datenordner beschreibbar → Rücknahme nach 120 s', async (b) => {
  await b.drive(10_000);
  b.fail.set(b.dir.data, 'ENOSPC');
  b.fail.set(b.dir.run, 'ENOSPC');
  await b.drive(115_000);
  untouched(await b.watchdog(), b, 'Lebenszeichen 115 s alt');
  await b.drive(5_000);
  released(await b.watchdog(), b, 'Lebenszeichen 120 s alt');
});

for (const jump of [-7_200_000, 7_200_000]) {
  inBox(`T6: Wanduhr springt um ${jump / 3_600_000} h, Datenordner voll → läuft: nichts, hängt: Rücknahme`, async (b) => {
    await b.drive(10_000);
    b.fail.set(b.dir.data, 'ENOSPC');
    await b.drive(100_000);
    b.c.wall += jump;
    await b.drive(100_000);
    untouched(await b.watchdog(), b, 'läuft');
    b.hang(60_000);
    b.c.wall -= 2 * jump;
    b.hang(59_000);
    untouched(await b.watchdog(), b, 'hängt seit 119 s');
    b.hang(1_000);
    released(await b.watchdog(), b, 'hängt seit 120 s');
  });
}

for (const keep of [false, true]) {
  inBox(`T7: Neustart der Box (${keep ? 'Rest in /run trotz Neustart' : '/run leer'}) → altes Lebenszeichen zählt nie; frisches verhindert die Rücknahme`, async (b) => {
    await b.drive(10_000);
    b.hang(30_000);
    if (!keep) for (const f of fs.readdirSync(b.dir.run)) fs.rmSync(`${b.dir.run}/${f}`);
    // Laufzeit absichtlich GRÖSSER als im alten Lebenszeichen: Nur die Start-Kennung unterscheidet die beiden Starts.
    Object.assign(b.c, { bootId: 'boot-b', bootMs: b.c.bootMs + 1_000 });
    b.sync();
    const saved = new Map(b.image.holding);
    released(await b.watchdog(), b, 'nach dem Neustart, DVhub noch nicht da');
    for (const [k, v] of saved) b.image.holding.set(k, v);
    // DVhub kommt hoch und schreibt ein Lebenszeichen aus DIESEM Start (boot_id ist im Prozess gemerkt → Datei anpassen).
    const fresh = { ...readJson(b.paths.dataHb), bootId: 'boot-b', bootMs: b.c.bootMs };
    fs.writeFileSync(b.paths.dataHb, JSON.stringify(fresh));
    untouched(await b.watchdog(), b, 'frisches Lebenszeichen');
  });
}

inBox('T8: Dienst-Neustart — Rückgabe gelungen: nichts; gescheitert: erst 120 s nach dem letzten Lebenszeichen; Ordner bleibt', async (b) => {
  await b.drive(10_000);
  await b.main.ems.releaseControl('shutdown');
  assert.equal(b.mode(), EMS_MODE.SELF);
  b.hang(600_000);
  const r = await b.watchdog();
  assert.match(r.out, /mode_not_forced/, r.out);
  assert.deepEqual(r.writes, []);
  // Neuer Prozess fährt Forced, stürzt ab (keine Rückgabe) und kommt nach 60 s wieder.
  const second = b.dvhub();
  await second.drive(10_000);
  assert.equal(b.mode(), EMS_MODE.FORCED);
  b.hang(60_000);
  untouched(await b.watchdog(), b, 'Neustart dauert 60 s');
  const third = b.dvhub();
  await third.drive(120_000);
  untouched(await b.watchdog(), b, 'wieder da');
  assert.equal(fs.statSync(b.dir.run).isDirectory(), true, 'Ordner in /run steht noch');
  b.hang(120_000);
  released(await b.watchdog(), b, 'Neustart dauert 120 s');
});

for (const rev of ['6bdbc5c5', 'v1.0.11']) {
  inBox(`T9a: Rückweg — UNVERÄNDERTER alter Watchdog (${rev}) neben dem neuen DVhub (> 120 s) → keine Rücknahme; Hänger → Rücknahme`, async (b) => {
    const old = oldWatchdog(rev);
    try {
      await b.drive(10_000);
      for (let i = 0; i < 4; i += 1) {
        await b.drive(60_000);
        untouched(await b.watchdog({ scriptRoot: old.root }), b, `nach ${(i + 1) * 60} s`);
      }
      b.hang(119_000);
      untouched(await b.watchdog({ scriptRoot: old.root }), b, '119 s: alter Pfad so frisch wie vor M30');
      b.hang(1_000);
      released(await b.watchdog({ scriptRoot: old.root }), b, 'hängt');
    } finally { old.remove(); }
  });
}

// --- Sperren (Fall A und Not-Halt): nach /run schreibt nur, wer regulär schreiben darf; gelöscht wird nie ------------
for (const isFull of [false, true]) {
  inBox(`Sperre (Freigabezustand), Platte ${isFull ? 'voll' : 'frei'}: /run bleibt stehen und altert; danach nur mit neuem Stempel frisch`, async (b) => {
    const d = b.main;
    await d.drive(20_000);
    const before = fs.readFileSync(b.paths.runHb, 'utf8');
    const lastReal = readJson(b.paths.runHb).bootMs;
    if (isFull) b.fail.set(b.dir.data, 'ENOSPC');
    d.cfg = { ...b.cfg, writeSafety: { ok: false, reason: 'setup_incomplete' } };
    await d.drive(60_000);
    assert.equal(fs.readFileSync(b.paths.runHb, 'utf8'), before, 'während der Sperre weder geschrieben noch gelöscht');
    if (!isFull) assert.equal(readJson(b.paths.dataHb).bootMs, b.c.bootMs, 'alter Pfad läuft wie vor M30 weiter');
    else {
      b.hang(lastReal + 119_000 - b.c.bootMs);
      untouched(await b.watchdog(), b, '119 s nach dem letzten Lebenszeichen mit Schreibrecht');
    }
    // Ende der Sperre: erst der nächste echte Takt schreibt, und zwar mit der Laufzeit von genau diesem Moment.
    d.cfg = b.cfg;
    assert.equal(readJson(b.paths.runHb).bootMs, lastReal, 'das Ende der Sperre allein frischt nichts auf');
    b.elapse(5_000);
    await d.step();
    assert.equal(readJson(b.paths.runHb).bootMs, b.c.bootMs, 'Stempel = Zeitpunkt des Schreibens');
    b.hang(119_000);
    untouched(await b.watchdog(), b, '119 s nach dem Ende der Sperre');
    b.hang(1_000);
    released(await b.watchdog(), b, '120 s nach dem letzten Lebenszeichen');
  });
}

inBox('Sperre + volle Platte + Hänger: die Sperrzeit verlängert die Frist nicht (120 s ab dem letzten Lebenszeichen mit Schreibrecht)', async (b) => {
  await b.drive(20_000);
  const lastReal = readJson(b.paths.runHb).bootMs;
  b.fail.set(b.dir.data, 'ENOSPC');
  b.main.cfg = { ...b.cfg, writeSafety: { ok: false, reason: 'setup_incomplete' } };
  await b.main.drive(60_000);
  b.hang(lastReal + 120_000 - b.c.bootMs);
  released(await b.watchdog(), b, 'genau 120 s');
});

inBox('Not-Halt (H-7): eine Rücknahme durch DVhub, danach kein Write und kein Lebenszeichen; /run bleibt unberührt; nach dem Aufheben neuer Stempel', async (b) => {
  const d = b.main;
  await d.drive(20_000);
  const before = fs.readFileSync(b.paths.runHb, 'utf8');
  d.transport.writes.length = 0;
  Object.assign(d.state.ctrl, { discretionaryWritesPaused: true, pausedAt: b.c.wall });
  await d.ems.emergencyStop();
  assert.equal(b.mode(), EMS_MODE.SELF);
  const once = d.transport.writes.map((w) => [w.address, w.value]);
  assert.deepEqual(once, [[CMD, EMS_CMD.STOP], [MODE, EMS_MODE.SELF]], 'genau eine Rücknahme');
  await d.drive(60_000);
  assert.deepEqual(d.transport.writes.map((w) => [w.address, w.value]), once, 'danach nichts mehr');
  assert.equal(fs.readFileSync(b.paths.runHb, 'utf8'), before, '/run weder geschrieben noch gelöscht');
  assert.equal(readJson(b.paths.dataHb).bootMs, JSON.parse(before).bootMs, 'alter Pfad ebenso (wie vor M30)');
  const r = await b.watchdog();
  assert.match(r.out, /mode_not_forced/, r.out);
  assert.deepEqual(r.writes, []);
  Object.assign(d.state.ctrl, { discretionaryWritesPaused: false, pausedAt: null });
  await d.drive(10_000);
  assert.equal(b.mode(), EMS_MODE.FORCED);
  assert.equal(readJson(b.paths.runHb).bootMs, b.c.bootMs, 'Stempel = Zeitpunkt des Schreibens');
});

inBox('Not-Halt, Rücknahme gescheitert, Platte frei: der Watchdog entscheidet im selben Moment wie die Basis', async (b) => {
  const old = oldWatchdog('6bdbc5c5');
  try {
    await b.drive(20_000);
    b.main.transport.mbWriteSingle = async () => { throw new Error('modbus timeout'); };
    Object.assign(b.main.state.ctrl, { discretionaryWritesPaused: true, pausedAt: b.c.wall });
    await b.main.ems.emergencyStop();
    await b.main.drive(60_000);
    b.hang(59_000);
    untouched(await b.watchdog({ scriptRoot: old.root }), b, 'Basis, 119 s');
    untouched(await b.watchdog(), b, 'M30, 119 s');
    b.hang(1_000);
    const saved = new Map(b.image.holding);
    released(await b.watchdog({ scriptRoot: old.root }), b, 'Basis, 120 s');
    for (const [k, v] of saved) b.image.holding.set(k, v);
    released(await b.watchdog(), b, 'M30, 120 s');
  } finally { old.remove(); }
});

test('T15: DVhubs Schreibfolge ist mit und ohne /run gleich (Laden, Entladen, volle Platte, Sperre, Not-Halt, Wiedereintritt); nur 13050–13052', async () => {
  const run = async (runPath) => {
    const b = await box();
    try {
      const d = b.dvhub({ runPath });
      for (const setpoint of [-5000, -2000, 0, -5000]) { b.elapse(5000); d.telemetry(); await d.ems.applySetpoint(setpoint, 'rule:x'); await d.drive(15_000); }
      b.fail.set(b.dir.data, 'ENOSPC');
      await d.drive(130_000);
      d.cfg = { ...b.cfg, writeSafety: { ok: false, reason: 'setup_incomplete' } };
      await d.drive(20_000);
      d.cfg = b.cfg;
      b.image.holding.set(MODE, EMS_MODE.SELF); // Rückfall auf Modus 0 → ein Wiedereintritt
      await d.drive(130_000);
      Object.assign(d.state.ctrl, { discretionaryWritesPaused: true, pausedAt: b.c.wall });
      await d.ems.emergencyStop();
      await d.drive(20_000);
      Object.assign(d.state.ctrl, { discretionaryWritesPaused: false, pausedAt: null });
      await d.drive(20_000);
      await d.ems.releaseControl('shutdown');
      return d.transport.writes.map((w) => ({ ...w }));
    } finally { await b.close(); }
  };
  const [without, withRun] = [await run(false), await run(true)];
  assert.deepEqual(withRun, without);
  assert.ok(withRun.filter((w) => w.address === MODE).length >= 5, 'der Ablauf enthält Eintritt, Wiedereintritt, Not-Halt, erneuten Eintritt und Rückgabe');
  assert.deepEqual([...new Set(withRun.map((w) => w.address))].sort(), [MODE, CMD, CMD + 1].sort(), 'nur 13050, 13051 und 13052');
});
