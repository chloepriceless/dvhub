// services/optimizer/plan-age.js — wie lange ein EOS-Plan nach einem Neustart noch gilt (29.11.2026).
//
// Für den gemerkten EOS-Plan gilt optimizer.eosPlanKeepHours ab dem letzten erfolgreichen Abruf. Die abgelegten
// Plan-Regeln (rule-store.js) kannten keine solche Grenze: Nach einem Neustart galten sie, solange ihr Slot lief
// (nachgestellt: 40 h alt). Darum trägt jede EOS-Regel planAt — den Zeitpunkt, zu dem ihr Plan zuletzt gültig war
// (letzter erfolgreicher Abruf, bei einem behaltenen Plan dessen alter Zeitpunkt). Die Speicherzeit der Datei taugt
// dafür nicht: auch Regeln aus einem behaltenen Plan und jedes An-/Abschalten eines Slots schreiben sie neu.
//
// Regeln aus der Ablage (und solche, die aus dem gemerkten Plan der Datei neu gebaut wurden) tragen zusätzlich
// _stored: Alter beim Einlesen und monotone Uhr. schedule-eval prüft sie je Takt, denn ohne Preise ersetzt kein
// Optimizer-Lauf die Regeln. Regeln aus einem frischen Plan dieses Prozesses tragen _stored nicht und laufen
// unverändert — auch mit eosPlanKeepHours 0 oder kürzer als der Lauf-Takt.
//
// Falsche Uhrzeit: Das Alter ist das größere aus Wanduhr und „Alter beim Einlesen + monotone Zeit seitdem“; eine
// zurückgestellte Uhr verlängert also nichts. Liegt planAt in der Zukunft (Board ohne Hardware-Uhr vor dem
// Zeitabgleich), ist das Alter nicht nachweisbar: die Regel ruht, bis die Uhr stimmt, und verfällt spätestens nach
// der Haltedauer.

import { monoNow } from '../mono-clock.js';

/** Kleine Uhrkorrekturen (NTP) sind kein Zukunftszeitstempel. */
export const PLAN_FUTURE_TOLERANCE_MS = 5 * 60_000;

/** Wie lange ein gemerkter EOS-Plan weitergefahren wird (Standard 12 h = Regel-Horizont, 0 = aus). */
export function eosPlanKeepMs(cfg) {
  const h = Number(cfg?.optimizer?.eosPlanKeepHours);
  return (Number.isFinite(h) && h >= 0 ? h : 12) * 3_600_000;
}

/** Marke beim Einlesen aus einer Datei: Alter jetzt (nie negativ) und monotone Uhr. */
export function storedPlanMark(planAt, nowMs = Date.now(), monoMs = monoNow()) {
  return { ageMs: Number.isFinite(planAt) ? Math.max(0, nowMs - planAt) : 0, mono: monoMs };
}

/**
 * Darf ein Plan aus einer Datei noch gelten?
 * @returns {'ok'|'future'|'expired'|'unknown'} future = ruht (Uhr steht vor planAt), expired/unknown = gilt nicht mehr
 */
export function storedPlanState(planAt, mark, keepMs, nowMs = Date.now(), monoMs = monoNow()) {
  if (!Number.isFinite(planAt)) return 'unknown';
  if (!(keepMs > 0)) return 'expired';
  const wallAge = nowMs - planAt;
  const monoAge = mark ? mark.ageMs + (monoMs - mark.mono) : 0;
  if (Math.max(wallAge, monoAge) > keepMs) return 'expired';
  return wallAge < -PLAN_FUTURE_TOLERANCE_MS ? 'future' : 'ok';
}

/** Dasselbe für eine Plan-Regel; ohne _stored (frischer Plan, eingebauter Planer, Regel von Hand) immer 'ok'. */
export function planRuleAgeState(rule, keepMs, nowMs = Date.now(), monoMs = monoNow()) {
  return rule?._stored ? storedPlanState(rule.planAt, rule._stored, keepMs, nowMs, monoMs) : 'ok';
}
