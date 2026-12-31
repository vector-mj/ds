//! The background process: talks to DeepSeek and keeps chats working while
//! the screen is closed. One connection per request, one JSON line each way.
// ponytail: the screen polls; push updates if that ever costs too much.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use interprocess::local_socket::{ListenerOptions, Name, Stream, prelude::*};
use serde::{Deserialize, Serialize};

use crate::blocks::{Block, Item, Reader};
use crate::net::{Client, Event, History, Message, Session};
use crate::{context, store};

/// Chats working at once.
const MAX_WORKING: usize = 3;
const IDLE_EXIT: Duration = Duration::from_secs(600);

const RULES: &str = include_str!("prompt.txt");

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum Who {
    You,
    Reply,
    Note,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Msg {
    pub who: Who,
    pub text: String,
    pub think: String,
}

/// Something a reply asked for, waiting for the user.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Action {
    pub id: u64,
    pub block: Block,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Work {
    pub step: String,
    /// seconds since 1970
    pub since: u64,
    run: u64,
    /// DeepSeek's id of the reply, once it has started
    #[serde(default)]
    message: Option<i64>,
    #[serde(default)]
    browser: Option<String>,
    /// blocks already taken from this reply before it was continued
    #[serde(default)]
    skip: usize,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Chat {
    /// blocks taken from the latest reply
    #[serde(default)]
    got: usize,
    pub id: String,
    pub title: String,
    pub pinned: bool,
    pub updated: f64,
    /// Marks this chat's blocks.
    pub code: String,
    /// Blocks read, and those cut off or malformed.
    #[serde(default)]
    pub blocks: u32,
    #[serde(default)]
    pub bad: u32,
    /// Skills sent in this chat.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Where `ds agents` ran when the chat was first used here.
    pub dir: Option<PathBuf>,
    /// The reply the next message follows.
    parent: Option<i64>,
    /// The system prompt has reached DeepSeek.
    prompted: bool,
    /// What is here is current: started by ds, or its history has been loaded.
    pub ours: bool,
    pub messages: Vec<Msg>,
    pub actions: Vec<Action>,
    #[serde(default)]
    pub work: Option<Work>,
    /// A block came cut off or broken: offer to ask again.
    pub broken: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Row {
    pub id: String,
    pub title: String,
    /// The short name `ds :code` uses.
    pub code: String,
    pub pinned: bool,
    /// Can be continued from here.
    pub ours: bool,
    pub needs_input: bool,
    pub working: Option<Work>,
    pub summary: String,
    pub updated: f64,
}

#[derive(Serialize, Deserialize, Debug)]
pub enum Request {
    State {
        open: Option<String>,
    },
    Refresh {
        browser: Option<String>,
    },
    Send {
        chat: Option<String>,
        prompt: String,
        shown: String,
        dir: PathBuf,
        think: bool,
        search: bool,
        browser: Option<String>,
        /// One-shot: no block rules, and nothing in the reply is acted on.
        plain: bool,
        /// Names of the skills written into `prompt`.
        #[serde(default)]
        skills: Vec<String>,
        /// Ids of uploaded files.
        #[serde(default)]
        files: Vec<String>,
    },
    Stop {
        chat: String,
    },
    Continue {
        chat: String,
        browser: Option<String>,
    },
    Rename {
        chat: String,
        title: String,
        browser: Option<String>,
    },
    Delete {
        chat: String,
        browser: Option<String>,
    },
    Pin {
        chat: String,
        browser: Option<String>,
    },
    Resolve {
        chat: String,
        id: u64,
        note: String,
    },
    ResendSystem {
        chat: String,
    },
    /// Looks through the messages that are kept here.
    Find {
        text: String,
    },
    Quit,
}

#[derive(Serialize, Deserialize, Debug, Default)]
pub struct Reply {
    pub rows: Vec<Row>,
    pub open: Option<Chat>,
    pub error: Option<String>,
    /// Chats a `Find` matched, by id, each with a line that holds the text.
    #[serde(default)]
    pub found: Vec<(String, String)>,
    /// The chat a `Send` went to.
    pub sent: Option<String>,
    /// Which build of ds answered.
    #[serde(default)]
    pub build: u64,
}

/// When this program's file was written, near enough to tell an upgrade.
fn build() -> u64 {
    std::env::current_exe()
        .and_then(|p| p.metadata()?.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    key: String,
    request: Request,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Unpredictable enough for a pipe name, a key and block codes: std seeds
/// each `RandomState` from the operating system.
fn random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
}

fn code() -> String {
    let mut n = random();
    (0..4)
        .map(|_| {
            let c = char::from_digit((n % 36) as u32, 36).unwrap_or('0');
            n /= 36;
            c
        })
        .collect()
}

/// DeepSeek text is data: no control sequences are kept.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

struct Job {
    chat: String,
    run: u64,
    parent: Option<i64>,
    prompt: String,
    think: bool,
    search: bool,
    with_system: bool,
    plain: bool,
    browser: Option<String>,
    files: Vec<String>,
}

#[derive(Default)]
struct State {
    chats: Vec<Chat>,
    next: u64,
}

impl Chat {
    fn fill(&mut self, history: History) {
        self.parent = history.parent;
        self.ours = true;
        self.messages = history
            .messages
            .into_iter()
            .map(|m| Msg {
                who: if m.user { Who::You } else { Who::Reply },
                text: clean(&m.text),
                think: clean(&m.think),
            })
            .collect();
    }
}

impl State {
    fn chat(&mut self, id: &str) -> Result<&mut Chat, String> {
        self.chats
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or_else(|| "no such chat".into())
    }

    fn working(&self) -> usize {
        self.chats.iter().filter(|c| c.work.is_some()).count()
    }

    fn can_send(&mut self, id: Option<&str>) -> Result<(), String> {
        if self.working() >= MAX_WORKING {
            return Err(format!(
                "{MAX_WORKING} chats are already working, wait for one"
            ));
        }
        let Some(id) = id else { return Ok(()) };
        let chat = self.chat(id)?;
        if chat.work.is_some() {
            return Err("this chat is still working, one message at a time".into());
        }
        if !chat.ours {
            return Err("the history of this chat is not loaded".into());
        }
        Ok(())
    }

    /// Records the message and returns what to send.
    fn begin(
        &mut self,
        id: &str,
        body: &str,
        shown: &str,
        think: bool,
        search: bool,
        plain: bool,
    ) -> Result<Job, String> {
        self.can_send(Some(id))?;
        self.next += 1;
        let run = self.next;
        let system = store::system_prompt();
        let chat = self.chat(id)?;
        let with_system = !plain && !chat.prompted;
        // a one-shot question carries system.md once, without the block rules
        let intro = plain && chat.messages.is_empty();
        let mut prompt = String::new();
        if (with_system || intro)
            && let Some(system) = system
        {
            prompt += &system;
            prompt += "\n\n";
        }
        if with_system {
            let (os, shell) = if cfg!(windows) {
                ("Windows", "PowerShell")
            } else if cfg!(target_os = "macos") {
                ("macOS", "sh")
            } else {
                ("Linux", "sh")
            };
            prompt += &RULES
                .replace("CODE", &chat.code)
                .replace("{os}", os)
                .replace("{shell}", shell);
            prompt += "\n";
        }
        prompt += body;
        if !with_system && !plain {
            prompt += &format!(
                "\n\n[Reminder: ds-{} blocks are only for when this needs files or a command; otherwise just answer.]",
                chat.code
            );
        }
        if prompt.len() > context::LIMIT {
            return Err(format!(
                "too large: one message holds {} characters",
                context::LIMIT
            ));
        }
        chat.messages.push(Msg {
            who: Who::You,
            text: shown.into(),
            think: String::new(),
        });
        chat.work = Some(Work {
            step: "Thinking…".into(),
            since: now(),
            run,
            message: None,
            browser: None,
            skip: 0,
        });
        chat.got = 0;
        chat.updated = now() as f64;
        chat.broken = false;
        Ok(Job {
            chat: id.into(),
            run,
            parent: chat.parent,
            prompt,
            think,
            search,
            with_system,
            plain,
            browser: None,
            files: Vec::new(),
        })
    }

    /// Like `begin`, but for the rest of the latest reply: nothing new is said.
    fn begin_resume(&mut self, id: &str, browser: Option<String>) -> Result<Job, String> {
        self.can_send(Some(id))?;
        self.next += 1;
        let run = self.next;
        let chat = self.chat(id)?;
        let parent = chat.parent.ok_or("there is no reply to continue")?;
        chat.work = Some(Work {
            step: "Continuing…".into(),
            since: now(),
            run,
            message: Some(parent),
            browser: browser.clone(),
            skip: chat.got,
        });
        Ok(Job {
            chat: id.into(),
            run,
            parent: Some(parent),
            prompt: String::new(),
            think: false,
            search: false,
            with_system: false,
            plain: false,
            browser,
            files: Vec::new(),
        })
    }

    /// The chat, if this run is still the one the user is waiting for.
    fn running(&mut self, job: &Job) -> Option<&mut Chat> {
        let chat = self.chats.iter_mut().find(|c| c.id == job.chat)?;
        (chat.work.as_ref()?.run == job.run).then_some(chat)
    }

    /// Takes one event; false stops the reply.
    fn event(&mut self, job: &Job, reader: &mut Reader, event: Event) -> bool {
        let mut next = self.next;
        let Some(chat) = self.running(job) else {
            return false;
        };
        let (mut step, mut go) = (None, true);
        match event {
            Event::Ready { message_id } => {
                chat.parent = Some(message_id);
                if let Some(work) = chat.work.as_mut() {
                    work.message = Some(message_id);
                }
                chat.prompted |= job.with_system;
                chat.messages.push(Msg {
                    who: Who::Reply,
                    text: String::new(),
                    think: String::new(),
                });
            }
            Event::Searching => step = Some("Searching…".to_string()),
            Event::Title(title) => chat.title = clean(&title),
            Event::Incomplete => note(
                chat,
                "The reply is not complete: /continue asks for the rest.".into(),
            ),
            Event::Think(text) => {
                if let Some(m) = chat.messages.last_mut().filter(|m| m.who == Who::Reply) {
                    m.think += &clean(&text);
                }
                step = Some("Thinking…".into());
            }
            Event::Text(text) => {
                if let Some(m) = chat.messages.last_mut().filter(|m| m.who == Who::Reply) {
                    m.text += &clean(&text);
                }
                // blocks are read from the text as sent, so prompts show it all
                for item in reader.push(if job.plain { "" } else { &text }) {
                    let run = matches!(item, Item::Block(Block::Run { .. }));
                    if take(chat, &mut next, item) {
                        go &= !run;
                    }
                }
                step = Some(match reader.creating() {
                    Some(path) => format!("Creating {}…", clean(path)),
                    None => "Writing…".into(),
                });
            }
        }
        if let (Some(step), Some(work)) = (step, chat.work.as_mut()) {
            work.step = step;
        }
        self.next = next;
        go
    }

    fn done(&mut self, job: &Job, reader: &mut Reader, error: Option<String>) {
        let mut next = self.next;
        let Some(chat) = self.running(job) else {
            return;
        };
        for item in reader.finish() {
            take(chat, &mut next, item);
        }
        if let Some(error) = error {
            note(chat, format!("{error}\nNothing is sent again by itself."));
        }
        chat.work = None;
        chat.updated = now() as f64;
        self.next = next;
    }

    /// Returns the reply DeepSeek should stop writing, and by which browser.
    fn stop(&mut self, id: &str) -> Result<Option<(i64, Option<String>)>, String> {
        let chat = self.chat(id)?;
        let Some(work) = chat.work.take() else {
            return Ok(None);
        };
        note(chat, "Stopped. /continue asks for the rest.".into());
        Ok(work.message.map(|m| (m, work.browser)))
    }

    /// Adds web chats and refreshes the titles of known ones.
    fn merge(&mut self, sessions: Vec<Session>) {
        for s in sessions {
            let title = clean(s.title.as_deref().unwrap_or("Untitled"));
            match self.chats.iter_mut().find(|c| c.id == s.id) {
                Some(chat) => {
                    chat.title = title;
                    chat.pinned = s.pinned;
                    chat.updated = chat.updated.max(s.updated_at);
                }
                None => self.chats.push(Chat {
                    id: s.id,
                    title,
                    pinned: s.pinned,
                    updated: s.updated_at,
                    code: code(),
                    ..Chat::default()
                }),
            }
        }
    }

    fn find(&self, text: &str) -> Vec<(String, String)> {
        let wanted = text.to_lowercase();
        if wanted.is_empty() {
            return Vec::new();
        }
        let line = |chat: &Chat| {
            let lines = chat.messages.iter().rev().flat_map(|m| m.text.lines());
            lines.map(clean).find_map(|line| {
                let low = line.to_lowercase();
                let before = low[..low.find(&wanted)?].chars().count();
                let start = before.saturating_sub(30);
                let mut out = String::from(if start > 0 { "…" } else { "" });
                out.extend(line.chars().skip(start).take(160));
                Some(out)
            })
        };
        let found = self.chats.iter();
        found
            .filter_map(|c| Some((c.id.clone(), line(c)?)))
            .collect()
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows: Vec<Row> = self
            .chats
            .iter()
            .map(|c| {
                let waiting = c.actions.first().map(|a| match &a.block {
                    Block::Run { command } => format!("Run {command}?"),
                    Block::Read { path } => format!("Send {path}?"),
                    Block::File { path, .. } => format!("Create {path}?"),
                    Block::Edit { path, .. } => format!("Edit {path}?"),
                });
                let last = c.messages.iter().rev().find(|m| m.who != Who::You);
                let summary = match (&c.work, &waiting) {
                    (Some(work), _) => work.step.clone(),
                    (None, Some(question)) => question.clone(),
                    (None, None) => last
                        .and_then(|m| {
                            crate::blocks::fold(&m.text, &c.code)
                                .lines()
                                .find(|l| !l.is_empty())
                                .map(String::from)
                        })
                        .unwrap_or_default(),
                };
                Row {
                    id: c.id.clone(),
                    title: c.title.clone(),
                    code: c.code.clone(),
                    pinned: c.pinned,
                    ours: c.ours,
                    needs_input: c.work.is_none() && waiting.is_some(),
                    working: c.work.clone(),
                    summary: clean(&summary).chars().take(200).collect(),
                    updated: c.updated,
                }
            })
            .collect();
        rows.sort_by(|a, b| b.updated.total_cmp(&a.updated));
        rows
    }

    /// Only what ds cannot fetch again is kept.
    fn save(&self, path: &Path) {
        let keep: Vec<&Chat> = self.chats.iter().filter(|c| c.ours || c.pinned).collect();
        if let Ok(json) = serde_json::to_vec(&keep) {
            // losing this file loses local state only, never a user's file
            let _ = store::write_private(path, &json);
        }
    }

    fn load(path: &Path) -> Self {
        let mut chats: Vec<Chat> = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        chats.iter_mut().for_each(|c| c.work = None);
        let next = chats
            .iter()
            .flat_map(|c| &c.actions)
            .map(|a| a.id)
            .max()
            .unwrap_or(0);
        State { chats, next }
    }
}

fn note(chat: &mut Chat, text: String) {
    chat.messages.push(Msg {
        who: Who::Note,
        text,
        think: String::new(),
    });
}

/// `add`, unless a continued reply is repeating a block already taken.
fn take(chat: &mut Chat, next: &mut u64, item: Item) -> bool {
    if matches!(item, Item::Block(_)) {
        if let Some(work) = chat.work.as_mut().filter(|w| w.skip > 0) {
            work.skip -= 1;
            return false;
        }
        chat.got += 1;
    }
    add(chat, next, item);
    true
}

fn add(chat: &mut Chat, next: &mut u64, item: Item) {
    match item {
        Item::Block(block) => {
            chat.blocks += 1;
            *next += 1;
            chat.actions.push(Action { id: *next, block });
        }
        Item::Broken(why) => {
            chat.bad += 1;
            chat.broken = true;
            note(
                chat,
                format!(
                    "{}: nothing was done. Press a to ask for it again.",
                    clean(&why)
                ),
            );
        }
    }
}

/// A name that is not a browser's never becomes a folder name.
fn window(name: Option<&str>) -> Option<crate::net::Browser> {
    let name = name.filter(|n| crate::net::known_browser(n))?;
    Some(crate::net::Browser::new(name, store::profile(name).ok()?))
}

struct Server {
    state: Mutex<State>,
    client: Client,
    file: PathBuf,
    used: Mutex<Instant>,
    /// Taken at start: the file may be replaced while running.
    build: u64,
    /// Chats whose history was already asked for.
    tried: Mutex<std::collections::HashSet<String>>,
}

impl Server {
    fn save(&self) {
        self.state.lock().unwrap().save(&self.file);
    }

    fn handle(self: &Arc<Self>, request: Request) -> Reply {
        let mut reply = Reply::default();
        let open = match &request {
            Request::State { open } => open.clone(),
            _ => None,
        };
        let result: Result<(), String> = match request {
            // once per chat: polling must not repeat a failed call
            Request::State { open: Some(id) } if self.tried.lock().unwrap().insert(id.clone()) => {
                self.load(&id, None)
            }
            Request::State { .. } => Ok(()),
            Request::Refresh { browser } => self
                .client
                .via(window(browser.as_deref()))
                .list_sessions()
                .map_err(|e| e.to_string())
                .map(|sessions| {
                    self.state.lock().unwrap().merge(sessions);
                }),
            Request::Send {
                chat,
                prompt,
                shown,
                dir,
                think,
                search,
                browser,
                plain,
                files,
                skills,
            } => self
                .send(
                    chat,
                    &prompt,
                    &shown,
                    dir,
                    (think, search, browser, plain),
                    files,
                )
                .map(|id| {
                    if let Ok(chat) = self.state.lock().unwrap().chat(&id) {
                        chat.skills.extend(skills);
                        chat.skills.sort();
                        chat.skills.dedup();
                    }
                    self.save();
                    reply.sent = Some(id);
                }),
            Request::Stop { chat } => self.stop(&chat),
            Request::Continue { chat, browser } => self.resume(&chat, browser),
            Request::Rename {
                chat,
                title,
                browser,
            } => self.rename(&chat, &title, browser.as_deref()),
            Request::Delete { chat, browser } => self.delete(&chat, browser.as_deref()),
            Request::Pin { chat, browser } => self.pin(&chat, browser.as_deref()),
            Request::Resolve {
                chat,
                id,
                note: text,
            } => self.state.lock().unwrap().chat(&chat).map(|c| {
                c.actions.retain(|a| a.id != id);
                note(c, text);
            }),
            Request::ResendSystem { chat } => self
                .state
                .lock()
                .unwrap()
                .chat(&chat)
                .map(|c| c.prompted = false),
            Request::Find { text } => {
                reply.found = self.state.lock().unwrap().find(&text);
                Ok(())
            }
            Request::Quit => Ok(()),
        };
        reply.error = result.err();
        reply.build = self.build;
        let mut state = self.state.lock().unwrap();
        reply.open = open.and_then(|id| state.chat(&id).ok().cloned());
        reply.rows = state.rows();
        reply
    }

    /// Fetches the history of a chat made elsewhere, so it can be continued.
    fn load(&self, id: &str, browser: Option<&str>) -> Result<(), String> {
        if self.state.lock().unwrap().chat(id)?.ours {
            return Ok(());
        }
        let history = self
            .client
            .via(window(browser))
            .history(id)
            .map_err(|e| e.to_string())?;
        self.state.lock().unwrap().chat(id)?.fill(history);
        self.save();
        Ok(())
    }

    fn stop(&self, id: &str) -> Result<(), String> {
        let asked = self.state.lock().unwrap().stop(id)?;
        let Some((message, browser)) = asked else {
            return Ok(());
        };
        self.client
            .via(window(browser.as_deref()))
            .stop(id, message)
            .map_err(|e| format!("DeepSeek was not told to stop: {e}"))
    }

    fn resume(self: &Arc<Self>, id: &str, browser: Option<String>) -> Result<(), String> {
        self.load(id, browser.as_deref())?;
        let job = self.state.lock().unwrap().begin_resume(id, browser)?;
        let server = self.clone();
        std::thread::spawn(move || server.work(job));
        Ok(())
    }

    fn pin(&self, id: &str, browser: Option<&str>) -> Result<(), String> {
        let pinned = !self.state.lock().unwrap().chat(id)?.pinned;
        self.client
            .via(window(browser))
            .pin(id, pinned)
            .map_err(|e| e.to_string())?;
        self.state.lock().unwrap().chat(id)?.pinned = pinned;
        self.save();
        Ok(())
    }

    fn rename(&self, id: &str, title: &str, browser: Option<&str>) -> Result<(), String> {
        self.client
            .via(window(browser))
            .rename(id, title)
            .map_err(|e| e.to_string())?;
        self.state.lock().unwrap().chat(id)?.title = clean(title);
        self.save();
        Ok(())
    }

    fn delete(&self, id: &str, browser: Option<&str>) -> Result<(), String> {
        if self.state.lock().unwrap().chat(id)?.work.is_some() {
            return Err("stop the reply first".into());
        }
        self.client
            .via(window(browser))
            .delete(id)
            .map_err(|e| e.to_string())?;
        self.state.lock().unwrap().chats.retain(|c| c.id != id);
        self.save();
        Ok(())
    }

    fn send(
        self: &Arc<Self>,
        chat: Option<String>,
        prompt: &str,
        shown: &str,
        dir: PathBuf,
        (think, search, browser, plain): (bool, bool, Option<String>, bool),
        files: Vec<String>,
    ) -> Result<String, String> {
        let id = match chat {
            Some(id) => {
                self.load(&id, browser.as_deref())?;
                id
            }
            None => {
                self.state.lock().unwrap().can_send(None)?;
                let id = self
                    .client
                    .via(window(browser.as_deref()))
                    .create_session()
                    .map_err(|e| e.to_string())?;
                self.state.lock().unwrap().chats.push(Chat {
                    id: id.clone(),
                    title: shown
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(60)
                        .collect(),
                    code: code(),
                    ours: true,
                    ..Chat::default()
                });
                id
            }
        };
        let job = {
            let mut state = self.state.lock().unwrap();
            let mut job = state.begin(&id, prompt, shown, think, search, plain)?;
            if let Some(work) = state.chat(&id)?.work.as_mut() {
                work.browser = browser.clone();
            }
            job.browser = browser;
            job.files = files;
            state.chat(&id)?.dir.get_or_insert(dir);
            job
        };
        self.save();
        let server = self.clone();
        std::thread::spawn(move || server.work(job));
        Ok(id)
    }

    fn work(&self, job: Job) {
        let code = self
            .state
            .lock()
            .unwrap()
            .chat(&job.chat)
            .map(|c| c.code.clone())
            .unwrap_or_default();
        let mut reader = Reader::new(&code);
        let message = Message {
            chat: &job.chat,
            parent: job.parent,
            prompt: &job.prompt,
            think: job.think,
            search: job.search,
            files: &job.files,
        };
        let client = self.client.via(window(job.browser.as_deref()));
        let mut on = |event| self.state.lock().unwrap().event(&job, &mut reader, event);
        // only a continued reply has no prompt
        let result = match job.parent {
            Some(parent) if job.prompt.is_empty() => client.resume(&job.chat, parent, &mut on),
            _ => client.send_message(message, &mut on),
        };
        self.state
            .lock()
            .unwrap()
            .done(&job, &mut reader, result.err().map(|e| e.to_string()));
        self.save();
    }
}

/// Where the background process listens, and the key that proves a caller can
/// read this user's folder.
struct Endpoint {
    address: String,
    key: String,
}

impl Endpoint {
    fn path() -> io::Result<PathBuf> {
        Ok(store::dir()?.join("daemon"))
    }

    fn new() -> io::Result<Self> {
        let address = if cfg!(windows) {
            format!("ds-{:016x}", random())
        } else {
            // in the 700 folder, so only this user can reach it
            store::dir()?.join("ds.sock").display().to_string()
        };
        Ok(Endpoint {
            address,
            key: format!("{:016x}{:016x}", random(), random()),
        })
    }

    fn read() -> io::Result<Self> {
        let text = std::fs::read_to_string(Self::path()?)?;
        let (address, key) = text
            .split_once('\n')
            .ok_or_else(|| io::Error::other("bad endpoint file"))?;
        Ok(Endpoint {
            address: address.into(),
            key: key.trim().into(),
        })
    }

    fn name(&self) -> io::Result<Name<'_>> {
        #[cfg(windows)]
        return self
            .address
            .as_str()
            .to_ns_name::<interprocess::local_socket::GenericNamespaced>();
        #[cfg(not(windows))]
        self.address
            .as_str()
            .to_fs_name::<interprocess::local_socket::GenericFilePath>()
    }
}

/// One request to a running background process.
pub fn call(request: Request) -> io::Result<Reply> {
    let endpoint = Endpoint::read()?;
    let mut stream = BufReader::new(Stream::connect(endpoint.name()?)?);
    let mut line = serde_json::to_vec(&Envelope {
        key: endpoint.key,
        request,
    })?;
    line.push(b'\n');
    stream.get_mut().write_all(&line)?;
    let mut answer = String::new();
    stream.read_line(&mut answer)?;
    Ok(serde_json::from_str(&answer)?)
}

/// Starts the background process if none answers.
pub fn ensure(debug: bool) -> Result<(), String> {
    if let Ok(running) = call(Request::State { open: None }) {
        if running.build == build() {
            return Ok(());
        }
        if running.rows.iter().any(|r| r.working.is_some()) {
            eprintln!("an older ds is still working in the background; it restarts when done");
            return Ok(());
        }
        let _ = call(Request::Quit);
        for _ in 0..50 {
            if call(Request::State { open: None }).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let mut command =
        std::process::Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    command.arg("__daemon");
    if debug {
        command.arg("--debug");
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // it must outlive this terminal's Ctrl+C and closing
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0000_0008 | 0x0000_0200);
    command
        .spawn()
        .map_err(|e| format!("could not start the background process: {e}"))?;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(100));
        if call(Request::State { open: None }).is_ok() {
            return Ok(());
        }
    }
    Err("the background process did not start".into())
}

/// The background process itself. Returns when idle or told to quit.
pub fn serve(client: Client) -> io::Result<()> {
    if call(Request::State { open: None }).is_ok() {
        return Ok(()); // another one already answers
    }
    let endpoint = Endpoint::new()?;
    #[cfg(unix)]
    match std::fs::remove_file(&endpoint.address) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {} // a socket left by one that crashed
    }
    let listener = ListenerOptions::new()
        .name(endpoint.name()?)
        .create_sync()?;
    store::write_private(
        &Endpoint::path()?,
        format!("{}\n{}", endpoint.address, endpoint.key).as_bytes(),
    )?;
    let file = store::dir()?.join("chats.json");
    let server = Arc::new(Server {
        tried: Mutex::default(),
        build: build(),
        state: Mutex::new(State::load(&file)),
        client,
        file,
        used: Mutex::new(Instant::now()),
    });
    let watched = server.clone();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(5));
            let idle = watched.used.lock().unwrap().elapsed() > IDLE_EXIT;
            if idle && watched.state.lock().unwrap().working() == 0 {
                watched.save();
                std::process::exit(0);
            }
        }
    });
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let server = server.clone();
        let key = endpoint.key.clone();
        std::thread::spawn(move || {
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            if (&mut stream).take(16 << 20).read_line(&mut line).is_err() {
                return;
            }
            let Ok(envelope) = serde_json::from_str::<Envelope>(&line) else {
                return;
            };
            if envelope.key != key {
                return;
            }
            *server.used.lock().unwrap() = Instant::now();
            let quit = matches!(envelope.request, Request::Quit);
            let changes = !matches!(
                envelope.request,
                Request::State { .. } | Request::Refresh { .. }
            );
            let reply = server.handle(envelope.request);
            if changes {
                server.save();
            }
            if let Ok(mut json) = serde_json::to_vec(&reply) {
                json.push(b'\n');
                let _ = stream.get_mut().write_all(&json);
            }
            if quit {
                std::process::exit(0);
            }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        let chats = ["a", "b", "c", "d"].map(|id| Chat {
            id: id.into(),
            code: "k3x9".into(),
            ours: true,
            ..Chat::default()
        });
        State {
            chats: chats.into(),
            next: 0,
        }
    }

    #[test]
    fn limits() {
        let mut s = state();
        for id in ["a", "b", "c"] {
            s.begin(id, "q", "q", false, false, false).unwrap();
        }
        assert!(
            s.begin("d", "q", "q", false, false, false)
                .err()
                .unwrap()
                .contains("already working")
        );
        s.stop("b").unwrap();
        assert!(
            s.begin("a", "q", "q", false, false, false)
                .err()
                .unwrap()
                .contains("still working")
        );
        s.chat("d").unwrap().ours = false;
        assert!(
            s.begin("d", "q", "q", false, false, false)
                .err()
                .unwrap()
                .contains("history")
        );
    }

    #[test]
    fn a_reply_with_a_command() {
        let mut s = state();
        let job = s
            .begin("a", "list files", "list files", false, false, false)
            .unwrap();
        assert!(job.prompt.contains("<ds-run-k3x9>") && job.prompt.ends_with("list files"));
        let mut reader = Reader::new("k3x9");
        assert!(s.event(&job, &mut reader, Event::Ready { message_id: 2 }));
        assert!(s.event(
            &job,
            &mut reader,
            Event::Text("<ds-run-k3x9>\nls\x1b\n".into())
        ));
        assert!(
            !s.event(&job, &mut reader, Event::Text("</ds-run-k3x9>".into())),
            "stops at the command"
        );
        s.done(&job, &mut reader, None);
        let chat = s.chat("a").unwrap();
        // the action keeps what was sent, the shown text is cleaned
        assert_eq!(
            chat.actions[0].block,
            Block::Run {
                command: "ls\x1b".into()
            }
        );
        assert!(!chat.messages[1].text.contains('\x1b'));
        assert!(
            s.rows()
                .iter()
                .any(|r| r.needs_input && r.summary.starts_with("Run ls"))
        );
        let again = s.begin("a", "more", "more", false, false, false).unwrap();
        assert!(again.prompt.starts_with("more\n\n[Reminder: ds-k3x9"));
        assert_eq!(again.parent, Some(2));
    }

    #[test]
    fn plain_questions_have_no_rules_and_no_actions() {
        let mut s = state();
        let job = s.begin("a", "hi", "hi", false, false, true).unwrap();
        assert!(!job.prompt.contains("ds-run") && job.prompt.ends_with("hi"));
        let mut reader = Reader::new("k3x9");
        s.event(&job, &mut reader, Event::Ready { message_id: 2 });
        assert!(s.event(
            &job,
            &mut reader,
            Event::Text("<ds-run-k3x9>\nls\n</ds-run-k3x9>\n".into())
        ));
        s.done(&job, &mut reader, None);
        assert!(s.chat("a").unwrap().actions.is_empty());
        let next = s.begin("a", "more", "more", false, false, true).unwrap();
        assert_eq!((next.prompt.as_str(), next.parent), ("more", Some(2)));
        s.stop("a").unwrap();
        let screen = s.begin("a", "do", "do", false, false, false).unwrap();
        assert!(
            screen.prompt.contains("<ds-run-k3x9>"),
            "the screen still sends the rules once"
        );
    }

    #[test]
    fn a_continued_reply_does_not_repeat_its_blocks() {
        let mut chat = Chat {
            work: Some(Work {
                step: String::new(),
                since: 0,
                run: 1,
                message: None,
                browser: None,
                skip: 1,
            }),
            ..Chat::default()
        };
        let block = || {
            Item::Block(Block::Run {
                command: "ls".into(),
            })
        };
        let mut next = 0;
        assert!(!take(&mut chat, &mut next, block()));
        assert!(take(&mut chat, &mut next, block()));
        assert_eq!((chat.actions.len(), chat.got), (1, 1));
    }

    #[test]
    fn finds_text_inside_chats() {
        let mut s = state();
        s.begin(
            "a",
            "q",
            "Why does the Borrow checker complain?",
            false,
            false,
            false,
        )
        .unwrap();
        let found = s.find("borrow CHECKER");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "a");
        assert!(found[0].1.contains("Borrow checker"));
        assert!(s.find("").is_empty() && s.find("nowhere").is_empty());
    }

    #[test]
    fn stopped_runs_are_ignored_and_cut_blocks_do_nothing() {
        let mut s = state();
        let old = s.begin("a", "q", "q", false, false, false).unwrap();
        s.stop("a").unwrap();
        let mut reader = Reader::new("k3x9");
        assert!(!s.event(&old, &mut reader, Event::Text("late".into())));
        let job = s.begin("a", "q", "q", false, false, false).unwrap();
        s.event(&job, &mut reader, Event::Ready { message_id: 4 });
        s.event(
            &job,
            &mut reader,
            Event::Text("<ds-run-k3x9>\nrm x\n".into()),
        );
        s.done(&job, &mut reader, Some("network".into()));
        let chat = s.chat("a").unwrap();
        assert!(chat.actions.is_empty() && chat.broken && chat.work.is_none());
    }
}
