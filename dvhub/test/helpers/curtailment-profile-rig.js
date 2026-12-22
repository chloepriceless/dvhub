// Prüfstand für mitgelieferte Beta-Profile mit Abregelung über eine dvControl-Sequenz (sichern → sperren →
// zurückstellen), aber ohne Akku-Steuerung. Echter Ladeweg (loadConfigFile über setupProfile), echter Evaluator
// (createScheduleEvaluator), Registerbild mit Schreib-Semantik (ein Write ist zurücklesbar, verify greift).
// Kein Netzwerk.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createScheduleEvaluator } from '../../schedule-eval.js';
import { endpointKeyOf } from '../../services/inverter/sungrow.js';
import { registerIdentifyKey } from '../../services/inverter/register-identify.js';
import { loadProfile, readShippedProfile, writeTargets, evaluatorWrites } from './read-only-profile-rig.js';

// Register-Gerät: liest nur, was im Bild steht (sonst Exception 2 wie ein echtes Gerät), Writes landen im Bild.
export function imageTransport(image, { mirror = {} } = {}) {
  const regs = new Map(Object.entries(image).map(([a, v]) => [Number(a), v]));
  const mirrorTo = new Map(Object.entries(mirror).map(([a, b]) => [Number(a), Number(b)]));
  const store = (a, v) => { if (mirrorTo.has(a)) regs.set(mirrorTo.get(a), v); else regs.set(a, v); };
  return {
    type: 'modbus',
    writes: [],
    regs,
    async mbRequest({ address, quantity = 1 }) {
      const out = [];
      for (let i = 0; i < quantity; i += 1) {
        const a = Number(address) + i;
        if (!regs.has(a)) { const e = new Error(`modbus exception 2 (illegal data address) @${a}`); throw e; }
        out.push(regs.get(a));
      }
      return out;
    },
    async mbWriteSingle({ address, value }) { this.writes.push({ fc: 6, address, value }); store(address, value); },
    async mbWriteMultiple({ address, values }) {
      this.writes.push({ fc: 16, address, values: [...values] });
      values.forEach((v, i) => store(address + i, v));
    },
  };
}

// Profile mit identify.requiredForWrites: der Poller hat das Gerät erkannt (Normalfall). `device: false` = nicht
// erkannt, `device: { supported: false }` = fremdes Gerät.
export function identifiedDevice(cfg, over = {}) {
  return {
    vendor: cfg.manufacturer, kind: 'register', supported: true, endpointKey: endpointKeyOf(cfg.victron),
    identifyKey: registerIdentifyKey(cfg), ...over,
  };
}

export function makeEvaluator(cfg, transport, { device } = {}) {
  const dev = device === false ? undefined
    : device ? identifiedDevice(cfg, device)
      : cfg.identify?.requiredForWrites === true ? identifiedDevice(cfg) : undefined;
  const state = {
    victron: { soc: 50, ...(dev ? { device: dev } : {}) },
    meter: { ok: true, grid_total_w: -3000, updatedAt: Date.now() },
    schedule: { rules: [], active: {}, lastWrite: {}, manualOverride: {}, config: {}, lastEvalAt: 0 },
    ctrl: {},
  };
  const logs = [];
  const evaluator = createScheduleEvaluator({
    state, getCfg: () => cfg, transport,
    pushLog: (event, data, level) => logs.push({ event, data, level }), telemetrySafeWrite: () => {}, persistConfig: async () => {},
    telemetryStore: null, epexNowNext: () => null,
  });
  return { state, evaluator, logs };
}

// Registerbild als { Adresse: Rohwert } aus den Sequenzpunkten: `customer` = Werte, die der Kunde am Gerät stehen hat.
function addressOf(cfg, point) { return cfg.controlWrite[point].address; }
// Wo das Gerät den Punkt zurückliest (SolaX: Schreiben 0x42, Lesen 0xB6).
function readAddressOf(cfg, point) { return cfg.controlWrite[point].read?.address ?? addressOf(cfg, point); }
function imageOf(cfg, values) {
  const img = {};
  // Liest das Gerät an anderer Stelle zurück, steht der Wert NUR dort (Lesen an der Schreibadresse = Ausnahme 2).
  for (const [p, v] of Object.entries(values)) img[readAddressOf(cfg, p)] = v;
  return img;
}
function mirrorOf(cfg) {
  const m = {};
  for (const [p, c] of Object.entries(cfg.controlWrite || {})) if (c?.read?.address != null) m[addressOf(cfg, p)] = c.read.address;
  return m;
}

/**
 * Registriert die gemeinsamen Abregel-Tests eines Profils.
 * @param {object} o
 * @param {string} o.id            Profil-ID (hersteller/<id>.json)
 * @param {string} o.flag          dvControl-Zweig (feedExcessDcPv | dontFeedExcessAcPv)
 * @param {object} o.customer      { Punkt: Rohwert am Gerät vor DVhub }
 * @param {object} o.block         { Punkt: Rohwert, den DVhub zum Sperren schreibt } (Reihenfolge = Schreibreihenfolge)
 * @param {number} o.fc            erwarteter Funktionscode der Writes (6 oder 16)
 * @param {RegExp} o.labelVendor   Herstellername im Label
 * @param {{ name: string, registers: number[] }} [o.actuator]  Profil mit Akku-Steuerung über einen Registry-Aktuator
 *                                 (controlWrite.gridSetpointW.emulate = name): Label „… — Anzeige, Abregelung, Akku“, Hilfe „Akku-Steuerung am Gerät ungeprüft (Beta)“,
 *                                 der Netz-Sollwert ist an, und der Draht darf zusätzlich genau diese Register treffen.
 */
export function registerCurtailmentTests({ id, flag, customer, block, fc, labelVendor, actuator = null }) {
  const points = Object.keys(block);
  const cfgOf = () => loadProfile(id).effectiveConfig;
  const seqOf = (cfg, sperren) => cfg.dvControl[flag].sequence[(flag === 'feedExcessDcPv') === sperren ? '0' : '1'];
  // Erwartete Writes direkt aus der Sequenz: Sperrwert bzw. gesicherter Kundenwert, Hilfsschritte (Freischaltung)
  // mit ihrem festen Wert, in Sequenz-Reihenfolge, je Punkt mit seinem Funktionscode.
  const seqWrites = (cfg, sperren) => seqOf(cfg, sperren).map((st) => {
    const v = st.restore === true ? customer[st.point] : st.value;
    const c = cfg.controlWrite[st.point];
    return Number(c.fc) === 16 ? { fc: 16, address: c.address, values: [v] } : { fc: 6, address: c.address, value: v };
  });
  const seqPoints = (cfg) => [...new Set([...seqOf(cfg, true), ...seqOf(cfg, false)].map((st) => st.point))];

  test(`${id}: Beta-Profil mit Abregelung — kein readOnly, Label und Hilfetext sagen ehrlich, was DVhub steuert`, () => {
    const raw = readShippedProfile(id);
    assert.equal(raw.readOnly, undefined, 'readOnly würde die Abregelung wieder abschalten');
    assert.equal(raw.beta, true, 'nur im Bleeding-Edge-Kanal, am Gerät ungeprüft');
    assert.match(raw.label, labelVendor);
    assert.ok(raw.label.length <= 64, 'Dropdown kürzt Labels auf 64 Zeichen');
    if (actuator) {
      assert.match(raw.label, /Anzeige, Abregelung, Akku/);
      assert.match(raw.help, /Akku-Steuerung am Gerät ungeprüft \(Beta\)/);
      assert.doesNotMatch(raw.help, /keine Akku-Steuerung/);
      assert.doesNotMatch(raw._doc.join(' '), /keine Akku-Steuerung/);
    } else {
      assert.match(raw.label, /Anzeige \+ Abregelung/);
      assert.match(raw.help, /keine Akku-Steuerung, am Gerät ungeprüft/);
    }
    assert.doesNotMatch(raw.help, /schreibt nichts/);
    assert.doesNotMatch(raw._doc.join(' '), /NUR LESEN/);
  });

  test(`${id}: Schreibziele sind genau die Sequenzpunkte; Sollwerte, Strom, Min-SoC, Entladegrenze bleiben aus`, () => {
    const cfg = cfgOf();
    assert.equal(cfg.writeSafety, undefined, 'Profil gültig — sonst schriebe DVhub gar nichts');
    assert.deepEqual(writeTargets(cfg).sort(), [
      ...seqPoints(cfg).map((p) => `controlWrite.${p}`), 'dvControl.dontFeedExcessAcPv', 'dvControl.feedExcessDcPv',
      ...(actuator ? ['controlWrite.gridSetpointW'] : []),
    ].sort());
    if (actuator) {
      assert.equal(cfg.controlWrite.gridSetpointW.enabled, true);
      assert.equal(cfg.controlWrite.gridSetpointW.emulate, actuator.name, 'Netz-Sollwert über den Registry-Aktuator');
      assert.equal(cfg.controlWrite.gridSetpointW.address, undefined, 'kein eigenes Register — der Aktuator schreibt');
    }
    for (const k of [...(actuator ? [] : ['gridSetpointW']), 'chargeCurrentA', 'minSocPct', 'maxDischargeW']) {
      assert.equal(cfg.controlWrite[k]?.enabled, false, k);
    }
    assert.equal(cfg.dvControl.enabled, true);
    assert.equal(cfg.dvControl[flag].enabled, true);
    assert.equal(cfg.dvControl.negativePriceProtection.enabled, true);
    for (const p of points) {
      assert.equal(cfg.controlWrite[p].verify, true, `${p}: Rücklesen nach dem Write`);
      assert.equal(cfg.controlWrite[p].fc, fc, `${p}: Funktionscode`);
    }
    for (const st of [...seqOf(cfg, true), ...seqOf(cfg, false)]) {
      if (!points.includes(st.point)) assert.ok(st.saveBefore !== true && st.restore !== true, `${st.point}: Hilfsschritt ohne Sicherung`);
    }
  });

  test(`${id}: Draht — alle Schreibwege des Evaluators landen nur auf den Abregel-${actuator ? ' und Akku-' : ''}Registern`, async () => {
    const cfg = cfgOf();
    const allowed = new Set([...seqPoints(cfg).map((p) => addressOf(cfg, p)), ...(actuator?.registers || [])]);
    const seen = (await evaluatorWrites(cfg)).map(([address]) => address);
    assert.ok(seen.length > 0, 'die Abregelung muss auf dem Draht landen');
    for (const a of seen) assert.ok(allowed.has(a), `Write auf ${a} ist kein Abregel-Register`);
  });

  test(`${id}: Sperren sichert die Kundenwerte, Freigeben stellt genau sie zurück`, async () => {
    const cfg = cfgOf();
    const t = imageTransport(imageOf(cfg, customer), { mirror: mirrorOf(cfg) });
    const { state, evaluator } = makeEvaluator(cfg, t);
    await evaluator.applyDvVictronControl(false);
    assert.deepEqual(t.writes, seqWrites(cfg, true));
    for (const p of points) assert.equal(t.regs.get(readAddressOf(cfg, p)), block[p], `${p} gesperrt`);
    for (const p of points) assert.equal(state.ctrl._dvSeqSaved[p], customer[p], `${p} gesichert`);
    assert.equal(state.ctrl._lastDvFeedIn, false);

    t.writes.length = 0;
    await evaluator.applyDvVictronControl(true);
    assert.deepEqual(t.writes, seqWrites(cfg, false));
    for (const p of points) {
      assert.equal(t.regs.get(readAddressOf(cfg, p)), customer[p], `${p} wieder auf Kundenwert`);
      assert.equal(state.ctrl._dvSeqSaved[p], undefined, `${p}: Sicherung verbraucht`);
    }
  });

  test(`${id}: Start ohne Sicherung — die Freigabe schreibt nichts (Kundenwerte bleiben)`, async () => {
    const cfg = cfgOf();
    const t = imageTransport(imageOf(cfg, block), { mirror: mirrorOf(cfg) });
    const { state, evaluator } = makeEvaluator(cfg, t);
    await evaluator.applyDvVictronControl(true);
    assert.deepEqual(t.writes, []);
    assert.equal(state.ctrl._lastDvFeedIn, true);
  });

  test(`${id}: zweites Sperren überschreibt die Sicherung nicht mit dem Sperrwert`, async () => {
    const cfg = cfgOf();
    const t = imageTransport(imageOf(cfg, customer), { mirror: mirrorOf(cfg) });
    const { state, evaluator } = makeEvaluator(cfg, t);
    await evaluator.applyDvVictronControl(false);
    state.ctrl._lastDvFeedIn = undefined;
    await evaluator.applyDvVictronControl(false);
    for (const p of points) assert.equal(state.ctrl._dvSeqSaved[p], customer[p], p);
  });

  if (readShippedProfile(id).identify?.requiredForWrites === true) {
    test(`${id}: Gerätekennung — nicht erkannt oder fremdes Gerät → kein einziger Write`, async () => {
      const cfg = cfgOf();
      // identifyKey eines anderen Profils: erkannt unter dem alten Profil, dann Profil gewechselt (Codex 53531634 P1).
      for (const device of [false, { supported: false }, { endpointKey: 'anderes-geraet' }, { identifyKey: 'anderes-profil' }]) {
        const t = imageTransport(imageOf(cfg, customer), { mirror: mirrorOf(cfg) });
        const { state, evaluator } = makeEvaluator(cfg, t, { device });
        await evaluator.applyDvVictronControl(false).catch(() => {});
        assert.deepEqual(t.writes, [], JSON.stringify(device));
        assert.notEqual(state.ctrl._lastDvFeedIn, false);
      }
    });
  }

  test(`${id}: Gerät übernimmt den Sperrwert nicht → Fehler statt stiller Annahme „gesperrt“`, async () => {
    const cfg = cfgOf();
    const t = imageTransport(imageOf(cfg, customer), { mirror: mirrorOf(cfg) });
    // Gerät quittiert, ändert aber nichts (z. B. Installateur-Sperre, falsche Firmware).
    t.mbWriteSingle = async function ({ address, value }) { this.writes.push({ fc: 6, address, value }); };
    t.mbWriteMultiple = async function ({ address, values }) { this.writes.push({ fc: 16, address, values: [...values] }); };
    const { state, evaluator } = makeEvaluator(cfg, t);
    await evaluator.applyDvVictronControl(false).catch(() => {});
    assert.notEqual(state.ctrl._lastDvFeedIn, false, 'ohne bestätigten Sperrwert gilt die Anlage nicht als gesperrt');
  });

  // Gegenprüfung cb4ae2fc P2: eine abgelehnte Sperre nicht alle 15 s in Flash/EEPROM wiederholen. Nach 3 Absagen
  // ruht sie 10 min; ein Verbindungsfehler dagegen wird weiter sofort neu versucht (Sperre nie drosseln).
  test(`${id}: Gerät lehnt die Sperre ab → nach 3 Absagen nur noch alle 10 min, Verbindungsfehler bleiben scharf`, async () => {
    // Ruhezeit abgelaufen (Zeitsprung: die monotone Marke entfällt, die Frist liegt in der Vergangenheit — wie nach
    // einem Neustart, dann zählt die Wanduhr).
    const elapse = () => {
      const r = state.ctrl._dvLockRefused[flag];
      state.ctrl._dvLockRefused[flag] = { fails: r.fails, nextAt: Date.now() - 1, lastError: r.lastError };
    };
    const cfg = cfgOf();
    const t = imageTransport(imageOf(cfg, customer), { mirror: mirrorOf(cfg) });
    t.mbWriteSingle = async function ({ address, value }) { this.writes.push({ fc: 6, address, value }); };
    t.mbWriteMultiple = async function ({ address, values }) { this.writes.push({ fc: 16, address, values: [...values] }); };
    const { state, evaluator, logs } = makeEvaluator(cfg, t);
    const attempt = async () => { const n = t.writes.length; await evaluator.applyDvVictronControl(false).catch(() => {}); return t.writes.length - n; };
    for (let i = 0; i < 3; i += 1) assert.ok((await attempt()) > 0, `Versuch ${i + 1} schreibt`);
    for (let i = 0; i < 20; i += 1) assert.equal(await attempt(), 0, 'in der Ruhezeit kein Write');
    assert.equal(logs.filter((l) => l.event === 'dv_lock_refused_hold').length, 1, 'einmal laut melden');
    assert.equal(state.ctrl.dvControl[flag].refusedHold, true);
    elapse();
    assert.ok((await attempt()) > 0, 'nach 10 min wieder ein Versuch');
    assert.equal(await attempt(), 0, 'danach wieder Ruhe');
    // Gerät nimmt den Wert jetzt an → gesperrt, Zähler zurück.
    delete t.mbWriteSingle; delete t.mbWriteMultiple;
    Object.assign(t, imageTransport(imageOf(cfg, customer), { mirror: mirrorOf(cfg) }));
    elapse();
    await evaluator.applyDvVictronControl(false);
    assert.equal(state.ctrl._lastDvFeedIn, false);
    assert.equal(state.ctrl._dvLockRefused[flag].fails, 0);
  });

  test(`${id}: Verbindungsfehler bei der Sperre → jeder Takt versucht es neu (keine Drossel)`, async () => {
    const cfg = cfgOf();
    const t = imageTransport(imageOf(cfg, customer), { mirror: mirrorOf(cfg) });
    let tries = 0;
    t.mbWriteSingle = async () => { tries += 1; throw new Error('ETIMEDOUT'); };
    t.mbWriteMultiple = async () => { tries += 1; throw new Error('ETIMEDOUT'); };
    const { evaluator } = makeEvaluator(cfg, t);
    for (let i = 0; i < 6; i += 1) await evaluator.applyDvVictronControl(false).catch(() => {});
    assert.equal(tries, 6);
  });
}
