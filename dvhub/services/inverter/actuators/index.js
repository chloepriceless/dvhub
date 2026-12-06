// services/inverter/actuators/index.js — meldet alle Akku-Aktuatoren der Hersteller an (Vertrag:
// services/inverter/battery-actuators.js). Jede Datei hier ruft registerBatteryActuator(name, factory) auf; ein neuer
// Hersteller kommt mit genau einer Import-Zeile dazu (alphabetisch, damit parallele Zweige sauber zusammengehen).
import './alphaess-smile.js';
import './goodwe-et.js';
import './sofar.js';
import './solis.js';
