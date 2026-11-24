// 24.11.2026: Der EOS-Plan nannte Eigenverbrauch-Slots „Halten“ (Akku versorgt
// das Haus, SoC fällt), während echtes Akku-Halten (Entladen verboten, Netz deckt
// die Last) als „Netzbezug“ erschien. Diese Tests holen die Beschriftungs-
// Funktionen aus der Einstellungs- und der Familienansicht und prüfen, dass
// beide Fälle unterscheidbar und richtig benannt sind.

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createFamilyService } from '../services/family/index.js';

const publicDir = new URL('../public/', import.meta.url);

/** Quelltext einer benannten Funktion (Klammer-Abgleich ab `function name(`). */
function extractFunction(src, name) {
  const start = src.indexOf(`function ${name}(`);
  assert.ok(start >= 0, `${name} nicht gefunden`);
  let depth = 0;
  for (let i = src.indexOf('{', start); i < src.length; i++) {
    if (src[i] === '{') depth++;
    else if (src[i] === '}' && --depth === 0) return src.slice(start, i + 1);
  }
  throw new Error(`${name}: Ende nicht gefunden`);
}

function load(file, name, deps = {}) {
  const src = extractFunction(readFileSync(new URL(file, publicDir), 'utf8'), name);
  // eslint-disable-next-line no-new-func
  return new Function(...Object.keys(deps), `${src}\nreturn ${name};`)(...Object.values(deps));
}

const settingsAction = load('settings.js', 'actionCell', { escHtmlForecastInspector: (s) => String(s) });
const familyAction = load('family.js', 'famEosActionLabel');
const familySlot = load('family.js', 'famOptimizerSlotLabel', { formatKw: (kw) => `${kw} kW` });

test('Einstellungen: hold = „→ Eigenverbrauch“, battery_hold zeigt das Server-Etikett', () => {
  assert.equal(settingsAction({ zeitplanAction: 'hold', zeitplanLabel: 'Eigenverbrauch' }).html, '→ Eigenverbrauch');
  const held = settingsAction({ zeitplanAction: 'battery_hold', zeitplanLabel: 'Akku halten (Netz deckt Last)' });
  assert.equal(held.html, '⏸ Akku halten (Netz deckt Last)');
  assert.equal(settingsAction({ zeitplanAction: 'grid_draw' }).html, '⊘ Netzbezug');
});

test('Familie: hold = „→ Eigenverbrauch“, battery_hold zeigt das Server-Etikett', () => {
  assert.equal(familyAction({ zeitplanAction: 'hold' }).txt, '→ Eigenverbrauch');
  assert.equal(familyAction({ zeitplanAction: 'battery_hold', zeitplanLabel: 'Akku halten' }).txt, '⏸ Akku halten');
});

test('Ältere Backends ohne zeitplanAction: SoC fällt kaum, kein Netz → Eigenverbrauch', () => {
  assert.equal(settingsAction({ socPct: 60 }, 60).html, '→ Eigenverbrauch');
  assert.equal(familyAction({ socPct: 60 }, 60).txt, '→ Eigenverbrauch');
  assert.equal(familyAction({ socPct: 60, gridConsumptionWh: 300 }, 60).txt, '↓ Netzbezug');
});

test('Familie: Halte-Regel (closedLoopHold) heißt „Akku halten“, nicht „Netzladen“', () => {
  assert.equal(familySlot({ target: 'gridSetpointW', gridW: 1400, hold: true }), 'Akku halten (Netz deckt Last)');
  assert.equal(familySlot({ target: 'gridSetpointW', gridW: 3000, hold: false }), 'Netzladen 3 kW');
});

test('Familien-Dienst reicht closedLoopHold der EOS-Regeln als hold durch', () => {
  const now = Date.now();
  const rule = (extra) => ({ source: 'forecast_optimizer', target: 'gridSetpointW', slotTs: now, slotEndTs: now + 900_000, ...extra });
  const svc = createFamilyService({
    state: { schedule: { rules: [rule({ value: 1400, closedLoopHold: true }), rule({ value: 3000, slotTs: now + 900_000, slotEndTs: now + 1_800_000 })] } },
    getCfg: () => ({}),
    pushLog: () => {},
    optimizerService: null,
  });
  const { planSlots } = svc.buildFamilyStatus().optimizer;
  assert.deepEqual(planSlots.map((s) => [s.gridW, s.hold]), [[1400, true], [3000, false]]);
});
