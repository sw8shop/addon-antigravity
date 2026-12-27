//! `read`: what the chat of an agent shows that does not run, from the conversation file in the user's own project,
//! also when nobody is signed in. Antigravity loads a conversation only with a login or an API key, so it gets a
//! copy in an empty home and a placeholder for the key, which gives no access to a model or an account. That home
//! also has no plugins and servers of the user to start.

use crate::{acp::Acp, chat::State, known, request, store::Store, times};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::{
    env, fs,
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use sw8_contract::{
    agent::{Items, Read},
    chat::Item,
};
use uuid::Uuid;

/// Below the 1 MiB of the contract.
const MOST: usize = 1000 * 1024;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn run() -> Result<Items> {
    let ask: Read = request()?;
    known(ask.contract, 1)?;
    let id: Uuid = ask.session.parse().context("the conversation's id")?;
    let store = Store::new(&ask.data, crate::store::records()?)?;
    let mut items = replay(&store, id)?;
    times::ids(&mut items, &store.ids(id));
    times::add(&mut items, &store.times(id));
    let (range, keep) =
        window(&items, ask.before.as_deref(), ask.around.as_deref(), ask.after.as_deref(), ask.count)?;
    Ok(page(items, range, keep))
}

/// The items that `before`, `around` or `after` name, at most `count`, and the one that must stay when they are
/// too large together: the newest, or the first after `after`, or the one in the middle.
pub fn window(
    items: &[Item],
    before: Option<&str>,
    around: Option<&str>,
    after: Option<&str>,
    count: u32,
) -> Result<(Range<usize>, usize)> {
    let at = |id: &str| {
        let at = items.iter().position(|item| item.id == id);
        at.with_context(|| format!("the conversation has no item {id}"))
    };
    let (count, len) = (count as usize, items.len());
    Ok(if let Some(id) = around {
        let middle = at(id)?;
        let end = (middle.saturating_sub(count / 2) + count).min(len);
        (end.saturating_sub(count)..end, middle)
    } else if let Some(id) = after {
        let start = at(id)? + 1;
        (start..(start + count).min(len), start)
    } else {
        let end = match before {
            Some(id) => at(id)?,
            None => len,
        };
        (end.saturating_sub(count)..end, end.saturating_sub(1))
    })
}

fn replay(store: &Store, id: Uuid) -> Result<Vec<Item>> {
    let home = Home(env::temp_dir().join(format!("sw8shop-antigravity-{}", Uuid::new_v4())));
    let agy = home.0.join(".gemini/antigravity-cli");
    fs::create_dir_all(agy.join("conversations"))?;
    if !store.copy(id, &agy.join("conversations"))? {
        bail!("The conversation {id} of this agent is missing");
    }
    fs::write(agy.join("settings.json"), r#"{"modelProvider":"gemini"}"#)?;
    // The placeholder is no valid key, and the address is a closed port of this computer, so that a request to a model
    // fails here. This holds back only those requests, not every connection that Antigravity can make.
    let env = [
        ("HOME", &*home.0),
        ("USERPROFILE", &*home.0),
        ("GEMINI_API_KEY", Path::new("none")),
        ("GOOGLE_GEMINI_BASE_URL", Path::new("http://127.0.0.1:9")),
        ("AGY_CLI_DISABLE_AUTO_UPDATE", Path::new("true")),
    ];
    let state = Arc::new(Mutex::new(State::default()));
    let showing = state.clone();
    let (acp, _) = Acp::start(&home.0, &[], &env, &home.0.join("agy.log"), move |_, said| {
        if let crate::acp::Said::Update(update) = said {
            showing.lock().unwrap().show(&update);
        }
    })?;
    let loaded = acp.call("session/load", json!({ "sessionId": id, "cwd": home.0, "mcpServers": [] }));
    acp.end();
    loaded.context("Antigravity could not open the conversation")?;
    Ok(std::mem::take(&mut state.lock().unwrap().items))
}

/// The items of `range`, or fewer around `keep` when they are too large together.
fn page(mut items: Vec<Item>, range: Range<usize>, keep: usize) -> Items {
    let size = |item: &Item| serde_json::to_vec(item).map_or(0, |bytes| bytes.len() + 1);
    let Range { mut start, mut end } = range;
    for item in &mut items[start..end] {
        // Alone too large. Its details have a limit of their own.
        while size(item) > MOST && !item.text.is_empty() {
            item.text.truncate(item.text.floor_char_boundary(item.text.len() / 2));
        }
    }
    let mut all: usize = items[start..end].iter().map(size).sum();
    while all > MOST && end - start > 1 {
        if start < keep {
            all -= size(&items[start]);
            start += 1;
        } else {
            end -= 1;
            all -= size(&items[end]);
        }
    }
    let later = end < items.len();
    items.truncate(end);
    Items { more: start > 0, later, items: items.split_off(start) }
}
