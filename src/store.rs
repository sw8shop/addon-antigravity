//! Antigravity keeps a conversation in its own folder as `conversations/<id>.db`, a SQLite file, and its
//! artifacts in `brain/<id>/`. The project has a copy of both. It goes into Antigravity's folder at a start, and
//! what Antigravity wrote comes back after each turn, at the end, and at the next start if the end was missed.
//! A record on this computer says what both sides were when they were last the same, and whose project it is.
//!
//! A project can come from somebody else, and its agent can change the folder at any time, also from a sandbox.
//! So every file here is opened below the project one name at a time, and a link is never followed.

use crate::acp::{self, once};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    env,
    fmt::Display,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use sw8_platform::{
    canonical,
    folder::{Folder, Kind},
};
use uuid::Uuid;

#[derive(Clone)]
pub struct Store {
    /// The portable data of this addon in a project.
    data: PathBuf,
    /// The records of this computer, one file for each conversation.
    records: PathBuf,
    agy: PathBuf,
}

/// Size and last write of the SQLite file, and of what the last writes left beside it.
type Stamp = [Option<(u64, u64)>; 2];

#[derive(Serialize, Deserialize)]
struct Record {
    data: PathBuf,
    theirs: Stamp,
    ours: Stamp,
}

enum Way {
    Take,
    Give,
    Same,
}

pub fn records() -> Result<PathBuf> {
    let folder = env::var_os("SW8SHOP_ADDON_DATA").context("sw8shop named no folder for this addon")?;
    Ok(PathBuf::from(folder).join("conversations"))
}

/// The data of the project that a conversation in Antigravity's folder belongs to, while it has it.
pub fn owner(records: &Path, id: Uuid) -> Option<PathBuf> {
    let record: Record = serde_json::from_slice(&fs::read(records.join(id.to_string())).ok()?).ok()?;
    let file = record.data.join("conversations").join(db(id));
    file.symlink_metadata().is_ok_and(|found| found.is_file()).then_some(record.data)
}

/// Antigravity's own folder.
pub fn agy() -> Result<PathBuf> {
    Ok(env::home_dir().context("this user has no home folder")?.join(".gemini/antigravity-cli"))
}

impl Store {
    pub fn new(data: &Path, records: PathBuf) -> Result<Store> {
        Ok(Store { data: data.into(), records, agy: agy()? })
    }

    /// A folder of the data, made when it is missing.
    fn folder(&self, names: &[&str]) -> Result<Folder> {
        below(&self.data, names).with_context(|| format!("open {}/{}", self.data.display(), names.join("/")))
    }

    fn conversations(&self) -> Result<Folder> {
        self.folder(&["conversations"])
    }

    /// The file in Antigravity's folder.
    pub fn place(&self, id: Uuid) -> PathBuf {
        self.agy.join(format!("conversations/{id}.db"))
    }

    /// How long its turns and tools took. Antigravity does not tell it.
    pub fn times(&self, id: Uuid) -> Notes {
        Notes { data: self.data.clone(), folder: Some("times"), name: id.to_string() }
    }

    /// The ids of the messages that sw8shop sent. Antigravity does not keep them.
    pub fn sent(&self) -> Notes {
        Notes { data: self.data.clone(), folder: None, name: "sent".into() }
    }

    /// The message ids of one conversation with their texts, for its history.
    pub fn ids(&self, id: Uuid) -> Notes {
        Notes { data: self.data.clone(), folder: Some("ids"), name: id.to_string() }
    }

    /// Antigravity's full transcript, from the project, or the longer one of its own folder. It changes nothing.
    pub fn transcript(&self, id: Uuid) -> Result<Option<String>> {
        let read = |base: &Path| -> io::Result<Option<String>> {
            let names = ["brain", &id.to_string(), ".system_generated", "logs"];
            let folder = match walk(base, &names, Folder::folder) {
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
                folder => folder?,
            };
            let Some(mut file) = file(&folder, "transcript_full.jsonl")? else { return Ok(None) };
            let mut text = String::new();
            file.read_to_string(&mut text)?;
            Ok(Some(text))
        };
        Ok(match (read(&self.data)?, read(&self.agy)?) {
            (Some(ours), Some(theirs)) => Some(if theirs.starts_with(&ours) { theirs } else { ours }),
            (ours, theirs) => ours.or(theirs),
        })
    }

    pub fn has(&self, id: Uuid) -> Result<bool> {
        let file = file(&self.conversations()?, &db(id));
        Ok(file.with_context(|| format!("the conversation {id} of the project"))?.is_some())
    }

    /// Makes Antigravity's folder and the project the same before a start. One that Antigravity made for the agent,
    /// for example with `/new` in its terminal, comes into the project too. `false`: it is nowhere.
    pub fn open(&self, id: Uuid) -> Result<bool> {
        for (name, _) in self.conversations()?.entries()? {
            // Up to 0.1.7 Antigravity's folder had links to all conversations of the project.
            let other =
                name.strip_suffix(".db").and_then(|name| name.parse().ok()).filter(|other| *other != id);
            if let Some(other) =
                other.filter(|other| self.places(*other).iter().any(|place| place.is_symlink()))
            {
                let _ = self.settle(other, false);
            }
        }
        self.settle(id, false)
    }

    /// Brings what Antigravity wrote into the project, also while it runs.
    pub fn save(&self, id: Uuid) -> Result<()> {
        self.settle(id, true).map(|_| ())
    }

    fn theirs(&self, name: &str) -> Result<Folder> {
        let path = self.agy.join(name);
        fs::create_dir_all(&path)?;
        Folder::open(&path).with_context(|| format!("open {}", path.display()))
    }

    fn places(&self, id: Uuid) -> [PathBuf; 2] {
        [self.place(id), self.agy.join(format!("brain/{id}"))]
    }

    /// `running`: Antigravity has it open, so nothing changes in its folder.
    fn settle(&self, id: Uuid, running: bool) -> Result<bool> {
        fs::create_dir_all(&self.records)?;
        let records = Folder::open(&self.records)?;
        let _alone = records.lock()?;
        self.unlink(id)?;
        let (theirs, ours) = (self.theirs("conversations")?, self.conversations()?);
        let data = canonical(&self.data)?;
        if owner(&self.records, id).is_some_and(|owner| owner != data) {
            return Err(foreign(&self.place(id)));
        }
        let last = fs::read(self.records.join(id.to_string())).ok();
        let last = last.and_then(|text| serde_json::from_slice::<Record>(&text).ok());
        let last = last.filter(|record| record.data == data);
        let in_project = || format!("the conversation {id} of the project");
        let (a, b) = (stamp(&theirs, id)?, stamp(&ours, id).with_context(in_project)?);
        let (old_a, old_b) = last.map_or((false, false), |last| (last.theirs == a, last.ours == b));
        let mut both = false;
        let way = match (a[0], b[0]) {
            (None, None) => return Ok(false),
            (Some(_), None) => Way::Take,
            (None, Some(_)) => Way::Give,
            _ if old_a && old_b => Way::Same,
            _ if old_b => Way::Take,
            _ if old_a => Way::Give,
            _ if equal(&theirs, &ours, id)? => Way::Same,
            _ => {
                both = true;
                if running || written(&a) >= written(&b) { Way::Take } else { Way::Give }
            }
        };
        if running && matches!(way, Way::Give) {
            return Ok(true);
        }

        let name = id.to_string();
        let brains = self.theirs("brain")?;
        let has_brain = brains.info(&name).is_ok();
        let brain = self.folder(&["brain", &name])?;
        if both {
            // Both went on, so the older one stays in the project under another name.
            let kept = format!("{id}.kept-{}", SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs());
            let to = self.folder(&["brain", &kept])?;
            if matches!(way, Way::Take) {
                snapshot(&ours, &ours, id, &kept)?;
                copy_folder(&brain, &to)?;
            } else {
                snapshot(&theirs, &ours, id, &kept)?;
                if has_brain {
                    copy_folder(&brains.folder(&name)?, &to)?;
                }
            }
        }
        // The conversation is last, so that a start after a crash finds it as it was and does all again.
        if has_brain && !matches!(way, Way::Give) {
            copy_folder(&brains.folder(&name)?, &brain)?;
        } else if !running {
            copy_folder(&brain, &child(&brains, &name)?)?;
        }
        let (a, b) = match way {
            Way::Take => (snapshot(&theirs, &ours, id, &name)?, stamp(&ours, id)?),
            Way::Give => {
                let b = snapshot(&ours, &theirs, id, &name)?;
                (stamp(&theirs, id)?, b)
            }
            Way::Same => (a, b),
        };
        let new = format!("{id}.new");
        fs::write(self.records.join(&new), serde_json::to_vec(&Record { data, theirs: a, ours: b })?)?;
        records.rename(&new, &name, true)?;
        Ok(true)
    }

    /// Takes away the links that Antigravity's folder had up to 0.1.7. One that leads nowhere is of a project that
    /// moved.
    fn unlink(&self, id: Uuid) -> Result<()> {
        let same = |path: &Path| path.canonicalize().ok();
        let ours = [self.data.join("conversations").join(db(id)), self.data.join(format!("brain/{id}"))];
        let places = self.places(id);
        for (place, ours) in places.iter().zip(&ours) {
            if place.is_symlink() && place.exists() && same(place) != same(ours) {
                return Err(foreign(place));
            }
        }
        for place in places.iter().filter(|place| place.is_symlink()) {
            // On Windows only folders had one.
            if cfg!(windows) { fs::remove_dir(place) } else { fs::remove_file(place) }
                .with_context(|| format!("remove the link {}", place.display()))?;
        }
        Ok(())
    }

    /// Continues a copy of a conversation under a new id, while the original can go on. On this computer Antigravity's folder can
    /// hold the original, so a folder in `runtime` stands in for it.
    /// `None`: the conversation is nowhere.
    pub fn fork(&self, old: Uuid, folder: &Path, runtime: &Path) -> Result<Option<Uuid>> {
        let own = stand_in(&runtime.join("fork"))?;
        let conversations = own.join("antigravity-cli/conversations");
        fs::create_dir_all(&conversations)?;
        let own_conversations = Folder::open(&conversations)?;
        // What it wrote last can still be only in Antigravity's folder.
        if !self.copy(old, &conversations)? {
            return Ok(None);
        }
        let ask = json!({ "sessionId": old, "cwd": folder, "mcpServers": [] });
        let answer = once(folder, &in_folder(&own), &runtime.join("fork.log"), |acp| {
            acp.call("session/fork", ask).context("Antigravity could not continue the copied conversation")
        })?;
        let new: Uuid = answer["sessionId"].as_str().context("Antigravity gave no conversation")?.parse()?;
        snapshot(&own_conversations, &self.conversations()?, new, &new.to_string())?;
        let brain = own.join(format!("antigravity-cli/brain/{new}"));
        if brain.is_dir() {
            copy_folder(&Folder::open(&brain)?, &self.folder(&["brain", &new.to_string()])?)?;
        }
        self.times(new).write(&self.times(old).read()?)?;
        self.ids(new).write(&self.ids(old).read()?)?;
        fs::remove_dir_all(own)?;
        Ok(Some(new))
    }

    /// Copies the conversation into the folder `to`, for a look at it. `false`: it is nowhere. What Antigravity wrote
    /// last can still be only in its own folder.
    pub fn copy(&self, id: Uuid, to: &Path) -> Result<bool> {
        fs::create_dir_all(&self.records)?;
        let records = Folder::open(&self.records)?;
        let _alone = records.lock()?;
        let theirs = self.theirs("conversations")?;
        // A link of before 0.1.7 leads to the project's own.
        let there = stamp(&theirs, id).unwrap_or_default();
        let last = fs::read(self.records.join(id.to_string())).ok();
        let last = last.and_then(|text| serde_json::from_slice::<Record>(&text).ok());
        let data = canonical(&self.data).ok();
        let newer = last.is_some_and(|last| Some(last.data) == data && last.theirs != there);
        let from = match (there[0].is_some(), self.has(id)?) {
            (false, false) => return Ok(false),
            (true, has) if newer || !has => theirs,
            _ => self.conversations()?,
        };
        snapshot(&from, &Folder::open(to)?, id, &id.to_string()).map(|_| true)
    }

    /// Copies one of the user's own conversations into the project.
    pub fn import(&self, id: Uuid) -> Result<()> {
        snapshot(&self.theirs("conversations")?, &self.conversations()?, id, &id.to_string())?;
        let to = self.folder(&["brain", &id.to_string()])?;
        remove_files(&to)?;
        let from = self.agy.join(format!("brain/{id}"));
        match from.is_dir() {
            true => copy_folder(&Folder::open(&from)?, &to),
            false => Ok(()),
        }
    }
}

/// Lines that the addon itself keeps in the project.
pub struct Notes {
    data: PathBuf,
    folder: Option<&'static str>,
    name: String,
}

impl Notes {
    fn folder(&self) -> io::Result<Folder> {
        below(&self.data, self.folder.as_slice())
    }

    pub fn read(&self) -> io::Result<String> {
        let mut text = String::new();
        if let Some(mut file) = file(&self.folder()?, &self.name)? {
            file.read_to_string(&mut text)?;
        }
        Ok(text)
    }

    pub fn add(&self, line: &str) -> io::Result<()> {
        self.write(&format!("{}{line}\n", self.read()?))
    }

    /// As a new file in the place of the old one, which can also be a hard link to a file outside.
    fn write(&self, text: &str) -> io::Result<()> {
        let (folder, new) = (self.folder()?, format!("{}.new", self.name));
        remove(&folder, &new)?;
        folder.create(&new, None)?.write_all(text.as_bytes())?;
        folder.rename(&new, &self.name, true)
    }
}

/// A folder for `--gemini_dir` with the user's settings, such as another provider of the models. A login is not
/// in it: Antigravity keeps that in the keychain of the system.
fn stand_in(folder: &Path) -> Result<PathBuf> {
    let own = folder.join("antigravity-cli");
    fs::create_dir_all(&own)?;
    let settings = agy()?.join("settings.json");
    if settings.is_file() {
        fs::copy(settings, own.join("settings.json"))?;
    }
    Ok(folder.into())
}

fn in_folder(own: &Path) -> [String; 1] {
    [format!("--gemini_dir={}", own.display())]
}

/// The model and the effort that Antigravity takes by itself: those of the user's settings, else its own.
/// `model`: ask for the effort of this one. It leaves no conversation behind.
pub fn defaults(folder: &Path, runtime: &Path, model: Option<&str>) -> Result<serde_json::Value> {
    let own = stand_in(&runtime.join("defaults"))?;
    let answer = once(folder, &in_folder(&own), &runtime.join("defaults.log"), |acp| {
        let (id, answer) = acp::new(acp, folder)?;
        match model {
            Some(model) => acp.call(
                "session/set_config_option",
                json!({ "sessionId": id, "configId": "model", "value": model }),
            ),
            None => Ok(answer),
        }
    });
    fs::remove_dir_all(own)?;
    answer
}

fn db(name: impl Display) -> String {
    format!("{name}.db")
}

/// What the last writes of SQLite left beside the file.
fn wal(name: impl Display) -> String {
    format!("{name}.db-wal")
}

fn stamp(folder: &Folder, id: Uuid) -> io::Result<Stamp> {
    let one = |name: String| -> io::Result<_> {
        let Some(file) = file(folder, &name)? else { return Ok(None) };
        let found = file.metadata()?;
        let time = found.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default();
        Ok(Some((found.len(), time.as_nanos() as u64)))
    };
    Ok([one(db(id))?, one(wal(id))?])
}

/// The last write, also one that is still only in the file beside it.
fn written(stamp: &Stamp) -> Option<u64> {
    stamp.iter().flatten().map(|(_, time)| *time).max()
}

fn equal(a: &Folder, b: &Folder, id: Uuid) -> io::Result<bool> {
    let read = |folder: &Folder, name: &str| -> io::Result<_> {
        let mut bytes = vec![];
        if let Some(mut file) = file(folder, name)? {
            file.read_to_end(&mut bytes)?;
        }
        Ok(bytes)
    };
    Ok(read(a, &db(id))? == read(b, &db(id))? && read(a, &wal(id))? == read(b, &wal(id))?)
}

/// Copies the SQLite file together with what the last writes left beside it, as `name`. An Antigravity that has it
/// open can write at the same time, and then the two would not fit, so it copies again. The answer is what it copied.
fn snapshot(from: &Folder, to: &Folder, id: Uuid, name: &str) -> Result<Stamp> {
    let (new, new_wal) = (format!("{name}.new"), format!("{name}.new-wal"));
    for _ in 0..50 {
        let before = stamp(from, id)?;
        copy(from, &db(id), to, &new).with_context(|| format!("copy the conversation {id}"))?;
        let beside = before[1].map(|_| copy(from, &wal(id), to, &new_wal));
        if stamp(from, id)? == before {
            // Without the file itself the other side counts, so a crash never leaves two that do not fit.
            if before[1].is_some() || file(to, &wal(name))?.is_some() {
                remove(to, &db(name))?;
            }
            remove(to, &wal(name))?;
            if let Some(beside) = beside {
                beside?;
                to.rename(&new_wal, &wal(name), true)?;
            }
            to.rename(&new, &db(name), true)?;
            return Ok(before);
        }
        thread::sleep(Duration::from_millis(100));
    }
    let _ = remove(to, &new);
    let _ = remove(to, &new_wal);
    bail!("Antigravity writes this conversation now. Try again when its turn has ended")
}

/// The folder `names` of the data, which is itself in `.sw8shop` of the project. Nothing on the way is a link.
fn below(data: &Path, names: &[&str]) -> io::Result<Folder> {
    walk(data, names, child)
}

fn walk(data: &Path, names: &[&str], step: fn(&Folder, &str) -> io::Result<Folder>) -> io::Result<Folder> {
    let ours = data.ancestors().find(|path| path.ends_with(".sw8shop")).unwrap_or(data);
    let root = ours.parent().unwrap_or(ours);
    let mut folder = Folder::open(root)?;
    let way = data.strip_prefix(root).unwrap_or(data).iter().map(|name| name.to_string_lossy());
    for name in way.chain(names.iter().map(|name| (*name).into())) {
        folder = step(&folder, &name)?;
    }
    Ok(folder)
}

/// A file of a message, `None` if it is something else. One in `.sw8shop` is never behind a link.
pub fn plain(path: &Path) -> io::Result<Option<File>> {
    if let (Some(folder), Some(name)) = (path.parent(), path.file_name())
        && folder.ancestors().any(|path| path.ends_with(".sw8shop"))
    {
        return file(&walk(folder, &[], Folder::folder)?, &name.to_string_lossy());
    }
    // Before it opens: a pipe would wait for ever.
    path.metadata()?.is_file().then(|| File::open(path)).transpose()
}

fn child(folder: &Folder, name: &str) -> io::Result<Folder> {
    match folder.make(name) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => Err(e),
        _ => folder.folder(name),
    }
}

/// `None`: nothing is there. An error for a link, and for a device, which has no end.
fn file(folder: &Folder, name: &str) -> io::Result<Option<File>> {
    match folder.file(name) {
        Ok((file, info)) if info.kind == Kind::File => Ok(Some(file)),
        Ok(_) => Err(io::Error::other(format!("{name} is not a file"))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn remove(folder: &Folder, name: &str) -> io::Result<()> {
    match folder.remove(name) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// With the time of the last write, by which `copy_folder` knows it again.
fn copy(from: &Folder, name: &str, to: &Folder, new: &str) -> io::Result<()> {
    let mut from = file(from, name)?.ok_or(ErrorKind::NotFound)?;
    let time = from.metadata()?.modified()?;
    remove(to, new)?;
    let mut to = to.create(new, Some(&from))?;
    io::copy(&mut from, &mut to)?;
    to.set_modified(time)
}

/// Copies the plain files and folders that changed, and deletes nothing.
fn copy_folder(from: &Folder, to: &Folder) -> Result<()> {
    let state =
        |file: File| -> io::Result<_> { file.metadata().and_then(|file| Ok((file.len(), file.modified()?))) };
    for (name, info) in from.entries()? {
        let there = to.info(&name).ok().map(|info| info.kind);
        let done: Result<()> = match (info.kind, there) {
            (Kind::Folder, _) => {
                if there.is_some_and(|kind| kind != Kind::Folder) {
                    remove(to, &name)?;
                }
                from.folder(&name).map_err(Into::into).and_then(|from| copy_folder(&from, &child(to, &name)?))
            }
            // A folder that became a file stays a folder here.
            (Kind::File, Some(Kind::Folder)) | (Kind::Link | Kind::Other, _) => continue,
            (Kind::File, Some(Kind::File))
                if file(from, &name)?.map(state).transpose()?
                    == file(to, &name)?.map(state).transpose()? =>
            {
                continue;
            }
            (Kind::File, _) => copy(from, &name, to, &name).map_err(Into::into),
        };
        // Antigravity can delete one at the same time.
        let gone = |e: &anyhow::Error| {
            e.downcast_ref::<io::Error>().is_some_and(|e| e.kind() == ErrorKind::NotFound)
        };
        if let Err(e) = done
            && !gone(&e)
        {
            return Err(e.context(format!("copy {name}")));
        }
    }
    Ok(())
}

fn remove_files(folder: &Folder) -> io::Result<()> {
    for (name, info) in folder.entries()? {
        match info.kind {
            Kind::Folder => remove_files(&folder.folder(&name)?)?,
            _ => remove(folder, &name)?,
        }
    }
    Ok(())
}

/// It belongs to the user or to another project.
fn foreign(place: &Path) -> anyhow::Error {
    anyhow!(
        "{} is not from this project, so it stays as it is and the agent does not start. If you do not need it, move \
         it away and start the agent again",
        place.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(home: &Path, project: &str) -> Store {
        fs::create_dir_all(home.join(project)).unwrap();
        let data = home.join(project).join(".sw8shop/data/antigravity");
        Store { data, records: home.join("records"), agy: home.join("agy") }
    }

    #[test]
    fn both_sides_stay_the_same_and_nothing_is_lost() {
        let home = env::temp_dir().join(format!("sw8-agy-{}", Uuid::new_v4()));
        let (shop, id) = (store(&home, "shop"), Uuid::new_v4());
        let (theirs, ours) = (home.join("agy/conversations"), shop.data.join("conversations"));
        let read = |folder: &Path| {
            let one = |name: String| fs::read_to_string(folder.join(name)).ok();
            (one(db(id)).unwrap_or_default(), one(wal(id)).unwrap_or_default())
        };
        let is = |text: &str, beside: &str| {
            assert_eq!(
                (read(&theirs), read(&ours)),
                ((text.into(), beside.into()), (text.into(), beside.into()))
            );
        };
        let kept = || {
            let names = fs::read_dir(&ours).unwrap().map(|file| file.unwrap().path());
            names.filter(|path| path.to_string_lossy().contains("kept")).collect::<Vec<_>>()
        };
        assert!(!shop.open(id).unwrap());

        // What Antigravity made comes into the project, with its artifacts.
        let brain = home.join(format!("agy/brain/{id}/deep"));
        fs::create_dir_all(&brain).unwrap();
        fs::write(brain.join("plan.md"), "plan").unwrap();
        fs::write(theirs.join(db(id)), "one").unwrap();
        fs::write(theirs.join(wal(id)), "two").unwrap();
        shop.save(id).unwrap();
        is("one", "two");
        assert_eq!(fs::read_to_string(shop.data.join(format!("brain/{id}/deep/plan.md"))).unwrap(), "plan");

        // The end was missed: the next start takes what is newer.
        fs::write(theirs.join(db(id)), "three").unwrap();
        fs::remove_file(theirs.join(wal(id))).unwrap();
        assert!(shop.open(id).unwrap());
        is("three", "");
        // The project went on elsewhere, or came to a new computer.
        fs::write(ours.join(db(id)), "four!").unwrap();
        assert!(shop.open(id).unwrap());
        is("four!", "");
        fs::remove_dir_all(home.join("agy")).unwrap();
        assert!(shop.open(id).unwrap());
        is("four!", "");
        assert_eq!(fs::read_to_string(brain.join("plan.md")).unwrap(), "plan");
        assert!(kept().is_empty());

        // Both went on.
        fs::write(ours.join(db(id)), "in the project").unwrap();
        thread::sleep(Duration::from_millis(20));
        fs::write(theirs.join(db(id)), "in the folder").unwrap();
        assert!(shop.open(id).unwrap());
        is("in the folder", "");
        assert_eq!(fs::read_to_string(&kept()[0]).unwrap(), "in the project");

        // Another project with the same conversation waits until this one is gone.
        let twin = store(&home, "twin");
        twin.conversations().unwrap();
        fs::copy(ours.join(db(id)), twin.data.join("conversations").join(db(id))).unwrap();
        assert!(twin.open(id).unwrap_err().to_string().contains("not from this project"));
        fs::rename(home.join("shop"), home.join("away")).unwrap();
        assert!(twin.open(id).unwrap());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn nothing_outside_the_project_changes() {
        let home = env::temp_dir().join(format!("sw8-agy-{}", Uuid::new_v4()));
        let (store, outside) = (store(&home, "shop"), home.join("outside"));
        store.conversations().unwrap();
        fs::write(&outside, "first\n").unwrap();
        fs::hard_link(&outside, store.data.join("sent")).unwrap();
        store.sent().add("second").unwrap();
        assert_eq!(store.sent().read().unwrap(), "first\nsecond\n");
        assert_eq!(fs::read_to_string(&outside).unwrap(), "first\n");
        fs::remove_dir_all(home).unwrap();
    }
}
