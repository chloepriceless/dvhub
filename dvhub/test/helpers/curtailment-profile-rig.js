// Prüfstand für mitgelieferte Beta-Profile mit Abregelung über eine dvControl-Sequenz (sichern → sperren →
// zurückstellen), aber ohne Akku-Steuerung. Echter Ladeweg (loadConfigFile über setupProfile), echter Evaluator
// (createScheduleEvaluator), Registerbild mit Schreib-Semantik (ein Write ist zurücklesbar, verify greift).
// Kein Netzwerk.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createScheduleEvaluator } from '../../schedule-eval.js';
import { loadProfile, readShippedProfile, writeTargets, evaluatorWrites } from './read-only-profile-rig.js';

// Register-Gerät: liest nur, was im Bild steht (sonst Exception 2 wie ein echtes Gerät), Writes landen im Bild.
export function imageTransport(image) {
  const regs = new Map(Object.entries(image).map(([a, v]) => [Number(a), v]));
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
    async mbWriteSingle({ address, value }) { this.writes.push({ fc: 6, address, value }); regs.set(address, value); },
    async mbWriteMultiple({ address, values }) {
      this.writes.push({ fc: 16, address, values: [...values] });
      values.forEach((v, i) => regs.set(address + i, v));
    },
  };
}

export function makeEvaluator(cfg, transport) {
  const state = {
    victron: { soc: 50 },
    meter: { ok: true, grid_total_w: -3000, updatedAt: Date.now() },
    schedule: { rules: [], active: {}, lastWrite: {}, manualOverride: {}, config: {}, lastEvalAt: 0 },
    ctrl: {},
  };
  const evaluator = createScheduleEvaluator({
    state, getCfg: () => cfg, transport,
    pushLog: () => {}, telemetrySafeWrite: () => {}, persistConfig: async () => {},
    telemetryStore: null, epexNowNext: () => null,
  });
  return { state, evaluator };
}

// Registerbild als { Adresse: Rohwert } aus den Sequenzpunkten: `customer` = Werte, die der Kunde am Gerät stehen hat.
function addressOf(cfg, point) { return cfg.controlWrite[point].address; }

/**
 * Registriert die gemeinsamen Abregel-Tests eines Profils.
 * @param {object} o
 * @param {string} o.id            Profil-ID (hersteller/<id>.json)
 * @param {string} o.flag          dvControl-Zweig (feedExcessDcPv | dontFeedExcessAcPv)
 * @param {object} o.customer      { Punkt: Rohwert am Gerät vor DVhub }
 * @param {object} o.block         { Punkt: Rohwert, den DVhub zum Sperren schreibt } (Reihenfolge = Schreibreihenfolge)
 * @param {number} o.fc            erwarteter Funktionscode der Writes (6 oder 16)
 * @param {RegExp} o.labelVendor   Herstellername im Label
 */
export function registerCurtailmentTests({ id, flag, customer, block, fc, labelVendor }) {
  const points = Object.keys(block);
  const cfgOf = () => loadProfile(id).effectiveConfig;
  const blockWrites = (cfg, values) => points.map((p) => (fc === 16
    ? { fc, address: addressOf(cfg, p), values: [values[p]] }
    : { fc, address: addressOf(cfg, p), value: values[p] }));
  const restoreOrder = (cfg) => {
    const seq = cfg.dvControl[flag].sequence[flag === 'feedExcessDcPv' ? '1' : '0'];
    return seq.map((st) => st.point);
  };

  test(`${id}: Beta-Profil mit Abregelung — kein readOnly, Label und Hilfetext sagen „keine Akku-Steuerung“`, () => {
    const raw = readShippedProfile(id);
    assert.equal(raw.readOnly, undefined, 'readOnly würde die Abregelung wieder abschalten');
    assert.equal(raw.beta, true, 'nur im Bleeding-Edge-Kanal, am Gerät ungeprüft');
    assert.match(raw.label, labelVendor);
    assert.match(raw.label, /Anzeige \+ Abregelung/);
    assert.ok(raw.label.length <= 64, 'Dropdown kürzt Labels auf 64 Zeichen');
    assert.match(raw.help, /keine Akku-Steuerung, am Gerät ungeprüft/);
    assert.doesNotMatch(raw.help, /schreibt nichts/);
    assert.doesNotMatch(raw._doc.join(' '), /NUR LESEN/);
  });

  test(`${id}: Schreibziele sind genau die Sequenzpunkte; Sollwerte, Strom, Min-SoC, Entladegrenze bleiben aus`, () => {
    const cfg = cfgOf();
    assert.equal(cfg.writeSafety, undefined, 'Profil gültig — sonst schriebe DVhub gar nichts');
    assert.deepEqual(writeTargets(cfg).sort(), [
      ...points.map((p) => `controlWrite.${p}`), 'dvControl.dontFeedExcessAcPv', 'dvControl.feedExcessDcPv',
    ].sort());
    for (const k of ['gridSetpointW', 'chargeCurrentA', 'minSocPct', 'maxDischargeW']) {
      assert.equal(cfg.controlWrite[k]?.enabled, false, k);
    }
    assert.equal(cfg.dvControl.enabled, true);
    assert.equal(cfg.dvControl[flag].enabled, true);
    assert.equal(cfg.dvControl.negativePriceProtection.enabled, true);
    for (const p of points) {
      assert.equal(cfg.controlWrite[p].verify, true, `${p}: Rücklesen nach dem Write`);
      assert.equal(cfg.controlWrite[p].fc, fc, `${p}: Funktionscode`);
    }
  });

  test(`${id}: Draht — alle Schreibwege des Evaluators landen nur auf den Abregel-Registern`, async () => {
    const cfg = cfgOf();
    const allowed = new Set(points.map((p) => addressOf(cfg, p)));
    const seen = (await evaluatorWrites(cfg)).map(([address]) => address);
    assert.ok(seen.length > 0, 'die Abregelung muss auf dem Draht landen');
    for (const a of seen) assert.ok(allowed.has(a), `Write auf ${a} ist kein Abregel-Register`);
  });

  test(`${id}: Sperren sichert die Kundenwerte, Freigeben stellt genau sie zurück`, async () => {
    const cfg = cfgOf();
    const image = Object.fromEntries(Object.entries(customer).map(([p, v]) => [addressOf(cfg, p), v]));
    const t = imageTransport(image);
    const { state, evaluator } = makeEvaluator(cfg, t);
    await evaluator.applyDvVictronControl(false);
    assert.deepEqual(t.writes, blockWrites(cfg, block));
    for (const p of points) assert.equal(state.ctrl._dvSeqSaved[p], customer[p], `${p} gesichert`);
    assert.equal(state.ctrl._lastDvFeedIn, false);

    t.writes.length = 0;
    await evaluator.applyDvVictronControl(true);
    const order = restoreOrder(cfg);
    assert.deepEqual(t.writes, order.map((p) => (fc === 16
      ? { fc, address: addressOf(cfg, p), values: [customer[p]] }
      : { fc, address: addressOf(cfg, p), value: customer[p] })));
    for (const p of points) {
      assert.equal(t.regs.get(addressOf(cfg, p)), customer[p], `${p} wieder auf Kundenwert`);
      assert.equal(state.ctrl._dvSeqSaved[p], undefined, `${p}: Sicherung verbraucht`);
    }
  });

  test(`${id}: Start ohne Sicherung — die Freigabe schreibt nichts (Kundenwerte bleiben)`, async () => {
    const cfg = cfgOf();
    const t = imageTransport(Object.fromEntries(Object.entries(block).map(([p, v]) => [addressOf(cfg, p), v])));
    const { state, evaluator } = makeEvaluator(cfg, t);
    await evaluator.applyDvVictronControl(true);
    assert.deepEqual(t.writes, []);
    assert.equal(state.ctrl._lastDvFeedIn, true);
  });

  test(`${id}: zweites Sperren überschreibt die Sicherung nicht mit dem Sperrwert`, async () => {
    const cfg = cfgOf();
    const t = imageTransport(Object.fromEntries(Object.entries(customer).map(([p, v]) => [addressOf(cfg, p), v])));
    const { state, evaluator } = makeEvaluator(cfg, t);
    await evaluator.applyDvVictronControl(false);
    state.ctrl._lastDvFeedIn = undefined;
    await evaluator.applyDvVictronControl(false);
    for (const p of points) assert.equal(state.ctrl._dvSeqSaved[p], customer[p], p);
  });

  test(`${id}: Gerät übernimmt den Sperrwert nicht → Fehler statt stiller Annahme „gesperrt“`, async () => {
    const cfg = cfgOf();
    const t = imageTransport(Object.fromEntries(Object.entries(customer).map(([p, v]) => [addressOf(cfg, p), v])));
    // Gerät quittiert, ändert aber nichts (z. B. Installateur-Sperre, falsche Firmware).
    t.mbWriteSingle = async function ({ address, value }) { this.writes.push({ fc: 6, address, value }); };
    t.mbWriteMultiple = async function ({ address, values }) { this.writes.push({ fc: 16, address, values: [...values] }); };
    const { state, evaluator } = makeEvaluator(cfg, t);
    await evaluator.applyDvVictronControl(false).catch(() => {});
    assert.notEqual(state.ctrl._lastDvFeedIn, false, 'ohne bestätigten Sperrwert gilt die Anlage nicht als gesperrt');
  });
}
