// services/pv-plants.js — PV-Anlagen für Marktprämie, §51, Lizenz, LUOX, EEBUS usw. (M34).
//
// Ohne userEnergyPricing.pvPlantSet gilt die Liste pvPlants genau wie bisher.
//
// Mit pvPlantSet gelten in dieser Version nur dessen `plants`: entweder EINE mit „Meine Anlage“ verknüpfte
// Anlage (kwpSource 'plant', Größe aus plantSizeKwp) oder feste Anlagen. pvPlants bleibt dabei, wie es war, und
// zählt nie zusätzlich. Versionen vor M34 kennen pvPlantSet nicht, behalten es beim Speichern aber und rechnen
// weiter mit pvPlants. Ein Rückweg ändert dort weder LUOX noch EEBUS, Einspeisedeckel oder Lizenz.
//   { v: 1, legacy: [Kopie von pvPlants], plants: [...], lastSizeKwp, lastBaseKwp }
// Weicht pvPlants von `legacy` ab (dort geändert, API), gilt bis zur Antwort des Kunden die Liste.
// DVhub überschreibt keinen der beiden Stände.

import { cleanKwp } from './license/kwp-tier.js';
import { plantBaseKwp, plantSizeKwp } from './forecast/effective-pv.js';

export const PV_PLANT_SET_VERSION = 1;

const isPlainObject = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
const isIsoDateOnly = (v) => typeof v === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(v);
const positiveKwp = (v) => (typeof v === 'number' && Number.isFinite(v) && v > 0 ? cleanKwp(v) : null);

/** Ein Tag, den es gibt (kein 2024-02-31). */
function isCalendarDate(v) {
  if (!isIsoDateOnly(v)) return false;
  const d = new Date(`${v}T00:00:00Z`);
  return !Number.isNaN(d.getTime()) && d.toISOString().slice(0, 10) === v;
}

function sanitizePlantExtras(entry, prefix, warnings) {
  // Phase 07 D-A2 + REVIEWS H7: optional pvPlants[] forecast fields
  //   tiltDeg, azimuthDeg — geometry (native pvnode convention: azimuth 0=N, 180=S)
  //   skyObstructionConfig → pvnode sky_obstruction_config (horizon profile)
  //   shadingConfig        → pvnode shading_config (inter-row / tracker shading)
  // These two string fields are separate pvnode API params; do NOT merge them.
  let tiltDeg;
  const tiltDegRaw = entry.tiltDeg;
  if (tiltDegRaw != null && tiltDegRaw !== '') {
    const v = Number(tiltDegRaw);
    if (Number.isFinite(v) && v >= 0 && v <= 90) {
      tiltDeg = v;
    } else {
      warnings.push(`${prefix}: tiltDeg must be 0..90 degrees`);
    }
  }

  let azimuthDeg;
  const azimuthDegRaw = entry.azimuthDeg;
  if (azimuthDegRaw != null && azimuthDegRaw !== '') {
    const v = Number(azimuthDegRaw);
    if (Number.isFinite(v) && v >= 0 && v <= 360) {
      azimuthDeg = v;
    } else {
      warnings.push(`${prefix}: azimuthDeg must be 0..360 (0=N, 180=S)`);
    }
  }

  // REVIEWS H7: skyObstructionConfig maps to pvnode `sky_obstruction_config` (horizon profile)
  let skyObstructionConfig;
  if (typeof entry.skyObstructionConfig === 'string' && entry.skyObstructionConfig.length > 0) {
    skyObstructionConfig = entry.skyObstructionConfig.slice(0, 2000); // ASVS V5 length bound
  }

  // REVIEWS H7: shadingConfig maps to pvnode `shading_config` (inter-row / tracker shading)
  let shadingConfig;
  if (typeof entry.shadingConfig === 'string' && entry.shadingConfig.length > 0) {
    shadingConfig = entry.shadingConfig.slice(0, 2000); // ASVS V5 length bound
  }

  return {
    ...(tiltDeg !== undefined && { tiltDeg }),
    ...(azimuthDeg !== undefined && { azimuthDeg }),
    ...(skyObstructionConfig !== undefined && { skyObstructionConfig }),
    ...(shadingConfig !== undefined && { shadingConfig })
  };
}

/**
 * Sanitize pvPlants[] array from user config.
 *
 * Accepted fields (per plant):
 * - kwp              — installed capacity in kWp (required, > 0)
 * - commissionedAt   — ISO date YYYY-MM-DD (required)
 * - tiltDeg          — roof/panel tilt 0..90 degrees (optional, Phase 07 D-A2)
 * - azimuthDeg       — panel azimuth 0..360 (0=N, 180=S) — native pvnode convention (optional)
 * - skyObstructionConfig — string (≤2000 chars); maps to pvnode `sky_obstruction_config`
 *                          query param (horizon profile for direct-sun shading)
 * - shadingConfig    — string (≤2000 chars); maps to pvnode `shading_config`
 *                      query param (inter-row / tracker shading)
 *
 * skyObstructionConfig and shadingConfig are INDEPENDENT pvnode API params per REVIEWS H7.
 * The legacy `skyObstruction` (no suffix) field name is NOT introduced.
 * ASVS V5 length bound: 2000 chars per string field (prevents config-file DoS).
 */
export function sanitizePvPlants(value, warnings = []) {
  if (!Array.isArray(value)) return [];

  return value
    .map((entry, index) => {
      if (!isPlainObject(entry)) {
        warnings.push(`userEnergyPricing.pvPlants.${index}: invalid entry ignored`);
        return null;
      }

      const kwp = entry.kwp == null || entry.kwp === '' ? null : Number(entry.kwp);
      const commissionedAt = entry.commissionedAt == null ? '' : String(entry.commissionedAt);
      if (!Number.isFinite(kwp) || kwp <= 0) {
        warnings.push(`userEnergyPricing.pvPlants.${index}: kwp must be a positive number`);
        return null;
      }
      if (!isIsoDateOnly(commissionedAt)) {
        warnings.push(`userEnergyPricing.pvPlants.${index}: commissionedAt must use YYYY-MM-DD`);
        return null;
      }

      return {
        kwp: Math.round((kwp + Number.EPSILON) * 100) / 100,
        commissionedAt,
        ...sanitizePlantExtras(entry, `userEnergyPricing.pvPlants.${index}`, warnings)
      };
    })
    .filter(Boolean);
}

/**
 * pvPlantSet prüfen. Ungültige oder neuere Fassungen (v) werden nie repariert oder gekürzt.
 * @returns {{ set: object, error: null } | { set: null, error: string }}
 */
export function parsePvPlantSet(value) {
  const fail = (error) => ({ set: null, error });
  if (!isPlainObject(value)) return fail('not_an_object');
  if (value.v !== PV_PLANT_SET_VERSION) return fail('unknown_version');
  if (!Array.isArray(value.legacy)) return fail('legacy_missing');
  if (!Array.isArray(value.plants) || value.plants.length === 0) return fail('plants_missing');

  const plants = [];
  for (const [index, entry] of value.plants.entries()) {
    if (!isPlainObject(entry)) return fail('plant_invalid');
    if (!isCalendarDate(entry.commissionedAt)) return fail('commissioned_at_invalid');
    const linked = entry.kwpSource === 'plant';
    if (!linked && entry.kwpSource !== undefined && entry.kwpSource !== 'manual') return fail('kwp_source_invalid');
    const kwp = positiveKwp(linked ? entry.confirmedKwp : entry.kwp);
    if (kwp === null) return fail(linked ? 'confirmed_kwp_invalid' : 'kwp_invalid');
    const warnings = [];
    const extras = sanitizePlantExtras(entry, `plants.${index}`, warnings);
    if (warnings.length > 0) return fail('extras_invalid');
    plants.push({
      commissionedAt: entry.commissionedAt,
      ...(linked ? { kwpSource: 'plant', confirmedKwp: kwp } : { kwp }),
      ...extras
    });
  }
  // Eine verknüpfte Anlage ist schon die ganze Anlage, eine zweite daneben zählte doppelt.
  if (plants.length > 1 && plants.some((p) => p.kwpSource === 'plant')) return fail('linked_with_others');

  const lastSizeKwp = positiveKwp(value.lastSizeKwp);
  const lastBaseKwp = positiveKwp(value.lastBaseKwp);
  return {
    set: {
      v: PV_PLANT_SET_VERSION,
      legacy: sanitizePvPlants(value.legacy),
      plants,
      ...(lastSizeKwp !== null && { lastSizeKwp }),
      ...(lastBaseKwp !== null && { lastBaseKwp })
    },
    error: null
  };
}

/** Grundlage für Lizenz und Prozent-Deckel: wie ohne Verknüpfung; nach einer festen Anlage die ganze Anlage. */
function linkedBaseKwp(cfg, set) {
  return set.legacy.length > 0 ? plantSizeKwp(cfg) : plantBaseKwp(cfg);
}

const linkedPlantOf = (set) => set?.plants.find((p) => p.kwpSource === 'plant') || null;

/**
 * pvPlantSet beim Laden und Speichern (config-model.js sanitizeRawConfig, nach migratePvTotalKwp). Ist eine
 * Größe eingetragen, ist sie die „zuletzt eingetragene“. Ohne Größe bleiben die alten Werte stehen. Ein
 * ungültiger Schlüssel bleibt unverändert in der Datei (Warnung, es gilt pvPlants).
 */
export function sanitizePvPlantSet(raw, warnings) {
  const pricing = raw?.userEnergyPricing;
  if (!isPlainObject(pricing) || pricing.pvPlantSet === undefined) return;
  const { set, error } = parsePvPlantSet(pricing.pvPlantSet);
  if (!set) {
    warnings.push(`userEnergyPricing.pvPlantSet: ${error} — kept as is, pvPlants is used`);
    return;
  }
  if (linkedPlantOf(set)) {
    const size = plantSizeKwp(raw);
    const base = linkedBaseKwp(raw, set);
    if (size !== null) set.lastSizeKwp = size;
    if (base !== null) set.lastBaseKwp = base;
  }
  pricing.pvPlantSet = set;
}

/**
 * Vor jedem Speichern (server.js saveAndApplyConfig): lastSizeKwp/lastBaseKwp führt der Server. Fehlt die
 * Größe in der neuen Konfiguration, gilt der Stand der Box und nicht der mitgeschickte Wert. Sonst ließe sich
 * die Lizenzgrenze umgehen: Größe löschen und eine kleinere Zahl mitschicken. Nur eine Box ohne eigenen Stand
 * (Import auf ein neues Gerät) übernimmt die Werte aus der Datei. Verändert nextRaw.
 */
export function keepLastPlantSize(nextRaw, previousRaw) {
  const next = nextRaw?.userEnergyPricing?.pvPlantSet;
  const { set } = parsePvPlantSet(next);
  if (!linkedPlantOf(set)) return;
  for (const [key, value] of Object.entries(knownSize(previousRaw, set))) if (value != null) next[key] = value;
}

/** Was die Box über die Größe weiß: die eingetragene, sonst die zuletzt eingetragene. */
function knownSize(previousRaw, set) {
  const previous = parsePvPlantSet(previousRaw?.userEnergyPricing?.pvPlantSet).set;
  return {
    lastSizeKwp: plantSizeKwp(previousRaw) ?? previous?.lastSizeKwp,
    lastBaseKwp: linkedBaseKwp(previousRaw, set) ?? previous?.lastBaseKwp
  };
}

/**
 * Prüfung beim Speichern per API. Ein unverändert gespeicherter ungültiger Schlüssel sperrt das Speichern
 * anderer Einstellungen nicht. Eine Verknüpfung braucht eine eingetragene oder schon bekannte Größe.
 * @returns {string|null} Fehlercode
 */
export function pvPlantSetSaveError(nextRaw, previousRaw) {
  const value = nextRaw?.userEnergyPricing?.pvPlantSet;
  if (value === undefined) return null;
  const { set, error } = parsePvPlantSet(value);
  if (!set) {
    const unchanged = JSON.stringify(value) === JSON.stringify(previousRaw?.userEnergyPricing?.pvPlantSet);
    return unchanged ? null : `pv_plant_set_${error}`;
  }
  if (linkedPlantOf(set) && plantSizeKwp(nextRaw) === null && set.lastSizeKwp === undefined
      && knownSize(previousRaw, set).lastSizeKwp == null) {
    return 'pv_plant_set_size_missing';
  }
  return null;
}

/**
 * Wirksame Anlagen. Einzige Stelle, an der eine Verknüpfung ihre Größe bekommt; sie läuft am Ende von
 * applyVictronDefaults auf einer Kopie, gespeichert wird davon nichts.
 *
 * Verknüpfte Anlage: kwp = aktuelle Größe, premiumKwp = bestätigte Größe, solange eine geänderte Größe noch
 * nicht als Korrektur oder Zubau beantwortet ist (Prämie, AW, §51), baseKwp = Grundlage für Lizenz und Deckel.
 * Ohne eingetragene Größe gelten die zuletzt eingetragenen Werte und für die Prämie die bestätigte; die
 * Anlage trägt dann sizeMissing, denn Prognosen rechnen nicht mit einer gemerkten Größe (forecastPlants).
 * Ohne pvPlantSet bleiben die Einträge Feld für Feld wie bisher.
 */
export function resolvePvPlants(cfg) {
  const pricing = cfg?.userEnergyPricing;
  if (!isPlainObject(pricing) || pricing.pvPlantSet === undefined) return cfg;
  const { set } = parsePvPlantSet(pricing.pvPlantSet);
  delete pricing.pvPlantSet;
  if (!set) {
    pricing.pvPlantsState = { active: 'list', reason: 'invalid' };
    return cfg;
  }
  if (JSON.stringify(sanitizePvPlants(pricing.pvPlants)) !== JSON.stringify(set.legacy)) {
    pricing.pvPlantsState = { active: 'list', reason: 'legacy_changed' };
    return cfg;
  }
  const size = plantSizeKwp(cfg);
  const linked = linkedPlantOf(set);
  const changed = linked && size !== null && size !== linked.confirmedKwp;
  pricing.pvPlants = set.plants.map((plant) => {
    if (plant !== linked) return { ...plant, premiumKwp: plant.kwp };
    const { confirmedKwp, ...rest } = plant;
    return {
      ...rest,
      kwp: size ?? set.lastSizeKwp ?? confirmedKwp,
      premiumKwp: confirmedKwp,
      baseKwp: linkedBaseKwp(cfg, set) ?? set.lastBaseKwp ?? confirmedKwp,
      ...(size === null && { sizeMissing: true })
    };
  });
  pricing.pvPlantsState = {
    active: 'set',
    reason: null,
    sizeMissing: Boolean(linked) && size === null,
    sizeChange: changed ? { confirmedKwp: linked.confirmedKwp, currentKwp: size } : null
  };
  return cfg;
}
