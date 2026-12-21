//! [`Slot`] – austauschbarer Platz für einen Port.
//!
//! Beim Start legt `dvhub` alle Ports mit ihrer Leer-Implementierung an; das liefernde Paket setzt seine Umsetzung
//! einmal beim Verdrahten ([`Slot::install`]). Nutzer holen sich bei Bedarf die aktuelle Umsetzung
//! ([`Slot::get`]) – ein Lesesperre-Zugriff und ein `Arc`-Klon, kein Umweg über Kanäle.

use std::sync::{Arc, RwLock};

pub struct Slot<T: ?Sized> {
    inner: Arc<RwLock<Arc<T>>>,
}

impl<T: ?Sized> Clone for Slot<T> {
    fn clone(&self) -> Self {
        Self { inner: Arc::clone(&self.inner) }
    }
}

impl<T: ?Sized> Slot<T> {
    pub fn new(initial: Arc<T>) -> Self {
        Self { inner: Arc::new(RwLock::new(initial)) }
    }

    /// Aktuelle Umsetzung.
    pub fn get(&self) -> Arc<T> {
        match self.inner.read() {
            Ok(g) => Arc::clone(&g),
            Err(p) => Arc::clone(&p.into_inner()),
        }
    }

    /// Umsetzung einsetzen (beim Verdrahten). Gibt die bisherige zurück.
    pub fn install(&self, value: Arc<T>) -> Arc<T> {
        match self.inner.write() {
            Ok(mut g) => std::mem::replace(&mut *g, value),
            Err(p) => std::mem::replace(&mut *p.into_inner(), value),
        }
    }
}

/// Mehrere benannte Umsetzungen eines Ports (z. B. [`crate::ports::ConfigSaved`]: jeder Besitzer trägt sich ein).
/// Ein zweites Eintragen unter demselben Namen ersetzt den alten Eintrag an seiner Stelle; Reihenfolge = Eintragen.
pub struct SlotList<T: ?Sized> {
    inner: Arc<RwLock<Vec<(String, Arc<T>)>>>,
}

impl<T: ?Sized> Clone for SlotList<T> {
    fn clone(&self) -> Self {
        Self { inner: Arc::clone(&self.inner) }
    }
}

impl<T: ?Sized> Default for SlotList<T> {
    fn default() -> Self {
        Self { inner: Arc::new(RwLock::new(Vec::new())) }
    }
}

impl<T: ?Sized> SlotList<T> {
    /// Eintragen oder unter gleichem Namen ersetzen.
    pub fn add(&self, name: impl Into<String>, value: Arc<T>) {
        let name = name.into();
        let mut g = self.inner.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        match g.iter_mut().find(|(n, _)| *n == name) {
            Some(e) => e.1 = value,
            None => g.push((name, value)),
        }
    }

    /// Eintrag entfernen; `true`, wenn er da war.
    pub fn remove(&self, name: &str) -> bool {
        let mut g = self.inner.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = g.len();
        g.retain(|(n, _)| n != name);
        g.len() != before
    }

    /// Alle Einträge (Momentaufnahme; Aufrufe danach ohne Sperre).
    pub fn all(&self) -> Vec<Arc<T>> {
        let g = self.inner.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        g.iter().map(|(_, v)| Arc::clone(v)).collect()
    }

    pub fn names(&self) -> Vec<String> {
        let g = self.inner.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        g.iter().map(|(n, _)| n.clone()).collect()
    }
}

impl<T: ?Sized> std::fmt::Debug for SlotList<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SlotList").field(&self.names()).finish()
    }
}

impl<T: ?Sized> std::fmt::Debug for Slot<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Slot(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    trait Name: Send + Sync {
        fn name(&self) -> &'static str;
    }
    struct A;
    struct B;
    impl Name for A {
        fn name(&self) -> &'static str {
            "a"
        }
    }
    impl Name for B {
        fn name(&self) -> &'static str {
            "b"
        }
    }

    #[test]
    fn einsetzen_wirkt_fuer_alle_klone() {
        let s: Slot<dyn Name> = Slot::new(Arc::new(A));
        let c = s.clone();
        assert_eq!(c.get().name(), "a");
        let old = s.install(Arc::new(B));
        assert_eq!(old.name(), "a");
        assert_eq!(c.get().name(), "b");
    }

    #[test]
    fn liste_ersetzt_unter_gleichem_namen_und_haelt_reihenfolge() {
        let l: SlotList<dyn Name> = SlotList::default();
        let c = l.clone();
        l.add("p16", Arc::new(A));
        l.add("p14", Arc::new(A));
        l.add("p16", Arc::new(B));
        assert_eq!(c.names(), ["p16", "p14"]);
        assert_eq!(c.all().iter().map(|x| x.name()).collect::<Vec<_>>(), ["b", "a"]);
        assert!(l.remove("p14"));
        assert!(!l.remove("p14"));
        assert_eq!(c.all().len(), 1);
    }
}
