//! Datenträger, die DVhub betreffen, ihr Füllstand und ihr Wachstum (Node `services/storage-mounts.js` @84694cce).
//!
//! Messung über `rustix::fs::statfs` – dieselben Felder wie Node `fs.statfsSync` (libuv liest unter
//! Linux `statfs`: `f_blocks`, `f_bsize`, `f_bavail`, `f_files`, `f_ffree`, `f_type`). Die Gerätenummer kommt aus
//! `std::os::unix::fs::MetadataExt::dev`.

use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

pub const SAMPLES_FILE: &str = "storage-samples.json";
pub const DEFAULT_DB_VOLUME_DIR: &str = "/run/dvhub-dbvol";
const MAX_SAMPLES: usize = 35;
const MB: f64 = 1_048_576.0;
const ROLE_ORDER: [&str; 4] = ["db", "data", "system", "logs"];
const OVERLAYFS_MAGIC: u64 = 0x794c_7630;

/// Rohwerte von statfs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StatfsRaw {
    pub blocks: f64,
    pub bsize: f64,
    pub bavail: f64,
    pub files: f64,
    pub ffree: f64,
    pub fs_type: u64,
}

/// Messen (austauschbar für Tests).
pub trait Fs: Send + Sync {
    fn statfs(&self, p: &Path) -> Option<StatfsRaw>;
    fn dev(&self, p: &Path) -> Option<String>;
    fn exists(&self, p: &Path) -> bool {
        p.exists()
    }
}

/// Echte Messung (siehe Modulkopf).
pub struct SysStatfs;

impl Fs for SysStatfs {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[allow(clippy::unnecessary_cast, clippy::cast_lossless)] // Feldtypen je Ziel verschieden (i32/i64/u64)
    fn statfs(&self, p: &Path) -> Option<StatfsRaw> {
        let s = rustix::fs::statfs(p).ok()?;
        Some(StatfsRaw {
            blocks: s.f_blocks as f64,
            bsize: s.f_bsize as f64,
            bavail: s.f_bavail as f64,
            files: s.f_files as f64,
            ffree: s.f_ffree as f64,
            // libuv: `uint64_t f_type = buf.f_type` (vorzeichenbehaftet erweitert wie dort).
            fs_type: s.f_type as i64 as u64,
        })
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    #[allow(clippy::unnecessary_cast, clippy::cast_lossless)]
    fn statfs(&self, p: &Path) -> Option<StatfsRaw> {
        let s = rustix::fs::statvfs(p).ok()?;
        Some(StatfsRaw {
            blocks: s.f_blocks as f64,
            bsize: s.f_bsize as f64,
            bavail: s.f_bavail as f64,
            files: s.f_files as f64,
            ffree: s.f_ffree as f64,
            fs_type: 0,
        })
    }
    fn dev(&self, p: &Path) -> Option<String> {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(p).ok().map(|m| m.dev().to_string())
    }
}

/// Ein Kandidat (Rolle + Pfad).
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub role: &'static str,
    pub path: PathBuf,
    pub assumed: bool,
}

/// Node `mountCandidates`.
pub fn mount_candidates(
    container: bool,
    data_dir: Option<&Path>,
    pg_data_dir: Option<&Path>,
    db_volume_dir: Option<&Path>,
    fs: &dyn Fs,
) -> Vec<Candidate> {
    let mut out = Vec::new();
    let c = |role, p: &Path, assumed| Candidate { role, path: p.to_path_buf(), assumed };
    if container {
        match db_volume_dir.filter(|d| fs.exists(d)) {
            Some(d) => out.push(c("db", d, false)),
            None => out.push(c("db", Path::new("/"), true)),
        }
    } else if let Some(p) = pg_data_dir {
        out.push(c("db", p, false));
    }
    if let Some(d) = data_dir {
        out.push(c("data", d, false));
    }
    out.push(c("system", Path::new("/"), false));
    if !container {
        out.push(c("logs", Path::new("/var/log"), false));
    }
    out
}

/// Messung eines Pfads (Node `statPath`).
#[derive(Debug, Clone, PartialEq)]
pub struct Measured {
    pub measured_path: PathBuf,
    pub dev: Option<String>,
    pub total_mb: f64,
    pub free_mb: f64,
    pub free_pct: Option<f64>,
    pub overlay: bool,
    raw: StatfsRaw,
}

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn resolve(p: &Path) -> PathBuf {
    let base = if p.is_absolute() { PathBuf::new() } else { std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")) };
    let mut out = if p.is_absolute() { PathBuf::from("/") } else { base };
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Normal(x) => out.push(x),
            _ => {}
        }
    }
    out
}

/// Node `statPath`: statfs auf den Pfad, sonst auf den nächsten Elternordner derselben Platte (gleiches st_dev).
pub fn stat_path(p: &Path, fs: &dyn Fs) -> Option<Measured> {
    let want = resolve(if p.as_os_str().is_empty() { Path::new("/") } else { p });
    let want_dev = fs.dev(&want);
    let mut cur = want.clone();
    loop {
        if let Some(s) = fs.statfs(&cur) {
            let dev = fs.dev(&cur);
            if cur != want && (want_dev.is_none() || dev != want_dev) {
                return None;
            }
            let total_mb = js_round(s.blocks * s.bsize / MB);
            let free_mb = js_round(s.bavail * s.bsize / MB);
            return Some(Measured {
                measured_path: cur,
                dev,
                total_mb,
                free_mb,
                free_pct: (total_mb > 0.0).then(|| js_round(free_mb / total_mb * 1000.0) / 10.0),
                overlay: s.fs_type == OVERLAYFS_MAGIC,
                raw: s,
            });
        }
        let up = cur.parent().map(Path::to_path_buf)?;
        if up == cur {
            return None;
        }
        cur = up;
    }
}

/// Ein Datenträger mit allen Rollen (Node-Form wie `measureMounts`).
#[derive(Debug, Clone, PartialEq)]
pub struct Mount {
    pub key: String,
    pub devs: Vec<String>,
    pub roles: Vec<String>,
    pub paths: Vec<PathBuf>,
    pub total_mb: f64,
    pub free_mb: f64,
    pub free_pct: Option<f64>,
    pub used_mb: f64,
    pub db_assumed: bool,
    raw: StatfsRaw,
    overlay: bool,
}

impl Mount {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("key".into(), json!(self.key));
        m.insert("devs".into(), json!(self.devs));
        m.insert("roles".into(), json!(self.roles));
        m.insert("paths".into(), json!(self.paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>()));
        m.insert("totalMb".into(), crate::rows::js_num(self.total_mb));
        m.insert("freeMb".into(), crate::rows::js_num(self.free_mb));
        m.insert("freePct".into(), self.free_pct.map(crate::rows::js_num).unwrap_or(Value::Null));
        m.insert("usedMb".into(), crate::rows::js_num(self.used_mb));
        if self.db_assumed {
            m.insert("dbAssumed".into(), json!(true));
        }
        Value::Object(m)
    }
}

/// Node `measureMounts`.
pub fn measure_mounts(candidates: &[Candidate], fs: &dyn Fs) -> Vec<Mount> {
    let mut groups: Vec<Mount> = Vec::new();
    for c in candidates {
        let Some(m) = stat_path(&c.path, fs) else { continue };
        let key = m.dev.clone().unwrap_or_else(|| format!("path:{}", m.measured_path.to_string_lossy()));
        if let Some(hit) = groups.iter_mut().find(|g| g.key == key) {
            if let Some(d) = &m.dev
                && !hit.devs.contains(d)
            {
                hit.devs.push(d.clone());
            }
            if !hit.roles.iter().any(|r| r == c.role) {
                hit.roles.push(c.role.into());
            }
            if !hit.paths.contains(&c.path) {
                hit.paths.push(c.path.clone());
            }
            if c.assumed && c.role == "db" {
                hit.db_assumed = true;
            }
            continue;
        }
        groups.push(Mount {
            key,
            devs: m.dev.clone().into_iter().collect(),
            roles: vec![c.role.into()],
            paths: vec![c.path.clone()],
            total_mb: m.total_mb,
            free_mb: m.free_mb,
            free_pct: m.free_pct,
            used_mb: (m.total_mb - m.free_mb).max(0.0),
            db_assumed: c.assumed && c.role == "db",
            raw: m.raw,
            overlay: m.overlay,
        });
    }
    let same = |a: &StatfsRaw, b: &StatfsRaw| {
        a.blocks == b.blocks
            && a.bsize == b.bsize
            && a.files.is_finite()
            && a.files > 0.0
            && a.files == b.files
            && a.ffree.is_finite()
            && (a.ffree - b.ffree).abs() <= 64.0
            && (a.bavail - b.bavail).abs() <= 16f64.max(a.blocks * 0.001)
    };
    let mut merged = vec![false; groups.len()];
    for o in 0..groups.len() {
        if !groups[o].overlay {
            continue;
        }
        let Some(t) = (0..groups.len()).find(|&g| g != o && !merged[g] && !groups[g].overlay && same(&groups[g].raw, &groups[o].raw))
        else {
            continue;
        };
        let src = groups[o].clone();
        let twin = &mut groups[t];
        for r in src.roles {
            if !twin.roles.contains(&r) {
                twin.roles.push(r);
            }
        }
        for p in src.paths {
            if !twin.paths.contains(&p) {
                twin.paths.push(p);
            }
        }
        for d in src.devs {
            if !twin.devs.contains(&d) {
                twin.devs.push(d);
            }
        }
        if src.db_assumed {
            twin.db_assumed = true;
        }
        merged[o] = true;
    }
    let rank = |m: &Mount| m.roles.iter().map(|r| ROLE_ORDER.iter().position(|x| x == r).unwrap_or(usize::MAX)).min().unwrap_or(usize::MAX);
    let mut out: Vec<Mount> = groups.into_iter().zip(merged).filter(|(_, m)| !m).map(|(g, _)| g).collect();
    out.sort_by_key(|m| rank(m));
    out
}

/// Node `mountFor`.
pub fn mount_for<'a>(mounts: &'a [Mount], role: &str) -> Option<&'a Mount> {
    mounts.iter().find(|m| m.roles.iter().any(|r| r == role))
}

/// Node `readPgDataDirectory` (nativ, sudo-Regel aus install.sh; nie werfend, 5 s Zeitlimit).
pub async fn read_pg_data_directory(port: u16, name: &str, host: &str) -> Option<PathBuf> {
    let host = if host.starts_with('/') { host.to_string() } else { "/var/run/postgresql".into() };
    let fut = tokio::process::Command::new("sudo")
        .args([
            "-n",
            "-u",
            "postgres",
            "/usr/bin/psql",
            "-X",
            "-h",
            &host,
            "-p",
            &port.to_string(),
            "-d",
            name,
            "-At",
            "-c",
            "SHOW data_directory",
        ])
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(std::time::Duration::from_secs(5), fut).await.ok()?.ok()?;
    let line = String::from_utf8_lossy(&out.stdout).trim().lines().next().unwrap_or_default().trim().to_string();
    (out.status.success() && line.starts_with('/')).then(|| PathBuf::from(line))
}

// --- Wachstum ------------------------------------------------------------------------------------------------------

/// Node `readSamples`.
pub fn read_samples(data_dir: Option<&Path>) -> Vec<Value> {
    let Some(d) = data_dir else { return Vec::new() };
    let Ok(t) = std::fs::read_to_string(d.join(SAMPLES_FILE)) else { return Vec::new() };
    let Ok(j) = serde_json::from_str::<Value>(&t) else { return Vec::new() };
    j.get("samples")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|s| s.get("day").is_some_and(Value::is_string)).cloned().collect())
        .unwrap_or_default()
}

/// Node `writeSamples` (`JSON.stringify(x, null, 1)` + Zeilenende, über `.tmp`).
pub fn write_samples(data_dir: Option<&Path>, samples: &[Value]) -> bool {
    dvhub_core::disk::blocking(|| {
        let Some(d) = data_dir else { return false };
        let f = d.join(SAMPLES_FILE);
        let tmp = d.join(format!("{SAMPLES_FILE}.tmp"));
        let text = format!("{}\n", stringify_indent1(&json!({"version": 1, "samples": samples})));
        std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &f)).is_ok()
    })
}

/// `JSON.stringify(v, null, 1)`.
fn stringify_indent1(v: &Value) -> String {
    use serde::Serialize;
    let mut buf = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, serde_json::ser::PrettyFormatter::with_indent(b" "));
    if v.serialize(&mut ser).is_err() {
        return String::new();
    }
    String::from_utf8(buf).unwrap_or_default()
}

/// Node `recordSample`.
pub fn record_sample(samples: &[Value], day: &str, mounts: &[Mount], db_mb: Option<f64>) -> Vec<Value> {
    let mut used = Map::new();
    for m in mounts {
        for r in &m.roles {
            used.insert(r.clone(), crate::rows::js_num(m.used_mb));
        }
    }
    let entry = json!({"day": day, "used": used, "dbMb": db_mb.filter(|x| x.is_finite()).map(crate::rows::js_num)});
    // Nur frühere Tage behalten: Ein Punkt aus der Zukunft (Uhr sprang vor) stünde sonst für immer am Ende, und das
    // Wachstum bliebe unbekannt. Geht die Uhr einmal nach, fehlen nur Messpunkte der Hochrechnung.
    let mut rest: Vec<Value> = samples.iter().filter(|s| s.get("day").and_then(Value::as_str).is_some_and(|d| d < day)).cloned().collect();
    rest.push(entry);
    rest.sort_by(|a, b| {
        let (x, y) = (a["day"].as_str().unwrap_or_default(), b["day"].as_str().unwrap_or_default());
        if x < y { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater }
    });
    let n = rest.len();
    rest.into_iter().skip(n.saturating_sub(MAX_SAMPLES)).collect()
}

fn day_ms(d: &str) -> Option<f64> {
    crate::sql::parse_iso_ms(&format!("{d}T00:00:00Z")).map(|x| x as f64)
}

/// Ein Anstieg zwischen zwei Messpunkten gilt erst über dieser Größe (MB) als einmaliges Ereignis …
const JUMP_MIN_MB: f64 = 1024.0;
/// … und nur, wenn er je Tag mehr als das Fünffache der üblichen Tagesänderung beträgt.
const JUMP_FACTOR: f64 = 5.0;
/// Fenster der Hochrechnung (Tage).
const GROWTH_WINDOW_DAYS: f64 = 7.0;
/// Hochgerechnet wird nur aus der Mehrheit des Fensters: So viele Tage ohne Sprung müssen es mindestens sein.
const GROWTH_MIN_DAYS: f64 = 4.0;

fn median(mut v: Vec<f64>) -> Option<f64> {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(v[n / 2]),
        _ => Some((v[n / 2 - 1] + v[n / 2]) / 2.0),
    }
}

/// Nimmt einmalige Sprünge nach oben heraus (Umzug auf eine andere Platte, eingespielte Sicherung, große Kopie, Nacharbeit an den
/// Tagen danach) und gibt die übrigen Schritte zurück. `steps`: je Schritt zwischen zwei Messpunkten (Tage, Änderung in MB).
///
/// Der größte Anstieg je Tag zuerst: Er ist ein Sprung, wenn er über [`JUMP_MIN_MB`] liegt und über dem Fünffachen des Üblichen,
/// dem Median der Beträge der dann noch übrigen Änderungen je Tag. Ein schon erkannter Sprung steckt so nicht im Vergleichswert
/// für den nächsten (R3-2-2). Ist der größte kein Sprung, ist es auch kein kleinerer: Dessen Vergleichswert wäre mindestens so
/// groß. Ohne Vergleichswert belegt eine einzelne große Änderung kein anhaltendes Wachstum und gilt als Sprung. Rückgänge
/// (Kompression) sind nie ein Sprung: Sie gehören zum Betrieb und zählen mit.
fn without_jumps(mut steps: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    let per_day = |s: &(f64, f64)| s.1 / s.0;
    loop {
        let mut top: Option<usize> = None;
        for (i, s) in steps.iter().enumerate() {
            if s.1 > JUMP_MIN_MB && top.is_none_or(|t| per_day(s) > per_day(&steps[t])) {
                top = Some(i);
            }
        }
        let Some(i) = top else { return steps };
        let others = steps.iter().enumerate().filter(|(k, _)| *k != i).map(|(_, s)| per_day(s).abs()).collect();
        if median(others).is_some_and(|usual| per_day(&steps[i]) <= JUMP_FACTOR * usual) {
            return steps;
        }
        steps.remove(i);
    }
}

/// Anhaltendes Wachstum in MB je Tag (Node `growthMbPerDay`, Fenster 7 Tage). `None` = unbekannt; dann gelten nur die festen
/// Schwellen für freien Platz. Abweichung A-P11-34:
///
/// - Einmalige Sprünge nach oben zählen nicht mit, weder ihr Zuwachs noch ihre Tage ([`without_jumps`]); alle übrigen Schritte
///   werden gemittelt.
/// - Hochgerechnet wird nur aus einem vollen Fenster: Die Aufzeichnung muss mindestens so weit zurückreichen wie das Fenster, und
///   nach dem Herausnehmen der Sprünge müssen mindestens vier Tage übrig sein (die Mehrheit). Was ein Sprung ist, zeigt erst der
///   Vergleich mit gewöhnlichen Tagen; fehlen sie, wäre jede Zahl geraten (R3-2-2: Umzug in den ersten Tagen einer neuen Box).
///
/// Folge: Plötzlich einsetzendes schnelles Wachstum zählt, sobald es die Mehrheit des Fensters ausmacht (vier von sieben Tagen).
/// Vorher gilt jeder schnelle Tag als Sprung. Grenzen, bewusst so: Wiederkehrende einzelne Sprünge (bis drei je Woche) gelten als
/// einmalig, und bei einer vorübergehenden Kopie zählt nur ihr Löschen mit. Beides rechnet zu niedrig; ein Fenster von sieben
/// Tagen kann es nicht von mehreren einmaligen Ereignissen oder von Kompression nach einem Sprung unterscheiden, und ein
/// falscher Alarm wiegt hier schwerer als ein später. Es warnen dann die festen Schwellen.
pub fn growth_mb_per_day(samples: &[Value], role: &str) -> Option<f64> {
    const DAY_MS: f64 = 86_400_000.0;
    let path = format!("/used/{role}");
    let pts: Vec<(f64, f64)> = samples
        .iter()
        .filter_map(|s| Some((day_ms(s["day"].as_str()?)?, s.pointer(&path).and_then(Value::as_f64).filter(|u| u.is_finite())?)))
        .collect();
    let from = pts.last()?.0 - GROWTH_WINDOW_DAYS * DAY_MS;
    if pts.first()?.0 > from {
        return None;
    }
    let window = &pts[pts.iter().position(|p| p.0 >= from)?..];
    let steps = window.windows(2).map(|w| (((w[1].0 - w[0].0) / DAY_MS).max(1.0), w[1].1 - w[0].1)).collect();
    let (days, grown) = without_jumps(steps).iter().fold((0.0, 0.0), |a, s| (a.0 + s.0, a.1 + s.1));
    (days >= GROWTH_MIN_DAYS).then(|| (js_round(grown / days * 10.0) / 10.0).max(0.0))
}

/// Node `reserveMb`.
pub fn reserve_mb(container: bool, max_wal_mb: f64) -> f64 {
    (if container { 1536.0 } else { 512.0 }) + if max_wal_mb.is_finite() { max_wal_mb } else { 0.0 } + 230.0
}

/// Node `daysLeft`.
pub fn days_left(free_mb: Option<f64>, reserve: f64, growth: Option<f64>) -> Option<f64> {
    let g = growth.filter(|g| *g > 0.0)?;
    let f = free_mb.filter(|f| f.is_finite())?;
    Some((js_round((f - reserve) / g * 10.0) / 10.0).max(0.0))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {

    /// Gleiche Felder wie `stat -f -c '%b %s %a %c %t'` (früherer Messweg, GNU coreutils im Bau-Container).
    #[test]
    #[cfg(target_os = "linux")]
    fn statfs_wie_stat_befehl() {
        let p = std::path::Path::new("/");
        let m = SysStatfs.statfs(p).unwrap();
        let out = std::process::Command::new("stat").args(["-f", "-c", "%b %s %a %c %t", "/"]).output().unwrap();
        let s = String::from_utf8_lossy(&out.stdout);
        let v: Vec<&str> = s.split_whitespace().collect();
        assert_eq!(m.blocks, v[0].parse::<f64>().unwrap());
        assert_eq!(m.bsize, v[1].parse::<f64>().unwrap());
        assert!(
            (m.bavail - v[2].parse::<f64>().unwrap()).abs() * m.bsize < 1e9,
            "frei ändert sich zwischen zwei Messungen, auch wenn nebenan gebaut wird"
        );
        assert_eq!(m.files, v[3].parse::<f64>().unwrap());
        assert_eq!(m.fs_type, u64::from_str_radix(v[4], 16).unwrap());
        assert!(SysStatfs.statfs(std::path::Path::new("/gibt/es/nicht")).is_none());
    }
    use super::*;
    use std::collections::HashMap;

    struct FakeFs(HashMap<String, (StatfsRaw, String)>);
    impl Fs for FakeFs {
        fn statfs(&self, p: &Path) -> Option<StatfsRaw> {
            self.0.get(&*p.to_string_lossy()).map(|x| x.0)
        }
        fn dev(&self, p: &Path) -> Option<String> {
            // Pfade ohne eigenen Eintrag liegen auf der Platte des nächsten Elternordners mit Eintrag.
            let mut c = p.to_path_buf();
            loop {
                if let Some(x) = self.0.get(&*c.to_string_lossy()) {
                    return Some(x.1.clone());
                }
                if !c.pop() {
                    return None;
                }
            }
        }
        fn exists(&self, p: &Path) -> bool {
            self.0.contains_key(&*p.to_string_lossy())
        }
    }

    fn raw(blocks: f64, bavail: f64, ty: u64) -> StatfsRaw {
        StatfsRaw { blocks, bsize: 4096.0, bavail, files: 1000.0, ffree: 500.0, fs_type: ty }
    }

    #[test]
    fn platten_zusammengefasst_wie_node() {
        let mut m = HashMap::new();
        m.insert("/".to_string(), (raw(2_621_440.0, 262_144.0, OVERLAYFS_MAGIC), "1".to_string()));
        m.insert("/run/dvhub-dbvol".to_string(), (raw(2_621_440.0, 262_150.0, 0xef53), "2".to_string()));
        m.insert("/data".to_string(), (raw(2_621_440.0, 262_150.0, 0xef53), "2".to_string()));
        let fs = FakeFs(m);
        let c = mount_candidates(true, Some(Path::new("/data")), None, Some(Path::new(DEFAULT_DB_VOLUME_DIR)), &fs);
        assert_eq!(c.iter().map(|x| x.role).collect::<Vec<_>>(), vec!["db", "data", "system"]);
        let ms = measure_mounts(&c, &fs);
        assert_eq!(ms.len(), 1, "Overlay `/` auf derselben Platte wie das Volume: {ms:?}");
        assert_eq!(ms[0].roles, vec!["db", "data", "system"]);
        assert_eq!(ms[0].total_mb, 10240.0);
        assert_eq!(ms[0].free_pct, Some(10.0));
        // Elternordner auf anderer Platte gilt nie.
        assert!(stat_path(Path::new("/gibt/es/nicht"), &fs).is_some(), "Elternordner `/` derselben Platte (dev 1)");
    }

    #[test]
    fn wachstum_und_reichweite() {
        let s = vec![
            json!({"day": "2026-11-01", "used": {"db": 1000}}),
            json!({"day": "2026-11-05", "used": {"db": 1100}}),
            json!({"day": "2026-11-08", "used": {"db": 1250}}),
        ];
        assert_eq!(growth_mb_per_day(&s, "db"), Some(35.7), "(1250-1000)/7");
        assert_eq!(growth_mb_per_day(&s[..1], "db"), None);
        assert_eq!(days_left(Some(5000.0), 1766.0, Some(35.7)), Some(90.6));
        assert_eq!(days_left(Some(5000.0), 0.0, Some(0.0)), None);
        assert_eq!(reserve_mb(true, 64.0), 1830.0);
        let r = record_sample(&s, "2026-11-08", &[], Some(12.0));
        assert_eq!(r.len(), 3);
        assert_eq!(r[2], json!({"day": "2026-11-08", "used": {}, "dbMb": 12}));
    }

    fn punkte(tage: &[(&str, f64)]) -> Vec<Value> {
        tage.iter().map(|(d, u)| json!({"day": format!("2026-12-{d}"), "used": {"db": u}})).collect()
    }
    /// Ab dem 01.12. ein Messpunkt je Tag aus den Tagesänderungen.
    fn aus_aenderungen(start: f64, d: &[f64]) -> Vec<Value> {
        let mut u = start;
        let mut v = vec![json!({"day": "2026-12-01", "used": {"db": u}})];
        for (i, x) in d.iter().enumerate() {
            u += x;
            v.push(json!({"day": format!("2026-12-{:02}", i + 2), "used": {"db": u}}));
        }
        v
    }

    /// Umzug auf eine andere Box am 18.12. (Vorfall 23.12.2026): Der Sprung zählt nicht mit, die Tage davor und danach schon.
    #[test]
    fn umzug_ist_kein_wachstum() {
        let mut p = punkte(&[
            ("12", 21058.0),
            ("13", 21081.0),
            ("14", 21137.0),
            ("15", 21462.0),
            ("16", 21547.0),
            ("17", 21846.0),
            ("18", 21941.0),
            ("19", 35194.0),
            ("20", 34842.0),
            ("21", 34982.0),
            ("22", 35054.0),
            ("23", 35089.0),
        ]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(48.2), "(299+95-352+140+72+35)/6");
        // Schon am Tag des Umzugs und am Tag danach: Es zählen die Tage ohne ihn.
        assert_eq!(growth_mb_per_day(&p[..8], "db"), Some(147.2), "(23+56+325+85+299+95)/6");
        assert_eq!(growth_mb_per_day(&p[..9], "db"), Some(84.7), "(56+325+85+299+95-352)/6");
        assert_eq!(growth_mb_per_day(&p[6..8], "db"), None, "nur der Umzug: unbekannt");
        // Zweiter Umzug im selben Fenster: Auch er zählt nicht mit.
        p.push(json!({"day": "2026-12-24", "used": {"db": 50000}}));
        p.push(json!({"day": "2026-12-25", "used": {"db": 50010}}));
        assert_eq!(growth_mb_per_day(&p, "db"), Some(0.0), "(-352+140+72+35+10)/5 < 0");
        p.push(json!({"day": "2026-12-26", "used": {"db": 50340}}));
        p.push(json!({"day": "2026-12-27", "used": {"db": 50640}}));
        assert_eq!(growth_mb_per_day(&p, "db"), Some(147.8), "(140+72+35+10+330+300)/6, der erste Umzug ist aus dem Fenster");
    }

    /// Täglich +200 MB, wöchentlich −1100 MB durch Kompression: über das Fenster gemittelt, kein Neubeginn.
    #[test]
    fn saegezahn_wird_gemittelt() {
        let p = aus_aenderungen(20_000.0, &[200.0, 200.0, 200.0, -1100.0, 200.0, 200.0, 200.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(14.3), "(6*200-1100)/7");
        // Große Zähne: der Rückgang ist weit über der Sprunggrenze, nach unten zählt er trotzdem nie als Neubeginn.
        let p = aus_aenderungen(20_000.0, &[900.0, 900.0, -5000.0, 900.0, 900.0, 900.0, 900.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(57.1), "(6*900-5000)/7");
    }

    #[test]
    fn stetig_schnelles_wachstum_bleibt_wachstum() {
        assert_eq!(growth_mb_per_day(&aus_aenderungen(1000.0, &[2000.0; 7]), "db"), Some(2000.0));
        // Größer als 1024 MB, aber nur gut das Vierfache des Üblichen: kein Sprung.
        let p = aus_aenderungen(1000.0, &[300.0, 300.0, 300.0, 1300.0, 300.0, 300.0, 300.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(442.9));
        // Weit über dem Üblichen, aber höchstens 1024 MB: kein Sprung.
        let p = aus_aenderungen(1000.0, &[10.0, 10.0, 10.0, 1024.0, 10.0, 10.0, 10.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(154.9));
        let p = aus_aenderungen(1000.0, &[10.0, 10.0, 10.0, 1025.0, 10.0, 10.0, 10.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(10.0));
    }

    /// F2-8: Beginnt schnelles Wachstum plötzlich, zählt es, sobald es die Mehrheit des Fensters ausmacht (vier von sieben
    /// Tagen). Bis dahin sind die schnellen Tage Sprünge, wie ein Umzug mit Nacharbeit an den Tagen danach.
    #[test]
    fn ploetzlich_schnelles_wachstum_zaehlt_ab_der_mehrheit_der_tage() {
        let p = aus_aenderungen(1000.0, &[10.0, 10.0, 10.0, 10.0, 3000.0, 3000.0, 3000.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(10.0));
        let p = aus_aenderungen(1000.0, &[10.0, 10.0, 10.0, 3000.0, 3000.0, 3000.0, 3000.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(1718.6), "(3*10+4*3000)/7");
        let p = aus_aenderungen(1000.0, &[10.0, 10.0, 10.0, 10.0, 10.0, 13_000.0, 3000.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(10.0));
    }

    /// R3-2-2: Hochgerechnet wird nur aus einem vollen Fenster. Reicht die Aufzeichnung noch keine Woche zurück, fehlt der
    /// Vergleich: Ein Umzug in den ersten Tagen mit Nacharbeit sähe sonst wie Wachstum aus (555 MB je Tag, „voll in etwa 39 Tagen“).
    #[test]
    fn in_der_ersten_woche_wird_nicht_hochgerechnet() {
        let jung: [&[f64]; 4] =
            [&[10.0, 13_000.0, 1100.0], &[13_000.0, 12_000.0], &[10.0, 13_000.0, 12_000.0], &[13_000.0, 12_000.0, 11_000.0, 10.0, 10.0]];
        for d in jung {
            assert_eq!(growth_mb_per_day(&aus_aenderungen(1000.0, d), "db"), None, "{d:?}");
        }
        // Auch ohne Sprung: Sechs ruhige Tage sind noch kein volles Fenster, sieben schon.
        assert_eq!(growth_mb_per_day(&aus_aenderungen(1000.0, &[10.0; 6]), "db"), None);
        assert_eq!(growth_mb_per_day(&aus_aenderungen(1000.0, &[10.0; 7]), "db"), Some(10.0));
        // Drei Tage Einspielen, dann Ruhe: Im vollen Fenster sind die drei Tage als Sprünge erkannt.
        let p = aus_aenderungen(1000.0, &[13_000.0, 12_000.0, 11_000.0, 10.0, 10.0, 10.0, 10.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(10.0));
    }

    /// R3-2-2: Der größte Sprung wird zuerst herausgenommen, die übrigen Schritte werden ohne ihn neu bewertet. Vorher steckte der
    /// Umzug im Vergleichswert für die Folgetage, und drei Tage Nacharbeit zählten als Wachstum (555 MB je Tag). Bleiben weniger
    /// als vier gewöhnliche Tage, ist das Wachstum unbekannt, bis wieder vier im Fenster stehen.
    #[test]
    fn nach_mehreren_spruengen_braucht_es_vier_gewoehnliche_tage() {
        let mut d = vec![10.0, 10.0, 10.0, 13_000.0, 1100.0, 1100.0, 1100.0];
        assert_eq!(growth_mb_per_day(&aus_aenderungen(1000.0, &d), "db"), None, "drei gewöhnliche Tage");
        for tag in 1..=3 {
            d.push(10.0);
            assert_eq!(growth_mb_per_day(&aus_aenderungen(1000.0, &d), "db"), None, "{tag}. ruhiger Tag danach");
        }
        d.push(10.0);
        assert_eq!(growth_mb_per_day(&aus_aenderungen(1000.0, &d), "db"), Some(10.0), "vier ruhige Tage, die Nacharbeit zählt nicht");
        // Bleibt es dagegen schnell, ist es ab dem vierten Tag Wachstum (F2-8); der Umzug selbst zählt nicht.
        let p = aus_aenderungen(1000.0, &[10.0, 10.0, 10.0, 13_000.0, 1100.0, 1100.0, 1100.0, 1100.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(736.7), "(2*10+4*1100)/6");
    }

    /// Bekannte Grenzen (A-P11-34, R3-2-3): Ein Sieben-Tage-Fenster unterscheidet wiederkehrende Sprünge nicht von mehreren
    /// einmaligen und eine vorübergehende Kopie nicht von einem Sprung mit späterer Kompression. Beides rechnet zu niedrig; dann
    /// warnen nur die festen Schwellen für freien Platz. Die Werte stehen hier fest, damit eine Änderung daran bewusst geschieht.
    #[test]
    fn grenzen_wiederkehrende_spruenge_und_voruebergehende_kopie() {
        // Jeden zweiten Tag 3000 MB: echt wären 1291 MB je Tag.
        let p = aus_aenderungen(1000.0, &[10.0, 10.0, 3000.0, 10.0, 3000.0, 10.0, 3000.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(10.0));
        // 400 MB je Tag, dazu eine Kopie von 13 000 MB, am nächsten Tag gelöscht: Der Sprung zählt nicht, das Löschen schon.
        let p = aus_aenderungen(1000.0, &[400.0, 400.0, 13_400.0, -12_600.0, 400.0, 400.0, 400.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(0.0));
    }

    /// R2-3-2: Ein Umzug mit zwei großen Folgetagen (Nacharbeit) ist kein Wachstum, und ein Umzug bei stetig hohem Zuwachs
    /// verfälscht ihn nicht. Einmalige Sprünge zählen nicht mit, alle übrigen Tage schon.
    #[test]
    fn spruenge_zaehlen_nicht_mit_die_uebrigen_tage_schon() {
        let p = aus_aenderungen(1000.0, &[10.0, 10.0, 10.0, 13_000.0, 1100.0, 1100.0, 10.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(10.0));
        let p = aus_aenderungen(1000.0, &[1100.0, 1100.0, 1100.0, 13_000.0, 1100.0, 1100.0, 1100.0]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(1100.0));
    }

    /// Fehlende Tage: das Übliche wird je Tag gerechnet, sonst sähe eine Messlücke wie ein Sprung aus.
    #[test]
    fn messluecke_ist_kein_sprung() {
        let p = punkte(&[("01", 0.0), ("02", 250.0), ("08", 1750.0)]);
        assert_eq!(growth_mb_per_day(&p, "db"), Some(250.0));
    }

    /// Eine einzige Änderung im Fenster belegt kein anhaltendes Wachstum: über 1024 MB gilt sie als einmalig.
    #[test]
    fn einzelne_grosse_aenderung_ohne_vergleich() {
        assert_eq!(growth_mb_per_day(&punkte(&[("01", 1000.0), ("08", 9000.0)]), "db"), None);
        assert_eq!(growth_mb_per_day(&punkte(&[("01", 1000.0), ("08", 1900.0)]), "db"), Some(128.6), "900/7");
    }
}
