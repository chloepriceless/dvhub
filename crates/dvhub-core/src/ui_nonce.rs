//! CSRF-Nonce der Einstellungs-Kacheln (Node `routes-api.js:3023` `uiNonce`).
//!
//! Nur per GET lesbar (Antwortfeld `uiToken`), cross-origin nicht; innerhalb der Gültigkeit (10 min) mehrfach
//! nutzbar, danach rotiert er. **Einer für alle Pakete** (`ctx.ports.ui_nonce`): Node hält ihn einmal in
//! `routes-api.js` für Datenspende, Eingang HA/Loxone, Handy-Kopplung, Victron-Geräte, Discovery. Der Nonce des
//! Installateurs-Portals (`installer-portal.js` `issueUiToken`) ist ein anderer (`dvhub-ops`).

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Gültigkeit wie Node (`TTL = 10 * 60_000`).
pub const UI_NONCE_TTL: Duration = Duration::from_secs(600);

#[derive(Clone, Default)]
pub struct UiNonce {
    inner: Arc<Mutex<Option<(String, Instant)>>>,
}

impl UiNonce {
    /// `uiNonce.issue()`: gültigen Nonce liefern, abgelaufen/fehlend → neu (16 Zufallsbytes hex).
    pub fn issue(&self) -> String {
        self.issue_at(Instant::now())
    }

    /// `uiNonce.check(candidate)` (zeitkonstanter Vergleich).
    pub fn check(&self, candidate: Option<&str>) -> bool {
        self.check_at(candidate, Instant::now())
    }

    fn issue_at(&self, now: Instant) -> String {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        match &*g {
            Some((t, at)) if now.duration_since(*at) <= UI_NONCE_TTL => t.clone(),
            _ => {
                let mut b = [0u8; 16];
                // Ohne Zufall kein Nonce, der etwas schützt: dann ein leerer, den `check` nie annimmt.
                let t = if getrandom::fill(&mut b).is_ok() { hex(&b) } else { String::new() };
                *g = Some((t.clone(), now));
                t
            }
        }
    }

    fn check_at(&self, candidate: Option<&str>, now: Instant) -> bool {
        let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let (Some((t, at)), Some(c)) = (&*g, candidate) else { return false };
        if t.is_empty() || now.duration_since(*at) > UI_NONCE_TTL || c.len() != t.len() {
            return false;
        }
        c.bytes().zip(t.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
    }
}

impl std::fmt::Debug for UiNonce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UiNonce(..)")
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wie_node_mehrfach_gueltig_dann_rotiert() {
        let n = UiNonce::default();
        let t0 = Instant::now();
        assert!(!n.check_at(Some("x"), t0), "vor issue nie gültig");
        let a = n.issue_at(t0);
        assert_eq!(a.len(), 32);
        assert!(n.check_at(Some(&a), t0 + Duration::from_secs(60)));
        assert!(n.check_at(Some(&a), t0 + Duration::from_secs(120)), "mehrfach nutzbar");
        assert!(!n.check_at(None, t0));
        assert!(!n.check_at(Some(&a[..31]), t0));
        assert_eq!(n.issue_at(t0 + Duration::from_secs(300)), a, "innerhalb der TTL derselbe");
        assert!(!n.check_at(Some(&a), t0 + UI_NONCE_TTL + Duration::from_secs(1)), "abgelaufen");
        let b = n.issue_at(t0 + UI_NONCE_TTL + Duration::from_secs(1));
        assert_ne!(a, b);
        // Klone teilen den Nonce (ein Wert für alle Pakete).
        assert!(n.clone().check_at(Some(&b), t0 + UI_NONCE_TTL + Duration::from_secs(2)));
    }
}
