// M30 T12–T14, E7 (Entwurf 3.6): Rücknahmen des Box-Watchdogs werden abgelegt, von DVhub gemeldet und dem Rückfall
// zugeordnet. Nur Meldungen: Grenze, Zählung, Wiedereintritt und Schreibfolgen bleiben gleich (T15).
// Echter Regler + echter Watchdog als eigener Prozess, gestellte Uhren, Modbus-Attrappe an 127.0.0.1.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';

import { box, MODE, EMS_MODE } from './helpers/sungrow-m30-rig.js';
import { endpointKeyOf } from '../services/inverter/sungrow.js';
import { instanceId } from '../services/inverter/sungrow-forced-guard.js';
import { createWatchdogReleaseFeed, readWatchdogReleases, recordWatchdogRelease } from '../services/inverter/sungrow-watchdog-releases.js';

const inBox = (name, fn) => test(name, async () => {
  const b = await box();
  try { await fn(b); } finally { await b.close(); }
});
const list = (b) => JSON.parse(fs.readFileSync(path.join(b.dir.wd, 'releases.json'), 'utf8'));
const events = (b, name) => b.logs.filter((l) => l.event === name);
const flush = () => new Promise((r) => setImmediate(r));
/** DVhub fährt Forced, hängt 120 s, der echte Watchdog nimmt zurück. */
async function hangAndRelease(b) {
  await b.drive(30_000);
  b.hang(125_000);
  const r = await b.watchdog();
  assert.match(r.out, /orphaned_forced/, r.out);
  assert.equal(b.mode(), EMS_MODE.SELF);
  return r;
}
/** Eintrag wie vom Watchdog, z. B. nur begonnen (Gesamtlimit dazwischen). */
const fakeEntry = (b, over = {}) => ({
  id: 'a1b2c3d4e5f60718', instance: instanceId(b.dir.data), at: b.c.wall, bootId: b.c.bootId, bootMs: b.c.bootMs, ageMs: 130_000,
  clock: 'boot', source: 'data', owner: 'disk', endpointKey: endpointKeyOf(b.cfg.victron), state: 'started', ...over,
});

inBox('T12: Watchdog legt die Rücknahme vor dem ersten Write ab und danach mit Ergebnis', async (b) => {
  const r = await hangAndRelease(b);
  const [e] = list(b);
  assert.equal(e.state, 'done');
  assert.equal(e.result.master.mode, true);
  assert.equal(e.instance, instanceId(b.dir.data));
  assert.ok(e.ageMs >= 120_000);
  assert.match(r.out, /"logged":true/);
  assert.equal((fs.statSync(path.join(b.dir.wd, 'releases.json')).mode & 0o777), 0o644, 'für DVhub lesbar, nicht beschreibbar');
});

inBox('T12: „started“ liegt schon vor dem ersten Write in der Liste (erster Write scheitert)', async (b) => {
  await b.drive(30_000);
  b.hang(125_000);
  let atFirstWrite;
  b.mb.hooks.onWrite = () => {
    if (atFirstWrite === undefined) {
      const f = path.join(b.dir.wd, 'releases.json');
      atFirstWrite = fs.existsSync(f) ? JSON.parse(fs.readFileSync(f, 'utf8')) : null;
    }
    return 'fail';
  };
  await b.watchdog();
  assert.ok(Array.isArray(atFirstWrite), 'Liste existierte beim ersten Write');
  assert.equal(atFirstWrite.length, 1);
  assert.equal(atFirstWrite[0].state, 'started');
  assert.equal(atFirstWrite[0].endpointKey, endpointKeyOf(b.cfg.victron));
  const after = list(b);
  assert.equal(after.length, 1, 'derselbe Eintrag, kein zweiter');
  assert.equal(after[0].id, atFirstWrite[0].id);
  assert.notEqual(after[0].result?.master?.mode, true, 'Modus-Write gescheitert, Ergebnis ehrlich');
});

inBox('T12: Ablage nicht möglich → Rücknahme findet trotzdem statt, Status ehrlich', async (b) => {
  fs.mkdirSync(b.dir.wd, { recursive: true });
  fs.chmodSync(b.dir.wd, 0o777); // fremd beschreibbar → wird nicht benutzt
  const r = await hangAndRelease(b);
  assert.match(r.out, /"logged":false/);
  assert.equal(fs.existsSync(path.join(b.dir.wd, 'releases.json')), false);
});

inBox('T12: nur 20 Einträge bleiben, gleiche id wird ersetzt', async (b) => {
  for (let i = 0; i < 25; i += 1) recordWatchdogRelease(fakeEntry(b, { id: i.toString(16).padStart(16, '0'), at: i }), { dir: b.dir.wd });
  recordWatchdogRelease(fakeEntry(b, { id: (24).toString(16).padStart(16, '0'), at: 24, state: 'done' }), { dir: b.dir.wd });
  const l = list(b);
  assert.equal(l.length, 20);
  assert.equal(l.at(-1).state, 'done');
  assert.equal(new Set(l.map((e) => e.id)).size, 20);
});

inBox('T13: DVhub meldet die Rücknahme; Datenbank scheitert → alle 60 s erneut, danach genau einmal abgeliefert', async (b) => {
  await hangAndRelease(b);
  b.dbResult = false;
  b.fail.set(b.dir.data, 'ENOSPC');
  await b.drive(5_000);
  await flush();
  assert.ok(b.warnings.has('sungrow_watchdog_release'), 'sofort in DVhub sichtbar, auch ohne Datenbank');
  const tries = () => b.reports.filter((x) => x.event === 'sungrow_watchdog_release').length;
  assert.equal(tries(), 1);
  assert.equal(b.reports[0].data.modeWritten, true);
  assert.equal(b.reports[0].data.portal, 1, 'neue Zeile fürs Portal');
  assert.match(b.reports[0].data.text, /Box-Watchdog hat um \d\d:\d\d Uhr/);
  await b.drive(50_000); await flush();
  assert.equal(tries(), 1, 'nicht vor 60 s erneut');
  await b.drive(15_000); await flush();
  assert.equal(tries(), 2, 'nach 60 s erneut');
  b.dbResult = true;
  await b.drive(65_000); await flush();
  assert.equal(tries(), 3, 'jetzt abgeliefert');
  await b.drive(120_000); await flush();
  assert.equal(tries(), 3, 'danach nicht mehr');
  const again = b.dvhub(); // Dienst-Neustart: Quittung liegt in /run
  await again.drive(30_000); await flush();
  assert.equal(tries(), 3, 'kein Duplikat nach Neustart');
  assert.equal(new Set(b.reports.map((x) => x.data.id)).size, 1, 'immer dieselbe id');
});

inBox('T13: keine Datenbank (null) gilt als abgeliefert', async (b) => {
  await hangAndRelease(b);
  b.dbResult = null;
  await b.drive(200_000); await flush();
  assert.equal(b.reports.filter((x) => x.event === 'sungrow_watchdog_release').length, 1);
});

inBox('T13: nur begonnene Rücknahme wird erst nach 60 s gemeldet, als „begonnen“', async (b) => {
  await b.drive(30_000);
  recordWatchdogRelease(fakeEntry(b), { dir: b.dir.wd });
  await b.drive(30_000); await flush();
  assert.equal(b.reports.length, 0, 'noch nicht endgültig');
  await b.drive(40_000); await flush();
  assert.equal(b.reports.length, 1);
  assert.equal(b.reports[0].data.state, 'started');
  assert.equal(b.reports[0].data.modeWritten, false);
  assert.match(b.reports[0].data.text, /begonnen.*nicht bekannt/);
});

const reentry = (b) => events(b, 'sungrow_ems_reentry').at(-1);
inBox('T14: passende Rücknahme → „vom Box-Watchdog zurückgenommen“ mit Alter', async (b) => {
  await hangAndRelease(b);
  await b.drive(10_000);
  assert.equal(b.mode(), EMS_MODE.FORCED, 'Wiedereintritt unverändert');
  assert.equal(reentry(b).data.cause, 'watchdog');
  assert.match(reentry(b).data.text, /vom Box-Watchdog zurückgenommen \(DVhub-Lebenszeichen 1\d\d s alt\)/);
  assert.doesNotMatch(reentry(b).data.text, /von selbst/);
});

inBox('T14: nur begonnen → „vermutlich vom Box-Watchdog“', async (b) => {
  await b.drive(30_000);
  b.elapse(1_000);
  recordWatchdogRelease(fakeEntry(b), { dir: b.dir.wd });
  b.image.holding.set(MODE, EMS_MODE.SELF);
  await b.drive(40_000); // der Regler liest den Modus etwa alle 30 s
  assert.equal(reentry(b).data.cause, 'probable');
  assert.match(reentry(b).data.text, /vermutlich vom Box-Watchdog/);
});

for (const [name, over] of [
  ['altes Ereignis (vor DVhubs letzter Bestätigung)', (b) => ({ bootMs: b.c.bootMs - 600_000 })],
  ['andere Verbindung', () => ({ endpointKey: '192.0.2.9:502:1', state: 'done', result: { master: { mode: true } } })],
  ['anderer Systemstart', () => ({ bootId: 'boot-alt', state: 'done', result: { master: { mode: true } } })],
  ['kein Ereignis', null],
]) {
  inBox(`T14: ${name} → „Ursache unbekannt“`, async (b) => {
    await b.drive(30_000);
    b.elapse(1_000);
    if (over) recordWatchdogRelease(fakeEntry(b, over(b)), { dir: b.dir.wd });
    b.image.holding.set(MODE, EMS_MODE.SELF);
    await b.drive(40_000);
    assert.equal(reentry(b).data.cause, 'unknown');
    assert.match(reentry(b).data.text, /Ursache unbekannt/);
  });
}

inBox('T14: eine Rücknahme erklärt nur einen Rückfall; Sperre nennt die Aufteilung, nie „von selbst“', async (b) => {
  await hangAndRelease(b);
  await b.drive(10_000);
  for (let i = 0; i < 15 && events(b, 'sungrow_ems_reentry_rate').length === 0; i += 1) {
    if (b.mode() === EMS_MODE.FORCED) b.image.holding.set(MODE, EMS_MODE.SELF);
    await b.drive(40_000);
  }
  const causes = events(b, 'sungrow_ems_reentry').map((e) => e.data.cause);
  assert.deepEqual(causes.slice(0, 2), ['watchdog', 'unknown']);
  const rate = events(b, 'sungrow_ems_reentry_rate').at(-1);
  assert.ok(rate, 'Sperre gemeldet');
  assert.equal(rate.data.causes.watchdog, 1);
  assert.match(rate.data.text, /1 vom Box-Watchdog, \d+ Ursache unbekannt/);
  assert.doesNotMatch(rate.data.text, /von selbst/);
});

inBox('E7: roter Hinweis mit Uhrzeit und Alter, gelb sobald DVhub Forced wieder bestätigt fährt, nach 24 h weg', async (b) => {
  await hangAndRelease(b);
  // DVhub hängt weiter: nur die Liste wird gelesen (Takt ohne Regeln: Not-Halt-frei, aber Gerät wird nicht geregelt).
  await b.main.ems.tick(); await flush();
  const red = b.warnings.get('sungrow_watchdog_release');
  assert.equal(red?.severity, 'error');
  assert.match(red.message, /um \d\d:\d\d Uhr.*Lebenszeichen 1\d\d s alt/);
  await b.drive(10_000);
  assert.equal(b.mode(), EMS_MODE.FORCED);
  const yellow = b.warnings.get('sungrow_watchdog_release');
  assert.ok(yellow, 'Hinweis bleibt');
  assert.equal(yellow.severity, undefined, 'jetzt gelb');
  b.elapse(23 * 3600_000); await b.main.ems.tick(); await flush();
  assert.ok(b.warnings.has('sungrow_watchdog_release'), 'nach 23 h noch da');
  b.elapse(3600_000); await b.main.ems.tick(); await flush();
  assert.equal(b.warnings.has('sungrow_watchdog_release'), false, 'nach 24 h weg');
});

test('T13: fremd beschreibbare oder fremde Liste zählt nicht', (t) => {
  const dir = fs.mkdtempSync(path.join(process.env.TMPDIR || '/tmp', 'm30-rel-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const data = path.join(dir, 'data'); fs.mkdirSync(data);
  const wd = path.join(dir, 'wd');
  const e = { id: 'a1b2c3d4e5f60718', instance: instanceId(data), at: 1, bootId: 'b', bootMs: 1, endpointKey: 'k', state: 'done' };
  assert.equal(recordWatchdogRelease(e, { dir: wd }), true);
  assert.equal(readWatchdogReleases({ dir: wd, instance: instanceId(data) }).length, 1);
  assert.equal(readWatchdogReleases({ dir: wd, instance: instanceId(data), trustUids: [0] }).length, process.getuid() === 0 ? 1 : 0, 'fremder Besitzer');
  assert.equal(readWatchdogReleases({ dir: wd, instance: 'anders' }).length, 0, 'andere Instanz');
  fs.chmodSync(path.join(wd, 'releases.json'), 0o666);
  assert.equal(readWatchdogReleases({ dir: wd, instance: instanceId(data) }).length, 0, 'fremd beschreibbar');
  const feed = createWatchdogReleaseFeed({ dataDir: data, runDir: dir, dir: wd, report: () => Promise.resolve(true), monoNow: () => 0, boot: () => ({ bootMs: 1, bootId: 'b' }) });
  assert.deepEqual(feed.classify({ endpointKey: 'k' }), { cause: 'unknown' });
});

test('T14: dieselbe Rücknahme wird nur einem Rückfall zugeordnet, auch ohne neue Bestätigung dazwischen', (t) => {
  const dir = fs.mkdtempSync(path.join(process.env.TMPDIR || '/tmp', 'm30-rel-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const data = path.join(dir, 'data'); fs.mkdirSync(data);
  const wd = path.join(dir, 'wd');
  recordWatchdogRelease({ id: 'a1b2c3d4e5f60718', instance: instanceId(data), at: 1, bootId: 'b', bootMs: 5, ageMs: 130_000, endpointKey: 'k', state: 'done', result: { master: { mode: true } } }, { dir: wd });
  const feed = createWatchdogReleaseFeed({ dataDir: data, runDir: dir, dir: wd, report: () => Promise.resolve(true), monoNow: () => 0, boot: () => ({ bootMs: 9, bootId: 'b' }) });
  assert.equal(feed.classify({ endpointKey: 'k', sinceBootMs: 1 }).cause, 'watchdog');
  assert.equal(feed.classify({ endpointKey: 'k', sinceBootMs: 1 }).cause, 'unknown');
});

inBox('E8: Wiedereintritte gehen gedrosselt ans Portal (sofort, dann höchstens alle 15 min, mit Zahl der unterdrückten)', async (b) => {
  await b.drive(30_000);
  const fallBack = async () => {
    const n = events(b, 'sungrow_ems_reentry').length;
    for (let i = 0; i < 5 && events(b, 'sungrow_ems_reentry').length === n; i += 1) {
      if (b.mode() === EMS_MODE.FORCED) b.image.holding.set(MODE, EMS_MODE.SELF);
      await b.drive(40_000);
    }
    return events(b, 'sungrow_ems_reentry').at(-1).data;
  };
  const r1 = await fallBack();
  assert.equal(r1.portal, 1); assert.equal(r1.suppressedBefore, 0);
  const r2 = await fallBack();
  const r3 = await fallBack();
  assert.equal(r2.portal, undefined); assert.equal(r3.portal, undefined);
  assert.equal(r3.count1h, 3, 'Zählung unverändert');
  b.elapse(15 * 60_000);
  const r4 = await fallBack();
  assert.equal(r4.portal, 1);
  assert.equal(r4.suppressedBefore, 2);
});

/** Feed direkt, mit gestellter Laufzeit und Wanduhr; mehrere „Prozesse“ (Neustart) teilen /run. */
function feedRig(t) {
  const dir = fs.mkdtempSync(path.join(process.env.TMPDIR || '/tmp', 'm30-rel-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const data = path.join(dir, 'data'); fs.mkdirSync(data);
  const run = path.join(dir, 'run'); fs.mkdirSync(run);
  const wd = path.join(dir, 'wd');
  const c = { bootMs: 1_000_000, mono: 0 };
  const warnings = new Map();
  const start = (report = () => Promise.resolve(true)) => createWatchdogReleaseFeed({
    dataDir: data, runDir: run, dir: wd, report, monoNow: () => c.mono,
    boot: () => ({ bootMs: c.bootMs, bootId: 'b' }), clock: (at) => new Date(at).toISOString().slice(11, 16),
    setWarning: (id, msg, sev) => { if (msg == null) warnings.delete(id); else warnings.set(id, { message: msg, severity: sev }); },
  });
  const add = (id, over = {}) => recordWatchdogRelease({ id, instance: instanceId(data), at: Date.parse('2026-12-02T21:00:00Z'), bootId: 'b', bootMs: c.bootMs, ageMs: 130_000,
    endpointKey: 'k', state: 'done', result: { master: { mode: true } }, ...over }, { dir: wd });
  const step = async (f, ms = 20_000) => { c.mono += ms; c.bootMs += ms; await f.poll(); };
  return { c, warnings, start, add, step, wd, run, instance: instanceId(data) };
}

test('Codex 6b615a57 P2: nach Neustart von DVhub bleibt der Hinweis (rot bzw. gelb mit altem Termin), vorbei bleibt vorbei', async (t) => {
  const r = feedRig(t);
  r.add('00000000000000a1');
  let f = r.start(); await r.step(f);
  assert.equal(r.warnings.get('sungrow_watchdog_release')?.severity, 'error');
  f = r.start(); await r.step(f); // Neustart, Meldung ist schon quittiert
  assert.equal(r.warnings.get('sungrow_watchdog_release')?.severity, 'error', 'rot bleibt');
  assert.equal(f.status()?.delivered, true);
  assert.ok(f.status()?.at, 'lastRelease nach Neustart');
  f.forcedConfirmed();
  r.c.bootMs += 20 * 3600_000;
  f = r.start(); await r.step(f);
  assert.equal(r.warnings.get('sungrow_watchdog_release')?.severity, undefined, 'gelb nach Neustart');
  r.c.bootMs += 4 * 3600_000;
  await r.step(f);
  assert.equal(r.warnings.has('sungrow_watchdog_release'), false, 'nach 24 h ab Bestätigung weg, nicht ab Neustart');
  f = r.start(); await r.step(f);
  assert.equal(r.warnings.has('sungrow_watchdog_release'), false, 'kommt nach Neustart nicht wieder');
  assert.ok(f.status()?.at, 'Status nennt die Rücknahme weiter');
});

test('Codex 6b615a57 P2: jüngste Rücknahme nach Laufzeit, auch wenn die Wanduhr zurückgesprungen ist', async (t) => {
  const r = feedRig(t);
  r.add('00000000000000b1', { at: Date.parse('2026-12-02T21:00:00Z') });
  const f = r.start(); await r.step(f);
  f.forcedConfirmed();
  await r.step(f, 3600_000);
  assert.equal(r.warnings.get('sungrow_watchdog_release')?.severity, undefined, 'erste ist gelb');
  r.add('00000000000000b2', { at: Date.parse('2026-12-02T20:00:00Z'), ageMs: 140_000 }); // Uhr eine Stunde zurück
  await r.step(f);
  const w = r.warnings.get('sungrow_watchdog_release');
  assert.equal(w?.severity, 'error', 'neue Rücknahme rot');
  assert.match(w.message, /140 s alt/);
  assert.equal(f.status().ageS, 140);
  await r.step(f);
  assert.equal(r.warnings.get('sungrow_watchdog_release')?.severity, 'error', 'bleibt rot nach der Quittung');
});

test('Codex 6b615a57 P2: zwei Rücknahmen ohne Bestätigung dazwischen — nach Bestätigung und 24 h kommt keine rot zurück', async (t) => {
  const r = feedRig(t);
  r.add('00000000000000c1');
  const f = r.start(); await r.step(f);
  await r.step(f, 5 * 60_000);
  r.add('00000000000000c2', { ageMs: 150_000 });
  await r.step(f);
  assert.match(r.warnings.get('sungrow_watchdog_release').message, /150 s alt/);
  f.forcedConfirmed();
  await r.step(f, 25 * 3600_000);
  assert.equal(r.warnings.has('sungrow_watchdog_release'), false);
  const again = r.start(); await r.step(again);
  assert.equal(r.warnings.has('sungrow_watchdog_release'), false, 'auch nach Neustart nicht');
});

inBox('Codex 3266bad8 P2: Schutzstatus wird in jedem Takt aufgefrischt, auch im Not-Halt (Zeitstempel fürs Portal)', async (b) => {
  await b.drive(30_000);
  const g1 = b.main.state.ctrl.sungrowEms.forcedGuard;
  assert.equal(g1.v, 1);
  b.main.state.ctrl.discretionaryWritesPaused = true;
  b.elapse(60_000);
  await b.main.ems.tick();
  const g2 = b.main.state.ctrl.sungrowEms.forcedGuard;
  assert.ok(Date.parse(g2.at) >= Date.parse(g1.at) + 60_000, `${g1.at} → ${g2.at}`);
});

test('Codex 7450ef61 P2: Liste kurz nicht lesbar → Hinweis und letzte Rücknahme bleiben; fehlt sie (Box-Neustart), ist nichts bekannt', async (t) => {
  const r = feedRig(t);
  r.add('00000000000000d1');
  const f = r.start(); await r.step(f);
  assert.equal(r.warnings.get('sungrow_watchdog_release')?.severity, 'error');
  const file = path.join(r.wd, 'releases.json');
  const good = fs.readFileSync(file, 'utf8');
  fs.writeFileSync(file, '{kaputt'); // z. B. halb geschrieben von Hand
  await r.step(f);
  assert.equal(r.warnings.get('sungrow_watchdog_release')?.severity, 'error', 'rot bleibt');
  assert.ok(f.status()?.at, 'letzte Rücknahme bleibt bekannt');
  fs.chmodSync(file, 0o666); fs.writeFileSync(file, good); // fremd beschreibbar → nicht vertrauenswürdig
  await r.step(f);
  assert.equal(r.warnings.get('sungrow_watchdog_release')?.severity, 'error', 'auch bei nicht vertrauenswürdiger Liste');
  fs.rmSync(r.wd, { recursive: true }); // Box-Neustart: /run leer
  await r.step(f);
  assert.equal(r.warnings.has('sungrow_watchdog_release'), false);
  assert.equal(f.status(), null);
});

test('Codex 7450ef61 P2: Quittungen im alten Format (Array) gelten weiter, keine doppelte Meldung', async (t) => {
  const r = feedRig(t);
  r.add('00000000000000e1');
  fs.writeFileSync(path.join(r.run, `release-acks-${r.instance}.json`), JSON.stringify(['00000000000000e1']), { mode: 0o600 });
  const reports = [];
  const f = r.start((e, d) => { reports.push(d.id); return Promise.resolve(true); });
  await r.step(f); await r.step(f, 70_000);
  assert.deepEqual(reports, []);
});

test('Codex b62991d6 P2: gelber Hinweis läuft nach 24 h ab, auch wenn die Liste gerade nicht lesbar ist', async (t) => {
  const r = feedRig(t);
  r.add('00000000000000f1');
  let f = r.start(); await r.step(f);
  f.forcedConfirmed(); await r.step(f);
  assert.equal(r.warnings.get('sungrow_watchdog_release')?.severity, undefined, 'gelb');
  fs.writeFileSync(path.join(r.wd, 'releases.json'), '{kaputt');
  r.c.bootMs += 25 * 3600_000; await r.step(f);
  assert.equal(r.warnings.has('sungrow_watchdog_release'), false, 'nach 24 h weg');
  assert.ok(f.status()?.at, 'letzte Rücknahme bleibt bekannt');
  f = r.start(); await r.step(f);
  assert.equal(r.warnings.has('sungrow_watchdog_release'), false, 'auch nach Neustart (vorbei gespeichert)');
});
