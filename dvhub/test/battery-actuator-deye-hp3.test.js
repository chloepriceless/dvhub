// Akku-Aktuator Deye HP3 (Remote mode 1100 ff., Deye V105) am echten Modbus-TCP-Transport, echten Schreibtor und
// mitgelieferten Profil. Das Gerät ist ein Modell: im Remote mode (1100 = 1, Akku-Seite 1104 = 1, Leistung 1105 = 2)
// gibt der Akku 1109 × 0,1 % der Nennleistung ab (+ = Entladen), sonst regelt das Gerät selbst auf 0 W am Netz.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createDeyeHp3Actuator, deyeBatteryPowerWord } from '../services/inverter/actuators/deye-hp3.js';
import { getBatteryActuatorFactory } from '../services/inverter/battery-actuators.js';
import { startModbusDevice, imageOf, buildActuatorRig, runTicks, w16, s16 } from './helpers/battery-actuator-rig.js';

const RATED_W = 10000; // Register 20/21 in 0,1 W

function deyeImage({ type = 0x0600, remote = 0, soc = 60 } = {}) {
  const r = RATED_W * 10;
  return imageOf({
    holding: {
      0: type, 20: r & 0xffff, 21: Math.floor(r / 65536),
      142: 2, 108: 100, 109: 100, 141: 0, // Kundeneinstellungen (Work mode Zero-Export-to-CT, Ströme)
      1100: remote, 1101: 0xffff, 1104: 0xffff, 1105: 0xffff, 1106: 0xffff, 1107: 0xffff, 1108: 0xffff, 1109: 0xffff,
      588: soc, 590: 0, 622: 0, 623: 0, 624: 0, 653: 0, 672: 0, 673: 0, 674: 0, 675: 0,
    },
  });
}

// Physik: Last L, PV P; Akku-Abgabe B (+ = Entladen). Netz = L − P − B (+ = Bezug), Register wie im Profil.
function deyeModel(world) {
  return (dev) => {
    const h = dev.image.holding;
    const remote = h.get(1100) === 1 && h.get(1104) === 1 && h.get(1105) === 2;
    const B = remote ? (s16(h.get(1109)) / 1000) * RATED_W : Math.max(0, world.load - world.pv); // ohne Fernsteuerung: Eigenverbrauch
    const grid = world.load - world.pv - B;
    const third = Math.round(grid / 3);
    h.set(622, w16(third)); h.set(623, w16(third)); h.set(624, w16(grid - 2 * third));
    h.set(590, w16(Math.round(B / 10)));
    h.set(653, w16(world.load));
    h.set(672, w16(Math.round(world.pv / 10)));
    h.set(588, world.soc);
    world.batteryOutW = B;
    world.gridW = grid;
  };
}

async function setup({ image = deyeImage(), world = { load: 2000, pv: 500, soc: 60 }, cfgOver = {} } = {}) {
  const model = deyeModel(world);
  const dev = await startModbusDevice(image, { model });
  model(dev);
  dev.recompute = () => model(dev);
  const rig = buildActuatorRig({
    profile: 'deye-hp3', name: 'deye-hp3', dev,
    cfgOver: { optimizer: { maxChargeW: 8000, maxDischargeW: 8000, hardFloorSocPct: 10 }, ...cfgOver },
  });
  await rig.poll();
  const done = async () => { await rig.transport.destroy(); await dev.close(); };
  return { dev, rig, world, done };
}

test('deye-hp3 ist im Verzeichnis angemeldet', () => {
  assert.equal(getBatteryActuatorFactory('deye-hp3'), createDeyeHp3Actuator);
});

test('deye-hp3: Netz-Sollwert — Eintritt per FC 16 in fester Reihenfolge, Regelung erreicht den Sollwert am Gerätezähler', async () => {
  const { dev, rig, world, done } = await setup();
  try {
    const r = await rig.actuator.applySetpoint('gridSetpointW', -3000, 'eos');
    assert.equal(r.ok, true, JSON.stringify(r));
    // Eintritt: Watchdog, Betriebsart (Akku-Seite, Leistung), Leistung, Remote mode an — alles FC 16.
    assert.deepEqual(dev.writes.map((w) => [w.fc, w.address]), [[16, 1101], [16, 1104], [16, 1109], [16, 1100]]);
    assert.deepEqual(dev.writes[0].words, [60]);
    assert.deepEqual(dev.writes[1].words, [1, 2]);
    assert.deepEqual(dev.writes[3].words, [1]);
    // Jeder Write ging durch das Tor am Gerät battery-deye-hp3, keiner vorbei.
    const delivered = rig.events.filter((e) => e.target.device === 'battery-deye-hp3' && !String(e.outcome).startsWith('blocked'));
    assert.equal(delivered.length, dev.writes.length);
    for (let i = 0; i < 12; i += 1) { dev.recompute(); await runTicks(rig, 1, { stepMs: 10000, setpointW: -3000 }); }
    dev.recompute();
    assert.ok(Math.abs(world.gridW - -3000) <= 150, `Netz ${world.gridW} W, Soll −3000 W`);
    assert.ok(world.batteryOutW > 0, 'Akku entlädt');
    // Kundeneinstellungen unberührt (H-8): nur Remote-Register beschrieben.
    for (const w of dev.writes) assert.ok([1100, 1101, 1104, 1109].includes(w.address), `Write auf ${w.address}`);
    assert.equal(dev.image.holding.get(142), 2);
  } finally { await done(); }
});

test('deye-hp3: Vorzeichen 1109 — Laden negativ, Entladen positiv, 0,1 % der Nennleistung; batteryPowerSign kehrt um', () => {
  assert.equal(deyeBatteryPowerWord(-2500, 10000), 250); // 2,5 kW entladen → +25,0 %
  assert.equal(deyeBatteryPowerWord(4000, 10000), -400); // 4 kW laden → −40,0 %
  assert.equal(deyeBatteryPowerWord(4000, 10000, -1), 400);
  assert.equal(deyeBatteryPowerWord(-50000, 10000), 1000, 'nie über 100 %');
  assert.throws(() => deyeBatteryPowerWord(100, 0), /rated/);
});

test('deye-hp3: Freigabe schreibt nur Remote mode aus (1100 = 0), Gerät regelt wieder selbst', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 2500, 'eos');
    assert.equal(rig.actuator.status().owns, true);
    dev.writes.length = 0;
    const r = await rig.actuator.release('manual');
    assert.equal(r.ok, true);
    assert.deepEqual(dev.writes, [{ fc: 16, address: 1100, words: [0] }]);
    assert.equal(rig.actuator.status().owns, false);
    // Kein Sollwert mehr → kein weiterer Write.
    dev.writes.length = 0;
    await runTicks(rig, 5, { stepMs: 10000 });
    assert.deepEqual(dev.writes, []);
  } finally { await done(); }
});

test('deye-hp3: fremde Fernsteuerung (1100 = 1 vor DVhub) oder falscher Gerätetyp → kein einziger Write', async () => {
  for (const image of [deyeImage({ remote: 1 }), deyeImage({ type: 0x0500 }), deyeImage({ type: 0x0300 })]) {
    const { dev, rig, done } = await setup({ image });
    try {
      const r = await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
      assert.equal(r.ok, false);
      assert.equal(r.refused && r.deferred, true, JSON.stringify(r));
      await runTicks(rig, 3, { stepMs: 10000, setpointW: -2000 });
      assert.deepEqual(dev.writes, []);
    } finally { await done(); }
  }
});

test('deye-hp3: Gerätetyp mit vertauschten Bytes (0x0006/0x0106, so führt es auch Plexlog) wird angenommen', async () => {
  for (const type of [0x0006, 0x0106]) {
    const { dev, rig, done } = await setup({ image: deyeImage({ type }) });
    try {
      const r = await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
      assert.equal(r.ok, true, JSON.stringify(r));
      assert.deepEqual(dev.writes.map((w) => w.address), [1101, 1104, 1109, 1100]);
    } finally { await done(); }
  }
});

test('deye-hp3: Firmware ohne Remote mode (1100 fehlt) → blockiert, kein Write', async () => {
  const image = deyeImage();
  for (const a of [1100, 1101, 1104, 1105, 1106, 1107, 1108, 1109]) image.holding.delete(a);
  const { dev, rig, done } = await setup({ image });
  try {
    const r = await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    assert.equal(r.refused, true);
    assert.equal(r.error, 'remote_mode_unsupported');
    assert.deepEqual(dev.writes, []);
  } finally { await done(); }
});

test('deye-hp3: Not-Halt — kein Eintritt; im Besitz genau einmal 1100 = 0, danach kein Write (auch kein Watchdog)', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.halt();
    const r0 = await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    assert.equal(r0.blocked, true);
    assert.deepEqual(dev.writes, []);
    await rig.resume();
    await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    assert.equal(rig.actuator.status().owns, true);
    dev.writes.length = 0;
    await rig.halt();
    await runTicks(rig, 8, { stepMs: 10000, setpointW: -2000 });
    assert.deepEqual(dev.writes, [{ fc: 16, address: 1100, words: [0] }], 'genau eine Rücknahme');
    assert.equal(rig.actuator.status().owns, false);
    // Ein Befehl im Not-Halt wird vom Tor gesperrt, nicht nur vom Aktuator (Gegenprobe am Tor, derselbe Torpunkt).
    const op = {
      device: rig.gateDevice, point: 'deyeBatteryPower', value: 100, source: 'test', kind: 'write', action: 'command', lease: null,
      constraints: { set: {}, caps: {}, enforcedBy: [] }, validUntilMs: null, tick: { loop: 'eval', seq: 999 }, step: 0,
      legacy: { sink: rig.gateDevice, fn: 'mbWriteMultiple', args: [{ host: '127.0.0.1', port: dev.port, unitId: 1, address: 1109, values: [100] }] },
    };
    const res = await rig.gate.submit(op);
    assert.match(String(res.outcome), /^blocked/);
    assert.equal(dev.writes.length, 1);
    // Nach dem Not-Halt übernimmt DVhub erst mit einem neuen Sollwert wieder.
    await rig.resume();
    await runTicks(rig, 1, { stepMs: 10000, setpointW: -2000 });
    assert.equal(rig.actuator.status().owns, true);
  } finally { await done(); }
});

test('deye-hp3: Schreiblast — 1109 höchstens alle 10 s und nur ab 100 W Änderung, Watchdog alle 20 s, Betriebsart nur einmal', async () => {
  const { dev, rig, world, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 0, 'eos_threshold');
    // Sollwert 0 liegt im Band — ohne Besitz bleibt das Gerät im Eigenverbrauch.
    assert.deepEqual(dev.writes, []);
    await rig.actuator.applySetpoint('gridSetpointW', -1500, 'eos');
    const t0 = rig.clock.mono;
    for (let i = 0; i < 60; i += 1) {
      world.load = 2000 + ((i * 37) % 5) * 20; // Last zittert um 80 W
      dev.recompute();
      await runTicks(rig, 1, { stepMs: 1000, setpointW: -1500 });
    }
    const spanS = (rig.clock.mono - t0) / 1000;
    const p = dev.writesAt(1109).length;
    assert.ok(p <= 1 + Math.ceil(spanS / 10), `1109: ${p} Writes in ${spanS} s`);
    const wd = dev.writesAt(1101).length;
    assert.ok(wd >= 3 && wd <= 1 + Math.ceil(spanS / 20), `1101: ${wd} Writes in ${spanS} s`);
    assert.equal(dev.writesAt(1104).length, 1);
    assert.equal(dev.writesAt(1100).length, 1);
  } finally { await done(); }
});

test('deye-hp3: Watchdog abgelaufen (Gerät setzt 1100 = 0) → erkannt, neuer Eintritt', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    dev.image.holding.set(1100, 0);
    dev.image.holding.set(1101, 0xffff);
    await runTicks(rig, 8, { stepMs: 10000, setpointW: -2000 });
    assert.ok(rig.logs.some((l) => l.event === 'battery_actuator_device_fell_back'));
    assert.equal(dev.image.holding.get(1100), 1, 'wieder im Remote mode');
    assert.equal(dev.writesAt(1100).filter((w) => w.words[0] === 1).length, 2);
  } finally { await done(); }
});

test('deye-hp3: Sollwert nicht mehr aufgefrischt → nach 2 min zurück in den Eigenverbrauch', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    dev.writes.length = 0;
    await runTicks(rig, 14, { stepMs: 10000 }); // nur tick, kein Sollwert
    assert.equal(rig.actuator.status().owns, false);
    assert.deepEqual(dev.writes.filter((w) => w.address === 1100), [{ fc: 16, address: 1100, words: [0] }]);
  } finally { await done(); }
});

test('deye-hp3: Entlade-Boden — SoC am Boden → Akku 0 (1109 = 0), Laden aus PV bleibt', async () => {
  const world = { load: 2000, pv: 0, soc: 9 };
  const { dev, rig, done } = await setup({ world, image: deyeImage({ soc: 9 }) });
  try {
    await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    await runTicks(rig, 3, { stepMs: 10000, setpointW: -2000 });
    assert.equal(s16(dev.image.holding.get(1109)), 0, 'kein Entladen unter dem Boden (10 %)');
  } finally { await done(); }
});

test('deye-hp3: Min-SoC und Entladegrenze wirken nur im Regler, kein Geräte-Register; Ladestrom wird nicht geschrieben', async () => {
  const { dev, rig, done } = await setup();
  try {
    assert.equal((await rig.actuator.applySetpoint('minSocPct', 70, 'eos')).ok, true);
    assert.equal((await rig.actuator.applySetpoint('maxDischargeW', 1000, 'peak_shaving')).ok, true);
    const c = await rig.actuator.applySetpoint('chargeCurrentA', 20, 'eos');
    assert.equal(c.ok, false);
    assert.equal(c.error, 'unsupported_target');
    assert.deepEqual(dev.writes, []);
    await rig.actuator.applySetpoint('gridSetpointW', -5000, 'eos');
    assert.equal(s16(dev.image.holding.get(1109)), 0, 'SoC 60 % < Min-SoC 70 % → kein Entladen');
    await rig.actuator.applySetpoint('minSocPct', 20, 'eos');
    await runTicks(rig, 4, { stepMs: 10000, setpointW: -5000 });
    assert.ok(s16(dev.image.holding.get(1109)) <= 100, `Entladegrenze 1 kW = 10 %: ${s16(dev.image.holding.get(1109))}`);
  } finally { await done(); }
});

test('deye-hp3: Neustart im Besitz — Sicherung übersteht den Neustart, der neue Aktuator nimmt seinen Remote mode zurück', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    assert.equal(rig.actuator.status().owns, true);
    const again = buildActuatorRig({ profile: 'deye-hp3', name: 'deye-hp3', dev, statePath: rig.statePath, cfgOver: { optimizer: { maxChargeW: 8000, maxDischargeW: 8000 } } });
    await again.poll();
    assert.equal(again.actuator.status().owns, true, 'Besitz aus der Datei');
    dev.writes.length = 0;
    await runTicks(again, 1, { stepMs: 10000 }); // kein Sollwert nach dem Neustart → Freigabe
    assert.deepEqual(dev.writes, [{ fc: 16, address: 1100, words: [0] }]);
    await again.transport.destroy();
  } finally { await done(); }
});

test('deye-hp3: ganzer Weg — echter Evaluator (applyControlTarget) mit dem mitgelieferten Profil, dann Not-Halt', async () => {
  const { dev, rig, done } = await setup();
  try {
    const { createScheduleEvaluator } = await import('../schedule-eval.js');
    const { identifiedDevice } = await import('./helpers/curtailment-profile-rig.js');
    const { setEmergencyStop } = await import('../services/control-commands.js');
    rig.cfg.optimizer.allowGridDischarge = true;
    rig.state.victron.device = identifiedDevice(rig.cfg);
    const ev = createScheduleEvaluator({
      state: rig.state, getCfg: () => rig.cfg, transport: rig.transport, gate: rig.gate, pushLog: (e, d, l) => rig.logs.push({ event: e, data: d, level: l }),
      telemetrySafeWrite: () => {}, persistConfig: async () => {}, telemetryStore: null, epexNowNext: () => null,
    });
    const res = await ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
    assert.equal(res.ok, true, res.error);
    assert.equal(res.writeType, 'deye-hp3');
    assert.deepEqual(dev.writes.map((w) => w.address), [1101, 1104, 1109, 1100]);
    assert.equal(rig.state.ctrl.batteryActuators['deye-hp3'].owns, true);
    dev.writes.length = 0;
    await setEmergencyStop({ state: rig.state, pushLog: () => {}, getCfg: () => rig.cfg, gate: rig.gate, batteryActuators: ev.batteryActuators }, { on: true });
    assert.deepEqual(dev.writes, [{ fc: 16, address: 1100, words: [0] }]);
    await ev.batteryActuators.tick();
    const again = await ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
    assert.equal(again.ok, false);
    assert.deepEqual(dev.writes, [{ fc: 16, address: 1100, words: [0] }], 'im Not-Halt nichts mehr');
  } finally { await done(); }
});

test('deye-hp3: fremde Steuerung übernimmt während DVhub führt → Freigabe und Not-Halt schreiben nichts (vorher gelesen)', async () => {
  for (const how of ['release', 'halt']) {
    const { dev, rig, done } = await setup();
    try {
      await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
      assert.equal(rig.actuator.status().owns, true);
      dev.image.holding.set(1100, 2); // anderer Remote-Modus: eine andere Steuerung führt jetzt
      dev.writes.length = 0;
      if (how === 'release') assert.equal((await rig.actuator.release('manual')).ok, true);
      else await rig.halt();
      assert.deepEqual(dev.writes, [], how);
      assert.equal(rig.actuator.status().owns, false, how);
      assert.ok(rig.logs.some((l) => l.event === 'battery_actuator_release_foreign'), how);
      assert.equal(dev.image.holding.get(1100), 2, 'fremder Betrieb unberührt');
    } finally { await done(); }
  }
});

test('deye-hp3: Verbindung gewechselt, während DVhub führt → kein Write an alte oder neue Adresse', async () => {
  const { dev, rig, done } = await setup();
  const other = await startModbusDevice(deyeImage());
  try {
    await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    assert.equal(rig.actuator.status().owns, true);
    dev.writes.length = 0;
    rig.cfg.victron.port = other.port;
    await runTicks(rig, 3, { stepMs: 10000 });
    assert.deepEqual(dev.writes, [], 'alte Adresse: kein Write');
    assert.deepEqual(other.writes, [], 'neue Adresse: kein Write mit Werten des alten Geräts');
  } finally { await other.close(); await done(); }
});

test('deye-hp3: batteryPowerSign −1 aus der Profil-Config kehrt das Vorzeichen von 1109 wirklich um (Gegenprüfung cb44fd9b P1)', async () => {
  const { dev, rig, done } = await setup();
  try {
    rig.cfg.controlWrite.gridSetpointW.batteryActuator.batteryPowerSign = -1;
    await rig.actuator.applySetpoint('gridSetpointW', -3000, 'eos'); // entladen
    assert.ok(s16(dev.image.holding.get(1109)) < 0, `1109 = ${s16(dev.image.holding.get(1109))}, erwartet negativ`);
  } finally { await done(); }
});

test('deye-hp3: Einspeisesperre gilt schon für den ersten Befehl beim Eintritt — Entladen nur bis zur Last (P2)', async () => {
  const { dev, rig, done } = await setup({ world: { load: 2000, pv: 0, soc: 60 } });
  try {
    rig.state.ctrl.negativePriceActive = true;
    await rig.actuator.applySetpoint('gridSetpointW', -5000, 'eos');
    assert.equal(rig.actuator.status().owns, true);
    const pct10 = s16(dev.writesAt(1109)[0].words[0]);
    assert.ok(pct10 > 0 && pct10 <= 200, `erster Befehl ${pct10 / 10} % von 10 kW, höchstens die Last 2 kW`);
  } finally { await done(); }
});

test('deye-hp3: nach einem DVhub-Neustart im Besitz läuft das Lebenszeichen sofort weiter (P3)', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    const again = buildActuatorRig({ profile: 'deye-hp3', name: 'deye-hp3', dev, statePath: rig.statePath, cfgOver: { optimizer: { maxChargeW: 8000, maxDischargeW: 8000, hardFloorSocPct: 10 } } });
    await again.poll();
    dev.writes.length = 0;
    await runTicks(again, 1, { stepMs: 10000, setpointW: -2000 });
    assert.ok(dev.writesAt(1101).length >= 1, 'Watchdog 1101 gleich im ersten Takt aufgefrischt');
    assert.equal(again.actuator.status().owns, true);
    await again.transport.destroy();
  } finally { await done(); }
});

test('deye-hp3: Freigabe stellt echte Kundenwerte von 1101/1104/1105/1109 zurück (V105 sagt nicht, ob sie dauerhaft sind)', async () => {
  const image = deyeImage();
  // Kunde hatte die Fernsteuer-Register früher selbst belegt (anderes EMS, jetzt aus: 1100 = 0).
  for (const [a, v] of [[1101, 30], [1104, 0], [1105, 0], [1109, 0]]) image.holding.set(a, v);
  const { dev, rig, done } = await setup({ image });
  try {
    await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    assert.equal(rig.actuator.status().owns, true);
    assert.equal(dev.image.holding.get(1104), 1);
    dev.writes.length = 0;
    const r = await rig.actuator.release('manual');
    assert.equal(r.ok, true, r.error);
    assert.deepEqual(dev.writes[0], { fc: 16, address: 1100, words: [0] }, 'zuerst Remote mode aus');
    for (const [a, v] of [[1100, 0], [1101, 30], [1104, 0], [1105, 0], [1109, 0]]) assert.equal(dev.image.holding.get(a), v, `Register ${a}`);
  } finally { await done(); }
});

test('deye-hp3: Not-Halt nimmt nur Remote mode zurück, die Kundenwerte folgen bei der nächsten Freigabe danach', async () => {
  const image = deyeImage();
  for (const [a, v] of [[1101, 30], [1104, 0], [1105, 0], [1109, 0]]) image.holding.set(a, v);
  const { dev, rig, done } = await setup({ image });
  try {
    await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    dev.writes.length = 0;
    await rig.halt();
    await runTicks(rig, 4, { stepMs: 10000, setpointW: -2000 });
    assert.deepEqual(dev.writes, [{ fc: 16, address: 1100, words: [0] }], 'im Not-Halt genau ein Write');
    assert.equal(dev.image.holding.get(1104), 1, 'Kundenwerte im Not-Halt noch nicht zurück');
    await rig.resume();
    await runTicks(rig, 2, { stepMs: 10000 });
    for (const [a, v] of [[1100, 0], [1101, 30], [1104, 0], [1105, 0], [1109, 0]]) assert.equal(dev.image.holding.get(a), v, `Register ${a} nach dem Not-Halt`);
  } finally { await done(); }
});
