// test/grid-share.test.js — Netzstrom-Zähler im Akku (Christin 01./02.11.2026).
//
// Netz→Akku erhöht den Netzstrom-Anteil. Akku→Haus senkt ihn 1:1 (Netzstrom
// zuerst ins Haus, Christin 20.11.2026), Akku→Netz nimmt zuerst den PV-Teil des
// Inhalts (mehr dazu in grid-share-netzstrom-zuerst.test.js). Mehr Netzstrom als
// der Inhalt über dem Boden ist Verlust (M21). Solange der Anteil über der
// Schwelle liegt, darf der Akku nicht ins Netz entladen — Netzstrom darf
// rechnerisch nie mit Marktprämie verkauft werden.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import {
  GRID_SHARE_LOCK_THRESHOLD_WH,
  GRID_SHARE_EXPORT_MARGIN_W,
  GRID_SHARE_BUFFER_MAX_W,
  GRID_SHARE_DC_PV_AC_FACTOR,
  GRID_SHARE_STATE_FILE,
  GRID_SHARE_PROTOCOL_FILE,
  gridShareLockApplies,
  stepGridShare,
  gridShareExportCapW,
  createGridShareTracker,
  gridShareBatteryUncertain,
} from '../services/optimizer/grid-share.js';

const gridShareBatteryUncertainReasons = (v, nowMs, maxAgeMs) => gridShareBatteryUncertain(v, { nowMs, maxAgeMs });

const mkDir = () => fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-grid-share-'));
const near = (a, b, eps = 0.01) => assert.ok(Math.abs(a - b) <= eps, `${a} ≈ ${b}`);
// Messwerte im Sekundentakt wie polling.js.
const tickEverySecond = (t, t0, fromS, toS, victron) => {
  for (let s = fromS; s <= toS; s += 1) t.tick({ nowMs: t0 + s * 1_000, victron: typeof victron === 'function' ? victron(s) : victron, socPct: 50, capacityWh: 77_000 });
};

test('Sperre gilt mit PV-Anlage ohne MiSpeL-Option, nicht im reinen Netzspeicher und nicht mit Option', () => {
  assert.equal(gridShareLockApplies({ optimizer: {} }), true);
  assert.equal(gridShareLockApplies({ optimizer: { gridChargeWithoutMispel: true, mispel: { mode: 'none' } } }), true);
  assert.equal(gridShareLockApplies({ optimizer: { gridStorageOnly: true } }), false);
  assert.equal(gridShareLockApplies({ optimizer: { mispel: { mode: 'pauschal' } } }), false);
  assert.equal(gridShareLockApplies({ optimizer: { mispel: { mode: 'abgrenzung' } } }), false);
});

test('Netz→Akku erhöht den Netzstrom-Anteil', () => {
  const r = stepGridShare(0, { dtMs: 3_600_000, gridToBatteryW: 10_000, socPct: 50, capacityWh: 77_000 });
  near(r.gridWh, 10_000);
  near(r.inWh, 10_000);
  assert.equal(r.toHomeWh, 0);
  assert.equal(r.toGridWh, 0);
});

test('Entladen ins Haus senkt den Anteil 1:1 (Netzstrom zuerst ins Haus, Christin 20.11.2026)', () => {
  // 20 kWh im Akku (Ladestand 26 % von 77 kWh = 20,02 kWh), davon 10 kWh Netzstrom. Bis 20.11. anteilig
  // (10/20,02 × 2 kWh ≈ 1 kWh), jetzt kommen die 2 kWh ganz aus dem Netzstrom.
  const r = stepGridShare(10_000, { dtMs: 3_600_000, batteryToHomeW: 2_000, socPct: 26, capacityWh: 77_000 });
  near(r.toHomeWh, 2_000);
  near(r.gridWh, 8_000);
  assert.equal(r.toGridWh, 0);
});

test('Akku→Netz ohne PV-Teil im Akku wird als Netzstrom-Export gezählt (Nachweis)', () => {
  // Die Lesung zeigt den Stand nach dem Schritt (8 % = 4 kWh): vorher 5 kWh, alles Netzstrom — kein PV-Teil.
  const r = stepGridShare(5_000, { dtMs: 3_600_000, batteryToGridW: 1_000, socPct: 8, capacityWh: 50_000 });
  near(r.toGridWh, 1_000);
  near(r.gridWh, 4_000);
});

test('Verluste: der Anteil kann nie größer sein als der Akku-Inhalt (M21: genau der Inhalt, ohne Reserve)', () => {
  // Akku-Inhalt laut Ladestand nur noch 10 % von 50 kWh. Bis M21 galt Ladestand + 1 % (5,5 kWh, ganzzahliger
  // Victron-SoC); Christin 19.11.2026: „wie im Feld gemessen“ → genau 5 kWh, der Rest ist Verlust.
  const r = stepGridShare(8_000, { dtMs: 1_000, socPct: 10, capacityWh: 50_000 });
  near(r.gridWh, 5_000);
  near(r.lossWh, 3_000);
  assert.equal(r.share, 1);
});

test('ohne Ladestand nimmt Entladen nichts vom Anteil (vorsichtig) und kappt nicht', () => {
  const r = stepGridShare(1_000, { dtMs: 3_600_000, batteryToHomeW: 500, socPct: null, capacityWh: 77_000 });
  near(r.gridWh, 1_000);
  assert.equal(r.toHomeWh, 0);
});

test('Ausfuhr-Deckel: nur der PV-Überschuss (DC-PV mit Wandlungsverlust, minus Abstand), mindestens der Puffer bis 100 W', () => {
  assert.equal(gridShareExportCapW({ pvAcW: 3_000, pvDcW: 0, loadW: 1_000, bufferW: 100 }), 2_000 - GRID_SHARE_EXPORT_MARGIN_W);
  // 15 kW DC-PV kommen nur zu ~92 % als Wechselstrom an.
  assert.equal(gridShareExportCapW({ pvAcW: 0, pvDcW: 15_000, loadW: 1_000, bufferW: 100 }),
    Math.round(15_000 * GRID_SHARE_DC_PV_AC_FACTOR - 1_000 - GRID_SHARE_EXPORT_MARGIN_W));
  assert.equal(gridShareExportCapW({ pvAcW: 0, pvDcW: 0, loadW: 1_000, bufferW: 100 }), 100);
  assert.equal(gridShareExportCapW({ pvAcW: 0, pvDcW: 0, loadW: 1_000, bufferW: 0 }), 0);
  assert.equal(gridShareExportCapW({ pvAcW: 0, pvDcW: 0, loadW: 1_000, bufferW: 2_000 }), GRID_SHARE_BUFFER_MAX_W, 'großer Puffer wird während der Sperre auf 100 W begrenzt');
  assert.equal(gridShareExportCapW({ pvAcW: null, pvDcW: 3_000, loadW: 500, bufferW: 100 }), 100, 'unbekannte PV → nur Puffer');
  assert.equal(gridShareExportCapW({ pvAcW: 0, pvDcW: 4_000, loadW: null, bufferW: 100 }), 100, 'unbekannte Last → nur Puffer');
});

test('Netz→Akku zählt höchstens den echten Netzbezug (Fronius: PV-AC nach dem Laden)', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.now();
    t.tick({ nowMs: t0, victron: {}, socPct: 50, capacityWh: 77_000 });
    t.tick({ nowMs: t0 + 60_000, victron: { gridToBatteryW: 1_000, gridImportW: 0 }, socPct: 50, capacityWh: 77_000 });
    assert.equal(t.summary().gridWh, 0, 'ohne Netzbezug kein Netzstrom');
    t.tick({ nowMs: t0 + 120_000, victron: { gridToBatteryW: 6_000, gridImportW: 3_000 }, socPct: 50, capacityWh: 77_000 });
    near(t.summary().gridWh, 50, 0.01);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('ohne „Netzladen erlaubt“: echte Netzladung zählt (Christin 03.11.), Rauschen nicht', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: false }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.parse('2026-11-03T02:00:00Z');
    // im Sekundentakt (Gegenprüfung 52a6c756: ein 60-s-Schritt prüfte die Dauerregel nicht)
    tickEverySecond(t, t0, 0, 600, { gridToBatteryW: 80, gridImportW: 80 });
    assert.equal(t.summary().gridWh, 0, '80 W Pendeln zählt nicht');
    tickEverySecond(t, t0, 601, 660, { gridToBatteryW: 12_000, gridImportW: 12_000 });
    near(t.summary().gridWh, 200, 0.01);
    assert.equal(t.isLocked(), true);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('„Netzladen erlaubt“ an, aber ohne MiSpeL-Freigabe: Regelrauschen sperrt nicht (Gegenprüfung f4bcc3ba)', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: false, mispel: { mode: 'none' } }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.now();
    t.tick({ nowMs: t0, victron: {}, socPct: 50, capacityWh: 77_000 });
    for (let i = 1; i <= 200; i += 1) {
      t.tick({ nowMs: t0 + i * 60_000, victron: { gridToBatteryW: 2_000, gridImportW: 40 }, socPct: 50, capacityWh: 77_000 });
    }
    assert.equal(t.summary().gridWh, 0);
    assert.equal(t.isLocked(), false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// Bis M21 kappte der Zähler erst nach 60 s unter dem Zählerstand („ein Fehlwert darf keinen Netzstrom verschwinden
// lassen“). Christin 19.11.2026: „m21 bitte wie im feld gemessen — das führt sonst nur zu problemen“: jeder sichere
// Ladestand gilt sofort. Ein unsicherer (Lesefehler, alter Stempel, Einfrier-Wächter, Kreuzprobe) kappt weiterhin nie.
test('Kappung am Ladestand sofort mit jedem sicheren Wert; unsicherer Ladestand kappt nicht (M21)', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.now();
    t.tick({ nowMs: t0, victron: {}, socPct: 50, capacityWh: 8_000 });
    t.tick({ nowMs: t0 + 60_000, victron: { gridToBatteryW: 12_000, gridImportW: 12_000 }, socPct: 50, capacityWh: 8_000 });
    near(t.summary().gridWh, 200, 0.01);
    // Unsicherer Ladestand (Lesefehler) bei 0 %: keine Kappung.
    t.tick({ nowMs: t0 + 65_000, victron: { errors: { soc: 'timeout' } }, socPct: 0, capacityWh: 8_000 });
    near(t.summary().gridWh, 200, 0.01);
    assert.equal(t.isLocked(), true);
    // Sicherer Ladestand 1 % (80 Wh Inhalt): sofort auf 80 Wh, Sperre fällt erst unter 50 Wh (Hysterese).
    t.tick({ nowMs: t0 + 70_000, victron: {}, socPct: 1, capacityWh: 8_000 });
    near(t.summary().gridWh, 80, 0.01);
    assert.equal(t.isLocked(), true, 'zwischen 50 und 100 Wh bleibt die Sperre');
    // Am Boden (0 %): Inhalt 0 → Netzanteil 0, der Rest als Verlust, die Sperre fällt (M10).
    t.tick({ nowMs: t0 + 75_000, victron: {}, socPct: 0, capacityWh: 8_000 });
    near(t.summary().gridWh, 0, 0.01);
    assert.equal(t.isLocked(), false, 'Sperre fällt bei leerem Akku (M10)');
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('M10: Deckel am nutzbaren Inhalt ÜBER dem Boden (floorPct)', () => {
  // soc 50 %, Boden 11 %, Kapazität 10 kWh → nutzbar (50−11)=39 % → storedWh 3900 Wh = Obergrenze (M21: ohne +1 %).
  const r = stepGridShare(5000, { dtMs: 0, socPct: 50, capacityWh: 10000, floorPct: 11 });
  assert.equal(Math.round(r.storedWh), 3900);
  assert.equal(Math.round(r.gridWh), 3900);
  assert.equal(Math.round(r.lossWh), 1100);
});

test('M10/M21: Akku am Boden → nutzbarer Inhalt 0 → Netzanteil sofort 0 (keine 1 %-Ladereserve mehr)', () => {
  // soc 10,95 %, Boden 11 % → nutzbar 0. Bis M21 blieb 1 % (≈ 193 Wh) als Ladereserve und der Tracker setzte erst
  // nach 60 s Ruhe auf 0; Christin 19.11.2026: wie im Feld gemessen — der Inhalt ist die Grenze.
  const r = stepGridShare(400, { dtMs: 0, socPct: 10.95, capacityWh: 19290, floorPct: 11 });
  assert.equal(Math.round(r.storedWh), 0);
  assert.equal(r.gridWh, 0);
  near(r.lossWh, 400);
});

test('M10 (Feld 16.11.): Akku real knapp unter dem Boden + idle → Netzanteil auf 0, Sperre fällt', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.now();
    t.tick({ nowMs: t0, victron: {}, socPct: 50, capacityWh: 19290, floorPct: 11 });
    t.tick({ nowMs: t0 + 60_000, victron: { gridToBatteryW: 12_000, gridImportW: 12_000 }, socPct: 50, capacityWh: 19290, floorPct: 11 });
    assert.ok(t.summary().gridWh > 100);
    assert.equal(t.isLocked(), true, 'erst gesperrt');
    // Akku entleert sich bis knapp unter den Boden (real 10,95 %, Boden 11 %), idle (kein Laden), über 60 s.
    for (let i = 1; i <= 8; i++) t.tick({ nowMs: t0 + 60_000 + i * 10_000, victron: {}, socPct: 10.95, capacityWh: 19290, floorPct: 11 });
    near(t.summary().gridWh, 0, 0.01);
    assert.equal(t.isLocked(), false, 'Sperre gefallen (M10)');
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('Sperre mit Hysterese: an über 100 Wh, frei erst bei höchstens 50 Wh', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.now();
    // Ladestand 1,1 % von 10 kWh = 110 Wh Inhalt (M21: der Anteil ist nie größer als der Inhalt).
    t.tick({ nowMs: t0, victron: {}, socPct: 1.1, capacityWh: 10_000 });
    t.tick({ nowMs: t0 + 60_000, victron: { gridToBatteryW: 6_600, gridImportW: 6_600 }, socPct: 1.1, capacityWh: 10_000 });
    assert.equal(t.isLocked(), true);   // 110 Wh
    // Anteil 100 % (110 Wh bei 110 Wh Inhalt): 30 Wh ins Haus → 80 Wh, bleibt gesperrt
    t.tick({ nowMs: t0 + 70_000, victron: { batteryDirectUseW: 10_800 }, socPct: 1.1, capacityWh: 10_000 });
    assert.ok(t.summary().gridWh < 100 && t.summary().gridWh > 50, `${t.summary().gridWh}`);
    assert.equal(t.isLocked(), true, 'zwischen 50 und 100 Wh bleibt die Sperre');
    t.tick({ nowMs: t0 + 80_000, victron: { batteryDirectUseW: 18_000 }, socPct: 1.1, capacityWh: 10_000 });
    assert.equal(t.isLocked(), false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('Zurücksetzen nur ausdrücklich, mit Protokollzeile', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.now();
    t.tick({ nowMs: t0, victron: {}, socPct: 50, capacityWh: 77_000 });
    t.tick({ nowMs: t0 + 60_000, victron: { gridToBatteryW: 12_000, gridImportW: 12_000 }, socPct: 50, capacityWh: 77_000 });
    assert.equal(t.isLocked(), true);
    const r = t.reset({ reason: 'Test', actor: 'test' });
    assert.equal(r.ok, true);
    assert.equal(t.summary().gridWh, 0);
    assert.equal(t.isLocked(), false);
    const lines = fs.readFileSync(path.join(dir, GRID_SHARE_PROTOCOL_FILE), 'utf8').trim().split('\n').map((l) => JSON.parse(l));
    const reset = lines.find((l) => l.event === 'reset');
    assert.ok(reset);
    near(reset.gridKwh, 0.2, 0.001);
    // Nachweis für den Direktvermarkter: Grund und Auslöser stehen auch im CSV.
    const csv = t.protocolCsv().split('\n');
    assert.match(csv[0], /;Sperre gilt;Grund;Ausgelöst von$/);
    assert.ok(csv.some((l) => l.includes(';reset;') && l.endsWith(';Test;test')), csv.join('\n'));
    // Freitext wird nie zur Formel und bricht keine Zeile.
    t.tick({ nowMs: t0 + 120_000, victron: { gridToBatteryW: 12_000, gridImportW: 12_000 }, socPct: 50, capacityWh: 77_000 });
    t.reset({ reason: '=HYPERLINK("http://x")\rzwei', actor: 'test' });
    const csv2 = t.protocolCsv();
    assert.ok(csv2.includes(`"'=HYPERLINK(""http://x"")\rzwei"`), csv2);
    const ro = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir, readOnly: true });
    assert.equal(ro.reset({}).ok, false, 'nur der zählende Prozess setzt zurück');
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('Zähler: integriert, sperrt über der Schwelle, meldet den Wechsel und übersteht einen Neustart', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
    const changes = [];
    const logs = [];
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: (e, d) => logs.push({ e, d }), dataDir: dir, onLockChange: (l) => changes.push(l) });
    const t0 = Date.parse('2026-11-02T01:00:00Z');
    t.tick({ nowMs: t0, victron: { gridToBatteryW: 0, gridImportW: 0 }, socPct: 20, capacityWh: 77_000 });
    t.tick({ nowMs: t0 + 30_000, victron: { gridToBatteryW: 10_000, gridImportW: 10_000 }, socPct: 20, capacityWh: 77_000 });
    assert.ok(GRID_SHARE_LOCK_THRESHOLD_WH > 83.4, 'Schwelle über 83 Wh — 30 s Netzladen sperrt noch nicht');
    assert.equal(t.isLocked(), false);
    const live = t.tick({ nowMs: t0 + 60_000, victron: { gridToBatteryW: 10_000, gridImportW: 10_000 }, socPct: 20, capacityWh: 77_000 });
    near(live.gridWh, 166.67, 0.1);
    assert.equal(t.isLocked(), true);
    assert.deepEqual(changes, [true]);
    assert.ok(logs.some((l) => l.e === 'grid_share_lock' && l.d.locked === true));

    // Neustart: neuer Zähler liest den gespeicherten Stand.
    const t2 = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    near(t2.summary().gridWh, 166.67, 0.1);
    assert.equal(t2.isLocked(), true);
    assert.ok(fs.existsSync(path.join(dir, GRID_SHARE_STATE_FILE)));
    const protocol = fs.readFileSync(path.join(dir, GRID_SHARE_PROTOCOL_FILE), 'utf8').trim().split('\n').map((l) => JSON.parse(l));
    assert.equal(protocol[0].event, 'lock_on');

    // Entladen ins Haus mit Akku-Inhalt 166,67 Wh (Ladestand-Kappung) → Anteil sinkt bis unter die Schwelle.
    t2.tick({ nowMs: t0 + 120_000, victron: {}, socPct: 20, capacityWh: 77_000 });
    for (let i = 1; i <= 120; i++) {
      t2.tick({ nowMs: t0 + 120_000 + i * 30_000, victron: { batteryDirectUseW: 20_000 }, socPct: 0, capacityWh: 77_000 });
    }
    assert.equal(t2.isLocked(), false, 'Akku leer → Anteil weg → Sperre frei');
    const s = t2.summary();
    assert.ok(s.today.batteryToHomeFromGridKwh > 0.16, `Akku→Haus aus Netzstrom ${s.today.batteryToHomeFromGridKwh}`);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('Zähler: Lücken zählen höchstens 60 s, Tageswechsel schreibt eine Tageszeile ins Protokoll', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const a = Date.parse('2026-11-02T20:00:00Z');
    t.tick({ nowMs: a, victron: {}, socPct: 50, capacityWh: 77_000 });
    t.tick({ nowMs: a + 2 * 3_600_000, victron: { gridToBatteryW: 6_000, gridImportW: 6_000 }, socPct: 50, capacityWh: 77_000 });
    near(t.summary().gridWh, 100, 0.01);   // 6 kW × 60 s, nicht × 2 h
    // 23:59:50 → 00:00:10 Ortszeit
    t.tick({ nowMs: Date.parse('2026-11-02T22:59:50Z'), victron: {}, socPct: 50, capacityWh: 77_000 });
    t.tick({ nowMs: Date.parse('2026-11-02T23:00:10Z'), victron: {}, socPct: 50, capacityWh: 77_000 });
    const lines = fs.readFileSync(path.join(dir, GRID_SHARE_PROTOCOL_FILE), 'utf8').trim().split('\n').map((l) => JSON.parse(l));
    const day = lines.find((l) => l.event === 'day');
    assert.ok(day, 'Tageszeile');
    assert.equal(day.date, '2026-11-02');
    near(day.gridToBatteryKwh, 0.1, 0.001);
    assert.equal(t.summary().today.date, '2026-11-03');
    const csv = t.protocolCsv();
    assert.match(csv.split('\n')[0], /^Zeit;Ereignis;Datum/);
    assert.match(csv, /2026-11-02/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('Zähler ohne Schreibrecht (Web-Prozess) liest den Stand aus der Datei', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
    const w = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.now();
    w.tick({ nowMs: t0, victron: {}, socPct: 50, capacityWh: 77_000 });
    w.tick({ nowMs: t0 + 60_000, victron: { gridToBatteryW: 12_000, gridImportW: 12_000 }, socPct: 50, capacityWh: 77_000 });
    assert.equal(w.isLocked(), true);
    const r = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir, readOnly: true });
    assert.equal(r.isLocked(), true);
    near(r.summary().gridWh, 200, 0.1);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('Sperre folgt der Einstellung: mit MiSpeL-Option keine Sperre trotz Anteil', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, mispel: { mode: 'abgrenzung' } }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.now();
    t.tick({ nowMs: t0, victron: {}, socPct: 50, capacityWh: 77_000 });
    t.tick({ nowMs: t0 + 60_000, victron: { gridToBatteryW: 12_000, gridImportW: 12_000 }, socPct: 50, capacityWh: 77_000 });
    assert.equal(t.isLocked(), false);
    assert.equal(t.summary().applies, false);
    near(t.summary().gridWh, 200, 0.1);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// ── Unsichere Akkuwerte: nie abbuchen (Gegenprüfung Release 1.0.9, P2) ─────────
//
// Fallen Akkuleistung oder Ladestand aus (Lesefehler, alter Stempel, Einfrier-
// Wächter, Kreuzprobe), behält polling.js den letzten Wert. Würde der Zähler
// damit weiter Entladung abbuchen, fiele die Akku-Einspeisesperre, obwohl
// niemand weiß, ob der Akku entladen hat. Zubuchen (Netz → Akku) zählt weiter.

const lockedCfg = () => ({ optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } });

/** Zähler mit 200 Wh Netzstrom im Akku (Sperre an), Stempel frisch zu t0 + 60 s. */
function charged200(dir, { logs = [] } = {}) {
  const t = createGridShareTracker({ getCfg: lockedCfg, pushLog: (e, d, l) => logs.push({ e, d, l }), dataDir: dir });
  const t0 = Date.parse('2026-11-02T08:00:00Z');
  t.tick({ nowMs: t0, victron: {}, socPct: 50, capacityWh: 10_000 });
  t.tick({ nowMs: t0 + 60_000, victron: { gridToBatteryW: 12_000, gridImportW: 12_000 }, socPct: 50, capacityWh: 10_000 });
  near(t.summary().gridWh, 200, 0.01);
  assert.equal(t.isLocked(), true);
  return { t, t0: t0 + 60_000, logs };
}

test('Reproduktion: 74 min Entladung mit Lesefehler, altem Stempel und Einfrier-Wächter bucht nichts ab, Sperre bleibt', () => {
  const dir = mkDir();
  try {
    const { t, t0, logs } = charged200(dir);
    const old = t0 - 60_000;
    for (let i = 1; i <= 74; i += 1) {
      t.tick({
        nowMs: t0 + i * 60_000, socPct: 50, capacityWh: 10_000,
        victron: {
          batteryDirectUseW: 6_000,
          errors: { batteryPowerW: 'timeout', soc: 'timeout' },
          fieldUpdatedAt: { batteryPowerW: old, soc: old },
          freeze: { active: true },
        },
      });
    }
    near(t.summary().gridWh, 200, 0.01);
    assert.equal(t.isLocked(), true, 'Sperre darf bei unbekannter Entladung nicht fallen');
    assert.equal(t.summary().today.batteryToHomeFromGridKwh, 0);
    assert.equal(logs.filter((l) => l.e === 'grid_share_uncertain').length, 1, 'einmal je Episode, nicht je Takt');
    assert.equal(t.summary().today.uncertainMinutes, 74);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('jedes Unsicherheits-Merkmal allein verhindert das Abbuchen — auch für den zweiten Akku; frische Werte buchen ab', () => {
  const cases = [
    ['Lesefehler Akkuleistung', (n) => ({ errors: { batteryPowerW: 'timeout' }, fieldUpdatedAt: { batteryPowerW: n, soc: n } })],
    ['Lesefehler Ladestand', (n) => ({ errors: { soc: 'timeout' }, fieldUpdatedAt: { batteryPowerW: n, soc: n } })],
    ['Einfrier-Wächter', (n) => ({ freeze: { active: true }, fieldUpdatedAt: { batteryPowerW: n, soc: n } })],
    ['Kreuzprobe widerspricht', (n) => ({ sourceMismatch: { active: true }, fieldUpdatedAt: { batteryPowerW: n, soc: n } })],
    ['Akkuleistung veraltet', (n) => ({ fieldUpdatedAt: { batteryPowerW: n - 120_000, soc: n } })],
    ['Ladestand veraltet', (n) => ({ fieldUpdatedAt: { batteryPowerW: n, soc: n - 120_000 } })],
    ['MQTT-Wert alt trotz frischem Abfrage-Stempel', (n) => ({ fieldUpdatedAt: { batteryPowerW: n, soc: n }, fieldSourceAt: { batteryPowerW: n - 120_000 } })],
  ];
  for (const [name, flags] of cases) {
    const dir = mkDir();
    try {
      const { t, t0 } = charged200(dir);
      const n = t0 + 60_000;
      t.tick({
        nowMs: n, socPct: 50, capacityWh: 10_000,
        victron: { batteryDirectUseW: 6_000, batteryToGridW: 3_000, secondBatteryDirectUseW: 2_000, secondBatteryToGridW: 2_000, ...flags(n) },
      });
      near(t.summary().gridWh, 200, 0.01);
      assert.equal(t.isLocked(), true, name);
      assert.equal(t.summary().toHomeW, 0, `${name}: keine Live-Leistung aus Netzstrom`);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  }
  // Gegenprobe: dieselbe Entladung mit frischen Werten bucht ab.
  const dir = mkDir();
  try {
    const { t, t0 } = charged200(dir);
    const n = t0 + 60_000;
    t.tick({
      nowMs: n, socPct: 50, capacityWh: 10_000,
      victron: { batteryDirectUseW: 6_000, secondBatteryDirectUseW: 2_000, errors: {}, fieldUpdatedAt: { batteryPowerW: n - 5_000, soc: n - 5_000 }, fieldSourceAt: { batteryPowerW: n - 2_000 } },
    });
    assert.ok(t.summary().gridWh < 200, `${t.summary().gridWh}`);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('unsicher: Zubuchen zählt weiter, der Ladestand kappt nicht', () => {
  const dir = mkDir();
  try {
    const { t, t0 } = charged200(dir);
    const bad = (n) => ({ errors: { soc: 'timeout' }, fieldUpdatedAt: { batteryPowerW: n, soc: n } });
    t.tick({ nowMs: t0 + 60_000, socPct: 50, capacityWh: 10_000, victron: { gridToBatteryW: 6_000, gridImportW: 6_000, ...bad(t0 + 60_000) } });
    near(t.summary().gridWh, 300, 0.01);
    // Ladestand 0 % (Fehlwert) über mehrere Minuten: keine Kappung.
    for (let i = 2; i <= 6; i += 1) t.tick({ nowMs: t0 + i * 60_000, socPct: 0, capacityWh: 10_000, victron: bad(t0 + i * 60_000) });
    near(t.summary().gridWh, 300, 0.01);
    assert.equal(t.summary().today.lossFromGridKwh, 0);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('zweite Anlage einbezogen, aber ihre Werte veraltet: nichts abbuchen', () => {
  const dir = mkDir();
  try {
    const { t, t0 } = charged200(dir);
    const n = t0 + 60_000;
    t.tick({ nowMs: n, socPct: 50, capacityWh: 10_000, secondBatteryStale: true, victron: { batteryDirectUseW: 6_000, fieldUpdatedAt: { batteryPowerW: n, soc: n } } });
    near(t.summary().gridWh, 200, 0.01);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// Feld Nebeling 19.11.: 575 min unsichere Akkuwerte, die Sperre fiel nie — im Leitstand nicht zu sehen.
test('Episode im Zustand: summary().uncertain zeigt Gründe, auch im lesenden Web-Prozess; weg nach dem Ende', () => {
  const dir = mkDir();
  try {
    const { t, t0 } = charged200(dir);
    const bad = (n) => ({ errors: { soc: 'MQTT-Wert nicht verfügbar oder veraltet für: soc' }, fieldUpdatedAt: { batteryPowerW: n, soc: n } });
    const good = (n) => ({ errors: {}, fieldUpdatedAt: { batteryPowerW: n, soc: n } });
    assert.equal(t.summary().uncertain, null, 'vorher nichts');
    t.tick({ nowMs: t0 + 30_000, socPct: 6, capacityWh: 10_000, victron: bad(t0 + 30_000) });
    const u = t.summary().uncertain;
    assert.deepEqual(u?.reasons, ['soc_error']);
    assert.equal(u.since, new Date(t0 + 30_000).toISOString());
    t.persist();
    const web = createGridShareTracker({ getCfg: () => ({}), dataDir: dir, readOnly: true });
    assert.deepEqual(web.summary().uncertain?.reasons, ['soc_error'], 'Web-Prozess sieht es aus der Datei');
    for (let i = 1; i <= 7; i += 1) t.tick({ nowMs: t0 + 30_000 + i * 10_000, socPct: 6, capacityWh: 10_000, victron: good(t0 + 30_000 + i * 10_000) });
    assert.equal(t.summary().uncertain, null, 'nach 60 s sicherer Werte weg');
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('Neustart: eine alte Unsicherheit aus der Datei verschwindet mit dem ersten sicheren Wert', () => {
  const dir = mkDir();
  try {
    const { t, t0 } = charged200(dir);
    t.tick({ nowMs: t0 + 30_000, socPct: 6, capacityWh: 10_000, victron: { errors: { soc: 'x' }, fieldUpdatedAt: { batteryPowerW: t0 + 30_000, soc: t0 + 30_000 } } });
    t.persist();
    const t2 = createGridShareTracker({ getCfg: () => ({}), dataDir: dir });
    assert.ok(t2.summary().uncertain, 'aus der Datei geladen');
    t2.tick({ nowMs: t0 + 40_000, socPct: 6, capacityWh: 10_000, victron: { errors: {}, fieldUpdatedAt: { batteryPowerW: t0 + 40_000, soc: t0 + 40_000 } } });
    assert.equal(t2.summary().uncertain, null);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// Codex cbd4195e P2: nach einem Neustart kann die neue Episode andere Gründe in gleicher Anzahl haben.
test('Neustart mit anderer Ursache: neue Episode ersetzt die alten Gründe', () => {
  const dir = mkDir();
  try {
    const { t, t0 } = charged200(dir);
    t.tick({ nowMs: t0 + 30_000, socPct: 6, capacityWh: 10_000, victron: { errors: { soc: 'x' }, fieldUpdatedAt: { batteryPowerW: t0 + 30_000, soc: t0 + 30_000 } } });
    t.persist();
    const t2 = createGridShareTracker({ getCfg: () => ({}), dataDir: dir });
    t2.tick({ nowMs: t0 + 40_000, socPct: 6, capacityWh: 10_000, victron: { errors: { batteryPowerW: 'y' }, fieldUpdatedAt: { batteryPowerW: t0 + 40_000, soc: t0 + 40_000 } } });
    assert.deepEqual(t2.summary().uncertain?.reasons, ['battery_power_error']);
    assert.equal(t2.summary().uncertain.since, new Date(t0 + 40_000).toISOString());
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('Episode: Ende erst nach 60 s sicherer Werte im Log, Tageszeile und CSV nennen die Minuten ohne Abbuchung', () => {
  const dir = mkDir();
  try {
    const { t, t0, logs } = charged200(dir);
    const bad = (n) => ({ errors: { batteryPowerW: 'timeout' }, fieldUpdatedAt: { batteryPowerW: n, soc: n } });
    const good = (n) => ({ errors: {}, fieldUpdatedAt: { batteryPowerW: n, soc: n } });
    // Flattern: unsicher, kurz sicher, wieder unsicher → eine Episode.
    t.tick({ nowMs: t0 + 30_000, socPct: 50, capacityWh: 10_000, victron: bad(t0 + 30_000) });
    t.tick({ nowMs: t0 + 40_000, socPct: 50, capacityWh: 10_000, victron: good(t0 + 40_000) });
    t.tick({ nowMs: t0 + 50_000, socPct: 50, capacityWh: 10_000, victron: bad(t0 + 50_000) });
    assert.equal(logs.filter((l) => l.e === 'grid_share_uncertain').length, 1);
    const start = logs.find((l) => l.e === 'grid_share_uncertain');
    assert.deepEqual(start.d.reasons, ['battery_power_error']);
    assert.equal(start.l, 'warn');
    for (let i = 1; i <= 7; i += 1) t.tick({ nowMs: t0 + 50_000 + i * 10_000, socPct: 50, capacityWh: 10_000, victron: good(t0 + 50_000 + i * 10_000) });
    assert.equal(logs.filter((l) => l.e === 'grid_share_uncertain_end').length, 1);
    // Tageswechsel → Tageszeile mit den Minuten ohne Abbuchung.
    t.tick({ nowMs: Date.parse('2026-11-02T23:00:10Z'), socPct: 50, capacityWh: 10_000, victron: good(Date.parse('2026-11-02T23:00:10Z')) });
    const day = fs.readFileSync(path.join(dir, GRID_SHARE_PROTOCOL_FILE), 'utf8').trim().split('\n').map((l) => JSON.parse(l)).find((l) => l.event === 'day');
    assert.ok(day);
    assert.ok(day.uncertainMinutes > 0, JSON.stringify(day));
    assert.match(t.protocolCsv().split('\n')[0], /Akkuwerte unsicher min/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('MQTT-Weg: der Poller merkt sich das Alter des MQTT-Werts, der Zähler bucht mit altem Wert nicht ab', async () => {
  const { createMqttTransport } = await import('../transport-mqtt.js');
  const { createPoller } = await import('../polling.js');
  // staleMaxAgeMs 0 = Transport-Frische aus: der Wert wird geliefert und frisch
  // gestempelt, obwohl er 10 min alt ist.
  const tr = createMqttTransport({ host: '', mqtt: { schema: 'dvhub', topicPrefix: 'dvhub', staleMaxAgeMs: 0 } });
  const old = Date.now() - 600_000;
  tr.ingest('grid_total', 0);
  tr.ingest('battery_power', -6_000, old);
  tr.ingest('battery_soc', 50);
  const state = {
    meter: { ok: false, updatedAt: 0, raw: [], grid_l1_w: 0, grid_l2_w: 0, grid_l3_w: 0, grid_total_w: 0, error: null },
    victron: { errors: {}, updatedAt: 0, fieldUpdatedAt: {} },
    dvRegs: new Array(8).fill(0),
    energy: { day: '2026-11-02', importWh: 0, exportWh: 0, costEur: 0, revenueEur: 0, lastTs: 0 },
  };
  const pcfg = {
    pollMs: 500, gridPositiveMeans: 'grid_import',
    points: { soc: { enabled: true }, batteryPowerW: { enabled: true } },
    epex: { timezone: 'UTC' }, userEnergyPricing: {}, dvControl: {},
  };
  const poller = createPoller({
    state, getCfg: () => pcfg, transport: tr, pushLog: () => {},
    energyPath: path.join(os.tmpdir(), 'grid-share-mqtt-test.json'), onPollComplete: () => {},
    epexNowNext: () => ({ current: { ct_kwh: 0 } }),
  });
  await poller.requestPoll();
  assert.equal(state.victron.batteryPowerW, -6_000);
  assert.ok(state.victron.batteryDirectUseW > 0, 'Entladung kommt im Fluss an');
  assert.ok(Date.now() - state.victron.fieldUpdatedAt.batteryPowerW < 5_000, 'Abfrage-Stempel ist frisch');
  assert.equal(state.victron.fieldSourceAt?.batteryPowerW, old, 'Alter des MQTT-Werts');

  const dir = mkDir();
  try {
    const t = createGridShareTracker({ getCfg: lockedCfg, pushLog: () => {}, dataDir: dir });
    const n = Date.now();
    t.tick({ nowMs: n - 60_000, victron: {}, socPct: 50, capacityWh: 10_000 });
    t.tick({ nowMs: n - 1, victron: { gridToBatteryW: 12_000, gridImportW: 12_000 }, socPct: 50, capacityWh: 10_000 });
    t.tick({ nowMs: n + 59_999, victron: { ...state.victron }, socPct: 50, capacityWh: 10_000 });
    near(t.summary().gridWh, 200, 0.01);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// ── Gegenprüfung 4cf16a5a (Claude, Runde 1) ───────────────────────────────────

test('alte Ladeleistung bei frischem Ladestand: Zubuchen wird am Ladestand gekappt und im Protokoll als unsicher ausgewiesen (P2)', () => {
  const dir = mkDir();
  try {
    const { t, t0 } = charged200(dir);
    // Akkuleistung mit Lesefehler (alter Wert +6000 W), Haus zieht 1 kW aus dem
    // Netz, Ladestand frisch bei 50 % von 10 kWh → Obergrenze 5 kWh (M21: der
    // Inhalt, sofort; vorher 5,1 kWh nach 60 s Bestätigung).
    // 6 h × 1 kW = 6 kWh + 200 Wh → ohne Kappung 6,2 kWh.
    for (let i = 1; i <= 360; i += 1) {
      const n = t0 + i * 60_000;
      t.tick({ nowMs: n, socPct: 50, capacityWh: 10_000, victron: { gridToBatteryW: 6_000, gridImportW: 1_000, errors: { batteryPowerW: 'timeout' }, fieldUpdatedAt: { batteryPowerW: t0, soc: n } } });
    }
    near(t.summary().gridWh, 5_000, 0.01);
    const s = t.summary();
    assert.ok(s.today.uncertainGridToBatteryKwh > 0, 'Zubuchen bei unsicheren Werten ist ausgewiesen');
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('der Zähler wird nie größer als die Akkukapazität, auch ohne Ladestand (P2)', () => {
  const r = stepGridShare(9_900, { dtMs: 3_600_000, gridToBatteryW: 6_000, socPct: null, capacityWh: 10_000 });
  near(r.gridWh, 10_000);
  near(r.lossWh, 5_900);
  const dir = mkDir();
  try {
    const { t, t0 } = charged200(dir);
    const frozen = { freeze: { active: true } };
    for (let i = 1; i <= 180; i += 1) t.tick({ nowMs: t0 + i * 60_000, socPct: 50, capacityWh: 10_000, victron: { gridToBatteryW: 6_000, gridImportW: 6_000, ...frozen } });
    assert.ok(t.summary().gridWh <= 10_000 + 0.01, `${t.summary().gridWh}`);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('Einfrier-Verdacht aus dem Stable-Kanal (freezeSuspect) verhindert das Abbuchen (P2)', () => {
  const dir = mkDir();
  try {
    const { t, t0 } = charged200(dir);
    const n = t0 + 60_000;
    t.tick({ nowMs: n, socPct: 50, capacityWh: 10_000, victron: { batteryDirectUseW: 6_000, freezeSuspect: { active: true }, fieldUpdatedAt: { batteryPowerW: n, soc: n } } });
    near(t.summary().gridWh, 200, 0.01);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('MQTT-Wertalter mit eigener Frist: kurzes telemetryMaxAgeMs macht 30 s alte Keepalive-Werte nicht unsicher (P3)', () => {
  const dir = mkDir();
  try {
    const cfg = { ...lockedCfg(), victron: { telemetryMaxAgeMs: 20_000 } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.parse('2026-11-02T08:00:00Z');
    t.tick({ nowMs: t0, victron: {}, socPct: 50, capacityWh: 10_000 });
    t.tick({ nowMs: t0 + 60_000, victron: { gridToBatteryW: 12_000, gridImportW: 12_000 }, socPct: 50, capacityWh: 10_000 });
    const n = t0 + 120_000;
    t.tick({ nowMs: n, socPct: 50, capacityWh: 10_000, victron: { batteryDirectUseW: 6_000, fieldUpdatedAt: { batteryPowerW: n, soc: n }, fieldSourceAt: { batteryPowerW: n - 2_000, soc: n - 30_000 } } });
    assert.ok(t.summary().gridWh < 200, `${t.summary().gridWh}`);
    assert.equal(gridShareBatteryUncertainReasons({ fieldUpdatedAt: { soc: n - 30_000 } }, n, 20_000).includes('soc_stale'), true, 'Abfrage-Stempel folgt weiter telemetryMaxAgeMs');
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('am Kapazitätsdeckel mit weiterem Zufluss: der erste frische Ladestand kappt sofort (Gegenprüfung c1bc97e0, P3; M21)', () => {
  const dir = mkDir();
  try {
    const { t, t0 } = charged200(dir);
    // Ausfall ohne Ladestand: Zähler läuft bis an den Deckel 10 kWh.
    for (let i = 1; i <= 120; i += 1) t.tick({ nowMs: t0 + i * 60_000, socPct: 50, capacityWh: 10_000, victron: { gridToBatteryW: 6_000, gridImportW: 6_000, errors: { soc: 'timeout' } } });
    near(t.summary().gridWh, 10_000, 0.01);
    // Ladestand wieder frisch bei 50 %, Netzladen läuft weiter → sofort auf den Inhalt 5 kWh (M21, vorher 5,1 kWh nach 60 s).
    t.tick({ nowMs: t0 + 121 * 60_000, socPct: 50, capacityWh: 10_000, victron: { gridToBatteryW: 6_000, gridImportW: 6_000 } });
    near(t.summary().gridWh, 5_000, 0.01);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// ── Jede echte Netzladung zählt (Gegenprüfung Release 1.0.9, P2) ───────────
// Christin: „dass wir rechnerisch nie Netzstrom verkaufen und Marktprämie dafür
// kassieren, will ich ausschließen.“ Gezählt wird jede tatsächliche Netzladung,
// egal wer sie auslöst und ob Netzlade- oder MiSpeL-Freigabe gesetzt ist.
// Regelrauschen filtert ein gleitendes 30-s-Fenster (filterGridInflow): im
// Mittel mindestens 150 W und mindestens 10 s lang Werte ab 150 W — dann zählt
// die Ladung ab ihrem ersten Wert ab 150 W, auch kurze Einbrüche.

for (const [name, optimizer] of [
  ['„Netzladen erlaubt“ ohne MiSpeL-Freigabe (Codex-Reproduktion)', { allowGridCharge: true, gridChargeWithoutMispel: false, mispel: { mode: 'none' } }],
  ['ohne „Netzladen erlaubt“ (Handeingabe, Zeitplan, fremde Steuerung)', { allowGridCharge: false }],
  ['mit Freigabe', { allowGridCharge: true, gridChargeWithoutMispel: true }],
]) {
  test(`echte Netzladung zählt — ${name}`, () => {
    const dir = mkDir();
    try {
      const cfg = { optimizer, schedule: { timezone: 'Europe/Berlin' } };
      const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
      const t0 = Date.parse('2026-11-03T02:00:00Z');
      // zehn Minuten 6 kW Netz → Akku, im Sekundentakt wie polling.js
      tickEverySecond(t, t0, 0, 600, { gridToBatteryW: 6_000, gridImportW: 6_500 });
      near(t.summary().gridWh, 1_000, 2);
      assert.equal(t.isLocked(), true, 'Akku-Einspeisung gesperrt');
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
}

test('Regelrauschen zählt nicht: stundenlang 40–140 W, kurze Regelvorgänge (5 s 2 kW)', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: false, mispel: { mode: 'none' } }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.parse('2026-11-03T08:00:00Z');
    for (let s = 0; s <= 3 * 3600; s += 1) {
      // Pendeln um den Sollwert (40–140 W), alle fünf Minuten eine Wolke: 5 s lang 2 kW
      const w = s % 300 < 5 ? 2_000 : 90 + 50 * Math.sin(s / 7);
      t.tick({ nowMs: t0 + s * 1_000, victron: { gridToBatteryW: w, gridImportW: w }, socPct: 50, capacityWh: 77_000 });
    }
    assert.equal(t.summary().gridWh, 0);
    assert.equal(t.isLocked(), false);
    assert.ok(t.summary().today.filteredGridToBatteryKwh > 0.2, `verworfen ausgewiesen: ${t.summary().today.filteredGridToBatteryKwh}`);
    // 20 s mit 2 kW sind kein Regelvorgang mehr, sondern Netzladung: zählt ganz.
    const before = t.summary().gridWh;
    tickEverySecond(t, t0, 3 * 3600 + 1, 3 * 3600 + 20, { gridToBatteryW: 2_000, gridImportW: 2_000 });
    tickEverySecond(t, t0, 3 * 3600 + 21, 3 * 3600 + 80, { gridToBatteryW: 60, gridImportW: 60 });
    // 21 s: der letzte Wert der Schleife (s = 10 800) war selbst der Beginn einer Wolke.
    near(t.summary().gridWh - before, 2_000 * 21 / 3600, 0.6);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test('laufende Netzladung: kurzer Einbruch unter 150 W zählt weiter, danach endet sie', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: false }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.parse('2026-11-03T02:00:00Z');
    tickEverySecond(t, t0, 0, 120, { gridToBatteryW: 3_000, gridImportW: 3_000 });     // 100 Wh
    tickEverySecond(t, t0, 121, 125, { gridToBatteryW: 50, gridImportW: 50 });        // Messeinbruch
    tickEverySecond(t, t0, 126, 245, { gridToBatteryW: 3_000, gridImportW: 3_000 });   // weiter, 100 Wh
    near(t.summary().gridWh, 200 + 50 * 5 / 3600, 0.5);
    // Danach Ende: Rauschen zählt nur, solange das Fenster noch die Ladung sieht.
    tickEverySecond(t, t0, 246, 300, { gridToBatteryW: 60, gridImportW: 60 });
    const atEnd = t.summary().gridWh;
    assert.ok(atEnd - 200 < 0.6, `Nachlauf ${atEnd - 200} Wh`);
    tickEverySecond(t, t0, 301, 400, { gridToBatteryW: 60, gridImportW: 60 });
    assert.equal(t.summary().gridWh, atEnd, 'danach nichts mehr');
    // Neue kurze Spitze (8 s, unter einem Drittel des Fensters) nach dem Ende: verworfen.
    tickEverySecond(t, t0, 401, 408, { gridToBatteryW: 3_000, gridImportW: 3_000 });
    tickEverySecond(t, t0, 411, 460, { gridToBatteryW: 0, gridImportW: 0 });
    assert.equal(t.summary().gridWh, atEnd);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// Gegenprüfung 52a6c756 (P2): Eine stockende Netzladung (PV schwankt um die
// Ladeleistung: 25 s 500 W, 1 s 0 W) wurde nie bestätigt — alles verworfen.
test('stockende Netzladung (25 s 500 W, 1 s 0 W) zählt', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.parse('2026-11-03T10:00:00Z');
    tickEverySecond(t, t0, 0, 3600, (s) => (s % 26 === 25 ? { gridToBatteryW: 0, gridImportW: 0 } : { gridToBatteryW: 500, gridImportW: 500 }));
    near(t.summary().gridWh, 500 * 25 / 26, 3);
    assert.equal(t.isLocked(), true);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// Gegenprüfung 52a6c756 (P3): Nach einer echten Ladung hielt ein einzelner
// 160-W-Wert alle 25 s die Ladung offen — 100 W Pendeln zählte stundenlang.
test('nach einer Ladung: 100 W Pendeln mit 160-W-Spitzen alle 25 s zählt nicht weiter', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.parse('2026-11-03T02:00:00Z');
    tickEverySecond(t, t0, 0, 60, { gridToBatteryW: 3_000, gridImportW: 3_000 });   // 50 Wh
    tickEverySecond(t, t0, 61, 61 + 3 * 3600, (s) => (s % 25 === 0 ? { gridToBatteryW: 160, gridImportW: 160 } : { gridToBatteryW: 100, gridImportW: 100 }));
    const g = t.summary().gridWh;
    assert.ok(g < 51.5, `nur die Ladung und ein kurzer Nachlauf: ${g} Wh`);
    assert.equal(t.isLocked(), false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// Gegenprüfung 52a6c756 (P3): reset() vergaß die vorgemerkte Ladung nicht —
// Energie von vor dem Reset landete danach im genullten Zähler.
test('Reset während einer noch nicht bestätigten Ladung: nur Energie danach zählt', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.parse('2026-11-03T02:00:00Z');
    tickEverySecond(t, t0, 0, 8, { gridToBatteryW: 6_000, gridImportW: 6_000 });
    assert.equal(t.summary().gridWh, 0, 'noch vorgemerkt (8 s, Anlauf)');
    t.reset({ reason: 'Test', nowMs: t0 + 8_500 });
    tickEverySecond(t, t0, 9, 68, { gridToBatteryW: 6_000, gridImportW: 6_000 });
    near(t.summary().gridWh, 6_000 * 60 / 3600, 0.5);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// Gegenprüfung 018dc85f (P3): Mit „mindestens die halbe Fensterzeit“ blieb eine
// Ladung mit 12 s an / 18 s aus (im Mittel 1,2 kW) komplett ungezählt.
test('stockende Netzladung mit 40 % Einschaltzeit (12 s 3 kW, 18 s 0 W) zählt', () => {
  const dir = mkDir();
  try {
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
    const t0 = Date.parse('2026-11-03T10:00:00Z');
    tickEverySecond(t, t0, 0, 3600, (s) => (s % 30 < 12 ? { gridToBatteryW: 3_000, gridImportW: 3_000 } : { gridToBatteryW: 0, gridImportW: 0 }));
    near(t.summary().gridWh, 3_000 * 0.4, 30);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// ── Gesamtprüfung Release 1.0.9: das Protokoll-CSV ist der Nachweis ───────────
// Es exportierte nur die letzten 5000 Zeilen; ältere Sperrwechsel und
// Tageszeilen fehlten im Nachweis für die Direktvermarktung.
test('Protokoll-CSV enthält alle Zeilen, nicht nur die letzten 5000', () => {
  const dir = mkDir();
  try {
    const lines = [];
    for (let i = 0; i < 6_000; i += 1) lines.push(JSON.stringify({ ts: new Date(Date.UTC(2026, 0, 1) + i * 60_000).toISOString(), event: i % 2 ? 'lock_on' : 'lock_off', gridKwh: i }));
    fs.writeFileSync(path.join(dir, GRID_SHARE_PROTOCOL_FILE), lines.join('\n') + '\n');
    const t = createGridShareTracker({ getCfg: () => ({}), pushLog: () => {}, dataDir: dir });
    const rows = t.protocolCsv().trim().split('\n');
    assert.equal(rows.length, 6_001, 'Kopfzeile + alle 6000 Einträge');
    assert.match(rows[1], /^2026-01-01T00:00:00/);
    assert.equal(t.protocol(10).length, 10, 'die Anzeige bleibt begrenzt');
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
});

// Historie „davon Netzstrom“ (Christin 05.12.2026): Summe über das GANZE Protokoll, nicht nur die jüngsten
// Zeilen (Codex 7b7de795 P2) — 3 000 Sperr-Ereignisse nach den Tageszeilen ändern nichts.
test('homeFromGridInRange: Summe Akku→Haus aus Netzstrom im Datumsbereich über das ganze Protokoll', () => {
  const dir = mkDir();
  try {
    const lines = [
      { event: 'day', date: '2026-11-02', batteryToHomeFromGridKwh: 4.5 },
      { event: 'day', date: '2026-11-30', batteryToHomeFromGridKwh: 2.25 },
      { event: 'day', date: '2026-12-01', batteryToHomeFromGridKwh: 1 },
    ];
    for (let i = 0; i < 3000; i++) lines.push({ event: i % 2 ? 'lock_on' : 'lock_off', ts: new Date(Date.UTC(2026, 11, 2) + i * 1000).toISOString() });
    fs.writeFileSync(path.join(dir, GRID_SHARE_PROTOCOL_FILE), lines.map((l) => JSON.stringify(l)).join('\n') + '\n');
    const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
    const t = createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir, readOnly: true });
    // dayRows (06.12.): die Protokolltage des Zeitraums für Tabelle und Verlauf der Historie.
    const sum = (r) => { const { dayRows, ...rest } = r; return { ...rest, dates: dayRows.map((d) => d.date) }; };
    assert.deepEqual(sum(t.homeFromGridInRange('2026-01-01', '2027-01-01')), { batteryToHomeFromGridKwh: 7.75, days: 3, firstDate: '2026-11-02', dates: ['2026-11-02', '2026-11-30', '2026-12-01'] });
    assert.deepEqual(sum(t.homeFromGridInRange('2026-11-01', '2026-12-01')), { batteryToHomeFromGridKwh: 6.75, days: 2, firstDate: '2026-11-02', dates: ['2026-11-02', '2026-11-30'] });
    assert.deepEqual(sum(t.homeFromGridInRange('2026-12-01', '2027-01-01')), { batteryToHomeFromGridKwh: 1, days: 1, firstDate: '2026-11-02', dates: ['2026-12-01'] }, 'Dezember ohne November');
    assert.deepEqual(sum(t.homeFromGridInRange('2026-06-01', '2026-07-01')), { batteryToHomeFromGridKwh: 0, days: 0, firstDate: '2026-11-02', dates: [] });
    assert.equal(t.homeFromGridInRange('2026-12', '2027-01-01'), null, 'kein Datum');
    assert.equal(t.homeFromGridInRange('2027-01-01', '2026-01-01'), null, 'Ende vor Anfang');
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// Codex 1fd65d41 P2: „Alle“ darf ab 800 Tagen nicht die jüngsten Tage verlieren.
test('homeFromGridInRange: dayRows enthält alle Tage, auch über 800', () => {
  const dir = mkDir();
  try {
    const start = Date.UTC(2024, 0, 1);
    const lines = Array.from({ length: 850 }, (_, i) => ({ event: 'day', date: new Date(start + i * 86_400_000).toISOString().slice(0, 10), batteryToHomeFromGridKwh: 1 }));
    fs.writeFileSync(path.join(dir, GRID_SHARE_PROTOCOL_FILE), lines.map((l) => JSON.stringify(l)).join('\n') + '\n');
    const t = createGridShareTracker({ getCfg: () => ({}), pushLog: () => {}, dataDir: dir, readOnly: true });
    const r = t.homeFromGridInRange('2024-01-01', '2027-01-01');
    assert.equal(r.days, 850);
    assert.equal(r.dayRows.length, 850);
    assert.equal(r.dayRows.at(-1).date, lines.at(-1).date);
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
});
