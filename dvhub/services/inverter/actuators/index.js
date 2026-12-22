// services/inverter/actuators/index.js — meldet alle Akku-Aktuatoren der Hersteller an (Vertrag:
// services/inverter/battery-actuators.js). Jede Datei hier ruft registerBatteryActuator(name, factory) auf; ein neuer
// Hersteller kommt mit genau einer Import-Zeile dazu (alphabetisch, damit parallele Zweige sauber zusammengehen).
import './alphaess-smile.js';
import './deye-hp3.js';
import './deye-lp1.js';
import './deye-lv.js';
import './goodwe-et.js';
import './growatt-sph.js';
import './huawei-sun2000.js';
import './kostal-plenticore.js';
import './sofar.js';
import './solaredge-storedge.js';
import './solax-g4.js';
import './solis.js';
