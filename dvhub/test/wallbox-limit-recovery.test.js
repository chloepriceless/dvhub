// test/wallbox-limit-recovery.test.js — Eine Leistungsgrenze der Wallbox gilt
// auch nach Schreibfehlern, Neustart, Wechseln, beim Ende von „Sofort laden“
// und „Laden stoppen“ und nach dem Not-Halt. Aufbau wie wallbox-limit-modes.
import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { PassThrough } from 'node:stream';
import { createRig, evccServer, stepsOver } from './helpers/wallbox-limit-rig.js';
import { EEBUS_SKI, MEMO_DRIVERS, WALLBOX_DEVICES } from './helpers/wallbox-devices.js';
import { createEebusService } from '../services/eebus/index.js';
import { createParagraph14aService } from '../services/paragraph14a/index.js';

const NAMES = Object.keys(WALLBOX_DEVICES);
const CAP = 4200;

async function withRig(o, fn) {
  const r = await createRig(o);
  try { return await fn(r); } finally { await r.close(); }
}

describe('Treiber: ein gemerkter Wert ersetzt keinen Befehl', () => {
  for (const name of MEMO_DRIVERS) {
    test(`${name}: verlorene Antwort beim Lockern, dann wieder enger → wird gesendet`, async () => {
      await withRig({ device: name, cap: CAP }, async (r) => {
        await r.tick(1);
        r.s.cap = 7000;
        r.dev.fault('lost', /(5004|261|1000|201|91|528)=/);
        await r.tick(1);
        assert.equal(r.dev.amps(), 10, 'Befehl kam an, Antwort fehlt');
        r.dev.fault(null);
        r.s.cap = CAP;
        await r.tick(1);
        assert.equal(r.dev.amps(), 6);
      });
    });

    test(`${name}: 16 A an der Box eingestellt → schon das erste erzwungene Senden wirkt; ohne Ladung kein Befehl`, async () => {
      await withRig({ device: name, cap: CAP }, async (r) => {
        await r.tick(1);
        r.dev.handSet(16);
        r.advance(60_000);
        const k = r.dev.steps.length;
        assert.equal((await r.bridge.apply()).ok, true);
        assert.equal(r.dev.amps(), 6);
        assert.ok(r.dev.steps.length > k);
        // Von Hand gestoppt: gleiche Befehle wie bisher — in den 5 min keiner.
        r.dev.handStop();
        const n = r.dev.steps.length;
        r.advance(60_000);
        await r.bridge.apply();
        // (207: Lebenszeichen der Salia bei jeder Abfrage)
        assert.deepEqual(r.dev.cmds(n).filter((c) => c !== 'FC6 207=1'), []);
        assert.equal(r.dev.amps(), 0, 'bleibt aus');
      });
    });
  }

  test('Treiber für sich: nach einer verlorenen Antwort wird derselbe Wert wie davor wieder gesendet', async () => {
    for (const name of MEMO_DRIVERS) {
      await withRig({ device: name }, async (r) => {
        const a = r.dev.adapter;
        assert.equal((await a.charge(6)).ok, true);
        r.dev.fault('lost', /(5004|261|1000|201|91|528)=/);
        assert.equal((await a.charge(16)).ok, false);
        assert.equal(r.dev.amps(), 16);
        r.dev.fault(null);
        assert.equal((await a.charge(6)).ok, true);
        assert.equal(r.dev.amps(), 6, name);
      });
    }
  });

  test('WARP: externe Steuerung an der Box ausgeschaltet → das nächste Senden schaltet sie wieder ein', async () => {
    await withRig({ device: 'warp', cap: CAP }, async (r) => {
      await r.tick(1);
      assert.equal(r.dev.amps(), 6);
      r.dev.box.en = false;
      r.advance(60_000);
      await r.bridge.apply();
      assert.equal(r.dev.amps(), 6);
    });
  });

  test('„Aus“ mit unklarer Antwort: kein Ladebefehl danach, der Stopp wird wiederholt', async () => {
    for (const name of NAMES) {
      for (const arrives of ['lost', 'reject']) {
        await withRig({ device: name, cap: CAP }, async (r) => {
          await r.tick(1);
          const k = r.dev.steps.length;
          r.dev.fault(arrives);
          await r.mqtt('off');
          r.dev.fault(null);
          const after = r.dev.amps();
          await r.tick(3);
          assert.deepEqual(stepsOver(r.dev, k, CAP), [], name);
          if (arrives === 'lost') assert.ok(r.dev.amps() <= after, `${name}: ${r.dev.cmds(k).join(', ')}`);
          else if (!['goe', 'openevse', 'wattpilot'].includes(name)) assert.equal(r.dev.amps(), 0, `${name}: Stopp wiederholt`);
        });
      }
    }
  });

  test('Nexblue: das Lebenszeichen schreibt nach einem abgelehnten Befehl nie den alten, höheren Strom', async () => {
    await withRig({ device: 'nexblue' }, async (r) => {
      await r.family('now');
      r.s.cap = CAP;
      r.dev.fault('reject');
      await r.tick(1);
      r.dev.fault(null);
      await r.dev.adapter.status();
      assert.ok(r.dev.amps() <= 6, `${r.dev.amps()} A`);
      // Lebenszeichen, während der neue Befehl läuft.
      r.s.cap = null;
      await r.family('now');
      r.s.cap = CAP;
      const k = r.dev.steps.length;
      await Promise.all([r.bridge.apply(), r.dev.adapter.status(), new Promise((q) => setImmediate(q)).then(() => r.dev.adapter.status())]);
      const last = r.dev.steps.slice(k).map((x) => x.amps);
      assert.equal(r.dev.amps(), 6);
      assert.ok(last.lastIndexOf(16) < last.indexOf(6) || !last.includes(16), `nach 6 A nie wieder 16 A: ${last}`);
    });
  });

  test('SmartEVSE: Mindeststrom der Box über der Grenze → Stopp statt Anheben; ohne Grenze wie bisher', async () => {
    await withRig({ device: 'smartevse', cap: CAP }, async (r) => {
      r.dev.box.min = 10;
      await r.tick(1);
      const k = r.dev.steps.length;
      assert.equal((await r.family('now')).status, 409);
      await r.tick(2);
      assert.deepEqual(stepsOver(r.dev, k, CAP), []);
      assert.equal(r.dev.amps(), 0);
    });
    await withRig({ device: 'smartevse', opt: { evMaxChargeW: 5000 } }, async (r) => {
      r.dev.box.min = 10;
      await r.family('now');
      assert.equal(r.dev.amps(), 10);
    });
  });

  test('Mindeststrom unter 6 A eingestellt: unter der Grenze zählen trotzdem 6 A', async () => {
    await withRig({ device: 'goe', cap: 2000, opt: { evMinCurrentA: 2 } }, async (r) => {
      await r.tick(1);
      assert.equal((await r.family('now')).status, 409);
      await r.tick(1);
      assert.deepEqual(stepsOver(r.dev, 0, 2000), []);
      assert.equal(r.dev.amps(), 0);
    });
  });

  test('EEBUS: erst der Ladestrom (OPEV), dann die eigene LPC-Grenze aufheben; unter dem Mindeststrom des Autos Stopp', async () => {
    await withRig({ device: 'eebus-lpc', cap: CAP }, async (r) => {
      await r.tick(1);
      r.dev.opevOn = true;
      const k = r.dev.steps.length;
      await r.family('now');
      assert.deepEqual(r.dev.cmds(k), ['OPEV 6', 'LPC frei']);
      assert.deepEqual(stepsOver(r.dev, k, CAP), []);
    });
    await withRig({ device: 'eebus-opev', cap: CAP }, async (r) => {
      r.dev.minA = 8;
      await r.tick(1);
      assert.equal((await r.family('now')).status, 409);
      assert.deepEqual(r.dev.cmds().filter((c) => /OPEV [1-9]/.test(c)), []);
      assert.equal(r.dev.amps(), 0);
    });
  });
});

describe('Reihenfolge: erst der Strom, dann die Freigabe', () => {
  // Box steht mit 16 A bereit und ist gestoppt; jeder Schritt scheitert einmal.
  for (const name of NAMES.filter((n) => !['ocpp', 'warp', 'eebus-lpc', 'eebus-opev'].includes(n))) {
    test(`${name}: „Schnell“ mit Grenze, jeder Schritt abgelehnt oder unklar → nie über der Grenze, kein falscher Erfolg`, async () => {
      for (const fault of ['reject', 'lost']) {
        for (let step = 0; step < 5; step += 1) {
          await withRig({ device: name, cap: CAP }, async (r) => {
            await r.tick(1);
            r.dev.handSet(16);
            r.dev.handStop();
            r.advance(10_000);
            const k = r.dev.steps.length;
            let n = 0;
            let hit = null;
            r.dev.modeFor = (cmd) => { if (n++ === step) { hit = cmd; return fault; } return null; };
            const res = await r.family('now');
            if (hit) assert.equal(res.json.ok, false, `${fault} bei ${hit}`);
            r.dev.modeFor = () => null;
            await r.tick(2);
            assert.deepEqual(stepsOver(r.dev, k, CAP), [], `${fault} bei Schritt ${step} (${hit})`);
            assert.ok(r.dev.amps() <= 6);
          });
        }
      }
    });
  }

  test('go-e und NRGkick: lehnt die Box nur den Strom ab, kommt keine Freigabe', async () => {
    await withRig({ device: 'goe', cap: CAP }, async (r) => {
      await r.tick(1);
      Object.assign(r.dev.box, { amp: 16, frc: 1 });
      r.dev.partial.add('amp');
      const k = r.dev.steps.length;
      assert.equal((await r.family('now')).json.ok, false);
      assert.deepEqual(stepsOver(r.dev, k, CAP), []);
      assert.ok(!r.dev.cmds(k).some((c) => c.includes('frc=2')));
    });
    await withRig({ device: 'nrgkick', cap: CAP }, async (r) => {
      await r.tick(1);
      r.dev.handSet(16);
      r.dev.handStop();
      const k = r.dev.steps.length;
      await r.family('now');
      assert.deepEqual(r.dev.cmds(k), ['/control?current_set=6', '/control?charge_pause=0']);
    });
  });

  // Mehrere Schritte je Befehl: dazwischen kann sich die Lage ändern.
  for (const name of ['goe', 'wattpilot', 'keba', 'charx', 'victron', 'smartwb', 'phoenix', 'nrgkick']) {
    test(`${name}: Not-Halt oder strengere Grenze zwischen Strom und Freigabe → keine Freigabe`, async () => {
      for (const change of [(s) => { s.paused = true; }, (s) => { s.cap = 3000; }]) {
        await withRig({ device: name, cap: CAP }, async (r) => {
          await r.tick(1);
          if (name === 'victron') r.dev.regs.set(3815, 0);
          r.dev.handSet(16);
          r.dev.handStop();
          r.advance(10_000); // denselben Wert schreiben die Treiber frühestens nach 5 s neu
          const k = r.dev.steps.length;
          let done = false;
          r.dev.onStep = () => { if (!done) { done = true; change(r.s); } };
          const res = await r.family('now');
          assert.equal(res.json.ok, false);
          assert.equal(r.dev.amps(), 0, r.dev.cmds(k).join(' | '));
          if (r.s.paused) assert.equal(r.dev.steps.length, k + 1, 'nach dem Not-Halt kein Schritt mehr');
        });
      }
    });
  }

  test('evcc: Not-Halt oder strengere Grenze nach maxcurrent → kein Moduswechsel', async () => {
    for (const change of [(s) => { s.paused = true; }, (s) => { s.cap = 3000; }]) {
      const e = await evccServer([{ mode: 'off' }]);
      await withRig({ evcc: e, cap: CAP }, async (r) => {
        e.fail = (c) => { if (c.startsWith('maxcurrent')) change(r.s); return null; };
        assert.equal((await r.family('now')).json.ok, false);
        assert.ok(!e.cmds().includes('mode/1/now'));
      });
    }
  });
});

describe('Übergaben mit Grenze', () => {
  const ENDS = {
    '„Sofort laden“ beendet': [(r) => r.post('/api/ev/override', { powerW: 11000 }), (r) => r.post('/api/ev/override', undefined, 'DELETE')],
    '„Sofort laden“ abgelaufen': [(r) => r.bridge.setOverride({ powerW: 11000, untilMs: r.now + 45_000 }), (r) => r.tick(2)],
    '„Laden stoppen“ beendet': [(r) => r.post('/api/ev/override', { kind: 'stop' }), (r) => r.post('/api/ev/override', undefined, 'DELETE')],
    '„Laden stoppen“, dann „Schnell“': [(r) => r.post('/api/ev/override', { kind: 'stop' }), (r) => r.family('now')],
  };
  for (const [title, [start, end]] of Object.entries(ENDS)) {
    test(`${title}: keine Anbindung wird kurz frei, die Box lädt begrenzt weiter`, async () => {
      for (const name of NAMES) {
        await withRig({ device: name, cap: CAP }, async (r) => {
          await r.tick(2);
          await start(r);
          const k = r.dev.steps.length;
          await end(r);
          await r.tick(1);
          assert.deepEqual(stepsOver(r.dev, k, CAP), [], name);
          assert.equal(r.dev.amps(), 6, name);
          r.s.cap = null;
          await r.tick(2);
          assert.equal(r.dev.amps() >= 6, true, `${name}: nach der Grenze frei`);
        });
      }
    });
  }

  test('andere Box eingestellt: die alte bleibt begrenzt, bis die Grenze endet', async () => {
    for (const enabled of [false, true]) {
      for (const name of NAMES) {
        await withRig({ device: name, cap: CAP, enabled }, async (r) => {
          await r.tick(2);
          const other = r.dev.type === 'peblar' ? 'abl' : 'peblar';
          const box2 = await r.addDevice(other);
          r.s.type = other;
          const k = r.dev.steps.length;
          await r.tick(3);
          assert.deepEqual(stepsOver(r.dev, k, CAP), [], name);
          assert.equal(box2.amps(), 6, 'die neue Box ist begrenzt');
          r.s.cap = null;
          await r.tick(2);
          if (!name.startsWith('openwb')) assert.ok(r.dev.steps.length > k, `${name}: danach freigegeben`);
        });
      }
    }
  });

  test('evcc: anderer Ladepunkt oder direkte Box — der alte Ladepunkt bleibt begrenzt, auch wenn die Grenze enger wird', async () => {
    const goes = [(r) => { r.s.opt = { evEvccLoadpoint: 2 }; }, async (r) => { await r.addDevice('peblar'); r.s.type = 'peblar'; }];
    for (const go of goes) {
      const e = await evccServer([{ mode: 'now' }, { mode: 'off' }]);
      await withRig({ evcc: e, cap: 5000 }, async (r) => {
        await r.tick(1);
        assert.equal(e.amps(1), 7);
        await go(r);
        r.s.deviceCaps['wallbox:evcc:1'] = 9000;
        await r.tick(2);
        assert.equal(e.amps(1), 7, 'der weitere Deckel des Wächters lockert nicht');
        r.s.cap = CAP;
        await r.tick(1);
        assert.equal(e.amps(1), 6);
        r.s.cap = null;
        delete r.s.deviceCaps['wallbox:evcc:1'];
        await r.tick(2);
        assert.equal(e.amps(1), 16);
      });
    }
  });
});

describe('Neustart und Start', () => {
  for (const name of ['goe', 'openevse', 'wattpilot', 'keba', 'charx', 'salia', 'nrgkick', 'peblar']) {
    test(`${name}: DVhub fällt nach jedem einzelnen Schritt aus → nach dem Neustart gilt die Grenze`, async () => {
      for (let crash = 0; crash <= 5; crash += 1) {
        await withRig({ device: name }, async (r) => {
          await r.family('now');
          r.s.cap = CAP;
          const k = r.dev.steps.length;
          let n = 0;
          r.dev.modeFor = () => (n++ >= crash ? 'reject' : null);
          await r.family('now');
          r.dev.modeFor = () => null;
          r.restart();
          await r.tick(2);
          assert.ok(r.dev.amps() <= 6, `Ausfall nach Schritt ${crash}: ${r.dev.amps()} A (${r.dev.cmds(k).join(', ')})`);
        });
      }
    });
  }

  test('Grenze nach dem Start noch unbekannt: nichts wird freigegeben, nichts gestartet; danach normal', async () => {
    for (const name of ['goe', 'openevse', 'keba', 'peblar', 'victron']) {
      for (const enabled of [false, true]) {
        await withRig({ device: name, cap: CAP, enabled }, async (r) => {
          await r.tick(1);
          r.restart();
          Object.assign(r.s, { known: false, cap: null });
          const k = r.dev.steps.length;
          await r.tick(2);
          for (const mode of ['now', 'pv']) {
            const res = await r.family(mode);
            assert.equal(res.status, 409, `${name} ${mode}`);
            assert.equal(res.json.error, 'limits_unknown');
            assert.ok(res.json.message);
          }
          assert.deepEqual(r.dev.cmds(k), [], `${name}: kein Befehl`);
          // „Sofort laden“ wartet, „Laden stoppen“ geht.
          await r.post('/api/ev/override', { powerW: 11000 });
          assert.deepEqual(r.dev.cmds(k), [], `${name}: „Sofort laden“ wartet`);
          await r.post('/api/ev/override', { kind: 'stop' });
          assert.equal(r.dev.amps(), 0, `${name}: Stopp geht`);
          await r.post('/api/ev/override', undefined, 'DELETE');
          assert.equal(r.dev.amps(), 0, `${name}: das Ende startet nicht`);
          Object.assign(r.s, { known: true, cap: null });
          await r.tick(2);
          assert.equal(r.dev.amps(), 16, `${name}: danach frei`);
        });
      }
    }
  });

  test('Grenze unbekannt: gestoppte Box bleibt aus, ein Deckel des Wächters lockert nichts', async () => {
    await withRig({ device: 'goe', cap: CAP }, async (r) => {
      r.dev.handStop();
      await r.tick(1);
      r.restart();
      Object.assign(r.s, { known: false, cap: 9000 });
      await r.tick(2);
      assert.equal(r.dev.box.amp, 6);
      assert.equal(r.dev.amps(), 0);
      Object.assign(r.s, { known: true, cap: null });
      await r.tick(1);
      assert.equal(r.dev.amps(), 0, 'kein Start');
    });
    const e = await evccServer([{ mode: 'now' }]);
    await withRig({ evcc: e, cap: CAP }, async (r) => {
      await r.tick(1);
      r.restart();
      Object.assign(r.s, { known: false, cap: null });
      await r.tick(2);
      assert.equal(e.amps(1), 6, 'evcc bleibt begrenzt');
      assert.equal((await r.family('pv')).status, 409);
      r.s.known = true;
      await r.tick(1);
      assert.equal(e.amps(1), 16);
    });
  });

  // Echter EEBUS- und §14a-Dienst, nur der Hilfsprozess ist nachgebaut.
  function services({ binary = true, saved = null, grid = true, relay = null } = {}) {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'wb-limit-'));
    fs.mkdirSync(path.join(dir, 'eebus'));
    for (const f of ['cert.pem', 'key.pem']) fs.writeFileSync(path.join(dir, 'eebus', f), 'x');
    const bin = path.join(dir, 'dvhub-eebus');
    if (binary) { fs.writeFileSync(bin, '#!/bin/sh\n'); fs.chmodSync(bin, 0o755); }
    if (saved) fs.writeFileSync(path.join(dir, 'eebus', 'grid-state.json'), JSON.stringify({ lpc: { limit: saved } }));
    const child = Object.assign(new EventEmitter(), { stdin: new PassThrough(), stdout: new PassThrough(), stderr: new PassThrough(), kill() {} });
    const cmds = [];
    let buf = '';
    child.stdin.on('data', (q) => {
      buf += q;
      for (let i = buf.indexOf('\n'); i >= 0; i = buf.indexOf('\n')) {
        const m = JSON.parse(buf.slice(0, i));
        buf = buf.slice(i + 1);
        cmds.push(m);
        if (m.id != null) child.stdout.write(`${JSON.stringify({ ev: 'reply', id: m.id, cmd: m.cmd, ok: true })}\n`);
      }
    });
    const trusted = [{ ski: EEBUS_SKI, name: 'Box', role: 'device', kind: 'wallbox' }, ...(grid ? [{ ski: 'a'.repeat(40), name: 'Steuerbox', role: 'grid' }] : [])];
    const cfg = {
      gridPositiveMeans: 'grid_import', wallbox: { type: 'goe', goe: { url: 'http://192.0.2.1' } }, optimizer: { evMaxChargeW: 11000, evPhases: 3 },
      eebus: { enabled: true, port: 4799, binaryPath: bin, trusted }, ...(relay ? { paragraph14a: { relay } } : {}),
    };
    let t = 1_000_000;
    const ticks = [];
    const state = { ctrl: {}, meter: {}, energy: {}, epex: { data: [] }, victron: {} };
    const ctx = { state, getCfg: () => cfg, pushLog() {}, feedInLimit: { set: async () => {} } };
    const timers = { setInterval: (fn, ms) => { ticks.push({ fn, ms }); return ticks.length; }, clearInterval() {}, setTimeout: () => 0, clearTimeout() {} };
    const eebus = createEebusService(ctx, { dataDir: dir, now: () => t, spawn: () => child, ...timers });
    ctx.eebus = eebus;
    const p14a = createParagraph14aService(ctx, { now: () => t, ...timers });
    ctx.p14a = p14a;
    return {
      eebus, p14a, state, ctx, cmds, child,
      send: (e) => child.stdout.write(`${JSON.stringify(e)}\n`),
      wait: (ms) => { t += ms; for (const x of ticks) x.fn(); },
      settle: async () => { for (let i = 0; i < 8; i += 1) await new Promise((q) => setImmediate(q)); },
      close: () => fs.rmSync(dir, { recursive: true, force: true }),
    };
  }

  test('EEBUS-Programm fehlt nach einem Update: die gespeicherte Grenze gilt sofort und läuft wie ohne Steuerbox aus', async () => {
    const s = services({ binary: false, saved: { w: 4200, active: true, until: null } });
    try {
      s.eebus.start();
      s.p14a.start();
      await s.settle();
      assert.equal(s.eebus.status().status, 'not_installed');
      assert.equal(s.state.ctrl.p14aWallboxCapW, 4200);
      assert.equal(s.p14a.limitsKnown(), true);
      s.wait(121_000); // Failsafe
      assert.ok(s.state.ctrl.p14aWallboxCapW != null && s.state.ctrl.p14aWallboxCapW <= 4200);
      s.wait(2 * 3600_000 + 1000);
      s.wait(1000);
      assert.equal(s.state.ctrl.p14aWallboxCapW, null, 'nicht dauerhaft begrenzt');
    } finally { s.close(); }
    const none = services({ binary: false });
    try {
      none.eebus.start();
      none.p14a.start();
      await none.settle();
      none.wait(200_000);
      assert.equal(none.state.ctrl.p14aWallboxCapW, null, 'ohne gespeicherte Grenze wie bisher');
      assert.equal(none.p14a.limitsKnown(), true);
    } finally { none.close(); }
  });

  test('Steuerbox noch nicht verbunden und nichts gespeichert: unbekannt, höchstens 2 min; ohne Steuerbox sofort bekannt', async () => {
    const s = services();
    try {
      assert.equal(s.p14a.limitsKnown(), false, 'vor dem Start');
      s.eebus.start();
      s.p14a.start();
      await s.settle();
      assert.equal(s.p14a.limitsKnown(), false);
      s.wait(60_000);
      assert.equal(s.p14a.limitsKnown(), false);
      s.wait(61_000);
      assert.equal(s.p14a.limitsKnown(), true);
    } finally { s.close(); }
    const free = services({ grid: false });
    try {
      free.eebus.start();
      free.p14a.start();
      await free.settle();
      assert.equal(free.p14a.limitsKnown(), true);
    } finally { free.close(); }
  });

  test('Steuerbox-Relais ohne gespeicherten Zustand: höchstens 60 s unbekannt, eine Meldung beendet es sofort', async () => {
    for (const msg of [false, true]) {
      const s = services({ grid: false, relay: { enabled: true, topic: 'box/relay' } });
      try {
        let handler;
        s.ctx.mqttHub = { subscribe: (_t, fn) => { handler = fn; } };
        s.eebus.start();
        s.p14a.start();
        await s.settle();
        assert.equal(s.p14a.limitsKnown(), false);
        if (msg) handler('box/relay', Buffer.from('off')); else s.wait(60_000);
        assert.equal(s.p14a.limitsKnown(), true);
      } finally { s.close(); }
    }
  });

  test('EEBUS-Grenze von Hand: nie über dem laufenden Anteil, alle Geräte; darunter gilt der kleinere Wert', async () => {
    const s = services({ grid: false });
    try {
      await s.eebus.start();
      s.send({ ev: 'ready', ski: 'd'.repeat(40) });
      s.send({ ev: 'connected', ski: EEBUS_SKI });
      s.send({ ev: 'device_added', uc: 'lpc', entity: 'd:_n:X/1', ski: EEBUS_SKI });
      await s.settle();
      const last = () => s.cmds.filter((c) => c.cmd === 'device_limit').at(-1);
      const r = await createRig();
      r.ctx.eebus = s.eebus;
      const post = (w) => r.post('/api/eebus/device-limit', { ski: EEBUS_SKI, w });
      assert.equal((await post(11000)).status, 200);
      assert.equal(last().w, 11000, 'ohne Grenze wie bisher');
      s.eebus.applyConsumptionShares({ [`eebus:${EEBUS_SKI}`]: 4200 }, null);
      await s.settle();
      const n = s.cmds.length;
      await post(11000);
      assert.equal(last().w, 4200);
      await post(2000);
      assert.equal(last().w, 2000);
      s.eebus.applyConsumptionShares({ [`eebus:${EEBUS_SKI}`]: 4200 }, null);
      await s.settle();
      assert.ok(s.cmds.slice(n).filter((c) => c.cmd === 'device_limit').every((c) => c.active && c.w <= 4200));
      await r.close();
    } finally { s.close(); }
  });
});

describe('Not-Halt während einer Grenze', () => {
  // Nach der einen Rücknahme schreibt DVhub nichts mehr, egal was passiert.
  async function quietAfter(r, dev) {
    const k = dev.steps.length;
    const before = dev.amps();
    await r.tick(3);
    r.s.cap = 3000;
    await r.bridge.limitsChanged?.();
    await r.bridge.apply();
    for (const mode of ['now', 'pv']) assert.equal((await r.family(mode)).json.error, 'emergency_stop_active');
    await r.tick(2);
    assert.deepEqual(dev.cmds(k), [], 'nach der Rücknahme kein Befehl');
    assert.equal(dev.amps(), before);
  }
  const halt = async (r) => { r.s.paused = true; return r.bridge.emergencyStop(); };

  for (const name of NAMES) {
    test(`${name}: „Schnell“ läuft begrenzt weiter (auch nach einem alten Planbefehl), gestoppt bleibt gestoppt, Handstart bleibt unberührt`, async () => {
      for (const enabled of [false, true]) {
        // läuft: von Hand gestartet über „Schnell“
        await withRig({ device: name, cap: CAP, enabled }, async (r) => {
          await r.tick(2);
          await r.family('now');
          const k = r.dev.steps.length;
          await halt(r);
          assert.ok(r.dev.amps() >= 6, `läuft weiter: ${r.dev.cmds(k).join(', ')}`);
          assert.ok(r.dev.steps.length - k <= 1, `höchstens eine Rücknahme: ${r.dev.cmds(k).join(', ')}`);
          await quietAfter(r, r.dev);
        });
        // an der Box gestoppt
        await withRig({ device: name, cap: CAP, enabled }, async (r) => {
          await r.tick(2);
          if (!r.dev.handStop) return;
          await r.family('now');
          r.dev.handStop();
          await halt(r);
          assert.equal(r.dev.amps(), 0, 'kein Start');
          await quietAfter(r, r.dev);
        });
        // an der Box mit eigenem Strom gestartet
        await withRig({ device: name, cap: CAP, enabled }, async (r) => {
          await r.tick(2);
          if (!r.dev.handSet || name === 'openevse') return; // dort begrenzt max_current die Handbedienung mit
          r.dev.handSet(13);
          const k = r.dev.steps.length;
          await halt(r);
          assert.deepEqual(r.dev.cmds(k), [], 'Handladung unberührt');
          assert.equal(r.dev.amps(), 13);
          await quietAfter(r, r.dev);
        });
      }
    });
  }

  test('Victron und openWB Pro: nach „Schnell“ mit Grenze derselbe Strom wie ohne diesen Schutz, nie „Automatik“ oder ein Startbefehl', async () => {
    for (const [name, cmd] of [['victron', 'FC6 3825=16'], ['openwb-pro', 'POST /connect.php ampere=16']]) {
      await withRig({ device: name, cap: CAP }, async (r) => {
        await r.tick(1);
        await r.family('now');
        const k = r.dev.steps.length;
        await halt(r);
        assert.deepEqual(r.dev.cmds(k), [cmd]);
        assert.equal(r.dev.amps(), 16);
      });
    }
  });

  test('evcc: begrenzte Handladung läuft mit dem Strom von vorher weiter', async () => {
    const e = await evccServer([{ mode: 'off' }]);
    await withRig({ evcc: e, cap: CAP }, async (r) => {
      await r.family('now');
      const k = e.steps.length;
      await halt(r);
      assert.deepEqual(e.cmds(k), ['maxcurrent/1/16']);
      assert.equal(e.lps[0].mode, 'now');
      const n = e.steps.length;
      await r.tick(3);
      assert.equal((await r.family('off')).status !== 500, true);
      assert.equal(e.steps.length, n);
    });
  });

  test('nach dem Aufheben wird eine geltende Grenze neu gesendet', async () => {
    for (const name of ['goe', 'openevse', 'peblar', 'keba']) {
      await withRig({ device: name, cap: CAP }, async (r) => {
        await r.tick(1);
        r.s.paused = true;
        await r.tick(1);
        r.dev.claims?.clear();
        if (name !== 'openevse') r.dev.handSet(16);
        r.s.paused = false;
        await r.tick(1);
        assert.equal(r.dev.amps(), 6, name);
      });
    }
  });
});
