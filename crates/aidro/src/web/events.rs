//! 画面の記録の欄に流す出来事（決まった数だけ覚える）。Python 版の EventLog と同じ形。

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub id: u64,
    /// UNIX 時刻（秒）
    pub ts: f64,
    pub kind: String,
    pub message: String,
    pub data: serde_json::Value,
}

pub struct EventLog {
    max: usize,
    inner: Mutex<(VecDeque<Event>, u64)>,
}

impl EventLog {
    pub fn new(max: usize) -> Self {
        Self { max: max.max(1), inner: Mutex::new((VecDeque::new(), 0)) }
    }

    pub fn add(&self, kind: &str, message: impl Into<String>, data: serde_json::Value) -> Event {
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (events, last_id) = &mut *guard;
        *last_id += 1;
        let data = if data.is_null() { serde_json::json!({}) } else { data };
        let event = Event { id: *last_id, ts, kind: kind.to_owned(), message: message.into(), data };
        events.push_back(event.clone());
        while events.len() > self.max {
            events.pop_front();
        }
        event
    }

    /// after より後の出来事と、いまの最後の id。
    pub fn since(&self, after: u64) -> (u64, Vec<Event>) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (events, last_id) = &*guard;
        (*last_id, events.iter().filter(|e| e.id > after).cloned().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest() {
        let log = EventLog::new(2);
        for i in 0..3 {
            log.add("system", format!("e{i}"), serde_json::Value::Null);
        }
        let (last, events) = log.since(0);
        assert_eq!(last, 3);
        assert_eq!(events.iter().map(|e| e.id).collect::<Vec<_>>(), vec![2, 3]);
        assert_eq!(log.since(3).1.len(), 0);
        assert!(events[0].data.is_object());
    }
}
