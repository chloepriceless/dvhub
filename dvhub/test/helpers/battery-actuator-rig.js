// Prüfstand für die Akku-Aktuatoren (services/inverter/actuators/*): echte Bausteine an der Grenze.
//   • Gerät: Modbus-TCP-Server auf 127.0.0.1 (FC 3/4 lesen, FC 6/16 schreiben, Ausnahme 2 für fehlende Register),
//     Registerbild Holding/Input getrennt, Rahmen-Protokoll, Geräte-Modell als Hook (reagiert auf Writes).
//   • Transport: der echte createModbusTransport (transport-modbus.js).
//   • Messwerte: der echte Poller (polling.js) liest Zähler, Akku, PV, Last und SoC mit dem Herstellerprofil vom Gerät.
//   • Host: der echte battery-actuator-host.js (Rahmen von Agent A) mit dem echten Legacy-Tor (createLegacyGate) am
//     Gerät `battery-<name>`, Not-Halt über das echte setEmergencyStop (control-commands.js).
//   • Config: das mitgelieferte Herstellerprofil über den echten Ladeweg (loadProfile → effectiveConfig).
// Uhr: die Monouhr ist eingespielt (advance), damit Taktung, Watchdog und Sollwert-Alter prüfbar sind; die Wanduhr ist
// echt (der Poller stempelt Messwerte mit Date.now()).

import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';

import { createModbusTransport } from '../../transport-modbus.js';
import { createLegacyGate } from '../../services/gate/legacy.js';
import { createBatteryActuatorHost, batteryActuatorGateDevice } from '../../services/inverter/battery-actuator-host.js';
import { setEmergencyStop } from '../../services/control-commands.js';
import { createPollerRig } from './fake-modbus-device.js';
import { loadProfile } from './read-only-profile-rig.js';

/** Modbus-TCP-Gerät. image = { holding: Map, input: Map }; model(dev, write) reagiert auf jeden Write. */
export function startModbusDevice(image, { model = null } = {}) {
  const frames = [];
  const dev = { image, frames, writes: [], model, refuseWrites: null, dropReply: null };
  const server = net.createServer((socket) => {
    let buf = Buffer.alloc(0);
    socket.on('error', () => {});
    socket.on('data', (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      while (buf.length >= 7) {
        const len = buf.readUInt16BE(4);
        if (buf.length < 6 + len) break;
        const req = buf.subarray(0, 6 + len);
        buf = buf.subarray(6 + len);
        const unitId = req.readUInt8(6);
        const fc = req.readUInt8(7);
        const address = req.readUInt16BE(8);
        const arg = req.readUInt16BE(10);
        const head = (pduLen) => { const b = Buffer.alloc(7 + pduLen); req.copy(b, 0, 0, 4); b.writeUInt16BE(1 + pduLen, 4); b.writeUInt8(unitId, 6); return b; };
        const exception = (code) => { const b = head(2); b.writeUInt8(fc | 0x80, 7); b.writeUInt8(code, 8); socket.write(b); };
        if (fc === 3 || fc === 4) {
          frames.push({ fc, address, quantity: arg });
          const img = fc === 4 ? image.input : image.holding;
          const words = [];
          for (let i = 0; i < arg; i += 1) {
            if (!img.has(address + i)) break;
            words.push(img.get(address + i));
          }
          if (words.length !== arg) { exception(2); continue; }
          const b = head(2 + arg * 2);
          b.writeUInt8(fc, 7); b.writeUInt8(arg * 2, 8);
          words.forEach((w, i) => b.writeUInt16BE(w & 0xffff, 9 + i * 2));
          socket.write(b);
          continue;
        }
        if (fc === 6 || fc === 16) {
          const words = fc === 6 ? [arg] : Array.from({ length: arg }, (_, i) => req.readUInt16BE(13 + i * 2));
          const w = { fc, address, words };
          frames.push(w);
          dev.writes.push(w);
          const refused = typeof dev.refuseWrites === 'function' ? dev.refuseWrites(w) : null;
          if (refused) { exception(refused); continue; }
          if (!words.every((_, i) => image.holding.has(address + i))) { exception(2); continue; }
          words.forEach((v, i) => image.holding.set(address + i, v & 0xffff));
          try { dev.model?.(dev, w); } catch { /* Modell-Fehler zeigt der Test */ }
          // Write wirkt, aber die Antwort geht verloren (Zeitüberschreitung beim Transport).
          if (typeof dev.dropReply === 'function' && dev.dropReply(w)) continue;
          const b = head(5);
          b.writeUInt8(fc, 7); b.writeUInt16BE(address, 8); b.writeUInt16BE(fc === 6 ? arg : words.length, 10);
          socket.write(b);
          continue;
        }
        exception(1);
      }
    });
  });
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => {
    dev.port = server.address().port;
    dev.close = () => new Promise((r) => server.close(() => r()));
    dev.writesAt = (address) => dev.writes.filter((w) => w.address === address);
    resolve(dev);
  }));
}

/** Registerbild aus { Adresse: Wert } (Holding) und { Adresse: Wert } (Input). */
export function imageOf({ holding = {}, input = {} } = {}) {
  const m = (o) => new Map(Object.entries(o).map(([a, v]) => [Number(a), Number(v) & 0xffff]));
  return { holding: m(holding), input: m(input) };
}

/** Signierte 16-bit-Wörter. */
export const w16 = (v) => Number(v) & 0xffff;
export const s16 = (v) => ((v & 0xffff) >= 0x8000 ? (v & 0xffff) - 0x10000 : v & 0xffff);

/**
 * Baut Config, Transport, Poller, Tor, Host und Aktuator.
 * @param {object} o
 * @param {string} o.profile          Profil-ID (hersteller/<id>.json)
 * @param {string} o.name             emulate-Name des Aktuators (Registry)
 * @param {object} o.dev              startModbusDevice-Ergebnis
 * @param {object} [o.cfgOver]        Config-Ergänzungen (optimizer …), flach je Abschnitt gemischt
 * @param {boolean} [o.persistent]    Sicherungsdatei (statePathFor) setzen, Standard ja
 * @param {string} [o.statePath]      vorhandene Sicherungsdatei (Neustart-Test)
 */
export function buildActuatorRig({ profile, name, dev, cfgOver = {}, persistent = true, statePath: givenPath = null }) {
  const cfg = loadProfile(profile).effectiveConfig;
  const retarget = (o) => { if (o && typeof o === 'object' && 'host' in o) { o.host = '127.0.0.1'; o.port = dev.port; } };
  cfg.victron.host = '127.0.0.1';
  cfg.victron.port = dev.port;
  cfg.victron.timeoutMs = 1000;
  retarget(cfg.meter);
  for (const block of [cfg.points, cfg.controlWrite]) for (const c of Object.values(block || {})) retarget(c);
  for (const [k, v] of Object.entries(cfgOver)) cfg[k] = typeof v === 'object' && v && !Array.isArray(v) ? { ...(cfg[k] || {}), ...v } : v;
  const clock = { mono: 1_000_000 };
  const advance = (ms) => { clock.mono += ms; };
  const transport = createModbusTransport();
  const { state, poller, logs } = createPollerRig(cfg, transport);
  state.schedule = { rules: [], active: {}, lastWrite: {}, manualOverride: {}, config: {}, lastEvalAt: 0 };
  const pushLog = (event, data, level) => logs.push({ event, data, level });
  const events = []; // Schreib-Ereignisse des Tors (dvhub.write/1): was durchging, was gesperrt wurde
  const gate = createLegacyGate({ isHalted: () => state.ctrl?.discretionaryWritesPaused === true, onEvent: (ev) => events.push(ev) });
  const statePath = givenPath || (persistent ? path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'akku-c-')), `battery_actuator_${name}.json`) : null);
  const host = createBatteryActuatorHost({
    state, getCfg: () => cfg, transport, gate, pushLog,
    deviceGate: () => null,
    statePathFor: statePath ? () => statePath : null,
    now: Date.now, monoNow: () => clock.mono,
  });
  const ctx = { state, pushLog, getCfg: () => cfg, gate, batteryActuators: host };
  const actuator = {
    applySetpoint: (target, value, source, opts) => host.applySetpoint(name, target, value, source, opts),
    tick: () => host.tick(),
    release: async (reason) => (await host.releaseAll(reason))[name] ?? { ok: true, idle: true },
    status: () => host.instance(name).status(),
  };
  return {
    cfg, host, actuator, state, ctx, gate, events, transport, poller, clock, advance, logs, statePath,
    gateDevice: batteryActuatorGateDevice(name),
    poll: () => poller.requestPoll(),
    halt: () => setEmergencyStop(ctx, { on: true }),
    resume: () => setEmergencyStop(ctx, { on: false }),
  };
}

/** n Takte im Abstand stepMs: je Takt Messwerte lesen (Poller), Sollwert auffrischen und Takt des Hosts. */
export async function runTicks(rig, n, { stepMs = 5000, setpointW = null, source = 'eos', opts = {} } = {}) {
  for (let i = 0; i < n; i += 1) {
    rig.advance(stepMs);
    await rig.poll();
    if (setpointW != null) await rig.actuator.applySetpoint('gridSetpointW', setpointW, source, opts);
    await rig.actuator.tick();
  }
}
