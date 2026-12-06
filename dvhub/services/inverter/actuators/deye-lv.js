// services/inverter/actuators/deye-lv.js — Akku-Steuerung Deye SUN-…SG04LP3 (Niedervolt, 3-phasig) über den Remote mode
// des offiziellen Deye-Protokolls (Beta, am Gerät ungeprüft).
//
// Quelle: Deye „MODBUS RTU 三相储能通信规约“ V105 (2025-01-13). Das Protokoll gilt für alle 3-phasigen Hybride:
//   0        Gerätetyp 0x0500 = „低压三相储能机 phase3 hybird“ (Niedervolt, 3-phasig), 0x0600/0x0601 = Hochvolt (S. 3)
//   1100 ff. Remote mode — dieselben Register, Bereiche und Einheiten wie beim HP3, ohne Einschränkung auf HV (S. 40–41)
//   1109     Akku-Leistung in 0,1 % der Nennleistung (20/21 in 0,1 W, S. 4) — skaliert damit nicht mit LV/HV
// Ablauf, Reihenfolge, Watchdog, Rücklesen und Freigabe sind deshalb genau der HP3-Treiber (deye-hp3.js); nur der
// zulässige Gerätetyp ist ein anderer. Ein HV-Gerät am LP3-Profil (und umgekehrt) bekommt keinen einzigen Write.
import { registerBatteryActuator } from '../battery-actuators.js';
import { createBatteryActuator } from './battery-core.js';
import { createDeyeRemoteDriver } from './deye-hp3.js';

// 0x0005 = dieselbe Kennung mit vertauschten Bytes (manche Firmware; Plexlog-Treiber führt sie als …_LE).
export const DEYE_LV_TYPES = Object.freeze([0x0500, 0x0005]);
export const DEYE_LV_DRIVER = createDeyeRemoteDriver({ acceptTypes: DEYE_LV_TYPES, label: 'Deye LP3' });

export function createDeyeLvActuator(deps) {
  return createBatteryActuator({ name: 'deye-lv', deps, driver: DEYE_LV_DRIVER });
}

registerBatteryActuator('deye-lv', createDeyeLvActuator);
