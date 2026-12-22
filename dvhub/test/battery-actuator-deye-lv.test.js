// Akku-Aktuator Deye LP3 (deye-lv, Niedervolt 3-phasig): Remote mode 1100 ff. nach Deye V105 — dieselben Register wie
// beim HP3, Gerätetyp 0x0500. Echter Modbus-TCP-Transport, echtes Schreibtor, mitgeliefertes Profil deye-lv mit seinen
// LV-Messpunkten (Netz 622–624 in W, Akku 590 in W mit + = Entladen, PV 672/673 in W). Das Gerät ist ein Modell: im
// Remote mode gibt der Akku 1109 × 0,1 % der Nennleistung ab (+ = Entladen), sonst regelt das Gerät selbst auf 0 W.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createDeyeLvActuator } from '../services/inverter/actuators/deye-lv.js';
import { getBatteryActuatorFactory } from '../services/inverter/battery-actuators.js';
import { startModbusDevice, imageOf, buildActuatorRig, runTicks, w16, s16 } from './helpers/battery-actuator-rig.js';

const RATED_W = 8000; // SUN-8K-SG04LP3, Register 20/21 in 0,1 W

function lvImage({ type = 0x0500, remote = 0, soc = 60 } = {}) {
  const r = RATED_W * 10;
  return imageOf({
    holding: {
      0: type, 20: r & 0xffff, 21: Math.floor(r / 65536),
      142: 2, 108: 100, 109: 100, 141: 0,
      1100: remote, 1101: 0xffff, 1104: 0xffff, 1105: 0xffff, 1106: 0xffff, 1107: 0xffff, 1108: 0xffff, 1109: 0xffff,
      588: soc, 590: 0, 616: 0, 617: 0, 618: 0, 622: 0, 623: 0, 624: 0, 653: 0, 672: 0, 673: 0,
    },
  });
}

// Physik wie beim HP3, aber LV-Skalen: 590 in W (+ = Entladen), PV in W. 616–618 bleiben 0 (kein externer CT).
function lvModel(world) {
  return (dev) => {
    const h = dev.image.holding;
    const remote = h.get(1100) === 1 && h.get(1104) === 1 && h.get(1105) === 2;
    const B = remote ? (s16(h.get(1109)) / 1000) * RATED_W : Math.max(0, world.load - world.pv);
    const grid = world.load - world.pv - B;
    const third = Math.round(grid / 3);
    h.set(622, w16(third)); h.set(623, w16(third)); h.set(624, w16(grid - 2 * third));
    h.set(590, w16(Math.round(B)));
    h.set(653, w16(world.load));
    h.set(672, w16(Math.round(world.pv)));
    h.set(588, world.soc);
    world.batteryOutW = B;
    world.gridW = grid;
  };
}

async function setup({ image = lvImage(), world = { load: 2000, pv: 500, soc: 60 } } = {}) {
  const model = lvModel(world);
  const dev = await startModbusDevice(image, { model });
  model(dev);
  dev.recompute = () => model(dev);
  const rig = buildActuatorRig({
    profile: 'deye-lv', name: 'deye-lv', dev,
    cfgOver: { optimizer: { maxChargeW: 6000, maxDischargeW: 6000, hardFloorSocPct: 10 } },
  });
  await rig.poll();
  const done = async () => { await rig.transport.destroy(); await dev.close(); };
  return { dev, rig, world, done };
}

test('deye-lv ist im Verzeichnis angemeldet; Profil: Netz 622, Akku 590 mit scale −1, Work Mode per FC 16', async () => {
  assert.equal(getBatteryActuatorFactory('deye-lv'), createDeyeLvActuator);
  const { rig, world, done } = await setup({ world: { load: 3000, pv: 0, soc: 60 } });
  try {
    // Ohne Fernsteuerung entlädt das Modell 3000 W in die Last: DVhub muss Netz ≈ 0 und Akku −3000 W (Entladen) sehen.
    assert.equal(rig.cfg.meter.address, 622);
    assert.equal(rig.cfg.points.batteryPowerW.scale, -1);
    assert.equal(rig.cfg.controlWrite.workMode.fc, 16);
    assert.equal(rig.cfg.controlWrite.gridSetpointW.emulate, 'deye-lv');
    assert.equal(world.batteryOutW, 3000);
    assert.equal(rig.state.victron.batteryPowerW, -3000, 'DVhub-Konvention + = Laden');
  } finally { await done(); }
});

test('deye-lv: Netz-Sollwert — Eintritt per FC 16 in fester Reihenfolge, Regelung erreicht den Sollwert am Gerätezähler 622–624', async () => {
  const { dev, rig, world, done } = await setup();
  try {
    const r = await rig.actuator.applySetpoint('gridSetpointW', -3000, 'eos');
    assert.equal(r.ok, true, JSON.stringify(r));
    assert.deepEqual(dev.writes.map((w) => [w.fc, w.address]), [[16, 1101], [16, 1104], [16, 1109], [16, 1100]]);
    assert.deepEqual(dev.writes[1].words, [1, 2]);
    assert.deepEqual(dev.writes[3].words, [1]);
    const delivered = rig.events.filter((e) => e.target.device === 'battery-deye-lv' && !String(e.outcome).startsWith('blocked'));
    assert.equal(delivered.length, dev.writes.length);
    for (let i = 0; i < 12; i += 1) { dev.recompute(); await runTicks(rig, 1, { stepMs: 10000, setpointW: -3000 }); }
    dev.recompute();
    assert.ok(Math.abs(world.gridW - -3000) <= 150, `Netz ${world.gridW} W, Soll −3000 W`);
    for (const w of dev.writes) assert.ok([1100, 1101, 1104, 1109].includes(w.address), `Write auf ${w.address}`);
    assert.equal(dev.image.holding.get(142), 2, 'Work Mode des Kunden unberührt');
  } finally { await done(); }
});

test('deye-lv: Laden aus dem Netz erreicht den Sollwert ebenfalls (Vorzeichen 590/1109 passen zusammen)', async () => {
  const { dev, rig, world, done } = await setup({ world: { load: 800, pv: 0, soc: 40 } });
  try {
    rig.cfg.optimizer.allowGridCharge = true;
    const r = await rig.actuator.applySetpoint('gridSetpointW', 4000, 'eos');
    assert.equal(r.ok, true, JSON.stringify(r));
    for (let i = 0; i < 12; i += 1) { dev.recompute(); await runTicks(rig, 1, { stepMs: 10000, setpointW: 4000 }); }
    dev.recompute();
    assert.ok(Math.abs(world.gridW - 4000) <= 150, `Netz ${world.gridW} W, Soll +4000 W`);
    assert.ok(world.batteryOutW < 0, 'Akku lädt');
  } finally { await done(); }
});

test('deye-lv: HV-Gerät (0x0600/0x0601), 1-phasiges Gerät (0x0300) oder fremde Fernsteuerung → kein einziger Write', async () => {
  for (const image of [lvImage({ type: 0x0600 }), lvImage({ type: 0x0601 }), lvImage({ type: 0x0300 }), lvImage({ remote: 1 })]) {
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

test('deye-lv: Freigabe schreibt nur Remote mode aus (1100 = 0)', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 2500, 'eos');
    assert.equal(rig.actuator.status().owns, true);
    dev.writes.length = 0;
    const r = await rig.actuator.release('manual');
    assert.equal(r.ok, true);
    assert.deepEqual(dev.writes, [{ fc: 16, address: 1100, words: [0] }]);
  } finally { await done(); }
});

test('deye-lv: ganzer Weg — echter Evaluator mit dem mitgelieferten Profil, dann Not-Halt: genau eine Rücknahme', async () => {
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
    assert.equal(res.writeType, 'deye-lv');
    assert.deepEqual(dev.writes.map((w) => w.address), [1101, 1104, 1109, 1100]);
    dev.writes.length = 0;
    await setEmergencyStop({ state: rig.state, pushLog: () => {}, getCfg: () => rig.cfg, gate: rig.gate, batteryActuators: ev.batteryActuators }, { on: true });
    assert.deepEqual(dev.writes, [{ fc: 16, address: 1100, words: [0] }]);
    await ev.batteryActuators.tick();
    const again = await ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
    assert.equal(again.ok, false);
    assert.deepEqual(dev.writes, [{ fc: 16, address: 1100, words: [0] }], 'im Not-Halt nichts mehr');
  } finally { await done(); }
});

test('deye-lv: Gerätetyp mit vertauschten Bytes (0x0005, so führt es auch Plexlog) wird angenommen', async () => {
  const { dev, rig, done } = await setup({ image: lvImage({ type: 0x0005 }) });
  try {
    const r = await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    assert.equal(r.ok, true, JSON.stringify(r));
    assert.deepEqual(dev.writes.map((w) => w.address), [1101, 1104, 1109, 1100]);
  } finally { await done(); }
});

test('deye-lv: unplausible Nennleistung (Register 20/21 außerhalb 1–60 kW) → kein einziger Write', async () => {
  for (const ratedW of [0, 500, 200000]) {
    const image = lvImage();
    const raw = ratedW * 10;
    image.holding.set(20, raw & 0xffff); image.holding.set(21, Math.floor(raw / 65536) & 0xffff);
    const { dev, rig, done } = await setup({ image });
    try {
      const r = await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
      assert.equal(r.ok, false, `${ratedW} W`);
      assert.equal(r.error, 'rated_power_unknown');
      assert.deepEqual(dev.writes, []);
    } finally { await done(); }
  }
});
