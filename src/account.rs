//! The login of Antigravity on this computer, for the window of sw8shop: it draws the states that this program
//! prints. The official `agy login --no-browser` does all of it. A code of the user only passes through to it.
//! What the CLI says can repeat that code, so no text of the CLI is shown, only the addon's own.

use anyhow::{Context, Result, bail};
use std::{
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, Sender, channel},
    thread,
    time::Duration,
};
use sw8_contract::{
    agent::Tone,
    setup::{Control, Hello, SetupAnswer, SetupInput, SetupLink, SetupState},
};

const SIGN_IN_PAGE: &str = "https://accounts.google.com/";
const REFUSED: &str = "Antigravity could not sign in. Start again and use the code of the new page. Also check that \
    this computer is online.";
const UNKNOWN_ADDRESS: &str = "Antigravity gave a sign-in address that this addon does not know. Update the addon, \
    then try again.";

#[derive(Clone, Copy, PartialEq)]
pub enum Login {
    SignedIn,
    SignedOut,
    /// This CLI gave no clear answer.
    Unknown,
    NotInstalled,
}

pub fn login() -> Login {
    match crate::agy(&["login", "--status"], Duration::from_secs(3)) {
        Ok(None) => Login::Unknown,
        Ok(Some((status, _))) => match status.code() {
            Some(0) => Login::SignedIn,
            Some(1) => Login::SignedOut,
            _ => Login::Unknown,
        },
        Err(e) if e.kind() == ErrorKind::NotFound => Login::NotInstalled,
        Err(_) => Login::Unknown,
    }
}

/// The number is the login that it comes from. One that the user cancelled can still say something.
enum Event {
    User(SetupAnswer),
    Closed,
    Says(u32, String),
    Ends(u32),
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Lives as long as the page is open.
pub fn page() -> Result<()> {
    let mut first = String::new();
    io::stdin().read_line(&mut first)?;
    let ask: Hello = serde_json::from_str(&first).context("the request of sw8shop")?;
    crate::known(ask.contract, 1)?;
    let (send, events) = channel();
    let answers = send.clone();
    thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            // A wrong line can be a code, so nothing repeats it.
            if let Ok(answer) = serde_json::from_str(&line) {
                let _ = answers.send(Event::User(answer));
            }
        }
        let _ = answers.send(Event::Closed);
    });
    run(&send, &events)
}

fn button(id: &str, title: &str) -> Control {
    Control { id: id.into(), title: title.into(), setup: false }
}

fn state(text: &str, tone: Tone, buttons: Vec<Control>) -> SetupState {
    SetupState { text: text.into(), tone, link: None, input: None, choices: vec![], buttons }
}

fn link(title: &str, url: &str) -> Option<SetupLink> {
    Some(SetupLink { title: title.into(), url: url.into() })
}

fn rest(problem: Option<&str>) -> SetupState {
    let check = || button("check", "Check again");
    let mut state = match login() {
        Login::SignedIn => {
            state("Antigravity is signed in.", Tone::Ok, vec![button("sign_in", "Sign in again")])
        }
        Login::SignedOut => state(
            "Antigravity is not signed in. You sign in with your Google account in a browser, and Antigravity \
             keeps the login on this computer.",
            Tone::Attention,
            vec![button("sign_in", "Sign in")],
        ),
        Login::Unknown => state(
            "Antigravity did not say if it is signed in.",
            Tone::Unknown,
            vec![button("sign_in", "Sign in"), check()],
        ),
        Login::NotInstalled => SetupState {
            link: link("How to install it", "https://antigravity.google/docs/getting-started/"),
            ..state(
                "Antigravity is not installed on this computer. Install its CLI there, then check again.",
                Tone::Attention,
                vec![check()],
            )
        },
    };
    if let Some(problem) = problem {
        state.text = format!("{problem}\n\n{}", state.text);
        state.tone = Tone::Attention;
    }
    state
}

fn busy(text: &str) -> SetupState {
    state(text, Tone::Busy, vec![button("cancel", "Cancel")])
}

fn show(state: &SetupState) -> Result<()> {
    println!("{}", serde_json::to_string(state)?);
    Ok(())
}

fn run(send: &Sender<Event>, events: &Receiver<Event>) -> Result<()> {
    let (mut running, mut number, mut address) = (None::<Running>, 0, None::<String>);
    show(&rest(None))?;
    for event in events {
        let state = match event {
            Event::Closed => return Ok(()),
            Event::User(SetupAnswer::Button { button }) => match &*button {
                "sign_in" if running.is_none() => {
                    number += 1;
                    address = None;
                    match start(number, send) {
                        Ok(child) => {
                            running = Some(Running(child));
                            busy("Antigravity prepares the sign-in…")
                        }
                        Err(_) => rest(Some("Antigravity did not start. Check its installation there.")),
                    }
                }
                "cancel" => {
                    running = None;
                    rest(None)
                }
                "check" if running.is_none() => rest(None),
                _ => continue,
            },
            Event::User(SetupAnswer::Input { text, .. }) if address.is_some() => {
                let Some(Running(Child { stdin: Some(stdin), .. })) = &mut running else { continue };
                // A line break would reach Antigravity as a second answer. If it is gone, its end says why.
                let code: String = text.split_whitespace().collect();
                let _ = stdin.write_all(format!("{code}\n").as_bytes());
                busy("Antigravity checks the code…")
            }
            Event::Says(from, line) if from == number && running.is_some() && address.is_none() => {
                let Some(found) = line.split_whitespace().find(|word| word.starts_with("https://")) else {
                    continue;
                };
                if !found.starts_with(SIGN_IN_PAGE) {
                    running = None;
                    show(&rest(Some(UNKNOWN_ADDRESS)))?;
                    continue;
                }
                address = Some(found.into());
                SetupState {
                    link: link("Open the sign-in page", found),
                    input: Some(SetupInput { id: "code".into(), label: "Code from the browser".into() }),
                    ..busy(
                        "Open the sign-in page and approve it in your browser. Then copy the code that the browser \
                         shows and paste it here.",
                    )
                }
            }
            Event::Ends(from) if from == number => {
                let Some(mut ended) = running.take() else { continue };
                let good = ended.0.wait()?.success();
                rest((!good).then_some(REFUSED))
            }
            _ => continue,
        };
        show(&state)?;
    }
    Ok(())
}

fn start(number: u32, send: &Sender<Event>) -> Result<Child> {
    let mut command = Command::new("agy");
    command.args(["login", "--no-browser"]);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        bail!("agy has no output");
    };
    let lines = |from: Box<dyn Read + Send>| {
        let send = send.clone();
        thread::spawn(move || {
            for line in BufReader::new(from).lines().map_while(Result::ok) {
                let _ = send.send(Event::Says(number, line));
            }
            send
        })
    };
    let (says, complains) = (lines(Box::new(stdout)), lines(Box::new(stderr)));
    thread::spawn(move || {
        let _ = says.join();
        if let Ok(send) = complains.join() {
            let _ = send.send(Event::Ends(number));
        }
    });
    Ok(child)
}
