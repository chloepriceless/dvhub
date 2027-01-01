// test/leitstand-nebel-hint.test.js — Hinweis des Nebelmodus in der Kachel
// „PV-Tagesprognose“: Der Server liefert den fertigen Satz in meta.nebel.hinweis.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';

const src = fs.readFileSync(path.resolve(import.meta.dirname, '../public/leitstand-charts.js'), 'utf8');

function loadHelpers() {
  const sandbox = {
    console, Date, Math, Number, JSON, Intl, Set, Map,
    document: { readyState: 'loading', addEventListener() {}, getElementById: () => null },
    window: {},
    setInterval() {},
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(src, sandbox, { filename: 'leitstand-charts.js' });
  return sandbox.window.DVhubLeitstand;
}

test('Hinweis kommt wörtlich vom Server', () => {
  const { nebelHint } = loadHelpers();
  const text = 'Nebel erwartet: PV-Prognose für morgen um 45 % gesenkt';
  assert.equal(nebelHint({ nebel: { tage: [], hinweis: text } }), text);
});

test('Kein Nebel, Nebelmodus aus oder ältere Version: kein Hinweis', () => {
  const { nebelHint } = loadHelpers();
  for (const meta of [undefined, null, {}, { nebel: null }, { nebel: { tage: [], hinweis: null } }, { nebel: { hinweis: '' } }, { nebel: { hinweis: 5 } }]) {
    assert.equal(nebelHint(meta), null);
  }
});

test('Tageskorrektur: Hinweis nur, wenn gerade gekürzt wird', () => {
  const { pvCorrectionHint } = loadHelpers();
  assert.equal(pvCorrectionHint({ pvCorrection: { stage: 'stage1', factor: 0.6 } }), 'Weniger PV als erwartet: Prognose auf 60 % gekürzt');
  assert.equal(pvCorrectionHint({ pvCorrection: { stage: 'carry', factor: 1, carryFactor: 0.3 } }), 'Schnee: PV-Prognose auf 30 % gekürzt');
  for (const meta of [null, {}, { pvCorrection: { stage: 'stage1', factor: 1 } }, { pvCorrection: { stage: 'none', factor: 0.5 } }]) {
    assert.equal(pvCorrectionHint(meta), null);
  }
});
