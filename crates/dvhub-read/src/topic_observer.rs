//! Topic-Beobachter wie `services/mqtt/topic-observer.js` @84694cce: abonniert `#` am Hub erst, wenn jemand die
//! Liste liest (Inspektor), merkt höchstens 500 Topics (ältestes fliegt), Nutzlast höchstens 512 Zeichen, sortiert
//! nach letzter Nachricht (dann Eingangsfolge); niemand hat 10 min gelesen → Abo wieder beenden.

use crate::mqtt_hub::{Handler, MqttHub};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const MAX_TOPICS: usize = 500;
pub const MAX_PAYLOAD_CHARS: usize = 512;
pub const TOPIC_OBSERVER_IDLE_MS: i64 = 10 * 60_000;

#[derive(Debug, Clone)]
struct Entry {
    count: u64,
    last_at: i64,
    last_payload: String,
    seq: u64,
}

#[derive(Default)]
struct State {
    /// Einfügereihenfolge (für „ältestes fliegt“): Topic → Eintrag, `order` = Topics in Einfügereihenfolge.
    topics: HashMap<String, Entry>,
    order: Vec<String>,
    started_at: Option<i64>,
    started: bool,
    last_used_at: i64,
    seq: u64,
    sub: Option<u64>,
}

/// Der Beobachter (`createMqttTopicObserver(hub, ctx)`).
#[derive(Clone)]
pub struct TopicObserver {
    hub: MqttHub,
    state: Arc<Mutex<State>>,
    push_log: crate::mqtt_hub::LogFn,
    now: crate::mqtt_hub::NowFn,
    idle_ms: i64,
}

/// Nutzlast als Text, höchstens 512 UTF-16-Einheiten (`Buffer.subarray(0, 2048).toString().slice(0, 512)`).
fn payload_text(p: &[u8]) -> String {
    let head = &p[..p.len().min(MAX_PAYLOAD_CHARS * 4)];
    let s = String::from_utf8_lossy(head);
    let units: Vec<u16> = s.encode_utf16().take(MAX_PAYLOAD_CHARS).collect();
    String::from_utf16_lossy(&units)
}

impl TopicObserver {
    pub fn new(hub: MqttHub, push_log: crate::mqtt_hub::LogFn, now: crate::mqtt_hub::NowFn, idle_ms: Option<i64>) -> Self {
        Self { hub, state: Arc::default(), push_log, now, idle_ms: idle_ms.unwrap_or(TOPIC_OBSERVER_IDLE_MS) }
    }

    fn on_message(state: &Mutex<State>, now: i64, topic: &str, payload: &[u8]) {
        let Ok(mut s) = state.lock() else { return };
        s.seq += 1;
        let seq = s.seq;
        if s.topics.contains_key(topic) {
            s.order.retain(|t| t != topic);
        } else if s.topics.len() >= MAX_TOPICS && !s.order.is_empty() {
            let old = s.order.remove(0);
            s.topics.remove(&old);
        }
        s.order.push(topic.to_string());
        let e = s.topics.entry(topic.to_string()).or_insert(Entry { count: 0, last_at: 0, last_payload: String::new(), seq: 0 });
        e.count += 1;
        e.last_at = now;
        e.seq = seq;
        e.last_payload = payload_text(payload);
    }

    fn observe(&self) {
        let now = (self.now)();
        {
            let Ok(s) = self.state.lock() else { return };
            if s.started_at.is_some() {
                return;
            }
        }
        let st = self.state.clone();
        let clock = self.now.clone();
        let h: Handler = Arc::new(move |t, p, _| Self::on_message(&st, clock(), t, p));
        let id = self.hub.subscribe("#", h);
        if let Ok(mut s) = self.state.lock() {
            s.sub = Some(id);
            s.started_at = Some(now);
        }
        (self.push_log)("mqtt_topic_observer_listening", json!({}), "info");
    }

    fn release(&self) {
        let id = {
            let Ok(mut s) = self.state.lock() else { return };
            if s.started_at.is_none() {
                return;
            }
            s.started_at = None;
            s.topics.clear();
            s.order.clear();
            s.sub.take()
        };
        if let Some(id) = id {
            self.hub.unsubscribe("#", id);
        }
        (self.push_log)("mqtt_topic_observer_idle", json!({}), "info");
    }

    /// `checkIdle()` (Node: alle 60 s).
    pub fn check_idle(&self) {
        let now = (self.now)();
        let idle = self.state.lock().map(|s| s.started_at.is_some() && now - s.last_used_at >= self.idle_ms).unwrap_or(false);
        if idle {
            self.release();
        }
    }

    /// `start()`: ab jetzt beobachten, sobald jemand liest.
    pub fn start(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.started = true;
        }
        (self.push_log)("mqtt_topic_observer_started", json!({}), "info");
    }

    /// `getTopics()`.
    pub fn topics(&self) -> Vec<Value> {
        let started = self.state.lock().map(|s| s.started).unwrap_or(false);
        if started {
            let now = (self.now)();
            if let Ok(mut s) = self.state.lock() {
                s.last_used_at = now;
            }
            self.observe();
        }
        let Ok(s) = self.state.lock() else { return vec![] };
        let mut v: Vec<(&String, &Entry)> = s.topics.iter().collect();
        v.sort_by(|a, b| b.1.last_at.cmp(&a.1.last_at).then(b.1.seq.cmp(&a.1.seq)));
        v.into_iter().map(|(t, e)| json!({"topic": t, "count": e.count, "lastAt": e.last_at, "lastPayload": e.last_payload})).collect()
    }

    /// `observedSince`.
    pub fn observed_since(&self) -> Option<i64> {
        self.state.lock().ok().and_then(|s| s.started_at)
    }

    pub fn observing(&self) -> bool {
        self.observed_since().is_some()
    }

    /// `close()`.
    pub fn close(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.started = false;
        }
        self.release();
        if let Ok(mut s) = self.state.lock() {
            s.topics.clear();
            s.order.clear();
        }
    }
}
