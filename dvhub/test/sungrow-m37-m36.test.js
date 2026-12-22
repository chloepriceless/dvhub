// M37 (Feld 02.12.2026) und M36 (Feld 30.11.2026): falsche 0 vom Slave, fehlender Slave und Netzstrom-Zähler bei
// gestuftem Ladestand. Jeder Test hier war auf 997aadbe rot.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import { createSungrowSocGuard } from '../services/inverter/sungrow-soc-guard.js';
import { createSungrowSecond } from '../services/inverter/sungrow-second.js';
import { wire } from '../services/inverter/sungrow.js';
import { stepGridShare, createGridShareTracker, gridShareBatteryUncertain, GRID_SHARE_PROTOCOL_FILE } from '../services/optimizer/grid-share.js';
import { sungrowSlaveMissing, gridShareCapacityInput } from '../services/optimizer/grid-share-poll.js';
import { floorSocPct } from '../services/multi-gx/planning.js';
import { sungrowImage, mockSungrow } from './helpers/sungrow-fixture.js';

const MIN = 60_000;
const near = (a, b, eps) => assert.ok(Math.abs(a - b) <= eps, `${a} ≈ ${b} (±${eps})`);
const lockedCfg = () => ({ optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } });
const cfgAgg = { manufacturer: 'sungrow', optimizer: { batteryCapacityWh: 9_600 }, sungrow: { secondInverter: { host: '192.168.68.83', aggregateTelemetry: true, batteryCapacityWh: 9_690 } } };
const mkDir = () => fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-m37-'));

// ── Plausibilität je WR ──────────────────────────────────────────────────────────────────────────────────

test('M37 Wächter: eine einzelne 0 bei 96 % wird nicht übernommen, der alte Wert gilt und ist unsicher', () => {
  const g = createSungrowSocGuard();
  assert.deepEqual(g.check('slave', 96, { monoMs: 0 }), { socPct: 96, uncertain: false, reason: null, raw: 96 });
  const bad = g.check('slave', 0, { monoMs: 5_000 });
  assert.equal(bad.socPct, 96);
  assert.equal(bad.uncertain, true);
  assert.equal(bad.reason, 'soc_implausible');
  assert.equal(bad.raw, 0);
  // Danach wieder echte Werte: sicher, ohne Rest.
  assert.deepEqual(g.check('slave', 95, { monoMs: 10_000 }), { socPct: 95, uncertain: false, reason: null, raw: 95 });
});

test('M37 Wächter: echter Verlauf (10 kW an 9,6 kWh, ganze Prozent) bleibt sicher', () => {
  const g = createSungrowSocGuard();
  for (let s = 0; s <= 30 * 60; s += 5) {
    const real = 90 - (10_000 / 9_600) * 100 * (s / 3600); // ~1,7 Punkte je Minute
    const soc = Math.floor(real);
    const r = g.check('slave', soc, { monoMs: s * 1000 });
    assert.equal(r.uncertain, false, `bei ${s} s, SoC ${soc}`);
  }
});

test('M37 Wächter: Sprung gilt erst nach 5 passenden Lesungen über 5 min, auch dann einmal als unsicher', () => {
  const g = createSungrowSocGuard();
  g.check('master', 80, { monoMs: 0 });
  // 50 % stetig ab 1 min: hält 80 bis zur Bestätigung.
  let r;
  for (let t = MIN; t < 6 * MIN; t += MIN) {
    r = g.check('master', 50, { monoMs: t });
    assert.equal(r.socPct, 80);
    assert.equal(r.uncertain, true);
  }
  r = g.check('master', 50, { monoMs: 6 * MIN });
  assert.equal(r.socPct, 50);
  assert.equal(r.reason, 'soc_rebased');
  assert.equal(g.check('master', 50, { monoMs: 6 * MIN + 5000 }).uncertain, false);
});

test('M37 Wächter: nach langer Pause (WR weg) wird eine 0 beim Wiederverbinden nicht sofort übernommen', () => {
  const g = createSungrowSocGuard();
  g.check('slave', 96, { monoMs: 0 });
  // 2 h ohne Wert, dann 0: die erlaubte Spanne wächst nicht über 40 Punkte.
  const r = g.check('slave', 0, { monoMs: 120 * MIN });
  assert.equal(r.uncertain, true);
  assert.equal(r.socPct, null, 'nach mehr als 10 min nichts mehr zu halten: unbekannt, nie 0');
});

// ── Begleitdienst (Slave) liefert den geprüften Wert ─────────────────────────────────────────────────────

test('M37 Begleitdienst: liefert der Slave einen Takt lang 0, bleibt socPct beim alten Wert und ist unsicher markiert', async () => {
  const image = sungrowImage({ input: { [wire(13023)]: 960 } });
  const t = mockSungrow(image);
  const cfg = { sungrow: { secondInverter: { host: '192.168.68.83', aggregateTelemetry: true } } };
  const state = {};
  const logs = [];
  let clock = 2_000_000;
  const sec = createSungrowSecond({ state, getCfg: () => cfg, pushLog: (event, data, level) => logs.push({ event, data, level }) },
    { transport: t, now: () => clock, monoNow: () => clock });
  await sec.tick();
  assert.equal(state.sungrowSecond.socPct, 96);
  assert.equal(state.sungrowSecond.socUncertain, false);
  image.input.set(wire(13023), 0);
  clock += 5000;
  await sec.tick();
  assert.equal(state.sungrowSecond.socPct, 96);
  assert.equal(state.sungrowSecond.socUncertain, true);
  assert.equal(state.sungrowSecond.socRawPct, 0);
  assert.ok(logs.some((l) => l.event === 'sungrow_soc_implausible' && l.data.wr === 'slave' && l.data.rawPct === 0));
  image.input.set(wire(13023), 955);
  clock += 5000;
  await sec.tick();
  assert.equal(state.sungrowSecond.socPct, 95.5);
  assert.equal(state.sungrowSecond.socUncertain, false);
  assert.deepEqual(t.writes, []);
});

// ── Netzstrom-Zähler: unsicherer Ladestand, fehlender Slave ──────────────────────────────────────────────

test('M37 Zähler: unplausibler Ladestand (48 % statt 96 %) kappt den Netzstrom nicht', () => {
  const dir = mkDir();
  try {
    const t = createGridShareTracker({ getCfg: lockedCfg, dataDir: dir });
    const t0 = Date.parse('2026-12-02T19:00:00Z');
    const v = (n, extra = {}) => ({ fieldUpdatedAt: { batteryPowerW: n, soc: n }, ...extra });
    // Netzladung bei 96 %: 12 kW über 60 min → 12 kWh Netzstrom (unter dem Inhalt von 17,55 kWh).
    t.tick({ nowMs: t0, victron: v(t0), socPct: 96, capacityWh: 19_290, floorPct: 5 });
    for (let i = 1; i <= 60; i += 1) {
      const n = t0 + i * MIN;
      t.tick({ nowMs: n, victron: v(n, { gridToBatteryW: 12_000, gridImportW: 12_000 }), socPct: 96, capacityWh: 19_290, floorPct: 5 });
    }
    const before = t.summary().gridWh;
    assert.ok(before > 11_000, `vorher ${before}`);
    // Falsche 0 am Slave: polling.js hält den alten Wert, markiert ihn aber; der Zähler sieht hier 48 %.
    const n = t0 + 61 * MIN;
    t.tick({ nowMs: n, victron: v(n, { sungrowSocUncertain: { master: null, slave: 'soc_implausible' } }), socPct: 48.12, capacityWh: 19_290, floorPct: 5 });
    near(t.summary().gridWh, before, 1);
    assert.equal(t.summary().today.lossFromGridKwh, 0);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('M37 Zähler: fehlt der Slave, wird nicht auf den Master-Akku gekappt', () => {
  const dir = mkDir();
  try {
    const t = createGridShareTracker({ getCfg: lockedCfg, dataDir: dir });
    const t0 = Date.parse('2026-12-02T19:00:00Z');
    const v = (n, extra = {}) => ({ fieldUpdatedAt: { batteryPowerW: n, soc: n }, ...extra });
    t.tick({ nowMs: t0, victron: v(t0), socPct: 96, capacityWh: 19_290, floorPct: 5 });
    for (let i = 1; i <= 60; i += 1) {
      const n = t0 + i * MIN;
      t.tick({ nowMs: n, victron: v(n, { gridToBatteryW: 12_000, gridImportW: 12_000 }), socPct: 96, capacityWh: 19_290, floorPct: 5 });
    }
    const before = t.summary().gridWh;
    // Slave weg: grid-share-poll fiel früher auf den Master allein zurück (9,6 kWh, 96 %) → Kappung auf 8,7 kWh.
    // Jetzt liefert es die Systemkapazität ohne Ladestand und meldet den fehlenden Slave.
    const ctx = { state: { victron: { soc: 96 }, sungrowSecond: { online: false } }, getCfg: () => cfgAgg };
    const cap = gridShareCapacityInput(ctx, cfgAgg);
    assert.equal(cap.capacityWh, 19_290);
    assert.equal(cap.socPct, null);
    assert.equal(sungrowSlaveMissing(ctx, cfgAgg), true);
    const n = t0 + 61 * MIN;
    t.tick({ nowMs: n, victron: v(n), socPct: cap.socPct, capacityWh: cap.capacityWh, floorPct: 5, secondInverterMissing: true });
    near(t.summary().gridWh, before, 1);
    assert.equal(t.summary().today.lossFromGridKwh, 0);
    assert.ok(t.summary().uncertain?.reasons?.includes('second_inverter_missing'));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('M37 sungrowSlaveMissing: nur mit eingebundenem, aber gerade fehlendem Slave', () => {
  const cfg = { sungrow: { secondInverter: { host: '192.168.68.83', aggregateTelemetry: true } } };
  const fresh = { online: true, updatedAt: Date.now(), socPct: 50 };
  assert.equal(sungrowSlaveMissing({ state: { sungrowSecond: fresh } }, cfg), false);
  assert.equal(sungrowSlaveMissing({ state: { sungrowSecond: { ...fresh, online: false } } }, cfg), true);
  assert.equal(sungrowSlaveMissing({ state: {} }, cfg), true);
  assert.equal(sungrowSlaveMissing({ state: {} }, { sungrow: { secondInverter: { host: 'x', aggregateTelemetry: false } } }), false);
  assert.equal(sungrowSlaveMissing({ state: {} }, {}), false);
});

test('M37 gridShareBatteryUncertain: markierter Sungrow-Ladestand ist ein Grund', () => {
  assert.deepEqual(gridShareBatteryUncertain({ sungrowSocUncertain: { master: 'soc_implausible', slave: null } }), ['soc_implausible']);
  assert.deepEqual(gridShareBatteryUncertain({ sungrowSocUncertain: { master: null, slave: null } }), []);
});

// ── M36: verkaufter Netzstrom bei gestuftem Ladestand ────────────────────────────────────────────────────

/**
 * Ablauf 30.11. 14:00–14:45 in 1-s-Schritten: Start 10,09 kWh Inhalt (davon 9,05 kWh Netzstrom), 45 min lang
 * 1,69 kWh ins Haus und 3,44 kWh ins Netz, gleichmäßig auf beide Akkus verteilt, ohne Verluste. Master meldet in
 * 0,1-%-Stufen, Slave in ganzen Prozent (abgeschnitten), Boden 0.
 */
function simulate30Nov() {
  const capM = 9_600; const capS = 9_690; const cap = capM + capS;
  const startWh = 10_090; const homeWh = 1_690; const exportWh = 3_440;
  const secs = 45 * 60;
  const homeW = homeWh / secs * 3600; const gridW = exportWh / secs * 3600;
  let cM = startWh * capM / cap; let cS = startWh * capS / cap;
  const socOf = () => {
    const m = Math.floor(cM / capM * 1000) / 10;
    const s = Math.floor(cS / capS * 100);
    return (m * capM + s * capS) / cap;
  };
  let g = 9_050;
  let carry = null;
  let toGrid = 0; let loss = 0; let toHome = 0;
  // Erster Schritt ohne Fluss: Inhalt aus der Messung.
  let r = stepGridShare(g, { dtMs: 1000, socPct: socOf(), capacityWh: cap, contentCarry: carry });
  carry = { storedWh: r.storedWh, contentWh: r.contentWh };
  for (let i = 0; i < secs; i += 1) {
    const outWh = (homeW + gridW) / 3600;
    cM -= outWh * capM / cap; cS -= outWh * capS / cap;
    r = stepGridShare(g, { dtMs: 1000, batteryToHomeW: homeW, batteryToGridW: gridW, socPct: socOf(), capacityWh: cap, contentCarry: carry });
    g = r.gridWh; toGrid += r.toGridWh; toHome += r.toHomeWh; loss += r.lossWh;
    carry = { storedWh: r.storedWh, contentWh: r.contentWh };
  }
  return { toGrid, loss, toHome, g, trueContent: cM + cS };
}

test('M36 Zähler: 30.11. mit gestuftem Ladestand — verkaufter Netzstrom ≈ 2,40 kWh, kaum „Verlust“', () => {
  const r = simulate30Nov();
  // Richtig: 3,44 kWh Verkauf minus 1,04 kWh PV-Anteil = 2,40 kWh Netzstrom; ins Haus 1,69 kWh Netzstrom.
  near(r.toGrid, 2_400, 150);
  near(r.toHome, 1_690, 5);
  assert.ok(r.loss < 200, `Verlust ${r.loss} Wh`);
  // Bilanz: Netzstrom am Ende ≈ 9,05 − 1,69 − 2,40 = 4,96 kWh, nie mehr als der echte Inhalt.
  assert.ok(r.g <= r.trueContent + 200, `G ${r.g} > Inhalt ${r.trueContent}`);
  near(r.g + r.toGrid + r.toHome + r.loss, 9_050, 1);
});

test('M36 Zähler: eine Lesung über dem mitgeführten Inhalt erzeugt keinen PV-Strom (innerhalb des Bands)', () => {
  // Mitgeführt 4 kWh, alles Netzstrom; die Lesung springt um eine Stufe (+100 Wh, 0,5 %) nach oben.
  const r = stepGridShare(4_000, { dtMs: 1000, batteryToGridW: 3_600, socPct: 41, capacityWh: 10_000, contentCarry: { storedWh: 4_000, contentWh: 4_000 } });
  near(r.toGridWh, 1, 0.01);
});

test('M36 Zähler: am Boden fällt der Netzstrom weiter sofort auf 0 (M21)', () => {
  const r = stepGridShare(500, { dtMs: 1000, socPct: 5, floorPct: 5, capacityWh: 10_000, contentCarry: { storedWh: 50, contentWh: 500 } });
  assert.equal(r.gridWh, 0);
  near(r.capLossWh, 500, 0.01);
});

test('M36 Protokoll: Tageszeile trägt die Zählweise, ein angefangener alter Tag bleibt Zählweise 1', () => {
  const dir = mkDir();
  try {
    // Zustand aus Zählweise 1 (ohne countVersion) für den 01.12.
    fs.writeFileSync(path.join(dir, 'battery_grid_share.json'), JSON.stringify({ version: 1, gridWh: 100, day: { date: '2026-12-01', inWh: 100 }, totals: {} }));
    const t = createGridShareTracker({ getCfg: lockedCfg, dataDir: dir });
    t.tick({ nowMs: Date.parse('2026-12-02T08:00:00Z'), victron: {}, socPct: 50, capacityWh: 10_000 });
    t.tick({ nowMs: Date.parse('2026-12-03T08:00:00Z'), victron: {}, socPct: 50, capacityWh: 10_000 });
    const lines = fs.readFileSync(path.join(dir, GRID_SHARE_PROTOCOL_FILE), 'utf8').trim().split('\n').map((l) => JSON.parse(l)).filter((l) => l.event === 'day');
    assert.equal(lines.find((l) => l.date === '2026-12-01').countVersion, 1);
    assert.equal(lines.find((l) => l.date === '2026-12-02').countVersion, 2);
    assert.equal(t.summary().countVersion, 2);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// ── Codex 54257b03 ────────────────────────────────────────────────────────────────────────────────────────────────

test('M37 (Codex P1): Entlade-Boden nimmt bei unsicherem Slave den niedrigeren aus gehaltenem und gelesenem Wert', () => {
  const cfg = { manufacturer: 'sungrow', sungrow: { secondInverter: { host: '192.0.2.2', aggregateTelemetry: true, batteryCapacityWh: 9600 } } };
  const state = {
    victron: { soc: 60, sungrowMasterSocPct: 60, device: {} },
    sungrowSecond: { online: true, updatedAt: Date.now(), socPct: 28, socUncertain: true, socRawPct: 0, batteryPowerW: 0, pvPowerW: 0 },
  };
  assert.equal(floorSocPct({ state, getCfg: () => cfg }), 0, 'eine echte Korrektur auf 0 darf der gehaltene Wert nicht überdecken');
  // Sicherer Slave: wie bisher der gemeldete Wert.
  state.sungrowSecond = { ...state.sungrowSecond, socUncertain: false, socRawPct: null };
  assert.equal(floorSocPct({ state, getCfg: () => cfg }), 28);
});

test('M36 (Codex P2): bei gleichbleibender Lesung im Leerlauf gleicht sich der Inhalt an die Lesung an', () => {
  // 10 kWh, mitgeführt 5000 Wh, Lesung bleibt 47 % (4700 Wh), keine Flüsse, 1-s-Takt über 60 min (Angleichen mit
  // 15 min Zeitkonstante: nach 60 min liegt der Rest über dem Band bei ~2 %).
  let carry = { storedWh: 5_000, contentWh: 5_000 };
  let r;
  for (let i = 0; i < 3600; i += 1) {
    r = stepGridShare(4_999, { dtMs: 1_000, socPct: 47, capacityWh: 10_000, contentCarry: carry });
    carry = { storedWh: r.storedWh, contentWh: r.contentWh, movedSinceChangeWh: r.movedSinceChangeWh };
  }
  assert.ok(r.contentWh <= 4_805, `Inhalt im Band um 4700: ${r.contentWh}`);
  assert.ok(r.gridWh <= 4_805, `Netzstrom nicht über dem Inhalt: ${r.gridWh}`);
});

test('M36 (Codex 885ac894 bleibt): gerundete Lesung, Energie fließt → der mitgeführte Inhalt bleibt', () => {
  // Akku nur aus dem Netz geladen (5 kWh Netzstrom = Inhalt), Lesung bleibt bei 50 %, 6 kW Einspeisung in 5-s-Takten
  // über 5 min (500 Wh): alles ist Netzstrom, kein PV-Teil aus der stehenden Lesung.
  let carry = { storedWh: 5_000, contentWh: 5_000 };
  let g = 5_000; let toGrid = 0;
  for (let i = 0; i < 60; i += 1) {
    const r = stepGridShare(g, { dtMs: 5_000, batteryToGridW: 6_000, socPct: 50, capacityWh: 10_000, contentCarry: carry });
    g = r.gridWh; toGrid += r.toGridWh;
    carry = { storedWh: r.storedWh, contentWh: r.contentWh, movedSinceChangeWh: r.movedSinceChangeWh };
  }
  assert.ok(Math.abs(toGrid - 500) < 1, `500 Wh Netzstrom ins Netz: ${toGrid}`);
});

test('M37 (Codex P2): ohne neue Master-Lesung (pollEveryMs) prüft der Wächter nicht das System-Mittel', async () => {
  const { createPoller } = await import('../polling.js');
  const { createMqttTransport } = await import('../transport-mqtt.js');
  const tr = createMqttTransport({ host: '', mqtt: { schema: 'dvhub', topicPrefix: 'dvhub', staleMaxAgeMs: 0 } });
  tr.ingest('grid_total', 0);
  tr.ingest('battery_power', 0);
  tr.ingest('battery_soc', 80);
  const state = {
    meter: { ok: false, updatedAt: 0, raw: [], grid_l1_w: 0, grid_l2_w: 0, grid_l3_w: 0, grid_total_w: 0, error: null },
    victron: { errors: {}, updatedAt: 0, fieldUpdatedAt: {} },
    dvRegs: new Array(8).fill(0),
    energy: { day: '2026-12-02', importWh: 0, exportWh: 0, costEur: 0, revenueEur: 0, lastTs: 0 },
    sungrowSecond: { online: true, updatedAt: Date.now(), socPct: 20, batteryPowerW: 0, pvPowerW: 0, bdcRatedW: 10000 },
  };
  const logs = [];
  const cfg = {
    pollMs: 500, gridPositiveMeans: 'grid_import', manufacturer: 'sungrow',
    points: { soc: { enabled: true, pollEveryMs: 3_600_000 }, batteryPowerW: { enabled: true } },
    optimizer: { batteryCapacityWh: 10_000 },
    sungrow: { secondInverter: { host: '192.0.2.2', aggregateTelemetry: true, batteryCapacityWh: 10_000 } },
    epex: { timezone: 'UTC' }, userEnergyPricing: {}, dvControl: {},
  };
  const poller = createPoller({
    state, getCfg: () => cfg, transport: tr, pushLog: (e, d) => logs.push({ event: e, data: d }),
    energyPath: path.join(os.tmpdir(), `m37-poll-${process.pid}.json`),
    onPollComplete: () => {}, epexNowNext: () => ({ current: { ct_kwh: 0 } }),
  });
  await poller.requestPoll();
  assert.equal(state.victron.sungrowMasterSocPct, 80, 'Master-Rohwert');
  assert.equal(state.victron.soc, 50, 'System-Mittel 80/20');
  state.sungrowSecond.updatedAt = Date.now();
  await poller.requestPoll(); // SoC wegen pollEveryMs nicht gelesen
  assert.equal(state.victron.sungrowSocUncertain, undefined, 'kein Fehlalarm aus dem alten System-Mittel');
  assert.equal(state.victron.sungrowMasterSocPct, 80);
  assert.equal(state.victron.soc, 50);
  assert.equal(logs.filter((l) => l.event === 'sungrow_soc_implausible').length, 0);
});

test('M37 (Codex e182c44f/b41af54b P1): eine neue Master-Lesung ohne Wert (0xffff) bleibt unbekannt, kein alter Wert', async () => {
  const { createPoller } = await import('../polling.js');
  const { loadConfigFile } = await import('../config-model.js');
  const rootDir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-m37-null-'));
  try {
    fs.mkdirSync(path.join(rootDir, 'hersteller'), { recursive: true });
    fs.copyFileSync(new URL('../hersteller/sungrow.json', import.meta.url), path.join(rootDir, 'hersteller', 'sungrow.json'));
    const configPath = path.join(rootDir, 'config.json');
    fs.writeFileSync(configPath, JSON.stringify({
      manufacturer: 'sungrow', victron: { host: '192.0.2.10' }, optimizer: { batteryCapacityWh: 10_000 },
      sungrow: { secondInverter: { host: '192.0.2.2', aggregateTelemetry: true, batteryCapacityWh: 10_000 } },
    }));
    const { effectiveConfig: cfg } = loadConfigFile(configPath);
    assert.equal(cfg.points.soc.address, 13022);
    const regs = { 13022: 800 };
    const transport = {
      type: 'modbus',
      async mbRequest(conf) {
        const out = [];
        for (let i = 0; i < (conf.quantity ?? 1); i += 1) out.push(regs[Number(conf.address) + i] ?? 0);
        return out;
      },
      async mbWriteSingle() {}, async mbWriteMultiple() {},
    };
    const state = {
      meter: { ok: false, updatedAt: 0, raw: [], grid_l1_w: 0, grid_l2_w: 0, grid_l3_w: 0, grid_total_w: 0, error: null },
      victron: { errors: {}, updatedAt: 0, fieldUpdatedAt: {} },
      dvRegs: new Array(8).fill(0),
      energy: { day: '2026-12-02', importWh: 0, exportWh: 0, costEur: 0, revenueEur: 0, lastTs: 0 },
      sungrowSecond: { online: true, updatedAt: Date.now(), socPct: 20, batteryPowerW: 0, pvPowerW: 0, bdcRatedW: 10000 },
    };
    const poller = createPoller({
      state, getCfg: () => cfg, transport, pushLog: () => {},
      energyPath: path.join(rootDir, 'energy.json'),
      onPollComplete: () => {}, epexNowNext: () => ({ current: { ct_kwh: 0 } }),
    });
    await poller.requestPoll();
    assert.equal(state.victron.sungrowMasterSocPct, 80);
    // Codex b41af54b P1: 80 % → unplausible 0 → „nicht verfügbar“, der Slave liefert zuletzt ebenfalls keinen Ladestand.
    // Die Takte laufen ohne Pause (gleiche Millisekunde möglich, Codex b41af54b P2) — die Erkennung hängt nicht an der Uhr.
    regs[13022] = 0;
    state.sungrowSecond.updatedAt = Date.now();
    await poller.requestPoll();
    assert.equal(state.victron.sungrowSocUncertain?.master, 'soc_implausible');
    regs[13022] = 0xffff;
    state.sungrowSecond = { ...state.sungrowSecond, updatedAt: Date.now(), socPct: null };
    await poller.requestPoll();
    await poller.requestPoll();
    assert.equal(state.victron.sungrowMasterSocPct, undefined, 'kein veröffentlichter alter Master-Wert');
    assert.notEqual(state.victron.soc, 80, 'kein wiederhergestellter Master-Wert');
    assert.equal(floorSocPct({ state, getCfg: () => cfg }), null, 'Boden unbekannt statt 80');
    // Slave ganz weg: ebenso unbekannt.
    state.sungrowSecond = { online: false };
    await poller.requestPoll();
    assert.equal(floorSocPct({ state, getCfg: () => cfg }), null);
    // Codex 56679598: Master ohne Wert, Slave gesund (60 %) → Master bleibt „unsicher“ (Split nimmt ihn heraus, der
    // Zähler kappt nicht), auch über einen ausgelassenen Takt hinweg, bis wieder ein Master-Wert kommt.
    state.sungrowSecond = { online: true, updatedAt: Date.now(), socPct: 60, batteryPowerW: 0, pvPowerW: 0, bdcRatedW: 10000 };
    await poller.requestPoll();
    assert.equal(state.victron.sungrowSocUncertain?.master, 'soc_unknown');
    assert.deepEqual(gridShareBatteryUncertain(state.victron).includes('soc_implausible'), true);
    cfg.points.soc.pollEveryMs = 3_600_000; // nächster Takt lässt den SoC aus
    state.sungrowSecond.updatedAt = Date.now();
    await poller.requestPoll();
    assert.equal(state.victron.sungrowSocUncertain?.master, 'soc_unknown', 'bleibt über ausgelassene Takte');
    cfg.points.soc.pollEveryMs = 0;
    regs[13022] = 10; // Master wieder mit Wert (1 %)
    state.sungrowSecond.updatedAt = Date.now();
    await poller.requestPoll();
    assert.notEqual(state.victron.sungrowSocUncertain?.master, 'soc_unknown', 'mit neuem Wert nicht mehr unbekannt');
  } finally { fs.rmSync(rootDir, { recursive: true, force: true }); }
});
