//! `GET /api/eos/restart-request` (A-P09-7, Node `routes-api.js:7250–7254` @84694cce): der Loopback-Endpunkt,
//! über den der Neustart-Wächter die von `POST /api/eos/restart` abgelegte Neustart-Anforderung holt.
//!
//! Node-Vertrag der Route (routes-api.js:7250–7254):
//! * `if (!isLoopbackRequest(req)) return json(res, 403, { ok: false, error: 'loopback_only' });` (7251) —
//!   registrationsseitig [`AuthClass::Loopback`] (den 403-Zweig erzwingt der Authorizer, `dvhub-api`);
//! * `if (!ctx.eosRestarter?.helperPoll) return json(res, 200, { ok: true, requestedAt: null });` (7252) — hier:
//!   kein Neustart-Baustein bzw. kein Engine-Port ([`crate::eos_restart::restart_ctl`]);
//! * `return json(res, 200, { ok: true, ...ctx.eosRestarter.helperPoll({ boot: url.searchParams.get('boot') }) });`
//!   (7253–7254) — `helperPoll` (eos-restarter.js:176–191) antwortet `{ requestedAt: containerRequest.at }`; `boot`
//!   (ms) schließt die Anforderung ab, wenn `boot >= requestedAt` (eos-restarter.js:182), sonst bleibt sie offen.
//!
//! Adaptation für EOS im Prozess: `POST /api/eos/restart` ([`crate::eos_restart::EosRestart::restart`]) legt die
//! Anfrage wie der Container-Zweig als `containerRequest` ab (eos-restarter.js:151), je Datenordner in der
//! Registry von [`crate::eos_restart`]. Dieser Endpunkt meldet sie (`requestedAt`, ms) und wertet `?boot=` aus:
//! nur eine Abfrage mit finiter `boot >= requestedAt` schließt die Anforderung ab (nodes `helperBootAt >=
//! containerRequest.at`, eos-restarter.js:182); eine Abfrage ohne/mit älterem `boot` meldet sie unverändert
//! weiter. `helperSeenAt` bleibt `null` (kein Container-Wächter im Prozess).

use dvhub_core::Ctx;
use serde_json::{Value, json};

/// Der Antwortkörper von `GET /api/eos/restart-request` (Node routes-api.js:7252/7254): `{ok:true, requestedAt}`,
/// wobei `requestedAt` der ms-Zeitstempel der (noch) offenen Neustart-Anforderung ist oder `null` (keine Anfrage,
/// abgeschlossen oder kein Baustein). `boot` = `?boot=`-Query-Wert (ms); nur `boot >= requestedAt` schließt ab.
pub fn helper_poll(ctx: &Ctx, boot: Option<&str>) -> Value {
    let Some(ctl) = crate::eos_restart::restart_ctl(ctx) else {
        // Node 7252: `if (!ctx.eosRestarter?.helperPoll) return json(res, 200, { ok: true, requestedAt: null });`
        return json!({"ok": true, "requestedAt": Value::Null});
    };
    // Node eos-restarter.js:176–191 (`helperPoll`): `boot` = `url.searchParams.get('boot')` (7253); die Anfrage
    // schließt ab, wenn `boot >= requestedAt`, sonst bleibt sie offen (und wird erneut gemeldet).
    json!({"ok": true, "requestedAt": ctl.helper_poll(ctx, boot)})
}
