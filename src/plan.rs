//! `plan check`, and the models and efforts that Antigravity offers to this login.

use crate::{
    account::{self, Login},
    acp, known, request,
};
use anyhow::{Context, Result, bail};
use std::process::{Command, Stdio};
use sw8_contract::agent::{Check, CheckAsk, Choice, Model};

const SIGN_IN: &str = "Antigravity is not signed in on this computer. Sign in, then try again.";
/// The thinking levels of Antigravity, under its own names.
const EFFORTS: [(&str, &str); 6] = [
    ("none", "None"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra"),
    ("max", "Max"),
];

pub fn check() -> Result<Check> {
    let ask: CheckAsk = request()?;
    known(ask.contract, 2)?;
    let problem = |text: String| Check { problem: Some(text), setup: true, ..Check::default() };
    Ok(match account::login() {
        Login::NotInstalled => problem(acp::NOT_INSTALLED.into()),
        Login::SignedOut => problem(SIGN_IN.into()),
        _ => match list() {
            Ok(models) => Check { efforts: shared(&models), models, ..Check::default() },
            Err(e) => problem(format!("{e:#}")),
        },
    })
}

/// `agy models`: one model a line, its id, a tab and its name.
fn list() -> Result<Vec<Model>> {
    let output = Command::new("agy").arg("models").stdin(Stdio::null()).output().context("agy models")?;
    if !output.status.success() {
        bail!("Antigravity gave no models: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(models(text.lines().filter_map(|line| line.split_once('\t'))))
}

/// Antigravity lists each effort of a model as a model of its own: `gemini-4-neon-high`, "Gemini 4 Neon
/// (High)". Here they are one model with its efforts, as in Antigravity's own menu.
pub fn models<'a>(all: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<Model> {
    let mut models: Vec<Model> = vec![];
    for (id, name) in all {
        let (id, name) = (id.trim(), name.trim());
        let effort = EFFORTS.iter().find(|(effort, _)| {
            name.ends_with(')') && id.strip_suffix(effort).is_some_and(|rest| rest.ends_with('-'))
        });
        let (id, name) = match effort {
            Some((effort, _)) => {
                (&id[..id.len() - effort.len() - 1], name.rsplit_once(" (").map_or(name, |(name, _)| name))
            }
            None => (id, name),
        };
        let at = models.iter().position(|model| model.id == id).unwrap_or_else(|| {
            models.push(Model { id: id.into(), name: name.into(), efforts: vec![] });
            models.len() - 1
        });
        models[at].efforts.extend(effort.map(|(id, name)| Choice { id: (*id).into(), name: (*name).into() }));
    }
    let order = |choice: &Choice| EFFORTS.iter().position(|(id, _)| *id == choice.id);
    models.iter_mut().for_each(|model| model.efforts.sort_by_key(order));
    models
}

/// Antigravity does not say here which model it starts with, so these are the efforts that each one takes.
fn shared(models: &[Model]) -> Vec<Choice> {
    let Some(first) = models.first() else { return vec![] };
    first.efforts.iter().filter(|e| models.iter().all(|m| m.efforts.contains(e))).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_has_its_efforts_in_order() {
        let all = [
            ("gemini-4-neon-high", "Gemini 4 Neon (High)"),
            ("gemini-4-neon-xhigh", "Gemini 4 Neon (XHigh)"),
            ("gemini-4-neon-low", "Gemini 4 Neon (Low)"),
            ("gemini-3.1-pro-low", "Gemini 3.1 Pro (Low)"),
            ("other-model", "Other"),
        ];
        let models = models(all.into_iter());
        let ids = |efforts: &[Choice]| efforts.iter().map(|e| e.id.clone()).collect::<Vec<_>>();
        assert_eq!((&*models[0].id, &*models[0].name), ("gemini-4-neon", "Gemini 4 Neon"));
        assert_eq!(ids(&models[0].efforts), ["low", "high", "xhigh"]);
        assert_eq!((&*models[2].id, models[2].efforts.len()), ("other-model", 0));
        assert_eq!(ids(&shared(&models[..2])), ["low"]);
    }
}
