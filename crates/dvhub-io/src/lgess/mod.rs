//! LG ESS Home 8/10 (und vermutlich Home 15): lokale HTTPS-JSON-Schnittstelle der LG-Weboberfläche/App.
//!
//! * [`client`] – Anmeldung, Akku-Einstellungen und Systeminfo lesen, **ein** Schreibbefehl (`PUT /v1/user/setting/batt`:
//!   Backup-Modus, Backup-SoC, Laden aus dem Netz). Nur-Lesen-Modus sperrt ihn.
//! * [`pin`] – das selbstsignierte Zertifikat beim ersten Kontakt merken und danach prüfen.
//! * [`http`] – kleinstes HTTP/1.1 für genau diese Schnittstelle.
//! * `sim` (Merkmal `lgess-sim`, nur für Tests) – simuliertes Gerät auf 127.0.0.1.
//!
//! Belege (abgerufen 21.12.2026): evcc `meter/lgpcs/lgpcs.go` und `meter/lgess.go`, ioBroker `lg-ess-home` 0.4.1
//! `lib/LgEss.js`, pyess (gluap). Am Gerät ungeprüft.

pub mod client;
pub mod http;
pub mod pin;
#[cfg(feature = "lgess-sim")]
pub mod sim;

/// Ordner nach dem Umbenennen auf die Platte bringen, damit der neue Name einen Stromausfall übersteht. Dateisysteme, die das
/// nicht können, werden hingenommen (die Datei selbst ist schon geschrieben).
pub fn sync_dir(file: &std::path::Path) {
    dvhub_types::disk::blocking(|| {
        if let Some(d) = file.parent().and_then(|d| std::fs::File::open(d).ok()) {
            let _ = d.sync_all();
        }
    })
}
