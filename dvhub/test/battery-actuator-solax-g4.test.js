// Akku-Aktuator SolaX X1/X3-Hybrid G4 (VPP-Block 0x7C ff., Modus 4 Push Power; SolaX-Protokoll V001.02) am echten
// Modbus-TCP-Transport, echten Schreibtor und mitgelieferten Profil. Gerätemodell: im Modus 4 gibt der Akku
// BatWTarget ab (+ = Entladen); ohne Freischaltung (Advance Password an 0x0000) lehnt das Gerät den VPP-Block ab.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createSolaxG4Actuator, solaxPushPowerBlock, solaxDisableBlock } from '../services/inverter/actuators/solax-g4.js';
import { getBatteryActuatorFactory } from '../services/inverter/battery-actuators.js';
import { startModbusDevice, imageOf, buildActuatorRig, runTicks, w16 } from './helpers/battery-actuator-rig.js';

const PW = 6789; // Advance Password des Testgeräts — darf nie in einem Protokoll stehen

function solaxImage({ type = 0x0f, mode = 0, newReadback = true } = {}) {
  const holding = { 0x0000: 0, 0x0015: type, 0x00e1: PW, 0x001f: 0, 0x0042: 5000 };
  for (let a = 0x7c; a <= 0x8a; a += 1) holding[a] = 0;
  holding[0x7c] = mode;
  if (newReadback) Object.assign(holding, { 0x1a0: mode, 0x1a1: 0, 0x1a2: 0, 0x1a3: 0, 0x1a4: 0 });
  const input = { 0x0a: 0, 0x0b: 0, 0x16: 0, 0x1c: 55, 0x46: 0, 0x47: 0 };
  if (!newReadback) input[0x100] = mode;
  return imageOf({ holding, input });
}

function solaxModel(world, { newReadback = true } = {}) {
  return (dev, w) => {
    const h = dev.image.holding;
    const i = dev.image.input;
    if (w && w.address === 0x0000) world.unlocked = w.words[0] === (world.pw ?? PW);
    const mode = h.get(0x7c);
    const bat = ((h.get(0x8a) << 16) | h.get(0x89)) | 0; // + = Entladen
    if (newReadback) { h.set(0x1a0, mode); h.set(0x1a1, h.get(0x89)); h.set(0x1a2, h.get(0x8a)); h.set(0x1a3, h.get(0x88)); }
    else i.set(0x100, mode);
    const B = mode === 4 ? bat : Math.max(0, world.load - world.pv);
    const grid = world.load - world.pv - B;
    const feed = -grid; // 0x46: + = Einspeisung
    i.set(0x46, w16(feed)); i.set(0x47, (feed >> 16) & 0xffff);
    i.set(0x16, w16(-B)); // + = Laden
    i.set(0x0a, w16(world.pv)); i.set(0x1c, world.soc);
    world.gridW = grid; world.batteryOutW = B;
  };
}

async function setup({ image = solaxImage(), world = { load: 1500, pv: 4500, soc: 55 }, newReadback = true } = {}) {
  const model = solaxModel(world, { newReadback });
  const dev = await startModbusDevice(image, { model });
  // Ohne Freischaltung lehnt das Gerät den VPP-Block ab (Modbus-Ausnahme 4), wie nach einem WR-Neustart.
  dev.refuseWrites = (w) => (w.address === 0x7c && !world.unlocked ? 4 : null);
  model(dev);
  dev.recompute = () => model(dev);
  const rig = buildActuatorRig({ profile: 'solax-g4', name: 'solax-g4', dev, cfgOver: { optimizer: { maxChargeW: 5000, maxDischargeW: 5000, hardFloorSocPct: 10 } } });
  await rig.poll();
  return { dev, rig, world, done: async () => { await rig.transport.destroy(); await dev.close(); } };
}

test('solax-g4 ist im Verzeichnis angemeldet', () => {
  assert.equal(getBatteryActuatorFactory('solax-g4'), createSolaxG4Actuator);
});

test('solax-g4: VPP-Block 0x7C — Modus 4, sofort, WaitTimeout, BatWTarget + = Entladen (LSB-Wort zuerst)', () => {
  const b = solaxPushPowerBlock(-3000, 30); // DVhub: 3 kW entladen
  assert.equal(b.length, 15);
  assert.deepEqual(b.slice(0, 2), [4, 1]);
  assert.equal(b[12], 30, '0x88 WaitTimeout');
  assert.deepEqual(b.slice(13), [3000, 0]);
  assert.deepEqual(solaxPushPowerBlock(2000, 30).slice(13), [w16(-2000), 0xffff], 'Laden negativ');
});

test('solax-g4: Netz-Sollwert — Freischaltung mit dem Advance Password, dann ein FC-16-Block; Regelung erreicht den Sollwert', async () => {
  const { dev, rig, world, done } = await setup();
  try {
    // PV-Überschuss 3 kW, Sollwert 0 W liegt im Band → kein Eintritt; Sollwert +1000 W (Netzladen) → Eintritt.
    const r = await rig.actuator.applySetpoint('gridSetpointW', 1000, 'eos');
    assert.equal(r.ok, true, JSON.stringify(r));
    assert.deepEqual(dev.writes.map((w) => [w.fc, w.address, w.words.length]), [[6, 0x0000, 1], [16, 0x7c, 15]]);
    assert.equal(dev.writes[0].words[0], PW);
    for (let i = 0; i < 10; i += 1) { dev.recompute(); await runTicks(rig, 1, { stepMs: 10000, setpointW: 1000 }); }
    dev.recompute();
    assert.ok(Math.abs(world.gridW - 1000) <= 150, `Netz ${world.gridW} W, Soll +1000 W`);
    assert.ok(world.batteryOutW < 0, 'Akku lädt');
    // Nur Freischaltung und VPP-Block — nie Arbeitsmodus 0x1F/0x20 oder Export-Limit 0x42 (EEPROM).
    for (const w of dev.writes) assert.ok([0x0000, 0x7c].includes(w.address), `Write auf 0x${w.address.toString(16)}`);
    // Das Passwort steht in keinem Protokoll-Eintrag und keiner Tor-Meldung.
    assert.ok(!JSON.stringify(rig.logs).includes(String(PW)));
    assert.ok(rig.events.some((e) => e.point === 'solaxUnlock'), 'Freischaltung ging durch das Tor');
    assert.ok(!JSON.stringify(rig.events).includes(String(PW)), 'Tor-Ereignisse ohne Passwort');
  } finally { await done(); }
});

test('solax-g4: Lebenszeichen — ohne Änderung wird der Block spätestens alle 10 s neu gesendet (WaitTimeout 30 s)', async () => {
  const { dev, rig, world, done } = await setup({ world: { load: 1500, pv: 1500, soc: 55 } });
  try {
    await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    dev.writes.length = 0;
    for (let i = 0; i < 12; i += 1) { dev.recompute(); await runTicks(rig, 1, { stepMs: 5000, setpointW: -2000 }); }
    const n = dev.writesAt(0x7c).length;
    assert.ok(n >= 5 && n <= 7, `${n} Blöcke in 60 s`);
    void world;
  } finally { await done(); }
});

test('solax-g4: Freigabe schreibt den ganzen VPP-Block mit 0x7C = 0 (VPP aus, Leistung 0)', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 1000, 'eos');
    dev.writes.length = 0;
    assert.equal((await rig.actuator.release('manual')).ok, true);
    assert.deepEqual(dev.writes, [{ fc: 16, address: 0x7c, words: solaxDisableBlock(30) }]);
    assert.equal(dev.image.holding.get(0x1a0), 0);
  } finally { await done(); }
});

test('solax-g4: Rücklesen über FC04 0x0100 (V3.21), wenn das Gerät 0x01A0 nicht kennt', async () => {
  const { dev, rig, done } = await setup({ image: solaxImage({ newReadback: false }), newReadback: false });
  try {
    const r = await rig.actuator.applySetpoint('gridSetpointW', 1000, 'eos');
    assert.equal(r.ok, true, JSON.stringify(r));
    assert.ok(dev.frames.some((f) => f.fc === 4 && f.address === 0x100));
    assert.equal(rig.actuator.status().owns, true);
  } finally { await done(); }
});

test('solax-g4: fremde VPP-Steuerung oder anderes Gerät (X3-Ultra) → kein einziger Write', async () => {
  for (const image of [solaxImage({ mode: 1 }), solaxImage({ type: 0x19 })]) {
    const { dev, rig, done } = await setup({ image });
    try {
      const r = await rig.actuator.applySetpoint('gridSetpointW', 1000, 'eos');
      assert.equal(r.refused && r.deferred, true, JSON.stringify(r));
      assert.deepEqual(dev.writes, []);
    } finally { await done(); }
  }
});

test('solax-g4: Freischaltung nach WR-Neustart verloren → abgelehnter Block, neue Freischaltung, Wiederholung', async () => {
  const { dev, rig, world, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 1000, 'eos');
    world.unlocked = false; // Neustart: Sperre wieder aktiv, VPP bleibt in diesem Modell an
    dev.writes.length = 0;
    world.load = 3500; dev.recompute(); // Änderung erzwingt einen neuen Befehl
    await runTicks(rig, 1, { stepMs: 10000, setpointW: 1000 });
    const seq = dev.writes.map((w) => w.address);
    assert.deepEqual(seq, [0x7c, 0x0000, 0x7c], 'abgelehnt, freigeschaltet, wiederholt');
    assert.equal(rig.actuator.status().owns, true);
  } finally { await done(); }
});

test('solax-g4: Not-Halt — genau einmal der VPP-Block mit 0x7C = 0, danach weder Befehl noch Lebenszeichen', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 1000, 'eos');
    dev.writes.length = 0;
    await rig.halt();
    await runTicks(rig, 10, { stepMs: 5000, setpointW: 1000 });
    assert.deepEqual(dev.writes, [{ fc: 16, address: 0x7c, words: solaxDisableBlock(30) }]);
  } finally { await done(); }
});

test('solax-g4: Advance Password 0x00E1 nicht lesbar → Werks-Passwort 2014 (SolaX-Wissensdatenbank), Befehl geht durch', async () => {
  const image = solaxImage();
  image.holding.delete(0x00e1);
  const { dev, rig, world, done } = await setup({ image, world: { load: 1500, pv: 4500, soc: 55, pw: 2014 } });
  try {
    const r = await rig.actuator.applySetpoint('gridSetpointW', 1000, 'eos');
    assert.equal(r.ok, true, JSON.stringify(r));
    assert.deepEqual(dev.writes.filter((w) => w.address === 0x0000).map((w) => w.words), [[2014]]);
    assert.equal(world.unlocked, true);
  } finally { await done(); }
});

test('solax-g4: Freigabe nach WR-Neustart (Sperre wieder aktiv) → freischalten, dann VPP-Block aus', async () => {
  const { dev, rig, world, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 1000, 'eos');
    world.unlocked = false;
    dev.writes.length = 0;
    assert.equal((await rig.actuator.release('manual')).ok, true);
    const ok = dev.writes.filter((w) => w.address === 0x7c);
    assert.deepEqual(ok.at(-1), { fc: 16, address: 0x7c, words: solaxDisableBlock(30) });
    assert.ok(dev.writes.some((w) => w.address === 0x0000), 'freigeschaltet');
    assert.equal(dev.image.holding.get(0x7c), 0, 'VPP aus');
  } finally { await done(); }
});
