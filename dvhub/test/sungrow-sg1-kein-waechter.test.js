// SG-1 a (Christin 06.12.2026): kein Box-Watchdog mehr außerhalb des Tors. DVhub schreibt kein Lebenszeichen und meldet
// keinen „Forced-Schutz“-Block mehr (das Portal blendet die Zeile dann aus). Der eigene Besitz-Merker bleibt.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createSungrowEms } from '../services/inverter/sungrow.js';
import { compactForcedGuard } from '../services/installer-portal-client.js';
import { loadSungrowConfig, sungrowImage, mockSungrow, sungrowDevice } from './helpers/sungrow-fixture.js';

test('ohne Lebenszeichen-Pfad (Standard seit SG-1): kein forcedGuard im Status, das Portal bekommt nichts', () => {
  const cfg = loadSungrowConfig();
  const state = { victron: { device: sungrowDevice() }, meter: {}, ctrl: {} };
  const ems = createSungrowEms({ state, getCfg: () => cfg, transport: mockSungrow(sungrowImage()) });
  const st = ems.status();
  assert.equal(st.forcedGuard ?? null, null);
  assert.deepEqual(compactForcedGuard(st), {});
});
