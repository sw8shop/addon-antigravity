//! Runs the installed Google Antigravity CLI, `agy`, as an agent of sw8shop, also as the setup agent of a
//! draft. The daemon calls `launch`, `control <id>`, `answer`, `chat`, `plan check`, `forget`, `history`,
//! `import`, `read`, `update` and `setup`, and the hooks of Antigravity call `hook <file>`. It never sees a
//! login: the official CLI signs in and reads its own credentials.

mod account;
mod acp;
mod chat;
mod files;
mod import;
mod plan;
mod read;
mod search;
mod store;
mod times;
mod trust;
mod update;
mod usage;

use account::Login;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, SystemTime},
};
use store::Store;
use sw8_contract::{
    agent::{Ask, Controlled, DraftAddon, Event, Forget, Launch, Plain, Tone, UsageAnswer, UsageAsk},
    free::{Shell, free_line},
};
use uuid::Uuid;

const SETUP_AGENT: &str = include_str!("../notes/prompts/antigravity-setup.md");
const NOT_SIGNED_IN: &str =
    "Antigravity is not signed in on this computer. Use \"Sign in\", then start the agent again.";
const SIGNED_OUT: &str = "Not signed in at the last start. After you sign in, start the agent again.";
const EXPIRED: &str =
    "Google did not accept the login of Antigravity. Use \"Sign in\", then send your message again.";
/// The permission mode that Antigravity's own flag does not know: it asks before edits and commands.
const ASK: &str = "default";
/// Antigravity asks nothing. It is no mode of its own but a flag of a start, and only the user chooses it.
const FULL: &str = "full-access";
const SKIP: &str = "--dangerously-skip-permissions";

/// Antigravity's limit for its own compaction, for one start.
const LIMIT: &str = "AGY_CLI_AUTO_COMPACT_OVERRIDE";

/// The shell in which Antigravity runs a command. On Windows it loads the user's profile.
const SHELL: Shell = if cfg!(windows) { Shell::PowerShell } else { Shell::Posix };

/// What every start of Antigravity needs, in its terminal and in the chat.
struct Prepared {
    session: Uuid,
    /// For `--add-dir`: who the agent is, and the skills. Antigravity reads them again at each start.
    more: PathBuf,
    runtime: PathBuf,
    events: PathBuf,
    /// A draft's conversations stay in Antigravity's own folder.
    store: Option<Store>,
}

/// Antigravity reads what is in these without a question.
fn add_dirs(prepared: &Prepared, ask: &Ask) -> Result<[String; 4]> {
    let add = || "--add-dir".to_string();
    Ok([add(), utf8(&prepared.more)?, add(), utf8(&ask.files)?])
}

/// The stored conversation of the agent is not on this computer.
#[derive(Debug)]
struct Missing(Uuid);

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the conversation {} of this agent is missing", self.0)
    }
}

impl std::error::Error for Missing {}

/// What the hooks of one launch must know.
#[derive(Serialize, Deserialize)]
struct Run {
    events: PathBuf,
    /// `None` for a draft.
    data: Option<PathBuf>,
    /// See `store::records`.
    records: PathBuf,
    /// See `Ask::free`.
    free: Vec<Vec<String>>,
    /// See `Ask::program`.
    program: PathBuf,
    /// The chat's Antigravity: it tells its turns itself, so its hook reports only a limit.
    chat: bool,
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = match args[..] {
        ["launch"] => ask().and_then(|ask| launch(&ask)).and_then(print),
        ["control", id] => ask().and_then(|_| control(id)).and_then(print),
        ["answer"] => ask().and_then(|ask| answer(&ask)).and_then(print),
        ["chat"] => chat::run(),
        ["plan", "check"] => plan::check().and_then(print),
        ["forget"] => forget().and_then(print),
        ["history"] => import::history().and_then(print),
        ["import"] => import::import().and_then(print),
        ["read"] => read::run().and_then(print),
        ["search"] => search::run().and_then(print),
        ["usage"] => account_usage().and_then(print),
        ["update"] => update::run(),
        ["setup"] => account::page(),
        ["hook", run] => hook(Path::new(run)).and_then(print),
        _ => Err(anyhow!(
            "use launch, chat, answer, control ID, plan check, forget, history, import, read, search, usage, update, setup or hook FILE"
        )),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn print(answer: impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string(&answer)?);
    Ok(())
}

fn request<T: DeserializeOwned>() -> Result<T> {
    serde_json::from_reader(io::stdin()).context("the request of sw8shop")
}

fn ask() -> Result<Ask> {
    parse(request()?)
}

fn parse(ask: Ask) -> Result<Ask> {
    known(ask.contract, 1)?;
    Ok(ask)
}

fn known(contract: u32, ours: u32) -> Result<()> {
    if contract != ours {
        bail!("this addon does not know contract {contract}");
    }
    Ok(())
}

fn launch(ask: &Ask) -> Result<Launch> {
    let prepared = prepare(ask)?;
    write_hooks(&prepared, ask, &["SessionStart", "PreInvocation", "Stop"], false)?;

    let mut argv = vec!["agy".into(), "--conversation".into(), prepared.session.to_string()];
    argv.extend(add_dirs(&prepared, ask)?);
    // A shared server of Antigravity can still run an older version than this start.
    if agy(&["--help"], Duration::from_secs(2))?.is_some_and(|(_, help)| help.contains("--no-server")) {
        argv.push("--no-server".into());
    }
    if let Some(model) = &ask.agent.model {
        argv.extend(["--model".into(), model.clone()]);
    }
    if let Some(effort) = &ask.agent.effort {
        argv.extend(["--effort".into(), effort.clone()]);
    }
    let mut settings = json!({});
    match ask.options.get("permission").map(String::as_str) {
        Some(ASK) => settings["agentMode"] = json!(""),
        Some(FULL) => {
            settings["agentMode"] = json!("");
            argv.push(SKIP.into());
        }
        Some(mode) => argv.extend(["--mode".into(), mode.into()]),
        None => {}
    }
    // Only then: when the user answers Antigravity's own question about a folder, Antigravity saves all of
    // these in the settings of the user.
    if trust::is_kept(&ask.folder) {
        let mut all = trust::user();
        all.push(utf8(&sw8_platform::canonical(&ask.folder)?)?);
        settings["trustedWorkspaces"] = json!(all);
    }
    if settings != json!({}) {
        argv.extend(["--settings".into(), settings.to_string()]);
    }
    // No hook runs when Antigravity opens a conversation that exists. This one does, and Antigravity tells its
    // terminal itself when a question of its own stands before it.
    append(&prepared.events, &[Event::Session { id: prepared.session.to_string(), from: None }])?;
    let limit = ask.agent.auto_compact.map(|tokens| (LIMIT.into(), tokens.to_string()));
    let env = limit.into_iter().collect();
    Ok(Launch { argv, env, session: prepared.session.to_string(), setup: None })
}

/// What a short command of Antigravity says. `None`: it took too long. The login check can wait for seconds on the
/// keychain, and sw8shop gives a whole start 10 s, after which the agent stays stopped.
fn agy(args: &[&str], limit: Duration) -> io::Result<Option<(ExitStatus, String)>> {
    let (mut output, input) = io::pipe()?;
    let mut child = Command::new("agy")
        .args(args)
        .stdin(Stdio::null())
        .stdout(input.try_clone()?)
        .stderr(input)
        .spawn()?;
    let (said, all) = mpsc::channel();
    thread::spawn(move || {
        let mut text = vec![];
        let _ = output.read_to_end(&mut text);
        let _ = said.send(String::from_utf8_lossy(&text).into_owned());
    });
    let text = all.recv_timeout(limit).ok();
    if text.is_none() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    Ok(text.map(|text| (status, text)))
}

fn prepare(ask: &Ask) -> Result<Prepared> {
    // sw8shop made both folders itself. Only one launch gets new_folder, so the note comes before anything
    // that can stop the launch.
    if ask.new_folder || ask.draft.is_some() {
        trust::keep(&ask.folder)?;
    }
    let (Some(runtime), Some(events)) = (&ask.runtime, &ask.events) else {
        bail!("a launch needs its runtime folder");
    };
    let login = match account::login() {
        Login::SignedIn => signal("login", "Login", "Signed in", Tone::Ok),
        Login::SignedOut => {
            append(events, &[signal("login", "Login", SIGNED_OUT, Tone::Attention), sign_in()])?;
            bail!(NOT_SIGNED_IN);
        }
        Login::Unknown => signal("login", "Login", "Antigravity did not say", Tone::Unknown),
        Login::NotInstalled => bail!(acp::NOT_INSTALLED),
    };
    append(events, &[login, Event::Controls { ids: vec![] }])?;
    if let Some(version) = update::installed() {
        append(events, &[Event::Version { version }])?;
    }

    let store = Store::new(&ask.data, store::records()?)?;
    let known =
        ask.session.as_deref().map(str::parse::<Uuid>).transpose().context("the conversation's id")?;
    let new = || -> Result<Uuid> {
        if let Some(lost) = known.filter(|_| ask.used) {
            append(events, &[Event::ConversationMissing])?;
            return Err(Missing(lost).into());
        }
        let (id, _) =
            acp::once(&ask.folder, &[], &runtime.join("new.log"), |acp| acp::new(acp, &ask.folder))?;
        Ok(id.parse()?)
    };
    let draft = ask.draft.is_some();
    let session = match known {
        Some(id) if draft && store.place(id).is_file() => id,
        _ if draft => new()?,
        Some(old) if ask.fork => {
            let id = match store.fork(old, &ask.folder, runtime)? {
                Some(id) => id,
                None => new()?,
            };
            store.open(id)?;
            id
        }
        Some(id) if store.open(id)? => id,
        _ => {
            let id = new()?;
            store.open(id)?;
            id
        }
    };

    let more = runtime.join("sw8shop");
    let agents = more.join(".agents");
    let text = match &ask.draft {
        None => ask.prompts.identity.clone(),
        Some(draft) => setup_agent(&draft.addons),
    };
    fs::create_dir_all(agents.join("rules"))?;
    fs::write(agents.join("rules/role.md"), format!("---\ntrigger: always_on\n---\n{text}"))?;
    for (name, text) in &ask.prompts.skills {
        let skill = agents.join("skills").join(name);
        fs::create_dir_all(&skill)?;
        fs::write(skill.join("SKILL.md"), text)?;
    }
    Ok(Prepared {
        session,
        more,
        runtime: runtime.clone(),
        events: events.clone(),
        store: (!draft).then_some(store),
    })
}

fn setup_agent(addons: &[DraftAddon]) -> String {
    let (_, prompt) =
        SETUP_AGENT.split_once("\n<!-- prompt -->\n").expect("the file has the line <!-- prompt -->");
    let addon = |addon: &DraftAddon| match &addon.description {
        Some(text) => format!("- {}: {}. {text}", addon.id, addon.name),
        None => format!("- {}: {}", addon.id, addon.name),
    };
    prompt.replace("{addons}", &addons.iter().map(addon).collect::<Vec<_>>().join("\n"))
}

/// Hands the user's answer to the chat that waits for it. A late one finds no open question there.
fn answer(ask: &Ask) -> Result<Value> {
    let (Some(runtime), Some(question), Some(answers)) = (&ask.runtime, &ask.question, &ask.answers) else {
        bail!("an answer needs the runtime folder, the question and the answers");
    };
    // The id becomes a file name.
    let id: Uuid = question.parse().context("the question is not one of this addon")?;
    let folder = runtime.join("answers");
    fs::create_dir_all(&folder)?;
    let temp = folder.join(format!(".{id}"));
    fs::write(&temp, serde_json::to_vec(answers)?)?;
    fs::rename(temp, folder.join(format!("{id}.json")))?;
    Ok(json!({}))
}

fn control(id: &str) -> Result<Controlled> {
    match id {
        "sign_in" => Ok(Controlled {
            terminal: Some(Plain { argv: vec!["agy".into(), "login".into()] }),
            ..Controlled::default()
        }),
        _ => bail!("there is no control {id:?}"),
    }
}

/// Deletes the conversation of a draft's setup agent with Antigravity's own command.
fn forget() -> Result<Value> {
    let ask: Forget = request()?;
    known(ask.contract, 1)?;
    let id: Uuid = ask.session.parse().context("the conversation's id")?;
    // It is gone already.
    if !store::agy()?.join(format!("conversations/{id}.db")).exists() {
        return Ok(json!({}));
    }
    let mut command = Command::new("agy");
    command.args(["conversations", "clean", "--yes", &id.to_string()]).stdin(Stdio::null());
    let output = command.output().context("agy conversations clean")?;
    if !output.status.success() {
        bail!("Antigravity did not delete it: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(json!({}))
}

/// The hook for the free commands of sw8shop, and those for the events in `also`.
fn write_hooks(prepared: &Prepared, ask: &Ask, also: &[&str], chat: bool) -> Result<()> {
    let file = prepared.runtime.join("run.json");
    let data = prepared.store.as_ref().map(|_| ask.data.clone());
    let run = Run {
        events: prepared.events.clone(),
        data,
        records: store::records()?,
        free: ask.free.clone(),
        program: ask.program.clone(),
        chat,
    };
    fs::write(&file, serde_json::to_vec(&run)?)?;
    let hook = json!([{ "command": hook_command(&file)?, "timeout": 10 }]);
    let mut hooks = json!({ "PreToolUse": [{ "matcher": "^run_command$", "hooks": hook }] });
    for event in also {
        hooks[*event] = hook.clone();
    }
    fs::write(prepared.more.join(".agents/hooks.json"), json!({ "sw8shop": hooks }).to_string())?;
    Ok(())
}

/// The line that Antigravity gives to `sh -c`, or to `cmd` on Windows.
fn hook_command(run: &Path) -> Result<String> {
    let quoted = |path: &Path| -> Result<String> {
        let path = utf8(path)?;
        Ok(if cfg!(windows) { format!("\"{path}\"") } else { format!("'{}'", path.replace('\'', "'\\''")) })
    };
    Ok(format!("{} hook {}", quoted(&env::current_exe()?)?, quoted(run)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hook {
    hook_event_name: String,
    conversation_id: Uuid,
    /// Another one in a subagent.
    root_conversation_id: Option<Uuid>,
    invocation_num: Option<u64>,
    fully_idle: Option<bool>,
    #[serde(default)]
    error: String,
}

/// Before Antigravity asks about a command. Only a line that is one plain call of `sw8shop` with a command from the
/// daemon's list runs without a question and outside Antigravity's sandbox, because `sw8shop` cannot reach its daemon
/// from inside. So the sandbox does not limit what these commands do, such as a message to another agent. The line
/// then names our program by its path, so that no other `sw8shop` runs. For any other line, `{}` leaves the decision
/// to Antigravity.
fn before_command(event: &Value, run: &Run) -> Value {
    let line = event["toolCall"]["args"]["CommandLine"].as_str();
    match line.and_then(|line| free_line(line, &run.free, &run.program, SHELL)) {
        Some(line) => {
            json!({ "decision": "auto_approve", "overwrite": { "BypassSandbox": true, "CommandLine": line } })
        }
        None => json!({}),
    }
}

/// The verb `usage`, which has 10 s.
fn account_usage() -> Result<UsageAnswer> {
    let ask: UsageAsk = request()?;
    known(ask.contract, 1)?;
    let windows = usage::read(Duration::from_secs(9));
    if windows.is_empty() {
        bail!("Antigravity does not tell its usage now");
    }
    Ok(UsageAnswer { account: None, windows })
}

/// All events but `PreToolUse` are of Antigravity's terminal, and of the chat only `Stop` for a limit, because the
/// chat's message of one does not say when it resets.
fn hook(file: &Path) -> Result<Value> {
    let mut input = vec![];
    io::stdin().read_to_end(&mut input)?;
    let event: Value = serde_json::from_slice(&input).context("the event of Antigravity")?;
    let started = fs::metadata(file)?.modified()?;
    let run: Run = serde_json::from_slice(&fs::read(file)?)?;
    if event["hookEventName"] == "PreToolUse" {
        return Ok(before_command(&event, &run));
    }
    let hook: Hook = serde_json::from_value(event).context("the event of Antigravity")?;
    let id = hook.conversation_id;
    if hook.root_conversation_id.is_some_and(|root| root != id) {
        return Ok(json!({}));
    }
    let mut lines = vec![];
    if run.chat {
        lines.extend(chat::limit(&hook.error));
    } else if hook.hook_event_name != "Stop" {
        // Only the first call of the model in a turn. The session comes first: a turn makes the last one used.
        if hook.invocation_num.unwrap_or_default() == 0 {
            lines.push(conversation(&run, id, started)?);
        }
        if hook.hook_event_name == "PreInvocation" && hook.invocation_num == Some(0) {
            lines.push(Event::Turn { state: "started".into() });
        }
    } else {
        if chat::expired(&hook.error) {
            lines.extend([signal("login", "Login", EXPIRED, Tone::Attention), sign_in()]);
        }
        if let Some(limit) = chat::limit(&hook.error) {
            lines.push(limit);
        }
        if hook.fully_idle != Some(false) {
            lines.push(Event::Turn { state: "ended".into() });
        }
        if let Some(data) = &run.data {
            let store = Store::new(data, run.records.clone())?;
            if belongs(&store, id, started)? {
                store.save(id)?;
            }
        }
    }
    append(&run.events, &lines)?;
    Ok(json!({}))
}

/// One that Antigravity made since the start is the agent's too.
fn belongs(store: &Store, id: Uuid, started: SystemTime) -> Result<bool> {
    let made = || store.place(id).metadata().and_then(|file| file.created()).is_ok_and(|at| at >= started);
    Ok(store.has(id)? || made())
}

/// The user can open another conversation in the terminal.
fn conversation(run: &Run, id: Uuid, started: SystemTime) -> Result<Event> {
    let session = Event::Session { id: id.to_string(), from: None };
    let Some(data) = &run.data else { return Ok(session) };
    if belongs(&Store::new(data, run.records.clone())?, id, started)? {
        return Ok(session);
    }
    let text = "Antigravity opened one that is not from this project. It stays where it is, and the next start \
        opens the last one of the project.";
    Ok(signal("conversation", "Conversation", text, Tone::Attention))
}

fn sign_in() -> Event {
    Event::Controls { ids: vec!["sign_in".into()] }
}

fn signal(id: &str, label: &str, text: &str, tone: Tone) -> Event {
    Event::Signal { id: id.into(), label: label.into(), text: Some(text.into()), tone, switch: None }
}

/// With one write, because two programs can write at the same time.
fn append(events: &Path, lines: &[Event]) -> Result<()> {
    let mut text = String::new();
    for line in lines {
        text.push_str(&serde_json::to_string(line)?);
        text.push('\n');
    }
    let mut file = fs::OpenOptions::new().create(true).append(true).open(events)?;
    Ok(file.write_all(text.as_bytes())?)
}

fn utf8(path: &Path) -> Result<String> {
    Ok(path.to_str().with_context(|| format!("{} is not UTF-8", path.display()))?.to_string())
}
