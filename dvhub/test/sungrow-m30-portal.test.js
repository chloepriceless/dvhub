// M30 E8 (Entwurf 3.7): Schutz des Sungrow Forced mode im kompakten Portalstatus und im Fehlerweg ans Portal.
import test from 'node:test';
import assert from 'node:assert/strict';

import { buildCompactStatus, compactForcedGuard } from '../services/installer-portal-client.js';
import { AUDIT_ERROR_SQL } from '../services/log-retention.js';

const at = '2026-12-02T21:29:00.000Z';
const guard = {
  v: 1,
  at,
  heartbeat: { dataOk: true, runOk: false, failingSince: at, alarm: true },
  lastRelease: { at, ageS: 130, modeWritten: true, delivered: false },
  lastFallback: { cause: 'watchdog', at },
};
const ctxWith = (manufacturer, sungrowEms) => ({
  getCfg: () => ({ manufacturer }),
  getCachedRuntimeStatusPayload: () => ({ victron: {}, ctrl: { sungrowEms } }),
  state: { ctrl: {} },
});

test('E8: Kompaktstatus trägt sungrowForcedGuard nur bei Sungrow, < 1 KB, ohne Adressen', () => {
  const ems = { forcedGuard: { ...guard, endpointKey: '192.168.1.5:502:1', host: '192.168.1.5' }, owns: true };
  const s = buildCompactStatus(ctxWith('sungrow', ems), Date.parse(at));
  assert.deepEqual(s.sungrowForcedGuard, guard);
  assert.ok(Buffer.byteLength(JSON.stringify(s.sungrowForcedGuard)) < 1024);
  assert.doesNotMatch(JSON.stringify(s.sungrowForcedGuard), /192\.168|endpointKey|host/);
  assert.equal('sungrowForcedGuard' in buildCompactStatus(ctxWith('victron', ems), Date.parse(at)), false);
  assert.equal('sungrowForcedGuard' in buildCompactStatus(ctxWith('sungrow', null), Date.parse(at)), false);
});

test('E8: unbekannte Fassung oder kaputte Felder → nichts bzw. null', () => {
  assert.deepEqual(compactForcedGuard({ forcedGuard: { ...guard, v: 2 } }), {});
  assert.deepEqual(compactForcedGuard({}), {});
  const g = compactForcedGuard({ forcedGuard: { v: 1, heartbeat: { dataOk: 'ja', failingSince: 'gestern' }, lastRelease: { at: 'nie' }, lastFallback: { cause: 'erfunden', at } } }).sungrowForcedGuard;
  assert.deepEqual(g, { v: 1, at: null, heartbeat: { dataOk: null, runOk: null, failingSince: null, alarm: false }, lastRelease: null, lastFallback: null });
});

test('Codex 3266bad8 P2: unbekanntes Alter bleibt null (nicht 0 s)', () => {
  const g = compactForcedGuard({ forcedGuard: { ...guard, lastRelease: { at, ageS: null, modeWritten: true } } }).sungrowForcedGuard;
  assert.equal(g.lastRelease.ageS, null);
});

test('E8/T17: Fehlerfilter — Rücknahme immer, Wiedereintritt nur mit portal = 1, payload NULL → false', () => {
  assert.match(AUDIT_ERROR_SQL, /event_type IN \('sungrow_watchdog_release', 'sungrow_ems_reentry', 'sungrow_ems_reentry_rate'\)\s+AND COALESCE\(payload->>'portal' = '1', false\)/);
  assert.doesNotMatch(AUDIT_ERROR_SQL, /event_type = 'sungrow_watchdog_release'/, 'Rücknahme nicht ohne Portal-Feld');
});
