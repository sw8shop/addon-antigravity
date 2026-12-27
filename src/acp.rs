//! `agy acp`, Antigravity's Agent Client Protocol server: JSON-RPC, one message a line on its stdin and stdout.

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, ErrorKind, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{Sender, channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const NOT_INSTALLED: &str =
    "Antigravity is not installed on this computer, or \"agy\" is not in the PATH";
/// Antigravity saves its conversations when its input closes.
const END: Duration = Duration::from_secs(10);

type Reply = Result<Value, String>;

pub enum Said {
    /// Of `session/update`.
    Update(Value),
    /// It waits for `Acp::reply` with this id.
    Asks { id: Value, method: String, params: Value },
    /// To a request of `Acp::send`.
    Reply(u64, Reply),
}

pub struct Acp {
    input: Mutex<Option<ChildStdin>>,
    child: Mutex<Child>,
    waiting: Mutex<HashMap<u64, Sender<Reply>>>,
    next: AtomicU64,
}

impl Acp {
    /// `said` gets every line in its order, on one thread, which ends with Antigravity.
    pub fn start(
        folder: &Path,
        args: &[String],
        env: &[(&str, &Path)],
        log: &Path,
        mut said: impl FnMut(&Acp, Said) + Send + 'static,
    ) -> Result<(Arc<Acp>, JoinHandle<()>)> {
        let mut child = Command::new("agy")
            .arg("acp")
            .args(args)
            .envs(env.iter().copied())
            .current_dir(folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(fs::File::create(log)?)
            .spawn()
            .map_err(|e| match e.kind() {
                ErrorKind::NotFound => anyhow!(NOT_INSTALLED),
                _ => anyhow!(e).context("start Antigravity"),
            })?;
        let output = child.stdout.take().context("the output of Antigravity")?;
        let acp = Arc::new(Acp {
            input: Mutex::new(child.stdin.take()),
            child: Mutex::new(child),
            waiting: Mutex::default(),
            next: AtomicU64::new(1),
        });
        let reading = acp.clone();
        let reader = thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Ok(line) = serde_json::from_str::<Value>(&line) {
                    reading.line(line, &mut said);
                }
            }
            // Whoever waits learns that no answer comes.
            reading.input.lock().unwrap().take();
            reading.waiting.lock().unwrap().clear();
        });
        acp.call(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": { "readTextFile": false, "writeTextFile": false },
                    "terminal": false,
                    // Without it a question comes as plain text of the chat.
                    "elicitation": { "form": {} },
                },
                "clientInfo": { "name": "sw8shop", "version": env!("CARGO_PKG_VERSION") },
            }),
        )?;
        Ok((acp, reader))
    }

    fn line(&self, mut line: Value, said: &mut impl FnMut(&Acp, Said)) {
        if let Some(method) = line["method"].as_str().map(String::from) {
            let params = line["params"].take();
            match line.get("id") {
                Some(id) => said(self, Said::Asks { id: id.clone(), method, params }),
                None if method == "session/update" => said(self, Said::Update(params["update"].clone())),
                None => {}
            }
            return;
        }
        let Some(id) = line["id"].as_u64() else { return };
        let reply = match line.get("error") {
            Some(error) => Err(error["message"].as_str().unwrap_or("it gave no reason").to_string()),
            None => Ok(line["result"].take()),
        };
        let waiting = self.waiting.lock().unwrap().remove(&id);
        match waiting {
            Some(waiting) => drop(waiting.send(reply)),
            None => said(self, Said::Reply(id, reply)),
        }
    }

    fn write(&self, line: Value) {
        if let Some(input) = self.input.lock().unwrap().as_mut() {
            let _ = writeln!(input, "{line}");
            let _ = input.flush();
        }
    }

    /// The answer comes as `Said::Reply` with the id that this gives.
    pub fn send(&self, method: &str, params: Value) -> u64 {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        self.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    /// Never from `said`, which has to read the answer.
    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (send, answer) = channel();
        self.waiting.lock().unwrap().insert(id, send);
        self.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        // The reader ends before this one asked, or while it waits.
        if self.input.lock().unwrap().is_none() {
            self.waiting.lock().unwrap().remove(&id);
        }
        answer.recv().map_err(|_| anyhow!("Antigravity ended"))?.map_err(|e| anyhow!(e))
    }

    pub fn tell(&self, method: &str, params: Value) {
        self.write(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    pub fn reply(&self, id: &Value, result: Value) {
        self.write(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    pub fn refuse(&self, id: &Value) {
        let error = json!({ "code": -32601, "message": "sw8shop does not do this" });
        self.write(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
    }

    pub fn close(&self) {
        self.input.lock().unwrap().take();
    }

    /// Waits until Antigravity has ended and has saved the conversation.
    pub fn end(&self) {
        self.close();
        let start = Instant::now();
        let mut child = self.child.lock().unwrap();
        while matches!(child.try_wait(), Ok(None)) {
            if start.elapsed() > END {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

/// One Antigravity for one job. It has ended when this returns, so its files are whole.
pub fn once<T>(folder: &Path, args: &[String], log: &Path, job: impl FnOnce(&Acp) -> Result<T>) -> Result<T> {
    let (acp, _) = Acp::start(folder, args, &[], log, |_, _| {})?;
    let done = job(&acp);
    acp.end();
    done
}

/// The id of a new conversation, and the answer with the choices of Antigravity.
pub fn new(acp: &Acp, folder: &Path) -> Result<(String, Value)> {
    let answer = acp.call("session/new", json!({ "cwd": folder, "mcpServers": [] }))?;
    let id = answer["sessionId"].as_str().context("Antigravity gave no conversation")?.to_string();
    Ok((id, answer))
}
