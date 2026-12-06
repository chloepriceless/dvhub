// Prüfstand für mitgelieferte Beta-Profile, die über den Nulleinspeise-Regler mit Sichern/Zurückstellen abregeln
// (dvControl.zeroFeedIn.saveRestore, 04.12.2026): Kostal, Growatt, SolarEdge, Huawei, Solis. Echter Ladeweg, echter
// Evaluator (applyDvVictronControl + zeroFeedInTick), Registerbild mit Schreib-Semantik. Kein Netzwerk.
import test from 'node:test';
import assert from 'node:assert/strict';

import { enforcementPath } from '../../services/feed-in-cap/index.js';
import { loadProfile, readShippedProfile, writeTargets, evaluatorWrites } from './read-only-profile-rig.js';
import { imageTransport, makeEvaluator } from './curtailment-profile-rig.js';

// Messwerte wie vom Poller frisch gestempelt. Ohne Hauslast startet der Deckel bei 1 % (Export-Auslöser).
function feed(state, { soc = 60, importW = 0, exportW = 0 } = {}) {
  const now = Date.now();
  state.victron = { ...state.victron, soc, gridImportW: importW, gridExportW: exportW, fieldUpdatedAt: { soc: now } };
  state.meter = { ...state.meter, ok: true, updatedAt: now, grid_total_w: importW - exportW };
}

function rawOf(pct, conf) { return Math.round(pct / Number(conf.scale ?? 1)) & 0xffff; }

/**
 * @param {object} o
 * @param {string} o.id
 * @param {RegExp} o.labelVendor
 * @param {number} o.pctAddress           Prozent-Register
 * @param {number} o.customerPctRaw        Rohwert am Gerät vor DVhub (wird gelesen und gesichert)
 * @param {number} [o.enaAddress]          Schalter-Register (Solis)
 * @param {number} [o.customerEnaRaw]
 * @param {number} [o.enaOn]
 * @param {number} [o.releasePctRaw]       nur Profile mit releaseValue (Kostal): was beim Ende geschrieben wird
 * @param {string} [o.batteryActuator]     Akku-Steuerung über diesen Aktuator (controlWrite.gridSetpointW.emulate)
 * @param {object} [o.customerLimit]       { pctRaw, enaRaw?, upperPct } — eine wirkende Kundengrenze
 * @param {string} [o.batteryActuator]     Profil mit Akku-Steuerung über einen Registry-Aktuator
 *                                         (controlWrite.gridSetpointW.emulate = Name): Label „Anzeige, Abregelung, Akku“,
 *                                         Hilfe „Akku-Steuerung am Gerät ungeprüft (Beta)“, Netz-Sollwert an.
 */
export function registerZeroFeedInTests(o) {
  const { id } = o;
  const cfgOf = () => loadProfile(id).effectiveConfig;
  const image = (pctRaw = o.customerPctRaw, enaRaw = o.customerEnaRaw) => ({
    [o.pctAddress]: pctRaw, ...(o.enaAddress != null ? { [o.enaAddress]: enaRaw } : {}),
  });
  const backPctRaw = (pctRaw = o.customerPctRaw) => (o.releasePctRaw != null ? o.releasePctRaw : pctRaw);

  // Sperre setzen und bis zum Deckel-Einstieg takten (2 gesperrte Takte + 3 Export-Takte).
  async function capOn(cfg, img = image()) {
    const t = imageTransport(img);
    const rig = makeEvaluator(cfg, t);
    await rig.evaluator.applyDvVictronControl(false, { reason: 'negative_price_protection' });
    assert.deepEqual(t.writes, [], 'die Sperre selbst schreibt nichts');
    for (let i = 0; i < 3; i += 1) { feed(rig.state, { exportW: 3000 }); await rig.evaluator.zeroFeedInTick(); }
    assert.equal(rig.state.ctrl._zfi?.capActive, true, 'Deckel nach Export trotz Sperre');
    return { t, ...rig };
  }

  test(`${id}: Beta-Profil mit Abregelung über den Regler — kein readOnly, Label, Hilfetext`, () => {
    const raw = readShippedProfile(id);
    assert.equal(raw.readOnly, undefined);
    assert.equal(raw.beta, true);
    assert.match(raw.label, o.labelVendor);
    assert.ok(raw.label.length <= 64);
    if (o.batteryActuator) {
      assert.match(raw.label, /Anzeige, Abregelung, Akku/);
      assert.match(raw.help, /Akku-Steuerung am Gerät ungeprüft \(Beta\)/);
      assert.doesNotMatch(raw.help, /keine Akku-Steuerung/);
    } else {
      assert.match(raw.label, /Anzeige \+ Abregelung/);
      assert.match(raw.help, /keine Akku-Steuerung, am Gerät ungeprüft/);
    }
    assert.doesNotMatch(raw.help, /schreibt nichts/);
    assert.doesNotMatch(raw._doc.join(' '), /NUR LESEN/);
  });

  test(`${id}: Schreibziele nur der Prozent-Deckel; Regler mit Sichern/Zurückstellen, feste Grenze nicht zuständig`, () => {
    const cfg = cfgOf();
    assert.equal(cfg.writeSafety, undefined);
    const pts = ['controlWrite.wMaxLimPct', ...(o.enaAddress != null ? ['controlWrite.wMaxLimEna'] : [])];
    assert.deepEqual(writeTargets(cfg).sort(), [
      ...pts, 'dvControl.dontFeedExcessAcPv', 'dvControl.feedExcessDcPv', 'dvControl.zeroFeedIn',
      ...(o.batteryActuator ? ['controlWrite.gridSetpointW'] : []),
    ].sort());
    assert.equal(cfg.controlWrite.wMaxLimPct.address, o.pctAddress);
    if (o.enaAddress != null) assert.equal(cfg.controlWrite.wMaxLimEna.address, o.enaAddress);
    if (o.batteryActuator) {
      assert.equal(cfg.controlWrite.gridSetpointW.enabled, true);
      assert.equal(cfg.controlWrite.gridSetpointW.emulate, o.batteryActuator, 'Netz-Sollwert über den Registry-Aktuator');
    }
    for (const k of [...(o.batteryActuator ? [] : ['gridSetpointW']), 'chargeCurrentA', 'minSocPct', 'maxDischargeW']) assert.equal(cfg.controlWrite[k]?.enabled, false, k);
    assert.equal(cfg.dvControl.enabled, true);
    assert.equal(cfg.dvControl.zeroFeedIn.enabled, true);
    assert.equal(cfg.dvControl.zeroFeedIn.saveRestore, true);
    assert.deepEqual(cfg.dvControl.feedExcessDcPv.sequence, { 0: [], 1: [] });
    assert.equal(cfg.dvControl.negativePriceProtection.enabled, true);
    assert.equal(enforcementPath(cfg, 'modbus'), 'unsupported', 'die feste Einspeisegrenze fasst die Register nicht an');
  });

  test(`${id}: Draht — Sollwerte, Sperre und Zeitplan schreiben nichts (nur der Regler schreibt)`, async () => {
    assert.deepEqual(await evaluatorWrites(cfgOf()), []);
  });

  test(`${id}: Deckel sichert die Kundenwerte, regelt, und die Freigabe stellt genau sie zurück`, async () => {
    const cfg = cfgOf();
    const { t, state, evaluator } = await capOn(cfg);
    const pc = cfg.controlWrite.wMaxLimPct;
    const saved = state.ctrl._dvSeqSaved;
    if (o.releasePctRaw == null) assert.equal(saved['zfi:wMaxLimPct'], o.customerPctRaw, 'Kundenwert gesichert');
    else assert.equal(saved['zfi:wMaxLimPct'], null, 'flüchtiges Register: nichts gelesen');
    if (o.enaAddress != null) assert.equal(saved['zfi:wMaxLimEna'], o.customerEnaRaw);
    assert.equal(t.regs.get(o.pctAddress), rawOf(1, pc), 'Einstieg bei 1 %');
    if (o.enaAddress != null) assert.equal(t.regs.get(o.enaAddress), o.enaOn);

    // Bezug 1000 W → Regler fährt hoch; gleicher Takt ohne Abweichung schreibt nicht erneut.
    t.writes.length = 0;
    feed(state, { importW: 1000 });
    await evaluator.zeroFeedInTick();
    const upPct = state.ctrl._zfi.limitPct;
    assert.ok(upPct > 1, `Regler hoch (${upPct})`);
    assert.equal(t.regs.get(o.pctAddress), rawOf(upPct, pc));
    t.writes.length = 0;
    feed(state, { importW: 50 });
    await evaluator.zeroFeedInTick();
    assert.deepEqual(t.writes, [], 'ohne Änderung ab 1 % kein Write (Flash schonen)');

    await evaluator.applyDvVictronControl(true);
    feed(state, {});
    await evaluator.zeroFeedInTick();
    assert.equal(t.regs.get(o.pctAddress), backPctRaw(), 'Prozent zurück');
    if (o.enaAddress != null) assert.equal(t.regs.get(o.enaAddress), o.customerEnaRaw, 'Schalter zurück');
    assert.equal(state.ctrl._zfi.capActive, false);
    assert.equal(saved['zfi:wMaxLimPct'], undefined, 'Sicherung verbraucht');
    t.writes.length = 0;
    await evaluator.zeroFeedInTick();
    assert.deepEqual(t.writes, [], 'danach still');
  });

  test(`${id}: Neustart mitten im Deckel — ohne Sperre stellt DVhub die gesicherten Werte zurück`, async () => {
    const cfg = cfgOf();
    const first = await capOn(cfg);
    const savedCopy = JSON.parse(JSON.stringify(first.state.ctrl._dvSeqSaved));
    // Neuer Prozess: gleiche Register, Sicherung von der Platte, kein Laufzeitzustand.
    const t = imageTransport(Object.fromEntries(first.t.regs));
    const rig = makeEvaluator(cfg, t);
    rig.state.ctrl._dvSeqSaved = savedCopy;
    await rig.evaluator.applyDvVictronControl(true);
    feed(rig.state, {});
    await rig.evaluator.zeroFeedInTick();
    assert.equal(t.regs.get(o.pctAddress), backPctRaw());
    if (o.enaAddress != null) assert.equal(t.regs.get(o.enaAddress), o.customerEnaRaw);
    assert.equal(rig.state.ctrl._dvSeqSaved['zfi:wMaxLimPct'], undefined);
  });

  test(`${id}: Neustart mitten im Deckel bei weiter aktiver Sperre — der Regler übernimmt sofort wieder (Review 38981710 P2)`, async () => {
    const cfg = cfgOf();
    const first = await capOn(cfg);
    // Deckel steht tief (Export → 1 %), die Sicherung hält die Kundenwerte.
    for (let i = 0; i < 5; i += 1) { feed(first.state, { exportW: 3000 }); await first.evaluator.zeroFeedInTick(); }
    const savedCopy = JSON.parse(JSON.stringify(first.state.ctrl._dvSeqSaved));
    const t = imageTransport(Object.fromEntries(first.t.regs));
    const rig = makeEvaluator(cfg, t);
    rig.state.ctrl._dvSeqSaved = savedCopy;
    await rig.evaluator.applyDvVictronControl(false, { reason: 'negative_price_protection' });
    // Kein Export mehr (PV ist ja gedrosselt), Haus bezieht 2 kW: ohne Übernahme bliebe das Gerät tief stehen.
    for (let i = 0; i < 2; i += 1) { feed(rig.state, { importW: 2000 }); await rig.evaluator.zeroFeedInTick(); }
    assert.equal(rig.state.ctrl._zfi.capActive, true, 'Regler übernimmt nach dem Neustart sofort');
    assert.deepEqual(rig.state.ctrl._dvSeqSaved, savedCopy, 'Sicherung unverändert, nicht mit DVhubs Wert überschrieben');
    // Bezug → der Regler fährt hoch bis zur Obergrenze, begrenzt dann nichts mehr und stellt den Kundenwert zurück.
    for (let i = 0; i < 60; i += 1) { feed(rig.state, { importW: 2000 }); await rig.evaluator.zeroFeedInTick(); }
    assert.equal(rig.state.ctrl._zfi.capActive, false);
    assert.equal(t.regs.get(o.pctAddress), backPctRaw(), 'nicht mehr auf DVhubs tiefem Wert');
    assert.equal(rig.state.ctrl._dvSeqSaved['zfi:wMaxLimPct'], undefined);
  });

  test(`${id}: Sicherung eines anderen Geräts wird nie hierhin zurückgeschrieben (Codex 53531634 P1)`, async () => {
    const cfg = cfgOf();
    const first = await capOn(cfg);
    const savedCopy = JSON.parse(JSON.stringify(first.state.ctrl._dvSeqSaved));
    assert.ok(savedCopy['zfi:owner'], 'Sicherung trägt ihr Gerät');
    savedCopy['zfi:owner'] = JSON.stringify(['anderer-hersteller', '10.0.0.9:502:1', 3, null]);
    const t = imageTransport(Object.fromEntries(first.t.regs));
    const rig = makeEvaluator(cfg, t);
    rig.state.ctrl._dvSeqSaved = savedCopy;
    await rig.evaluator.applyDvVictronControl(true);
    feed(rig.state, {});
    await rig.evaluator.zeroFeedInTick();
    assert.deepEqual(t.writes, [], 'kein Write mit fremden Werten');
    assert.equal(rig.state.ctrl._dvSeqSaved['zfi:wMaxLimPct'], undefined, 'fremde Sicherung verworfen');
    assert.ok(rig.logs.some((l) => l.event === 'zero_feedin_saved_discarded'));
  });

  if (o.releasePctRaw == null) {
    test(`${id}: Kundengrenze 0 % (unter dem Regler-Minimum) bleibt unangetastet (Codex 53531634 P2)`, async () => {
      const cfg = cfgOf();
      const t = imageTransport(image(0, o.enaOn ?? o.customerEnaRaw));
      const { state, evaluator, logs } = makeEvaluator(cfg, t);
      await evaluator.applyDvVictronControl(false, { reason: 'negative_price_protection' });
      for (let i = 0; i < 6; i += 1) { feed(state, { soc: 98, exportW: 3000 }); await evaluator.zeroFeedInTick(); }
      assert.deepEqual(t.writes, []);
      assert.notEqual(state.ctrl._zfi?.capActive, true);
      assert.equal(t.regs.get(o.pctAddress), 0);
      assert.equal(state.ctrl._dvSeqSaved?.['zfi:wMaxLimPct'], undefined);
      assert.equal(logs.filter((l) => l.event === 'zero_feedin_customer_limit_below_min').length, 1, 'einmal melden');
    });
  }

  test(`${id}: Not-Halt stellt einmal zurück, danach keine Writes`, async () => {
    const cfg = cfgOf();
    const { t, state, evaluator } = await capOn(cfg);
    Object.assign(state.ctrl, { discretionaryWritesPaused: true, pausedAt: Date.now() });
    t.writes.length = 0;
    feed(state, { exportW: 3000 });
    await evaluator.zeroFeedInTick();
    assert.equal(t.regs.get(o.pctAddress), backPctRaw());
    assert.ok(t.writes.length >= 1);
    t.writes.length = 0;
    await evaluator.zeroFeedInTick();
    assert.deepEqual(t.writes, []);
  });

  if (readShippedProfile(id).identify?.requiredForWrites === true) {
    test(`${id}: Gerätekennung — nicht erkannt oder fremdes Gerät → der Regler schreibt nichts`, async () => {
      const cfg = cfgOf();
      // Nie erkannt: die Sperre greift nicht (Sequenz-Tor), der Regler bleibt aus.
      for (const device of [false, { supported: false }]) {
        const t = imageTransport(image());
        const { state, evaluator } = makeEvaluator(cfg, t, { device });
        await evaluator.applyDvVictronControl(false, { reason: 'negative_price_protection' });
        for (let i = 0; i < 4; i += 1) { feed(state, { exportW: 3000 }); await evaluator.zeroFeedInTick(); }
        assert.deepEqual(t.writes, [], JSON.stringify(device));
        assert.notEqual(state.ctrl._zfi?.capActive, true);
      }
      // Mitten im Deckel wechselt das Gerät (anderes Gerät an der Adresse, Kennung passt nicht mehr): der Regler
      // schreibt nichts mehr, weder Nachregeln noch Freigabe.
      for (const device of [undefined, { supported: false }, { endpointKey: 'anderes-geraet' }, { identifyKey: 'anderes-profil' }]) {
        const { t, state, evaluator } = await capOn(cfg);
        t.writes.length = 0;
        if (device) state.victron.device = { ...state.victron.device, ...device }; else delete state.victron.device;
        for (let i = 0; i < 3; i += 1) { feed(state, { importW: 1000 }); await evaluator.zeroFeedInTick(); }
        await evaluator.applyDvVictronControl(true, { reason: 'negative_price_protection' });
        feed(state, { importW: 1000 }); await evaluator.zeroFeedInTick();
        assert.deepEqual(t.writes, [], JSON.stringify(device ?? 'weg'));
      }
    });
  }

  if (o.releasePctRaw == null) {
    test(`${id}: Kundenwert nicht lesbar → kein Deckel, keine Writes`, async () => {
      const cfg = cfgOf();
      const t = imageTransport({});
      const { state, evaluator } = makeEvaluator(cfg, t);
      await evaluator.applyDvVictronControl(false, { reason: 'negative_price_protection' });
      for (let i = 0; i < 4; i += 1) { feed(state, { exportW: 3000 }); await evaluator.zeroFeedInTick(); }
      assert.deepEqual(t.writes, []);
      assert.notEqual(state.ctrl._zfi?.capActive, true);
    });
  }

  if (o.customerLimit) {
    test(`${id}: eine wirkende Kundengrenze bleibt die Obergrenze des Reglers und kommt zurück`, async () => {
      const cfg = cfgOf();
      const L = o.customerLimit;
      const { t, state, evaluator } = await capOn(cfg, image(L.pctRaw, L.enaRaw));
      for (let i = 0; i < 40; i += 1) { feed(state, { importW: 5000 }); await evaluator.zeroFeedInTick(); }
      assert.ok(state.ctrl._zfi.limitPct <= L.upperPct + 1e-9, `nie über ${L.upperPct} % (${state.ctrl._zfi.limitPct})`);
      // Review 38981710 P3: an der Kundengrenze ohne Export endet ein Export-Deckel (sonst Writes alle 5 min).
      assert.equal(state.ctrl._zfi.capActive, false, 'Export-Deckel an der Kundengrenze beendet');
      await evaluator.applyDvVictronControl(true);
      feed(state, {});
      await evaluator.zeroFeedInTick();
      assert.equal(t.regs.get(o.pctAddress), L.pctRaw);
      if (o.enaAddress != null) assert.equal(t.regs.get(o.enaAddress), L.enaRaw);
    });
  }
}
