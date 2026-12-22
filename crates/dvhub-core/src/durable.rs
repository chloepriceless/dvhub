//! Zustandsdateien so ersetzen, dass nach einem Stromausfall der alte oder der neue Stand daliegt, nie eine leere Datei (T9-3).

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use dvhub_types::disk::blocking;

/// `text` nach `tmp` schreiben, auf den Datenträger bringen, über `path` umbenennen, Verzeichnis nachziehen. `private`: 0600.
///
/// Ein Fehler beim Verzeichnis ist nur eine Warnung: die neue Datei liegt dann schon da (wie `dvhub_gate::state_file`).
///
/// `fsync` kann auf einer langsamen Karte Sekunden dauern. DVhub hat nur zwei Arbeitsfäden: Alles andere (Not-Halt, Web, Takt)
/// läuft solange auf einem anderen weiter; nur der aufrufende Task wartet.
pub fn replace_file(path: &Path, tmp: &Path, text: impl AsRef<[u8]>, private: bool) -> io::Result<()> {
    blocking(|| write_and_rename(path, tmp, text.as_ref(), private, Flush::Full))
}

/// Was vor dem Umbenennen und danach auf den Datenträger muss.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flush {
    /// Datei und Verzeichnis: Kundenwerte, Freigaben, Besitz, Not-Halt. Nach einem Stromausfall gilt der bestätigte Stand.
    Full,
    /// Nur die Datei: nach einem Stromausfall liegt der alte oder der neue Stand da, nie ein leerer.
    File,
    /// Nichts: Zähler, Anzeigen und Zwischenspeicher, deren Verlust nach einem Stromausfall ungefährlich ist. Schont die Karte.
    Skip,
}

fn write_and_rename(path: &Path, tmp: &Path, text: &[u8], private: bool, flush: Flush) -> io::Result<()> {
    let mut f = std::fs::File::create(tmp)?;
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = private;
    f.write_all(text)?;
    if flush != Flush::Skip {
        f.sync_all()?;
    }
    drop(f);
    std::fs::rename(tmp, path)?;
    if flush == Flush::Full
        && let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty())
        && let Err(e) = std::fs::File::open(dir).and_then(|d| d.sync_all())
    {
        tracing::warn!("{}: Verzeichnis nicht auf den Datenträger gebracht ({e}), Datei ist ersetzt", path.display());
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------- Schreiben im Hintergrund --

/// So lange wartet eine Rücknahme im Not-Halt höchstens auf den Datenträger, wie der Kern (`SAVED_ANSWER`).
pub const HALT_WAIT: Duration = Duration::from_millis(50);
/// Fehlertext von [`outcome`], solange das Schreiben weder gelungen noch gescheitert ist.
pub const HANGS: &str = "der Datenträger antwortet nicht";
/// Nächster Versuch nach einem Fehlschlag, den niemand mehr abwartet.
const RETRY: Duration = Duration::from_secs(5);
/// Dasselbe, solange das Beenden darauf wartet ([`settle`]).
const RETRY_AT_END: Duration = Duration::from_millis(200);
/// So lange wartet [`replace`] höchstens: Der Aufrufer hält dabei eine Sperre.
const REPLACE_WAIT: Duration = Duration::from_secs(2);
/// So lange wartet [`secure`] höchstens.
const SECURE_WAIT: Duration = Duration::from_secs(10);

/// Ausgang von [`save`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Saved {
    /// Liegt auf dem Datenträger.
    Done,
    /// Noch nicht bestätigt; der Hintergrundfaden schreibt weiter, auch nach Fehlschlägen. [`read`] liefert schon den neuen Stand.
    Later,
}

struct Pending {
    /// Jüngster Inhalt, `None` = Datei löschen.
    want: Option<Vec<u8>>,
    private: bool,
    flush: Flush,
    seq: u64,
    /// Seit wann der Datenträger diese Datei schuldet.
    since: Instant,
    /// Fehlschlag des Stands `seq`.
    failed: Option<(u64, String)>,
    /// Niemand wartet mehr auf das Ergebnis: bis zum Erfolg wiederholen.
    retry: bool,
    /// Meldung des ersten Fehlschlags, wenn niemand wartet ([`later`]).
    report: Option<Report>,
    /// Der zuständige Faden (Nummer des Stands, der ihn gestartet hat).
    writer: u64,
}

type Report = Box<dyn FnOnce(&str) + Send>;

/// Wie viele Aufrufe von [`settle`] gerade warten.
static ENDING: AtomicUsize = AtomicUsize::new(0);
/// Ausstehende Dateien des Prozesses. Ein Eintrag lebt nur, bis sein jüngster Stand geschrieben ist.
static PENDING: Mutex<BTreeMap<PathBuf, Pending>> = Mutex::new(BTreeMap::new());
static CHANGED: Condvar = Condvar::new();
static SEQ: AtomicU64 = AtomicU64::new(1);

fn pending() -> MutexGuard<'static, BTreeMap<PathBuf, Pending>> {
    PENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `text` in `path` ablegen (`None` = löschen); den Datenträger bedient je Datei ein eigener Faden, der jüngste Stand gewinnt.
///
/// `limit()` wird alle 50 ms gefragt: `None` = warten, bis der Stand sicher liegt oder das Schreiben scheitert; `Some(d)` = ab Beginn
/// höchstens `d` warten, dann [`Saved::Later`]. Hängt der Datenträger bei dieser Datei schon länger, wartet ein Aufruf mit Grenze gar nicht.
pub fn save(path: &Path, text: Option<Vec<u8>>, private: bool, limit: &(dyn Fn() -> Option<Duration> + Sync)) -> io::Result<Saved> {
    let begun = Instant::now();
    let Some((seq, since)) = enqueue(path, text.clone(), private, Flush::Full, None) else {
        // Kein Faden zu haben: hier schreiben.
        return blocking(|| put(path, text.as_deref(), private, Flush::Full)).map(|()| Saved::Done);
    };
    wait(path, seq, begun, since, limit, true)
}

/// Auf den Stand `seq` warten. `retry`: Scheitert er, während eine Grenze gilt, wird er im Hintergrund wiederholt.
fn wait(
    path: &Path,
    seq: u64,
    begun: Instant,
    since: Instant,
    limit: &(dyn Fn() -> Option<Duration> + Sync),
    retry: bool,
) -> io::Result<Saved> {
    blocking(|| {
        loop {
            let limit = limit();
            let mut m = pending();
            // Weg = geschrieben; ein anderer Stand = überholt, der jüngere enthält den Zustand.
            let Some(p) = m.get_mut(path).filter(|p| p.seq == seq) else { return Ok(Saved::Done) };
            if let Some((_, e)) = p.failed.clone().filter(|(n, _)| *n == seq) {
                if retry && limit.is_some() {
                    p.retry = true;
                    return Ok(Saved::Later);
                }
                m.remove(path);
                CHANGED.notify_all();
                return Err(io::Error::other(e));
            }
            if limit.is_some_and(|d| begun.elapsed() >= d || begun.duration_since(since) >= d) {
                p.retry = true;
                return Ok(Saved::Later);
            }
            let step = limit.map_or(HALT_WAIT, |d| d.saturating_sub(begun.elapsed()).min(HALT_WAIT));
            drop(CHANGED.wait_timeout(m, step).unwrap_or_else(PoisonError::into_inner));
        }
    })
}

/// Datei ersetzen und wissen, ob es gelang, auch unter einer Sperre: wartet höchstens [`REPLACE_WAIT`], bei schon länger hängendem
/// Datenträger gar nicht. Bei `Err` gilt der alte Inhalt weiter; was noch unterwegs war, wird später wieder durch ihn ersetzt.
pub fn replace(path: &Path, text: Vec<u8>, private: bool, flush: Flush) -> io::Result<()> {
    // Steht noch ein Stand aus, darf ihn auch ein gescheiterter Versuch nicht verdrängen.
    let owed = pending().contains_key(path);
    let before = match read(path) {
        Ok(t) => Some(Some(t)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    };
    let begun = Instant::now();
    let Some((seq, since)) = enqueue(path, Some(text.clone()), private, flush, None) else {
        return blocking(|| put(path, Some(&text), private, flush));
    };
    let (keep, e) = match wait(path, seq, begun, since, &|| Some(REPLACE_WAIT), false) {
        Ok(Saved::Done) => return Ok(()),
        Ok(Saved::Later) => (true, io::Error::other(HANGS)),
        Err(e) => (owed, e),
    };
    if let Some(before) = before.filter(|_| keep) {
        later(path, before, private, flush, |_| ());
    }
    Err(e)
}

/// `text` zum Schreiben vormerken, ohne zu warten; auch unter einer Sperre erlaubt. Es wird wiederholt, bis der jüngste Stand liegt;
/// `failed` bekommt den ersten Fehlschlag.
pub fn later(path: &Path, text: Option<Vec<u8>>, private: bool, flush: Flush, failed: impl FnOnce(&str) + Send + 'static) {
    if enqueue(path, text.clone(), private, flush, Some(Box::new(failed))).is_none()
        && let Err(e) = blocking(|| put(path, text.as_deref(), private, flush))
    {
        tracing::warn!("{}: Zustand nicht gespeichert ({e})", path.display());
    }
}

/// Kundenwerte sichern, bevor DVhub am Gerät etwas ändert: `Ok` erst, wenn sie auf dem Datenträger liegen. Wartet höchstens
/// [`SECURE_WAIT`], ab dem Not-Halt (`halted`) nur noch kurz. Bei `Err` bleibt der Stand vorgemerkt: Wer daraufhin verzichtet, merkt den
/// zurückgesetzten Stand mit [`later`] vor.
pub fn secure(path: &Path, text: Vec<u8>, private: bool, halted: &(dyn Fn() -> bool + Sync)) -> Result<(), String> {
    match save(path, Some(text), private, &|| Some(if halted() { HALT_WAIT } else { SECURE_WAIT })) {
        Ok(Saved::Done) => Ok(()),
        Ok(Saved::Later) => outcome(path, Duration::ZERO),
        Err(e) => Err(e.to_string()),
    }
}

/// Neuen Stand eintragen und, wenn für die Datei noch keiner läuft, den Schreibfaden starten: Nummer des Stands und seit wann die Datei
/// aussteht. `None` = kein Faden zu haben, nichts vorgemerkt.
fn enqueue(path: &Path, text: Option<Vec<u8>>, private: bool, flush: Flush, report: Option<Report>) -> Option<(u64, Instant)> {
    let seq = SEQ.fetch_add(1, SeqCst);
    let (fresh, since) = {
        let mut m = pending();
        let fresh = !m.contains_key(path);
        let p = m.entry(path.to_path_buf()).or_insert(Pending {
            want: None,
            private,
            flush,
            seq,
            since: Instant::now(),
            failed: None,
            retry: false,
            report: None,
            writer: seq,
        });
        (p.want, p.private, p.flush, p.seq, p.failed) = (text, private, flush, seq, None);
        (p.retry, p.report) = (report.is_some(), report);
        (fresh, p.since)
    };
    CHANGED.notify_all();
    if fresh {
        let file = path.to_path_buf();
        if std::thread::Builder::new().name("ablage".into()).spawn(move || write_pending(&file, seq)).is_err() {
            pending().remove(path);
            return None;
        }
    }
    Some((seq, since))
}

/// Inhalt von `path` samt ausstehendem Stand. Gelöscht = [`io::ErrorKind::NotFound`].
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    if let Some(p) = pending().get(path) {
        return p.want.clone().ok_or_else(|| io::ErrorKind::NotFound.into());
    }
    blocking(|| std::fs::read(path))
}

/// Ausgang des ausstehenden Stands von `path`: gespeichert, erster Fehlschlag (er wird weiter wiederholt) oder nach `max` noch offen.
pub fn outcome(path: &Path, max: Duration) -> Result<(), String> {
    let end = Instant::now() + max;
    blocking(|| {
        let mut m = pending();
        while let Some(p) = m.get(path) {
            if let Some((_, e)) = &p.failed {
                return Err(e.clone());
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(HANGS.into());
            }
            m = CHANGED.wait_timeout(m, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        Ok(())
    })
}

/// Beenden: höchstens `max` auf alles Ausstehende warten; Gescheitertes wird dabei gleich noch einmal versucht. `false` = etwas liegt
/// noch nicht.
pub fn settle(max: Duration) -> bool {
    struct Ending;
    impl Drop for Ending {
        fn drop(&mut self) {
            ENDING.fetch_sub(1, SeqCst);
        }
    }
    let end = Instant::now() + max;
    ENDING.fetch_add(1, SeqCst);
    let _ending = Ending;
    CHANGED.notify_all();
    blocking(|| {
        let mut m = pending();
        while !m.is_empty() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            m = CHANGED.wait_timeout(m, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        true
    })
}

fn put(path: &Path, text: Option<&[u8]>, private: bool, flush: Flush) -> io::Result<()> {
    let Some(t) = text else {
        return std::fs::remove_file(path).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) });
    };
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty() && !d.exists()) {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    write_and_rename(path, Path::new(&tmp), t, private, flush)
}

/// Faden einer Datei: schreiben, bis der jüngste Stand liegt oder ein wartender Aufrufer den Fehlschlag übernommen hat.
fn write_pending(path: &Path, me: u64) {
    let mut m = pending();
    while let Some(p) = m.get(path).filter(|p| p.writer == me) {
        let (text, private, flush, seq) = (p.want.clone(), p.private, p.flush, p.seq);
        drop(m);
        let r = put(path, text.as_deref(), private, flush);
        m = pending();
        let Some(p) = m.get_mut(path).filter(|p| p.seq == seq) else { continue };
        match r {
            Ok(()) => {
                m.remove(path);
                CHANGED.notify_all();
                return;
            }
            Err(e) => {
                let first = p.failed.replace((seq, e.to_string())).is_none();
                if p.retry && first {
                    tracing::warn!("{}: Zustand noch nicht gespeichert ({e}), wird wiederholt", path.display());
                }
                let report = p.report.take();
                CHANGED.notify_all();
                if let Some(report) = report {
                    drop(m);
                    report(&e.to_string());
                    m = pending();
                }
                let begun = Instant::now();
                while m.get(path).is_some_and(|p| p.seq == seq) {
                    let pause = if ENDING.load(SeqCst) > 0 { RETRY_AT_END } else { RETRY };
                    let left = pause.saturating_sub(begun.elapsed());
                    if left.is_zero() {
                        break;
                    }
                    m = CHANGED.wait_timeout(m, left).unwrap_or_else(PoisonError::into_inner).0;
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn ersetzt_ganz_und_laesst_bei_fehler_den_alten_stand() {
        let d = std::env::temp_dir().join(format!("dvhub-durable-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (p, t) = (d.join("a.json"), d.join("a.json.tmp"));
        replace_file(&p, &t, "alt, etwas länger", false).unwrap();
        replace_file(&p, &t, "neu", true).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "neu");
        assert!(!t.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::create_dir(&t).unwrap();
        assert!(replace_file(&p, &t, "kaputt", false).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "neu");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Hängende Platte (FIFO ohne Leser): Der Arbeitsfaden bleibt für andere frei, auch wenn es nur einen gibt.
    #[cfg(unix)]
    #[test]
    fn haengende_platte_haelt_niemanden_auf() {
        let d = std::env::temp_dir().join(format!("dvhub-durable-fifo-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (p, t) = (d.join("a.json"), d.join("a.json.tmp"));
        let _ = std::fs::remove_file(&t);
        assert!(std::process::Command::new("mkfifo").arg(&t).status().unwrap().success());
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let (an, da) = std::sync::mpsc::channel();
        let schreibt = {
            let (p, t, an) = (p.clone(), t.clone(), an.clone());
            rt.spawn(async move {
                an.send("schreibt").unwrap();
                let _ = replace_file(&p, &t, "x", false);
            })
        };
        assert_eq!(da.recv_timeout(std::time::Duration::from_secs(5)).unwrap(), "schreibt");
        rt.spawn(async move { an.send("frei").unwrap() });
        let frei = da.recv_timeout(std::time::Duration::from_secs(2));
        // Beide Enden öffnen: der Schreiber kommt durch.
        let _leser = std::fs::OpenOptions::new().read(true).write(true).open(&t).unwrap();
        rt.block_on(schreibt).unwrap();
        assert_eq!(frei, Ok("frei"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Ordner mit hängender Platte: das Schreiben von `a.json` bleibt stehen, bis der Rückgabewert `frei` aufgerufen wird.
    #[cfg(unix)]
    fn haengt(name: &str) -> (PathBuf, impl FnOnce()) {
        let d = std::env::temp_dir().join(format!("dvhub-ablage-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let tmp = d.join("a.json.tmp");
        assert!(std::process::Command::new("mkfifo").arg(&tmp).status().unwrap().success());
        (d.join("a.json"), move || {
            // Beide Enden öffnen: der Schreiber kommt durch (und scheitert am fsync der FIFO), der nächste Versuch gelingt.
            std::mem::forget(std::fs::OpenOptions::new().read(true).write(true).open(&tmp).unwrap());
            std::fs::remove_file(&tmp).unwrap();
        })
    }

    /// Wartet, bis der Inhalt auf dem Datenträger liegt.
    fn liegt(p: &Path, s: &str) {
        let end = Instant::now() + RETRY * 2;
        while std::fs::read(p).ok().as_deref() != Some(s.as_bytes()) {
            assert!(Instant::now() < end, "{} nicht nachgeholt", p.display());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn text(s: &str) -> Option<Vec<u8>> {
        Some(s.as_bytes().to_vec())
    }

    /// Mit Grenze: kurz warten, später nachholen; der jüngste Stand gewinnt und ist sofort lesbar.
    #[cfg(unix)]
    #[test]
    fn haengende_platte_mit_grenze_nur_kurz_warten_und_nachholen() {
        let (p, frei) = haengt("grenze");
        let kurz = || Some(HALT_WAIT);
        let t = Instant::now();
        assert_eq!(save(&p, text("eins"), false, &kurz).unwrap(), Saved::Later);
        for s in ["zwei", "drei"] {
            assert_eq!(save(&p, text(s), false, &kurz).unwrap(), Saved::Later);
        }
        assert!(t.elapsed() < Duration::from_millis(200), "nur der erste wartet: {:?}", t.elapsed());
        assert_eq!(read(&p).unwrap(), b"drei");
        assert!(!settle(Duration::from_millis(20)));
        frei();
        liegt(&p, "drei");
        assert_eq!(save(&p, None, false, &kurz).unwrap(), Saved::Done);
        assert_eq!(read(&p).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    /// Ohne Grenze wartet der Aufrufer auf den Datenträger, bis eine Grenze dazukommt (Not-Halt während des Wartens).
    #[cfg(unix)]
    #[test]
    fn ohne_grenze_warten_bis_eine_kommt() {
        let (p, frei) = haengt("spaeter");
        let t = Instant::now();
        let limit = || (t.elapsed() > Duration::from_millis(400)).then_some(HALT_WAIT);
        assert_eq!(save(&p, text("x"), false, &limit).unwrap(), Saved::Later);
        assert!((400..900).contains(&t.elapsed().as_millis()), "{:?}", t.elapsed());
        frei();
        liegt(&p, "x");
    }

    /// Unter einer Sperre: scheitert oder hängt das Schreiben, gilt am Ende der alte Inhalt.
    #[cfg(unix)]
    #[test]
    fn ersetzen_haengt_nicht_und_laesst_bei_fehler_den_alten_stand() {
        let d = std::env::temp_dir().join(format!("dvhub-ablage-{}-replace", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (p, tmp) = (d.join("a.json"), d.join("a.json.tmp"));
        replace(&p, b"alt".to_vec(), true, Flush::File).unwrap();
        std::fs::create_dir(&tmp).unwrap();
        assert!(replace(&p, b"neu".to_vec(), true, Flush::File).is_err());
        assert!(!pending().contains_key(&p), "nicht wiederholen, der Aufrufer weiß es");
        later(&p, text("alt"), true, Flush::File, |_| ());
        assert!(replace(&p, b"neu".to_vec(), true, Flush::File).is_err());
        assert_eq!(read(&p).unwrap(), b"alt", "der ausstehende Stand bleibt vorgemerkt");
        std::fs::remove_dir(&tmp).unwrap();
        assert!(settle(Duration::from_secs(10)));
        assert!(std::process::Command::new("mkfifo").arg(&tmp).status().unwrap().success());
        let t = Instant::now();
        assert!(replace(&p, b"neu".to_vec(), true, Flush::File).is_err_and(|e| e.to_string() == HANGS));
        assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
        let t = Instant::now();
        assert!(replace(&p, b"neuer".to_vec(), true, Flush::File).is_err());
        assert!(t.elapsed() < Duration::from_millis(500), "hängt schon: nicht noch einmal warten");
        assert_eq!(read(&p).unwrap(), b"alt");
        let _frei = std::fs::OpenOptions::new().read(true).write(true).open(&tmp).unwrap();
        std::fs::remove_file(&tmp).unwrap();
        assert!(settle(Duration::from_secs(10)));
        assert_eq!(std::fs::read(&p).unwrap(), b"alt");
    }

    /// Beenden kurz nach einem Fehlschlag: nicht die Pause abwarten, sondern gleich noch einmal schreiben.
    #[test]
    fn beenden_versucht_es_sofort_noch_einmal() {
        let d = std::env::temp_dir().join(format!("dvhub-ablage-{}-ende", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(&d);
        std::fs::write(&d, "kein Ordner").unwrap();
        let p = d.join("a.json");
        assert_eq!(save(&p, text("x"), false, &|| Some(HALT_WAIT)).unwrap(), Saved::Later);
        assert!(outcome(&p, Duration::from_secs(1)).is_err_and(|e| e != HANGS), "gescheitert");
        std::fs::remove_file(&d).unwrap();
        std::fs::create_dir_all(&d).unwrap();
        let t = Instant::now();
        while pending().contains_key(&p) && t.elapsed() < Duration::from_secs(2) {
            settle(Duration::from_millis(500));
        }
        assert_eq!(std::fs::read(&p).unwrap(), b"x", "nach {:?}", t.elapsed());
    }

    /// Fehlschlag: wer wartet, erfährt ihn, und nichts wird später doch noch geschrieben; mit Grenze wird nachgeholt.
    #[test]
    fn fehlschlag_melden_oder_nachholen() {
        let d = std::env::temp_dir().join(format!("dvhub-ablage-{}-fehler", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(&d);
        std::fs::write(&d, "kein Ordner").unwrap();
        let p = d.join("a.json");
        assert!(save(&p, text("x"), false, &|| None).is_err());
        std::fs::remove_file(&d).unwrap();
        assert_eq!(read(&p).unwrap_err().kind(), io::ErrorKind::NotFound);
        std::fs::write(&d, "kein Ordner").unwrap();
        assert_eq!(save(&p, text("y"), false, &|| Some(HALT_WAIT)).unwrap(), Saved::Later);
        std::fs::remove_file(&d).unwrap();
        liegt(&p, "y");
        // Nur vorgemerkt: der erste Fehlschlag wird gemeldet, dann nachgeholt.
        std::fs::remove_dir_all(&d).unwrap();
        std::fs::write(&d, "kein Ordner").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        later(&p, text("z"), false, Flush::Skip, move |e| tx.send(e.to_string()).unwrap());
        assert!(!rx.recv_timeout(RETRY).unwrap().is_empty());
        std::fs::remove_file(&d).unwrap();
        liegt(&p, "z");
    }
}
