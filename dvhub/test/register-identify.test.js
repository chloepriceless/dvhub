// Gerätekennung über ein Kennungsregister (identify.kind 'register', 04.12.2026, Gegenprüfung cb4ae2fc P2):
// echter Poller gegen ein Schein-Gerät. Ein passendes Gerät gibt das Schreiben frei, ein fremdes nicht, ein
// Lesefehler lässt das Gerät unerkannt (nächster Versuch nach 60 s). Das Tor selbst prüfen die Profil-Prüfstände.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createRegisterDevice, createPollerRig } from './helpers/fake-modbus-device.js';
import { loadProfile } from './helpers/read-only-profile-rig.js';
import { endpointKeyOf } from '../services/inverter/sungrow.js';

const ascii = (text, words) => Array.from({ length: words }, (_, i) =>
  ((text.charCodeAt(2 * i) || 0) << 8) | (text.charCodeAt(2 * i + 1) || 0));

async function poll(id, dev) {
  const cfg = loadProfile(id).effectiveConfig;
  const { state, poller, logs } = createPollerRig(cfg, dev);
  await poller.requestPoll();
  return { cfg, state, logs };
}

test('Deye HP3: Register 0 = 0x0600 → erkannt, Schreiben frei; Kennung gilt nur für diese Verbindung', async () => {
  const { cfg, state, logs } = await poll('deye-hp3', createRegisterDevice().set(0, 0x0600));
  const d = state.victron.device;
  assert.equal(d.supported, true);
  assert.equal(d.kind, 'register');
  assert.equal(d.idRaw, 0x0600);
  assert.equal(d.endpointKey, endpointKeyOf(cfg.victron));
  assert.ok(logs.some((l) => l.event === 'inverter_identified'));
});

test('Deye HP3-Profil an einem LP1 (Register 0 = 0x0300) → nicht unterstützt, Warnung im Protokoll', async () => {
  const { state, logs } = await poll('deye-hp3', createRegisterDevice().set(0, 0x0300));
  assert.equal(state.victron.device.supported, false);
  const l = logs.find((x) => x.event === 'inverter_not_supported');
  assert.equal(l.level, 'warn');
  assert.match(l.data.text, /0x300/);
});

test('Deye LP1-Profil an einem HV-Dreiphasigen (0x0600) → nicht unterstützt', async () => {
  const { state } = await poll('deye-lp1', createRegisterDevice().set(0, 0x0600));
  assert.equal(state.victron.device.supported, false);
});

test('Huawei: Modell-String „SUN2000-10KTL-M1“ → erkannt; fremder String → nicht unterstützt', async () => {
  const ok = await poll('huawei-sun2000', createRegisterDevice().setWords(30000, ascii('SUN2000-10KTL-M1', 4)));
  assert.equal(ok.state.victron.device.supported, true);
  assert.equal(ok.state.victron.device.idText, 'SUN2000-');
  const bad = await poll('huawei-sun2000', createRegisterDevice().setWords(30000, ascii('SUN5000-XX', 4)));
  assert.equal(bad.state.victron.device.supported, false);
});

test('SolarEdge: Hersteller „SolarEdge “ im Common-Block → erkannt', async () => {
  const { state } = await poll('solaredge-storedge', createRegisterDevice().setWords(40004, ascii('SolarEdge ', 16)));
  assert.equal(state.victron.device.supported, true);
});

test('Kennung nicht lesbar → kein Gerät (kein Schreiben), Fehler im Protokoll', async () => {
  const { state, logs } = await poll('deye-hp3', createRegisterDevice());
  assert.equal(state.victron.device, undefined);
  assert.ok(logs.some((l) => l.event === 'inverter_identify_error'));
});
