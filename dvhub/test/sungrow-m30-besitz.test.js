// M30 E3 a (main, 29.11.2026): Passt der Besitz-Merker beim Eintritt in den Forced mode nicht auf die Platte, hält ein
// Eintrag in /run den Besitz für den Box-Watchdog — nur nach bestätigtem Modus 2 und nur, solange genau dieser Prozess
// lebt. ExecStopPost bleibt wie vor M30 (E3-N a). Echter Regler + echte Skripte, gestellte Uhren und Prozesse,
// Modbus-Attrappe an 127.0.0.1 (sungrow-m30-rig.js). Ein Test läuft mit echtem /proc (nur Linux).
import test from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

import { box, MODE, CMD, EMS_MODE, EMS_CMD } from './helpers/sungrow-m30-rig.js';
import { endpointKeyOf } from '../services/inverter/sungrow.js';
import { createForcedOwner, liveForcedOwner, processIdentity } from '../services/inverter/sungrow-forced-owner.js';
import { instanceId } from '../services/inverter/sungrow-forced-guard.js';

const inBox = (name, fn, opts) => test(name, { skip: opts?.skip }, async () => {
  const b = await box(opts);
  try { await fn(b); } finally { await b.close(); }
});
const owners = (b) => fs.readdirSync(b.dir.run).filter((n) => n.startsWith('owner-') && n.endsWith('.json'));
const untouched = (r, b, reason, msg) => {
  assert.equal(r.code, 0, r.out);
  assert.match(r.out, new RegExp(`kein Eingriff.*${reason}`), `${msg}: ${r.out}`);
  assert.deepEqual(r.writes, [], `${msg}: kein Write`);
  assert.equal(b.mode(), EMS_MODE.FORCED, msg);
};
const released = (r, b, msg) => {
  assert.equal(r.code, 0, r.out);
  assert.match(r.out, /orphaned_forced/, `${msg}: ${r.out}`);
  assert.deepEqual(r.writes, [{ address: CMD, value: EMS_CMD.STOP }, { address: MODE, value: EMS_MODE.SELF }], `${msg}: 0xCC, dann Modus 0`);
  assert.equal(b.mode(), EMS_MODE.SELF, msg);
};
/** Eintritt in den Forced mode erst bei voller Platte: Der Merker passt nicht auf die Platte. */
async function entryOnFullDisk(b, inst = b.main) {
  b.fail.set(b.dir.data, 'ENOSPC');
  await inst.drive(30_000);
  assert.equal(b.mode(), EMS_MODE.FORCED, 'Vorbedingung: DVhub fährt Forced');
  assert.equal(fs.existsSync(b.paths.marker), false, 'Vorbedingung: kein Merker auf der Platte');
}

inBox('T2b: Eintritt bei voller Platte — läuft: keine Rücknahme; hängt: bis 119 s nichts, ab 120 s Rücknahme', async (b) => {
  await entryOnFullDisk(b);
  assert.equal(owners(b).length, 1, 'Eintrag in /run nach bestätigtem Modus 2');
  await b.drive(200_000);
  untouched(await b.watchdog(), b, 'heartbeat_fresh', 'DVhub läuft');
  b.hang(119_000);
  untouched(await b.watchdog(), b, 'heartbeat_fresh', '119 s nach dem letzten Lebenszeichen');
  b.hang(1_000);
  const r = await b.watchdog();
  released(r, b, '120 s nach dem letzten Lebenszeichen');
  assert.match(r.out, /"owner":"run"/, 'Rücknahme über den Eintrag in /run');
});

inBox('E3: Absturz (Prozess beendet) → Eintrag gilt nicht, keine Rücknahme wie vor M30 (bekannte Lücke 2)', async (b) => {
  await entryOnFullDisk(b);
  b.main.kill();
  b.hang(600_000);
  untouched(await b.watchdog(), b, 'not_owned', 'Prozess beendet');
  assert.equal(owners(b).length, 1, 'der Rest bleibt liegen, niemand löscht fremde Einträge');
});

inBox('E3-N a: ExecStopPost liest den Eintrag nicht (wie vor M30) — nach Absturz ohne Merker keine Rücknahme', async (b) => {
  await entryOnFullDisk(b);
  b.main.kill();
  const r = await b.script('sungrow-forced-release.mjs', { extraEnv: { INVOCATION_ID: '0123456789abcdef0123456789abcdef' } });
  assert.equal(r.code, 0, r.out);
  assert.match(r.out, /kein Forced-Besitz-Merker/, r.out);
  assert.deepEqual(r.writes, [], 'kein Write');
  assert.equal(b.mode(), EMS_MODE.FORCED);
});

inBox('E3: neuer Prozess nach Absturz übernimmt den alten Eintrag nie; erst sein eigener bestätigter Write zählt', async (b) => {
  await entryOnFullDisk(b);
  b.main.kill();
  b.hang(60_000);
  const second = b.dvhub();
  // Nur gelesen, noch nichts geschrieben: der alte Eintrag zählt nicht für den neuen Prozess.
  assert.equal(liveForcedOwner({ dataDir: b.dir.data, runDir: b.dir.run, uid: process.getuid(), masterKey: endpointKeyOf(b.cfg.victron), boot: { bootId: b.c.bootId } }), false);
  await second.drive(30_000);
  assert.equal(owners(b).length, 2, 'eigener Eintrag des neuen Prozesses');
  b.hang(120_000);
  released(await b.watchdog(), b, 'neuer Prozess hängt');
});

inBox('E3: Anspruch ohne Rücklesung genügt nicht (Write angekommen, Bestätigung verloren, dann Hänger) → keine Rücknahme (bekannte Lücke 1)', async (b) => {
  b.fail.set(b.dir.data, 'ENOSPC');
  const inst = b.dvhub({ transportOpts: { applyThenFailAt: MODE } });
  b.main.kill(); // der vorbereitete Hauptregler fährt hier nicht
  for (let i = 0; i < 12 && b.mode() !== EMS_MODE.FORCED; i += 1) { b.elapse(5_000); await inst.step(); }
  assert.equal(b.mode(), EMS_MODE.FORCED, 'Vorbedingung: Gerät steht in Modus 2');
  assert.equal(inst.transport.ackLost, true, 'Vorbedingung: die Bestätigung des Modus-Writes ging verloren');
  assert.deepEqual(owners(b), [], 'ohne Rücklesung kein Eintrag');
  b.hang(600_000);
  untouched(await b.watchdog(), b, 'not_owned', 'DVhub hängt vor der Rücklesung');
});

inBox('E3: Box-Neustart → Eintrag aus dem früheren Start zählt nie (bekannte Lücke 3)', async (b) => {
  await entryOnFullDisk(b);
  b.c.bootId = 'boot-b'; b.c.bootMs = 30_000; b.sync();
  untouched(await b.watchdog(), b, 'not_owned', 'anderer Systemstart');
});

inBox('E3: Rückgabe entfernt den eigenen Eintrag; danach nimmt der Watchdog fremden Modus 2 nicht zurück', async (b) => {
  await entryOnFullDisk(b);
  await b.main.ems.releaseControl('shutdown');
  assert.equal(b.mode(), EMS_MODE.SELF);
  assert.deepEqual(owners(b), [], 'eigener Eintrag weg');
  b.image.holding.set(MODE, EMS_MODE.FORCED); // ein anderes System setzt Modus 2
  b.hang(600_000);
  untouched(await b.watchdog(), b, 'not_owned', 'fremder Modus 2');
});

inBox('E3: Platte wieder frei → Merker kommt nach ≥ 60 s auf die Platte, der Eintrag in /run verschwindet', async (b) => {
  await entryOnFullDisk(b);
  b.fail.clear();
  await b.drive(30_000);
  assert.equal(fs.existsSync(b.paths.marker), false, 'höchstens alle 60 s ein neuer Versuch');
  await b.drive(40_000);
  assert.equal(JSON.parse(fs.readFileSync(b.paths.marker, 'utf8')).ownMode, EMS_MODE.FORCED, 'Merker steht');
  assert.deepEqual(owners(b), [], 'Eintrag in /run entfernt');
  b.hang(120_000);
  released(await b.watchdog(), b, 'Hänger mit Merker auf der Platte');
});

inBox('E3: Not-Halt — kein neuer Versuch, Merker oder Eintrag zu schreiben (Fall A)', async (b) => {
  await entryOnFullDisk(b);
  const before = owners(b);
  fs.rmSync(path.join(b.dir.run, before[0])); // gestellter Verlust, damit ein neuer Versuch sichtbar wäre
  b.main.state.ctrl.discretionaryWritesPaused = true;
  b.fail.clear();
  for (let i = 0; i < 30; i += 1) { b.elapse(5_000); await b.main.ems.tick(); }
  assert.equal(fs.existsSync(b.paths.marker), false, 'kein Merker im Not-Halt');
  assert.deepEqual(owners(b), [], 'kein Eintrag im Not-Halt');
});

inBox('E3: Merker auf der Platte zeigt auf eine andere Verbindung — ohne Eintrag nichts (wie vor M30), mit eigenem Eintrag Rücknahme nach Hänger', async (b) => {
  fs.writeFileSync(b.paths.marker, JSON.stringify({ ownMode: EMS_MODE.FORCED, endpointKey: '10.9.9.9:502:1', at: b.c.wall }));
  b.fail.set(b.dir.data, 'ENOSPC'); // der alte Merker bleibt stehen, weil die Platte voll ist
  await b.drive(30_000);
  assert.equal(b.mode(), EMS_MODE.FORCED);
  assert.equal(owners(b).length, 1, 'eigener Eintrag in /run');
  assert.equal(JSON.parse(fs.readFileSync(b.paths.marker, 'utf8')).endpointKey, '10.9.9.9:502:1', 'Vorbedingung: alter Merker');
  b.hang(120_000);
  released(await b.watchdog(), b, 'eigener Eintrag für die heutige Verbindung');
});

inBox('E3: Merker auf der Platte zeigt auf eine andere Verbindung, kein Eintrag → wie vor M30 nichts', async (b) => {
  await b.drive(30_000);
  fs.writeFileSync(b.paths.marker, JSON.stringify({ ownMode: EMS_MODE.FORCED, endpointKey: '10.9.9.9:502:1', at: b.c.wall }));
  b.hang(600_000);
  const r = await b.watchdog();
  assert.match(r.out, /Merker zeigt auf andere Verbindung/, r.out);
  assert.deepEqual(r.writes, []);
});

test('E3: ungültige Einträge zählen nie (fremder Nutzer, beschreibbar, Verweis, Name ≠ Inhalt, andere Verbindung, toter Prozess)', async () => {
  const b = await box();
  try {
    await entryOnFullDisk(b);
    const [name] = owners(b);
    const file = path.join(b.dir.run, name);
    const masterKey = endpointKeyOf(b.cfg.victron);
    const live = (over = {}) => liveForcedOwner({ dataDir: b.dir.data, runDir: b.dir.run, uid: process.getuid(), masterKey, boot: { bootId: b.c.bootId }, ...over });
    assert.equal(live(), true, 'Vorbedingung: gültiger Eintrag');
    assert.equal(live({ uid: process.getuid() + 1 }), false, 'anderer Dienstnutzer');
    // Prozess gehört dem erwarteten Nutzer, die Datei aber nicht (hier: dem Testnutzer statt uid + 1).
    const asOther = (pid) => (pid === JSON.parse(fs.readFileSync(file, 'utf8')).pid ? { start: JSON.parse(fs.readFileSync(file, 'utf8')).start, uid: process.getuid() + 1 } : null);
    assert.equal(live({ uid: process.getuid() + 1, identify: asOther }), false, 'Datei gehört nicht dem Dienstnutzer');
    assert.equal(live({ masterKey: '10.9.9.9:502:1' }), false, 'andere Verbindung');
    assert.equal(live({ boot: null }), false, 'ohne Systemstart-Kennung');
    const orig = fs.readFileSync(file, 'utf8');
    fs.chmodSync(file, 0o620);
    assert.equal(live(), false, 'für die Gruppe beschreibbar');
    fs.chmodSync(file, 0o600);
    const o = JSON.parse(orig);
    const other = b.dvhub(); // ein zweiter LEBENDER Prozess derselben Instanz
    fs.writeFileSync(file, JSON.stringify({ ...o, pid: other.pid, start: b.procs[other.pid].start }));
    assert.equal(live(), false, 'Name und Inhalt nennen verschiedene Prozesse');
    fs.writeFileSync(file, JSON.stringify({ ...o, ownMode: 3 }));
    assert.equal(live(), false, 'nicht Modus 2');
    fs.rmSync(file);
    const elsewhere = path.join(b.root, 'woanders.json');
    fs.writeFileSync(elsewhere, orig);
    fs.symlinkSync(elsewhere, file);
    assert.equal(live(), false, 'Verweis');
    fs.rmSync(file);
    fs.writeFileSync(file, orig, { mode: 0o600 });
    assert.equal(live(), true);
    assert.equal(live({ identify: () => ({ start: '1', uid: process.getuid() }) }), false, 'PID neu vergeben (andere Startzeit)');
    assert.equal(live({ identify: () => null }), false, 'Prozess beendet');
    assert.equal(live({ dataDir: b.root }), false, 'andere Instanz (anderer Datenordner)');
  } finally { await b.close(); }
});

test('E3: Slave und Regler ohne /proc schreiben nie einen Eintrag', async () => {
  const b = await box();
  try {
    const noProc = createForcedOwner({ dataDir: b.dir.data, runDir: b.dir.run, pid: 99999, identify: () => null, boot: () => ({ bootId: 'x', bootMs: 1 }) });
    assert.equal(noProc.record({ endpointKey: 'k' }), false);
    assert.equal(noProc.clear(), true);
    assert.deepEqual(owners(b), []);
    assert.ok(instanceId(b.dir.data));
  } finally { await b.close(); }
});

// Linux: echtes /proc (Startzeit aus /proc/<pid>/stat, echter Prozess, echter Absturz).
const hasProc = (() => { try { return processIdentity(process.pid) != null; } catch { return false; } })();
inBox('E3 mit echtem /proc: Prozess lebt (hängt) → Rücknahme; beendeter Prozess → nichts', async (b) => {
  await entryOnFullDisk(b);
  assert.equal(owners(b).length, 1);
  b.hang(120_000);
  released(await b.watchdog(), b, 'Testprozess lebt, Regler hängt');
  await b.main.ems.releaseControl('shutdown'); // der Testprozess gibt ab, sein Eintrag ist weg
  assert.deepEqual(owners(b), []);
  // Beendeter Prozess: eigener Kindprozess, echte PID, danach beendet.
  const child = spawn(process.execPath, ['-e', 'setTimeout(() => {}, 60000)'], { stdio: 'ignore' });
  await new Promise((r) => child.once('spawn', r));
  const dead = b.dvhub({ pid: child.pid });
  await dead.drive(30_000);
  assert.equal(b.mode(), EMS_MODE.FORCED);
  assert.ok(owners(b).some((n) => n.includes(`-${child.pid}-`)), 'Eintrag des Kindprozesses');
  child.kill('SIGKILL');
  await new Promise((r) => child.once('exit', r));
  assert.equal(processIdentity(child.pid), null, 'Kindprozess ist beendet');
  b.hang(600_000);
  untouched(await b.watchdog(), b, 'not_owned', 'Prozess beendet');
}, { realProc: true, skip: hasProc ? false : 'kein /proc (nur Linux)' });

inBox('E3: Löschen scheitert (Ordner nicht beschreibbar) → kein Absturz; der Eintrag zählt nicht mehr, sobald DVhub nicht mehr besitzt oder der Prozess tot ist', async (b) => {
  await entryOnFullDisk(b);
  fs.chmodSync(b.dir.run, 0o550); // DVhub kann dort nichts löschen
  await b.main.ems.releaseControl('shutdown');
  assert.equal(b.mode(), EMS_MODE.SELF);
  assert.equal(owners(b).length, 1, 'Vorbedingung: Löschen gescheitert, Eintrag steht noch');
  b.image.holding.set(MODE, EMS_MODE.FORCED); // ein anderes System setzt Modus 2, DVhub lebt und besitzt nichts
  b.hang(600_000);
  // Der Watchdog repariert den Ordner und lässt Einträge in diesem Lauf aus.
  untouched(await b.watchdog(), b, 'not_owned', 'Ordner repariert, Eintrag zählt nicht');
  assert.equal((fs.statSync(b.dir.run).mode & 0o777), 0o750, 'Ordner repariert');
  await b.main.ems.tick(); // nächster Regeltakt: DVhub löscht jetzt seinen Eintrag
  assert.deepEqual(owners(b), [], 'eigener Eintrag nach der Reparatur gelöscht');
  untouched(await b.watchdog(), b, 'not_owned', 'nächster Lauf');
  // Toter Prozess mit stehengebliebenem Eintrag: zählt nie, auch ohne Reparatur.
  const second = b.dvhub();
  b.image.holding.set(MODE, EMS_MODE.SELF);
  await second.drive(30_000);
  assert.equal(owners(b).length, 1);
  fs.chmodSync(b.dir.run, 0o550);
  second.kill();
  await b.watchdog(); // repariert
  b.hang(600_000);
  untouched(await b.watchdog(), b, 'not_owned', 'Prozess tot, Ordner in Ordnung');
  assert.equal(owners(b).length, 1, 'Rest bleibt liegen, niemand löscht fremde Einträge');
});

inBox('E3: Ordner in /run fehlt beim Ende des Besitzes → kein Absturz, nichts bleibt stehen', async (b) => {
  await entryOnFullDisk(b);
  fs.rmSync(b.dir.run, { recursive: true });
  await b.main.ems.releaseControl('shutdown');
  assert.equal(b.mode(), EMS_MODE.SELF);
  assert.equal(fs.existsSync(b.dir.run), false);
});
