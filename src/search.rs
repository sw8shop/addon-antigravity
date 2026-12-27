//! The verb `search`: finds text in Antigravity's transcripts, without a start of Antigravity. The items get the
//! ids that the chat and `read` give them. A tool gets the id of the message before it, because the transcript has
//! no id of a call.

use crate::{known, request, store::Store, times, usage::unix};
use anyhow::{Context, Result};
use serde_json::Value;
use sw8_contract::{
    chat::Item,
    search::{Found, Hit, Problem, Search, matched},
};
use uuid::Uuid;

pub fn run() -> Result<Found> {
    let ask: Search = request()?;
    known(ask.contract, 1)?;
    let store = Store::new(&ask.data, crate::store::records()?)?;
    let mut found = Found::default();
    for session in &ask.sessions {
        match items(&store, &session.session) {
            Ok(items) => found.hits.extend(items.iter().filter_map(|item| {
                let text = matched(item, &ask.text, ask.tools)?;
                let (session, id, kind) = (session.session.clone(), item.id.clone(), item.kind.clone());
                Some(Hit { session, item: id, kind, at: item.at, text })
            })),
            Err(error) => {
                found.problems.push(Problem { session: session.session.clone(), text: format!("{error:#}") })
            }
        }
    }
    found.hits.sort_by_key(|hit| std::cmp::Reverse(hit.at));
    found.more = found.hits.len().saturating_sub(ask.count as usize) as u32;
    found.hits.truncate(ask.count as usize);
    Ok(found)
}

fn items(store: &Store, session: &str) -> Result<Vec<Item>> {
    let id: Uuid = session.parse().context("the conversation's id")?;
    let text = store.transcript(id)?.context("Antigravity has no transcript of this conversation")?;
    let mut items = parse(&text);
    times::ids(&mut items, &store.ids(id));
    Ok(items)
}

fn parse(transcript: &str) -> Vec<Item> {
    let mut items: Vec<Item> = vec![];
    let (mut users, mut said) = (0, String::new());
    for step in transcript.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()) {
        let text = step["content"].as_str().unwrap_or_default();
        let at = step["created_at"].as_str().and_then(unix).unwrap_or_default();
        let item = |id: &str, kind: &str, text: &str| Item {
            id: id.into(),
            kind: kind.into(),
            text: text.into(),
            at,
            ..Item::default()
        };
        match (step["source"].as_str(), step["type"].as_str()) {
            (Some("USER_EXPLICIT"), Some("USER_INPUT")) => {
                let text = text.split_once("<USER_REQUEST>\n").map_or(text, |(_, rest)| {
                    rest.split_once("\n</USER_REQUEST>").map_or(rest, |(request, _)| request)
                });
                // The chat shows no message for these two.
                if text.starts_with("/compact") || text == crate::chat::GO_ON {
                    continue;
                }
                let text = text.strip_prefix("/plan ").unwrap_or(text).trim_start();
                said = format!("user-{users}");
                users += 1;
                items.push(item(&said, "user", text));
            }
            (Some("MODEL"), Some("PLANNER_RESPONSE")) => {
                if !text.is_empty() {
                    said = format!("step-{}", step["step_index"]);
                    items.push(item(&said, "agent", text.trim_start()));
                }
                for call in step["tool_calls"].as_array().into_iter().flatten() {
                    let line = format!("{} {}", call["name"].as_str().unwrap_or_default(), call["args"]);
                    items.push(item(&said, "tool", &line));
                }
            }
            (Some("MODEL"), _) if !text.is_empty() => {
                items.push(Item { detail: Some(text.into()), ..item(&said, "tool", "") })
            }
            _ => {}
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transcript_gives_the_ids_of_the_chat() {
        let transcript = r#"
{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-26T10:00:00Z","content":"<USER_REQUEST>\nhello\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>"}
{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"hi","tool_calls":[{"name":"run_command","args":{"CommandLine":"ls"}}]}
{"step_index":2,"source":"MODEL","type":"GENERIC","content":"a.txt"}
{"step_index":3,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\n/compact\n</USER_REQUEST>"}"#;
        let items = parse(transcript);
        let ids: Vec<(&str, &str)> = items.iter().map(|item| (&*item.id, &*item.kind)).collect();
        assert_eq!(ids, [("user-0", "user"), ("step-1", "agent"), ("step-1", "tool"), ("step-1", "tool")]);
        assert_eq!(items[0].text, "hello");
    }
}
