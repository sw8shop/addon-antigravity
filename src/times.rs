//! How long a turn and a tool took. Antigravity tells no times, so the chat measures them while it runs, and keeps
//! them in a file of the project for the history. What ran without the chat has none.

use crate::store::Notes;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};
use sw8_contract::chat::Item;

/// The running turn, in milliseconds.
pub struct Turn {
    began: u64,
    /// The last call of `pass`.
    passed: u64,
    waited: u64,
    /// `None`: the model showed no thoughts.
    thought: Option<u64>,
    /// How many items the chat had before it.
    pub first: usize,
}

impl Turn {
    pub fn new(first: usize) -> Turn {
        let now = millis();
        Turn { began: now, passed: now, waited: 0, thought: None, first }
    }

    /// The time since the last call went by in this state of the chat.
    pub fn pass(&mut self, state: &str) {
        let now = millis();
        let time = now.saturating_sub(self.passed);
        self.passed = now;
        match state {
            "waiting" => self.waited += time,
            "thinking" => *self.thought.get_or_insert(0) += time,
            _ => {}
        }
    }

    /// `Status::turn`.
    pub fn start(&self) -> u64 {
        (self.began + self.waited) / 1000
    }

    /// `last`: the last item that Antigravity has of it too, so the history finds its place.
    pub fn end(&self, last: Option<&str>, stopped: bool) -> Item {
        Item {
            id: last.map_or_else(|| uuid::Uuid::new_v4().to_string(), id),
            kind: "turn".into(),
            state: Some(if stopped { "stopped" } else { "done" }.into()),
            at: self.passed / 1000,
            took: Some(self.passed.saturating_sub(self.began + self.waited) / 1000),
            thought: self.thought.map(|time| time / 1000),
            ..Item::default()
        }
    }
}

fn id(last: &str) -> String {
    format!("turn-{last}")
}

pub fn millis() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|time| time.as_millis() as u64).unwrap_or_default()
}

/// A lost line costs only a time, so the chat goes on without it.
pub fn keep(times: &Notes, item: &Item) {
    let line: Value = match &*item.kind {
        "turn" | "notice" => json!(item),
        _ => json!({ "id": item.id, "took": item.took }),
    };
    let _ = times.add(&line.to_string());
}

/// Gives a replayed conversation its times.
pub fn add(items: &mut Vec<Item>, times: &Notes) {
    let text = times.read().unwrap_or_default();
    let kept = text.lines().filter_map(|line| serde_json::from_str::<Item>(line).ok());
    let mut kept: HashMap<String, Item> = kept.map(|item| (item.id.clone(), item)).collect();
    for mut item in std::mem::take(items) {
        match kept.get(&item.id) {
            Some(line) if item.kind == "notice" => item = line.clone(),
            known => item.took = known.and_then(|time| time.took),
        }
        let turn = kept.remove(&id(&item.id));
        items.push(item);
        items.extend(turn);
    }
}

/// Antigravity keeps no id of a message. So the id that sw8shop sent is kept with its text, and the history gives
/// it back.
pub fn keep_id(ids: &Notes, id: &str, text: &str) {
    let _ = ids.add(&json!([id, text]).to_string());
}

pub fn ids(items: &mut [Item], ids: &Notes) {
    let text = ids.read().unwrap_or_default();
    let kept: Vec<(String, String)> =
        text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
    let mut from = 0;
    for at in 0..items.len() {
        if items[at].kind != "user" {
            continue;
        }
        if let Some(next) = kept[from..].iter().position(|(_, text)| text.trim_start() == items[at].text) {
            let (old, new) = (items[at].id.clone(), &kept[from + next].0);
            // In a search, a tool after it has its id too.
            items[at..].iter_mut().filter(|item| item.id == old).for_each(|item| item.id.clone_from(new));
            from += next + 1;
        }
    }
}
