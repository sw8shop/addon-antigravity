//! `chat`: one agent's Antigravity as `agy acp`, without a terminal. Its updates become the chat lines of
//! sw8shop, and its questions go to the events file. Loading the conversation replays it, which is the history.

use crate::{
    FULL, Missing, Prepared,
    acp::{Acp, Said},
    append, files, parse, plan, prepare, read,
    store::{Notes, Store, defaults},
    times::{self, Turn, millis},
    trust, usage, write_hooks,
};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::Duration,
};
use sw8_contract::{
    agent::{Answer, Ask, Event, Tone},
    chat::{self, ChatIn, ChatOut, Choice, Item, Problem, Settings, Status, Step},
};
use uuid::Uuid;

const UNTRUSTED: &str = "Antigravity did not start, because you do not trust this folder now. Start the agent again \
    to decide anew.";
const KEPT: &str = "Stopped before Antigravity read your last message. It stays in the conversation, and Antigravity \
    reads it with your next one.";
/// Antigravity refuses an empty message, and after a stop it reads the waiting ones only with a next one. So this
/// one, which the chat does not show.
pub const GO_ON: &str = "\u{200b}";
/// A page of items must stay far below one frame of the client protocol.
const DETAIL: usize = 64 * 1024;
/// The mode of an agent whose user chose none, where Antigravity offers it to this account.
const AUTO: &str = "auto";
const FULL_FROM: &str = "Antigravity gets full access at its next start. Restart the agent to give it now. Its \
    conversation goes on.";
const FULL_UNTIL: &str = "Antigravity keeps full access until its next start. Restart the agent to take it away now. \
    Its conversation goes on.";

/// A request of Antigravity that waits for the user.
struct Open {
    id: Value,
    method: String,
    params: Value,
    /// Milliseconds.
    asked: u64,
}

impl Open {
    fn tool(&self) -> Option<&str> {
        self.params["toolCallId"].as_str().or(self.params["toolCall"]["toolCallId"].as_str())
    }
}

/// The compaction that runs.
struct Compaction {
    /// Its line in the chat.
    id: String,
    before: Option<u64>,
    /// The agent that asked for it, `None` for the user.
    by: Option<String>,
    /// What to keep and what to drop.
    instructions: Option<String>,
    problem: Option<String>,
}

#[derive(Default)]
pub struct State {
    /// Loading replays the conversation. What comes later is new.
    live: bool,
    /// The whole conversation, in its order.
    // In memory, because Antigravity replays only all of it.
    pub items: Vec<Item>,
    /// The request of the last message. Antigravity answers it when the turn ends, and an earlier one as soon as a
    /// new message joins its turn.
    prompt: Option<u64>,
    /// The messages that sw8shop sent, also before this start.
    sent: HashSet<String>,
    /// A message joined the turn, and the model did not go on since then: `message` at that time.
    unread: Option<String>,
    thinking: bool,
    /// The id of the message that streams now, or streamed last.
    message: String,
    stopping: bool,
    /// The stop keeps the waiting messages: the next turn starts with them.
    keeping: bool,
    open: HashMap<Uuid, Open>,
    settings: Settings,
    /// The status that the chat said last.
    said: String,
    turn: Option<Turn>,
    compaction: Option<Compaction>,
    /// The tokens of the context.
    context: Option<u64>,
    /// Unix seconds: the last answer of the model.
    answered: Option<u64>,
    /// When each running tool began, in milliseconds, and later by the time in which it waited for the user.
    tools: HashMap<String, u64>,
    /// `None` for a look at a conversation that does not run.
    times: Option<Notes>,
}

struct Chat {
    acp: OnceLock<Arc<Acp>>,
    /// It runs with full access, until it ends.
    full: bool,
    state: Mutex<State>,
    prepared: Prepared,
    sent: Notes,
    ids: Notes,
    /// A turn ended, so the usage of the account can be another one.
    turned: Sender<()>,
}

pub fn run() -> Result<()> {
    let mut input = BufReader::new(io::stdin());
    let mut first = String::new();
    input.read_line(&mut first)?;
    let ask = parse(serde_json::from_str(&first).context("the request of sw8shop")?)?;
    let asked = !ask.new_folder && ask.draft.is_none() && !trust::trusted(&ask.folder)?;
    if asked && !ask_trust(&ask)? {
        return problem(UNTRUSTED.into(), false);
    }
    let prepared = match prepare(&ask) {
        Ok(prepared) => prepared,
        Err(error) => return problem(format!("{error:#}"), error.is::<Missing>()),
    };
    write_hooks(&prepared, &ask, &["Stop"], true)?;
    let store = Store::new(&ask.data, crate::store::records()?)?;
    let (times, sent) = (Some(store.times(prepared.session)), store.sent());
    let ids = store.ids(prepared.session);
    let known = sent.read().unwrap_or_default().lines().map(String::from).collect();
    let mut args = crate::add_dirs(&prepared, &ask)?.to_vec();
    let full = ask.options.get("permission").is_some_and(|mode| mode == FULL);
    if full {
        args.push(crate::SKIP.into());
    }
    let log = prepared.runtime.join("agy.log");
    let (turned, turns) = mpsc::channel();
    let chat = Arc::new(Chat {
        acp: OnceLock::new(),
        full,
        state: Mutex::new(State { sent: known, times, ..State::default() }),
        prepared,
        sent,
        ids,
        turned,
    });
    let reading = chat.clone();
    let limit = ask.agent.auto_compact.map(|tokens| tokens.to_string());
    let env: Vec<_> = limit.iter().map(|tokens| (crate::LIMIT, Path::new(tokens))).collect();
    let (acp, reader) = Acp::start(&ask.folder, &args, &env, &log, move |acp, said| reading.said(acp, said))?;
    let _ = chat.acp.set(acp.clone());
    let load = json!({ "sessionId": chat.prepared.session, "cwd": ask.folder, "mcpServers": [] });
    let loaded = match acp.call("session/load", load) {
        Ok(loaded) => loaded,
        Err(error) => {
            acp.end();
            let error = format!("{error:#}");
            if expired(&error) {
                chat.signed_out();
                return problem(crate::NOT_SIGNED_IN.into(), false);
            }
            return problem(format!("Antigravity could not open the conversation: {error}"), false);
        }
    };
    chat.begin(&loaded, &ask)?;
    if asked {
        // sw8shop asked for the history while the question was open, and gave up.
        for item in &chat.state().items {
            emit(&ChatOut::Item(item.clone()));
        }
    }

    thread::spawn(move || tell_usage(turns));

    let closed = Arc::new(AtomicBool::new(false));
    {
        let (chat, closed, folder) = (chat.clone(), closed.clone(), ask.folder.clone());
        thread::spawn(move || {
            for line in input.lines().map_while(Result::ok) {
                if let Ok(request) = serde_json::from_str::<ChatIn>(&line) {
                    chat.request(request, &folder);
                }
            }
            closed.store(true, Ordering::SeqCst);
            chat.acp().close();
        });
    }
    {
        let chat = chat.clone();
        thread::spawn(move || chat.inbox());
    }
    let _ = reader.join();
    acp.end();
    if let Some(store) = &chat.prepared.store {
        store.save(chat.prepared.session)?;
    }
    if closed.load(Ordering::SeqCst) {
        return Ok(());
    }
    let log = fs::read_to_string(&log).unwrap_or_default();
    let last = log.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("it said nothing");
    problem(format!("Antigravity ended: {last}"), false)
}

fn problem(text: String, missing: bool) -> Result<()> {
    emit(&ChatOut::Problem(Problem { text, missing, terminal: false }));
    Ok(())
}

/// `agy acp` asks nothing about a folder, so it would run in one that its user never trusted. The chat asks in
/// its place, and only this addon keeps the yes.
fn ask_trust(ask: &Ask) -> Result<bool> {
    let (Some(runtime), Some(events)) = (&ask.runtime, &ask.events) else {
        bail!("a chat needs its runtime folder");
    };
    let id = Uuid::new_v4();
    let text = format!(
        "Antigravity can read and change the files in {} and run its programs. Say yes only if you know where the \
         folder comes from. sw8shop keeps your answer on this computer and changes no setting of Antigravity.",
        ask.folder.display()
    );
    let option = |id: &str, label: &str| json!({ "id": id, "label": label, "description": "" });
    let options = [option("yes", "Yes, I trust it"), option("no", "No")];
    let part = json!({ "id": "0", "text": "", "other": false, "options": options });
    let question = json!({ "id": id, "header": "Do you trust this folder?", "text": text, "parts": [part] });
    append(events, &[Event::Question(question)])?;
    emit(&ChatOut::Status(Status {
        state: "waiting".into(),
        since: millis() / 1000,
        turn: None,
        background: false,
    }));
    let file = runtime.join("answers").join(format!("{id}.json"));
    let yes = loop {
        if let Ok(bytes) = fs::read(&file) {
            let _ = fs::remove_file(&file);
            let answers: BTreeMap<String, Answer> = serde_json::from_slice(&bytes)?;
            break matches!(answers.get("0"), Some(Answer::Option(chosen)) if chosen == "yes");
        }
        // The user may answer another agent of the same folder, or Antigravity itself.
        if trust::trusted(&ask.folder)? {
            break true;
        }
        thread::sleep(Duration::from_millis(200));
    };
    append(events, &[Event::QuestionEnd { id: id.to_string() }])?;
    if yes {
        trust::keep(&ask.folder)?;
    }
    Ok(yes)
}

/// Says the usage of the account at the start and at each change.
fn tell_usage(turns: Receiver<()>) {
    let mut said = vec![];
    loop {
        let windows = usage::read(Duration::from_secs(30));
        if !windows.is_empty() && windows != said {
            said = windows;
            emit(&ChatOut::Usage { account: None, windows: said.clone() });
        }
        if turns.recv().is_err() {
            return;
        }
        // Several turns that ended meanwhile need one look.
        turns.try_iter().for_each(drop);
    }
}

/// One line for sw8shop. Each takes the lock of stdout once, so lines of two threads never mix.
fn emit(line: &ChatOut) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{}", serde_json::to_string(line).unwrap_or_default());
    let _ = out.flush();
}

impl State {
    /// Says the status once per change.
    fn tell(&mut self) {
        let new = match () {
            () if !self.open.is_empty() => "waiting",
            () if self.prompt.is_some() && self.thinking => "thinking",
            () if self.prompt.is_some() => "working",
            () => "idle",
        };
        if let Some(turn) = &mut self.turn {
            turn.pass(&self.said);
        }
        if self.live && self.said != new {
            self.said = new.into();
            let turn = self.turn.as_ref().map(Turn::start);
            emit(&ChatOut::Status(Status {
                state: new.into(),
                since: millis() / 1000,
                turn,
                background: false,
            }));
        }
    }

    fn end_turn(&mut self, stopped: bool) {
        let Some(mut turn) = self.turn.take() else { return };
        turn.pass(&self.said);
        let mut own = self.items[turn.first..].iter().rev();
        let last = own.find(|item| item.kind == "agent" || item.kind == "tool");
        let item = turn.end(last.map(|item| &*item.id), stopped);
        // Without an answer the history has no place for it.
        if let (Some(_), Some(times)) = (last, &self.times) {
            times::keep(times, &item);
        }
        self.put(item);
    }

    /// The user answered it, or nobody waits for it any more.
    fn close(&mut self, id: Uuid) -> Option<Open> {
        let open = self.open.remove(&id)?;
        if let Some(began) = open.tool().and_then(|tool| self.tools.get_mut(tool)) {
            *began += millis().saturating_sub(open.asked);
        }
        Some(open)
    }

    /// New, or again whole.
    fn put(&mut self, item: Item) {
        if self.live {
            emit(&ChatOut::Item(item.clone()));
        }
        match self.items.iter_mut().rev().find(|known| known.id == item.id) {
            Some(known) => *known = item,
            None => self.items.push(item),
        }
    }

    /// Counts the messages of the user, as `search` does.
    fn user_id(&self) -> String {
        format!("user-{}", self.items.iter().filter(|item| item.kind == "user").count())
    }

    fn context(&self) {
        let context =
            chat::Context { tokens: self.context, model: self.settings.model.clone(), at: self.answered };
        emit(&ChatOut::Context(context));
    }

    /// The id of the next line of a compaction. It counts them, so the history gives each the same id again.
    fn compaction_id(&self) -> String {
        format!("compact-{}", self.items.iter().filter(|item| item.id.starts_with("compact-")).count())
    }

    fn compacted(&mut self, error: Option<&String>, stopped: bool) {
        let Some(done) = self.compaction.take() else { return };
        let (before, after) = (done.before, self.context);
        // A warning after a smaller context is about the answer that follows the compaction.
        let warned = done.problem.filter(|_| after >= before);
        let stop = stopped.then(|| "The compaction was stopped.".into());
        let problem = error.cloned().or(stop).or(warned);
        let by = done.by.map(|by| format!(", by {by}")).unwrap_or_default();
        let asked = done.instructions.map(|text| format!(": {text}")).unwrap_or_default();
        let text = match (&problem, before, after) {
            (Some(problem), ..) => format!("The compaction failed: {}", problem.trim()),
            (None, Some(before), Some(after)) => {
                format!("Compacted from {} to {} tokens{by}{asked}", short(before), short(after))
            }
            _ => format!("Compacted the conversation{by}{asked}"),
        };
        let line = item(done.id, "notice", &text);
        if let Some(times) = &self.times {
            times::keep(times, &line);
        }
        self.put(line);
        emit(&ChatOut::Compacted { before, after, problem });
    }

    fn notice(&mut self, text: &str) {
        self.put(item(Uuid::new_v4().to_string(), "notice", text));
    }

    pub fn show(&mut self, update: &Value) {
        let text = update["content"]["text"].as_str().unwrap_or_default();
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            // A message of this chat is there already.
            "user_message_chunk" if self.live || text == GO_ON => {}
            // Its files follow the text of a message. One without a text begins with them.
            "user_message_chunk" if update["content"]["type"] == "resource_link" => {
                let Some(path) = files::path(&update["content"]) else { return };
                match self.items.last_mut().filter(|last| last.kind == "user") {
                    Some(last) => last.paths.push(path),
                    None => {
                        let id = self.user_id();
                        self.put(Item {
                            state: Some("sent".into()),
                            paths: vec![path],
                            ..item(id, "user", "")
                        });
                    }
                }
            }
            // A compaction is a command in Antigravity's history, with its instructions as a second piece.
            "user_message_chunk" if text == "/compact" => {
                let id = self.compaction_id();
                self.put(item(id, "notice", "Compacted the conversation"));
            }
            "user_message_chunk"
                if text.starts_with(' ')
                    && self.items.last().is_some_and(|last| last.id.starts_with("compact-")) =>
            {
                if let Some(line) = self.items.last_mut() {
                    line.text = format!("{}: {}", line.text, text.trim_start());
                }
            }
            "user_message_chunk" => {
                // In Plan mode Antigravity keeps a message as its own command and the text, in two pieces.
                if text.starts_with(' ')
                    && self.items.last().is_some_and(|last| last.kind == "user" && last.text == "/plan")
                {
                    self.items.pop();
                }
                let id = self.user_id();
                self.put(Item { state: Some("sent".into()), ..item(id, "user", text.trim_start()) });
            }
            "agent_message_chunk" => {
                let id = update["messageId"].as_str().unwrap_or("message").to_string();
                self.thinking = false;
                if self.message != id {
                    self.message = id.clone();
                    self.put(item(id, "agent", text.trim_start()));
                } else if let Some(at) = self.items.iter().rposition(|item| item.id == id) {
                    self.items[at].text.push_str(text);
                    if self.live {
                        emit(&ChatOut::Append { id, text: text.into() });
                    }
                }
            }
            "agent_thought_chunk" => self.thinking = true,
            "usage_update" => {
                self.context = update["used"].as_u64();
                if !update["_meta"]["antigravity"]["turnUsage"].is_null() && self.prompt.is_some() {
                    self.answered = Some(millis() / 1000);
                }
                if self.live {
                    self.context();
                }
            }
            "tool_call" | "tool_call_update" => {
                self.thinking = false;
                self.tool(update);
            }
            "plan" => {
                let steps = update["entries"].as_array().into_iter().flatten().map(|entry| Step {
                    text: entry["content"].as_str().unwrap_or_default().into(),
                    state: match entry["status"].as_str() {
                        Some("completed") => "done",
                        Some("in_progress") => "running",
                        _ => "pending",
                    }
                    .into(),
                });
                let steps = steps.collect();
                self.put(Item { steps, ..item("plan".into(), "plan", "") });
            }
            _ => {}
        }
    }

    fn tool(&mut self, update: &Value) {
        let Some(id) = update["toolCallId"].as_str() else { return };
        let known = self.items.iter().rfind(|item| item.id == id).cloned();
        if self.live && known.is_none() {
            self.tools.insert(id.into(), millis());
        }
        let mut tool = known.unwrap_or_else(|| item(id.into(), "tool", ""));
        if let Some(title) = update["title"].as_str() {
            tool.text = match update["kind"].as_str() {
                Some("execute") => format!("Run {title}"),
                _ => title.into(),
            };
        }
        let status = update["status"].as_str();
        if let Some(status) = status {
            tool.state = Some(
                match status {
                    "completed" => "done",
                    "failed" => "failed",
                    _ => "running",
                }
                .into(),
            );
        }
        if matches!(status, Some("completed" | "failed"))
            && let Some(began) = self.tools.remove(id)
        {
            tool.took = Some(millis().saturating_sub(began) / 1000);
            if let Some(times) = &self.times {
                times::keep(times, &tool);
            }
        }
        if let Some(content) = update["content"].as_array() {
            let detail = detail(content);
            tool.size = (detail.len() > DETAIL).then_some(detail.len() as u64);
            tool.detail = (!detail.is_empty()).then(|| cut(detail));
        }
        self.put(tool);
    }
}

fn short(tokens: u64) -> String {
    if tokens < 1000 { tokens.to_string() } else { format!("{}k", (tokens + 500) / 1000) }
}

fn item(id: String, kind: &str, text: &str) -> Item {
    Item { id, kind: kind.into(), text: text.into(), at: millis() / 1000, ..Item::default() }
}

impl Chat {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn acp(&self) -> &Acp {
        self.acp.get().expect("the chat starts Antigravity first")
    }

    /// After the replay: gives Antigravity the choices of the agent, and says what there is.
    fn begin(&self, loaded: &Value, ask: &Ask) -> Result<()> {
        self.settings(loaded);
        let modes = self.state().settings.permissions.clone();
        let wanted = ask.options.get("permission").map(String::as_str);
        let wanted = if self.full { Some(crate::ASK) } else { wanted };
        let mode = wanted.or_else(|| modes.iter().any(|mode| mode.id == AUTO).then_some(AUTO));
        let mut problems = vec![];
        for (option, value) in [
            ("model", ask.agent.model.as_deref()),
            ("thought_level", ask.agent.effort.as_deref()),
            ("mode", mode),
        ] {
            if let Some(value) = value
                && let Err(error) = self.option(option, value)
            {
                problems.push(format!("Antigravity refused \"{value}\": {error:#}"));
            }
        }
        emit(&ChatOut::Session { id: self.prepared.session.to_string() });
        let mut state = self.state();
        let state = &mut *state;
        if let Some(times) = &state.times {
            times::ids(&mut state.items, &self.ids);
            times::add(&mut state.items, times);
        }
        state.live = true;
        emit(&ChatOut::Settings(state.settings.clone()));
        if state.context.is_some() {
            state.context();
        }
        problems.iter().for_each(|text| state.notice(text));
        state.tell();
        Ok(())
    }

    /// Antigravity answers with all its choices, because the efforts depend on the model.
    fn option(&self, option: &str, value: &str) -> Result<()> {
        let ask = json!({ "sessionId": self.prepared.session, "configId": option, "value": value });
        let answer = self.acp().call("session/set_config_option", ask)?;
        self.settings(&answer);
        Ok(())
    }

    /// `said`: an answer or an update of Antigravity with `configOptions`, and at the start with its models.
    fn settings(&self, said: &Value) {
        let mut state = self.state();
        let settings = &mut state.settings;
        if let Some(all) = said["models"]["availableModels"].as_array() {
            let all = all.iter().filter_map(|m| Some((m["modelId"].as_str()?, m["name"].as_str()?)));
            settings.models = plan::models(all);
        }
        for option in said["configOptions"].as_array().into_iter().flatten() {
            let now = option["currentValue"].as_str().map(String::from);
            let all = option["options"].as_array().into_iter().flatten();
            let all: Vec<Choice> = all
                .filter_map(|one| {
                    let id = one["value"].as_str()?.to_string();
                    Some(Choice { name: one["name"].as_str().unwrap_or(&id).into(), id })
                })
                .collect();
            match option["id"].as_str() {
                Some("model") => settings.model = now,
                Some("thought_level") => (settings.effort, settings.efforts) = (now, all),
                Some("mode") => {
                    (settings.permission, settings.permissions) = (now, all);
                    settings.permissions.push(Choice { id: FULL.into(), name: "Full access".into() });
                    settings.unasked = vec![FULL.into()];
                    if self.full {
                        settings.permission = Some(FULL.into());
                    }
                }
                _ => {}
            }
        }
    }

    /// All or nothing, as the contract has it.
    /// `true`: Antigravity has the permission only at its next start.
    fn set(
        &self,
        model: Option<String>,
        effort: Option<String>,
        permission: Option<String>,
        folder: &Path,
    ) -> Result<bool> {
        let before = self.state().settings.clone();
        // Antigravity has no word for its default, so the default goes in as a value.
        let default = |answer: &Value, id: &str| {
            let mut all = answer["configOptions"].as_array().into_iter().flatten();
            all.find(|option| option["id"] == id)
                .and_then(|option| option["currentValue"].as_str().map(String::from))
        };
        let model = match model {
            Some(empty) if empty.is_empty() => {
                default(&defaults(folder, &self.prepared.runtime, None)?, "model")
            }
            model => model,
        };
        let effort = match effort {
            Some(empty) if empty.is_empty() => {
                let model = model.as_deref().or(before.model.as_deref());
                default(&defaults(folder, &self.prepared.runtime, model)?, "thought_level")
            }
            effort => effort,
        };
        let permission = permission.map(|mode| match mode.is_empty() {
            false => mode,
            true if before.permissions.iter().any(|mode| mode.id == AUTO) => AUTO.into(),
            true => crate::ASK.into(),
        });
        let later = permission.as_ref().is_some_and(|mode| (mode == FULL) != self.full);
        let permission = permission.filter(|_| !later && !self.full);
        let changes = [("model", model), ("thought_level", effort), ("mode", permission)];
        for (option, value) in &changes {
            if let Some(value) = value
                && let Err(error) = self.option(option, value)
            {
                for (option, value) in [
                    ("model", &before.model),
                    ("thought_level", &before.effort),
                    ("mode", &before.permission),
                ] {
                    if let Some(value) = value {
                        let _ = self.option(option, value);
                    }
                }
                return Err(error);
            }
        }
        let mut state = self.state();
        emit(&ChatOut::Settings(state.settings.clone()));
        if later {
            state.notice(if self.full { FULL_UNTIL } else { FULL_FROM });
        }
        Ok(later)
    }

    fn request(&self, request: ChatIn, folder: &Path) {
        match request {
            ChatIn::Send { id, text, paths } => self.send(id, text, &paths),
            ChatIn::Interrupt { keep } => {
                let mut state = self.state();
                // With `keep` and no message that waits, there is nothing to do.
                if state.prompt.is_none() || keep && state.unread.is_none() {
                    emit(&ChatOut::Interrupted { withdrawn: vec![] });
                    return;
                }
                (state.stopping, state.keeping) = (true, keep);
                self.acp().tell("session/cancel", json!({ "sessionId": self.prepared.session }));
                self.drop_questions(&mut state);
            }
            ChatIn::Set { model, effort, permission, auto_compact } => {
                let set = self.set(model, effort, permission, folder);
                // Antigravity takes its limit only at its start.
                let later = matches!(set, Ok(true)) || set.is_ok() && auto_compact.is_some();
                emit(&ChatOut::Set { problem: set.err().map(|e| format!("{e:#}")), later });
            }
            ChatIn::Compact { instructions, by } => self.compact(instructions, by),
            // Only for an addon with `calls` in its manifest.
            ChatIn::CallStart { .. } | ChatIn::CallEnd { .. } => {}
            ChatIn::History { before, count, around, after } => {
                let state = self.state();
                let all = &state.items;
                // sw8shop asks only for items that it has from here.
                let found = read::window(all, before.as_deref(), around.as_deref(), after.as_deref(), count);
                let range = found.map_or(0..0, |(range, _)| range);
                let later = (around.is_some() || after.is_some()) && range.end < all.len();
                emit(&ChatOut::History { items: all[range.clone()].to_vec(), more: range.start > 0, later });
            }
        }
    }

    fn send(&self, id: String, text: String, paths: &[PathBuf]) {
        let mut state = self.state();
        if !state.sent.insert(id.clone()) {
            return;
        }
        let _ = self.sent.add(&id);
        times::keep_id(&self.ids, &id, &text);
        if state.prompt.is_none() {
            state.turn = Some(Turn::new(state.items.len()));
        }
        state.put(Item { state: Some("sent".into()), paths: paths.to_vec(), ..item(id, "user", &text) });
        state.unread = state.prompt.map(|_| state.message.clone());
        let prompt = json!({ "sessionId": self.prepared.session, "prompt": files::prompt(&text, paths) });
        // Under the lock, so that the answer finds it.
        state.prompt = Some(self.acp().send("session/prompt", prompt));
        state.tell();
    }

    fn compact(&self, instructions: Option<String>, by: Option<String>) {
        let mut state = self.state();
        if state.prompt.is_some() {
            let problem = Some("Antigravity is working.".into());
            return emit(&ChatOut::Compacted { before: None, after: None, problem });
        }
        let id = state.compaction_id();
        state.put(item(id.clone(), "notice", "Compacting the conversation"));
        let instructions = instructions.filter(|text| !text.is_empty());
        let text = match &instructions {
            Some(instructions) => format!("/compact {instructions}"),
            None => "/compact".into(),
        };
        state.compaction = Some(Compaction { id, before: state.context, by, instructions, problem: None });
        let prompt = json!({ "sessionId": self.prepared.session, "prompt": files::prompt(&text, &[]) });
        state.prompt = Some(self.acp().send("session/prompt", prompt));
        state.tell();
    }

    fn said(&self, acp: &Acp, said: Said) {
        match said {
            Said::Update(update) => self.update(&update),
            Said::Asks { id, method, params } => match &*method {
                "session/request_permission" | "elicitation/create" => {
                    let name = Uuid::new_v4();
                    let question = question(&method, &params, name);
                    let _ = append(&self.prepared.events, &[Event::Question(question)]);
                    let mut state = self.state();
                    state.open.insert(name, Open { id, method, params, asked: millis() });
                    state.tell();
                }
                _ => acp.refuse(&id),
            },
            Said::Reply(id, answer) => {
                let mut state = self.state();
                if state.prompt != Some(id) {
                    return;
                }
                (state.prompt, state.thinking) = (None, false);
                self.drop_questions(&mut state);
                match &answer {
                    Err(error) if expired(error) => {
                        self.signed_out();
                        state.notice(crate::EXPIRED);
                    }
                    Err(error) => state.notice(&format!("The turn failed: {error}")),
                    Ok(_) => {}
                }
                let unread = state.unread.take();
                if std::mem::take(&mut state.keeping) && unread.is_some() {
                    state.stopping = false;
                    emit(&ChatOut::Interrupted { withdrawn: vec![] });
                    let prompt = files::prompt(GO_ON, &[]);
                    let prompt = json!({ "sessionId": self.prepared.session, "prompt": prompt });
                    state.prompt = Some(acp.send("session/prompt", prompt));
                    state.tell();
                    return;
                }
                let stopped = std::mem::take(&mut state.stopping);
                if stopped && unread.is_some() {
                    state.notice(KEPT);
                }
                state.compacted(answer.as_ref().err(), stopped);
                state.end_turn(stopped);
                if stopped {
                    // Antigravity withdraws nothing: it keeps every message in the conversation.
                    emit(&ChatOut::Interrupted { withdrawn: vec![] });
                }
                state.tell();
                let _ = self.turned.send(());
                // Beside the chat, which goes on. What fails here is saved after the next turn or at the end.
                if let Some(store) = self.prepared.store.clone() {
                    let session = self.prepared.session;
                    thread::spawn(move || store.save(session));
                }
            }
        }
    }

    fn update(&self, update: &Value) {
        let text = update["content"]["text"].as_str().unwrap_or_default();
        let mut state = self.state();
        // First, so that the time of the tool is without the wait.
        self.close_questions(&mut state, update);
        state.show(update);
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "agent_message_chunk" => {
                if state.unread.as_ref().is_some_and(|then| *then != state.message) {
                    state.unread = None;
                }
                if state.live && text.trim_start().starts_with('⚠') {
                    if let Some(compaction) = &mut state.compaction {
                        compaction.problem = Some(text.into());
                    }
                    if expired(text) {
                        self.signed_out();
                        state.notice(crate::EXPIRED);
                    }
                }
            }
            "config_option_update" => {
                drop(state);
                self.settings(update);
                state = self.state();
                if state.live {
                    emit(&ChatOut::Settings(state.settings.clone()));
                }
            }
            "current_mode_update" if !self.full => {
                state.settings.permission = update["currentModeId"].as_str().map(String::from);
                if state.live {
                    emit(&ChatOut::Settings(state.settings.clone()));
                }
            }
            _ => {}
        }
        state.tell();
    }

    fn close_questions(&self, state: &mut State, update: &Value) {
        let id = update["toolCallId"].as_str();
        // Antigravity went on without the user, for example after its own time limit for a subagent.
        if matches!(update["status"].as_str(), Some("completed" | "failed")) {
            let gone = state.open.iter().filter(|(_, open)| open.tool() == id).map(|(id, _)| *id);
            for id in gone.collect::<Vec<Uuid>>() {
                state.close(id);
                let _ = append(&self.prepared.events, &[Event::QuestionEnd { id: id.to_string() }]);
            }
        }
    }

    fn signed_out(&self) {
        let login = crate::signal("login", "Login", crate::EXPIRED, Tone::Attention);
        let _ = append(&self.prepared.events, &[login, crate::sign_in()]);
    }

    /// The turn is over, so nobody waits for these answers.
    fn drop_questions(&self, state: &mut State) {
        for id in state.open.keys().copied().collect::<Vec<Uuid>>() {
            let Some(open) = state.close(id) else { continue };
            let none = match &*open.method {
                "elicitation/create" => json!({ "action": "cancel" }),
                _ => json!({ "outcome": { "outcome": "cancelled" } }),
            };
            self.acp().reply(&open.id, none);
            let _ = append(&self.prepared.events, &[Event::QuestionEnd { id: id.to_string() }]);
        }
    }

    /// What `answer` leaves in the runtime folder.
    fn inbox(&self) {
        let folder = self.prepared.runtime.join("answers");
        loop {
            thread::sleep(Duration::from_millis(200));
            let Ok(entries) = fs::read_dir(&folder) else { continue };
            for path in entries.flatten().map(|entry| entry.path()) {
                if path.extension().is_none_or(|extension| extension != "json") {
                    continue;
                }
                let answers = fs::read(&path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
                let _ = fs::remove_file(&path);
                let id = path.file_stem().and_then(|stem| stem.to_str()?.parse::<Uuid>().ok());
                let (Some(id), Some(answers)) = (id, answers) else { continue };
                let mut state = self.state();
                // A late answer finds no open question.
                let Some(open) = state.close(id) else { continue };
                self.acp().reply(&open.id, decide(&open, &answers));
                let _ = append(&self.prepared.events, &[Event::QuestionEnd { id: id.to_string() }]);
                state.tell();
            }
        }
    }
}

fn question(method: &str, params: &Value, id: Uuid) -> Value {
    let option = |id: &Value, label: &Value| json!({ "id": id, "label": label, "description": "" });
    if method == "session/request_permission" {
        let call = &params["toolCall"];
        let options = params["options"].as_array().into_iter().flatten();
        let options: Vec<Value> = options.map(|one| option(&one["optionId"], &one["name"])).collect();
        let mut text = call["title"].as_str().unwrap_or_default().to_string();
        let more = detail(call["content"].as_array().map(Vec::as_slice).unwrap_or_default());
        if !more.is_empty() {
            text = format!("{text}\n\n{}", cut(more));
        }
        let header = match call["kind"].as_str() {
            Some("execute") => "Antigravity asks to run a command".to_string(),
            Some("edit") => "Antigravity asks to change a file".into(),
            _ => format!("Antigravity asks to use {}", call["name"].as_str().unwrap_or("a tool")),
        };
        let part = json!({ "id": "0", "text": "", "other": false, "options": options });
        return json!({ "id": id, "header": header, "text": text, "parts": [part] });
    }
    let fields = params["requestedSchema"]["properties"].as_object().cloned().unwrap_or_default();
    let parts: Vec<Value> = ordered(&fields)
        .into_iter()
        .map(|(name, field)| {
            let several = field["type"] == "array";
            let options = if several { &field["items"]["anyOf"] } else { &field["oneOf"] };
            let options = options.as_array().into_iter().flatten();
            let options: Vec<Value> = options.map(|one| option(&one["const"], &one["title"])).collect();
            let mut text = field["title"].as_str().unwrap_or(name).to_string();
            if several {
                text.push_str(" To choose several, write them as a text answer.");
            }
            let other = options.is_empty() || fields.contains_key(&format!("{name}_other"));
            json!({ "id": name, "text": text, "other": other, "options": options })
        })
        .collect();
    let header = params["message"].as_str().unwrap_or("Antigravity asks").replace('\n', " ");
    json!({ "id": id, "header": header, "text": "", "parts": parts })
}

/// The questions of a form in their order, `q2` before `q10`, without the fields for a free text.
fn ordered(fields: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let extra = |name: &str| name.strip_suffix("_other").is_some_and(|name| fields.contains_key(name));
    let mut all: Vec<_> = fields.iter().filter(|(name, _)| !extra(name)).collect();
    all.sort_by_key(|(name, _)| (name.len(), *name));
    all
}

fn decide(open: &Open, answers: &BTreeMap<String, Answer>) -> Value {
    if open.method == "session/request_permission" {
        return match answers.get("0") {
            Some(Answer::Option(id)) => json!({ "outcome": { "outcome": "selected", "optionId": id } }),
            _ => json!({ "outcome": { "outcome": "cancelled" } }),
        };
    }
    let fields = &open.params["requestedSchema"]["properties"];
    let mut content = Map::new();
    for (name, answer) in answers {
        let free = format!("{name}_other");
        match answer {
            Answer::Option(id) if fields[name]["type"] == "array" => {
                content.insert(name.clone(), json!([id]))
            }
            Answer::Option(id) => content.insert(name.clone(), json!(id)),
            Answer::Text(text) if !fields[&free].is_null() => content.insert(free, json!(text)),
            Answer::Text(text) => content.insert(name.clone(), json!(text)),
        };
    }
    json!({ "action": "accept", "content": content })
}

/// Whether this error says that Google refused the login.
pub fn expired(error: &str) -> bool {
    ["Authentication required", "UNAUTHENTICATED", "Error 401", "invalid_grant"]
        .iter()
        .any(|one| error.contains(one))
}

/// What Antigravity says at a limit of the user's plan, as the event for it.
pub fn limit(text: &str) -> Option<Event> {
    if !text.contains("RESOURCE_EXHAUSTED") && !text.contains("QUOTA_EXHAUSTED") {
        return None;
    }
    let mut said = "Stopped at a limit of Antigravity.".to_string();
    let time = text.split_once("reset after ").and_then(|(_, rest)| rest.split([' ', ',', '\n']).next());
    let time = time.map(|time| time.trim_end_matches('.')).filter(|time| !time.is_empty());
    if let Some(time) = time {
        said.push_str(&format!(" It resets in {time}."));
    }
    let resets = time.and_then(seconds).map(|wait| millis() / 1000 + wait);
    Some(Event::Limit { text: said, resets })
}

/// A duration as Antigravity writes it, such as `2h30m` or `45.5s`. `None`: it has another form.
fn seconds(time: &str) -> Option<u64> {
    let mut all = 0.0;
    for part in time.split_inclusive(['d', 'h', 'm', 's']) {
        let unit = match part.chars().last()? {
            'd' => 86_400.0,
            'h' => 3600.0,
            'm' => 60.0,
            's' => 1.0,
            _ => return None,
        };
        all += part[..part.len() - 1].parse::<f64>().ok()? * unit;
    }
    Some(all as u64)
}

fn detail(content: &[Value]) -> String {
    let parts = content.iter().filter_map(|part| match part["type"].as_str() {
        Some("content") => part["content"]["text"].as_str().map(String::from),
        Some("diff") => {
            let lines = |text: &Value, sign: char| -> String {
                text.as_str().unwrap_or_default().lines().map(|line| format!("{sign}{line}\n")).collect()
            };
            let path = part["path"].as_str().unwrap_or_default();
            Some(format!("{path}\n{}{}", lines(&part["oldText"], '-'), lines(&part["newText"], '+')))
        }
        _ => None,
    });
    parts.collect::<Vec<_>>().join("\n")
}

fn cut(mut text: String) -> String {
    text.truncate(text.floor_char_boundary(DETAIL));
    text
}

#[cfg(test)]
mod tests {
    use super::seconds;

    #[test]
    fn a_reset_time_is_read_only_in_a_known_form() {
        assert_eq!((seconds("2h30m"), seconds("1d1h45.5s")), (Some(9000), Some(90_045)));
        assert_eq!((seconds("200ms"), seconds("soon"), seconds("5")), (None, None, None));
    }
}
