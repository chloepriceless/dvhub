// tools/parity/replay-export.mjs — Replay-Korpus aus Node-Testfällen (Node-Pin 84694cce).
//
// Fährt die Paritätsszenarien der Abregel- und Sollwert-Pfade (test/helpers/dv-parity-scenarios.js mainScenarios,
// test/helpers/ct-parity-scenarios.js controlTargetScenarios) über das ECHTE Node-Tor (Rig „neu“ aus
// test/helpers/dv-parity-rig.js) und schneidet dabei mit:
//   Eingang  → testdata/replay/node-84694cce/<gruppe>/<szenario>.input.ndjson  (dvhub.input/1, RECORDER-SCHNITTSTELLE.md)
//              state_file (Merker-Dateien, control_state.json), config_rev (bei jeder Config-Änderung), modbus_read (jede
//              Lesung mit Antwortwörtern; steht VOR dem Ereignis, in dem sie gelesen wurde), event:
//                source "test"    name "step"            Schrittmarke (Bezeichnung aus dem Node-Szenario)
//                source "node-fn" name <Funktion>        Aufruf der Bewertung (applyDvVictronControl, applyControlTarget,
//                                                         applyDvFeedInLimit, zeroFeedInTick, …) mit Argumenten und den
//                                                         Messwerten (meter/victron) zum Aufrufzeitpunkt
//                source "control" name emergency_stop | resume | process_restart
//   Erwartet → <szenario>.erwartet.json: Draht-Folge (Lesen/Schreiben wie recordingModbus), Tor-Ereignisse
//              (dvhub.write/1, wie Node sie heute schreibt), Schritt-Ergebnisse, Merker-Dateien, Lese-Modus-Sperren.
//
// Aufruf (Node 22, im dvhub-rs-Worktree):
//   NODE_REF_DIR=~/.worktrees/node-84694cce-p20/dvhub /opt/homebrew/opt/node@22/bin/node --test tools/parity/replay-export.mjs
// Prüfen ohne Schreiben (CI): PARITY_REPLAY_CHECK=1 … → rot, wenn eine Datei vom Export abweicht.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const NODE_DIR = path.resolve(process.env.NODE_REF_DIR || path.join(os.homedir(), '.worktrees/node-84694cce-p20/dvhub'));
const OUT = path.resolve(import.meta.dirname, '..', '..', 'testdata', 'replay', 'node-84694cce');
const CHECK = process.env.PARITY_REPLAY_CHECK === '1';
const imp = (rel) => import(pathToFileURL(path.join(NODE_DIR, rel)).href);

const { runSide } = await imp('test/helpers/dv-parity-rig.js');
const { mainScenarios } = await imp('test/helpers/dv-parity-scenarios.js');
const { controlTargetScenarios } = await imp('test/helpers/ct-parity-scenarios.js');

const plain = (v) => JSON.parse(JSON.stringify(v ?? null));
const LIVE_KEYS = ['soc', 'gridImportW', 'gridExportW', 'selfConsumptionW', 'pvTotalW', 'pvPowerW', 'batteryPowerW', 'gridSetpointW'];
const liveOf = (st) => ({
  meter: st?.meter ? { ok: st.meter.ok ?? null, grid_total_w: st.meter.grid_total_w ?? null } : null,
  victron: st?.victron ? Object.fromEntries(LIVE_KEYS.filter((k) => st.victron[k] !== undefined).map((k) => [k, st.victron[k]])) : null,
});

function recorder() {
  const lines = [];
  let seq = 0;
  let pending = [];
  let lastCfg = null;
  const rec = {
    r: null,
    emit(kind, fields, ts = Date.now()) { lines.push({ schema: 'dvhub.input/1', impl: 'node', ts_ms: ts, seq: seq++, kind, ...fields }); },
    // Lesungen eines Aufrufs tragen dessen Startzeit (stehen vor ihm), sonst ihre eigene: die Uhr läuft nie rückwärts.
    flushReads(ts = null) { for (const { at, ...x } of pending) rec.emit('modbus_read', x, ts ?? at); pending = []; },
    read(req, words, error) {
      pending.push({
        at: Date.now(),
        device: 'inverter', host: String(req.host ?? ''), port: Number(req.port ?? 502), unit_id: Number(req.unitId ?? 0),
        fc: Number(req.fc), address: Number(req.address), quantity: Number(req.quantity),
        ...(words ? { words: [...words].map((w) => Number(w) & 0xffff) } : {}), ...(error ? { error } : {}), latency_ms: 0,
      });
    },
    cfg(cfg) {
      const s = JSON.stringify(cfg);
      if (s === lastCfg) return;
      lastCfg = s;
      rec.emit('config_rev', { rev: `sha256:${crypto.createHash('sha256').update(s).digest('hex')}`, redacted: plain(cfg) });
    },
    lines,
  };
  return rec;
}

function proxyEv(ev, rec) {
  return new Proxy(ev, {
    get(target, key) {
      const fn = target[key];
      if (typeof fn !== 'function') return fn;
      return (...args) => {
        rec.cfg(rec.r.cfg);
        const at = { ts: Date.now(), live: liveOf(rec.r.state) };
        const done = () => {
          rec.flushReads(at.ts);
          rec.emit('event', { source: 'node-fn', name: String(key), data: { args: plain(args), live: at.live } }, at.ts);
        };
        let out;
        try { out = fn.apply(target, args); } catch (e) { done(); throw e; }
        if (out && typeof out.then === 'function') return out.finally(done);
        done();
        return out;
      };
    },
  });
}

function instrument(sc, rec) {
  return {
    ...sc,
    setup: (onWrite) => {
      const o = sc.setup(onWrite);
      rec.files = plain(o.files || {});
      const tr = o.transport;
      if (tr && typeof tr.mbRequest === 'function') {
        const orig = tr.mbRequest;
        tr.mbRequest = async (req) => {
          try { const w = await orig(req); rec.read(req, w, null); return w; } catch (e) { rec.read(req, null, String(e?.message || e)); throw e; }
        };
      }
      return o;
    },
    run: async (r, step) => {
      rec.r = r;
      rec.emit('state_file', { name: 'control_state.json', content: null });
      for (const [name, content] of Object.entries(rec.files || {})) rec.emit('state_file', { name, content });
      rec.cfg(r.cfg);
      r.ev = proxyEv(r.ev, rec);
      const restart = r.restart;
      r.restart = () => { restart(); r.ev = proxyEv(r.ev, rec); rec.flushReads(); rec.emit('event', { source: 'control', name: 'process_restart', data: {} }); };
      const halt = r.halt;
      r.halt = () => { halt(); rec.flushReads(); rec.emit('event', { source: 'control', name: 'emergency_stop', data: { via: 'rig.halt' } }); };
      const resume = r.resume;
      r.resume = () => { resume(); rec.flushReads(); rec.emit('event', { source: 'control', name: 'resume', data: { via: 'rig.resume' } }); };
      const stepW = async (label, fn) => {
        rec.flushReads();
        rec.cfg(r.cfg);
        rec.emit('event', { source: 'test', name: 'step', data: { label } });
        const paused = r.state.ctrl?.discretionaryWritesPaused === true;
        const res = await step(label, fn);
        rec.flushReads();
        const now = r.state.ctrl?.discretionaryWritesPaused === true;
        if (now !== paused) rec.emit('event', { source: 'control', name: now ? 'emergency_stop' : 'resume', data: { via: 'setEmergencyStop' } });
        return res;
      };
      await sc.run(r, stepW);
      rec.flushReads();
    },
  };
}

function write(file, text) {
  if (CHECK) {
    assert.equal(fs.existsSync(file) ? fs.readFileSync(file, 'utf8') : null, text, `${path.relative(OUT, file)} veraltet – Export neu laufen lassen`);
    return;
  }
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
}

const GRUPPEN = [
  ['dv', 'test/helpers/dv-parity-scenarios.js mainScenarios (gate-dv-parity.test.js)', mainScenarios],
  ['ct', 'test/helpers/ct-parity-scenarios.js controlTargetScenarios (gate-control-target-parity.test.js)', controlTargetScenarios],
];
const index = [];

for (const [gruppe, quelle, make] of GRUPPEN) {
  for (const [name, sc] of Object.entries(make())) {
    test(`Replay-Export ${gruppe}/${name}`, async (t) => {
      const rec = recorder();
      const res = await runSide(t, 'new', instrument(sc, rec));
      assert.ok(res, 'Szenario lief');
      const base = path.join(OUT, gruppe, name);
      write(`${base}.input.ndjson`, rec.lines.map((l) => JSON.stringify(l)).join('\n') + '\n');
      const erwartet = {
        schema: 'dvhub.parity.replay-erwartet/1', node: '84694cce', quelle: `${quelle} → ${name}`,
        wire: res.out.wire, events: plain(res.rig.events), steps: res.out.steps, files: res.out.files,
        readOnly: sc.readOnly === true, readOnlyBlocked: res.out.readOnlyBlocked,
      };
      write(`${base}.erwartet.json`, `${JSON.stringify(erwartet, null, 1)}\n`);
      const ev = res.rig.events;
      index.push({
        fall: `${gruppe}/${name}`, quelle, eingaben: rec.lines.length,
        lesungen: rec.lines.filter((l) => l.kind === 'modbus_read').length,
        aufrufe: rec.lines.filter((l) => l.kind === 'event' && l.source === 'node-fn').length,
        drahtWrites: res.out.wire.filter((w) => /^(W6|W16|MQTT) /.test(w)).length,
        torEreignisse: ev.length,
        notHalt: rec.lines.some((l) => l.name === 'emergency_stop'),
        leseModus: sc.readOnly === true,
        klasse: ev.some((e) => e.state_flags?.not_halt || /negative_price|dv_|emergency|paragraph14a/.test(e.cause?.source || '')) || /nothalt|read_only|write_safety/.test(name) ? 'sicherheit' : 'sollwert',
      });
    });
  }
}

test('Replay-Export: Index', { concurrency: false }, () => {
  index.sort((a, b) => a.fall.localeCompare(b.fall));
  write(path.join(OUT, 'INDEX.json'), `${JSON.stringify({
    schema: 'dvhub.parity.replay-index/1', node: '84694cce',
    erzeugt_mit: 'tools/parity/replay-export.mjs', faelle: index,
  }, null, 1)}\n`);
});
