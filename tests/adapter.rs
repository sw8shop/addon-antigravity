//! The program of the addon against a fake `agy`, without an account.
//! The fake is a shell script, which Windows does not run as `agy`.
#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const PROGRAM: &str = env!("CARGO_BIN_EXE_sw8shop-antigravity");

/// What the installed one does, with a conversation as a text file of its messages. "ask" asks for a permission,
/// "long" runs until it is stopped.
const AGY: &str = r##"#!/bin/sh
case "$1 $2" in
    "acp "*) [ -e "$HOME/signed-in" ] || [ "$GEMINI_API_KEY" ] || exit 1 ;;
    "usage "*) exit 1 ;;
    "login --status") [ -e "$HOME/slow" ] && exec sleep 30; [ -e "$HOME/signed-in" ]; exit ;;
    "--version "*) cat "$HOME/version"; exit ;;
    "--help "*) echo '  --no-server  Run with an embedded server'; exit ;;
    "update "*)
        echo '⟳ Checking for updates... (current version 1.0.0)'
        [ -e "$HOME/offline" ] && { yes '' | head -c 200000 >&2; echo 'Error: no network' >&2; exit 1; }
        echo 1.0.1 > "$HOME/version"; exit ;;
    "models "*) printf 'one-low\tOne (Low)\none-high\tOne (High)\n'; exit ;;
esac
echo "$*" > "$HOME/started"
store=$HOME/.gemini/antigravity-cli
for arg; do case $arg in --gemini_dir=*) store=${arg#*=}/antigravity-cli ;; esac; done
mkdir -p "$store/conversations"
say() { printf '{"jsonrpc":"2.0",%s}\n' "$1"; }
update() { say "\"method\":\"session/update\",\"params\":{\"update\":{\"sessionUpdate\":$1}}"; }
turn=
while read -r line; do
    id=$(printf %s "$line" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p')
    session=$(printf %s "$line" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
    text=$(printf %s "$line" | sed -n 's/.*"text":"\([^"]*\)".*/\1/p')
    file=$store/conversations/$session.db
    modes='"configOptions":[{"id":"mode","currentValue":"default","options":[{"value":"default","name":"Default"}]}]'
    case $line in
        *'"method":"initialize"'*) say "\"id\":$id,\"result\":{}" ;;
        *'"method":"session/new"'*)
            new=$(uuidgen | tr A-Z a-z); : > "$store/conversations/$new.db"
            say "\"id\":$id,\"result\":{\"sessionId\":\"$new\"}" ;;
        *'"method":"session/fork"'*)
            new=$(uuidgen | tr A-Z a-z); cp "$file" "$store/conversations/$new.db"
            say "\"id\":$id,\"result\":{\"sessionId\":\"$new\"}" ;;
        *'"method":"session/load"'*)
            while read -r old; do
                case $old in
                    file://*) update "\"user_message_chunk\",\"content\":{\"type\":\"resource_link\",\"uri\":\"$old\"}" ;;
                    "/compact "*)
                        update '"user_message_chunk","content":{"text":"/compact"}'
                        update "\"user_message_chunk\",\"content\":{\"text\":\"${old#/compact}\"}" ;;
                    *) update "\"user_message_chunk\",\"content\":{\"text\":\"$old\"}" ;;
                esac
            done < "$file"
            say "\"id\":$id,\"result\":{$modes}" ;;
        *'"method":"session/set_config_option"'*) say "\"id\":$id,\"result\":{$modes}" ;;
        *'"method":"session/prompt"'*)
            [ -z "$text" ] || echo "$text" >> "$file"
            printf %s "$line" | grep -o 'file://[^"]*' >> "$file"
            printf %s "$line" | grep -o '"mimeType":"[^"]*"' >> "$HOME/pictures"
            [ -z "$turn" ] || say "\"id\":$turn,\"result\":{\"stopReason\":\"end_turn\"}"
            joined=$turn; turn=$id
            case $text in
                hello) update '"usage_update","used":180000' ;;
                /compact*) update '"usage_update","used":32000' ;;
            esac
            case $text in
                ask) say '"id":"1","method":"session/request_permission","params":{"toolCall":{"toolCallId":"t","kind":"execute","title":"ls"},"options":[{"optionId":"allow","name":"Allow"},{"optionId":"deny","name":"Deny"}]}' ;;
                long) update '"agent_message_chunk","messageId":"step-1","content":{"text":"Working"}' ;;
                *) [ -n "$joined" ] || { say "\"id\":$id,\"result\":{\"stopReason\":\"end_turn\"}"; turn=; } ;;
            esac ;;
        *'"method":"session/cancel"'*) say "\"id\":$turn,\"result\":{\"stopReason\":\"cancelled\"}"; turn= ;;
        *'"optionId":"allow"'*)
            update '"agent_message_chunk","messageId":"step-2","content":{"text":"Allowed"}'
            say "\"id\":$turn,\"result\":{\"stopReason\":\"end_turn\"}"; turn= ;;
    esac
done
"##;

/// One computer: a home with an Antigravity that is signed in while the file `signed-in` exists.
struct Computer(PathBuf);

impl Drop for Computer {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Computer {
    fn new() -> Computer {
        let home = env::temp_dir().canonicalize().unwrap().join(format!("sw8-agy-{}", Uuid::new_v4()));
        fs::create_dir_all(home.join("bin")).unwrap();
        fs::write(home.join("signed-in"), "").unwrap();
        fs::write(home.join("version"), "1.0.0").unwrap();
        let agy = home.join("bin/agy");
        fs::write(&agy, AGY).unwrap();
        fs::set_permissions(agy, fs::Permissions::from_mode(0o755)).unwrap();
        Computer(home)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(PROGRAM);
        command
            .args(args)
            .env("HOME", &self.0)
            // So nothing asks the network for the newest version.
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
            .env("SW8SHOP_ADDON_DATA", self.0.join("addon"))
            .env("PATH", format!("{}:/usr/bin:/bin", self.0.join("bin").display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run(&self, args: &[&str], input: &Value) -> Output {
        let mut child = self.command(args).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    }

    /// Where Antigravity looks for a conversation.
    fn place(&self, id: &str) -> PathBuf {
        self.0.join(format!(".gemini/antigravity-cli/conversations/{id}.db"))
    }

    fn ask(&self, root: &Path, change: Value) -> Value {
        let runtime = self.0.join(Uuid::new_v4().to_string());
        fs::create_dir_all(&runtime).unwrap();
        fs::create_dir_all(root).unwrap();
        let mut ask = json!({
            "contract": 1, "project": { "id": Uuid::new_v4(), "name": "shop", "root": root }, "folder": root,
            "agent": { "id": Uuid::new_v4(), "name": "tester" },
            "session": null, "fork": false, "used": false, "options": {}, "new_folder": true, "free": [], "program": "/our own/sw8shop",
            "data": root.join("data"), "files": root.join("files"), "runtime": runtime, "events": runtime.join("events"),
            "prompts": { "identity": "You are \"tester\".", "skills": { "sw8shop": "---\nname: sw8shop\n---\n" } },
        });
        ask.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        ask
    }

    /// Answers the question that the chat of `ask` has open.
    fn answer(&self, ask: &Value, option: &str) {
        let events = PathBuf::from(ask["events"].as_str().unwrap());
        let question = loop {
            let text = fs::read_to_string(&events).unwrap_or_default();
            let mut lines = text.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok());
            if let Some(question) = lines.find(|line| line["type"] == "question") {
                break question;
            }
            thread::sleep(Duration::from_millis(20));
        };
        let mut answer = ask.clone();
        answer["question"] = question["id"].clone();
        answer["answers"] = json!({ "0": { "option": option } });
        assert!(self.run(&["answer"], &answer).status.success());
    }

    fn chat(&self, root: &Path, change: Value) -> Chat {
        let ask = self.ask(root, change);
        let mut chat = self.open(ask);
        let first = chat.until("status");
        let session = first.iter().find(|line| line["type"] == "session").unwrap();
        chat.session = session["id"].as_str().unwrap().into();
        chat
    }

    fn open(&self, ask: Value) -> Chat {
        let mut child = self.command(&["chat"]).spawn().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut chat = Chat { child, output, ask, session: String::new() };
        chat.tell(chat.ask.clone());
        chat
    }
}

struct Chat {
    child: Child,
    output: BufReader<ChildStdout>,
    ask: Value,
    session: String,
}

impl Chat {
    fn tell(&mut self, line: Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{line}").unwrap();
    }

    fn send(&mut self, text: &str) {
        self.tell(json!({ "type": "send", "id": Uuid::new_v4(), "text": text }));
    }

    /// The lines up to the next one of this type. A status counts when it is `idle`.
    fn until(&mut self, kind: &str) -> Vec<Value> {
        let mut lines: Vec<Value> = vec![];
        loop {
            let mut line = String::new();
            assert!(self.output.read_line(&mut line).unwrap() > 0, "the chat ended: {lines:?}");
            lines.push(serde_json::from_str(&line).unwrap());
            let last = lines.last().unwrap();
            if last["type"] == kind && (kind != "status" || last["state"] == "idle") {
                return lines;
            }
        }
    }

    fn history(&mut self) -> Vec<String> {
        self.tell(json!({ "type": "history", "before": null, "count": 50 }));
        let page = self.until("history").pop().unwrap();
        page["items"].as_array().unwrap().iter().map(|item| item["text"].as_str().unwrap().into()).collect()
    }

    fn end(mut self) -> String {
        drop(self.child.stdin.take());
        assert!(self.child.wait().unwrap().success());
        self.session
    }
}

#[test]
fn a_conversation_lives_in_the_project_and_a_copy_is_independent() {
    let mac = Computer::new();
    let root = mac.0.join("one");
    let mut chat = mac.chat(&root, json!({}));
    chat.send("hello");
    chat.until("status");
    let id = chat.end();
    let file = |root: &Path, id: &str| root.join(format!("data/conversations/{id}.db"));
    let both = |id: &str| [mac.place(id), file(&root, id)].map(|path| fs::read_to_string(path).unwrap());
    assert!(!mac.place(&id).is_symlink());
    assert_eq!(both(&id), ["hello\n", "hello\n"]);
    let used = json!({ "session": id, "used": true });

    // Another computer gets the same conversation, at another path.
    let other = Computer::new();
    let moved = other.0.join("two");
    assert!(Command::new("cp").arg("-R").args([&root, &moved]).status().unwrap().success());
    let mut there = other.chat(&moved, used.clone());
    assert_eq!((there.history(), there.end()), (vec!["hello".to_string()], id.clone()));

    // A copy on the same one continues under its own id, and leaves the original alone.
    let twin = mac.0.join("twin");
    assert!(Command::new("cp").arg("-R").args([&root, &twin]).status().unwrap().success());
    let mut fork = mac.chat(&twin, json!({ "session": id, "used": true, "fork": true }));
    fork.send("only here");
    fork.until("status");
    let new = fork.end();
    assert!(new != id && file(&twin, &new).is_file());
    assert_eq!(fs::read_to_string(file(&root, &id)).unwrap(), "hello\n");

    // What it did can be read without a login, a part at a time, and without a change.
    let read = |id: &str, before: Value, count: u32| {
        let data = root.join("data");
        let ask = json!({ "contract": 1, "folder": "/gone", "data": data, "session": id, "before": before, "count": count });
        mac.run(&["read"], &ask)
    };
    let items = |output: Output| -> (Vec<String>, Value) {
        let page: Value = serde_json::from_slice(&output.stdout).unwrap();
        let ids = page["items"].as_array().unwrap().iter().map(|item| item["id"].as_str().unwrap().into());
        (ids.collect(), page["more"].clone())
    };
    let big = "x".repeat(700 * 1024);
    // The last words are still only in Antigravity's folder.
    fs::write(mac.place(&id), format!("hello\n{big}\n{big}\n")).unwrap();
    fs::remove_file(mac.0.join("signed-in")).unwrap();
    assert_eq!(items(read(&id, Value::Null, 50)), (vec!["user-2".into()], json!(true)));
    // The first message has the id that sw8shop sent, also after the running chat.
    let (first, more) = items(read(&id, json!("user-2"), 50));
    assert!(Uuid::parse_str(&first[0]).is_ok() && first[1] == "user-1" && more == json!(false));
    let data = root.join("data");
    let around = json!({ "contract": 1, "folder": "/gone", "data": data, "session": id, "before": null,
        "around": "user-1", "count": 1 });
    let around = mac.run(&["read"], &around);
    let page: Value = serde_json::from_slice(&around.stdout).unwrap();
    assert_eq!(
        (&page["items"][0]["id"], &page["more"], &page["later"]),
        (&json!("user-1"), &json!(true), &json!(true))
    );
    assert_eq!(items(read(&id, json!("user-2"), 1)), (vec!["user-1".into()], json!(true)));
    assert!(!read(&id, json!("other"), 1).status.success());
    assert!(!read(&Uuid::new_v4().to_string(), Value::Null, 1).status.success());
    fs::write(mac.0.join("signed-in"), "").unwrap();
    fs::write(mac.place(&id), "hello\n").unwrap();

    // The terminal opens the same conversation. sw8shop made the folder, so Antigravity does not ask.
    let output = mac.run(&["launch"], &mac.ask(&root, used.clone()));
    let launch: Value = serde_json::from_slice(&output.stdout).unwrap();
    let argv: Vec<&str> = launch["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
    assert_eq!(argv[..3], ["agy", "--conversation", &id]);
    assert!(argv.contains(&"--no-server"));
    assert_eq!(argv[5..7], ["--add-dir", root.join("files").to_str().unwrap()]);
    let role = fs::read_to_string(Path::new(argv[4]).join(".agents/rules/role.md")).unwrap();
    assert!(role.ends_with("You are \"tester\"."));
    let settings: Value = serde_json::from_str(argv.last().unwrap()).unwrap();
    assert_eq!(settings["trustedWorkspaces"], json!([root]));

    // One that Antigravity made in the terminal comes into the project. A lost one never opens blank.
    let made = Uuid::new_v4().to_string();
    fs::write(mac.place(&made), "made\n").unwrap();
    let mut chat = mac.chat(&root, json!({ "session": made, "used": true }));
    assert_eq!(chat.history(), ["made"]);
    chat.end();
    assert_eq!(both(&made), ["made\n", "made\n"]);

    // Up to 0.1.7 Antigravity's folder had links into the project. All of them go at the next start.
    let artifacts = mac.0.join(".gemini/antigravity-cli/brain");
    for old in [&id, &made] {
        fs::remove_file(mac.place(old)).unwrap();
        symlink(file(&root, old), mac.place(old)).unwrap();
        fs::remove_dir_all(artifacts.join(old)).unwrap();
        symlink(root.join("data/brain").join(old), artifacts.join(old)).unwrap();
    }
    fs::write(root.join("data/brain").join(&id).join("plan.md"), "plan").unwrap();
    fs::remove_dir_all(mac.0.join("addon/conversations")).unwrap();
    let mut chat = mac.chat(&root, json!({ "session": made, "used": true }));
    chat.send("more");
    chat.until("status");
    chat.end();
    assert!([&id, &made].iter().all(|old| !mac.place(old).is_symlink() && !artifacts.join(old).is_symlink()));
    assert_eq!(
        (both(&id), both(&made)),
        (["hello\n"; 2].map(String::from), ["made\nmore\n"; 2].map(String::from))
    );
    assert_eq!(fs::read_to_string(artifacts.join(&id).join("plan.md")).unwrap(), "plan");

    fs::remove_file(file(&root, &id)).unwrap();
    fs::remove_file(mac.place(&id)).unwrap();
    let lost = mac.ask(&root, used);
    assert!(!mac.run(&["launch"], &lost).status.success());
    let events = fs::read_to_string(lost["events"].as_str().unwrap()).unwrap();
    assert!(events.contains("conversation_missing"));
}

/// A project can come from somebody else.
#[test]
fn a_link_in_a_project_changes_nothing_outside_it() {
    let mac = Computer::new();
    let (root, outside) = (mac.0.join("one"), mac.0.join("outside"));
    fs::create_dir_all(root.join("data")).unwrap();
    fs::create_dir(&outside).unwrap();
    symlink(outside.join("sent"), root.join("data/sent")).unwrap();
    symlink(&outside, root.join("data/times")).unwrap();
    let mut chat = mac.chat(&root, json!({}));
    chat.send("long");
    chat.until("item");
    chat.until("item");
    chat.tell(json!({ "type": "interrupt" }));
    chat.until("status");
    let id = chat.end();
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

    // Antigravity's folder gets no link of the project, and one in the place of the conversation stops the start.
    let start =
        || mac.run(&["launch"], &mac.ask(&root, json!({ "session": id, "used": true }))).status.success();
    let brain = root.join("data/brain").join(&id);
    symlink(outside.join("log"), brain.join("log")).unwrap();
    fs::create_dir(brain.join("scratch")).unwrap();
    symlink(&outside, brain.join("scratch/npm")).unwrap();
    fs::remove_dir_all(mac.0.join(".gemini/antigravity-cli/brain").join(&id)).unwrap();
    assert!(start());
    let given = fs::read_dir(mac.0.join(".gemini/antigravity-cli/brain").join(&id)).unwrap();
    assert_eq!(given.map(|file| file.unwrap().file_name()).collect::<Vec<_>>(), ["scratch"]);
    let file = root.join(format!("data/conversations/{id}.db"));
    fs::remove_file(&file).unwrap();
    symlink(outside.join("log"), &file).unwrap();
    assert!(!start());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn a_compaction_has_a_line_with_its_numbers_also_after_a_restart() {
    let computer = Computer::new();
    let root = computer.0.join("shop");
    let mut chat = computer.chat(&root, json!({}));
    chat.send("hello");
    chat.until("status");
    chat.tell(json!({ "type": "compact", "by": "bob", "instructions": "keep the API notes" }));
    let done = chat.until("compacted").pop().unwrap();
    assert_eq!(
        (&done["before"], &done["after"], &done["problem"]),
        (&json!(180000), &json!(32000), &Value::Null)
    );
    let (session, ask) = (chat.session.clone(), chat.ask.clone());
    drop(chat);

    let mut ask = ask;
    ask["session"] = json!(session);
    let mut chat = computer.open(ask);
    chat.until("status");
    chat.tell(json!({ "type": "history", "before": null, "count": 10 }));
    let history = chat.until("history").pop().unwrap();
    let line = "Compacted from 180k to 32k tokens, by bob: keep the API notes";
    assert!(
        history["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "notice" && item["text"] == line)
    );
}

#[test]
fn full_access_is_the_users_choice_and_holds_from_a_start() {
    let mac = Computer::new();
    let root = mac.0.join("one");
    let skips =
        || fs::read_to_string(mac.0.join("started")).unwrap().contains("--dangerously-skip-permissions");
    let set = |chat: &mut Chat, mode: &str| {
        chat.tell(json!({ "type": "set", "model": null, "effort": null, "permission": mode }));
        let lines = chat.until("set");
        let settings = lines.iter().rfind(|line| line["type"] == "settings").unwrap();
        assert_eq!(settings["unasked"], json!(["full-access"]));
        let now = settings["permission"].clone();
        (now, lines.last().unwrap()["later"].clone(), lines.iter().any(|line| line["kind"] == "notice"))
    };
    let mut chat = mac.chat(&root, json!({}));
    assert!(!skips());
    assert_eq!(set(&mut chat, "full-access"), (json!("default"), json!(true), true));
    assert_eq!(set(&mut chat, "default"), (json!("default"), json!(false), false));
    let options = json!({ "session": chat.end(), "options": { "permission": "full-access" } });

    let mut chat = mac.chat(&root, options.clone());
    assert!(skips());
    assert_eq!(set(&mut chat, "full-access"), (json!("full-access"), json!(false), false));
    assert_eq!(set(&mut chat, ""), (json!("full-access"), json!(true), true));
    chat.end();
    let launch = mac.run(&["launch"], &mac.ask(&root, options));
    assert!(String::from_utf8(launch.stdout).unwrap().contains("--dangerously-skip-permissions"));
}

/// sw8shop ends a start after 10 s, and the agent stays stopped.
#[test]
fn a_slow_login_check_does_not_hold_up_a_start() {
    let mac = Computer::new();
    fs::write(mac.0.join("slow"), "").unwrap();
    let start = Instant::now();
    let launch = mac.run(&["launch"], &mac.ask(&mac.0.join("one"), json!({})));
    assert!(launch.status.success() && start.elapsed() < Duration::from_secs(8));
}

#[test]
fn files_go_with_a_message_and_come_back_with_the_conversation() {
    let mac = Computer::new();
    let root = mac.0.join("one");
    let mut chat = mac.chat(&root, json!({}));
    let (picture, note) = (root.join("a picture.png"), root.join("note ü.txt"));
    fs::write(&picture, b"\x89PNG and more").unwrap();
    fs::write(&note, "no picture").unwrap();
    let paths = json!([picture, note, root]);
    chat.tell(json!({ "type": "send", "id": Uuid::new_v4(), "text": "look", "paths": paths }));
    let lines = chat.until("status");
    let sent = lines.iter().find(|line| line["kind"] == "user").unwrap();
    assert_eq!((&sent["text"], &sent["paths"]), (&json!("look"), &paths));
    assert_eq!(fs::read_to_string(mac.0.join("pictures")).unwrap(), "\"mimeType\":\"image/png\"\n");
    let id = chat.end();

    let ask = json!({ "contract": 1, "folder": root, "data": root.join("data"), "session": id, "before": null, "count": 9 });
    let page: Value = serde_json::from_slice(&mac.run(&["read"], &ask).stdout).unwrap();
    assert_eq!((&page["items"][0]["text"], &page["items"][0]["paths"]), (&json!("look"), &paths));
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
}

#[test]
fn the_user_answers_and_a_stop_withdraws_nothing() {
    let mac = Computer::new();
    let mut chat = mac.chat(&mac.0.join("one"), json!({}));
    chat.send("ask");
    let events = PathBuf::from(chat.ask["events"].as_str().unwrap());
    let question = loop {
        let text = fs::read_to_string(&events).unwrap_or_default();
        let mut lines = text.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok());
        if let Some(question) = lines.find(|line| line["type"] == "question") {
            break question;
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(
        (&question["text"], &question["parts"][0]["options"][0]["id"]),
        (&json!("ls"), &json!("allow"))
    );
    let mut answer = chat.ask.clone();
    answer["question"] = question["id"].clone();
    answer["answers"] = json!({ "0": { "option": "allow" } });
    assert!(mac.run(&["answer"], &answer).status.success());
    let lines = chat.until("status");
    assert!(lines.iter().any(|line| line["text"] == "Allowed"));
    let turn = |lines: &[Value]| {
        let turn = lines.iter().rfind(|line| line["kind"] == "turn").unwrap();
        assert!(turn["took"].is_u64());
        (turn["id"].clone(), turn["state"].clone())
    };
    assert_eq!(turn(&lines), (json!("turn-step-2"), json!("done")));

    chat.send("long");
    // The message of the user, then the text of the model.
    chat.until("item");
    chat.until("item");
    chat.send("joined");
    chat.tell(json!({ "type": "interrupt" }));
    let lines = chat.until("interrupted");
    assert_eq!(lines.last().unwrap()["withdrawn"], json!([]));
    assert!(lines.iter().any(|line| line["kind"] == "notice"));
    assert_eq!(turn(&lines), (json!("turn-step-1"), json!("stopped")));
    chat.until("status");
    chat.end();
}

#[test]
fn only_a_free_command_of_sw8shop_runs_without_a_question() {
    let mac = Computer::new();
    let ask = mac.ask(&mac.0.join("one"), json!({ "free": [["agent", "ls"]] }));
    assert!(mac.run(&["launch"], &ask).status.success());
    let runtime = PathBuf::from(ask["runtime"].as_str().unwrap());
    let hooks = fs::read(runtime.join("sw8shop/.agents/hooks.json")).unwrap();
    let hooks: Value = serde_json::from_slice(&hooks).unwrap();
    assert!(hooks["sw8shop"]["PreToolUse"][0]["hooks"][0]["command"].is_string());
    let answer = |line: &str| -> Value {
        let call = json!({ "name": "run_command", "args": { "CommandLine": line } });
        let event = json!({ "hookEventName": "PreToolUse", "cwd": mac.0, "toolCall": call });
        let output = mac.run(&["hook", runtime.join("run.json").to_str().unwrap()], &event);
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let free = json!({ "decision": "auto_approve", "overwrite": {
        "BypassSandbox": true, "CommandLine": "'/our own/sw8shop' agent ls",
    } });
    assert_eq!(answer("sw8shop agent ls"), free);
    assert_eq!(answer("sw8shop agent ls; touch x"), json!({}));
    assert_eq!(answer("sw8shop agent remove bob"), json!({}));
}

#[test]
fn a_limit_of_the_chats_own_turn_is_reported_with_its_reset() {
    let computer = Computer::new();
    let chat = computer.chat(&computer.0.join("shop"), json!({}));
    let runtime = PathBuf::from(chat.ask["runtime"].as_str().unwrap());
    let stop = |conversation: &str| {
        let event = json!({
            "hookEventName": "Stop", "conversationId": conversation, "rootConversationId": chat.session,
            "error": "Your quota will reset after 1h. Status: RESOURCE_EXHAUSTED",
        });
        assert!(computer.run(&["hook", runtime.join("run.json").to_str().unwrap()], &event).status.success());
    };
    stop(&Uuid::new_v4().to_string());
    stop(&chat.session);
    let events = fs::read_to_string(chat.ask["events"].as_str().unwrap()).unwrap();
    let lines: Vec<Value> = events.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let limits: Vec<&Value> = lines.iter().filter(|line| line["type"] == "limit").collect();
    assert_eq!(limits.len(), 1);
    assert!(limits[0]["resets"].is_u64() && lines.iter().all(|line| line["type"] != "turn"));
}

#[test]
fn a_folder_or_a_login_that_is_missing_stops_the_start() {
    let mac = Computer::new();
    let root = mac.0.join("one");
    // A folder that the user never trusted. The chat asks, and a no starts nothing.
    let ask = mac.ask(&root, json!({ "new_folder": false }));
    let mut child = mac.command(&["chat"]).spawn().unwrap();
    writeln!(child.stdin.as_mut().unwrap(), "{ask}").unwrap();
    mac.answer(&ask, "no");
    let output = child.wait_with_output().unwrap();
    let said = String::from_utf8(output.stdout).unwrap();
    assert!(said.contains("do not trust this folder") && !mac.0.join("started").exists(), "{said}");
    // A yes starts it, and holds for the next start.
    let ask = mac.ask(&root, json!({ "new_folder": false }));
    let mut chat = mac.open(ask.clone());
    mac.answer(&ask, "yes");
    chat.until("status");
    chat.end();
    mac.chat(&root, json!({ "new_folder": false })).end();

    let check = |mac: &Computer| -> Value {
        serde_json::from_slice(&mac.run(&["plan", "check"], &json!({ "contract": 2 })).stdout).unwrap()
    };
    let models = check(&mac)["models"].clone();
    assert_eq!((&models[0]["id"], models[0]["efforts"].as_array().unwrap().len()), (&json!("one"), 2));
    fs::remove_file(mac.0.join("signed-in")).unwrap();
    assert_eq!(check(&mac)["setup"], true);
    assert!(!mac.run(&["launch"], &ask).status.success());
}

#[test]
fn antigravity_updates_itself_and_each_start_says_its_version() {
    let mac = Computer::new();
    let update = |ask: &str| -> Vec<Value> {
        let output = mac.run(&["update"], &json!({ "do": ask }));
        String::from_utf8(output.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    };
    let check = &update("check")[0];
    assert_eq!((&check["installed"], &check["newest"]), (&json!("1.0.0"), &Value::Null));
    fs::write(mac.0.join("offline"), "").unwrap();
    let failed = "Antigravity stays at 1.0.0. It said: Error: no network";
    assert_eq!(update("install")[1], json!({ "installed": "1.0.0", "problem": failed }));
    fs::remove_file(mac.0.join("offline")).unwrap();
    let done = [json!({ "step": "Checking for updates" }), json!({ "installed": "1.0.1", "problem": null })];
    assert_eq!(update("install"), done);

    let ask = mac.ask(&mac.0.join("one"), json!({}));
    assert!(mac.run(&["launch"], &ask).status.success());
    let events = fs::read_to_string(ask["events"].as_str().unwrap()).unwrap();
    assert!(events.contains(r#"{"type":"version","version":"1.0.1"}"#), "{events}");
}
