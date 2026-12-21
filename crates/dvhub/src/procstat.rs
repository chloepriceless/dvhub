//! Prozess-Messwerte aus /proc (Linux): RSS, Spitze, CPU-Zeit.

#[derive(Debug, Clone, Copy, Default)]
pub struct Sample {
    pub rss_kb: u64,
    pub hwm_kb: u64,
    /// Anonymer Speicher (`RssAnon`): Halde, Stapel – ohne Programmseiten der Datei (die zählen im RSS mit).
    pub anon_kb: u64,
    /// Benutzer- + Systemzeit in ms (aus /proc/self/stat, 100 Hz).
    pub cpu_ms: u64,
    pub threads: u64,
}

/// Felder aus dem Text von `/proc/self/status`.
pub fn parse_status(t: &str, s: &mut Sample) {
    for l in t.lines() {
        let v = || l.split_whitespace().nth(1).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
        if l.starts_with("VmRSS:") {
            s.rss_kb = v();
        } else if l.starts_with("VmHWM:") {
            s.hwm_kb = v();
        } else if l.starts_with("RssAnon:") {
            s.anon_kb = v();
        } else if l.starts_with("Threads:") {
            s.threads = v();
        }
    }
}

pub fn sample() -> Sample {
    let mut s = Sample::default();
    if let Ok(t) = std::fs::read_to_string("/proc/self/status") {
        parse_status(&t, &mut s);
    }
    if let Ok(t) = std::fs::read_to_string("/proc/self/stat") {
        // Feld 2 (comm) kann Leerzeichen enthalten: ab der letzten ')' zählen.
        if let Some(rest) = t.rsplit_once(')').map(|x| x.1) {
            let f: Vec<&str> = rest.split_whitespace().collect();
            // rest[0] = Feld 3 (state) → utime = Feld 14 = rest[11], stime = rest[12]
            let n = |i: usize| f.get(i).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
            s.cpu_ms = (n(11) + n(12)) * 10;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_liefert_rss_und_anonymen_speicher_getrennt() {
        let t = "Name:\tdvhub\nVmHWM:\t   9868 kB\nVmRSS:\t   9720 kB\nRssAnon:\t   1460 kB\nRssFile:\t   8260 kB\nThreads:\t6\n";
        let mut s = Sample::default();
        parse_status(t, &mut s);
        assert_eq!((s.rss_kb, s.hwm_kb, s.anon_kb, s.threads), (9720, 9868, 1460, 6));
    }
}
