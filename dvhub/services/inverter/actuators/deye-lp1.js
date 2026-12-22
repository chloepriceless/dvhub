// services/inverter/actuators/deye-lp1.js — Deye SUN-…LP1 (1-phasig): KEINE Akku-Steuerung.
//
// Für die 1-phasigen Deye-Hybride gibt es keine offizielle Registerkarte mit Steuerregistern. Das offizielle
// Protokoll V105 (Remote mode 1100–1121, siehe deye-hp3.js) gilt laut Titel und Gerätetypen nur für die 3-phasigen
// Geräte (LP3/HP3); die 1-phasige Karte (150–293) ist nur aus Community-Quellen bekannt (kellerza/sunsynk, evcc), das
// öffentlich verlinkte „Without Control“-PDF ist ein Solis-Dokument. Regel: unbelegte Register schreibt DVhub nicht.
// Der Aktuator ist angemeldet, damit ein Profil, das ihn nennt, eine klare Absage bekommt statt eines stillen Fehlers.

import { registerBatteryActuator } from '../battery-actuators.js';

export const DEYE_LP1_NO_SOURCE = 'deye_lp1_no_official_source';

export function createDeyeLp1Actuator(deps = {}) {
  const pushLog = typeof deps.pushLog === 'function' ? deps.pushLog : () => {};
  let logged = false;
  return {
    async applySetpoint(target) {
      if (!logged) {
        logged = true;
        pushLog('battery_actuator_entry_blocked', {
          actuator: 'deye-lp1', error: DEYE_LP1_NO_SOURCE, target,
          text: 'Deye LP1: keine offizielle Registerkarte für die Akku-Steuerung — DVhub steuert den Akku nicht.',
        }, 'warn');
      }
      return { ok: false, deferred: true, refused: true, error: DEYE_LP1_NO_SOURCE };
    },
    async tick() { return { ok: true, idle: true }; },
    async release() { return { ok: true, idle: true }; },
    status() { return { actuator: 'deye-lp1', owns: false, blocked: DEYE_LP1_NO_SOURCE }; },
  };
}

registerBatteryActuator('deye-lp1', createDeyeLp1Actuator);
