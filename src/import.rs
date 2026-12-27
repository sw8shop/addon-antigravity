//! `history` and `import`: the conversations that Antigravity keeps for a folder outside sw8shop, and a copy of
//! one in a project. The originals are only read.

use crate::{
    account::{self, Login},
    acp, known, request,
    store::{self, Store, agy},
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use sw8_contract::agent::{Conversation, History, Import, Imported, Kept};
use sw8_platform::canonical;
use uuid::Uuid;

pub fn history() -> Result<Kept> {
    let ask: History = request()?;
    known(ask.contract, 1)?;
    // Whoever does not use Antigravity gets no word of it.
    if !agy()?.join("conversations").is_dir() || matches!(account::login(), Login::NotInstalled) {
        return Ok(Kept { conversations: vec![] });
    }
    Ok(Kept { conversations: list(&ask.folder)? })
}

pub fn import() -> Result<Imported> {
    let ask: Import = request()?;
    known(ask.contract, 1)?;
    let id: Uuid = ask.session.parse().context("the id of the conversation")?;
    let conversation =
        list(&ask.folder)?.into_iter().find(|one| one.id == id.to_string()).with_context(|| {
            format!("Antigravity has no conversation {id} of {} any more", ask.folder.display())
        })?;
    Store::new(&ask.data, store::records()?)?.import(id)?;
    Ok(Imported { conversation })
}

/// Newest first. Antigravity itself leaves out empty ones and those of subagents.
fn list(folder: &Path) -> Result<Vec<Conversation>> {
    if matches!(account::login(), Login::SignedOut) {
        bail!("Antigravity lists its conversations only when it is signed in");
    }
    let folder = canonical(folder)?;
    let log = env::temp_dir().join(format!("sw8shop-antigravity-{}.log", Uuid::new_v4()));
    let sessions = acp::once(&folder, &[], &log, |acp| {
        let (mut all, mut cursor) = (vec![], Value::Null);
        loop {
            let ask = if cursor.is_null() { json!({}) } else { json!({ "cursor": cursor }) };
            let mut page = acp.call("session/list", ask)?;
            all.extend(page["sessions"].as_array().into_iter().flatten().cloned());
            cursor = page["nextCursor"].take();
            if cursor.is_null() {
                return Ok(all);
            }
        }
    });
    let _ = fs::remove_file(log);
    let mut found: Vec<Conversation> = sessions?.iter().filter_map(|one| read(one, &folder)).collect();
    found.sort_by_key(|one| std::cmp::Reverse(one.updated));
    Ok(found)
}

fn read(session: &Value, folder: &Path) -> Option<Conversation> {
    let id: Uuid = session["sessionId"].as_str()?.parse().ok()?;
    let began = PathBuf::from(session["cwd"].as_str()?);
    let began = canonical(&began).unwrap_or(began);
    // Up to 0.1.7 one of a sw8shop project had its artifacts there, behind a link.
    let ours = agy().ok()?.join(format!("brain/{id}")).is_symlink()
        || store::owner(&store::records().ok()?, id).is_some();
    if !began.starts_with(folder) || ours {
        return None;
    }
    let file = agy().ok()?.join(format!("conversations/{id}.db")).metadata().ok()?;
    let updated = file.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let title =
        session["title"].as_str().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    Some(Conversation {
        id: id.to_string(),
        title,
        model: None,
        effort: None,
        folder: began,
        updated,
        bytes: file.len(),
        running: None,
    })
}
