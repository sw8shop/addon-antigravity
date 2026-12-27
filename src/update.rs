//! `update`: which Antigravity CLI is installed, which one is the newest, and the update itself, with
//! Antigravity's own `agy update`. It is the only way for the one kind of install that Google offers.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    env,
    io::{BufRead, BufReader, Read},
    process::{Command, Stdio},
    thread,
    time::Duration,
};
use sw8_contract::agent::{CliVersion, InstallLine, Update};

/// What Antigravity's own updater reads. Every computer asks for this one file, also Windows, so that the
/// request says nothing about the computer. Only its version counts.
const NEWEST: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/darwin_arm64.json";
/// Turns off Antigravity's own updates, so the addon does not ask for a newer version either.
const NO_UPDATES: &str = "AGY_CLI_DISABLE_AUTO_UPDATE";

pub fn run() -> Result<()> {
    match crate::request()? {
        Update::Check => crate::print(CliVersion {
            title: "Antigravity".into(),
            installed: installed(),
            newest: newest(),
            command: None,
            // The new file takes the place of the old one, which runs on under another name.
            stops: false,
            outside: None,
        }),
        Update::Install => {
            let problem = update(installed().as_deref()).err().map(|e| format!("{e:#}"));
            crate::print(InstallLine::Installed { installed: installed(), problem })
        }
    }
}

fn update(before: Option<&str>) -> Result<()> {
    let mut command = Command::new("agy");
    command.arg("update").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().context("the update did not start")?;
    // At the same time, because agy waits while nobody reads it.
    let mut stderr = child.stderr.take().context("agy has no output")?;
    let errors = thread::spawn(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).map(|_| text)
    });
    let mut last = String::new();
    for line in
        BufReader::new(child.stdout.take().context("agy has no output")?).lines().map_while(Result::ok)
    {
        // "⟳ Downloading update..."
        if let Some(step) = line.trim().strip_prefix('⟳') {
            let step = step.split("...").next().unwrap_or(step).trim().into();
            crate::print(InstallLine::Step { step })?;
        }
        if !line.trim().is_empty() {
            last = line;
        }
    }
    let errors = errors.join().unwrap_or_else(|_| Ok(String::new()))?;
    let good = child.wait()?.success();
    if let Some(error) = errors.lines().rfind(|line| !line.trim().is_empty()) {
        last = error.into();
    }
    let Some(now) = installed() else {
        bail!("Antigravity does not start after the update: {}", last.trim())
    };
    // It also updates itself, so it can be the newest already. But a system can get a version later.
    if good && (Some(now.as_str()) != before || newest().is_none_or(|newest| !is_newer(&newest, &now))) {
        return Ok(());
    }
    bail!("Antigravity stays at {now}. It said: {}", last.trim())
}

/// The version of the `agy` in the PATH.
pub fn installed() -> Option<String> {
    let (status, said) = crate::agy(&["--version"], Duration::from_secs(2)).ok()??;
    let mut words = said.split_whitespace();
    words
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))
        .filter(|_| status.success())
        .map(String::from)
}

/// `None`: not known, or the user turned off Antigravity's updates, so nobody is asked.
fn newest() -> Option<String> {
    if env::var_os(NO_UPDATES).is_some_and(|value| !value.is_empty()) {
        return None;
    }
    // `-q`: also not by the user's own curl settings.
    let mut curl = sw8_platform::system("curl");
    curl.args(["-q", "-fsSL", "--max-time", "7", "-A", "curl", NEWEST]).stdin(Stdio::null());
    let output = curl.output().ok().filter(|output| output.status.success())?;
    let version = serde_json::from_slice::<Value>(&output.stdout).ok()?["version"].as_str()?.to_string();
    version.starts_with(|c: char| c.is_ascii_digit()).then_some(version)
}

fn is_newer(one: &str, other: &str) -> bool {
    let numbers = |version: &str| version.split('.').map(|n| n.parse().unwrap_or(0)).collect::<Vec<u64>>();
    numbers(one) > numbers(other)
}
