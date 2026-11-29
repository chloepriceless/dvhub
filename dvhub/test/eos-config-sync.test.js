// test/eos-config-sync.test.js — Phase 22 (2026-05-24).
//
// Verifies the DVhub→EOS config-builder functions for grid-arbitrage gating,
// dynamic-pricing pass-through, and slot-resolution selection. These three
// concerns are the new surface area that Phase 22 added on top of the
// hardware-spec sync introduced in Phase 21.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';

import http from 'node:http';

import {
  buildEosBatteries,
  buildEosInverters,
  buildEosOptimization,
  buildEosElectricVehicles,
  pickGeneticSizing,
  pickEmsIntervalSec,
  createEosConfigSync,
} from '../services/optimizer/eos-config-sync.js';

// GET /v1/config eines EOS 0.4 (gekürzt auf die Erkennungsmerkmale). Ohne
// sie gilt das Mock-EOS als alte Fassung, und der Abgleich schreibt nichts.
const EOS04_CONFIG = {
  optimization: { genetic: { interval_sec: 3600 } },
  feedintariff: { direct_marketing_enabled: false },
  devices: { batteries: { battery1: {} }, electric_vehicles: {}, home_appliances: {} },
};

// Minimal mock EOS server — captures {method, url} per request, 200-OKs all.
// `failUrls` simuliert ein EOS, das einen PUT ablehnt.
function createMockEos(failUrls = [], getConfigBody = EOS04_CONFIG) {
  const requests = [];
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      let raw = '';
      req.on('data', (chunk) => { raw += chunk; });
      req.on('end', () => {
        let body;
        try { body = raw ? JSON.parse(raw) : undefined; } catch { body = raw; }
        requests.push({ method: req.method, url: req.url, body });
        if (failUrls.includes(req.url)) {
          res.writeHead(422, { 'Content-Type': 'application/json' });
          res.end(JSON.stringify({ detail: 'unknown config key' }));
          return;
        }
        // Kapabilitäts-Probe: GET /v1/config kann eine device-Map-Config
        // zurückgeben, um EOS 0.4 (deviceMap) zu simulieren.
        if (getConfigBody && req.method === 'GET' && req.url === '/v1/config') {
          res.writeHead(200, { 'Content-Type': 'application/json' });
          res.end(JSON.stringify(getConfigBody));
          return;
        }
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: true }));
      });
    });
    server.listen(0, '127.0.0.1', () => {
      resolve({ port: server.address().port, requests, close: () => new Promise((r) => server.close(r)) });
    });
  });
}

const STD_CFG = {
  optimizer: {
    batteryCapacityWh: 43000,
    maxChargeW: 18000,
    roundTripEfficiency: 0.92,
    minSocPct: 5,
    maxSocPct: 100,
  },
};

test('buildEosBatteries: charge_rates = [1.0] when allowGridCharge=false (default)', () => {
  const bat = buildEosBatteries(STD_CFG)[0];
  assert.deepEqual(bat.charge_rates, [1.0]);
  assert.equal(bat.capacity_wh, 43000);
  assert.equal(bat.max_charge_power_w, 18000);
});

test('buildEosBatteries: charge_rates = [1.0] when allowGridCharge=true but no MisPel', () => {
  const cfg = { ...STD_CFG, optimizer: { ...STD_CFG.optimizer, allowGridCharge: true } };
  const bat = buildEosBatteries(cfg)[0];
  // Without MisPel pauschal/abgrenzung, grid arbitrage is §14a-illegal — gate blocks.
  assert.deepEqual(bat.charge_rates, [1.0]);
});

test('Nur Netzspeicher: Netzladen haengt allein am Schalter (Laderaten + AC-Ladeleistung)', () => {
  const on = { ...STD_CFG, optimizer: { ...STD_CFG.optimizer, allowGridCharge: true, gridStorageOnly: true, maxChargeW: 12000 } };
  assert.equal(buildEosBatteries(on)[0].charge_rates.length > 1, true);
  assert.equal(buildEosInverters(on)[0].max_ac_charge_power_w, 12000);
  const off = { ...STD_CFG, optimizer: { ...STD_CFG.optimizer, allowGridCharge: false, gridStorageOnly: true, maxChargeW: 12000 } };
  assert.deepEqual(buildEosBatteries(off)[0].charge_rates, [1.0]);
  assert.equal(buildEosInverters(off)[0].max_ac_charge_power_w, 0);
});

test('buildEosBatteries: full 11-step charge_rates when allowGridCharge=true AND mispel.mode=pauschal', () => {
  const cfg = {
    ...STD_CFG,
    optimizer: {
      ...STD_CFG.optimizer,
      allowGridCharge: true,
      mispel: { mode: 'pauschal' },
    },
  };
  const bat = buildEosBatteries(cfg)[0];
  assert.equal(bat.charge_rates.length, 11);
  assert.deepEqual(bat.charge_rates, [0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0]);
});

test('buildEosBatteries: full charge_rates also for mispel.mode=abgrenzung', () => {
  const cfg = {
    ...STD_CFG,
    optimizer: {
      ...STD_CFG.optimizer,
      allowGridCharge: true,
      mispel: { mode: 'abgrenzung' },
    },
  };
  const bat = buildEosBatteries(cfg)[0];
  assert.equal(bat.charge_rates.length, 11);
});

test('buildEosOptimization: defaults to interval=3600 when unset', () => {
  assert.deepEqual(buildEosOptimization({}), { interval: 3600 });
});

test('buildEosOptimization: accepts 900 / 1800 / 3600 as valid intervals', () => {
  for (const i of [900, 1800, 3600]) {
    const cfg = { optimizer: { eosOptimizationIntervalSec: i } };
    assert.equal(buildEosOptimization(cfg).interval, i, `interval ${i} should pass through`);
  }
});

test('buildEosOptimization: rejects invalid intervals and falls back to 3600', () => {
  for (const bad of [60, 300, 7200, null, 'fifteen']) {
    const cfg = { optimizer: { eosOptimizationIntervalSec: bad } };
    assert.equal(buildEosOptimization(cfg).interval, 3600, `interval ${bad} should clamp to 3600`);
  }
});

test('buildEosInverters: max_ac_charge_power_w HARD-DISABLED to 0 when grid-arbitrage NOT licensed (§14a)', () => {
  // T-0080: STD_CFG carries maxChargeW=18000 but no allowGridCharge/mispel, so AC
  // grid→battery charging is §14a-illegal for a vanilla self-consumption operator.
  // buildEosInverters must report 0 (a886317 hard-disable) so EOS' genetic can
  // never pencil in a grid→battery transfer. This was a FALSE-NEGATIVE: the old
  // assertion expected 18000, so a regression that re-enabled illegal grid-charge
  // (dropping the gridChargeAllowed gate) would have passed unnoticed.
  const inv = buildEosInverters(STD_CFG)[0];
  assert.equal(inv.max_ac_charge_power_w, 0);
  assert.equal(inv.battery_id, 'battery1');
});

test('buildEosInverters: max_ac_charge_power_w = maxChargeW when grid-arbitrage IS licensed', () => {
  // Positive case: explicit allowGridCharge + a MisPel mode = the operator is
  // licensed for grid arbitrage → the 18000 W AC-charge cap passes through.
  const cfg = { optimizer: { ...STD_CFG.optimizer, allowGridCharge: true, mispel: { mode: 'pauschal' } } };
  assert.equal(buildEosInverters(cfg)[0].max_ac_charge_power_w, 18000);
});

test('buildEosInverters: max_power_w = inverterMaxPowerW (AC grid-connection cap) when set', () => {
  const cfg = { optimizer: { ...STD_CFG.optimizer, inverterMaxPowerW: 29000, mispel: { pvKwp: 29.7 } } };
  assert.equal(buildEosInverters(cfg)[0].max_power_w, 29000);
});

// Support-Fall 2026-10-15 (GoodWe 29,9 kW, 36 kWp): ohne GUI-Feld landete
// jede Anlage bei 10 kW, und die MiSpeL-kWp (Grünstrom-Grenze, fachfremd)
// verstellten still die EOS-Planung. Jetzt: GUI-Feld → sonst 10 kW Standard.
test('buildEosInverters: MiSpeL-kWp verstellen max_power_w nicht mehr', () => {
  const cfg = { optimizer: { ...STD_CFG.optimizer, mispel: { pvKwp: 29.7 } } };
  assert.equal(buildEosInverters(cfg)[0].max_power_w, 10000);
});

test('buildEosInverters: ohne Eintrag 10000 W, PV-kWp der Prognose zählen nicht', () => {
  assert.equal(buildEosInverters({ optimizer: {} })[0].max_power_w, 10000);
  assert.equal(buildEosInverters({ optimizer: {}, forecast: { pv: { totalKwp: 36 } } })[0].max_power_w, 10000);
});

test('buildEosInverters: leeres Feld (null, "" oder 0) → 10000 W, nicht 0', () => {
  for (const v of [null, '', 0]) {
    assert.equal(buildEosInverters({ optimizer: { inverterMaxPowerW: v } })[0].max_power_w, 10000, `Wert ${JSON.stringify(v)}`);
  }
});

test('buildEosInverters: system.power.inverterMaxPowerW geht vor optimizer.*', () => {
  const cfg = { system: { power: { inverterMaxPowerW: 29900 } }, optimizer: { inverterMaxPowerW: 24000 } };
  assert.equal(buildEosInverters(cfg)[0].max_power_w, 29900);
});

test('buildEosBatteries: max_charge_power_w prefers maxDischargeW (AC discharge cap) over maxChargeW', () => {
  const cfg = { optimizer: { ...STD_CFG.optimizer, maxChargeW: 18000, maxDischargeW: 16000 } };
  // EOS uses one power cap for both directions; the battery→grid export must
  // honour the AC discharge limit, so maxDischargeW wins.
  assert.equal(buildEosBatteries(cfg)[0].max_charge_power_w, 16000);
});

test('pickGeneticSizing: full upstream sizing at all resolutions', () => {
  // Operator preference: full-quality plan + slower EMS-tick beats a degraded
  // plan with a faster tick at sub-hourly slot resolutions. ems.interval
  // scales out so the genetic loop never overlaps with the next tick.
  // Standard 200 seit 1.0.10 (Christin 05.11.2026: „bei unseren normalen
  // Installationen bei 200 bleiben“; vorher fiel ein leeres Feld auf 400).
  assert.deepEqual(pickGeneticSizing(3600), { generations: 200, individuals: 300 });
  assert.deepEqual(pickGeneticSizing(1800), { generations: 200, individuals: 300 });
  assert.deepEqual(pickGeneticSizing(900),  { generations: 200, individuals: 300 });
  assert.deepEqual(pickGeneticSizing(7200), { generations: 200, individuals: 300 });
  // optimizer.eosGeneticGenerations: 50–1000, 0/leer = 200
  assert.deepEqual(pickGeneticSizing(900, 400), { generations: 400, individuals: 300 });
  assert.deepEqual(pickGeneticSizing(900, 0), { generations: 200, individuals: 300 });
  assert.deepEqual(pickGeneticSizing(900, 10), { generations: 50, individuals: 300 });
  assert.deepEqual(pickGeneticSizing(900, 5000), { generations: 1000, individuals: 300 });
});

test('pickEmsIntervalSec: stretches at finer slot resolutions', () => {
  // hourly: stay at EOS upstream default 300s
  assert.equal(pickEmsIntervalSec(3600), 300);
  // 30-min: 1800s tick
  assert.equal(pickEmsIntervalSec(1800), 1800);
  // 15-min: stretch to 3600s — one high-quality run per hour
  assert.equal(pickEmsIntervalSec(900), 3600);
  // unknown interval: hourly default
  assert.equal(pickEmsIntervalSec(7200), 300);
});

test('pickEmsIntervalSec: operator override decouples ems tick from slot resolution', () => {
  // 15-min slots BUT operator wants a 30-min re-plan tick → override wins, slots untouched
  assert.equal(pickEmsIntervalSec(900, 1800), 1800);
  // override applies regardless of slot resolution
  assert.equal(pickEmsIntervalSec(3600, 1800), 1800);
  assert.equal(pickEmsIntervalSec(900, 900), 900);
  // clamped to [300, 7200]
  assert.equal(pickEmsIntervalSec(900, 60), 300);
  assert.equal(pickEmsIntervalSec(900, 99999), 7200);
  // 0 / non-finite / negative → fall back to the auto value
  assert.equal(pickEmsIntervalSec(900, 0), 3600);
  assert.equal(pickEmsIntervalSec(900, undefined), 3600);
  assert.equal(pickEmsIntervalSec(900, NaN), 3600);
  assert.equal(pickEmsIntervalSec(900, -5), 3600);
});

test('buildEosElectricVehicles returns one ev11 with config overrides', () => {
  const def = buildEosElectricVehicles({});
  assert.equal(def.length, 1);
  assert.equal(def[0].device_id, 'ev11');
  assert.equal(def[0].capacity_wh, 50000);
  assert.equal(def[0].min_soc_percentage, 70);
  // Seit 1.0.10 nur Stufen, die die Wallbox fahren kann: 5 kW dreiphasig, 6 A
  // Mindeststrom = 4,14 kW → erst ab 0,9 (eos-evcc-bridge.js evChargeRates).
  assert.deepEqual(def[0].charge_rates, [0, 0.9, 1]);

  const over = buildEosElectricVehicles({ optimizer: { evCapacityWh: 75000, evMaxChargeW: 11000, evMinSocPct: 50 } });
  assert.equal(over[0].capacity_wh, 75000);
  assert.equal(over[0].max_charge_power_w, 11000);
  assert.equal(over[0].min_soc_percentage, 50);
});

// --- Phantom-Spülmaschine (2026-07-29): EOS must be told there are no home
// appliances, otherwise it invents "dishwasher1" (2000 Wh / 3 h) and adds that
// phantom load on top of the LoadImport forecast. See the block comment in
// eos-config-sync.js and geneticparams.py:576-605 / :614.
test('sync(): disables home appliances so EOS cannot invent a phantom dishwasher', async () => {
  const mock = await createMockEos();
  try {
    const ctx = {
      getCfg: () => ({
        ...STD_CFG,
        optimizer: {
          ...STD_CFG.optimizer,
          eosProxy: { enabled: true, url: `http://127.0.0.1:${mock.port}` },
        },
      }),
      pushLog: () => {},
      state: {},
    };
    const res = await createEosConfigSync(ctx).sync();
    assert.equal(res.ok, true, `sync failed: ${JSON.stringify(res.errors)}`);

    const maxPut = mock.requests.find(
      (r) => r.method === 'PUT' && r.url === '/v1/config/devices/max_home_appliances',
    );
    const listPut = mock.requests.find(
      (r) => r.method === 'PUT' && r.url === '/v1/config/devices/home_appliances',
    );

    assert.ok(maxPut, 'devices/max_home_appliances must be synced, never left unset');
    assert.equal(maxPut.body, 0, 'max_home_appliances must be 0 (geneticparams.py:579)');

    // EOS 0.4: die Abbildung wird NACH der 0 mitgeleert (siehe nächster Test).
    assert.ok(listPut, 'devices/home_appliances wird mitgeleert');
    assert.deepEqual(listPut.body, {});
    assert.ok(mock.requests.indexOf(maxPut) < mock.requests.indexOf(listPut), 'max zuerst');
  } finally {
    await mock.close();
  }
});

// HANDOFF 2026-09-26 / live prod-Vorfall: EOS 0.4 (deviceMap) brach jeden Lauf mit
// "home_appliances exceeds configured maximum 0" ab, weil beim Löschen des letzten
// planbaren Geräts nur max=0 gesetzt, die Liste aber nicht geleert wurde. Der
// "keine Geräte"-Zweig MUSS die Abbildung auf {} leeren.
test('sync(): ohne Geräte wird home_appliances auf {} geleert (kein "exceeds maximum")', async () => {
  const mock = await createMockEos();
  try {
    const ctx = {
      getCfg: () => ({
        ...STD_CFG,
        devices: [], // keine planbaren Geräte
        optimizer: { ...STD_CFG.optimizer, eosProxy: { enabled: true, url: `http://127.0.0.1:${mock.port}` } },
      }),
      pushLog: () => {},
      state: {},
    };
    await createEosConfigSync(ctx).sync();
    const maxPut = mock.requests.find((r) => r.method === 'PUT' && r.url === '/v1/config/devices/max_home_appliances');
    const listPut = mock.requests.find((r) => r.method === 'PUT' && r.url === '/v1/config/devices/home_appliances');
    assert.ok(maxPut && maxPut.body === 0, 'max_home_appliances = 0');
    assert.ok(listPut, 'die Abbildung MUSS geleert werden');
    assert.deepEqual(listPut.body, {}, 'leere Map — kein Alteintrag bleibt stehen');
  } finally {
    await mock.close();
  }
});

// --- persist() (2026-06-28): snapshot synced config so it survives EOS restart ---
test('persist(): PUTs /v1/config/file when eosProxy enabled', async () => {
  const mock = await createMockEos();
  try {
    const ctx = {
      getCfg: () => ({ optimizer: { eosProxy: { enabled: true, url: `http://127.0.0.1:${mock.port}` } } }),
      pushLog: () => {},
      state: {},
    };
    const res = await createEosConfigSync(ctx).persist();
    assert.equal(res.ok, true);
    const persistPuts = mock.requests.filter((r) => r.method === 'PUT' && r.url === '/v1/config/file');
    assert.equal(persistPuts.length, 1, 'exactly one config-file persist PUT');
  } finally {
    await mock.close();
  }
});

test('persist(): no-op (no HTTP) when eosProxy disabled', async () => {
  const mock = await createMockEos();
  try {
    const ctx = {
      getCfg: () => ({ optimizer: { eosProxy: { enabled: false, url: `http://127.0.0.1:${mock.port}` } } }),
      pushLog: () => {},
      state: {},
    };
    const res = await createEosConfigSync(ctx).persist();
    assert.equal(res.ok, true);
    assert.equal(res.skipped, 'eosProxy.enabled=false');
    assert.equal(mock.requests.length, 0, 'no HTTP when disabled');
  } finally {
    await mock.close();
  }
});

// Erstplan-Wache vs. Boot-Abgleich (prod 2026-09-22): der Abgleich lief alle
// 20 s und setzte ems/interval jedes Mal auf 900 zurueck — der 60-s-Boost der
// Wache wirkte nie. Und persist() darf einen aktiven Boost nicht auf Platte
// schreiben, sonst rechnet EOS nach dem naechsten Neustart im Minutentakt.
test('sync(): aktiver Boost der Erstplan-Wache bleibt stehen', async () => {
  const mock = await createMockEos();
  try {
    const ctx = {
      getCfg: () => ({
        ...STD_CFG,
        optimizer: { ...STD_CFG.optimizer, eosProxy: { enabled: true, url: `http://127.0.0.1:${mock.port}` } },
      }),
      getEosEmsIntervalBoost: () => ({ boostSec: 60, restoreSec: 900 }),
      pushLog: () => {},
      state: {},
    };
    await createEosConfigSync(ctx).sync();
    const put = mock.requests.find((r) => r.method === 'PUT' && r.url === '/v1/config/ems/interval');
    assert.equal(put.body, 60);
  } finally {
    await mock.close();
  }
});

test('persist(): bei aktivem Boost Soll-Takt speichern, danach Boost zurueck', async () => {
  const mock = await createMockEos();
  try {
    const ctx = {
      getCfg: () => ({ optimizer: { eosProxy: { enabled: true, url: `http://127.0.0.1:${mock.port}` } } }),
      getEosEmsIntervalBoost: () => ({ boostSec: 60, restoreSec: 900 }),
      pushLog: () => {},
      state: {},
    };
    await createEosConfigSync(ctx).persist();
    const seq = mock.requests.filter((r) => r.method === 'PUT').map((r) => [r.url, r.body ?? null]);
    assert.deepEqual(seq, [
      ['/v1/config/ems/interval', 900],
      ['/v1/config/file', null],
      ['/v1/config/ems/interval', 60],
    ]);
  } finally {
    await mock.close();
  }
});

// Direktvermarktungs-Generalschalter (Christin 2026-08-07).
//
// Upstream-EOS leitet aus `feedintariff.direct_marketing_enabled` DREI Dinge ab
// (`genetic.py:2670-2677` + `:504`): DC-Charge-Optimierung, Battery-to-Grid-
// Export und die harte PV-Abregelung bei Negativpreis. Default ist FALSE.
// Ohne diesen PUT blieben alle drei still abgeschaltet — die Abregelung ist
// §51-Pflicht, keine Optimierung.
test('sync(): pusht den Direktvermarktungs-Schalter im Spot-Modus', async () => {
  const mock = await createMockEos();
  try {
    const ctx = {
      getCfg: () => ({
        ...STD_CFG,
        optimizer: {
          ...STD_CFG.optimizer,
          tariff: { feedInMode: 'spot' },
          eosProxy: { enabled: true, url: `http://127.0.0.1:${mock.port}` },
        },
      }),
      pushLog: () => {},
      state: {},
    };
    const res = await createEosConfigSync(ctx).sync();
    const put = mock.requests.find(
      (r) => r.method === 'PUT' && r.url === '/v1/config/feedintariff/direct_marketing_enabled',
    );
    assert.ok(put, 'direct_marketing_enabled muss gesendet werden');
    assert.equal(put.body, true);
    assert.ok(
      res.applied.includes('feedintariff/direct_marketing_enabled'),
      'Pflicht-Task, steht in applied',
    );
    assert.equal(res.ok, true);
  } finally {
    await mock.close();
  }
});

test('sync(): sendet false, wenn nicht im Spot-Modus', async () => {
  const mock = await createMockEos();
  try {
    const ctx = {
      getCfg: () => ({
        ...STD_CFG,
        optimizer: {
          ...STD_CFG.optimizer,
          tariff: { feedInMode: 'fixed' },
          eosProxy: { enabled: true, url: `http://127.0.0.1:${mock.port}` },
        },
      }),
      pushLog: () => {},
      state: {},
    };
    await createEosConfigSync(ctx).sync();
    const put = mock.requests.find(
      (r) => r.method === 'PUT' && r.url === '/v1/config/feedintariff/direct_marketing_enabled',
    );
    assert.ok(put, 'der Schalter wird auch im Fixed-Modus gesetzt, dann auf false');
    assert.equal(put.body, false);
  } finally {
    await mock.close();
  }
});

test('sync(): ein abgelehnter Direktvermarktungs-Schalter kippt den Gesamtstatus', async () => {
  // Auf EOS 0.4 kennt jede Instanz den Schlüssel — ein Fehlschlag ist ein
  // echter Fehler und darf nicht versteckt werden.
  const mock = await createMockEos(['/v1/config/feedintariff/direct_marketing_enabled']);
  try {
    const ctx = {
      getCfg: () => ({
        ...STD_CFG,
        optimizer: {
          ...STD_CFG.optimizer,
          tariff: { feedInMode: 'spot' },
          eosProxy: { enabled: true, url: `http://127.0.0.1:${mock.port}` },
        },
      }),
      pushLog: () => {},
      state: {},
    };
    const res = await createEosConfigSync(ctx).sync();
    assert.equal(res.ok, false);
    assert.ok(res.errors['feedintariff/direct_marketing_enabled']);
    assert.equal('appliedOptional' in res, false, 'keine optionalen Tasks mehr');
  } finally {
    await mock.close();
  }
});

test('Sync sendet nur Geändertes; nach invalidateSentConfig wieder alles', async () => {
  const puts = [];
  const server = http.createServer((req, res) => {
    req.on('data', () => {}); req.on('end', () => {
      if (req.method === 'GET' && req.url === '/v1/config') { res.writeHead(200); return res.end(JSON.stringify({ optimization: { algorithm: 'GENETIC', genetic: { interval_sec: 900 } }, feedintariff: { provider: null, direct_marketing_enabled: true }, devices: { batteries: { battery1: {} }, inverters: { inverter1: {} } }, elecprice: { provider: 'ElecPriceImport' } })); }
      if (req.method === 'GET' && req.url === '/v1/health') { res.writeHead(200); return res.end(JSON.stringify({ version: '0.4.0rc1' })); }
      if (req.method === 'PUT') puts.push(req.url);
      res.writeHead(200); res.end('{}');
    });
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  try {
    const cfg = { optimizer: { eosProxy: { enabled: true, url: `http://127.0.0.1:${server.address().port}` }, batteryCapacityWh: 10000, maxChargeW: 5000 } };
    const s = createEosConfigSync({ state: { victron: { minSocPct: 5 }, optimizer: {} }, pushLog: () => {}, getCfg: () => cfg });
    const first = await s.sync();
    const n1 = puts.length;
    assert.ok(n1 > 0 && first.ok);
    const second = await s.sync();
    assert.equal(puts.length, n1, 'unveränderte Werte gehen nicht erneut raus');
    assert.equal(second.unchanged, second.applied.length);
    cfg.optimizer.eosGeneticGenerations = 100; // Standard ist seit 1.0.10 200
    await s.sync();
    assert.deepEqual(puts.slice(n1), ['/v1/config/optimization/genetic/generations'], 'nur die geänderte Einstellung');
    s.invalidateSentConfig();
    await s.sync();
    assert.ok(puts.length >= 2 * n1, 'nach EOS-Neustart wieder alles');
  } finally {
    await new Promise((r) => server.close(r));
  }
});

// EOS-Neustart (29.11.2026): Der Merker für gesendete Werte muss vor dem ersten
// Abgleich weg sein, und ein Abgleich von davor darf ihn nicht wieder füllen.
test('EOS-Neustart: alles neu senden, Sperren und Grenzen zuerst', async (t) => {
  // `hold(url)` hält die Antwort auf einen PUT zurück, `fail(url)` beantwortet ihn mit 500.
  async function eos(t2, optimizer = {}) {
    const m = { puts: [], bodies: {}, hold: () => null, fail: () => false };
    const server = http.createServer((req, res) => {
      let raw = '';
      req.on('data', (d) => { raw += d; });
      req.on('end', async () => {
        const send = (code, obj) => { res.writeHead(code, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(obj)); };
        if (req.method === 'GET' && req.url === '/v1/config') return send(200, EOS04_CONFIG);
        if (req.method === 'GET') return send(200, { version: '0.4.0rc3' });
        const section = req.url.replace('/v1/config/', '');
        m.puts.push(section);
        m.bodies[section] = raw;
        if (m.fail(section)) return send(500, { detail: 'x' });
        await m.hold(section);
        return send(200, {});
      });
    });
    await new Promise((r) => server.listen(0, '127.0.0.1', r));
    t2.after(() => { server.closeAllConnections(); return new Promise((r) => server.close(r)); });
    const cfg = { optimizer: { eosProxy: { enabled: true, url: `http://127.0.0.1:${server.address().port}` }, batteryCapacityWh: 10000, maxChargeW: 5000, maxDischargeW: 5000, ...optimizer } };
    m.logs = [];
    m.sync = createEosConfigSync({ state: { victron: { minSocPct: 5 }, optimizer: {} }, pushLog: (ev, d) => m.logs.push({ ev, d }), getCfg: () => cfg });
    return m;
  }
  const PROTECT = ['ems/mode', 'feedintariff/direct_marketing_enabled', 'devices/max_inverters', 'devices/inverters'];

  await t.test('nach dem Neustart zuerst EOS-Takt aus, Netzstrom-Sperre und Wechselrichter', async (t2) => {
    const m = await eos(t2);
    assert.equal((await m.sync.sync()).ok, true);
    const normal = [...m.puts];
    assert.deepEqual(normal.slice(0, 4), ['devices/max_batteries', 'devices/max_inverters', 'devices/batteries', 'devices/inverters'], 'Normalfall unverändert');
    assert.equal(m.bodies['ems/mode'], '"DISABLED"');
    assert.equal(m.bodies['feedintariff/direct_marketing_enabled'], 'false');
    m.puts.length = 0;
    m.sync.invalidateSentConfig();
    assert.equal((await m.sync.sync()).ok, true);
    assert.deepEqual(m.puts.slice(0, 4), PROTECT);
    assert.deepEqual([...m.puts].sort(), [...normal].sort(), 'sonst genau dieselben Werte');
    assert.deepEqual(m.puts.filter((p) => !PROTECT.includes(p)), normal.filter((p) => !PROTECT.includes(p)), 'der Rest in gleicher Reihenfolge');
  });

  await t.test('rechnet EOS nach eigenem Takt, startet OPTIMIZATION nicht vor den Geräten', async (t2) => {
    const m = await eos(t2, { eosStartAfterPreviousRun: true });
    await m.sync.sync();
    m.puts.length = 0;
    m.sync.invalidateSentConfig();
    await m.sync.sync();
    assert.equal(m.bodies['ems/mode'], '"OPTIMIZATION"');
    assert.equal(m.puts[0], 'feedintariff/direct_marketing_enabled');
    assert.ok(m.puts.indexOf('ems/mode') > m.puts.indexOf('devices/batteries'));
  });

  await t.test('Abgleich von vor dem Neustart bricht ab und füllt den Merker nicht', async (t2) => {
    const m = await eos(t2);
    let release;
    const gate = new Promise((r) => { release = r; });
    let held = false;
    m.hold = (section) => (section === 'devices/batteries' && !held ? (held = true, gate) : null);
    const before = m.sync.sync();
    while (!held) await new Promise((r) => setTimeout(r, 5));
    m.sync.invalidateSentConfig(); // Neustart erkannt, der alte Abgleich wartet noch auf EOS
    const fresh = await m.sync.sync();
    assert.equal(fresh.ok, true);
    const sent = m.puts.length;
    release();
    const old = await before;
    assert.equal(old.ok, false);
    assert.equal(old.skipped, 'eos_restarted');
    assert.equal(m.puts.length, sent, 'der alte Abgleich sendet nichts mehr');
    const third = await m.sync.sync();
    assert.equal(third.unchanged, third.applied.length, 'der neue Abgleich gilt');
  });

  await t.test('zweiter Neustart mitten im Abgleich: danach geht wieder alles raus', async (t2) => {
    const m = await eos(t2);
    await m.sync.sync();
    const all = m.puts.length;
    let hits = 0;
    m.hold = () => { hits += 1; if (hits === 2) m.sync.invalidateSentConfig(); return null; };
    m.sync.invalidateSentConfig();
    assert.equal((await m.sync.sync()).skipped, 'eos_restarted');
    m.hold = () => null;
    m.puts.length = 0;
    assert.equal((await m.sync.sync()).ok, true);
    assert.equal(m.puts.length, all);
    assert.deepEqual(m.puts.slice(0, 4), PROTECT);
  });

  await t.test('gescheiterte Werte gelten nicht als gesendet, die Sperren bleiben vorn', async (t2) => {
    for (const bad of PROTECT) {
      const m = await eos(t2);
      await m.sync.sync();
      m.sync.invalidateSentConfig();
      m.fail = (section) => section === bad;
      const res = await m.sync.sync();
      assert.equal(res.ok, false, bad);
      assert.ok(res.errors[bad], bad);
      m.fail = () => false;
      m.puts.length = 0;
      assert.equal((await m.sync.sync()).ok, true, bad);
      assert.equal(m.puts[0], bad, 'der fehlende Wert zuerst');
      assert.ok(m.puts.every((p) => p === bad || p.startsWith('devices/')), `${bad}: ${m.puts}`);
    }
  });

  await t.test('derselbe Neustart leert den Merker nur einmal, ein weiterer wieder', async (t2) => {
    const m = await eos(t2);
    await m.sync.sync();
    const all = m.puts.length;
    m.puts.length = 0;
    m.sync.noteEosRestart('restart#1'); // Monitor
    await m.sync.sync();
    m.sync.noteEosRestart('restart#1'); // Wache, etwas später
    await m.sync.sync();
    assert.equal(m.puts.length, all, 'nicht doppelt senden');
    m.sync.noteEosRestart('restart#2');
    await m.sync.sync();
    assert.equal(m.puts.length, 2 * all);
  });
});

test('EOS-Push-Adresse und Fitness-Cache (2026-10-03)', async (t) => {
  await t.test('Push-Adresse nur bei EOS auf derselben Box, mit DVhub-Port', async () => {
    const { eosNotifyUrl } = await import('../services/optimizer/eos-config-sync.js');
    assert.equal(eosNotifyUrl({ httpPort: 8080 }, 'http://127.0.0.1:8503'), 'http://127.0.0.1:8080/api/eos/solution-ready');
    assert.equal(eosNotifyUrl({ httpPort: 9000 }, 'http://localhost:8503'), 'http://127.0.0.1:9000/api/eos/solution-ready');
    assert.equal(eosNotifyUrl({}, 'http://127.0.0.1:8503'), 'http://127.0.0.1:8080/api/eos/solution-ready');
    assert.equal(eosNotifyUrl({ httpPort: 8080 }, 'http://192.0.2.66:8503'), null, 'entferntes EOS: DVhub fragt selbst');
    assert.equal(eosNotifyUrl({ httpPort: 8080 }, 'kaputt'), null);
  });

  await t.test('DVhub stößt die EOS-Läufe an: Standard an, abschaltbar', async () => {
    const { dvhubTriggersEosRuns } = await import('../services/optimizer/eos-run-trigger.js');
    assert.equal(dvhubTriggersEosRuns({}), true);
    assert.equal(dvhubTriggersEosRuns({ optimizer: { eosStartAfterPreviousRun: false } }), true);
    assert.equal(dvhubTriggersEosRuns({ optimizer: { eosStartAfterPreviousRun: true } }), false);
  });

  await t.test('Fitness-Cache: 0/leer/ungültig = aus, sonst ganze Zahl', async () => {
    const { eosFitnessCacheMaxEntries } = await import('../services/optimizer/eos-config-sync.js');
    assert.equal(eosFitnessCacheMaxEntries({}), 0);
    assert.equal(eosFitnessCacheMaxEntries({ optimizer: { eosFitnessCacheMaxEntries: '' } }), 0);
    assert.equal(eosFitnessCacheMaxEntries({ optimizer: { eosFitnessCacheMaxEntries: -5 } }), 0);
    assert.equal(eosFitnessCacheMaxEntries({ optimizer: { eosFitnessCacheMaxEntries: 20000.7 } }), 20000);
  });
});

// 2026-10-15 (Support-Fall Loxone/dvhub-mqtt): Profile ohne Live-Mindest-SoC
// liefern victron.minSocPct = null. Number(null) = 0 galt als gültig → EOS bekam
// min_soc_percentage 0 statt der eingestellten Untergrenze (5 %), der Plan
// entlud bis 3 %. Jetzt: der höhere der beiden Werte, fehlende zählen nicht.
async function batteryMinSocSent({ liveMin, hardFloor }) {
  const bodies = {};
  const server = http.createServer((req, res) => {
    let b = '';
    req.on('data', (c) => { b += c; }); req.on('end', () => {
      if (req.method === 'GET' && req.url === '/v1/config') { res.writeHead(200); return res.end(JSON.stringify({ optimization: { algorithm: 'GENETIC', genetic: { interval_sec: 900 } }, feedintariff: { provider: null, direct_marketing_enabled: true }, devices: { batteries: { battery1: {} }, inverters: { inverter1: {} } }, elecprice: { provider: 'ElecPriceImport' } })); }
      if (req.method === 'GET' && req.url === '/v1/health') { res.writeHead(200); return res.end(JSON.stringify({ version: '0.4.0rc3' })); }
      if (req.method === 'PUT') bodies[req.url] = b;
      res.writeHead(200); res.end('{}');
    });
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  try {
    const cfg = { optimizer: { eosProxy: { enabled: true, url: `http://127.0.0.1:${server.address().port}` }, batteryCapacityWh: 100000, maxChargeW: 30000, hardFloorSocPct: hardFloor } };
    const s = createEosConfigSync({ state: { victron: { minSocPct: liveMin }, optimizer: {} }, pushLog: () => {}, getCfg: () => cfg });
    await s.sync();
    const url = Object.keys(bodies).find((u) => u.includes('/devices/batteries'));
    assert.ok(url, `kein Akku-PUT: ${Object.keys(bodies).join(', ')}`);
    const parsed = JSON.parse(bodies[url]);
    return (parsed.battery1 || parsed[0] || parsed).min_soc_percentage;
  } finally {
    await new Promise((r) => server.close(r));
  }
}

test('EOS-Mindest-SoC: kein Live-Wert (null) → eingestellte Untergrenze statt 0', async () => {
  assert.equal(await batteryMinSocSent({ liveMin: null, hardFloor: 5 }), 5);
});

test('EOS-Mindest-SoC: der höhere aus Live-Wert und Untergrenze', async () => {
  assert.equal(await batteryMinSocSent({ liveMin: 10, hardFloor: 5 }), 10);
  assert.equal(await batteryMinSocSent({ liveMin: 3, hardFloor: 5 }), 5);
});

test('EOS-Mindest-SoC: beides leer → 5 %', async () => {
  assert.equal(await batteryMinSocSent({ liveMin: null, hardFloor: null }), 5);
  assert.equal(await batteryMinSocSent({ liveMin: undefined, hardFloor: '' }), 5);
});

// Christin 02.11.2026: EOS rechnet Lade- und Entladeverluste über die
// Wirkungsgrade (charging_/discharging_efficiency). Der pauschale
// Verlustaufschlag (userEnergyPricing.costs.batteryLossMarkupPct) zählte sie ein
// zweites Mal — EOS bekommt nur den Akku-Basispreis (batteryBaseCtKwh).
test('buildEosBatteries: Speicherkosten = Akku-Basispreis ohne Verlustaufschlag', () => {
  const cfg = { ...STD_CFG, userEnergyPricing: { costs: { pvCtKwh: 6, batteryBaseCtKwh: 2.5, batteryLossMarkupPct: 20 } } };
  const bat = buildEosBatteries(cfg)[0];
  assert.equal(bat.levelized_cost_of_storage_kwh, 0.025); // 2,5 ct → 0,025 €/kWh, nicht 0,03
  // Wirkungsgrade tragen die Verluste weiter
  assert.ok(bat.charging_efficiency > 0 && bat.charging_efficiency < 1);
  assert.equal(buildEosBatteries({ ...STD_CFG, userEnergyPricing: { costs: { batteryLossMarkupPct: 50 } } })[0].levelized_cost_of_storage_kwh, 0);
});

test('Hilfetexte: Verlustaufschlag gilt nicht für EOS, Basispreis schon', async () => {
  const { getConfigDefinition } = await import('../config-model.js');
  const fields = getConfigDefinition().fields;
  const markup = fields.find((f) => f.path === 'userEnergyPricing.costs.batteryLossMarkupPct');
  const base = fields.find((f) => f.path === 'userEnergyPricing.costs.batteryBaseCtKwh');
  assert.match(markup.help, /EOS bekommt nur den Akku-Basispreis/);
  assert.match(markup.help, /Wirkungsgrad/);
  assert.match(base.help, /EOS/);
  // Gegenprüfung 49cc770c (P3): der Aufschlag gilt auf PV-Kosten + Akku-Basispreis
  // (user-energy-pricing.js effectiveBatteryCostCtKwh), nicht nur auf den Basispreis.
  assert.match(markup.help, /PV-Kosten \+ Akku-Basispreis/);
  // EOS v0.4.0rc3: LCOS kostet je aus dem Akku gelieferter kWh (genetic.py
  // battery_lcos_cost auf discharged_energy_wh).
  assert.match(base.help, /je aus dem Akku gelieferter kWh/);
});
