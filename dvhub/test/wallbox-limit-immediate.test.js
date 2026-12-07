// test/wallbox-limit-immediate.test.js — Eine neue oder strengere Grenze der
// Wallbox wirkt sofort: ohne den 30-s-Takt und ohne auf EOS zu warten. Lockerer
// wird sie nur im Takt. Dazu: wie oft DVhub die Box beschreibt. Aufbau wie
// wallbox-limit-modes, hier mit dem echten §14a-Dienst.
import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import v8 from 'node:v8';
import vm from 'node:vm';
import { createRig, evccServer, stepsOver } from './helpers/wallbox-limit-rig.js';
import { EEBUS_SKI, LIMIT_DRIVERS, WALLBOX_DEVICES } from './helpers/wallbox-devices.js';
import { createParagraph14aService } from '../services/paragraph14a/index.js';

const NAMES = Object.keys(WALLBOX_DEVICES);
const STOP_OPEN = ['warp', 'salia']; // siehe wallbox-limit-modes
const CAP = 4200;

async function withRig(o, fn) {
  const r = await createRig(o);
  try { return await fn(r); } finally { await r.close(); }
}

// Echter §14a-Dienst; die Vorgabe kommt über EEBUS (state.ctrl) oder das Relais.
function withP14a(r, { relay = false } = {}) {
  let onRelay;
  const state = { ctrl: {}, meter: {}, energy: {}, victron: {} };
  const runs = [];
  const ctx = {
    state, pushLog() {},
    getCfg: () => ({
      ...r.cfg(), victron: { host: 'x' }, ocpp: { enabled: true },
      wallbox: { type: r.s.type, [r.s.type]: { url: 'http://x', host: 'x', ski: EEBUS_SKI } },
      ...(relay ? { paragraph14a: { relay: { enabled: true, topic: 'box/relay' } } } : {}),
    }),
    mqttHub: { subscribe: (_t, fn) => { onRelay = fn; } },
    eosEvccBridge: {
      limitsChanged: () => {
        r.s.cap = state.ctrl.p14aWallboxCapW ?? null;
        const p = r.bridge.limitsChanged();
        runs.push(p);
        return p;
      },
    },
  };
  const svc = createParagraph14aService(ctx, { now: () => r.now, setInterval: () => 0, clearInterval() {} });
  const sync = async () => { svc.update(); r.s.cap = state.ctrl.p14aWallboxCapW ?? null; await Promise.all(runs.splice(0)); };
  return {
    svc, sync,
    eebus: async (w) => { state.ctrl.eebusConsumptionLimitW = w; await sync(); },
    relay: async (v) => { onRelay('box/relay', Buffer.from(v)); await Promise.all(runs.splice(0)); },
  };
}

describe('sofort', () => {
  for (const name of NAMES) {
    test(`${name}: §14a kommt nach „Schnell“ und wird strenger → ohne Takt eingehalten`, async () => {
      for (const enabled of [false, true]) {
        await withRig({ device: name, enabled }, async (r) => {
          const p = withP14a(r);
          await p.sync();
          await r.tick(1);
          await r.family('now');
          assert.equal(r.dev.amps(), 16);
          await p.eebus(7500);
          assert.equal(r.dev.amps(), 10, 'ohne Takt begrenzt');
          await p.eebus(CAP);
          assert.equal(r.dev.amps(), 6, 'ohne Takt strenger');
          await p.eebus(3000);
          if (!STOP_OPEN.includes(name)) assert.equal(r.dev.amps(), 0, 'unter dem Mindeststrom aus');
          // Der nächste Takt überschreitet nichts.
          const k = r.dev.steps.length;
          await r.tick(1);
          if (!STOP_OPEN.includes(name)) assert.deepEqual(stepsOver(r.dev, k, 3000), []);
        });
      }
    });
  }

  test('Steuerbox-Relais: die Meldung selbst begrenzt', async () => {
    await withRig({ device: 'goe' }, async (r) => {
      const p = withP14a(r, { relay: true });
      await p.sync();
      await r.family('now');
      await p.relay('on');
      assert.equal(r.dev.amps(), 6);
    });
  });

  test('lockerer oder beendet: erst im Takt', async () => {
    for (const name of ['goe', 'peblar']) {
      for (const enabled of [false, true]) {
        await withRig({ device: name, enabled }, async (r) => {
          const p = withP14a(r);
          await p.eebus(CAP);
          await r.tick(1);
          assert.equal(r.dev.amps(), 6);
          const k = r.dev.steps.length;
          await p.eebus(8000);
          await p.eebus(null);
          assert.deepEqual(r.dev.cmds(k), []);
          await r.tick(1);
          assert.equal(r.dev.amps(), 16);
        });
      }
    }
  });

  test('schwankende Grenze: lockern höchstens einmal je Minute, strenger und das Ende sofort bzw. im Takt', async () => {
    await withRig({ device: 'peblar', cap: CAP }, async (r) => {
      await r.tick(1);
      r.s.cap = 5000;
      await r.tick(1);
      assert.equal(r.dev.amps(), 7);
      r.s.cap = 9000;
      await r.tick(1);
      assert.equal(r.dev.amps(), 7, 'noch keine Minute');
      r.s.cap = CAP;
      await r.bridge.limitsChanged();
      assert.equal(r.dev.amps(), 6);
      r.s.cap = 9000;
      await r.tick(1);
      assert.equal(r.dev.amps(), 13);
      r.s.cap = null;
      await r.tick(1);
      assert.equal(r.dev.amps(), 16);
    });
  });

  test('„Sofort laden“ und Plan: sofort begrenzt, der nächste Takt sendet nichts doppelt', async () => {
    for (const name of ['goe', 'peblar', 'keba']) {
      for (const start of [(r) => r.post('/api/ev/override', { powerW: 11000 }), (r) => { r.s.enabled = true; return r.tick(1); }]) {
        await withRig({ device: name }, async (r) => {
          const p = withP14a(r);
          await start(r);
          await p.eebus(CAP);
          assert.equal(r.dev.amps(), 6, name);
          const k = r.dev.steps.length;
          await r.tick(2);
          assert.deepEqual(r.dev.cmds(k), [], name);
        });
      }
    }
  });

  test('ein hängender EOS-Abruf hält die Grenze nicht auf und löst keinen Planstopp aus', async () => {
    for (const name of ['goe', 'peblar']) {
      await withRig({ device: name, enabled: true }, async (r) => {
        const p = withP14a(r);
        await p.sync();
        await r.family('now');
        const release = [];
        r.s.solution = () => new Promise((res) => release.push(res));
        const running = r.bridge.tick();
        await new Promise((res) => setImmediate(res));
        const done = await Promise.race([p.eebus(CAP).then(() => 'fertig'), new Promise((res) => setTimeout(() => res('wartet'), 1500))]);
        const amps = r.dev.amps();
        r.s.solution = null;
        for (const f of release) f(null);
        await running;
        assert.equal(done, 'fertig');
        assert.equal(amps, 6, 'begrenzt, nicht gestoppt');
      });
    }
  });

  test('gleichzeitig mit „Schnell“: kein Befehl über der Grenze nach ihrem Eintreffen', async () => {
    for (const name of ['goe', 'keba', 'peblar']) {
      await withRig({ device: name }, async (r) => {
        const p = withP14a(r);
        await p.sync();
        const fast = r.family('now');
        await p.eebus(CAP);
        const k = r.dev.steps.length;
        await fast;
        await p.sync();
        assert.equal(r.dev.amps(), 6, name);
        assert.deepEqual(stepsOver(r.dev, k, CAP), [], name);
      });
    }
  });

  test('Box nur über den Ladebefehl begrenzbar und lädt nicht: kein sofortiger Befehl, der sie starten könnte; ein Stopp geht sofort', async () => {
    for (const name of ['victron', 'keba', 'charx', 'nrgkick', 'smartwb', 'ocpp']) {
      assert.ok(!LIMIT_DRIVERS.includes(name));
      await withRig({ device: name }, async (r) => {
        const p = withP14a(r);
        r.dev.handStop();
        for (const w of [9000, 7500, 6000, CAP]) await p.eebus(w);
        assert.deepEqual(r.dev.cmds(), [], name);
        assert.equal(r.dev.amps(), 0);
        await p.eebus(3000);
        assert.ok(r.dev.steps.length > 0, `${name}: Stopp sofort`);
        assert.equal(r.dev.amps(), 0);
      });
    }
  });

  test('evcc: eingestellter und weiterer Ladepunkt sofort strenger, Rückkehr und Lockern erst im Takt', async () => {
    const e = await evccServer([{ mode: 'now' }, { mode: 'now' }]);
    await withRig({ evcc: e }, async (r) => {
      await r.tick(1);
      r.s.cap = CAP;
      r.s.deviceCaps['wallbox:evcc:2'] = 5000;
      await r.bridge.limitsChanged();
      assert.deepEqual([e.amps(1), e.amps(2)], [6, 7]);
      // Der eine wird strenger, der andere lockerer: sofort nur der strengere.
      r.s.cap = 3000;
      r.s.deviceCaps['wallbox:evcc:2'] = 9000;
      await r.bridge.limitsChanged();
      assert.deepEqual([e.amps(1), e.amps(2)], [0, 7]);
      const k = e.steps.length;
      r.s.cap = 9000;
      r.s.deviceCaps = {};
      await r.bridge.limitsChanged();
      assert.deepEqual(e.cmds(k), []);
      await r.tick(2);
      assert.deepEqual([e.lps[0].mode, e.amps(1), e.amps(2)], ['now', 13, 16]);
    });
    const plan = await evccServer([{ mode: 'off' }]);
    await withRig({ evcc: plan, enabled: true }, async (r) => {
      await r.tick(1);
      assert.equal(plan.amps(1), 16);
      r.s.cap = CAP;
      await r.bridge.limitsChanged();
      assert.equal(plan.amps(1), 6, 'Ladung nach Plan');
      r.s.cap = 3000;
      await r.bridge.limitsChanged();
      assert.equal(plan.amps(1), 0);
    });
  });

  test('Box nicht erreichbar: neuer Versuch nach 5, 10 und dann alle 30 s, eine strengere Grenze sofort; danach eingehalten', async () => {
    await withRig({ device: 'peblar' }, async (r) => {
      await r.family('now');
      r.dev.fault('reject');
      const k = r.dev.steps.length;
      r.s.cap = 7500;
      const at = [];
      for (let t = 0; t <= 110; t += 5) {
        const n = r.dev.steps.length;
        await r.bridge.limitsChanged();
        if (r.dev.steps.length > n) at.push(t);
        r.advance(5000);
      }
      assert.deepEqual(at, [0, 5, 15, 45, 75, 105]);
      const n = r.dev.steps.length;
      r.s.cap = CAP;
      await r.bridge.limitsChanged();
      assert.equal(r.dev.steps.length, n + 1, 'strenger: sofort');
      r.dev.fault(null);
      r.advance(30_000);
      await r.bridge.limitsChanged();
      assert.equal(r.dev.amps(), 6);
      assert.ok(r.dev.steps.length > k);
    });
  });

  test('Grenze kommt und geht zwischen zwei Takten: danach gilt wieder der Plan bzw. „Sofort laden“', async () => {
    for (const start of [(r) => r.post('/api/ev/override', { powerW: 11000 }), (r) => { r.s.enabled = true; return r.tick(1); }]) {
      for (const cap of [CAP, 3000]) {
        for (const name of ['goe', 'peblar', 'keba']) {
          await withRig({ device: name }, async (r) => {
            await start(r);
            r.s.cap = cap;
            await r.bridge.limitsChanged();
            assert.equal(r.dev.amps(), cap === CAP ? 6 : 0);
            r.s.cap = null;
            await r.tick(1);
            assert.equal(r.dev.amps(), 16, `${name} ${cap}`);
          });
        }
        const e = await evccServer([{ mode: 'off', chargerPhases1p3p: true }]);
        await withRig({ evcc: e, opt: { evPhaseSwitch: true } }, async (r) => {
          await start(r);
          r.s.cap = cap;
          await r.bridge.limitsChanged();
          assert.ok(e.watts(1) <= cap);
          r.s.cap = null;
          await r.tick(1);
          assert.equal(e.amps(1), 16, `evcc ${cap}`);
        });
      }
    }
  });

  test('ein Ladepunkt nimmt nichts an: der andere wird trotzdem sofort begrenzt', async () => {
    const e = await evccServer([{ mode: 'now' }, { mode: 'now' }]);
    await withRig({ evcc: e }, async (r) => {
      await r.tick(1);
      e.fail = (c) => (c.includes('/1/') ? 'reject' : null);
      r.s.cap = 3000;
      r.s.deviceCaps['wallbox:evcc:2'] = CAP;
      await r.bridge.limitsChanged();
      assert.equal(e.amps(2), 6);
    });
  });

  test('Not-Halt und unbekannte Grenze: kein Befehl', async () => {
    for (const x of [{ paused: true }, { known: false }]) {
      await withRig({ device: 'goe' }, async (r) => {
        await r.family('now');
        const k = r.dev.steps.length;
        Object.assign(r.s, x, { cap: CAP });
        await r.bridge.limitsChanged();
        r.s.cap = 3000;
        await r.bridge.limitsChanged();
        assert.deepEqual(r.dev.cmds(k), []);
      });
      await withRig({ evcc: await evccServer([{ mode: 'now' }]) }, async (r) => {
        await r.tick(1);
        Object.assign(r.s, x, { cap: 3000 });
        await r.bridge.limitsChanged();
        assert.deepEqual(r.evcc.cmds(), []);
      });
    }
  });
});

// 24 h, §14a-Dienst alle 5 s, Brücke alle 30 s. Je Treiberart ein Beispiel.
// Ohne Grenze: genau die Zahl vom Stand 6bdbc5c5.
describe('Schreibvorgänge in 24 h', () => {
  const DAY_S = 24 * 3600;
  async function day(device, { cap, plan }) {
    return withRig({ device, enabled: true, plan }, async (r) => {
      let last = null;
      for (let s = 0; s < DAY_S; s += 5) {
        r.advance(5000);
        r.s.cap = cap(s);
        if (r.s.cap !== last) { last = r.s.cap; await r.bridge.limitsChanged?.(); }
        if (s % 30 === 0) await r.bridge.tick();
      }
      return r.dev.steps.length;
    });
  }
  const plan = (i) => [0, 0.5, 1, 1, 0.7, 0][Math.floor(i / 8) % 6];
  // Schnell schwankend: alle 5 s ein anderer Wert zwischen 4,2 und 7 kW (6–10 A).
  const shaky = (s) => 4200 + ((s / 5) * 1733) % 2800;
  const KINDS = {
    goe: 'Obergrenze, HTTP', wattpilot: 'Obergrenze, WebSocket', keba: 'Modbus mit Schreib-Merker',
    peblar: 'Modbus, ein Wert', charx: 'Modbus, mehrere Werte', ocpp: 'OCPP', 'openwb-ladepunkt': 'MQTT', 'eebus-lpc': 'EEBUS',
  };
  const UNLIMITED_PER_DAY = { goe: 9, wattpilot: 15, keba: 27, peblar: 9, charx: 30, ocpp: 9, 'openwb-ladepunkt': 9, 'eebus-lpc': 9 };
  const SHAKY_PER_DAY = { goe: 2880, wattpilot: 5760, keba: 3744, peblar: 2880, charx: 11520, ocpp: 2880, 'openwb-ladepunkt': 2880, 'eebus-lpc': 2880 };
  for (const [name, kind] of Object.entries(KINDS)) {
    test(`${name} (${kind})`, async (t) => {
      const free = await day(name, { cap: () => null, plan });
      const fixed = await day(name, { cap: () => 6000, plan });
      const wild = await day(name, { cap: shaky, plan: 1 });
      t.diagnostic(`WRITES ${name} ohne=${free} dauerhaft=${fixed} schwankend=${wild}`);
      assert.equal(free, UNLIMITED_PER_DAY[name], 'ohne Grenze nicht mehr als bisher');
      assert.ok(fixed <= free, `dauerhaft: ${fixed}, ohne Grenze ${free}`);
      // Stand 6bdbc5c5; go-e setzt Strom und Freigabe jetzt einzeln (+7 %).
      assert.ok(wild <= SHAKY_PER_DAY[name] * 1.1, `schwankend: ${wild}`);
    });
  }
});

describe('sofort, Höchstleistung der Einstellung', () => {
  for (const name of NAMES) {
    test(`${name}: Die Sofort-Begrenzung erlaubt nie mehr als die eingestellte Höchstleistung`, async () => {
      await withRig({ device: name, enabled: true, opt: { evMaxChargeW: 5000 } }, async (r) => {
        if (!r.dev.handSet) return; // diese Attrappe kennt keinen Handstart
        r.dev.handSet(16);
        const from = r.dev.steps.length;
        r.s.cap = 9000; // erlaubt 13 A, eingestellt sind 5000 W (gut 7 A)
        await r.bridge.limitsChanged();
        assert.ok(r.dev.steps.length > from, 'die Grenze ging hinaus');
        assert.ok(r.dev.amps() > 0 && r.dev.amps() * 690 <= 5000, `erlaubt ${r.dev.amps()} A`);
      });
    });
  }

  test('evcc: Die Sofort-Begrenzung erlaubt nie mehr als die eingestellte Höchstleistung', async () => {
    const evcc = await evccServer([{ mode: 'now' }]);
    await withRig({ evcc, enabled: true, opt: { evMaxChargeW: 5000 } }, async (r) => {
      r.s.cap = 9000;
      await r.bridge.limitsChanged();
      assert.ok(evcc.steps.length > 0, 'die Grenze ging hinaus');
      assert.ok(evcc.amps() > 0 && evcc.amps() * 690 <= 5000, `erlaubt ${evcc.amps()} A`);
    });
  });

  test('evcc: Liegt die Höchstleistung unter dem Mindeststrom, gilt sofort die Grenze', async () => {
    const evcc = await evccServer([{ mode: 'now', minCurrent: 10, phasesConfigured: 1 }]);
    evcc.fail = (cmd) => (/^maxcurrent\/1\/[0-9](\.\d+)?$/.test(cmd) ? 'reject' : null); // unter 10 A lehnt evcc ab
    await withRig({ evcc, enabled: true, opt: { evPhases: 1, evMinCurrentA: 10, evOnePhaseMaxCurrentA: 8 } }, async (r) => {
      r.s.cap = 3000; // einphasig 13 A
      await r.bridge.limitsChanged();
      assert.equal(evcc.amps(), 13);
    });
  });

  test('goe: ohne eigene Höchstleistung gilt weiter nur die Grenze', async () => {
    await withRig({ device: 'goe', enabled: true }, async (r) => {
      r.dev.handSet(16);
      r.s.cap = 9000;
      await r.bridge.limitsChanged();
      assert.equal(r.dev.amps(), 13);
    });
  });
});

describe('sofort, Speicher', () => {
  test('Ergebnisse früherer Sofort-Aufträge werden wieder frei', async () => {
    v8.setFlagsFromString('--expose-gc');
    const gc = vm.runInNewContext('gc');
    await withRig({ device: NAMES[0], enabled: true }, async (r) => {
      const result = async () => new WeakRef(await r.bridge.manualMode({ mode: 'off', command: async () => ({ ok: true }) }));
      const first = await result();
      for (let i = 0; i < 5; i += 1) await result();
      for (let i = 0; i < 20 && first.deref(); i += 1) {
        await new Promise((resolve) => { setImmediate(resolve); });
        gc();
      }
      assert.equal(first.deref(), undefined, 'das erste Ergebnis wird noch festgehalten');
    });
  });
});
