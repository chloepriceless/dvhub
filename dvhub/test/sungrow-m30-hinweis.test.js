// M30 T5b (Entwurf 3.6, E7): Hinweise, wenn das Lebenszeichen für den Box-Watchdog nicht geschrieben werden kann.
// Nur Meldungen, nie ein Write ans Gerät. Echter Regler, gestellte Uhren (sungrow-m30-rig.js).
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';

import { box, EMS_MODE } from './helpers/sungrow-m30-rig.js';

const inBox = (name, fn, opts) => test(name, async () => {
  const b = await box(opts);
  try { await fn(b); } finally { await b.close(); }
});
const events = (b, name) => b.logs.filter((l) => l.event === name);

inBox('T5b: /run und Datenordner scheitern → ab 60 s roter Hinweis und Fehlerereignis, alle 15 min wiederholt, danach weg', async (b) => {
  await b.drive(10_000);
  const writes = b.main.transport.writes.length;
  b.fail.set(b.dir.data, 'ENOSPC');
  b.fail.set(b.dir.run, 'ENOSPC');
  await b.drive(55_000);
  assert.equal(b.warnings.get('sungrow_heartbeat'), undefined, 'vor 60 s kein Hinweis');
  await b.drive(10_000);
  const w = b.warnings.get('sungrow_heartbeat');
  assert.equal(w?.severity, 'error', 'roter Hinweis');
  assert.match(w.message, /Box-Watchdog.*seit \d\d:\d\d Uhr/);
  assert.equal(events(b, 'sungrow_ems_heartbeat_write_failed').length, 1);
  assert.equal(events(b, 'sungrow_ems_heartbeat_write_failed')[0].level, 'error');
  await b.drive(14 * 60_000);
  assert.equal(events(b, 'sungrow_ems_heartbeat_write_failed').length, 1, 'höchstens alle 15 min');
  await b.drive(60_000);
  assert.equal(events(b, 'sungrow_ems_heartbeat_write_failed').length, 2, 'nach 15 min wiederholt');
  b.fail.clear();
  await b.drive(10_000);
  assert.equal(b.warnings.has('sungrow_heartbeat'), false, 'Hinweis weg');
  assert.equal(events(b, 'sungrow_ems_heartbeat_write_recovered').length, 1, 'einmal erholt');
  await b.drive(60_000);
  assert.equal(events(b, 'sungrow_ems_heartbeat_write_recovered').length, 1);
  assert.equal(b.main.transport.writes.slice(writes).every((x) => x.address !== 13049), true, 'kein Moduswechsel durch die Meldungen');
  assert.equal(b.mode(), EMS_MODE.FORCED);
});

inBox('T5b: nur der Datenordner scheitert → kein Hinweis und kein Fehlerereignis (Lebenszeichen in /run lebt)', async (b) => {
  await b.drive(10_000);
  b.fail.set(b.dir.data, 'ENOSPC');
  await b.drive(20 * 60_000);
  assert.equal(b.warnings.has('sungrow_heartbeat'), false);
  assert.equal(events(b, 'sungrow_ems_heartbeat_write_failed').length, 0);
  assert.equal(events(b, 'sungrow_ems_heartbeat_file_error').length, 1, 'wie bisher einmal die Warnung zur Datei');
});

inBox('T5b: nur /run scheitert → kein roter Hinweis, aber höchstens alle 15 min ein …_run_error', async (b) => {
  await b.drive(10_000);
  b.fail.set(b.dir.run, 'EACCES');
  await b.drive(20 * 60_000);
  assert.equal(b.warnings.has('sungrow_heartbeat'), false);
  assert.equal(events(b, 'sungrow_ems_heartbeat_write_failed').length, 0);
  assert.equal(events(b, 'sungrow_ems_heartbeat_run_error').length, 2, 'sofort und nach 15 min');
});

inBox('T5b: ohne eingerichteten Watchdog und ohne Ordner in /run → kein …_run_error (Codex f8660806 P2)', async (b) => {
  b.watchdogInstalled = false;
  fs.rmSync(b.dir.run, { recursive: true });
  await b.drive(20 * 60_000);
  assert.equal(events(b, 'sungrow_ems_heartbeat_run_error').length, 0);
  assert.equal(b.warnings.has('sungrow_heartbeat'), false);
});

inBox('T5b: ohne eingerichteten Watchdog (Docker, LXC, Opt-out) kein Hinweis', async (b) => {
  b.watchdogInstalled = false;
  await b.drive(10_000);
  b.fail.set(b.dir.data, 'ENOSPC');
  b.fail.set(b.dir.run, 'ENOSPC');
  await b.drive(5 * 60_000);
  assert.equal(b.warnings.has('sungrow_heartbeat'), false);
  assert.equal(events(b, 'sungrow_ems_heartbeat_write_failed').length, 0);
});

inBox('T5b: Ende des Forced-Besitzes nimmt den Hinweis weg', async (b) => {
  await b.drive(10_000);
  b.fail.set(b.dir.data, 'ENOSPC');
  b.fail.set(b.dir.run, 'ENOSPC');
  await b.drive(90_000);
  assert.equal(b.warnings.has('sungrow_heartbeat'), true);
  await b.main.ems.releaseControl('shutdown');
  assert.equal(b.warnings.has('sungrow_heartbeat'), false);
});
