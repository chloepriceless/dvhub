//! `dvhub token` – der Weg zurück auf der Box, wenn die Oberfläche niemanden mehr hineinlässt: API-Token ansehen, neu
//! setzen oder das Heimnetz wieder öffnen. Arbeitet nur auf der config.json (der laufende Dienst liest sie beim Neustart)
//! und nur für root oder den Nutzer, dem die Datei gehört.

use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Wo die Auslieferungen ihre config.json ablegen (install.sh und Compose, Debian-Paket, Kombi-Container).
const ORTE: &[&str] = &["/etc/dvhub/config.json", "/var/lib/dvhub/config/config.json", "/data/config/config.json"];

const HILFE: &str = "dvhub token [show|new|open] [--config PFAD]\n\
  \x20 show   API-Token anzeigen (Vorgabe)\n\
  \x20 new    neues API-Token erzeugen und anzeigen; das bisherige gilt nach dem Neustart nicht mehr\n\
  \x20 open   Zugriffsschutz auf „Offen“ stellen und Eingrenzungen des Heimnetzes aufheben (Heimnetz wieder ohne Token)";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Was {
    Zeigen,
    Neu,
    Oeffnen,
}

fn optionen(rest: &[String]) -> Result<(Was, Option<PathBuf>), String> {
    let (mut was, mut config) = (None, None);
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let neu = match a.as_str() {
            "--config" => {
                config = Some(PathBuf::from(it.next().ok_or("--config: Pfad fehlt")?));
                continue;
            }
            "show" => Was::Zeigen,
            "new" => Was::Neu,
            "open" => Was::Oeffnen,
            _ => return Err(HILFE.into()),
        };
        if was.replace(neu).is_some() {
            return Err(HILFE.into());
        }
    }
    Ok((was.unwrap_or(Was::Zeigen), config))
}

/// `--config` bzw. `DV_APP_CONFIG` gilt. Sonst die eine Datei an den üblichen Orten; bei mehreren wird nicht geraten.
fn finden(gewaehlt: Option<PathBuf>, orte: &[&str]) -> Result<PathBuf, String> {
    if let Some(p) = gewaehlt {
        return Ok(p);
    }
    let da: Vec<&&str> = orte.iter().filter(|p| Path::new(p).exists()).collect();
    match da.as_slice() {
        [eine] => Ok(PathBuf::from(eine)),
        [] => Err(format!("Keine config.json gefunden ({}). Bitte mit --config PFAD angeben.", orte.join(", "))),
        _ => Err(format!(
            "Mehrere config.json gefunden ({}). Bitte mit --config PFAD sagen, welche gilt.",
            da.iter().map(|p| **p).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// Führt den Befehl aus; Rückgabe: was auf die Ausgabe gehört und was als Hinweis danebensteht.
fn ausfuehren(was: Was, pfad: &Path, uid: Option<u32>) -> Result<(Option<String>, String), String> {
    let fehler = |e: std::io::Error| format!("{}: {e}", pfad.display());
    // Ein Verweis wird aufgelöst, damit er nicht durch eine gewöhnliche Datei ersetzt wird. Für root nur, wenn Verweis und
    // Ziel demselben Nutzer gehören (oder root den Verweis gelegt hat): Der Dienstnutzer lenkt root nicht auf fremde Dateien.
    let verweis = std::fs::symlink_metadata(pfad).map_err(fehler)?;
    let ziel = std::fs::canonicalize(pfad).map_err(fehler)?;
    let datei = std::fs::metadata(&ziel).map_err(fehler)?;
    if uid.is_some_and(|u| u != 0 && u != datei.uid()) || (verweis.is_symlink() && verweis.uid() != 0 && verweis.uid() != datei.uid()) {
        return Err(format!("{}: nur als root oder als Nutzer des DVhub-Dienstes (sudo).", pfad.display()));
    }
    let text = std::fs::read_to_string(&ziel).map_err(fehler)?;
    let kaputt = || format!("{} ist beschädigt. Bitte zuerst reparieren oder eine Sicherung zurückspielen.", pfad.display());
    let mut cfg = dvhub_config::load::parse_json_text(&text).map_err(|_| kaputt())?;
    let obj = cfg.as_object_mut().ok_or_else(kaputt)?;
    let (ausgabe, hinweis) = match was {
        Was::Zeigen => {
            return match obj.get("apiToken").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                Some(t) => Ok((Some(t.to_string()), "Dieses Token in der Oberfläche eingeben, wenn sie danach fragt.".into())),
                None => Err("Kein API-Token gesetzt. „dvhub token new“ erzeugt eines.".into()),
            };
        }
        Was::Neu => {
            let token = dvhub_api::config_model::new_api_token().ok_or("Kein Zufall vom Betriebssystem.")?;
            obj.insert("apiToken".into(), Value::String(token.clone()));
            (Some(token), "Neues Token gespeichert. Jetzt DVhub neu starten.".to_string())
        }
        Was::Oeffnen => {
            let sec = obj.entry("security").or_insert_with(|| json!({}));
            if !sec.is_object() {
                *sec = json!({});
            }
            sec["lanTrust"] = json!("open");
            // Sonst bliebe ein dort ausgeschlossenes Gerät trotz „Offen“ beim Token. Die alten Werte werden genannt.
            let mut weg = String::new();
            for liste in ["lanCidrs", "trustedClientIps"] {
                if let Some(v) = sec.as_object_mut().and_then(|s| s.remove(liste))
                    && v.as_array().is_some_and(|a| !a.is_empty())
                {
                    weg.push_str(&format!(" Entfernt: security.{liste} = {v}."));
                }
            }
            (None, format!("Zugriffsschutz steht auf „Offen“.{weg} Jetzt DVhub neu starten."))
        }
    };
    // Neue Datei daneben (nie über eine vorhandene oder einen Verweis), Besitzer wie bisher, dann umbenennen.
    let mut name = ziel.clone().into_os_string();
    name.push(format!(".token-{}", std::process::id()));
    let tmp = PathBuf::from(name);
    let schreiben = || -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        let neu = f.metadata()?;
        if (neu.uid(), neu.gid()) != (datei.uid(), datei.gid()) {
            std::os::unix::fs::fchown(&f, Some(datei.uid()), Some(datei.gid()))?;
        }
        f.write_all((dvhub_config::js::stringify_pretty(&cfg) + "\n").as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &ziel)
    };
    schreiben().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        fehler(e)
    })?;
    Ok((ausgabe, hinweis))
}

/// `dvhub token …`; Exit-Code.
pub fn run(rest: &[String]) -> i32 {
    // Linux: `/proc/self` gehört dem laufenden Nutzer. Ohne diese Auskunft entscheiden allein die Dateirechte.
    let uid = std::fs::metadata("/proc/self").ok().map(|m| m.uid());
    let env = std::env::var_os("DV_APP_CONFIG").filter(|v| !v.is_empty()).map(PathBuf::from);
    let ergebnis = optionen(rest).and_then(|(was, config)| ausfuehren(was, &finden(config.or(env), ORTE)?, uid));
    match ergebnis {
        Ok((ausgabe, hinweis)) => {
            if let Some(a) = ausgabe {
                println!("{a}");
            }
            eprintln!("{hinweis}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn datei(name: &str, inhalt: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dvhub-zugang-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("ordner");
        let p = d.join("config.json");
        std::fs::write(&p, inhalt).expect("schreiben");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).expect("rechte");
        p
    }

    fn lesen(p: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(p).expect("lesen")).expect("json")
    }

    fn eigene() -> Option<u32> {
        std::fs::metadata("/proc/self").ok().map(|m| m.uid())
    }

    const ALT: &str = r#"{"apiToken":"alt-ATTRAPPE","httpPort":8080,"security":{"lanTrust":"restricted","lanCidrs":["10.0.0.0/8"]}}"#;

    #[test]
    fn zeigen_neu_und_oeffnen_lassen_den_rest_stehen() {
        let p = datei("drei", ALT);
        assert_eq!(ausfuehren(Was::Zeigen, &p, eigene()).expect("zeigen").0.as_deref(), Some("alt-ATTRAPPE"));
        assert_eq!(std::fs::read_to_string(&p).expect("lesen"), ALT, "Zeigen schreibt nichts");

        let neu = ausfuehren(Was::Neu, &p, eigene()).expect("neu").0.expect("token");
        assert!(neu.len() == 64 && neu.bytes().all(|b| b.is_ascii_hexdigit()), "{}", neu.len());
        let c = lesen(&p);
        assert_eq!((&c["apiToken"], &c["httpPort"], &c["security"]["lanTrust"]), (&json!(neu), &json!(8080), &json!("restricted")));
        assert_eq!(std::fs::metadata(&p).expect("meta").permissions().mode() & 0o777, 0o600);

        let (ausgabe, hinweis) = ausfuehren(Was::Oeffnen, &p, eigene()).expect("offen");
        assert!(hinweis.contains("10.0.0.0/8"), "{hinweis}");
        assert_eq!(ausgabe, None);
        let c = lesen(&p);
        assert_eq!((&c["security"]["lanTrust"], c["security"].get("lanCidrs"), &c["apiToken"]), (&json!("open"), None, &json!(neu)));
        assert_eq!(std::fs::read_dir(p.parent().expect("ordner")).expect("liste").count(), 1, "keine Reste");
    }

    #[test]
    fn fremder_nutzer_kaputte_datei_und_leeres_token() {
        let p = datei("fremd", ALT);
        let fremd = std::fs::metadata(&p).expect("meta").uid() + 1;
        for was in [Was::Zeigen, Was::Neu, Was::Oeffnen] {
            let e = ausfuehren(was, &p, Some(fremd)).expect_err("fremd");
            assert!(e.contains("root"), "{e}");
        }
        assert_eq!(std::fs::read_to_string(&p).expect("lesen"), ALT);
        let p = datei("kaputt", "{\"apiToken\":");
        assert!(ausfuehren(Was::Neu, &p, eigene()).expect_err("kaputt").contains("beschädigt"));
        assert_eq!(std::fs::read_to_string(&p).expect("lesen"), "{\"apiToken\":");
        let p = datei("leer", "{}");
        assert!(ausfuehren(Was::Zeigen, &p, eigene()).expect_err("leer").contains("token new"));
    }

    #[test]
    fn verweis_bleibt_ein_verweis() {
        let p = datei("verweis", ALT);
        let l = p.with_file_name("link.json");
        std::os::unix::fs::symlink(&p, &l).expect("link");
        ausfuehren(Was::Oeffnen, &l, eigene()).expect("offen");
        assert!(std::fs::symlink_metadata(&l).expect("meta").is_symlink());
        assert_eq!(lesen(&p)["security"]["lanTrust"], "open");
    }

    #[test]
    fn optionen_und_ort() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        assert_eq!(optionen(&s(&[])), Ok((Was::Zeigen, None)));
        assert_eq!(optionen(&s(&["new", "--config", "/x"])), Ok((Was::Neu, Some("/x".into()))));
        assert!(optionen(&s(&["new", "open"])).is_err() && optionen(&s(&["--config"])).is_err() && optionen(&s(&["weg"])).is_err());
        let a = datei("ort-a", "{}");
        let b = datei("ort-b", "{}");
        let (a, b) = (a.to_str().expect("a"), b.to_str().expect("b"));
        assert_eq!(finden(None, &["/gibt/es/nicht", a]), Ok(PathBuf::from(a)));
        assert!(finden(None, &[a, b]).expect_err("zwei").contains("--config"));
        assert!(finden(None, &["/gibt/es/nicht"]).is_err());
        assert_eq!(finden(Some("/x".into()), &[a, b]), Ok(PathBuf::from("/x")));
    }
}
