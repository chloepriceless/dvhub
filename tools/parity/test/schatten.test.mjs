// tools/parity/test/schatten.test.mjs — Schatten-Vergleich Rust-Absichten ↔ Node-control_events (vorbereitet).
import test from 'node:test';
import assert from 'node:assert/strict';
import { nodeAbsichten, rustAbsichten, vergleiche } from '../schatten/vergleich.mjs';

const T = Date.UTC(2026, 11, 8, 12, 0, 0);
const node = (dt, target, v, reason = 'rule:r1', type = 'control_write') => ({ event_type: type, target, value_num: v, reason, source: 'runtime', ts_utc: new Date(T + dt).toISOString() });
const rust = (dt, point, v, source = 'rule:r1', outcome = 'blocked_readonly') => ({ kind: 'write', layer: 'semantic', ts_ms: T + dt, point, value: { eng: v }, cause: { source, gates: [] }, outcome });
const run = (n, r, o) => vergleiche(nodeAbsichten(n), rustAbsichten(r), o).bericht;

test('gleiche Absichten im Zeitfenster sind gleich', () => {
  const b = run([node(0, 'gridSetpointW', -800), node(5000, 'gridSetpointW', -40)], [rust(300, 'gridSetpointW', -800), rust(5200, 'gridSetpointW', -40)]);
  assert.deepEqual([b.gleich, b.abweichend, b.nurNode, b.nurRust], [2, 0, 0, 0]);
});

test('anderer Wert, fehlende oder zusätzliche Absicht werden erkannt', () => {
  assert.equal(run([node(0, 'gridSetpointW', -800)], [rust(0, 'gridSetpointW', -700)]).abweichend, 1);
  assert.equal(run([node(0, 'gridSetpointW', -800)], []).nurNode, 1);
  assert.equal(run([], [rust(0, 'gridSetpointW', -800)]).nurRust, 1);
  assert.equal(run([node(0, 'gridSetpointW', -800)], [rust(60_000, 'gridSetpointW', -800)], { fensterMs: 15_000 }).nurNode, 1, 'außerhalb des Fensters');
  assert.equal(run([node(0, 'gridSetpointW', -800)], [rust(0, 'chargeCurrentA', -800)]).nurNode, 1, 'anderer Punkt');
});

test('Sicherheitsklasse: Negativpreis/Not-Halt/DV zählen gesondert', () => {
  const b = run([node(0, 'feedExcessDcPv', 0, 'negative_price_protection')], []);
  assert.equal(b.sicherheitAbweichend, 1);
  assert.equal(run([node(0, 'gridSetpointW', -40)], []).sicherheitAbweichend, 0);
});

test('nur Absichten zählen: Node-Fehlschreiben ja, Lese-Ereignisse und Draht-Ebene nein', () => {
  assert.equal(nodeAbsichten([node(0, 'x', 1, 'r', 'control_write_error'), node(0, 'x', 1, 'r', 'config_saved')]).length, 1);
  assert.equal(rustAbsichten([rust(0, 'x', 1), { ...rust(0, 'x', 1), layer: 'wire' }, rust(0, 'x', 1, 'r', 'skipped_unchanged')]).length, 1);
});
