//! `opId` je Versuch eindeutig (VCL v6 §0.2, Anhang I.1, H-6) – Nachbau von Node `nextOpId`
//! (`services/gate/index.js@8c0f34ea`).
//!
//! Grundform `loop-seq-device-point-step` (Anhang I ohne Gerät – ohne Gerät kollidieren Folge- und
//! Führungsgerät im selben Schritt, I.2 c). Wiederholt sich dieselbe Grundform, hängt das Tor `~n` an.
//! Gemerkt werden die letzten `ticks` Takte je Schleife; ein Takt, der älter als das Gedächtnis ist,
//! bekommt einen nie wiederkehrenden Zusatz `~u<n>` – so kann eine opId auch nach dem Vergessen nicht
//! doppelt vorkommen. Ungültige Operationen heißen `invalid-<n>`.

use std::collections::BTreeMap;

/// Wie viele Takte je Schleife das Tor sich merkt (Node `OPID_TICKS`).
pub const OPID_TICKS: usize = 1000;

#[derive(Debug, Default)]
struct LoopMem {
    /// Höchster vergessener Takt (Node `horizon`, dort −1 = keiner).
    horizon: Option<u64>,
    seqs: BTreeMap<u64, BTreeMap<String, u32>>,
}

#[derive(Debug)]
pub struct OpIds {
    ticks: usize,
    loops: BTreeMap<String, LoopMem>,
    unique: u64,
    invalid: u64,
}

impl Default for OpIds {
    fn default() -> Self {
        Self::new(OPID_TICKS)
    }
}

impl OpIds {
    pub fn new(ticks: usize) -> Self {
        Self { ticks: ticks.max(1), loops: BTreeMap::new(), unique: 0, invalid: 0 }
    }

    pub fn next(&mut self, loop_: &str, seq: u64, device: &str, point: &str, step: u32) -> String {
        let base = format!("{loop_}-{seq}-{device}-{point}-{step}");
        let ticks = self.ticks;
        let mem = self.loops.entry(loop_.to_string()).or_default();
        let forgotten = |m: &LoopMem| m.horizon.is_some_and(|h| seq <= h);
        if forgotten(mem) {
            self.unique += 1;
            return format!("{base}~u{}", self.unique);
        }
        if let std::collections::btree_map::Entry::Vacant(e) = mem.seqs.entry(seq) {
            e.insert(BTreeMap::new());
            while mem.seqs.len() > ticks {
                let Some((oldest, _)) = mem.seqs.pop_first() else { break };
                mem.horizon = Some(mem.horizon.map_or(oldest, |h| h.max(oldest)));
            }
            if forgotten(mem) {
                // Der neue Takt war selbst der älteste.
                self.unique += 1;
                return format!("{base}~u{}", self.unique);
            }
        }
        let bucket = mem.seqs.entry(seq).or_default();
        let n = bucket.entry(base.clone()).or_insert(0);
        *n += 1;
        if *n == 1 { base } else { format!("{base}~{n}") }
    }

    /// Gedächtnisgröße ändern, ohne Gemerktes oder Zähler zurückzusetzen (sonst kämen `opId`s doppelt, Review
    /// 0983fa8 P3). Wird es kleiner, gelten die ältesten Takte als vergessen (danach Zusatz `~u<n>`).
    pub fn set_ticks(&mut self, ticks: usize) {
        self.ticks = ticks.max(1);
        for mem in self.loops.values_mut() {
            while mem.seqs.len() > self.ticks {
                let Some((oldest, _)) = mem.seqs.pop_first() else { break };
                mem.horizon = Some(mem.horizon.map_or(oldest, |h| h.max(oldest)));
            }
        }
    }

    pub fn invalid(&mut self) -> String {
        self.invalid += 1;
        format!("invalid-{}", self.invalid)
    }
}
