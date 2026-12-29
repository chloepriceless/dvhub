//! Issue #60: Eine gesperrte Pro-SEITE (heute nur `/family`) zeigt dem Browser Klartext statt rohem JSON.
//! Der Status bleibt 403, APIs und Nicht-Browser bekommen unverändert das JSON; die Sperre selbst ändert sich nicht.
//! Die Sätze entsprechen `DVhubCommon.proDeniedText` (public/common.js).

use crate::http::Response;
use http::header;
use serde_json::Value;

/// Will der Aufrufer eine Seite? Nur außerhalb von `/api/` und `/dv/`, mit `text/html` und ohne `application/json`.
pub(crate) fn wants_page(path: &str, headers: &http::HeaderMap) -> bool {
    let accept = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()).unwrap_or_default();
    !path.starts_with("/api/") && !path.starts_with("/dv/") && accept.contains("text/html") && !accept.contains("application/json")
}

/// Satz und Linktext zur 403 des Lizenzdienstes (`reason` gesetzt = Lizenz da, nur gerade nicht nutzbar).
fn message(body: &Value) -> (String, &'static str) {
    let subject = if body["feature"] == "family-dashboard" { "Das Familiendashboard" } else { "Diese Seite" };
    let Some(reason) = body["reason"].as_str() else {
        return (format!("{subject} braucht DVhub Pro."), "Lizenz aktivieren");
    };
    let text = match reason {
        "license_unverified_offline" => {
            format!("{subject} pausiert: Deine Lizenz ließ sich seit längerem nicht online prüfen.")
        }
        "bound_to_other_box" | "machine_slot_taken" | "adopted_from_other_box" => {
            format!("{subject} pausiert: Deine Lizenz ist nicht an diese Box gebunden.")
        }
        "capacity_exceeded" | "plant_exceeds_license" => {
            // Zu große Messwerte heißen nicht, dass die Anlage zu groß ist (oft doppelt gezählte PV).
            let (was, rat) = if reason == "plant_exceeds_license" {
                ("Gemessen wurde mehr PV-Leistung, als deine Lizenz erlaubt", " Bitte prüfe die PV-Messung oder deinen Tarif.")
            } else {
                ("Deine Anlage ist größer, als deine Lizenz erlaubt", "")
            };
            // Nur Zahlen kommen in die Seite (`maxKwp` ist Zahl oder Zahltext).
            let max = body["maxKwp"].as_f64().or_else(|| body["maxKwp"].as_str().and_then(|s| s.parse().ok()));
            let bis = max.filter(|m| *m > 0.0).map(|m| format!(" (bis {} kWp)", m.to_string().replace('.', ",")));
            format!("{subject} pausiert: {was}{}.{rat}", bis.unwrap_or_default())
        }
        _ => format!("{subject} ist mit deiner Lizenz gerade nicht verfügbar."),
    };
    (text, "Zur Lizenz")
}

/// Die Seite (CSP: keine Inline-Stile oder -Skripte).
pub(crate) fn denied(body: &Value) -> Response {
    let (text, link) = message(body);
    let html = format!(
        r##"<!DOCTYPE html>
<html lang="de" data-theme="dark">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>DVhub Pro</title>
  <link rel="stylesheet" href="/dvhub-app.css">
  <link rel="stylesheet" href="/pro-gesperrt.css">
  <script src="/theme.js"></script>
</head>
<body>
  <main class="pro-page">
    <img class="pro-page-logo" src="/assets/dvhub-wordmark.png" alt="DVhub">
    <section class="card pro-page-card">
      <h1>DVhub Pro</h1>
      <p>{text}</p>
      <div class="pro-page-actions">
        <a class="btn primary" href="/settings.html#license">{link}</a>
        <a class="btn" href="/">Zum Leitstand</a>
      </div>
    </section>
  </main>
</body>
</html>
"##
    );
    crate::http::page(http::StatusCode::FORBIDDEN, html)
}
