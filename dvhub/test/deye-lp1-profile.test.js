// Deye LP1 (Niedervolt, 1-phasig) — mitgeliefertes Nur-Lese-Profil hersteller/deye-lp1.json.
// Echter Ladeweg (loadConfigFile), echter Poller (createPoller/pointFromRegs/Zähler-Standardweg) gegen ein
// synthetisches LP1-Registerbild, echter Evaluator für die Schreibwege, echtes Hersteller-Dropdown.
// LP1 hat eine eigene Karte (150–200); Belege nur Community (kellerza single_phase.py, evcc deye-storage.yaml).
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { loadConfigFile } from '../config-model.js';
import { createPoller } from '../polling.js';
import { listManufacturerProfiles } from '../routes-api.js';
import { registerCurtailmentTests } from './helpers/curtailment-profile-rig.js';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ID = 'deye-lp1';
const SHIPPED = path.join(HERE, '..', 'hersteller', `${ID}.json`);
const SHIPPED_VICTRON = path.join(HERE, '..', 'hersteller', 'victron.json');

// Wie auf einer Box: das Profil liegt neben der mitgelieferten victron.json. `editProfile` ändert eine Kopie
// (nur für die Gegenprobe im Draht-Test).
function setup(config = {}, editProfile = null) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), `dvhub-${ID}-`));
  fs.mkdirSync(path.join(dir, 'hersteller'));
  const profile = JSON.parse(fs.readFileSync(SHIPPED, 'utf8'));
  if (editProfile) editProfile(profile);
  fs.writeFileSync(path.join(dir, 'hersteller', `${ID}.json`), JSON.stringify(profile, null, 2));
  fs.copyFileSync(SHIPPED_VICTRON, path.join(dir, 'hersteller', 'victron.json'));
  const configPath = path.join(dir, 'config.json');
  fs.writeFileSync(configPath, JSON.stringify({
    manufacturer: ID,
    gridPositiveMeans: 'grid_import',
    victron: { host: '192.0.2.72' },
    // Betreiber hat „Aktive Anlagensteuerung“ und Negativpreis-Schutz an — das Lese-Profil darf trotzdem nichts tun.
    dvControl: { enabled: true, negativePriceProtection: { enabled: true } },
    ...config
  }));
  return configPath;
}

const u16 = (v) => (v < 0 ? 0x10000 + v : v);

// Synthetisches LP1-Registerbild (Rohwerte, alles 1 W).
function lp1Image({ battRaw = 1500, grid = -2300, load = 1650 } = {}) {
  return new Map([
    [169, u16(grid)],                              // Netz (Grid power), S16
    [178, u16(load)],                              // Hauslast, S16
    [184, 81],                                     // SoC 81 %
    [186, 2100], [187, 1900], [188, 350], [189, 0], // PV1–4
    [190, u16(battRaw)],                           // Akku „output power“, S16
  ]);
}

function mockTransport(image) {
  const reads = [];
  const writes = [];
  return {
    type: 'modbus',
    reads,
    writes,
    async mbRequest(conf) {
      reads.push({ fc: conf.fc, address: Number(conf.address), quantity: conf.quantity ?? 1, unitId: conf.unitId, host: conf.host });
      const regs = [];
      for (let i = 0; i < (conf.quantity ?? 1); i += 1) {
        const addr = Number(conf.address) + i;
        if (!image.has(addr)) throw new Error(`illegal read @${addr}`);
        regs.push(image.get(addr));
      }
      return regs;
    },
    async mbWriteSingle({ address, value }) { writes.push([address, value]); },
    async mbWriteMultiple({ address, values }) { writes.push([address, values]); },
  };
}

async function pollOnce(cfg, image) {
  cfg.epex = { timezone: 'UTC' };
  cfg.userEnergyPricing = {};
  const state = {
    meter: { ok: false, updatedAt: 0, raw: [], grid_l1_w: 0, grid_l2_w: 0, grid_l3_w: 0, grid_total_w: 0, error: null },
    victron: { errors: {}, updatedAt: 0, fieldUpdatedAt: {} },
    dvRegs: new Array(8).fill(0),
    energy: { day: '2026-11-18', importWh: 0, exportWh: 0, costEur: 0, revenueEur: 0, lastTs: 0 },
  };
  const transport = mockTransport(image);
  const poller = createPoller({
    state,
    getCfg: () => cfg,
    transport,
    pushLog: () => {},
    energyPath: path.join(fs.mkdtempSync(path.join(os.tmpdir(), `dvhub-${ID}-energy-`)), 'energy.json'),
    onPollComplete: () => {},
    epexNowNext: () => ({ current: { ct_kwh: 0 } }),
  });
  await poller.requestPoll();
  return { state, transport };
}

// --- Profil -----------------------------------------------------------------------------------------------------

test('Laden: gültig, Modbus über Gateway, LP1-Karte (150–200), Verbindung aus dem Profil', () => {
  const loaded = loadConfigFile(setup());
  assert.equal(loaded.valid, true);
  assert.equal(loaded.manufacturerProfileError, null);
  assert.equal(loaded.persistedConfig.manufacturer, ID);
  const cfg = loaded.effectiveConfig;
  assert.equal(cfg.writeSafety, undefined);
  assert.equal(cfg.victron.transport, 'modbus');
  assert.equal(cfg.victron.port, 502);
  assert.equal(cfg.victron.unitId, 1);
  assert.deepEqual([cfg.meter.fc, cfg.meter.address, cfg.meter.quantity, cfg.meter.readType], [3, 169, 1, undefined]);
  assert.equal(cfg.meter.host, '192.0.2.72');
  assert.deepEqual(Object.keys(cfg.points).sort(), ['batteryPowerW', 'pvPowerW', 'selfConsumptionW', 'soc']);
  for (const p of Object.values(cfg.points)) {
    assert.equal(p.fc, 3, 'Deye: nur FC 03 lesbar');
    assert.ok(p.address >= 150 && p.address <= 200, `LP1-Karte, nicht die LP3/HP3-Karte (${p.address})`);
    assert.equal(p.host, '192.0.2.72');
    assert.equal(p.unitId, 1);
  }
  // Schreiben nur am erkannten Gerät (Gegenprüfung cb4ae2fc P2).
  assert.deepEqual([cfg.identify.kind, cfg.identify.requiredForWrites, cfg.identify.address, cfg.identify.accept], ['register', true, 0, [0x0300, 0x0003]]);
});

// --- Dekodieren über den echten Poller ------------------------------------------------------------------------------

test('Poller: Akku-Vorzeichen gedreht (190 positiv = Entladen → negativ), Einspeisung, PV-Summe, Last', async () => {
  const cfg = loadConfigFile(setup()).effectiveConfig;
  const { state, transport } = await pollOnce(cfg, lp1Image());

  assert.deepEqual(state.victron.errors, {}, 'jede Lesung trifft ein Register des Bildes');
  assert.equal(state.victron.soc, 81);
  // 190 roh +1500 → „output“ 1500 W = Akku gibt ab → DVhub −1500 (Entladen).
  assert.equal(state.victron.batteryPowerW, -1500);
  assert.equal(state.victron.batteryDischargeW, 1500);
  assert.equal(state.victron.batteryChargeW, 0);
  assert.equal(state.victron.pvPowerW, 4350);          // 2100 + 1900 + 350 + 0
  assert.equal(state.victron.selfConsumptionW, 1650);
  // 169 roh −2300 (S16), Bezug positiv → 2300 W Einspeisung, eine Phase
  assert.equal(state.meter.ok, true);
  assert.equal(state.meter.grid_total_w, -2300);
  assert.deepEqual([state.meter.grid_l1_w, state.meter.grid_l2_w, state.meter.grid_l3_w], [-2300, 0, 0]);
  assert.equal(state.victron.gridExportW, 2300);
  assert.equal(state.victron.gridImportW, 0);

  // Gelesen werden genau die Profilregister (FC 3, Unit 1) — kein Victron-Register, kein 172, keine LP3-Karte.
  const addrs = [...new Set(transport.reads.map((r) => r.address))].sort((a, b) => a - b);
  assert.deepEqual(addrs, [0, 169, 178, 184, 186, 190], 'Profilregister + Gerätekennung (Register 0)');
  assert.ok(transport.reads.every((r) => r.fc === 3 && r.unitId === 1 && r.host === '192.0.2.72'));
});

test('Poller: Laden (190 negativ) wird positiv; Netzbezug; 1 W ohne HV-Skala', async () => {
  const cfg = loadConfigFile(setup()).effectiveConfig;
  const { state } = await pollOnce(cfg, lp1Image({ battRaw: -3200, grid: 870 }));
  assert.equal(state.victron.batteryPowerW, 3200);
  assert.equal(state.victron.batteryChargeW, 3200);
  assert.equal(state.meter.grid_total_w, 870);
  assert.equal(state.victron.gridImportW, 870);
});

// --- Beta-Gate -------------------------------------------------------------------------------------------------

test('Dropdown: im Stable-Kanal ausgeblendet, im Bleeding-Edge-Kanal sichtbar, aktiv immer sichtbar', () => {
  const configPath = setup();
  const ctx = (updateChannel, manufacturer = 'victron') => ({
    getConfigPath: () => configPath,
    getRawCfg: () => ({ updateChannel, manufacturer }),
  });
  const values = (c) => listManufacturerProfiles(c).map((o) => o.value);
  assert.ok(!values(ctx('stable')).includes(ID), 'stable: ausgeblendet');
  const dev = listManufacturerProfiles(ctx('dev')).find((o) => o.value === ID);
  assert.ok(dev, 'dev: sichtbar');
  assert.equal(dev.beta, true);
  assert.match(dev.label, /LP1.*Anzeige \+ Abregelung/);
  assert.ok(values(ctx('stable', ID)).includes(ID), 'aktives Profil fällt nie aus der Liste');
});

// --- Abregelung (Beta, 04.12.2026): sichern → sperren → genau zurückstellen; keine Akku-Steuerung ---------------------
registerCurtailmentTests({
  id: ID, flag: 'dontFeedExcessAcPv', fc: 16, labelVendor: /Deye.*LP1/,
  customer: { workMode: 1 },
  block: { workMode: 2 },
});
