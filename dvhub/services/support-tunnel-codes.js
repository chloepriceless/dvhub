// services/support-tunnel-codes.js — feste Codes für Tunnel-Meldungen ans
// Installateurs-Portal (M31a). Ans Portal gehen nie Fehlertexte von ssh, Node
// oder dem Dateisystem: sie können Pfade, Adressen oder Schlüsselangaben
// enthalten. Die genaue Meldung steht weiter auf der Box (Einstellungen →
// Freigaben → Fern-Support). Die Codes kennt auch installer-portal/server.js
// (Test: support-tunnel-codes.test.js hält beide Listen gleich).

export const TUNNEL_DETAIL_CODES = Object.freeze([
  'disk_full', 'quota_full', 'read_only', 'permission_denied', 'io_error', 'runtime_full',
  'relay_unreadable', 'relay_changed', 'lock_busy', 'lock_unavailable',
  'local_web_unreachable', 'local_shell_unreachable',
  'host_key_failed', 'key_rejected', 'relay_unreachable', 'port_rejected',
  'unknown',
]);
export const TUNNEL_ERROR_CODES = Object.freeze([
  'license_required', 'tunnel_not_permitted', 'invalid_ports', 'ports_not_saved',
  'write_failed', 'relay_unreadable', 'relay_changed', 'lock_busy', 'lock_unavailable', 'helper_failed',
  'not_provisioned', 'misconfigured', 'spawn_failed', 'tunnel_failed', 'close_failed',
  'support_web_port_conflict', 'support_tunnel_unavailable', 'ui_token_required', 'unauthorized',
  'unknown',
]);
const DETAILS = new Set(TUNNEL_DETAIL_CODES);
const ERRORS = new Set(TUNNEL_ERROR_CODES);

export const tunnelDetailCode = (v) => (DETAILS.has(v) ? v : 'unknown');
export const tunnelErrorCode = (v) => (ERRORS.has(v) ? v : 'unknown');

const PATTERNS = [
  ['disk_full', /\bENOSPC\b|No space left on device/i],
  ['host_key_failed', /Host key verification failed|REMOTE HOST IDENTIFICATION HAS CHANGED|host key is known for/i],
  ['key_rejected', /Permission denied \(publickey/i],
  ['port_rejected', /remote port forwarding failed/i],
  ['relay_unreachable', /Could not resolve hostname|ssh: connect to host \S+ port \d+:|kex_exchange_identification/i],
];

/**
 * Freien Fehlertext des Tunnels einem Code zuordnen. Nur wenn genau ein Code
 * passt — sonst „unknown“ (null = kein Fehler).
 */
export function classifyTunnelError(text, { webPort = 47822, shellPorts = [22, 2222] } = {}) {
  const s = String(text ?? '').trim();
  if (!s) return null;
  if (DETAILS.has(s)) return s;
  const found = new Set(PATTERNS.filter(([, re]) => re.test(s)).map(([code]) => code));
  // Eigene Meldungen der Box enden mit dem festen Code („request write failed: disk_full“, M31b).
  const own = /:\s*([a-z_]+)$/.exec(s)?.[1];
  if (own && own !== 'unknown' && DETAILS.has(own)) found.add(own);
  // „connect_to 127.0.0.1 port N: failed“: ssh auf der Box hat das lokale Ziel
  // nicht erreicht — der Tunnel selbst stand.
  for (const m of s.matchAll(/connect_to \S+ port (\d{1,5}): failed/g)) {
    const port = Number(m[1]);
    if (port === Number(webPort)) found.add('local_web_unreachable');
    else if (shellPorts.includes(port)) found.add('local_shell_unreachable');
    else found.add('unknown');
  }
  return found.size === 1 ? [...found][0] : 'unknown';
}

/** Antwort eines Tunnel-Befehls fürs Portal: nur erlaubte Felder und Codes. */
export function portalTunnelResult(value) {
  const r = value && typeof value === 'object' && !Array.isArray(value) ? value : {};
  const ok = r.ok === true;
  const out = { ok };
  if (!ok) {
    out.error = tunnelErrorCode(r.error);
    if (r.detail !== undefined && r.detail !== null) out.detail = DETAILS.has(r.detail) ? r.detail : (classifyTunnelError(r.detail) || 'unknown');
  }
  for (const k of ['alreadyOpen', 'alreadyClosed', 'refreshed']) if (r[k] === true) out[k] = true;
  // M31b: offen, aber die Ports ließen sich nicht speichern (mit Grund als Code).
  if (ok && r.portsSaved === false) {
    out.portsSaved = false;
    if (r.detail !== undefined && r.detail !== null) out.detail = DETAILS.has(r.detail) ? r.detail : (classifyTunnelError(r.detail) || 'unknown');
  }
  const st = r.status && typeof r.status === 'object' ? r.status : null;
  if (st) {
    out.open = st.open === true;
    const exp = Number(st.expiresAt);
    if (st.open === true && Number.isFinite(exp) && exp > 0) out.expiresAt = exp;
  }
  return out;
}

/** Code für einen Tunnel-Eintrag im Fehlerprotokoll (geht mit dem Poll ans Portal). */
export function tunnelLogCode(payload) {
  const text = String(payload?.error ?? '').trim();
  const head = text.split(':')[0].trim();
  if (ERRORS.has(head) && head !== 'unknown') return head;
  return classifyTunnelError(text) || 'unknown';
}

// Für ältere Portale, die nur `lastError` anzeigen: fester Text je Code, mit dem
// Beginn des Versuchs (UTC), wenn er bekannt ist — nie so tun, als wäre er von jetzt.
const TEXTS = Object.freeze({
  disk_full: 'Speicher der Box voll',
  runtime_full: 'Arbeitsspeicher-Bereich der Box voll',
  local_web_unreachable: 'Web-Zugang von DVhub war auf der Box nicht erreichbar',
  local_shell_unreachable: 'SSH war auf der Box nicht erreichbar',
  host_key_failed: 'Schlüssel des Relays passt nicht',
  key_rejected: 'Relay hat den Schlüssel der Box abgelehnt',
  relay_unreachable: 'Relay nicht erreichbar',
  port_rejected: 'Relay hat die Ports abgelehnt',
});
export function tunnelLastErrorText(code, at = null) {
  if (!code) return null;
  const t = Number(at);
  const when = Number.isFinite(t) && t > 0 ? `Versuch vom ${new Date(t).toISOString().slice(0, 16).replace('T', ' ')} UTC` : 'Zeitpunkt unbekannt';
  return `${TEXTS[code] || 'Grund unbekannt'} (${when})`;
}
