// Akku-Aktuator Growatt SPH (Prioritäts-Zeitfenster, Growatt-Protokoll V1.24 S. 29–33) am echten Modbus-TCP-Transport,
// echten Schreibtor und mitgelieferten Profil. Eingeschränkte Steuerung: Battery First (+ AC charge) = Netzladen,
// Grid First = Entladen ins Netz, sonst Load First (Eigenverbrauch). Gerätemodell: Raten in % von 5 kW.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createGrowattSphActuator, WHOLE_DAY } from '../services/inverter/actuators/growatt-sph.js';
import { getBatteryActuatorFactory } from '../services/inverter/battery-actuators.js';
import { startModbusDevice, imageOf, buildActuatorRig, runTicks } from './helpers/battery-actuator-rig.js';

const P_MAX = 5000;
const CUSTOMER = { gridParams: [80, 20], batParams: [60, 95, 0] }; // vom Kunden eingestellte Raten/SoC-Grenzen

function growattImage({ customerSlot = null, slots46 = true } = {}) {
  const holding = { 3: 255, 1044: 0 };
  [1070, 1071].forEach((a, i) => { holding[a] = CUSTOMER.gridParams[i]; });
  [1090, 1091, 1092].forEach((a, i) => { holding[a] = CUSTOMER.batParams[i]; });
  for (let a = 1080; a <= 1088; a += 1) holding[a] = 0;
  for (let a = 1100; a <= 1108; a += 1) holding[a] = 0;
  holding[1080] = (6 << 8) | 0; holding[1081] = (7 << 8) | 30; // Kunde hat Fenster 1 vorbelegt, aber aus
  if (slots46) for (let a = 1017; a <= 1034; a += 1) holding[a] = 0;
  if (customerSlot) holding[customerSlot] = 1;
  const input = { 37: 5000, 1: 0, 2: 0, 1009: 0, 1010: 0, 1011: 0, 1012: 0, 1014: 50, 1021: 0, 1022: 0, 1029: 0, 1030: 0, 1037: 0, 1038: 0 };
  return imageOf({ holding, input });
}

const u32 = (i, a, v) => { const r = Math.max(0, Math.round(v * 10)); i.set(a, Math.floor(r / 65536) & 0xffff); i.set(a + 1, r & 0xffff); };

function growattModel(world) {
  return (dev) => {
    const h = dev.image.holding;
    const i = dev.image.input;
    const batFirst = h.get(1102) === 1 && h.get(1092) === 1;
    const gridFirst = h.get(1082) === 1;
    let B; // + = Laden
    if (batFirst) B = (h.get(1090) / 100) * P_MAX;
    else if (gridFirst) B = -(h.get(1070) / 100) * P_MAX;
    else B = Math.max(-P_MAX, Math.min(P_MAX, world.pv - world.load));
    const grid = world.load - world.pv + B;
    u32(i, 1021, Math.max(0, grid)); u32(i, 1029, Math.max(0, -grid));
    u32(i, 1011, Math.max(0, B)); u32(i, 1009, Math.max(0, -B));
    u32(i, 1, world.pv); u32(i, 1037, world.load);
    i.set(1014, world.soc);
    world.gridW = grid; world.batteryW = B;
  };
}

async function setup({ image = growattImage(), world = { load: 1000, pv: 0, soc: 50 } } = {}) {
  const model = growattModel(world);
  const dev = await startModbusDevice(image, { model });
  model(dev);
  dev.recompute = () => model(dev);
  const rig = buildActuatorRig({ profile: 'growatt-sph', name: 'growatt-sph', dev, cfgOver: { optimizer: { maxChargeW: P_MAX, maxDischargeW: P_MAX, hardFloorSocPct: 10 } } });
  await rig.poll();
  return { dev, rig, world, done: async () => { await rig.transport.destroy(); await dev.close(); } };
}

test('growatt-sph ist im Verzeichnis angemeldet', () => {
  assert.equal(getBatteryActuatorFactory('growatt-sph'), createGrowattSphActuator);
});

test('growatt-sph: Netzladen — Battery First mit AC charge, Rate in 10-%-Schritten, ganztägiges Fenster 1; Rücklesen', async () => {
  const { dev, rig, world, done } = await setup();
  try {
    const r = await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
    assert.equal(r.ok, true, JSON.stringify(r));
    // Last 1 kW, Soll 3 kW Bezug → 2 kW laden = 40 % von 5 kW; Stop-SoC 100; AC charge an.
    assert.deepEqual(dev.writes, [
      { fc: 16, address: 1090, words: [40, 100, 1] },
      { fc: 16, address: 1100, words: [...WHOLE_DAY, 1] },
    ]);
    dev.recompute();
    assert.equal(world.gridW, 3000);
    assert.ok(dev.frames.some((f) => f.fc === 3 && f.address === 1100), 'Rücklesen der Fenster');
    assert.equal(rig.actuator.status().owns, true);
    // Nie 1044 (nur lesbar), nie Holding 3 (Abregelung), nie Grid-First-Fenster.
    for (const w of dev.writes) assert.ok([1090, 1100].includes(w.address));
  } finally { await done(); }
});

test('growatt-sph: Entladen ins Netz — Grid First, Stop-SoC = Entlade-Boden', async () => {
  const { dev, rig, world, done } = await setup({ world: { load: 500, pv: 0, soc: 80 } });
  try {
    await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    // Last 0,5 kW, Soll 2 kW Einspeisung → 2,5 kW entladen = 50 %; Boden 10 %.
    assert.deepEqual(dev.writes, [
      { fc: 16, address: 1070, words: [50, 10] },
      { fc: 16, address: 1080, words: [...WHOLE_DAY, 1] },
    ]);
    dev.recompute();
    assert.equal(world.gridW, -2000);
  } finally { await done(); }
});

test('growatt-sph: aktives Kunden-Zeitfenster (auch Fenster 4–6) → blockiert, kein einziger Write', async () => {
  for (const slot of [1082, 1105, 1019, 1034]) {
    const { dev, rig, done } = await setup({ image: growattImage({ customerSlot: slot }) });
    try {
      const r = await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
      assert.equal(r.refused && r.deferred, true, `${slot}: ${JSON.stringify(r)}`);
      assert.equal(r.error, 'customer_time_slots_active');
      await runTicks(rig, 3, { stepMs: 30000, setpointW: 3000 });
      assert.deepEqual(dev.writes, []);
    } finally { await done(); }
  }
});

test('growatt-sph: Gerät ohne Fenster 4–6 (Ausnahme 2) wird nur über 1–3 geprüft', async () => {
  const { rig, done } = await setup({ image: growattImage({ slots46: false }) });
  try {
    const r = await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
    assert.equal(r.ok, true, JSON.stringify(r));
  } finally { await done(); }
});

test('growatt-sph: Freigabe — Fenster aus, dann genau die gesicherten Kundenwerte zurück', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
    dev.writes.length = 0;
    assert.equal((await rig.actuator.release('manual')).ok, true);
    assert.deepEqual(dev.writes, [
      { fc: 16, address: 1100, words: [0, (23 << 8) | 59, 0] },
      { fc: 16, address: 1090, words: CUSTOMER.batParams },
      { fc: 16, address: 1100, words: [0, 0, 0] },
    ]);
    const h = dev.image.holding;
    assert.deepEqual([h.get(1090), h.get(1091), h.get(1092)], CUSTOMER.batParams);
    assert.deepEqual([h.get(1080), h.get(1081)], [(6 << 8), (7 << 8) | 30], 'Grid-First-Fenster des Kunden unberührt');
    assert.equal(rig.actuator.status().owns, false);
  } finally { await done(); }
});

test('growatt-sph: Not-Halt — nur das Fenster aus (ein Write), Kundenwerte erst nach dem Not-Halt zurück', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
    dev.writes.length = 0;
    await rig.halt();
    await runTicks(rig, 6, { stepMs: 30000, setpointW: 3000 });
    assert.deepEqual(dev.writes, [{ fc: 16, address: 1100, words: [0, (23 << 8) | 59, 0] }]);
    assert.equal(rig.actuator.status().pendingRestore, true);
    await rig.resume();
    await runTicks(rig, 1, { stepMs: 30000 });
    assert.deepEqual(dev.writes.slice(1), [
      { fc: 16, address: 1090, words: CUSTOMER.batParams },
      { fc: 16, address: 1100, words: [0, 0, 0] },
    ]);
    assert.equal(rig.actuator.status().pendingRestore, false);
  } finally { await done(); }
});

test('growatt-sph: Schreiblast — kleine Ratenänderungen (< 20 %-Punkte) und Moduswechsel innerhalb 10 min werden nicht geschrieben', async () => {
  const { dev, rig, world, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
    const n0 = dev.writes.length;
    for (let i = 0; i < 12; i += 1) {
      world.load = 1000 + (i % 3) * 300; // Last schwankt um 600 W → 30–40 %
      dev.recompute();
      await runTicks(rig, 1, { stepMs: 30000, setpointW: 3000 });
    }
    assert.equal(dev.writes.length, n0, `${dev.writes.length - n0} Writes in 6 min`);
    // Wechsel auf Entladen nach 6,5 min bleibt bis zum Ablauf der Mindestdauer (10 min) bei Battery First …
    await runTicks(rig, 6, { stepMs: 30000, setpointW: -2000 });
    assert.equal(dev.writes.length, n0);
    // … und wechselt danach: erst das eigene Battery-First-Fenster aus, dann Grid First.
    await runTicks(rig, 2, { stepMs: 30000, setpointW: -2000 });
    assert.deepEqual(dev.writes.slice(n0).map((w) => w.address), [1100, 1070, 1080]);
  } finally { await done(); }
});

test('growatt-sph: „Akku halten“ (eos_grid_hold) ist nicht belegt → Eigenverbrauch, kein Write, einmal protokolliert', async () => {
  const { dev, rig, done } = await setup();
  try {
    await runTicks(rig, 3, { stepMs: 30000, setpointW: 1000, source: 'eos_grid_hold' });
    assert.deepEqual(dev.writes, []);
    assert.equal(rig.logs.filter((l) => l.event === 'growatt_hold_not_supported').length, 1);
  } finally { await done(); }
});

test('growatt-sph: ohne Sicherung, die einen Neustart übersteht, kein Eintritt (kein Watchdog im Gerät)', async () => {
  const { dev, rig, done } = await setup();
  try {
    // Der Host hält die Sicherung in <DATA_DIR>/battery_actuator_growatt-sph.json. Ein Store ohne Datei (nur Speicher)
    // oder gar keiner reicht nicht: nach einem Neustart wüsste DVhub nicht mehr, dass sein Zeitfenster aktiv ist.
    for (const store of [undefined, { load: () => null, save: () => {}, persistent: false }]) {
      const writes = [];
      const act = createGrowattSphActuator({
        getCfg: () => rig.cfg, read: (fc, a, n) => rig.transport.mbRequest({ host: '127.0.0.1', port: dev.port, unitId: 1, fc, address: a, quantity: n }),
        submit: async (w) => { writes.push(w); return { ok: true }; }, pushLog: () => {}, now: Date.now,
        telemetry: () => ({ gridImportW: 1000, batteryW: 0, pvW: 0, loadW: 1000, socPct: 50 }), store,
      });
      const r = await act.applySetpoint('gridSetpointW', 3000, 'eos');
      assert.equal(r.refused && r.deferred, true, JSON.stringify(r));
      assert.equal(r.error, 'no_persistence');
      assert.deepEqual(writes, []);
    }
    assert.deepEqual(dev.writes, []);
  } finally { await done(); }
});

test('growatt-sph: Gerät ohne Speicher-Block (MIN/MOD) → blockiert, kein Write', async () => {
  const image = growattImage();
  for (let a = 1070; a <= 1108; a += 1) image.holding.delete(a);
  const { dev, rig, done } = await setup({ image });
  try {
    const r = await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
    assert.equal(r.refused, true);
    assert.equal(r.error, 'storage_block_unsupported');
    assert.deepEqual(dev.writes, []);
  } finally { await done(); }
});

test('growatt-sph: Fenster von außen abgeschaltet → nur zurückstellen, was noch DVhubs Wert ist; Kundenänderung bleibt', async () => {
  for (const appChangesRate of [false, true]) {
    const { dev, rig, done } = await setup();
    try {
      await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
      const h = dev.image.holding;
      h.set(1102, 0); // App schaltet DVhubs Battery-First-Fenster aus
      if (appChangesRate) h.set(1090, 77);
      dev.writes.length = 0;
      rig.advance(70000); // nächste Geräteprüfung (deviceRecheckMs)
      await rig.poll();
      await rig.actuator.tick();
      assert.equal(rig.actuator.status().owns, false);
      await rig.actuator.release('manual');
      const at = (a) => dev.writes.filter((w) => w.address === a);
      if (appChangesRate) {
        assert.deepEqual(at(1090), [], 'vom Kunden geänderte Rate bleibt');
        assert.equal(h.get(1090), 77);
      } else {
        assert.deepEqual(at(1090), [{ fc: 16, address: 1090, words: CUSTOMER.batParams }]);
      }
      assert.deepEqual(at(1100), [{ fc: 16, address: 1100, words: [0, 0, 0] }], 'DVhubs Fensterzeiten zurück auf den Kundenwert');
      assert.deepEqual(at(1102), [], 'das Fenster schaltet DVhub nicht wieder ein');
    } finally { await done(); }
  }
});

test('growatt-sph: Kunde schaltet ein weiteres Fenster ein, während DVhubs Fenster läuft → DVhub schaltet SEINS aus und stellt zurück (P2)', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
    dev.image.holding.set(1085, 1); // Grid-First-Fenster 2 des Kunden
    dev.writes.length = 0;
    rig.advance(70000);
    await rig.poll();
    await rig.actuator.tick();
    const h = dev.image.holding;
    assert.equal(h.get(1102), 0, 'DVhubs Battery-First-Fenster aus — kein Netzladen ohne Ende');
    assert.deepEqual([h.get(1090), h.get(1091), h.get(1092)], CUSTOMER.batParams);
    assert.equal(h.get(1085), 1, 'Kunden-Fenster unberührt');
    assert.equal(rig.actuator.status().owns, false);
    // Danach kein neuer Eintritt, solange das Kunden-Fenster aktiv ist.
    dev.writes.length = 0;
    await runTicks(rig, 3, { stepMs: 30000, setpointW: 3000 });
    assert.deepEqual(dev.writes, []);
  } finally { await done(); }
});

test('growatt-sph: DVhub-Neustart im Battery First → Freigabe schaltet DVhubs Fenster aus und stellt zurück (Gegenprüfung 54652546 P1)', async () => {
  for (const lostCommand of [false, true]) {
    const { dev, rig, done } = await setup();
    try {
      await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
      if (lostCommand) { // Bestätigung verloren: Besitz gespeichert, Befehl unbekannt
        const fs = await import('node:fs');
        const m = JSON.parse(fs.readFileSync(rig.statePath, 'utf8'));
        fs.writeFileSync(rig.statePath, JSON.stringify({ ...m, cmd: null }));
      }
      const again = buildActuatorRig({ profile: 'growatt-sph', name: 'growatt-sph', dev, statePath: rig.statePath, cfgOver: { optimizer: { maxChargeW: P_MAX, maxDischargeW: P_MAX, hardFloorSocPct: 10 } } });
      await again.poll();
      assert.equal(again.actuator.status().owns, true);
      dev.writes.length = 0;
      await runTicks(again, 1, { stepMs: 30000 }); // kein Sollwert nach dem Neustart → Freigabe
      const h = dev.image.holding;
      assert.equal(h.get(1102), 0, `${lostCommand}: Battery-First-Fenster aus`);
      assert.deepEqual([h.get(1090), h.get(1091), h.get(1092)], CUSTOMER.batParams, `${lostCommand}: Kundenwerte zurück`);
      assert.equal(again.actuator.status().owns, false);
      await again.transport.destroy();
    } finally { await done(); }
  }
});

test('growatt-sph: nach Wechsel Battery First → Grid First fällt das Gerät zurück → beide Listen zurück, soweit noch DVhubs Werte (P2)', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
    await runTicks(rig, 21, { stepMs: 30000, setpointW: -2000 }); // nach 10 min Grid First
    const h = dev.image.holding;
    assert.equal(h.get(1082), 1, 'Grid First aktiv');
    h.set(1082, 0); // App schaltet DVhubs Grid-First-Fenster aus
    rig.advance(70000); await rig.poll(); await rig.actuator.tick();
    await rig.actuator.release('manual');
    assert.deepEqual([h.get(1090), h.get(1091), h.get(1092)], CUSTOMER.batParams, 'Battery-First-Raten des Kunden zurück');
    assert.deepEqual([h.get(1070), h.get(1071)], CUSTOMER.gridParams, 'Grid-First-Raten des Kunden zurück');
    assert.deepEqual([h.get(1100), h.get(1101)], [0, 0], 'Battery-First-Fensterzeiten zurück');
  } finally { await done(); }
});

test('growatt-sph: Kunde schaltet Grid-First-Fenster 1 mit eigener Rate ein, während DVhub Battery First führt → nur DVhubs Fenster aus, Kundeneinstellung bleibt (Gegenprüfung edcd27fb P1)', async () => {
  for (const halt of [false, true]) {
    const { dev, rig, done } = await setup();
    try {
      await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
      const h = dev.image.holding;
      h.set(1070, 50); h.set(1082, 1); // Kunde: Grid First mit 50 % in Fenster 1
      dev.writes.length = 0;
      if (halt) await rig.halt();
      else { rig.advance(70000); await rig.poll(); await rig.actuator.tick(); }
      assert.equal(h.get(1102), 0, `${halt}: DVhubs Battery-First-Fenster aus`);
      assert.equal(h.get(1082), 1, `${halt}: Kunden-Fenster bleibt an`);
      assert.equal(h.get(1070), 50, `${halt}: Kunden-Rate bleibt`);
      assert.ok(dev.writes.every((w) => w.address !== 1080 && w.address !== 1070), `${halt}: Grid-First-Liste nie geschrieben`);
      if (halt) {
        assert.deepEqual(dev.writes, [{ fc: 16, address: 1100, words: [0, (23 << 8) | 59, 0] }], 'im Not-Halt nur das Fenster aus (Block 1100–1102, Zeiten wie am Gerät)');
        await rig.resume();
        await runTicks(rig, 1, { stepMs: 30000 });
      }
      assert.deepEqual([h.get(1090), h.get(1091), h.get(1092)], CUSTOMER.batParams, `${halt}: Battery-First-Raten des Kunden zurück`);
      assert.equal(rig.actuator.status().owns, false);
    } finally { await done(); }
  }
});

test('growatt-sph: Wechsel auf Grid First mit verlorener Bestätigung, danach Freigabe → beide Fenster aus, Kundenwerte zurück (Gegenprüfung 9beef5e7 P2)', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
    let dropped = false;
    dev.dropReply = (w) => { if (w.address === 1080 && !dropped) { dropped = true; return true; } return false; };
    // Wechsel nach 10 min, Antwort auf 1080 fehlt; die Freigabe folgt direkt danach (ohne weiteren Takt).
    for (let i = 0; i < 30 && !dropped; i += 1) await runTicks(rig, 1, { stepMs: 30000, setpointW: -2000 });
    assert.ok(dropped, 'Grid-First-Fenster geschrieben, Antwort verloren');
    assert.equal(dev.image.holding.get(1082), 1, 'das Fenster wirkt am Gerät');
    dev.dropReply = null;
    await rig.actuator.release('manual');
    const h = dev.image.holding;
    assert.equal(h.get(1082), 0, 'Grid-First-Fenster aus (Entladen ins Netz endet)');
    assert.equal(h.get(1102), 0, 'Battery-First-Fenster aus');
    assert.deepEqual([h.get(1070), h.get(1071)], CUSTOMER.gridParams);
    assert.deepEqual([h.get(1090), h.get(1091), h.get(1092)], CUSTOMER.batParams);
    assert.equal(rig.actuator.status().owns, false);
  } finally { await done(); }
});

test('growatt-sph: abgebrochener Wechsel, erfolgreiche Wiederholung, dann fällt das Gerät zurück → auch Battery-First-Werte zurück (Gegenprüfung 394b3f40 P2)', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
    let dropped = false;
    dev.dropReply = (w) => { if (w.address === 1080 && !dropped) { dropped = true; return true; } return false; };
    for (let i = 0; i < 30 && !dropped; i += 1) await runTicks(rig, 1, { stepMs: 30000, setpointW: -2000 });
    assert.ok(dropped);
    dev.dropReply = null;
    await runTicks(rig, 2, { stepMs: 30000, setpointW: -2000 }); // Wiederholung mit unbekanntem Vorgänger gelingt
    const h = dev.image.holding;
    assert.equal(h.get(1082), 1, 'Grid First aktiv');
    assert.equal(rig.actuator.status().owns, true);
    h.set(1082, 0); // App schaltet DVhubs Grid-First-Fenster aus
    rig.advance(70000); await rig.poll(); await rig.actuator.tick();
    await rig.actuator.release('manual');
    assert.deepEqual([h.get(1090), h.get(1091), h.get(1092)], CUSTOMER.batParams, 'Battery-First-Raten des Kunden zurück');
    assert.deepEqual([h.get(1100), h.get(1101)], [0, 0], 'Battery-First-Fensterzeiten zurück');
    assert.deepEqual([h.get(1070), h.get(1071)], CUSTOMER.gridParams, 'Grid-First-Raten des Kunden zurück');
  } finally { await done(); }
});

test('growatt-sph: verlorene Bestätigung bei Ratenänderung, Kunde schaltet Battery-First-Fenster ein → DVhub schaltet es nicht aus (Gegenprüfung 394b3f40 P3)', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', -2000, 'eos');
    const h = dev.image.holding;
    assert.equal(h.get(1082), 1, 'Grid First aktiv');
    let dropped = false;
    dev.dropReply = (w) => { if (w.address === 1070 && !dropped) { dropped = true; return true; } return false; };
    for (let i = 0; i < 40 && !dropped; i += 1) await runTicks(rig, 1, { stepMs: 30000, setpointW: -4000 });
    assert.ok(dropped, 'Ratenänderung geschrieben, Antwort verloren');
    dev.dropReply = null;
    h.set(1100, 1 << 8); h.set(1101, 2 << 8); h.set(1102, 1); // Kunde: Battery First 01:00–02:00
    const before = dev.writes.length;
    await runTicks(rig, 3, { stepMs: 30000, setpointW: -4000 });
    assert.equal(h.get(1102), 1, 'Kundenfenster bleibt an');
    assert.ok(!dev.writes.slice(before).some((w) => w.address === 1102), 'kein Write auf 1102');
    assert.equal(h.get(1082), 0, 'DVhubs Grid-First-Fenster aus (fremd → eigenes zurück)');
    assert.equal(rig.actuator.status().owns, false);
  } finally { await done(); }
});

test('growatt-sph: abgebrochener Wechsel auf Grid First, Wiederholung in die Gegenrichtung → DVhubs Grid-First-Fenster aus, Kundenwerte zurück (Gegenprüfung f7163cde P1)', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
    let dropped = false;
    dev.dropReply = (w) => { if (w.address === 1080 && !dropped) { dropped = true; return true; } return false; };
    for (let i = 0; i < 30 && !dropped; i += 1) await runTicks(rig, 1, { stepMs: 30000, setpointW: -2000 });
    assert.ok(dropped);
    dev.dropReply = null;
    const h = dev.image.holding;
    assert.equal(h.get(1082), 1, 'das Grid-First-Fenster wirkt am Gerät');
    await runTicks(rig, 2, { stepMs: 30000, setpointW: 3000 }); // Soll dreht zurück auf Netzladen
    assert.equal(h.get(1082), 0, 'DVhubs Grid-First-Fenster aus (kein Entladen ins Netz ohne Ende)');
    assert.equal(h.get(1102), 1, 'Battery First aktiv');
    assert.equal(rig.actuator.status().owns, true);
    await rig.actuator.release('manual');
    assert.deepEqual([h.get(1070), h.get(1071)], CUSTOMER.gridParams, 'Grid-First-Raten des Kunden zurück');
    assert.deepEqual([h.get(1090), h.get(1091), h.get(1092)], CUSTOMER.batParams, 'Battery-First-Raten des Kunden zurück');
    assert.equal(h.get(1082), 0); assert.equal(h.get(1102), 0);
  } finally { await done(); }
});

test('growatt-sph: verlorene Antwort schon auf die Grid-First-Raten, Wiederholung mit Battery First, dann fällt das Gerät zurück → Grid-First-Raten des Kunden zurück (Gegenprüfung f7163cde)', async () => {
  const { dev, rig, done } = await setup();
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
    let dropped = false;
    dev.dropReply = (w) => { if (w.address === 1070 && !dropped) { dropped = true; return true; } return false; };
    for (let i = 0; i < 30 && !dropped; i += 1) await runTicks(rig, 1, { stepMs: 30000, setpointW: -2000 });
    assert.ok(dropped);
    dev.dropReply = null;
    const h = dev.image.holding;
    await runTicks(rig, 2, { stepMs: 30000, setpointW: 3000 }); // zurück auf Netzladen, gelingt
    assert.equal(h.get(1102), 1, 'Battery First aktiv');
    assert.equal(rig.actuator.status().owns, true);
    h.set(1102, 0); // App schaltet DVhubs Battery-First-Fenster aus
    rig.advance(70000); await rig.poll(); await rig.actuator.tick();
    await rig.actuator.release('manual');
    assert.deepEqual([h.get(1070), h.get(1071)], CUSTOMER.gridParams, 'Grid-First-Raten des Kunden zurück');
    assert.deepEqual([h.get(1090), h.get(1091), h.get(1092)], CUSTOMER.batParams, 'Battery-First-Raten des Kunden zurück');
  } finally { await done(); }
});

test('growatt-sph: DVhub-Neustart mitten im abgebrochenen Wechsel → Schreib-Historie aus dem Store, Grid-First-Fenster aus, Kundenwerte zurück (Gegenprüfung f7163cde)', async () => {
  const { dev, rig, done } = await setup();
  let again = null;
  try {
    await rig.actuator.applySetpoint('gridSetpointW', 3000, 'eos');
    let dropped = false;
    dev.dropReply = (w) => { if (w.address === 1080 && !dropped) { dropped = true; return true; } return false; };
    for (let i = 0; i < 30 && !dropped; i += 1) await runTicks(rig, 1, { stepMs: 30000, setpointW: -2000 });
    assert.ok(dropped);
    dev.dropReply = null;
    again = buildActuatorRig({ profile: 'growatt-sph', name: 'growatt-sph', dev, statePath: rig.statePath, cfgOver: { optimizer: { maxChargeW: P_MAX, maxDischargeW: P_MAX, hardFloorSocPct: 10 } } });
    await again.poll();
    assert.equal(again.actuator.status().owns, true);
    await runTicks(again, 2, { stepMs: 30000, setpointW: 3000 });
    const h = dev.image.holding;
    assert.equal(h.get(1082), 0, 'DVhubs Grid-First-Fenster aus');
    assert.equal(h.get(1102), 1, 'Battery First aktiv');
    h.set(1102, 0); // App schaltet DVhubs Fenster aus
    again.advance(70000); await again.poll(); await again.actuator.tick();
    await again.actuator.release('manual');
    assert.deepEqual([h.get(1070), h.get(1071)], CUSTOMER.gridParams, 'Grid-First-Raten des Kunden zurück');
    assert.deepEqual([h.get(1090), h.get(1091), h.get(1092)], CUSTOMER.batParams, 'Battery-First-Raten des Kunden zurück');
  } finally { if (again) await again.transport.destroy(); await done(); }
});

test('growatt-sph: viele Fehlversuche verdrängen den Wert nicht, der noch im Gerät steht (Gegenprüfung 7929534d)', async () => {
  const { createGrowattSphDriver } = await import('../services/inverter/actuators/growatt-sph.js');
  const d = createGrowattSphDriver();
  let known = d.noteAttempt(null, { mode: 'gridFirst', ratePct: 30, stopSocPct: 10 });
  for (let r = 40; r <= 100; r += 10) known = d.noteAttempt(known, { mode: 'gridFirst', ratePct: r, stopSocPct: 10 });
  const writes = [];
  const holding = new Map([[1070, 30], [1071, 10], [1090, 60], [1091, 95], [1092, 0]]);
  for (let a = 1080; a <= 1088; a += 1) holding.set(a, 0);
  for (let a = 1100; a <= 1108; a += 1) holding.set(a, 0);
  for (let a = 1017; a <= 1034; a += 1) holding.set(a, 0);
  const io = {
    read: async (_fc, addr, n) => Array.from({ length: n }, (_, i) => holding.get(addr + i) ?? 0),
    write: async (_p, w) => { writes.push(w); w.words.forEach((v, i) => holding.set(w.address + i, v)); },
  };
  await d.cleanup(io, { gridParams: CUSTOMER.gridParams, gridSlot: [0, 0, 0], batParams: CUSTOMER.batParams, batSlot: [0, 0, 0] }, { mode: 'gridFirst', ...known });
  assert.deepEqual([holding.get(1070), holding.get(1071)], CUSTOMER.gridParams);
});

// Prüfung akku-sammel P2-5: weniger Netzladen darf nicht 10 min warten.
test('growatt-sph: Sollwert sinkt deutlich (≥ 20 %-Punkte) → neue Rate sofort, nicht erst nach der Haltezeit', async () => {
  const { dev, rig, done } = await setup();
  try {
    await runTicks(rig, 1, { stepMs: 30000, setpointW: 6000 });
    const before = dev.writes.filter((w) => w.address === 1090).at(-1)?.words[0];
    const n0 = dev.writes.length;
    await runTicks(rig, 1, { stepMs: 30000, setpointW: 1500 });
    const after = dev.writes.slice(n0).filter((w) => w.address === 1090).at(-1)?.words[0];
    assert.ok(after != null && after <= before - 20, `Rate ${before} → ${after}`);
  } finally { await done(); }
});

test('growatt-sph: Sollwert fällt ins Band → Battery First sofort aus (kein Netzladen bis zum Ende der Haltezeit)', async () => {
  const { dev, rig, done } = await setup();
  try {
    await runTicks(rig, 1, { stepMs: 30000, setpointW: 4000 });
    assert.equal(dev.image.holding.get(1102), 1);
    await runTicks(rig, 1, { stepMs: 30000, setpointW: 0 });
    assert.equal(dev.image.holding.get(1102), 0, 'Fenster aus');
  } finally { await done(); }
});
