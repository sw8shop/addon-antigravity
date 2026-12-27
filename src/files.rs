//! The files and folders of a message. Antigravity gets each as a link, which it also keeps in the conversation,
//! and a picture as a picture too: that one it does not give back with the conversation.

use crate::store::plain;
use base64::{Engine, prelude::BASE64_STANDARD};
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
};
use url::Url;

/// Antigravity refuses the whole message with a larger picture.
const LARGEST: u64 = 20_000_000;

/// The blocks of a message. The text is first, as a command such as `/plan` must be.
pub fn prompt(text: &str, paths: &[PathBuf]) -> Vec<Value> {
    let mut blocks = vec![];
    if !text.is_empty() || paths.is_empty() {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    for path in paths {
        if let Ok(Some((kind, bytes))) = picture(path) {
            blocks.push(json!({ "type": "image", "mimeType": kind, "data": BASE64_STANDARD.encode(bytes) }));
        }
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        // sw8shop gives only absolute paths.
        if let Ok(uri) = Url::from_file_path(path) {
            blocks.push(json!({ "type": "resource_link", "uri": uri.as_str(), "name": name }));
        }
    }
    blocks
}

/// The file of a link in the conversation.
pub fn path(link: &Value) -> Option<PathBuf> {
    Url::parse(link["uri"].as_str()?).ok()?.to_file_path().ok()
}

/// A picture that Gemini takes, by its first bytes: a wrong name would make Antigravity refuse the message.
fn picture(path: &Path) -> io::Result<Option<(&'static str, Vec<u8>)>> {
    let Some(mut file) = plain(path)? else { return Ok(None) };
    if file.metadata()?.len() > LARGEST {
        return Ok(None);
    }
    let mut bytes = vec![];
    file.by_ref().take(12).read_to_end(&mut bytes)?;
    let kind = match &*bytes {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P'] => "image/webp",
        [_, _, _, _, b'f', b't', b'y', b'p', b'h', b'e', b'i', b'c' | b'x'] => "image/heic",
        _ => return Ok(None),
    };
    file.read_to_end(&mut bytes)?;
    Ok(Some((kind, bytes)))
}
