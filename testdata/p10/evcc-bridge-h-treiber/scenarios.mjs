// Erzeugt die Szenarien der H-Aufnahme (P10 evcc-Brücke) → scenarios.json
import fs from 'node:fs';
const T0 = Date.parse('2026-09-22T10:00:00Z');
const Q = 15 * 60_000;
const sol = (factors, extra = {}) => ({
  generatedAt: '2026-09-22T09:58:00Z', slotMinutes: 15,
  rows: factors.map((f, i) => ({ ts_utc: new Date(T0 + i * Q).toISOString(), evChargeFactor: f, evSocPct: 40 + i, ...(extra[i] || {}) })),
});
const opt = (o = {}) => ({ eosOptimizeEv: true, evEvccControl: true, evEvccLoadpoint: 1, evMaxChargeW: 11000, evPhases: 3, ...o });
const evccCfg = (o = {}) => ({ evcc: { url: 'http://127.0.0.1:31050' }, optimizer: opt(o) });
const lp = (id = 1, o = {}) => ({ id, mode: 'pv', connected: true, charging: false, phasesConfigured: 3, phasesActive: 3, phases1p3p: false, maxCurrentA: 16, minCurrentA: 6, ...o });
const boxCfg = (type, o = {}, extra = {}) => ({ wallbox: { type, [type]: { host: '127.0.0.1', url: 'http://127.0.0.1:31051' } }, optimizer: opt(o), ...extra });
const evcc = (o = {}) => ({ clock: T0 + 60_000, cfg: evccCfg(o.opt), solution: o.solution ?? sol([0.5, 0, 1, 1]), loadpoints: o.lps ?? [lp(1)], ...(o.init || {}) });
const direct = (type, o = {}) => ({
  clock: T0 + 60_000, cfg: boxCfg(type, o.opt, o.cfgExtra), solution: o.solution ?? sol([0.5, 0, 1, 1]), loadpoints: [],
  boxes: { [type]: { caps: o.caps || [], state: { connected: true, charging: false, currentA: null, powerW: 0, limitA: null } } }, ...(o.init || {}),
});
const tick = (o = {}) => ({ call: 'tick', ...o });
const S = [];
const add = (name, init, steps) => S.push({ name, init, steps });

add('plan_evcc_laden_stopp_laden', evcc(), [tick(), { advance: Q }, tick(), { advance: Q }, tick(), tick({ force: true })]);
add('plan_evcc_unveraendert_modus_korrektur', evcc(), [tick(), tick(), { lp: { 1: { mode: 'pv' } } }, tick(), { call: 'apply' }]);
add('plan_evcc_schreibfehler', evcc({ init: { fail: { setMode: [{ ok: false, error: 'HTTP 500' }] } } }), [tick(), tick(), { call: 'getOverride' }]);
add('plan_rueckfall_letzter_plan', evcc(), [tick(), { set: { solution: null } }, { advance: 5 * 60_000 }, tick(), { advance: 2 * 3600_000 }, tick()]);
add('plan_ohne_ev_werte', evcc({ solution: sol([null, null]) }), [tick(), { set: { solution: sol([0.5]) } }, tick(), { set: { solution: sol([null]) } }, tick()]);
add('plan_ohm_grenze', evcc({ solution: sol([1, 1], { 0: { evLimitW: 2000 }, 1: { evLimitW: 6000 } }) }), [tick(), { advance: Q }, tick()]);
add('direkt_aus_dann_an_dann_aus', direct('goe', { opt: { eosOptimizeEv: false } }), [
  tick(), { set: { cfg: boxCfg('goe') } }, tick(), { set: { cfg: boxCfg('goe', { eosOptimizeEv: false }) } }, tick(), tick()]);
add('direkt_stopmode_pv_release', direct('goe', { opt: { evStopMode: 'pv' }, solution: sol([0, 0.5]) }), [tick(), { advance: Q }, tick(), { advance: Q }, tick()]);
add('grenze_evcc_erst_senken_dann_anheben', evcc({ solution: sol([1, 1, 1, 1]) }), [
  tick(), { set: { gridCapW: 6900 } }, { call: 'limitsChanged' }, { call: 'gridCapBoundW' }, { set: { gridCapW: 4000 } }, { call: 'limitsChanged' }, { call: 'gridCapBoundW' },
  { set: { gridCapW: 8000 } }, { advance: 10_000 }, tick(), { call: 'gridCapBoundW' }, { advance: 61_000 }, tick(), { call: 'gridCapBoundW' }, { set: { gridCapW: null } }, tick()]);
add('grenze_direkt_ohne_limit_api', direct('goe', { opt: { eosOptimizeEv: false } }), [
  tick(), { set: { gridCapW: 6900 } }, tick(), { call: 'gridCapBoundW' }, { set: { gridCapW: 5000 } }, { call: 'limitsChanged' }, { call: 'gridCapBoundW' },
  { set: { gridCapW: 3000 } }, { call: 'limitsChanged' }, { set: { gridCapW: null } }, { advance: 61_000 }, tick(), { call: 'chargerSteerable' }]);
add('grenze_direkt_nur_begrenzen', direct('keba', { opt: { eosOptimizeEv: false }, caps: ['limit', 'unlimit', 'limitState', 'dvhubState'] }), [
  tick(), { set: { gridCapW: 6900 } }, tick(), { call: 'gridCapBoundW' }, { set: { gridCapW: 9000 } }, { advance: 30_000 }, tick(), { advance: 31_000 }, tick(),
  { set: { gridCapW: null } }, tick(), tick()]);
add('grenze_unbekannt_nach_start', evcc({ init: { limitsKnown: false } }), [tick(), { call: 'limitsChanged' }, { set: { limitsKnown: true } }, tick()]);
add('grenze_wiederholstaffel_direkt', direct('goe', { opt: { eosOptimizeEv: false } }), [
  { box: { goe: { charging: true, currentA: 16, powerW: 11000 } } },
  { set: { gridCapW: 6900, fail: { charge: [{ ok: false, error: 'timeout' }, { ok: false, error: 'timeout' }, { ok: false, error: 'timeout' }] } } },
  { call: 'limitsChanged' }, { advance: 2_000 }, { call: 'limitsChanged' }, { advance: 4_000 }, { call: 'limitsChanged' }, { advance: 10_000 }, { call: 'limitsChanged' },
  { advance: 30_000 }, { call: 'limitsChanged' }, { call: 'gridCapBoundW' }]);
add('grenze_evcc_anderer_ladepunkt', evcc({ lps: [lp(1), lp(2, { mode: 'now', charging: true })], init: { fail: { setMaxCurrent: [{ ok: false, error: 'HTTP 502' }] } } }), [
  tick(), { set: { deviceCaps: { 'wallbox:evcc:2': 4140 } } }, { call: 'limitsChanged' }, { advance: 6_000 }, { call: 'limitsChanged' }, tick(),
  { set: { deviceCaps: { 'wallbox:evcc:2': 2000 } } }, tick(), { call: 'hasPendingRestore' }, { set: { deviceCaps: {} } }, tick(), { call: 'hasPendingRestore' }]);
add('override_evcc_laden_und_ende', evcc({ opt: { eosOptimizeEv: false } }), [
  { call: 'setOverride', args: { powerW: 7000 } }, tick(), { call: 'getOverride' }, { call: 'clearOverride' }, tick()]);
add('override_bis_ablauf', evcc({ opt: { eosOptimizeEv: false } }), [
  { call: 'setOverride', args: { powerW: 3000, untilMs: T0 + 60_000 + 30 * 60_000 } }, { advance: 31 * 60_000 }, tick(), tick()]);
add('override_abstecken', direct('goe', { opt: { eosOptimizeEv: false } }), [
  { call: 'setOverride', args: { powerW: 11000 } }, tick(), { box: { goe: { connected: false } } }, tick(), tick()]);
add('override_stopp_gegen_plan', evcc({ solution: sol([1, 1]) }), [
  tick(), { call: 'setOverride', args: { kind: 'stop' } }, tick(), { lp: { 1: { mode: 'now' } } }, tick(), { call: 'clearOverride' }, tick()]);
add('override_pruefung', evcc(), [
  { call: 'setOverride', args: { powerW: 0 } }, { call: 'setOverride', args: { kind: 'boost', powerW: 1000 } },
  { call: 'setOverride', args: { powerW: 1000, untilMs: T0 } }, { call: 'setOverride', args: { powerW: 1000, untilMs: T0 + 49 * 3600_000 } },
  { call: 'setOverride', args: { powerW: 99000 } }, { call: 'clearOverride' }]);
add('override_mit_grenze', evcc({ opt: { eosOptimizeEv: false } }), [
  { set: { gridCapW: 3000 } }, { call: 'setOverride', args: { powerW: 7000 } }, tick(), { set: { gridCapW: 5000 } }, { advance: 61_000 }, tick(), { call: 'clearOverride' }]);
add('override_direkt_ende_release', direct('goe', { opt: { eosOptimizeEv: false } }), [
  { call: 'setOverride', args: { powerW: 5000 } }, tick(), { call: 'clearOverride' }, tick()]);
add('max_ladestand_stopp_halten_frei', evcc({ solution: sol([1, 1, 1, 1]) }), [
  tick(), { set: { maxStop: { maxSocPct: 80, socPct: 80 } } }, tick(), { set: { maxStop: { maxSocPct: 80, socPct: 79.5 } } }, tick(),
  { set: { maxStop: { maxSocPct: 80, socPct: 78 } } }, tick(), { set: { maxStop: { maxSocPct: 85, socPct: 84.5 } } }, tick()]);
add('phasen_einphasig_und_zurueck', evcc({ solution: sol([0.25, 1, 0, 0]), lps: [lp(1, { phases1p3p: true, phasesConfigured: 0 })], init: { polledAt: T0 } }), [
  tick(), { advance: Q }, { set: { polledAt: T0 + Q + 30_000 } }, tick(), { advance: Q }, { set: { polledAt: T0 + 2 * Q + 30_000 } }, tick(),
  { advance: 2 * 60_000 }, { set: { polledAt: T0 + 2 * Q + 150_000 } }, tick(), { call: 'gridCapBoundW' }]);
add('phasen_von_aussen', evcc({ solution: sol([0.25, 0.25, 0.25, 0.25]), lps: [lp(1, { phases1p3p: true, phasesConfigured: 0 })], init: { polledAt: T0 } }), [
  tick(), { lp: { 1: { phasesConfigured: 3 } } }, { advance: 70_000 }, { set: { polledAt: T0 + 130_000 } }, tick(), { advance: 10_000 }, { set: { polledAt: T0 + 140_000 } }, tick(),
  tick(), { lp: { 1: { connected: false } } }, tick()]);
add('nothalt_evcc_laedt', evcc({ solution: sol([1, 1]) }), [tick(), { set: { paused: true } }, { call: 'emergencyStop' }, tick(), { call: 'emergencyStop' }]);
add('nothalt_direkt_nur_begrenzt', direct('goe', { opt: { eosOptimizeEv: false }, caps: ['dvhubState'] }), [
  { set: { gridCapW: 6900 } }, tick(), { box: { goe: { charging: true } } }, { set: { paused: true } }, { call: 'emergencyStop' }, tick()]);
add('nothalt_direkt_selbst_gestartet', direct('goe', { caps: ['dvhubState'], solution: sol([1, 1]) }), [
  tick(), { set: { paused: true } }, { call: 'emergencyStop' }, { set: { paused: false } }, tick()]);
add('nothalt_nur_begrenzen_keba', direct('keba', { opt: { eosOptimizeEv: false }, caps: ['limit', 'unlimit', 'limitState', 'dvhubState'] }), [
  { set: { gridCapW: 6900 } }, tick(), { set: { paused: true } }, { call: 'emergencyStop' }, { call: 'emergencyStop' }]);
add('nothalt_nichts_gesteuert', evcc({ opt: { eosOptimizeEv: false } }), [{ call: 'emergencyStop' }]);
add('nothalt_evcc_grenze_aus_rueckkehr', evcc({ opt: { eosOptimizeEv: false }, lps: [lp(1), lp(2, { mode: 'minpv' })] }), [
  { set: { deviceCaps: { 'wallbox:evcc:2': 2000 } } }, tick(), { set: { paused: true } }, { call: 'emergencyStop' }]);
add('hand_direkt_mit_grenze', direct('goe', { opt: { eosOptimizeEv: false } }), [
  { set: { gridCapW: 6900 } }, { call: 'manualMode', mode: 'now' }, { call: 'manualMode', mode: 'pv' }, { call: 'manualMode', mode: 'off' },
  { set: { gridCapW: 3000 } }, { call: 'manualMode', mode: 'now' }, { call: 'manualMode', mode: 'pv' }, tick(), { set: { gridCapW: null } }, { call: 'manualMode', mode: 'now' }]);
add('hand_direkt_limit_api', direct('keba', { opt: { eosOptimizeEv: false }, caps: ['limit', 'unlimit', 'limitState'] }), [
  { set: { gridCapW: 6900 } }, { call: 'manualMode', mode: 'now' }, { call: 'manualMode', mode: 'pv' }, { set: { paused: true } }, { call: 'manualMode', mode: 'now' }]);
add('hand_evcc_mit_grenze', evcc({ opt: { eosOptimizeEv: false } }), [
  { call: 'manualMode', mode: 'now' }, { set: { gridCapW: 6900 } }, tick(), { call: 'manualMode', mode: 'now', loadpoint: 1 },
  { set: { gridCapW: 3000 } }, { call: 'manualMode', mode: 'now' }, { call: 'manualMode', mode: 'off' }, { set: { limitsKnown: false } }, { call: 'manualMode', mode: 'pv' }]);
add('neustart_mit_eigentum_und_override', direct('goe', {
  opt: { eosOptimizeEv: false },
  init: {
    owned: [{ charger: 'goe', loadpoint: 1, identity: 'goe|url=http://127.0.0.1:31051|host=127.0.0.1', cmd: 'charge', currentA: 10, confirmed: true, gridCap: true, dvhubStarted: false }],
    override: null, gridCapW: 6900,
  },
}), [tick(), { set: { gridCapW: null } }, tick()]);
add('neustart_override_gespeichert', evcc({ opt: { eosOptimizeEv: false }, init: { override: { kind: 'charge', powerW: 4140, requestedW: 4140, startedAt: '2026-09-22T09:00:00.000Z', until: null, seenConnected: true } } }), [
  tick(), { lp: { 1: { connected: false } } }, tick()]);
add('pro_aus_direkt_grenze', direct('goe', { init: { pro: false } }), [tick(), { set: { gridCapW: 6900 } }, tick(), { set: { gridCapW: null } }, tick()]);
add('wallbox_gewechselt', direct('goe', { solution: sol([1, 1]) }), [
  tick(), { set: { cfg: { ...boxCfg('goe'), wallbox: { type: 'keba', goe: { host: '127.0.0.1', url: 'http://127.0.0.1:31051' }, keba: { host: '127.0.0.2' } } }, boxes: { goe: { caps: [] }, keba: { caps: [] } } } },
  tick(), tick()]);
add('einphasig_gesperrt', evcc({ opt: { evPhases: 1, evMinCurrentA: 21 }, solution: sol([1, 1]) }), [tick(), tick()]);
add('nothalt_takt_pausiert', evcc(), [tick(), { set: { paused: true } }, tick(), { call: 'limitsChanged' }, { call: 'manualMode', mode: 'now' }, { set: { paused: false } }, tick()]);
add('victron_gesperrt', direct('victron', { cfgExtra: { manufacturer: 'sungrow', victron: { host: '127.0.0.1' } } }), [
  { call: 'setOverride', args: { powerW: 5000 } }, { call: 'setOverride', args: { kind: 'stop' } }, tick(), { call: 'emergencyStop' }]);

// Not-Halt bei einer Ladung, die DVhub NICHT (mehr) gestartet hat (P10 Runde 10): nichts senden.
const goeIdle = { caps: ['dvhubState'], state: { connected: true, charging: false, currentA: null, powerW: 0, limitA: null } };
add('nothalt_evcc_hand_laedt', evcc({ opt: { eosOptimizeEv: false }, lps: [lp(1, { mode: 'now', charging: true })] }), [
  tick(), { set: { paused: true } }, { call: 'emergencyStop' }]);
add('nothalt_direkt_hand_laedt', direct('goe', { opt: { eosOptimizeEv: false }, caps: ['dvhubState'],
  init: { boxes: { goe: { caps: ['dvhubState'], state: { connected: true, charging: true, currentA: 16, powerW: 11040, limitA: null } } } } }), [
  tick(), { set: { paused: true } }, { call: 'emergencyStop' }]);
add('nothalt_evcc_kunde_uebernimmt', evcc({ solution: sol([1, 1]) }), [
  tick(), { lp: { 1: { mode: 'pv' } } }, { set: { paused: true } }, { call: 'emergencyStop' }]);
add('nothalt_direkt_kunde_stoppt', direct('goe', { caps: ['dvhubState'], solution: sol([1, 1]) }), [
  tick(), { set: { boxes: { goe: goeIdle } } }, { set: { paused: true } }, { call: 'emergencyStop' }]);
add('nothalt_evcc_hand_ueber_dvhub', evcc({ opt: { eosOptimizeEv: false } }), [
  { call: 'manualMode', mode: 'now' }, { set: { paused: true } }, { call: 'emergencyStop' }, { call: 'tick' }]);

fs.writeFileSync(process.argv[2], JSON.stringify(S, null, 1) + '\n');
console.log(`${S.length} Szenarien`);
