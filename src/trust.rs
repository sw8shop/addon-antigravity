//! Antigravity's trust for a folder. In its terminal it asks the user once for each folder and keeps the
//! answer in its settings. `agy acp` does not ask and runs anywhere, so the chat asks first. A folder that
//! sw8shop made itself, or that the user trusted in the chat, needs no further question. This addon notes it
//! for this computer, and never in the settings of the user or in the project, which can come from somebody else.

use crate::store::agy;
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use sw8_platform::canonical;

fn notes() -> Result<PathBuf> {
    Ok(PathBuf::from(env::var_os("SW8SHOP_ADDON_DATA").context("sw8shop named no folder for this addon")?)
        .join("trusted"))
}

/// One file for each folder, so that agents that start together do not write the same one.
fn note(folder: &Path) -> Result<PathBuf> {
    let name: String = folder.to_string_lossy().bytes().map(|byte| format!("{byte:02x}")).collect();
    // A file name has at most 255 bytes, so a long one is a few folders.
    let mut path = notes()?;
    for part in name.as_bytes().chunks(200) {
        path.push(String::from_utf8_lossy(part).as_ref());
    }
    Ok(path.join("trusted"))
}

pub fn keep(folder: &Path) -> Result<()> {
    let note = note(&canonical(folder)?)?;
    fs::create_dir_all(note.parent().context("the note has no folder")?)?;
    Ok(fs::write(note, "")?)
}

pub fn is_kept(folder: &Path) -> bool {
    canonical(folder).map_err(Into::into).and_then(|folder| note(&folder)).is_ok_and(|note| note.exists())
}

/// The folders that the user trusts, as Antigravity has them.
pub fn user() -> Vec<String> {
    let settings = agy().ok().and_then(|folder| fs::read(folder.join("settings.json")).ok());
    let settings: Value = settings.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    let all = settings["trustedWorkspaces"].as_array().into_iter().flatten();
    all.filter_map(|folder| folder.as_str().map(String::from)).collect()
}

/// Antigravity asks also below a folder that the user trusts.
pub fn trusted(folder: &Path) -> Result<bool> {
    let real = canonical(folder)?;
    Ok(is_kept(folder) || user().iter().any(|one| canonical(Path::new(one)).is_ok_and(|one| one == real)))
}
