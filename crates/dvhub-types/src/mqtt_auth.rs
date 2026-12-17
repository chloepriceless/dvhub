//! Zugangsdaten aus der Broker-Adresse wie mqtt.js 5.16.1 (`connect` → `parseAuthOptions`): Daten in der URL gehen vor.

/// Wirksame Zugangsdaten: `user:pass@` der Adresse vor den eigenen Feldern. Getrennt wird am letzten Doppelpunkt; fehlt eine
/// Seite, ist der ganze Text der Benutzername und das Passwortfeld bleibt.
pub fn credentials(broker: &str, username: Option<String>, password: Option<String>) -> (Option<String>, Option<String>) {
    let Some(auth) = userinfo(broker) else { return (username, password) };
    match auth.rsplit_once(':') {
        Some((u, p)) if !u.is_empty() && !p.is_empty() => (Some(u.into()), Some(p.into())),
        _ => (Some(auth), password),
    }
}

fn userinfo(broker: &str) -> Option<String> {
    let rest = broker.split_once("://")?.1;
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let raw = authority.rsplit_once('@')?.0;
    (!raw.is_empty()).then(|| percent_decode(raw).unwrap_or_else(|| raw.to_string()))
}

/// `decodeURIComponent`; `None` = ungültig (Node bricht dort ab, hier gilt der Text wie geschrieben).
fn percent_decode(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut it = s.bytes();
    while let Some(b) = it.next() {
        if b == b'%' {
            let (h, l) = (char::from(it.next()?).to_digit(16)?, char::from(it.next()?).to_digit(16)?);
            out.push((h * 16 + l) as u8);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::credentials;

    /// Erwartung aus Node 22 (`url.parse(u, true).auth` + Regex von mqtt.js).
    #[test]
    fn wie_mqtt_js() {
        let f = |u: &str| credentials(u, Some("feld".into()), Some("geheim".into()));
        let e = |u: &str, p: &str| (Some(u.to_string()), Some(p.to_string()));
        assert_eq!(f("mqtt://u:p@example"), e("u", "p"));
        assert_eq!(f("mqtt://us%40er:p%3Aw@example:1"), e("us@er:p", "w"));
        assert_eq!(f("mqtt://a:b:c@example"), e("a:b", "c"));
        assert_eq!(f("mqtt://nur@h"), e("nur", "geheim"));
        assert_eq!(f("mqtt://u:@h"), e("u:", "geheim"));
        assert_eq!(f("mqtt://h/pfad@x"), e("feld", "geheim"));
        assert_eq!(credentials("mqtt://h", None, None), (None, None));
    }
}
