// Prüfstand für die Akku-Aktuatoren Huawei/SolarEdge/Kostal (Zweig B; Deye/SolaX/Growatt: battery-actuator-rig.js) (services/inverter/actuators/*.js): echte Bausteine an der Grenze.
//   • ein echtes Modbus-TCP-Gerät auf 127.0.0.1 (FC 3, 6, 16, Ausnahmen, Register, die einen Write still verwerfen)
//   • der echte Modbus-Transport (createModbusTransport) dazwischen
//   • das echte Schreibtor (createLegacyGate) mit der echten Modbus-Senke (modbusLegacySink); die Einreichung bildet
//     den Rahmen nach (Gerät `battery-<name>`, Richtlinie restoreBefore, Klassen command/keepalive/autoRestore, im
//     Not-Halt genau eine Rücknahme als haltNeutralize in einem zugelassenen Lauf)
//   • das echte mitgelieferte Herstellerprofil (loadConfigFile), nur Adresse/Port auf das Testgerät gestellt
import net from 'node:net';

import { createModbusTransport } from '../../transport-modbus.js';
import { createLegacyGate, inverterReleaseState, modbusLegacySink, unwrapLegacyWrite } from '../../services/gate/legacy.js';
import { loadProfile, TEST_HOST } from './read-only-profile-rig.js';

/**
 * Modbus-TCP-Gerät mit Registerbild. regs: Map<Adresse, Wort>.
 * hooks.onWrite({ fc, address, words }) → 'fail' (Ausnahme 4, nichts geschrieben) | 'ignore' (bestätigt, verworfen)
 * hooks.onRead({ address, quantity }) → 'fail' (Ausnahme 4)
 */
export function startModbusDevice(initial = {}) {
  const regs = new Map(Object.entries(initial).map(([a, v]) => [Number(a), Number(v) & 0xffff]));
  const writes = [];
  const reads = [];
  const hooks = { onWrite: null, onRead: null };
  const sockets = new Set();
  const server = net.createServer((sock) => {
    sockets.add(sock);
    sock.on('close', () => sockets.delete(sock));
    sock.on('error', () => {});
    let buf = Buffer.alloc(0);
    sock.on('data', (d) => {
      buf = Buffer.concat([buf, d]);
      while (buf.length >= 7 && buf.length >= 6 + buf.readUInt16BE(4)) {
        const frame = buf.subarray(0, 6 + buf.readUInt16BE(4));
        buf = buf.subarray(frame.length);
        const fc = frame[7];
        const address = frame.readUInt16BE(8);
        const arg = frame.readUInt16BE(10);
        let pdu;
        if (fc === 3 && hooks.onRead?.({ address, quantity: arg }) === 'fail') {
          pdu = Buffer.from([0x83, 4]);
        } else if (fc === 3) {
          reads.push({ address, quantity: arg });
          pdu = Buffer.alloc(2 + arg * 2);
          pdu[0] = 3; pdu[1] = arg * 2;
          for (let i = 0; i < arg; i += 1) pdu.writeUInt16BE((regs.get(address + i) ?? 0) & 0xffff, 2 + i * 2);
        } else if (fc === 6 || fc === 16) {
          const words = fc === 6 ? [arg] : Array.from({ length: arg }, (_, i) => frame.readUInt16BE(13 + i * 2));
          const verdict = hooks.onWrite?.({ fc, address, words });
          if (verdict === 'fail') pdu = Buffer.from([fc | 0x80, 4]);
          else {
            writes.push({ fc, address, words });
            if (verdict !== 'ignore') words.forEach((w, i) => regs.set(address + i, w));
            pdu = fc === 6 ? Buffer.from(frame.subarray(7, 12)) : Buffer.from([16, frame[8], frame[9], frame[10], frame[11]]);
          }
        } else pdu = Buffer.from([fc | 0x80, 1]);
        const head = Buffer.from(frame.subarray(0, 7));
        head.writeUInt16BE(pdu.length + 1, 4);
        sock.write(Buffer.concat([head, pdu]));
      }
    });
  });
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve({
      port: server.address().port, regs, writes, reads, hooks,
      set(address, value) { regs.set(Number(address), Number(value) & 0xffff); return this; },
      set32(address, value, order = 'be') {
        const u = value < 0 ? value + 0x100000000 : value;
        const w = [Math.floor(u / 0x10000) & 0xffff, u & 0xffff];
        if (order === 'le') w.reverse();
        regs.set(address, w[0]); regs.set(address + 1, w[1]);
        return this;
      },
      setFloat(address, value, order = 'be') {
        const b = Buffer.alloc(4); b.writeFloatBE(value);
        const w = [b.readUInt16BE(0), b.readUInt16BE(2)];
        if (order === 'le') w.reverse();
        regs.set(address, w[0]); regs.set(address + 1, w[1]);
        return this;
      },
      get: (address) => regs.get(Number(address)) ?? 0,
      u32(address, order = 'be') {
        const a = regs.get(address) ?? 0; const b = regs.get(address + 1) ?? 0;
        return order === 'le' ? b * 0x10000 + a : a * 0x10000 + b;
      },
      float(address, order = 'be') {
        const a = regs.get(address) ?? 0; const b = regs.get(address + 1) ?? 0;
        const buf = Buffer.alloc(4);
        buf.writeUInt16BE(order === 'le' ? b : a, 0); buf.writeUInt16BE(order === 'le' ? a : b, 2);
        return buf.readFloatBE(0);
      },
      writtenAt: (address) => writes.filter((w) => w.address === address),
      close: () => new Promise((r) => { for (const s of sockets) s.destroy(); server.close(() => r()); }),
    }));
  });
}

// TEST_HOST (TEST-NET-1) des Profil-Prüfstands → das Testgerät auf 127.0.0.1.
function pointAtDevice(obj, port) {
  if (!obj || typeof obj !== 'object') return;
  if (obj.host === TEST_HOST) { obj.host = '127.0.0.1'; obj.port = port; }
  for (const v of Object.values(obj)) if (v && typeof v === 'object') pointAtDevice(v, port);
}

/**
 * Aktuator am Testgerät. opts: { profileId, factory, regs, telemetry?, editProfile?, config? }
 * Rückgabe: { act, dev, gate, clock, logs, ops, halt(), resume(), store, close() }
 */
export async function createActuatorRig({ profileId, factory, regs = {}, telemetry = null, editProfile = null, config = {}, store = null, storeFails = false }) {
  if (typeof factory !== 'function') throw new Error(`kein Akku-Aktuator ${profileId} angemeldet`);
  const loaded = loadProfile(profileId, { editProfile, config });
  if (!loaded.valid) throw new Error(`Profil ${profileId} ungültig`);
  const cfg = loaded.effectiveConfig;
  const dev = await startModbusDevice(regs);
  pointAtDevice(cfg, dev.port);
  if (cfg.victron.host !== '127.0.0.1' || cfg.victron.port !== dev.port) {
    await dev.close();
    throw new Error('Prüfstand zeigt nicht auf das Testgerät');
  }

  const transport = createModbusTransport();
  const flags = { halted: false, releasing: null };
  const gate = createLegacyGate({ isHalted: () => flags.halted });
  const device = `battery-${profileId}`;
  gate.attachSink(device, modbusLegacySink(transport));
  const points = new Set();
  const ops = [];
  let seq = 0;
  const endpoint = () => ({ host: cfg.victron.host, port: cfg.victron.port, unitId: cfg.victron.unitId, timeoutMs: cfg.victron.timeoutMs });

  async function submit({ point, value, source, fn, args, keepalive = false, restore = false }) {
    const a0 = { ...endpoint(), ...((Array.isArray(args) && args[0]) || {}) };
    if (flags.halted && !(flags.releasing && flags.releasing.run)) {
      const err = new Error('emergency_stop_active'); err.code = 'emergency_stop_active'; throw err;
    }
    if (!points.has(point)) {
      points.add(point);
      gate.setDevicePolicies(device, Object.fromEntries([...points].map((p) => [p, {
        class: 'battery_grid', resource: 'batteryControl', sink: device, targetKind: 'modbus', neutral: { kind: 'restoreBefore' },
      }])));
    }
    gate.setRelease(device, inverterReleaseState(cfg));
    const restoring = flags.releasing != null || restore === true;
    const action = restoring ? (flags.halted ? 'haltNeutralize' : 'autoRestore') : (keepalive ? 'keepalive' : 'command');
    seq += 1;
    const op = {
      device, point, value: Number.isFinite(Number(value)) ? Number(value) : 0, source: source || profileId,
      kind: restoring ? (flags.halted ? 'neutralize' : 'restore') : (keepalive ? 'keepalive' : 'write'), action,
      lease: null, constraints: { set: {}, caps: {}, enforcedBy: [] }, validUntilMs: null,
      tick: { loop: 'eval', seq }, step: 0, legacy: { sink: device, fn, args: [a0] },
    };
    ops.push({ point, value: op.value, action, address: a0.address });
    const res = await gate.submit(op, flags.releasing?.run ? { run: flags.releasing.run } : undefined);
    return unwrapLegacyWrite(res, op);
  }

  const clock = { wall: Date.UTC(2026, 11, 6, 12, 0, 0), mono: 100000 };
  const logs = [];
  let mem = store;
  const deps = {
    getCfg: () => cfg,
    read: (fc, address, count = 1, unitId) => transport.mbRequest({ fc: Number(fc), ...endpoint(), ...(unitId != null ? { unitId } : {}), address: Number(address), quantity: Number(count) }),
    write: () => { throw new Error('der Aktuator schreibt nur über submit'); },
    submit,
    pushLog: (event, data, level) => logs.push({ event, data, level }),
    now: () => clock.wall,
    monoNow: () => clock.mono,
    isHalted: () => flags.halted,
    store: { load: () => mem, save: (o) => { if (storeFails) throw new Error('ENOSPC'); mem = JSON.parse(JSON.stringify(o)); } },
    ...(telemetry ? { telemetry: () => telemetry() } : {}),
  };
  const act = factory(deps);
  return {
    act, dev, gate, cfg, clock, logs, ops, deps, flags,
    get stored() { return mem; },
    advance(ms) { clock.wall += ms; clock.mono += ms; },
    /** Not-Halt-Eintritt wie der Rahmen: genau eine Freigabe in einem im Not-Halt zugelassenen Lauf. */
    async halt() {
      flags.halted = true;
      gate.fence();
      flags.releasing = { run: gate.admitLegacyRun(device, { inHalt: 'battery_actuator_release' }) };
      try { return await act.release('emergency_stop'); } finally { flags.releasing = null; }
    },
    resume() { flags.halted = false; },
    async close() { await transport.destroy?.(); await dev.close(); },
  };
}
