// test/helpers/pv-plant-config.js — wirksame Konfiguration mit PV-Anlagen (M34) wie auf einer echten Box.
import { normalizeConfigInput } from '../../config-model.js';

export const ZWEITER_WR = { manufacturer: 'sungrow', sungrow: { secondInverter: { host: '192.0.2.10', pvKwp: 11.88 } } };

/**
 * @param {object} o
 * @param {number|null} [o.totalKwp]   „Gesamt kWp“ (null = fehlt)
 * @param {number} [o.confirmedKwp]    verknüpfte Anlage mit dieser bestätigten Größe (sonst nur pvPlants)
 * @param {object[]} [o.pvPlants]      frühere feste Anlagen (bei einer Verknüpfung zugleich `legacy`)
 * @param {object} [o.last]            lastSizeKwp/lastBaseKwp
 * @param {object} [o.extra]           weitere oberste Schlüssel
 */
export function pvConfig({ totalKwp = 24.2, confirmedKwp, pvPlants = [], commissionedAt = '2025-06-01', geometry = {}, last = {}, extra = {} } = {}) {
  const set = confirmedKwp === undefined ? undefined
    : { v: 1, legacy: pvPlants, plants: [{ commissionedAt, kwpSource: 'plant', confirmedKwp, ...geometry }], ...last };
  return normalizeConfigInput(JSON.parse(JSON.stringify({
    ...extra,
    forecast: { pv: totalKwp === null ? {} : { totalKwp }, ...(extra.forecast || {}) },
    userEnergyPricing: { ...(extra.userEnergyPricing || {}), pvPlants, ...(set && { pvPlantSet: set }) }
  }))).effectiveConfig;
}
