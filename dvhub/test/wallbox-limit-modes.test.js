// test/wallbox-limit-modes.test.js — Eine Leistungsgrenze (§14a, Netzanschluss)
// gilt für jeden Moduswechsel der Wallbox: Familienansicht und MQTT, jede
// Anbindung, mit und ohne EOS-Steuerung. Echt sind Brücke, Hauptwallbox,
// Routen, MQTT-Subscriber, Treiber und evcc-Anbindung; nur Geräte und
// evcc-Server sind nachgebaut. Geprüft wird jeder Befehl in der Reihenfolge.
import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import { createRig, evccServer, stepsOver } from './helpers/wallbox-limit-rig.js';
import { LIMIT_DRIVERS, WALLBOX_DEVICES } from './helpers/wallbox-devices.js';

const NAMES = Object.keys(WALLBOX_DEVICES);
// Bei diesen beiden wirkt der bloße Stopp als erster Befehl in der Attrappe
// nicht (eigenes Thema): dort darf ein Moduswechsel nur nichts verschlimmern.
const STOP_OPEN = ['warp', 'salia'];
const START = /external_current {"current":[1-9]|FC6 201=|FC6 202=1|external_enabled {"enabled":false}|FC6 106=/;

async function withRig(o, fn) {
  const r = await createRig(o);
  try { return await fn(r); } finally { await r.close(); }
}

describe('direkte Wallbox: Moduswechsel mit Grenze', () => {
  for (const name of NAMES) {
    for (const enabled of [false, true]) {
      test(`${name}, EOS ${enabled ? 'an' : 'aus'}: „Schnell“ und „Automatisch“ bleiben unter 4.200 W und 3.000 W`, async () => {
        for (const cap of [4200, 3000]) {
          for (const way of ['family', 'mqtt']) {
            for (const mode of ['now', 'pv']) {
              await withRig({ device: name, cap, enabled }, async (r) => {
                await r.tick(3);
                const k = r.dev.steps.length;
                const res = way === 'family' ? await r.family(mode) : await r.mqtt(mode);
                const direct = r.dev.steps.length;
                await r.tick(4);
                const what = `${way} ${mode} ${cap} W`;
                if (cap === 3000 && STOP_OPEN.includes(name)) {
                  assert.deepEqual(r.dev.cmds(k).filter((c) => START.test(c)), [], `${what}: kein Befehl zum Laden`);
                  return;
                }
                assert.deepEqual(stepsOver(r.dev, k, cap), [], `${what}: kein Befehl über der Grenze`);
                assert.ok(r.dev.amps() * 690 <= cap, `${what}: am Ende ${r.dev.amps()} A`);
                if (mode === 'now' && cap === 4200) assert.equal(r.dev.steps.slice(0, direct).at(-1).amps, 6, `${what}: lädt begrenzt, nicht gestoppt`);
                if (way !== 'family') return;
                if (mode === 'now' && cap === 4200) {
                  assert.equal(res.status, 200);
                  assert.equal(res.json.limited, true);
                  assert.equal(res.json.limitW, 4200);
                } else if (mode === 'now') {
                  assert.equal(res.status, 409);
                  assert.equal(res.json.error, 'power_limit_active');
                  assert.match(res.json.message, /Leistungsgrenze/);
                } else if (cap === 4200 && LIMIT_DRIVERS.includes(name)) {
                  assert.equal(res.status, 200);
                  assert.notEqual(res.json.deferred, true);
                } else {
                  assert.equal(res.status, 200);
                  assert.equal(res.json.deferred, true);
                  assert.match(res.json.message, /nach der Leistungsgrenze/);
                }
              });
            }
          }
        }
      });
    }
  }

  test('„Schnell“ ist auf den eingestellten Höchststrom begrenzt, wenn der kleiner ist', async () => {
    await withRig({ device: 'goe', cap: 9000, opt: { evMaxChargeW: 5000 } }, async (r) => {
      await r.tick(1);
      await r.family('now');
      assert.equal(r.dev.amps(), 7, '5 kW = 7 A, die Grenze ließe 13 A zu');
    });
  });

  test('„Schnell“ abgelehnt: nach dem Ende der Grenze startet nichts von selbst', async () => {
    await withRig({ device: 'goe', cap: 3000 }, async (r) => {
      r.dev.handStop();
      r.dev.box.amp = 16;
      await r.tick(1);
      assert.equal((await r.family('now')).status, 409);
      const k = r.dev.steps.length;
      assert.ok(!r.dev.cmds(k).some((c) => /frc=2/.test(c)));
      await r.tick(2);
      assert.ok(!r.dev.cmds().some((c) => /frc=2/.test(c)), 'kein Ladebefehl gemerkt');
    });
  });

  test('„Automatisch“ zurückgestellt: kein Befehl jetzt, nach der Grenze (auch nach einem Neustart) freigegeben', async () => {
    await withRig({ device: 'keba', cap: 4200 }, async (r) => {
      await r.tick(2);
      const k = r.dev.steps.length;
      const res = await r.family('pv');
      assert.equal(res.json.deferred, true);
      assert.deepEqual(r.dev.cmds(k), [], 'weder release() noch charge()');
      r.restart();
      await r.tick(1);
      r.s.cap = null;
      await r.tick(1);
      assert.equal(r.dev.amps(), 16);
      assert.equal(r.s.owned, null, 'nichts mehr gemerkt');
    });
  });

  test('zurückgestelltes „Automatisch“ endet mit „Schnell“, „Aus“ und „Laden stoppen“', async () => {
    for (const next of [(r) => r.family('now'), (r) => r.mqtt('off'), (r) => r.post('/api/ev/override', { kind: 'stop' }), (r) => r.post('/api/ev/override', { powerW: 5000 })]) {
      await withRig({ device: 'peblar', cap: 4200 }, async (r) => {
        await r.tick(2);
        await r.family('pv');
        assert.ok(r.s.owned.some((e) => e.deferred === true));
        await next(r);
        assert.ok(!(r.s.owned || []).some((e) => e.deferred === true));
      });
    }
  });

  test('OpenEVSE: „Schnell“ mit Grenze bleibt über wechselnde Grenzen aktiv und kommt danach auf 16 A zurück', async () => {
    await withRig({ device: 'openevse' }, async (r) => {
      r.dev.defaultState = 'disabled'; // ohne Auftrag lädt diese Box nicht
      await r.family('now');
      assert.equal(r.dev.amps(), 16);
      r.s.cap = 4200;
      await r.tick(1);
      assert.equal(r.dev.amps(), 6, 'begrenzt statt gestoppt');
      r.s.cap = 7000;
      await r.tick(1);
      assert.equal(r.dev.amps(), 10);
      r.s.cap = null;
      await r.tick(1);
      assert.equal(r.dev.amps(), 16);
      await r.family('now');
      r.s.cap = 4200;
      await r.family('now');
      assert.equal(r.dev.amps(), 6);
      // Handbedienung an der Box (höherer Vorrang): max_current begrenzt sie mit.
      r.dev.handSet(16);
      assert.equal(r.dev.amps(), 6);
    });
  });

  test('OpenEVSE: ein eigenes „Aus“ bleibt aus, wenn danach eine Grenze kommt und endet', async () => {
    await withRig({ device: 'openevse' }, async (r) => {
      await r.mqtt('off');
      r.s.cap = 4200;
      await r.tick(2);
      r.s.cap = null;
      await r.tick(2);
      assert.deepEqual([...new Set(r.dev.steps.map((x) => x.amps))], [0]);
    });
  });

  test('go-e und Wattpilot: nach „Schnell“ mit Grenze kommt der Höchststrom zurück, die Box lädt weiter', async () => {
    for (const name of ['goe', 'wattpilot']) {
      await withRig({ device: name, cap: 4200 }, async (r) => {
        await r.tick(1);
        await r.family('now');
        r.s.cap = null;
        await r.tick(1);
        assert.equal(r.dev.box.amp, 16, name);
        assert.equal(r.dev.box.frc, 2, name);
      });
    }
  });

  test('Plan unverändert, „Schnell“ begrenzt, dann Grenze unter dem Mindeststrom: Stopp trotz „unverändert“', async () => {
    for (const name of NAMES.filter((n) => !STOP_OPEN.includes(n))) {
      await withRig({ device: name, cap: 4200, enabled: true, plan: 0 }, async (r) => {
        await r.tick(2);
        await r.family('now');
        assert.equal(r.dev.amps(), 6, name);
        r.s.cap = 3000;
        await r.tick(1);
        assert.equal(r.dev.amps(), 0, name);
      });
    }
  });

  test('„Laden stoppen“ aktiv, MQTT „now“ ohne Grenze, dann Grenze: begrenzt', async () => {
    for (const name of NAMES.filter((n) => !STOP_OPEN.includes(n))) {
      await withRig({ device: name }, async (r) => {
        await r.post('/api/ev/override', { kind: 'stop' });
        await r.mqtt('now');
        assert.equal(r.dev.amps(), 16, name);
        r.s.cap = 4200;
        const k = r.dev.steps.length;
        await r.tick(1);
        assert.ok(r.dev.amps() <= 6, `${name}: ${r.dev.amps()} A`);
        assert.ok(r.dev.steps.length > k, name);
      });
    }
  });
});

// Befehle ohne Grenze, aufgenommen am Stand 6bdbc5c5 (vor dieser Änderung).
const UNLIMITED = {
  goe: [['/api/set?amp=16&frc=2'], ['/api/set?frc=0'], ['/api/set?frc=1']],
  openevse: [['POST /claims/4294839553 {"state":"active","charge_current":16,"auto_release":false}'], ['DELETE /claims/4294839553'], ['POST /claims/4294839553 {"state":"disabled","auto_release":false}']],
  wattpilot: [['amp=16', 'frc=2'], ['frc=0'], ['frc=1']],
  victron: [['FC6 3815=0', 'FC6 3825=16', 'FC6 3826=1'], ['FC6 3815=1'], ['FC6 3815=0', 'FC6 3826=0']],
  'openwb-pro': [['POST /connect.php ampere=16'], [], ['POST /connect.php ampere=0']],
  'openwb-ladepunkt': [['set_current=16'], [], ['set_current=0']],
  'eebus-lpc': [['LPC 11040'], ['LPC frei'], ['LPC 0']],
  'eebus-opev': [['OPEV 16'], ['OPEV frei'], ['OPEV 0']],
  charx: [['FC6 1306=6', 'FC6 1307=300', 'FC6 1301=16', 'FC6 1300=1'], ['FC6 1307=65535', 'FC6 1301=16', 'FC6 1300=1'], ['FC6 1307=300', 'FC6 1300=0']],
  warp: [['POST /evse/external_enabled {"enabled":true}', 'POST /evse/external_current {"current":16000}'], ['POST /evse/external_enabled {"enabled":false}'], ['POST /evse/external_current {"current":0}']],
  ocpp: [['SetChargingProfile 16'], ['ClearChargingProfile'], ['SetChargingProfile 0']],
  keba: [['FC6 5016=6000', 'FC6 5018=300', 'FC6 5004=16000', 'FC6 5014=1'], ['FC6 5018=0'], ['FC6 5014=0']],
  heidelberg: [['FC6 262=60', 'FC6 257=60000', 'FC6 261=160'], ['FC6 257=0'], ['FC6 261=0']],
  bender: [['FC6 131=6', 'FC6 132=300', 'FC6 1000=16'], ['FC6 131=32', 'FC6 1000=32'], ['FC6 1000=0']],
  salia: [['FC6 203=300', 'FC6 205=6', 'FC6 106=2', 'FC6 201=16', 'FC6 202=1'], ['FC6 203=0', 'FC6 106=1'], ['FC6 202=0']],
  peblar: [['FC16 40000=0,16000'], ['FC16 40000=0,32000'], ['FC16 40000=0,0']],
  nrgkick: [['/control?current_set=16&charge_pause=0'], ['/control?current_set=16&charge_pause=0'], ['/control?charge_pause=1']],
  abl: [['FC16 12338=160'], ['FC16 12338=160'], ['FC16 12338=0']],
  smartwb: [['/setCurrent?current=16', '/setStatus?active=true'], ['/setCurrent?current=16', '/setStatus?active=true'], ['/setStatus?active=false']],
  nexblue: [['FC16 1004=11265,0', 'FC16 1002=0,49216', 'FC16 1000=0,32833'], ['FC16 1002=0,32833', 'FC16 1000=0,66'], ['FC16 1000=0,0']],
  smartevse: [['POST /settings?override_current=160'], ['POST /settings?disable_override_current=1'], ['POST /settings?mode=0']],
  em2go: [['FC16 87=60', 'FC16 89=600', 'FC16 91=160'], ['FC16 87=160'], ['FC16 93=1', 'FC16 95=2']],
  daheimladen: [['FC16 87=60', 'FC16 89=600', 'FC16 91=160'], ['FC16 87=160'], ['FC16 93=1', 'FC16 95=2']],
  schneider: [['FC6 4000=1', 'FC6 4004=16'], ['FC6 4004=32', 'FC6 4000=2'], ['FC6 4000=1', 'FC6 4004=0']],
  phoenix: [['FC6 528=16', 'FC5 400=true'], ['FC6 528=32'], ['FC5 400=false']],
};

describe('ohne Grenze wie bisher', () => {
  test('die Tabelle deckt jede Anbindung ab', () => assert.deepEqual(Object.keys(UNLIMITED).sort(), [...NAMES].sort()));
  for (const name of NAMES) {
    test(`${name}: dieselben Befehle für Schnell, Automatisch, Aus; Plan-Merker und Datensätze unberührt`, async () => {
      for (const enabled of [false, true]) {
        await withRig({ device: name, enabled, plan: 0 }, async (r) => {
          if (enabled) { await r.tick(1); r.restart(); }
          const owned = structuredClone(r.s.owned);
          const sent = r.bridge.getStatus().lastSent;
          const got = [];
          for (const mode of ['now', 'pv', 'off']) {
            const k = r.dev.steps.length;
            if (mode === 'off') await r.mqtt(mode); else assert.equal((await r.family(mode)).status, 200);
            got.push(r.dev.cmds(k));
          }
          if (!enabled) assert.deepEqual(got, UNLIMITED[name]);
          assert.deepEqual(r.s.owned, owned, 'ev_owned.json unverändert');
          assert.deepEqual(r.bridge.getStatus().lastSent, sent, 'lastSent unverändert');
        });
      }
    });
  }

  test('evcc: nur der Modus, kein maxcurrent; Antwort wie bisher', async () => {
    for (const mode of ['now', 'pv', 'minpv']) {
      await withRig({ evcc: await evccServer([{ mode: 'off' }]) }, async (r) => {
        const res = await r.family(mode);
        assert.deepEqual(res.json, { ok: true, mode });
        assert.deepEqual(r.evcc.cmds(), [`mode/1/${mode}`]);
        assert.equal(r.s.owned, null);
      });
    }
  });

  test('ungültiger Modus: Fehler wie bisher, kein Befehl — mit und ohne Grenze', async () => {
    for (const cap of [null, 4200]) {
      await withRig({ device: 'goe', cap }, async (r) => {
        const k = r.dev.steps.length;
        assert.equal((await r.family('turbo')).status, 400);
        assert.equal(r.dev.steps.length, k);
      });
      await withRig({ evcc: await evccServer(), cap }, async (r) => {
        assert.deepEqual(await r.ctx.mainWallbox.setMode('turbo', 1), { ok: false, error: 'invalid mode' });
        assert.ok(!r.evcc.cmds().some((c) => c.startsWith('mode/')));
      });
    }
  });

  test('„Schnell“ wartet nicht auf einen hängenden EOS-Abruf', async () => {
    await withRig({ device: 'goe', enabled: true }, async (r) => {
      let release;
      r.s.solution = () => new Promise((res) => { release = res; });
      const tick = r.bridge.tick();
      await new Promise((res) => setImmediate(res));
      const answer = await Promise.race([r.family('now'), new Promise((res) => setTimeout(() => res('wartet'), 1500))]);
      r.s.solution = null;
      release(null);
      await tick;
      assert.notEqual(answer, 'wartet');
      assert.equal(answer.status, 200);
    });
  });
});

describe('evcc: Moduswechsel mit Grenze', () => {
  const over = (e, from, cap, id = 1) => e.steps.slice(from).filter((x) => x.watts[id - 1] > cap).map((x) => `${x.cmd} → ${x.watts[id - 1]} W`);

  test('Grenze ab Mindeststrom: erst maxcurrent, dann der Modus — auch vor dem ersten Takt', async () => {
    for (const enabled of [false, true]) {
      for (const way of ['family', 'mqtt']) {
        for (const mode of ['now', 'pv', 'minpv']) {
          await withRig({ evcc: await evccServer([{ mode: 'off' }]), cap: 4200, enabled }, async (r) => {
            if (way === 'family') assert.equal((await r.family(mode)).status, 200); else await r.mqtt(mode);
            assert.deepEqual(r.evcc.cmds(), ['maxcurrent/1/6', `mode/1/${mode}`]);
            assert.deepEqual(over(r.evcc, 0, 4200), []);
          });
        }
      }
    }
  });

  test('maxcurrent scheitert (abgelehnt oder unklar): kein Moduswechsel, kein Erfolg', async () => {
    for (const fault of ['reject', 'lost']) {
      await withRig({ evcc: await evccServer([{ mode: 'off' }]), cap: 4200 }, async (r) => {
        r.evcc.fail = (c) => (c.startsWith('maxcurrent') ? fault : null);
        const res = await r.family('now');
        assert.notEqual(res.status, 200);
        assert.equal(res.json.ok, false);
        assert.ok(!r.evcc.cmds().some((c) => c.startsWith('mode/')));
      });
    }
  });

  test('Grenze unter dem Mindeststrom: 409, evcc bleibt aus — mit und ohne EOS-Steuerung', async () => {
    for (const enabled of [false, true]) {
      for (const mode of ['now', 'pv', 'minpv']) {
        await withRig({ evcc: await evccServer(), cap: 3000, enabled }, async (r) => {
          await r.tick(2);
          assert.equal(r.evcc.lps[0].mode, 'off');
          const k = r.evcc.steps.length;
          const res = await r.family(mode);
          assert.equal(res.status, 409);
          assert.equal(res.json.error, 'power_limit_active');
          assert.match(res.json.message, /Leistungsgrenze/);
          await r.tick(3);
          assert.deepEqual(over(r.evcc, k, 3000), []);
          assert.equal(r.evcc.lps[0].mode, 'off');
        });
      }
    }
  });

  test('umschaltbarer Ladepunkt lädt einphasig mit PV: „Schnell“ rechnet dreiphasig, die laufende Ladung bleibt', async () => {
    const lp = { mode: 'pv', phasesConfigured: 0, pvPhases: 1, chargerPhases1p3p: true };
    await withRig({ evcc: await evccServer([lp]), cap: 4200 }, async (r) => {
      await r.tick(1);
      const k = r.evcc.steps.length;
      assert.equal((await r.family('now')).status, 200);
      await r.tick(3);
      assert.deepEqual(over(r.evcc, k, 4200), []);
      assert.equal(r.evcc.lps[0].mode, 'now');
      assert.equal(r.evcc.lps[0].maxCurrent, 6);
    });
    await withRig({ evcc: await evccServer([lp]), cap: 3000 }, async (r) => {
      await r.tick(1);
      const before = [r.evcc.lps[0].mode, r.evcc.watts(1)];
      assert.equal((await r.family('now')).status, 409);
      await r.tick(2);
      assert.deepEqual([r.evcc.lps[0].mode, r.evcc.watts(1)], before, 'einphasige PV-Ladung läuft weiter');
      assert.ok(before[1] > 0 && before[1] <= 3000);
    });
  });

  test('weiterer Ladepunkt: sein eigener Deckel zählt', async () => {
    await withRig({ evcc: await evccServer([{}, { mode: 'off' }]) }, async (r) => {
      r.s.deviceCaps['wallbox:evcc:2'] = 5000;
      assert.equal((await r.family('now', 2)).status, 200);
      assert.deepEqual(r.evcc.cmds(), ['maxcurrent/2/7', 'mode/2/now']);
      r.s.deviceCaps['wallbox:evcc:2'] = 2000;
      assert.equal((await r.family('now', 2)).status, 409);
      await r.tick(1);
      assert.equal(r.evcc.lps[1].mode, 'off');
    });
  });

  test('„Aus“ in der Pause: nach der Grenze bleibt evcc aus', async () => {
    await withRig({ evcc: await evccServer(), cap: 3000 }, async (r) => {
      await r.tick(1);
      await r.mqtt('off');
      r.s.cap = null;
      await r.tick(3);
      assert.equal(r.evcc.lps[0].mode, 'off');
    });
  });

  test('nach der Grenze kommt der Strom von vorher zurück, „Schnell“ bleibt', async () => {
    await withRig({ evcc: await evccServer([{ mode: 'off' }]), cap: 4200 }, async (r) => {
      await r.family('now');
      r.s.cap = null;
      await r.tick(2);
      assert.equal(r.evcc.lps[0].mode, 'now');
      assert.equal(r.evcc.lps[0].maxCurrent, 16);
    });
  });
});
