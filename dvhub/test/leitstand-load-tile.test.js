// test/leitstand-load-tile.test.js — Kachel „Erwarteter Verbrauch“: die Tages-
// summen rechnet der Server (dailyTotals, eigene Prognose vor VRM; Tests in
// crates/dvhub-forecast/tests/dienst_routen.rs). Der Browser zeigt sie nur an.
import test from 'node:test';
import assert from 'node:assert/strict';
import { H, runLeitstand } from './helpers/leitstand-sandbox.js';

const NOW = Date.parse('2026-12-29T10:00:00Z');

test('heute und morgen kommen unverändert aus dailyTotals, ohne eigene Nachrechnung', async () => {
  const slots = Array.from({ length: 48 }, (_, i) => ({ start: new Date(NOW + i * H).toISOString(), powerW: i % 2 ? 2100 : 1900 }));
  const r = await runLeitstand({
    now: NOW,
    responses: {
      '/api/forecast': {
        ok: true, meta: { loadModel: 'sql_rollup', dailyLoadSource: { today: 'dvhub', tomorrow: 'dvhub' } },
        pv: { resolution: '15min', slots: [] }, load: { resolution: '1h', slots },
        dailyTotals: { today: { pvSlots: 0, pvKwh: 0, loadSlots: 24, loadKwh: 43 }, tomorrow: { pvSlots: 0, pvKwh: 0, loadSlots: 24, loadKwh: 36.5 } },
      },
    },
  });
  assert.equal(r.el('load-daily-kwh').textContent, '43.0 kWh');
  assert.match(r.el('load-daily-detail').innerHTML, /Morgen: 36\.5 kWh/);
  assert.deepEqual(r.requests.filter((u) => u.includes('inspector/load')), []);
});
