// test/settings-license-capacity.test.js
//
// T-LICENSE-KWP-GATING Increment 5: licenseCapacityMessage() — the license-
// section upgrade nudge. Covers both over-tier flavours (DECLARED via
// capacity_ok=false, MEASURED via plant_exceeds_license + grace/gate) and the
// no-op cases (no tier / not active / within tier).
//
// Loads public/settings.js in a VM sandbox and reads the DVhubSettingsLicense
// global (mirrors test/settings-pv-plants.test.js).

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

function loadLicenseHelpers() {
  const settingsPath = fileURLToPath(new URL('../public/settings.js', import.meta.url));
  const source = fs.readFileSync(settingsPath, 'utf8');
  const sandbox = {
    console,
    globalThis: {},
    window: {
      DVhubCommon: { escapeHtml: (v) => String(v ?? '') },
      addEventListener() {},
      setTimeout() {}
    }
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(source, sandbox, { filename: path.basename(settingsPath) });
  return sandbox.DVhubSettingsLicense;
}

const { licenseCapacityMessage } = loadLicenseHelpers();

test('capacity message: null when not active', () => {
  assert.equal(licenseCapacityMessage({ status: 'none', max_kwp: 50 }), null);
  assert.equal(licenseCapacityMessage(null), null);
});

test('capacity message: null for no tier (max_kwp null = Community/Pro L/Legacy)', () => {
  assert.equal(licenseCapacityMessage({ status: 'active', max_kwp: null, capacity_ok: true }), null);
});

test('capacity message: null when everything fits (capacity_ok true, no measured flag)', () => {
  assert.equal(licenseCapacityMessage({ status: 'active', max_kwp: 50, system_kwp: 40, capacity_ok: true }), null);
});

test('capacity message: DECLARED over-tier (capacity_ok false) → immediate-deactivation nudge', () => {
  const msg = licenseCapacityMessage({ status: 'active', max_kwp: 50, system_kwp: 80, capacity_ok: false });
  assert.match(msg, /80 kWp/);
  assert.match(msg, /50 kWp/);
  assert.match(msg, /deaktiviert/i);
  assert.match(msg, /upgrad/i);
});

test('capacity message: MEASURED over-tier within grace → upgrade nudge with grace date', () => {
  const msg = licenseCapacityMessage({
    status: 'active', max_kwp: 50, capacity_ok: true,
    plant_exceeds_license: true, plant_gate_active: false,
    observed_peak_w: 90000, plant_exceeds_grace_until: '2026-07-20T10:00:00.000Z'
  });
  assert.match(msg, /90 kW/);          // 90000 W → 90 kW
  assert.match(msg, /50 kWp/);
  assert.match(msg, /2026-07-20/);     // grace date shown
  assert.match(msg, /Kulanzfrist/i);
});

test('capacity message: MEASURED over-tier after grace (gate active) → deactivated', () => {
  const msg = licenseCapacityMessage({
    status: 'active', max_kwp: 50, capacity_ok: true,
    plant_exceeds_license: true, plant_gate_active: true,
    observed_peak_w: 90000, plant_exceeds_grace_until: '2026-07-01T10:00:00.000Z'
  });
  assert.match(msg, /abgelaufen/i);
  assert.match(msg, /deaktiviert/i);
});

// 2026-10-15: Passt der gemessene Peak nicht zur eingetragenen kWp, nennt der
// Hinweis beide Ursachen — falsche PV-Zuordnung oder zu niedrige kWp — statt
// nur „mehr als Ihr Tarif“. Die Kulanzfrist steht weiter drin.
test('capacity message: MEASURED + unplausibel → Zuordnung prüfen oder kWp zu niedrig, mit Frist', () => {
  const msg = licenseCapacityMessage({
    status: 'active', max_kwp: 40, system_kwp: 36, capacity_ok: true,
    plant_exceeds_license: true, plant_gate_active: false, observed_peak_w: 52400,
    plant_exceeds_grace_until: '2026-10-29T10:00:00.000Z', pv_peak_implausible: true
  });
  assert.equal(msg,
    'Gemessen werden bis 52.4 kW PV, eingetragen sind 36 kWp — das passt nicht zusammen. '
    + 'Meist ist die PV-Messung falsch zugeordnet (z. B. doppelt gezählt): bitte die PV-Werte im Herstellerprofil prüfen. '
    + 'Stimmt die Messung, ist die eingetragene Leistung zu niedrig, und Ihr Tarif (40 kWp) reicht nicht. '
    + 'Ohne Korrektur werden Pro-Funktionen nach der Kulanzfrist (bis 2026-10-29) deaktiviert.');
});

test('capacity message: unplausibel und Frist abgelaufen → deaktiviert-Hinweis mit Zuordnung', () => {
  const msg = licenseCapacityMessage({
    status: 'active', max_kwp: 40, system_kwp: 36, capacity_ok: true,
    plant_exceeds_license: true, plant_gate_active: true, observed_peak_w: 52400, pv_peak_implausible: true
  });
  assert.match(msg, /passt nicht zusammen/);
  assert.match(msg, /Kulanzfrist ist abgelaufen, Pro-Funktionen sind deaktiviert/);
});

// Strix L-0001/L-0002/L-0005 (30.10.2026): Bindungsprobleme und eine zu lange
// nicht geprüfte Lizenz bekommen einen klaren Hinweis statt still „unbegrenzt“.
test('binding message: Slot belegt, andere Box, ungebunden mit Fehler, offline ungeprüft', () => {
  const { licenseBindingMessage } = loadLicenseHelpers();
  assert.equal(licenseBindingMessage({ status: 'none' }), null);
  assert.equal(licenseBindingMessage({ status: 'active', binding: { state: 'bound' } }), null);
  assert.match(licenseBindingMessage({ status: 'active', binding: { state: 'blocked', block: 'machine_slot_taken' } }), /andere[nr]? Box/);
  assert.match(licenseBindingMessage({ status: 'active', binding: { state: 'blocked', block: 'bound_to_other_box' } }), /An diese Box binden/);
  const unbound = licenseBindingMessage({ status: 'active', binding: { state: 'unbound', error: 'upstream_keygen' } });
  assert.match(unbound, /nicht an die Lizenz gebunden/);
  assert.match(unbound, /upstream_keygen/);
  assert.equal(licenseBindingMessage({ status: 'active', binding: { state: 'unbound', error: null } }), null, 'ohne Fehler kein Lärm');
  assert.match(licenseBindingMessage({ status: 'active', effective_status: 'unverified_offline', binding: { state: 'unbound' } }), /14 Tage/);
});

test('Bindungs-Toast: andere Box nur mit Nachweis, Neuversuch nur ohne Sperre', () => {
  const { licenseBindErrorText } = loadLicenseHelpers();
  assert.match(licenseBindErrorText({ error: 'machine_slot_taken', boundToOtherBox: true, blocked: true }), /andere[nr]? Box/);
  assert.match(licenseBindErrorText({ error: 'machine_slot_taken', boundToOtherBox: false, blocked: false }), /nächsten Prüfung erneut/);
  const blocked = licenseBindErrorText({ error: 'machine_slot_taken', boundToOtherBox: false, blocked: true });
  assert.doesNotMatch(blocked, /nächsten Prüfung/);
  assert.match(blocked, /An diese Box binden/);
  assert.equal(licenseBindErrorText({ error: 'server_error' }), null);
});

// Christin 29.11.2026: Ist Pro nur wegen der Größe gesperrt, gehen Fernsupport und Updates weiter.
test('capacity message: sagt nur bei gültiger Lizenz und gesperrtem Pro, dass Fernsupport möglich bleibt', () => {
  const SUPPORT = /Fernsupport und Updates über das Installateurs-Portal/;
  const declared = { status: 'active', max_kwp: 24, system_kwp: 25.2, capacity_ok: false };
  const gated = { status: 'active', max_kwp: 24, system_kwp: 24, capacity_ok: true, plant_exceeds_license: true, observed_peak_w: 30000, plant_gate_active: true };
  for (const state of [declared, gated, { ...gated, pv_peak_implausible: true }]) {
    assert.match(licenseCapacityMessage({ ...state, support_eligible: true }), SUPPORT);
    assert.doesNotMatch(licenseCapacityMessage({ ...state, support_eligible: false }), SUPPORT, 'z. B. Lizenz an anderer Box');
    assert.doesNotMatch(licenseCapacityMessage(state), SUPPORT);
  }
  const grace = { ...gated, plant_gate_active: false, support_eligible: true };
  assert.doesNotMatch(licenseCapacityMessage(grace), SUPPORT, 'in der Frist ist Pro noch an');
});
