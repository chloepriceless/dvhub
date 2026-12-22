// AlphaESS SMILE (SMILE5/B3/G3) — mitgeliefertes Nur-Lese-Profil hersteller/alphaess-smile.json.
// Echter Ladeweg (loadConfigFile), echter Poller gegen ein Schein-Gerät (Unit 85, FC 3, High-Wort zuerst), echter
// Evaluator für die Schreibwege, echtes Hersteller-Dropdown.
// Register: AlphaESS Modbus-Protokoll V1.17 [SPEC] (SoC 0x102, Akku 0x126 „−: Charge, +: Discharge“, PV 0x41F/0x423/
// 0x427, Grenzen 0x12C/0x12D) und die neuere Registerliste bzw. evcc alpha-ess-smile.yaml [COMM] (Netz 0x21 int32).
import test from 'node:test';
import assert from 'node:assert/strict';

import { createRegisterDevice, createPollerRig } from './helpers/fake-modbus-device.js';
import { createModbusTransport, modbusPacingFromConfig, modbusFramingFromConfig, normalizeModbusPacing } from '../transport-modbus.js';
import { installFakeModbusSockets, advance, flush, enableFakeClock, disableFakeClock } from './helpers/fake-modbus-socket.js';
import {
  TEST_HOST, readShippedProfile, setupProfile, loadProfile, dropdown, readSet,
} from './helpers/read-only-profile-rig.js';
import { registerCurtailmentTests } from './helpers/curtailment-profile-rig.js';

const ID = 'alphaess-smile';
const UNIT = 85;
const PV = [0x41f, 0x423, 0x427];

// Rohbild: Netz S32 1 W (+ = Bezug), SoC 0,1 %, Akku S16 1 W (− = Laden), PV je U32 1 W, Grenzen U16 1 W.
function device({ meter = -900, soc = 655, battery = -1800, pv = [2500, 2000, 0], maxCharge = 5000, maxDischarge = 4600 } = {}) {
  const dev = createRegisterDevice({ defaultUnitId: UNIT })
    .set32(0x21, meter)
    .set(0x102, soc)
    .set(0x126, battery)
    .set(0x12c, maxCharge)
    .set(0x12d, maxDischarge);
  PV.forEach((a, i) => dev.set32(a, pv[i]));
  return dev;
}

function effective() {
  return loadProfile(ID).effectiveConfig;
}

// --- Profil -----------------------------------------------------------------------------------------------------

// Prüf-Lesezugriff der Gerätekennung (identify, 05.12.2026).
const ID_READ = '3:85:1052x1';

test('Laden: gültig, Modbus TCP 502, Unit 85, Zähler als int32-Punkt 0x21 ohne fremde Phasen', () => {
  const loaded = loadProfile(ID);
  assert.equal(loaded.valid, true);
  assert.equal(loaded.manufacturerProfileError, null);
  assert.equal(loaded.persistedConfig.manufacturer, ID);
  const cfg = loaded.effectiveConfig;
  assert.equal(cfg.writeSafety, undefined);
  assert.deepEqual([cfg.victron.transport, cfg.victron.port, cfg.victron.unitId], ['modbus', 502, UNIT]);
  assert.deepEqual(
    [cfg.meter.layout, cfg.meter.fc, cfg.meter.address, cfg.meter.readType, cfg.meter.sign, cfg.meter.phases],
    ['point', 3, 0x21, 'int32', undefined, undefined]
  );
  assert.equal(cfg.meter.unitId, UNIT);
  assert.deepEqual(Object.keys(cfg.points).sort(),
    ['batteryPowerW', 'deviceMaxChargeW', 'deviceMaxDischargeW', 'pvPowerW', 'selfConsumptionW', 'soc']);
  for (const p of Object.values(cfg.points)) {
    if (!p.enabled) continue;
    assert.equal(p.fc, 3, 'AlphaESS: Holding-Register');
    assert.equal(p.host, TEST_HOST);
    assert.equal(p.unitId, UNIT);
  }
  assert.deepEqual(cfg.points.pvPowerW.combine.map((t) => t.address), PV, 'nur PV1–PV3 (in V1.17 und neu gleich)');
  assert.equal(cfg.points.selfConsumptionW.enabled, false);
  assert.equal(cfg.points.selfConsumptionW.derive, 'energy_balance');
  // Gerätekennung bzw. Plausibilitätsprüfung (05.12.2026): ohne sie schreibt DVhub nichts.
  const { _comment: idDoc, ...idc } = cfg.identify;
  assert.deepEqual(idc, { kind: 'register', requiredForWrites: true, fc: 3, address: 1052, scale: 0.01, range: [[47, 53], [57, 63]] });
  assert.match(idDoc, /schreibt DVhub nichts|schreibt bis dahin nichts/);
});

// --- Dekodieren über den echten Poller ------------------------------------------------------------------------------

test('Poller (Tag): Einspeisung (0x21 negativ) → Netz negativ, 0x126 negativ → Laden positiv, PV = 3 MPPT', async () => {
  const cfg = effective();
  const dev = device();
  const { state, poller } = createPollerRig(cfg, dev);
  await poller.requestPoll();

  assert.deepEqual(state.victron.errors, {}, 'jede Lesung trifft ein Register des Bildes');
  assert.equal(state.meter.ok, true, state.meter.error);
  assert.equal(state.meter.grid_total_w, -900, '0x21 −900 = Einspeisung, DVhub-Konvention ohne Drehung');
  assert.deepEqual([state.meter.grid_l1_w, state.meter.grid_l2_w, state.meter.grid_l3_w], [null, null, null]);
  assert.equal(state.victron.gridExportW, 900);
  assert.equal(state.victron.soc, 65.5);
  assert.equal(state.victron.batteryPowerW, 1800, '0x126 −1800 („−: Charge“) → DVhub +1800 Laden');
  assert.equal(state.victron.batteryChargeW, 1800);
  assert.equal(state.victron.pvPowerW, 4500, '2500 + 2000 + 0');
  // 4500 PV + 0 Bezug − 900 Einspeisung − 1800 Laden
  assert.equal(state.victron.selfConsumptionW, 1800);
  assert.equal(state.victron.selfConsumptionDerived, true);
  assert.equal(state.victron.deviceMaxChargeW, 5000);
  assert.equal(state.victron.deviceMaxDischargeW, 4600);

  // Gelesen werden genau die Profilregister — kein V1.17-Netzregister 0x06, kein PV4–6, kein Victron-Register.
  assert.deepEqual(readSet(dev.requests), [ID_READ, 
    `3:${UNIT}:1055x2`, `3:${UNIT}:1059x2`, `3:${UNIT}:1063x2`,
    `3:${UNIT}:258x1`, `3:${UNIT}:294x1`, `3:${UNIT}:300x1`, `3:${UNIT}:301x1`, `3:${UNIT}:33x2`,
  ].sort());
  assert.ok(dev.requests.every((r) => r.host === TEST_HOST && r.port === 502));
  assert.equal(dev.requests.length, 9, 'ein Takt: 6 Messwerte + 2 Grenzen + Prüfregister 0x041C — ohne Abstand (E7 fehlt)');
  assert.deepEqual(dev.writes, []);
});

test('Poller (Nacht, zweiter Takt): Bezug (0x21 positiv) → Netz positiv, Entladen negativ, Last folgt', async () => {
  const cfg = effective();
  const dev = device();
  const { state, poller } = createPollerRig(cfg, dev);
  await poller.requestPoll();
  assert.equal(state.victron.selfConsumptionW, 1800);

  dev.set32(0x21, 450).set(0x102, 312).set(0x126, 1300);
  PV.forEach((a) => dev.set32(a, 0));
  await poller.requestPoll();
  assert.equal(state.meter.grid_total_w, 450);
  assert.equal(state.victron.gridImportW, 450);
  assert.equal(state.victron.batteryPowerW, -1300);
  assert.equal(state.victron.batteryDischargeW, 1300);
  assert.equal(state.victron.soc, 31.2);
  assert.equal(state.victron.pvPowerW, 0);
  // 0 PV + 450 Bezug + 1300 Entladen (E6: folgt jedem Takt)
  assert.equal(state.victron.selfConsumptionW, 1750);
  for (const a of [0x12c, 0x12d]) assert.equal(dev.requests.filter((r) => r.address === a).length, 1, 'Grenzen nur einmal je Minute');
});

test('Poller: Gerät mit alter V1.17-Belegung (kein 0x21) → Zählerfehler, keine erfundene Hauslast', async () => {
  const cfg = effective();
  const dev = createRegisterDevice({ defaultUnitId: UNIT })
    .set32(0x06, -900) // V1.17: Summe an 0x0006 — das Profil liest es bewusst nicht
    .set(0x102, 500).set(0x126, 0).set(0x12c, 5000).set(0x12d, 5000);
  PV.forEach((a) => dev.set32(a, 1000));
  const { state, poller } = createPollerRig(cfg, dev);
  await poller.requestPoll();
  assert.equal(state.meter.ok, false);
  assert.match(state.meter.error, /exception 2/);
  assert.equal(state.victron.pvPowerW, 3000, 'PV1–3 liegen in beiden Fassungen gleich');
  assert.equal(state.victron.selfConsumptionW ?? null, null, 'ohne Netz keine Bilanz');
  assert.ok(!dev.requests.some((r) => r.address === 0x06));
});

test('Poller: „kein Wert“ (SoC 0xFFFF, Akku 0x8000, PV-String 0xFFFFFFFF) → leer statt Extremwert', async () => {
  const cfg = effective();
  const dev = device();
  dev.set(0x102, 0xffff).set(0x126, 0x8000).setWords(0x427, [0xffff, 0xffff]);
  const { state, poller } = createPollerRig(cfg, dev);
  await poller.requestPoll();
  assert.equal(state.victron.soc, null);
  assert.equal(state.victron.batteryPowerW, null);
  assert.equal(state.victron.pvPowerW, null, 'ein String ohne Wert macht die Summe unbekannt');
  assert.equal(state.victron.selfConsumptionW ?? null, null);
  assert.equal(state.meter.ok, true, 'Netz bleibt gültig');

  const second = device();
  second.setWords(0x21, [0x7fff, 0xffff]);
  const r2 = createPollerRig(effective(), second);
  await r2.poller.requestPoll();
  assert.equal(r2.state.meter.ok, false, 'Netz 0x7FFFFFFF ist kein Bezug von 2,1 GW');
  assert.match(r2.state.meter.error, /keinen Gesamtwert/);
});

// --- Beta-Gate -------------------------------------------------------------------------------------------------

test('Dropdown: im Stable-Kanal ausgeblendet, im Bleeding-Edge-Kanal sichtbar, aktiv immer sichtbar', () => {
  const configPath = setupProfile(ID);
  const values = (list) => list.map((o) => o.value);
  assert.ok(!values(dropdown(configPath, 'stable')).includes(ID), 'stable: ausgeblendet');
  const dev = dropdown(configPath, 'dev').find((o) => o.value === ID);
  assert.ok(dev, 'dev: sichtbar');
  assert.equal(dev.beta, true);
  assert.match(dev.label, /AlphaESS SMILE.*Anzeige, Abregelung, Akku/);
  assert.ok(values(dropdown(configPath, 'stable', ID)).includes(ID), 'aktives Profil fällt nie aus der Liste');
});

// --- E7: Abstand zwischen den Anfragen ------------------------------------------------------------------------------

// AlphaESS „Instruction interval > 300 ms“ [SPEC V1.17]; DVhub hält wie bei Solis 400 ms ab Antwortende. Echter
// Transport mit Taktung aus der wirksamen Config, falsche Uhr.
test('E7: 400 ms ab Antwortende zwischen zwei Anfragen, kein Registerdeckel, Poll-Takt bleibt beim Betreiber', async () => {
  const cfg = effective();
  assert.deepEqual(normalizeModbusPacing(cfg.victron.requestPacing), { minRequestGapMs: 400, connectDelayMs: 0, maxRegistersPerRequest: 0 });
  assert.equal(cfg.victron.requestPacing.minPollIntervalMs, undefined);
  enableFakeClock();
  const sockets = installFakeModbusSockets();
  const transport = createModbusTransport({ pacingFor: modbusPacingFromConfig(() => cfg) });
  const { poller } = createPollerRig(cfg, transport);
  try {
    const p = poller.requestPoll();
    await advance(10000, 10);
    await p;
    const gaps = sockets.wire.slice(1).map((f, i) => f.t - sockets.wire[i].t);
    assert.ok(sockets.wire.length >= 6, `ein ganzer Takt (${sockets.wire.length} Anfragen)`);
    assert.ok(gaps.every((g) => g >= 400), `nie unter 400 ms: ${gaps}`);
    assert.ok(sockets.wire.every((f) => f.fc === 3 && f.quantity <= 2), JSON.stringify(sockets.wire));
  } finally {
    await transport.destroy();
    await flush();
    sockets.restore();
    disableFakeClock();
  }
});

// --- E12: EMS AL200… (nur RS485) über ein transparentes Gateway ----------------------------------------------------

// Das ausgelieferte Profil bleibt Modbus TCP (AL701…). Wer ein AL200… über einen RS485-Wandler im Durchreiche-Modus
// anbindet, trägt im Profil `victron.framing: "rtu-over-tcp"` und den Port des Wandlers ein (so steht es im _doc und in
// der Anleitung). Echter Ladeweg mit dieser Änderung, echter Poller, echter Transport gegen ein Schein-Gateway mit
// RTU-Rahmen, falsche Uhr: dieselben Werte wie über Modbus TCP, jede Anfrage ein RTU-Rahmen an Unit 85, 400 ms Abstand.
test('E12: AL200… über transparentes Gateway — mit victron.framing liest der echte Poller über RTU-Rahmen dieselben Werte', async () => {
  const raw = readShippedProfile(ID);
  assert.equal(raw.victron.framing, undefined, 'das ausgelieferte Profil bleibt Modbus TCP');
  const doc = raw._doc.join('\n');
  assert.match(doc, /AL200/);
  assert.match(doc, /"framing": "rtu-over-tcp"/, '_doc zeigt die Einstellung');
  const GATEWAY_PORT = 4196;
  const cfg = loadProfile(ID, { editProfile: (p) => { p.victron.framing = 'rtu-over-tcp'; p.victron.port = GATEWAY_PORT; } }).effectiveConfig;
  assert.deepEqual([cfg.victron.framing, cfg.victron.port, cfg.victron.unitId], ['rtu-over-tcp', GATEWAY_PORT, UNIT]);
  enableFakeClock();
  const sockets = installFakeModbusSockets({ framing: 'rtu' });
  sockets.set32(UNIT, 0x21, -900).set(UNIT, 0x102, 655).set(UNIT, 0x126, -1800).set(UNIT, 0x12c, 5000).set(UNIT, 0x12d, 4600);
  PV.forEach((a, i) => sockets.set32(UNIT, a, [2500, 2000, 0][i]));
  const transport = createModbusTransport({ pacingFor: modbusPacingFromConfig(() => cfg), framingFor: modbusFramingFromConfig(() => cfg) });
  const { state, poller } = createPollerRig(cfg, transport);
  try {
    const p = poller.requestPoll();
    await advance(10000, 10);
    await p;
    assert.deepEqual(state.victron.errors, {});
    assert.equal(state.meter.ok, true, state.meter.error);
    assert.equal(state.meter.grid_total_w, -900);
    assert.equal(state.victron.soc, 65.5);
    assert.equal(state.victron.batteryPowerW, 1800);
    assert.equal(state.victron.pvPowerW, 4500);
    assert.equal(state.victron.selfConsumptionW, 1800);
    assert.equal(state.victron.deviceMaxChargeW, 5000);
    assert.equal(sockets.wire.length, 9, 'ein ganzer Takt (8 + Prüfregister 0x041C)');
    assert.ok(sockets.wire.every((f) => f.unitId === UNIT && f.fc === 3 && !f.badCrc), JSON.stringify(sockets.wire));
    assert.ok(sockets.bytes.every((b) => b.port === GATEWAY_PORT && b.host === TEST_HOST && b.hex.length === 16 && b.hex.startsWith('5503')),
      'jede Anfrage ein 8-Byte-RTU-Rahmen an Unit 85 (0x55), kein MBAP-Kopf');
    const gaps = sockets.wire.slice(1).map((f, i) => f.t - sockets.wire[i].t);
    assert.ok(gaps.every((g) => g >= 400), `E7-Abstand gilt auch über RTU: ${gaps}`);
  } finally {
    await transport.destroy();
    await flush();
    sockets.restore();
    disableFakeClock();
  }
});

// --- Abregelung (Beta, 04.12.2026): sichern → sperren → genau zurückstellen; Akku-Steuerung eigener Test -----------------
registerCurtailmentTests({
  id: ID, flag: 'feedExcessDcPv', fc: 6, labelVendor: /AlphaESS/,
  actuator: { name: 'alphaess-smile', registers: [0x0880, 0x0881, 0x0882, 0x0885, 0x0886, 0x0887, 0x0888] },
  customer: { feedGridPct: 70 },
  block: { feedGridPct: 0 },
});
