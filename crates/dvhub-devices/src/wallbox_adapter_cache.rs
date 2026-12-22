//! `services/wallbox/adapter-cache.js` @84694cce — ein Wallbox-Adapter je Typ und Einstellung. Ändern sich die
//! Einstellungen des Typs, entsteht ein neuer (alter Zustand gilt dann nicht mehr).

use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub struct AdapterCache<A: ?Sized> {
    build: Box<dyn Fn(&str) -> Option<Arc<A>> + Send + Sync>,
    settings_of: Box<dyn Fn(&str) -> Value + Send + Sync>,
    cache: Mutex<HashMap<String, (String, Option<Arc<A>>)>>,
}

impl<A: ?Sized> AdapterCache<A> {
    pub fn new(
        build: impl Fn(&str) -> Option<Arc<A>> + Send + Sync + 'static,
        settings_of: impl Fn(&str) -> Value + Send + Sync + 'static,
    ) -> Self {
        Self { build: Box::new(build), settings_of: Box::new(settings_of), cache: Mutex::new(HashMap::new()) }
    }

    /// `get(type)`: gleicher Typ und gleiche Einstellung (`JSON.stringify`) → derselbe Adapter.
    pub fn get(&self, t: &str) -> Option<Arc<A>> {
        if t.is_empty() {
            return None;
        }
        let key = dvhub_config::js::stringify(Some(&(self.settings_of)(t)));
        let mut c = self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((k, a)) = c.get(t)
            && *k == key
        {
            return a.clone();
        }
        let a = (self.build)(t);
        c.insert(t.to_string(), (key, a.clone()));
        a
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn gleiche_einstellung_gleicher_adapter() {
        let n = Arc::new(AtomicUsize::new(0));
        let cfg = Arc::new(Mutex::new(json!({"url": "http://a"})));
        let (n2, c2) = (Arc::clone(&n), Arc::clone(&cfg));
        let cache: AdapterCache<usize> =
            AdapterCache::new(move |_| Some(Arc::new(n2.fetch_add(1, Ordering::SeqCst))), move |_| c2.lock().unwrap().clone());
        let a = cache.get("goe").unwrap();
        assert!(Arc::ptr_eq(&a, &cache.get("goe").unwrap()));
        *cfg.lock().unwrap() = json!({"url": "http://b"});
        let b = cache.get("goe").unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert!(cache.get("").is_none());
        assert_eq!(n.load(Ordering::SeqCst), 2);
    }
}
