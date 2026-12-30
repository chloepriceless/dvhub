//! Zustandsdateien so ersetzen, dass nach einem Stromausfall der alte oder der neue Stand daliegt, nie eine leere Datei (T9-3).

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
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
    /// Jüngster Stand, der auf dem Datenträger liegt. Geteilt mit den Wartenden: Der Eintrag verschwindet auch nach einem Fehlschlag.
    on_disk: Arc<AtomicU64>,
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
    let Some(queued) = enqueue(path, text.clone(), private, Flush::Full, None) else {
        // Kein Faden zu haben: hier schreiben.
        return blocking(|| put(path, text.as_deref(), private, Flush::Full)).map(|()| Saved::Done);
    };
    wait(path, &queued, begun, limit, true, None)
}

/// Dateien, deren Inhalt [`read_within`] gerade liest, und seit wann.
static READING: Mutex<BTreeMap<PathBuf, Instant>> = Mutex::new(BTreeMap::new());
static READ_DONE: Condvar = Condvar::new();

/// Wie [`read`], aber höchstens `max` (`None` = hängt). Das Lesen selbst lässt sich nicht abbrechen, es bleibt in seinem Faden zurück;
/// je Datei höchstens einer. Hängt der schon so lange, wartet der nächste Aufruf nicht noch einmal.
pub fn read_within(path: &Path, max: Duration) -> Option<io::Result<Vec<u8>>> {
    let reading = || READING.lock().unwrap_or_else(PoisonError::into_inner);
    let begun = Instant::now();
    blocking(|| {
        let mut m = reading();
        while let Some(since) = m.get(path) {
            let left = max.saturating_sub(since.elapsed().max(begun.elapsed()));
            if left.is_zero() {
                return None;
            }
            m = READ_DONE.wait_timeout(m, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        m.insert(path.to_path_buf(), Instant::now());
        drop(m);
        let (tx, rx) = std::sync::mpsc::channel();
        let file = path.to_path_buf();
        let started = std::thread::Builder::new().name("ablage-lesen".into()).spawn(move || {
            let r = read(&file);
            reading().remove(&file);
            READ_DONE.notify_all();
            let _ = tx.send(r);
        });
        if started.is_err() {
            // Kein Faden zu haben: hier lesen.
            reading().remove(path);
            READ_DONE.notify_all();
            return Some(read(path));
        }
        rx.recv_timeout(max.saturating_sub(begun.elapsed())).ok()
    })
}

/// Vorgemerkter Stand.
struct Queued {
    seq: u64,
    /// Seit wann die Datei aussteht.
    since: Instant,
    on_disk: Arc<AtomicU64>,
}

/// Was [`replace`] wieder vormerkt, wenn sein Stand nicht auf den Datenträger kommt.
struct Undo {
    /// Inhalt vor dem Ersetzen, `None` = keine Datei.
    before: Option<Vec<u8>>,
    /// Der Inhalt davor stand selbst noch aus: Der Datenträger schuldet ihn auch dann, wenn das Ersetzen nur scheitert.
    owed: bool,
    private: bool,
    flush: Flush,
}

/// Warten, bis dieser Stand oder ein jüngerer auf dem Datenträger liegt (der jüngere enthält den Zustand; überholt allein heißt nicht
/// gespeichert). `retry`: Scheitert er, während eine Grenze gilt, wird er im Hintergrund wiederholt.
///
/// `undo` (für [`replace`]): Liegt der Stand am Ende nicht, wird der Inhalt davor wieder vorgemerkt, solange kein anderer einen jüngeren
/// Stand eingetragen hat. Entschieden und eingetragen wird unter derselben Sperre: Dazwischen kann niemand einen Stand eintragen oder
/// fertig schreiben, den der alte Inhalt dann verdrängte (R3-1-6).
fn wait(
    path: &Path,
    queued: &Queued,
    begun: Instant,
    limit: &(dyn Fn() -> Option<Duration> + Sync),
    retry: bool,
    undo: Option<&Undo>,
) -> io::Result<Saved> {
    let seq = queued.seq;
    blocking(|| {
        loop {
            let limit = limit();
            let mut m = pending();
            if queued.on_disk.load(SeqCst) >= seq {
                return Ok(Saved::Done);
            }
            let superseded = || io::Error::other("der jüngere Stand derselben Datei wurde nicht gespeichert");
            let Some(p) = m.get_mut(path) else {
                // Weg, ohne dass etwas liegt: Der Auftraggeber des jüngeren Stands hat dessen Fehlschlag übernommen.
                if let Some(u) = undo.filter(|u| u.owed) {
                    put_back(&mut m, path, u);
                }
                return Err(superseded());
            };
            let mine = p.seq == seq;
            if !mine {
                if p.failed.is_some() {
                    return Err(superseded());
                }
            } else if let Some((_, e)) = p.failed.clone().filter(|(n, _)| *n == seq) {
                if retry && limit.is_some() {
                    p.retry = true;
                    return Ok(Saved::Later);
                }
                match undo.filter(|u| u.owed) {
                    // Der Eintrag bleibt und trägt wieder den Inhalt davor.
                    Some(u) => put_back(&mut m, path, u),
                    None => {
                        m.remove(path);
                        CHANGED.notify_all();
                    }
                }
                return Err(io::Error::other(e));
            }
            if limit.is_some_and(|d| begun.elapsed() >= d || begun.duration_since(queued.since) >= d) {
                // Einen jüngeren Stand führt sein eigener Auftraggeber.
                match undo.filter(|_| mine) {
                    // Was noch unterwegs ist, wird später wieder durch den Inhalt davor ersetzt.
                    Some(u) => put_back(&mut m, path, u),
                    None => p.retry |= mine,
                }
                return Ok(Saved::Later);
            }
            let step = limit.map_or(HALT_WAIT, |d| d.saturating_sub(begun.elapsed()).min(HALT_WAIT));
            drop(CHANGED.wait_timeout(m, step).unwrap_or_else(PoisonError::into_inner));
        }
    })
}

/// Datei ersetzen und wissen, ob es gelang, auch unter einer Sperre: wartet höchstens [`REPLACE_WAIT`], bei schon länger hängendem
/// Datenträger gar nicht. Bei `Err` gilt der alte Inhalt weiter; was noch unterwegs war, wird später wieder durch ihn ersetzt. Hat
/// inzwischen ein anderer Auftraggeber einen jüngeren Stand vorgemerkt oder geschrieben, gilt stattdessen der.
pub fn replace(path: &Path, text: Vec<u8>, private: bool, flush: Flush) -> io::Result<()> {
    replace_within(path, text, private, flush, &|| Some(REPLACE_WAIT))
}

/// Wie [`replace`], für einen Stand, der von einem Zustand des Aufrufers abhängt: `still` gibt die Sperre dieses Zustands, solange der
/// Stand gilt, sonst `None` (nichts eingetragen, `Ok(false)`). Eingetragen wird unter dieser Sperre, gewartet ohne sie: Was der Aufrufer
/// unter derselben Sperre vormerkt, steht in fester Reihenfolge dazu und wird nicht überholt (R3-1-7).
pub fn replace_under<G>(path: &Path, text: Vec<u8>, private: bool, flush: Flush, still: impl FnOnce() -> Option<G>) -> io::Result<bool> {
    Replacing::read(path, private, flush, &|| Some(REPLACE_WAIT))?.enter(text, still)
}

fn replace_within(
    path: &Path,
    text: Vec<u8>,
    private: bool,
    flush: Flush,
    limit: &(dyn Fn() -> Option<Duration> + Sync),
) -> io::Result<()> {
    Replacing::read(path, private, flush, limit)?.enter(text, || Some(())).map(|_| ())
}

/// Ein Ersetzen nach dem Lesen des alten Inhalts.
struct Replacing<'a> {
    path: &'a Path,
    private: bool,
    flush: Flush,
    limit: &'a (dyn Fn() -> Option<Duration> + Sync),
    begun: Instant,
    /// Inhalt auf dem Datenträger (`Some(None)` = keine Datei, `None` = nicht lesbar: dann wird nichts zurückgelegt).
    read: Option<Option<Vec<u8>>>,
}

impl<'a> Replacing<'a> {
    fn read(path: &'a Path, private: bool, flush: Flush, limit: &'a (dyn Fn() -> Option<Duration> + Sync)) -> io::Result<Self> {
        let begun = Instant::now();
        let read = match read_within(path, limit().unwrap_or(REPLACE_WAIT)) {
            None => return Err(io::Error::other(HANGS)),
            Some(Ok(t)) => Some(Some(t)),
            Some(Err(e)) if e.kind() == io::ErrorKind::NotFound => Some(None),
            Some(Err(_)) => None,
        };
        Ok(Self { path, private, flush, limit, begun, read })
    }

    /// Eintragen und warten; `still` siehe [`replace_under`]. `false` = nicht eingetragen.
    fn enter<G>(self, text: Vec<u8>, still: impl FnOnce() -> Option<G>) -> io::Result<bool> {
        let Self { path, private, flush, limit, begun, read } = self;
        let (queued, undo) = {
            let Some(held) = still() else { return Ok(false) };
            let mut m = pending();
            // Steht beim Eintragen ein Stand aus, ist er der Inhalt davor, auch wenn er erst nach dem Lesen dazukam. Einen ausstehenden
            // Stand darf auch ein gescheiterter Versuch nicht verdrängen.
            let owed = m.get(path).map(|p| p.want.clone());
            let (queued, fresh) = enter(&mut m, path, Some(text.clone()), private, flush, None);
            if fresh && !start(&mut m, path, queued.seq) {
                drop(m);
                drop(held);
                return blocking(|| put(path, Some(&text), private, flush)).map(|()| true);
            }
            let undo = match owed {
                Some(before) => Some(Undo { before, owed: true, private, flush }),
                None => read.map(|before| Undo { before, owed: false, private, flush }),
            };
            drop(m);
            drop(held);
            (queued, undo)
        };
        CHANGED.notify_all();
        match wait(path, &queued, begun, limit, false, undo.as_ref())? {
            Saved::Done => Ok(true),
            Saved::Later => Err(io::Error::other(HANGS)),
        }
    }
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

/// Neuen Stand eintragen und, wenn für die Datei noch keiner läuft, den Schreibfaden starten. `None` = kein Faden zu haben, nichts vorgemerkt.
fn enqueue(path: &Path, text: Option<Vec<u8>>, private: bool, flush: Flush, report: Option<Report>) -> Option<Queued> {
    let mut m = pending();
    let (queued, fresh) = enter(&mut m, path, text, private, flush, report);
    let entered = !fresh || start(&mut m, path, queued.seq);
    drop(m);
    CHANGED.notify_all();
    entered.then_some(queued)
}

/// Unter der Sperre: neuen Stand eintragen. `true` = der Eintrag ist neu und braucht einen Faden ([`start`]).
fn enter(
    m: &mut BTreeMap<PathBuf, Pending>,
    path: &Path,
    text: Option<Vec<u8>>,
    private: bool,
    flush: Flush,
    report: Option<Report>,
) -> (Queued, bool) {
    // Unter der Sperre: Die höhere Nummer ist immer der später eingetragene Stand.
    let seq = SEQ.fetch_add(1, SeqCst);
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
        on_disk: Arc::default(),
    });
    (p.want, p.private, p.flush, p.seq, p.failed) = (text, private, flush, seq, None);
    (p.retry, p.report) = (report.is_some(), report);
    (Queued { seq, since: p.since, on_disk: p.on_disk.clone() }, fresh)
}

/// Unter der Sperre: für einen neuen Eintrag den Schreibfaden starten. `false` = kein Faden zu haben, der Eintrag ist wieder weg.
fn start(m: &mut BTreeMap<PathBuf, Pending>, path: &Path, seq: u64) -> bool {
    let file = path.to_path_buf();
    let started = std::thread::Builder::new().name("ablage".into()).spawn(move || write_pending(&file, seq)).is_ok();
    if !started {
        m.remove(path);
    }
    started
}

/// Unter der Sperre: den Inhalt von vor [`replace`] wieder vormerken. Er wird wiederholt, bis er liegt.
fn put_back(m: &mut BTreeMap<PathBuf, Pending>, path: &Path, u: &Undo) {
    let (queued, fresh) = enter(m, path, u.before.clone(), u.private, u.flush, Some(Box::new(|_| ())));
    if fresh && !start(m, path, queued.seq) {
        tracing::warn!("{}: alter Stand nicht wieder vorgemerkt (kein Faden zu haben)", path.display());
    }
    CHANGED.notify_all();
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
        if let Some(p) = m.get(path).filter(|p| p.writer == me && r.is_ok()) {
            p.on_disk.store(seq, SeqCst);
        }
        let Some(p) = m.get_mut(path).filter(|p| p.seq == seq) else {
            CHANGED.notify_all();
            continue;
        };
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
        assert_eq!(da.recv_timeout(std::time::Duration::from_secs(30)).unwrap(), "schreibt");
        rt.spawn(async move { an.send("frei").unwrap() });
        let frei = da.recv_timeout(std::time::Duration::from_secs(30));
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
            // Beide Enden öffnen: der Schreiber kommt durch (und scheitert am fsync der FIFO), der nächste Versuch gelingt. Erst löschen,
            // wenn etwas ankam: Sein Faden läuft auf einem vollen Rechner womöglich noch gar nicht und fände sonst keine FIFO mehr vor.
            let mut fifo = std::fs::OpenOptions::new().read(true).write(true).open(&tmp).unwrap();
            assert!(std::io::Read::read(&mut fifo, &mut [0; 1]).unwrap() > 0);
            std::mem::forget(fifo);
            std::fs::remove_file(&tmp).unwrap();
        })
    }

    /// Wartet, bis der Inhalt auf dem Datenträger liegt.
    fn liegt(p: &Path, s: &str) {
        let end = Instant::now() + RETRY * 12;
        while std::fs::read(p).ok().as_deref() != Some(s.as_bytes()) {
            assert!(Instant::now() < end, "{} nicht nachgeholt", p.display());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Feste Grenze, die ihre Abfragen zählt: genau eine = der Aufruf hat gar nicht gewartet. So hängt kein Test an der Rechnerlast.
    fn zaehlt(d: Duration) -> (std::sync::Arc<AtomicUsize>, impl Fn() -> Option<Duration> + Sync) {
        let runden = std::sync::Arc::new(AtomicUsize::new(0));
        let r = runden.clone();
        (runden, move || {
            r.fetch_add(1, SeqCst);
            Some(d)
        })
    }

    /// Wartet, bis zu `p` nichts mehr aussteht. Nicht [`settle`] allein: das wartet auch auf die hängenden Dateien der anderen Tests.
    fn erledigt(p: &Path) {
        let end = Instant::now() + RETRY * 12;
        while pending().contains_key(p) {
            assert!(Instant::now() < end, "{} steht noch aus", p.display());
            settle(Duration::from_millis(100));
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
        let (runden, kurz) = zaehlt(HALT_WAIT);
        assert_eq!(save(&p, text("eins"), false, &kurz).unwrap(), Saved::Later);
        assert!(runden.swap(0, SeqCst) > 1, "der erste wartet");
        std::thread::sleep(HALT_WAIT); // sicher länger offen als die Grenze
        for s in ["zwei", "drei"] {
            assert_eq!(save(&p, text(s), false, &kurz).unwrap(), Saved::Later);
            assert_eq!(runden.swap(0, SeqCst), 1, "{s}: hängt schon, nicht noch einmal warten");
        }
        assert_eq!(read(&p).unwrap(), b"drei");
        assert!(!settle(Duration::from_millis(20)));
        frei();
        liegt(&p, "drei");
        erledigt(&p); // die Datei liegt schon, der Eintrag steht noch bis nach dem `fsync` des Ordners
        assert_eq!(save(&p, None, false, &kurz).unwrap(), Saved::Done);
        assert_eq!(read(&p).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    /// Ohne Grenze wartet der Aufrufer auf den Datenträger, bis eine Grenze dazukommt (Not-Halt während des Wartens).
    #[cfg(unix)]
    #[test]
    fn ohne_grenze_warten_bis_eine_kommt() {
        let (p, frei) = haengt("spaeter");
        let runden = AtomicUsize::new(0);
        let limit = || (runden.fetch_add(1, SeqCst) >= 5).then_some(HALT_WAIT);
        assert_eq!(save(&p, text("x"), false, &limit).unwrap(), Saved::Later);
        assert!(runden.load(SeqCst) > 5, "ohne Grenze gewartet, dann die Grenze bemerkt");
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
        erledigt(&p);
        assert!(std::process::Command::new("mkfifo").arg(&tmp).status().unwrap().success());
        let (runden, kurz) = zaehlt(HALT_WAIT);
        assert!(replace_within(&p, b"neu".to_vec(), true, Flush::File, &kurz).is_err_and(|e| e.to_string() == HANGS));
        assert!(runden.swap(0, SeqCst) > 2, "gewartet, aber nur bis zur Grenze");
        std::thread::sleep(HALT_WAIT); // sicher länger offen als die Grenze
        assert!(replace_within(&p, b"neuer".to_vec(), true, Flush::File, &kurz).is_err());
        assert_eq!(runden.load(SeqCst), 2, "je eine Abfrage für Lesen und Schreiben: hängt schon, nicht noch einmal warten");
        assert!(replace(&p, b"neuer".to_vec(), true, Flush::File).is_err(), "auch mit der echten Grenze");
        assert_eq!(read(&p).unwrap(), b"alt");
        let _frei = std::fs::OpenOptions::new().read(true).write(true).open(&tmp).unwrap();
        std::fs::remove_file(&tmp).unwrap();
        erledigt(&p);
        assert_eq!(std::fs::read(&p).unwrap(), b"alt");
    }

    /// R2-1-2: Die Platte hängt, ein Ersetzen läuft in die Frist, und inzwischen hat ein anderer Auftraggeber einen jüngeren Stand
    /// vorgemerkt (hier: löschen, wie beim Trennen der Datenspende). Der gilt; der alte Inhalt kommt nicht zurück.
    #[cfg(unix)]
    #[test]
    fn abgelaufenes_ersetzen_laesst_den_juengeren_stand() {
        let (p, frei) = haengt("juenger");
        let (runden, kurz) = zaehlt(HALT_WAIT);
        assert_eq!(save(&p, text("alt"), true, &kurz).unwrap(), Saved::Later);
        std::thread::sleep(HALT_WAIT * 4); // der Schreibfaden hängt jetzt sicher an der Platte
        runden.store(0, SeqCst);
        let trennt = || {
            if runden.load(SeqCst) == 1 {
                later(&p, None, true, Flush::File, |_| ());
            }
            kurz()
        };
        let r = replace_within(&p, b"neu".to_vec(), true, Flush::File, &trennt);
        assert_eq!(r.map_err(|e| e.to_string()), Err(HANGS.to_owned()));
        assert_eq!(read(&p).unwrap_err().kind(), io::ErrorKind::NotFound, "der jüngere Stand gilt");
        frei();
        erledigt(&p);
        assert!(!p.exists(), "die Datei bleibt gelöscht");
    }

    /// R3-1-6: Das Ersetzen lief in die Frist, während der jüngere Stand eines anderen ausstand. Ist der inzwischen geschrieben und
    /// sein Eintrag weg, kommt der alte Inhalt trotzdem nicht zurück.
    #[cfg(unix)]
    #[test]
    fn abgelaufenes_ersetzen_laesst_auch_den_schon_geschriebenen_juengeren_stand() {
        let (p, frei) = haengt("juenger-fertig");
        let queued = enqueue(&p, text("neu"), true, Flush::File, None).unwrap();
        std::thread::sleep(HALT_WAIT * 4); // der Schreibfaden hängt jetzt sicher an der Platte
        later(&p, None, true, Flush::File, |_| ());
        let undo = Undo { before: text("alt"), owed: false, private: true, flush: Flush::File };
        assert_eq!(wait(&p, &queued, Instant::now(), &|| Some(Duration::ZERO), false, Some(&undo)).unwrap(), Saved::Later);
        assert_eq!(read(&p).unwrap_err().kind(), io::ErrorKind::NotFound, "der jüngere Stand gilt, nichts zurückgelegt");
        frei();
        erledigt(&p);
        assert!(!p.exists(), "die Datei bleibt gelöscht");
    }

    /// R3-1-7: Gilt der Stand des Aufrufers nicht mehr, wird nichts eingetragen. Sonst wird unter seiner Sperre eingetragen und ohne
    /// sie gewartet: Solange die Platte hängt, ist die Sperre frei.
    #[cfg(unix)]
    #[test]
    fn ersetzen_unter_sperre_traegt_nur_geltendes_ein_und_wartet_ohne_sie() {
        let (p, frei) = haengt("unter-sperre");
        assert!(!replace_under(&p, b"verfallen".to_vec(), true, Flush::File, || None::<()>).unwrap());
        assert!(!pending().contains_key(&p), "nichts vorgemerkt");
        let sperre = Arc::new(Mutex::new(()));
        let schreibt = {
            let (p, sperre) = (p.clone(), sperre.clone());
            std::thread::spawn(move || replace_under(&p, b"neu".to_vec(), true, Flush::File, || sperre.lock().ok()))
        };
        let end = Instant::now() + RETRY * 12;
        while !pending().contains_key(&p) {
            assert!(Instant::now() < end, "nicht eingetragen");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Der Eintrag ist einen Augenblick früher zu sehen, als die Sperre frei wird. Hielte sie das Warten über, wäre sie erst nach
        // `REPLACE_WAIT` frei.
        let end = Instant::now() + REPLACE_WAIT / 2;
        while sperre.try_lock().is_err() {
            assert!(Instant::now() < end, "eingetragen, aber die Sperre ist nicht frei");
            std::thread::sleep(Duration::from_millis(1));
        }
        frei();
        assert!(schreibt.join().unwrap().is_err(), "der erste Versuch scheitert am fsync der FIFO");
        erledigt(&p);
        assert!(!p.exists(), "der alte Stand (keine Datei) gilt weiter");
    }

    /// Kommt zwischen dem Lesen des alten Inhalts und dem Eintragen ein Stand eines anderen dazu, ist der der Inhalt davor: Scheitert
    /// das Ersetzen, bleibt er vorgemerkt, nicht der früher gelesene.
    #[test]
    fn gescheitertes_ersetzen_legt_den_stand_zurueck_der_beim_eintragen_ausstand() {
        let d = std::env::temp_dir().join(format!("dvhub-ablage-{}-dazwischen", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (p, tmp) = (d.join("a.json"), d.join("a.json.tmp"));
        std::fs::create_dir(&tmp).unwrap();
        later(&p, text("dazwischen"), true, Flush::File, |_| ());
        let lang = || Some(RETRY * 12);
        let r = Replacing { path: &p, private: true, flush: Flush::File, limit: &lang, begun: Instant::now(), read: Some(text("gelesen")) };
        assert!(r.enter(b"neu".to_vec(), || Some(())).is_err());
        assert_eq!(read(&p).unwrap(), b"dazwischen");
        std::fs::remove_dir(&tmp).unwrap();
        liegt(&p, "dazwischen");
    }

    /// R2-1-2, zweiter Weg: Es stand schon ein Stand aus, das Ersetzen scheitert, und inzwischen hat ein anderer einen jüngeren
    /// vorgemerkt. Der bleibt; der ältere ausstehende verdrängt ihn nicht.
    #[test]
    fn gescheitertes_ersetzen_verdraengt_keinen_juengeren_stand() {
        let d = std::env::temp_dir().join(format!("dvhub-ablage-{}-juenger-fehler", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (p, tmp) = (d.join("a.json"), d.join("a.json.tmp"));
        std::fs::create_dir(&tmp).unwrap();
        later(&p, text("alt"), true, Flush::File, |_| ());
        let (runden, lang) = zaehlt(RETRY * 12);
        let juenger = || {
            if runden.load(SeqCst) == 1 {
                later(&p, text("jung"), true, Flush::File, |_| ());
            }
            lang()
        };
        assert!(replace_within(&p, b"neu".to_vec(), true, Flush::File, &juenger).is_err());
        assert_eq!(read(&p).unwrap(), b"jung", "der jüngere Stand bleibt vorgemerkt");
        std::fs::remove_dir(&tmp).unwrap();
        liegt(&p, "jung");
    }

    /// C-7: Schon das Lesen des alten Inhalts hängt (Zieldatei = FIFO ohne Schreiber). Der Aufrufer hält eine Sperre: nach der Grenze
    /// zurück, ohne die Datei anzufassen; der nächste wartet nicht noch einmal.
    #[cfg(unix)]
    #[test]
    fn ersetzen_haengt_nicht_beim_lesen_des_alten_stands() {
        let d = std::env::temp_dir().join(format!("dvhub-ablage-{}-lesen", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("a.json");
        assert!(std::process::Command::new("mkfifo").arg(&p).status().unwrap().success());
        let (tx, rx) = std::sync::mpsc::channel();
        let ziel = p.clone();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let _ = tx.send(replace(&ziel, b"neu".to_vec(), true, Flush::File).map_err(|e| e.to_string()));
            }
        });
        for n in ["erster", "zweiter"] {
            assert_eq!(rx.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| panic!("{n} Aufruf hängt")), Err(HANGS.to_owned()));
        }
        assert!(!pending().contains_key(&p) && !d.join("a.json.tmp").exists(), "nichts geschrieben, nichts vorgemerkt");
        // Die Karte antwortet wieder: Lesen endet, Ersetzen geht.
        drop(std::fs::OpenOptions::new().write(true).open(&p).unwrap());
        let end = Instant::now() + RETRY * 12;
        while READING.lock().unwrap().contains_key(&p) {
            assert!(Instant::now() < end, "Lesen endet nicht");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_file(&p).unwrap();
        replace(&p, b"neu".to_vec(), true, Flush::File).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"neu");
    }

    /// Gleichzeitige Aufrufe für dieselbe Datei warten aufeinander, statt sich als „hängt“ abzuweisen.
    #[test]
    fn gleichzeitiges_ersetzen_gelingt() {
        let d = std::env::temp_dir().join(format!("dvhub-ablage-{}-zugleich", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("a.json");
        let lang = || Some(RETRY * 12);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..20 {
                        replace_within(&p, b"neu".to_vec(), true, Flush::Skip, &lang).unwrap();
                    }
                });
            }
        });
        assert_eq!(std::fs::read(&p).unwrap(), b"neu");
    }

    /// C-5: Ein jüngerer Stand derselben Datei kommt dazu, während die Platte hängt. Gespeichert ist deshalb noch nichts.
    #[cfg(unix)]
    #[test]
    fn ueberholt_heisst_nicht_gespeichert() {
        let (p, frei) = haengt("ueberholt");
        let (runden, kurz) = zaehlt(HALT_WAIT);
        let ueberholt = || {
            if runden.load(SeqCst) == 1 {
                later(&p, text("zwei"), false, Flush::Full, |_| ());
            }
            kurz()
        };
        assert_eq!(save(&p, text("eins"), false, &ueberholt).unwrap(), Saved::Later);
        let halt = || {
            later(&p, text("vier"), false, Flush::Full, |_| ());
            true
        };
        assert!(secure(&p, b"drei".to_vec(), false, &halt).is_err(), "liegt nicht auf dem Datenträger");
        frei();
        liegt(&p, "vier");
    }

    /// Überholt, und auch der jüngere Stand scheitert: wer auf den älteren wartet, erfährt es, statt „gespeichert“ zu hören.
    #[test]
    fn ueberholt_und_gescheitert_meldet_den_fehler() {
        let d = std::env::temp_dir().join(format!("dvhub-ablage-{}-ueberholt-fehler", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(&d);
        std::fs::write(&d, "kein Ordner").unwrap();
        let p = d.join("a.json");
        let erste = AtomicUsize::new(0);
        let limit = || {
            if erste.fetch_add(1, SeqCst) == 0 {
                later(&p, text("zwei"), false, Flush::Full, |_| ());
            }
            None
        };
        assert!(save(&p, text("eins"), false, &limit).is_err());
        std::fs::remove_file(&d).unwrap();
        liegt(&p, "zwei");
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
        while pending().contains_key(&p) && t.elapsed() < RETRY - Duration::from_secs(1) {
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
        assert!(!rx.recv_timeout(RETRY * 12).unwrap().is_empty());
        std::fs::remove_file(&d).unwrap();
        liegt(&p, "z");
    }
}
