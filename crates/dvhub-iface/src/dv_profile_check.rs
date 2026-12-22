//! Passt eine Anfrage des Direktvermarkters zum gewählten Profil? – Node `dv-profile-check.js` @84694cce.
//!
//! Plexlog (abgeschaut am echten LUOX-Verkehr Mai–Okt 2026): Lesen FC4 0–6, FC3 0–4; aus = Adresse 0 mit 0, 0 oder
//! Adresse 3 = 1; an = Adresse 0 mit 255, 255 bzw. FFFF, FFFF oder Adresse 3 = 0. LUOX/Lumenaza (Tabelle 02.06.2026):
//! Lesen FC4 0–6, FC3 2–4; Holding 2 = 0–100 %, Holding 3–4 = Watchdog.
//!
//! Die Werte kommen aus dem Modbus-Rahmen und sind daher immer 16-Bit-Wörter (Node `Number(v) & 0xffff` ändert sie
//! nicht).

/// Eine Anfrage, wie sie `modbus-server.js` `parseForCheck` zerlegt.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DvRequest {
    pub fc: u8,
    pub addr: u16,
    pub qty: u16,
    pub values: Vec<u16>,
}

/// Lesefenster `[von, bis)` je Profil und Funktionscode (Node `READ_WINDOWS`).
fn read_window(luox: bool, fc: u8) -> Option<(u32, u32)> {
    match (luox, fc) {
        (_, 4) => Some((0, 7)),
        (false, 3) => Some((0, 5)),
        (true, 3) => Some((2, 5)),
        _ => None,
    }
}

fn fmt(values: &[u16]) -> String {
    values.iter().map(u16::to_string).collect::<Vec<_>>().join(", ")
}

fn plexlog_write(addr: u16, values: &[u16]) -> Option<String> {
    if addr == 0 && values.len() == 2 {
        let (a, b) = (values[0], values[1]);
        if a == b && (a == 0 || a == 255 || a == 0xffff) {
            return None;
        }
        return Some(format!("Adresse 0 mit Werten {} (bekannt: 0, 0 = aus · 255, 255 = an)", fmt(values)));
    }
    if addr == 3 && values.len() == 1 && (values[0] == 0 || values[0] == 1) {
        return None;
    }
    let wort = if values.len() == 1 { "Wert" } else { "Werten" };
    Some(format!("Adresse {addr} mit {wort} {}", fmt(values)))
}

fn luox_write(addr: u16, values: &[u16]) -> Option<String> {
    for (i, &v) in values.iter().enumerate() {
        let a = u32::from(addr) + i as u32;
        if a == 2 {
            if v > 100 {
                return Some(format!("Vorgabe {v} % auf Holding 2 (erlaubt 0–100)"));
            }
        } else if a != 3 && a != 4 {
            return Some(format!("Adresse {a} mit Wert {v} (Tabelle: nur Holding 2–4)"));
        }
    }
    None
}

/// Node `classifyDvRequest(profile, req)`: Beschreibung, was nicht passt; `None` = passt.
pub fn classify_dv_request(profile: &str, req: &DvRequest) -> Option<String> {
    let luox = profile == "luox";
    match req.fc {
        3 | 4 => {
            let (von, bis) = read_window(luox, req.fc)?;
            let (a, q) = (u32::from(req.addr), u32::from(req.qty));
            if a >= von && a + q <= bis {
                None
            } else {
                Some(format!("Lesen FC{} ab Adresse {}, {} Register (außerhalb der Belegung)", req.fc, req.addr, req.qty))
            }
        }
        6 | 16 => {
            if luox {
                luox_write(req.addr, &req.values)
            } else {
                plexlog_write(req.addr, &req.values)
            }
        }
        fc => Some(format!("Funktionscode {fc} (nicht vorgesehen)")),
    }
}
