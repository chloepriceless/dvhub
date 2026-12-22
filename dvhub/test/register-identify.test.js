// Gerätekennung über ein Kennungsregister (identify.kind 'register', 04.12.2026, Gegenprüfung cb4ae2fc P2):
// echter Poller gegen ein Schein-Gerät. Ein passendes Gerät gibt das Schreiben frei, ein fremdes nicht, ein
// Lesefehler lässt das Gerät unerkannt (nächster Versuch nach 60 s). Das Tor selbst prüfen die Profil-Prüfstände.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createRegisterDevice, createPollerRig } from './helpers/fake-modbus-device.js';
import { loadProfile } from './helpers/read-only-profile-rig.js';
import { endpointKeyOf } from '../services/inverter/sungrow.js';
import { performance } from 'node:perf_hooks';
import { registerIdentifyKey, deviceMatchesIdentify, evaluateIdentify } from '../services/inverter/register-identify.js';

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

test('Profilwechsel bei gleicher Adresse (HP3 → LP1): neu erkennen, die alte Erkennung gilt nicht (Codex 53531634 P1)', async () => {
  const cfg = loadProfile('deye-hp3').effectiveConfig;
  const dev = createRegisterDevice().set(0, 0x0600);
  const { state, poller } = createPollerRig(cfg, dev);
  await poller.requestPoll();
  assert.equal(state.victron.device.supported, true);
  const lp1 = loadProfile('deye-lp1').effectiveConfig;
  assert.equal(endpointKeyOf(lp1.victron), endpointKeyOf(cfg.victron), 'gleiche Verbindung');
  for (const k of Object.keys(cfg)) delete cfg[k];
  Object.assign(cfg, lp1);
  await poller.requestPoll();
  assert.equal(state.victron.device.supported, false, 'HV-Deye (0x0600) passt nicht zum LP1-Profil');
  assert.equal(state.victron.device.identifyKey, registerIdentifyKey(lp1));
});

test('deviceMatchesIdentify: Kennung nur für dasselbe Profil, Sungrow nie mit einer Register-Erkennung', () => {
  const hp3 = loadProfile('deye-hp3').effectiveConfig;
  const lp1 = loadProfile('deye-lp1').effectiveConfig;
  const dev = { kind: 'register', identifyKey: registerIdentifyKey(hp3) };
  assert.equal(deviceMatchesIdentify(hp3, dev), true);
  assert.equal(deviceMatchesIdentify(lp1, dev), false);
  assert.equal(deviceMatchesIdentify({ identify: { kind: 'sungrow' } }, dev), false);
  assert.equal(deviceMatchesIdentify({ identify: { kind: 'sungrow' } }, { vendor: 'sungrow' }), true);
});

// ── Plausibilitätsprüfung nach Plexlog-Art (05.12.2026) für Hersteller ohne eigenes Kennungsregister ──

test('evaluateIdentify: Text enthält (Groß/Klein, Leerzeichen, vertauschte Bytes egal); fremder Text endgültig', () => {
  const idc = { asciiContains: 'SOLAX' };
  assert.equal(evaluateIdentify(idc, ascii('  SolaX Power ', 7)).supported, true);
  const swappedSolax = ascii('SolaX', 3).map((w) => ((w & 0xff) << 8) | (w >> 8));
  assert.equal(evaluateIdentify(idc, swappedSolax).supported, true, 'Bytes je Register vertauscht');
  const r = evaluateIdentify(idc, ascii('GROWATT', 7));
  assert.deepEqual([r.supported, r.retry], [false, false]);
  assert.equal(evaluateIdentify({ asciiContains: ['PIKO', 'PLENTICORE'] }, ascii('PLENTICORE plus', 8)).supported, true);
});

test('evaluateIdentify: Wert im Fenster (Netzfrequenz); 0 Hz heißt „später neu lesen“', () => {
  const idc = { scale: 0.01, range: [[47, 53], [57, 63]] };
  assert.equal(evaluateIdentify(idc, [5003]).supported, true);
  assert.equal(evaluateIdentify(idc, [5999]).supported, true, '60-Hz-Netz');
  assert.equal(evaluateIdentify(idc, [5003]).idText, '50.03');
  for (const raw of [0, 4699, 5301, 12345, 65535]) {
    const r = evaluateIdentify(idc, [raw]);
    assert.deepEqual([raw, r.supported, r.retry], [raw, false, true]);
  }
});

// Echtes Gerätebild je Hersteller: das passende Profil erkennt es, mit dem Prüfwert, den das Gerät dort liefert.
const IMAGES = {
  'solax-g4': (d) => d.setWords(7, ascii('SolaX', 7)),
  'goodwe-et': (d) => d.setWords(35011, ascii('GW10K-ET', 5), { unitId: 247 }),
  'kostal-plenticore': (d) => d.setWords(535, ascii('KOSTAL', 16), { unitId: 71 }),
  'growatt-sph': (d) => d.set(37, 4998, { fc: 4 }),
  solis: (d) => d.set(33094, 5001, { fc: 4 }),
  sofar: (d) => d.set(1156, 5000),
  'alphaess-smile': (d) => d.set(1052, 4999, { unitId: 85 }),
};

for (const [id, fill] of Object.entries(IMAGES)) {
  test(`${id}: passendes Gerät → erkannt, Schreiben frei`, async () => {
    const { state, logs } = await poll(id, fill(createRegisterDevice()));
    assert.equal(state.victron.device?.supported, true, JSON.stringify(state.victron.device));
    assert.ok(logs.some((l) => l.event === 'inverter_identified'));
  });
}

test('Profil am falschen Gerät (SolaX-Profil an einem Growatt, Kostal-Profil an einem SolaX) → nicht unterstützt', async () => {
  const solaxAnGrowatt = await poll('solax-g4', createRegisterDevice().setWords(7, ascii('PV Inverter', 7)));
  assert.equal(solaxAnGrowatt.state.victron.device.supported, false);
  const kostalAnSolax = await poll('kostal-plenticore', createRegisterDevice({ defaultUnitId: 71 }).setWords(535, ascii('', 16)));
  assert.equal(kostalAnSolax.state.victron.device.supported, false);
});

test('Growatt im Stillstand (0 Hz): nicht frei, EINE Warnung, nach 60 s neu lesen → erkannt', async (t) => {
  let now = 1_000_000;
  t.mock.method(performance, 'now', () => now);
  const cfg = loadProfile('growatt-sph').effectiveConfig;
  const dev = createRegisterDevice().set(37, 0, { fc: 4 });
  const { state, poller, logs } = createPollerRig(cfg, dev);
  await poller.requestPoll();
  assert.deepEqual([state.victron.device.supported, state.victron.device.retry], [false, true]);
  const reads37 = () => dev.requests.filter((r) => r.fc === 4 && r.address === 37).length;
  assert.equal(reads37(), 1);
  now += 30_000; await poller.requestPoll();
  assert.equal(reads37(), 1, 'innerhalb von 60 s nicht neu lesen');
  now += 31_000; await poller.requestPoll();
  assert.equal(reads37(), 2, 'nach 60 s neu lesen');
  assert.equal(logs.filter((l) => l.event === 'inverter_not_supported').length, 1, 'nur einmal warnen');
  dev.set(37, 5002, { fc: 4 });
  now += 61_000; await poller.requestPoll();
  assert.equal(state.victron.device.supported, true);
  assert.ok(logs.some((l) => l.event === 'inverter_identified'));
  now += 61_000; await poller.requestPoll();
  assert.equal(reads37(), 3, 'einmal erkannt: kein weiteres Lesen');
});

test('Nur der Faktor (scale) ändert sich beim Neuladen → neu prüfen, alte Freigabe gilt nicht (Codex 3d2a21a0 P2)', async (t) => {
  let now = 1_000_000;
  t.mock.method(performance, 'now', () => now);
  const cfg = loadProfile('growatt-sph').effectiveConfig;
  const dev = createRegisterDevice().set(37, 5000, { fc: 4 });
  const { state, poller } = createPollerRig(cfg, dev);
  await poller.requestPoll();
  assert.equal(state.victron.device.supported, true, '5000 × 0,01 = 50 Hz');
  cfg.identify = { ...cfg.identify, scale: 0.1 };
  now += 61_000; await poller.requestPoll();
  assert.equal(state.victron.device.supported, false, '5000 × 0,1 = 500 Hz passt nicht');
  assert.equal(deviceMatchesIdentify(cfg, state.victron.device), true);
});
