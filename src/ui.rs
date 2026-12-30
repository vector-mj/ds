//! The `ds agents` screen. It shows what the background process holds and is
//! the only place where anything a reply asks for gets approved.

use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use crossterm::execute;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block as Frame_, Borders, Clear, Paragraph};
use ratatui::{DefaultTerminal, Frame};

use crate::actions::{self, Change, Running, visible};
use crate::allow::Allow;
use crate::blocks::{self, Block};
use crate::daemon::{self, Action, Chat, Reply, Request, Row, Who};
use crate::net::Client;
use crate::sandbox;
use crate::voice;
use crate::{context, store};

const SPINNER: [&str; 6] = ["·", "✢", "✳", "✶", "✻", "✽"];
/// Longer messages are folded until Ctrl+O.
const FOLD: usize = 20;
/// Keys pressed sooner than this after a question appears are not answers to it.
const SETTLE: Duration = Duration::from_millis(400);

/// The two columns of `?`. A line that does not start with a space is a heading.
const KEYS: &str = "\
Move
  ↑ ↓ Alt+1..9  select, jump
  Enter →       open
  ← Esc         back, close
  Space         peek and reply
  Ctrl+F        find

Chat
  Ctrl+T        pin or unpin
  Ctrl+X        stop a reply
  Ctrl+O        expand
  Shift+Tab     auto mode
  Ctrl+C        stop command, or quit

Write
  text Enter    new chat (in the list)
  @path         attach (Tab completes)
  !command      run it yourself
  Ctrl+R        speak; again to stop
  Tab           pick a code block:
                s saves it, r runs it
  a             re-ask a broken block";

const COMMANDS: &str = "\
This chat
  /continue         rest of a stopped reply
  /rename TITLE     rename it
  /delete           delete it (asks first)
  /undo             take back a file change
  /blocks           count broken blocks

Sending
  /think  /search   DeepThink, web search
  /skills           list your skills
  /skill NAME...    send with next message
  /system [resend]  the system prompt
  /say [on|off|stop] hear the replies
  /voice [NAME]     list or pick a voice

What commands may do
  /access [PATH]    places outside folder
  /access remove N
  /allow [COMMAND]  unasked in auto mode
  /allow remove N";

/// Width a column of `?` needs, borders and gap aside.
const COLUMN: u16 = 44;

fn help_lines(text: &str) -> Vec<Line<'_>> {
    let heading = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
    text.lines()
        .map(|line| match line.starts_with(' ') {
            true => Line::from(line),
            false => Line::styled(line, heading),
        })
        .collect()
}

/// A question waiting for `y`.
enum Ask {
    Change(Option<u64>, Change),
    Read(u64, String),
    Run(Option<u64>, String),
    SendResults,
}

type Playing = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// Speaking and being spoken to.
#[derive(Default)]
struct Sound {
    /// A reply being read aloud: how to stop it, and its end.
    playing: Option<Playing>,
    recording: Option<voice::Recording>,
    /// A recording being turned into text.
    writing: Option<JoinHandle<Result<String, String>>>,
    /// Read each new reply aloud.
    aloud: bool,
    /// The chat whose reply is being waited for.
    waiting: Option<String>,
}

impl Sound {
    fn hush(&mut self) {
        if let Some((stop, thread)) = self.playing.take() {
            stop.store(true, Ordering::Relaxed);
            let _ = thread.join();
        }
    }
}

struct App {
    rows: Vec<Row>,
    open: Option<Chat>,
    view: Option<String>,
    selected: usize,
    input: String,
    pastes: Vec<(String, String)>,
    peek: bool,
    find: Option<String>,
    help: bool,
    expanded: bool,
    auto: bool,
    think: bool,
    search: bool,
    browser: Option<String>,
    api: Client,
    /// ids of images and PDFs going with the next message
    uploads: Vec<String>,
    scroll: usize,
    dir: PathBuf,
    status: String,
    ask: Option<(Ask, Instant)>,
    /// What ran or was read, to send back once the user agrees.
    results: Vec<String>,
    running: Option<(Option<u64>, String, Running)>,
    picked: Option<usize>,
    /// Typing a file name for a picked code block.
    saving: Option<String>,
    /// The attachments last listed; Enter again sends them.
    listed: String,
    /// DeepSeek's file changes, newest last, each with its folder.
    changes: Vec<(PathBuf, Change)>,
    /// The running command started without a question.
    auto_ran: bool,
    sound: Sound,
    /// Skills waiting for the next message, and the chat they were picked in.
    skills: (Option<String>, Vec<String>),
    tick: usize,
    quit: bool,
}

pub fn run(debug: bool, browser: Option<String>, api: Client) -> Result<(), String> {
    // no terminal, no approvals: so no screen
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("`ds agents` needs a terminal".into());
    }
    daemon::ensure(debug)?;
    let mut app = App {
        rows: Vec::new(),
        open: None,
        view: None,
        selected: 0,
        input: String::new(),
        pastes: Vec::new(),
        peek: false,
        find: None,
        help: false,
        expanded: false,
        auto: false,
        think: false,
        search: false,
        browser,
        api,
        uploads: Vec::new(),
        scroll: 0,
        dir: std::env::current_dir().map_err(|e| e.to_string())?,
        status: String::new(),
        ask: None,
        results: Vec::new(),
        running: None,
        picked: None,
        saving: None,
        listed: String::new(),
        changes: Vec::new(),
        auto_ran: false,
        sound: Sound::default(),
        skills: Default::default(),
        tick: 0,
        quit: false,
    };
    // fetching the web list must not delay the first screen
    let listing = Request::Refresh {
        browser: app.browser.clone(),
    };
    let refresh = std::thread::spawn(|| daemon::call(listing));
    let mut terminal = start_terminal();
    let result = app.main_loop(&mut terminal, debug, refresh);
    stop_terminal();
    app.sound.hush();
    if let Some(recording) = app.sound.recording.take() {
        recording.cancel();
    }
    if let Some((_, _, mut command)) = app.running.take() {
        command.kill();
    }
    result
}

fn start_terminal() -> DefaultTerminal {
    let terminal = ratatui::init(); // restores itself after a panic
    let _ = execute!(io::stdout(), EnableBracketedPaste);
    terminal
}

fn stop_terminal() {
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    ratatui::restore();
}

impl App {
    fn main_loop(
        &mut self,
        terminal: &mut DefaultTerminal,
        debug: bool,
        refresh: std::thread::JoinHandle<io::Result<Reply>>,
    ) -> Result<(), String> {
        let mut refresh = Some(refresh);
        let mut polled = Instant::now() - Duration::from_secs(1);
        while !self.quit {
            if refresh.as_ref().is_some_and(|r| r.is_finished()) {
                match refresh.take().and_then(|r| r.join().ok()) {
                    Some(Ok(reply)) => self.status = reply.error.unwrap_or_default(),
                    _ => self.status = "could not fetch the chat list".into(),
                }
            }
            if polled.elapsed() >= Duration::from_millis(150) {
                polled = Instant::now();
                self.tick += 1;
                if self
                    .request(Request::State {
                        open: self.view.clone(),
                    })
                    .is_none()
                {
                    daemon::ensure(debug)?;
                }
                self.poll_command();
                self.poll_sound();
                self.next_question();
            }
            terminal.draw(|f| self.draw(f)).map_err(|e| e.to_string())?;
            if event::poll(Duration::from_millis(100)).map_err(|e| e.to_string())? {
                match event::read().map_err(|e| e.to_string())? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        if self.key(key) {
                            self.edit_system(terminal);
                        }
                    }
                    Event::Paste(text) => self.paste(&text),
                    _ => {}
                }
                polled = Instant::now() - Duration::from_secs(1);
            }
        }
        Ok(())
    }

    /// Sends a request and takes over the state that comes back.
    fn request(&mut self, request: Request) -> Option<Reply> {
        let is_state = matches!(request, Request::State { .. });
        let mut reply = daemon::call(request).ok()?;
        self.rows = std::mem::take(&mut reply.rows);
        if is_state {
            self.open = reply.open.take();
        }
        if let Some(error) = &reply.error {
            self.status = visible(error);
        }
        Some(reply)
    }

    fn resolve(&mut self, id: u64, note: String) {
        if let Some(chat) = self.view.clone() {
            self.request(Request::Resolve {
                chat: chat.clone(),
                id,
                note,
            });
            self.request(Request::State { open: Some(chat) });
        }
    }

    fn root(&self) -> PathBuf {
        let chat = self.open.as_ref().and_then(|c| c.dir.clone());
        chat.unwrap_or_else(|| self.dir.clone())
    }

    /// Rows in the order shown: pinned, needs input, working, completed.
    fn ordered(&self) -> Vec<(&'static str, &Row)> {
        let find = self.find.as_deref().unwrap_or_default().to_lowercase();
        let groups = ["Pinned", "Needs input", "Working", "Completed"];
        let group = |r: &Row| match (r.pinned, r.needs_input, r.working.is_some()) {
            (true, ..) => 0,
            (_, true, _) => 1,
            (_, _, true) => 2,
            _ => 3,
        };
        let mut rows: Vec<&Row> = self
            .rows
            .iter()
            .filter(|r| r.title.to_lowercase().contains(&find))
            .collect();
        rows.sort_by_key(|r| group(r));
        rows.into_iter().map(|r| (groups[group(r)], r)).collect()
    }

    fn selected_id(&self) -> Option<String> {
        self.ordered().get(self.selected).map(|(_, r)| r.id.clone())
    }

    fn open_chat(&mut self, id: Option<String>) {
        self.view = id;
        self.open = None;
        self.peek = false;
        self.ask = None;
        self.results.clear();
        self.picked = None;
        self.scroll = 0;
    }

    /// Puts the next pending action of the open chat in front of the user.
    fn next_question(&mut self) {
        if self.ask.is_some()
            || self.running.is_some()
            || !self.input.is_empty()
            || self.saving.is_some()
        {
            return;
        }
        let Some(chat) = self
            .open
            .as_ref()
            .filter(|c| c.work.is_none() && self.view.as_ref() == Some(&c.id))
        else {
            return;
        };
        let Some(Action { id, block }) = chat.actions.first().cloned() else {
            if !self.results.is_empty() {
                self.ask = Some((Ask::SendResults, Instant::now()));
            }
            return;
        };
        let ask = match &block {
            Block::Run { command } if self.auto && self.allows(command) => {
                return self.run_allowed(id, command.clone());
            }
            Block::Run { command } => Ask::Run(Some(id), command.clone()),
            Block::Read { path } => Ask::Read(id, path.clone()),
            Block::File { .. } | Block::Edit { .. } => match actions::plan(&self.root(), &block) {
                Ok(change) if change.needs_ask(self.auto) => Ask::Change(Some(id), change),
                Ok(change) => return self.write(Some(id), change),
                Err(why) => {
                    self.results
                        .push(format!("That change could not be applied: {why}"));
                    return self.resolve(id, visible(&why));
                }
            },
        };
        self.scroll = 0;
        self.ask = Some((ask, Instant::now()));
    }

    fn write(&mut self, id: Option<u64>, change: Change) {
        let root = self.root();
        let note = match change.write(&root) {
            Ok(()) => {
                let marked = self.change_allow(|list, dir| {
                    list.edited(dir);
                    Ok(())
                });
                // not remembered: auto mode could run the changed code unasked
                if !marked {
                    self.auto = false;
                }
                let note = change.summary();
                self.changes.push((root, change));
                note
            }
            Err(why) => {
                self.results
                    .push(format!("That change could not be applied: {why}"));
                why
            }
        };
        match id {
            Some(id) => self.resolve(id, visible(&note)),
            None => self.status = visible(&note),
        }
    }

    fn answer(&mut self, ask: Ask, yes: bool) {
        match ask {
            Ask::Change(id, change) => match (yes, id) {
                (true, _) => self.write(id, change),
                (false, Some(id)) => {
                    self.resolve(id, format!("Declined: change to {}", change.path))
                }
                _ => {}
            },
            Ask::Read(id, path) => {
                if !yes {
                    return self.resolve(id, format!("Declined: sending {}", visible(&path)));
                }
                let read =
                    actions::resolve(&self.root(), &path).and_then(|full| context::gather(&full));
                match read {
                    Ok((parts, _)) => {
                        let size: usize = parts.iter().map(|p| p.text.len()).sum();
                        let warn = if parts.iter().any(context::looks_secret) {
                            ", may hold secrets"
                        } else {
                            ""
                        };
                        self.results
                            .push(context::prompt(&parts, &format!("That is {path}.")));
                        self.resolve(id, format!("Read {} ({size} bytes{warn})", visible(&path)));
                    }
                    Err(why) => {
                        self.results.push(why.clone());
                        self.resolve(id, visible(&why));
                    }
                }
            }
            Ask::Run(id, command) => {
                if !yes {
                    if let Some(id) = id {
                        self.resolve(id, format!("Declined: {}", visible(&command)));
                    }
                    return;
                }
                self.change_allow(|list, dir| {
                    list.approved(dir);
                    Ok(())
                });
                self.auto_ran = false;
                match actions::start(&self.root(), &command, Some(&self.granted())) {
                    Ok(running) => self.running = Some((id, command, running)),
                    Err(why) => match id {
                        Some(id) => self.resolve(id, why),
                        None => self.status = why,
                    },
                }
            }
            Ask::SendResults => {
                let body = std::mem::take(&mut self.results).join("\n\n");
                if yes {
                    let shown = format!("(sent {} lines of results)", body.lines().count());
                    self.send_to(self.view.clone(), body, shown, Vec::new());
                }
            }
        }
    }

    fn read_aloud(&mut self, chat: String) {
        self.sound.hush();
        let stop = Arc::new(AtomicBool::new(false));
        let (api, flag) = (self.api.via(None), stop.clone());
        let thread = std::thread::spawn(move || voice::say(&api, &chat, &flag));
        self.sound.playing = Some((stop, thread));
    }

    /// `/mic` and Ctrl+R: starts recording, or stops it and writes it down.
    fn microphone(&mut self) {
        if let Some(recording) = self.sound.recording.take() {
            self.status = "writing it down…".into();
            self.sound.writing = Some(std::thread::spawn(move || recording.text()));
            return;
        }
        self.sound.hush(); // or it would hear itself
        match voice::Recording::start() {
            Ok(recording) => {
                self.sound.recording = Some(recording);
                self.status = "recording: Enter or Ctrl+R stops".into();
            }
            Err(why) => self.status = why,
        }
    }

    fn poll_sound(&mut self) {
        let sound = &mut self.sound;
        if sound.playing.as_ref().is_some_and(|p| p.1.is_finished())
            && let Some((_, thread)) = sound.playing.take()
            && let Ok(Err(why)) = thread.join()
        {
            self.status = why;
        }
        if sound.writing.as_ref().is_some_and(|w| w.is_finished())
            && let Some(thread) = sound.writing.take()
        {
            match thread.join() {
                // into the box, never sent unseen
                Ok(Ok(text)) => {
                    self.input += &text;
                    self.status = "check the text, Enter sends it".into();
                }
                Ok(Err(why)) => self.status = why,
                Err(_) => self.status = "the recording was lost".into(),
            }
        }
        let Some(chat) = self.open.as_ref().filter(|_| self.sound.aloud) else {
            return;
        };
        if chat.work.is_some() {
            self.sound.waiting = Some(chat.id.clone());
        } else if self.sound.waiting.as_ref() == Some(&chat.id) {
            let id = chat.id.clone();
            self.sound.waiting = None;
            self.read_aloud(id);
        }
    }

    fn voice_command(&mut self, typed: &str) {
        let mut words = typed.split_whitespace();
        match (words.next(), words.next()) {
            (Some("/mic"), _) => self.microphone(),
            (Some("/voice"), name) => {
                self.status = voice::choose(&self.api, name)
                    .unwrap_or_else(|why| why)
                    .replace('\n', " | ");
            }
            (_, Some("on")) => {
                self.sound.aloud = true;
                self.status = "new replies are read aloud".into();
            }
            (_, Some("off")) => {
                self.sound.aloud = false;
                self.sound.waiting = None;
                self.sound.hush();
                self.status = "replies are not read aloud".into();
            }
            (_, Some("stop")) => self.sound.hush(),
            _ => match self.view.clone() {
                Some(chat) => self.read_aloud(chat),
                None => self.status = "open a chat first".into(),
            },
        }
    }

    fn poll_command(&mut self) {
        let Some((_, _, running)) = self.running.as_mut() else {
            return;
        };
        let Some((output, status)) = running.poll() else {
            return;
        };
        let (id, command, _) = self.running.take().expect("just checked");
        let ran = if self.auto_ran { "Auto-ran" } else { "Ran" };
        let report = format!("{ran} `{command}` ({status}):\n```\n{output}\n```");
        let note = visible(&report);
        self.results.push(report);
        // no action has id 0: the output is only noted in the chat
        self.status = format!("command ended: {status}");
        self.resolve(id.unwrap_or(0), note);
    }

    fn send_to(
        &mut self,
        chat: Option<String>,
        prompt: String,
        shown: String,
        skills: Vec<String>,
    ) -> bool {
        let request = Request::Send {
            files: std::mem::take(&mut self.uploads),
            skills,
            chat,
            prompt,
            shown,
            dir: self.dir.clone(),
            think: self.think,
            search: self.search,
            browser: self.browser.clone(),
            plain: false,
        };
        match self.request(request) {
            Some(Reply {
                error: None, sent, ..
            }) => {
                if self.view.is_none() && !self.peek {
                    self.open_chat(sent);
                }
                true
            }
            _ => false,
        }
    }

    fn paste(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let lines = text.lines().count();
        if lines < 5 && text.len() < 500 {
            self.input += &text;
            return;
        }
        let tag = format!("[Pasted {lines} lines]");
        self.input += &tag;
        self.pastes.push((tag, text));
    }

    /// Enter on the message box. True asks for the editor.
    fn submit(&mut self) -> bool {
        let typed = self.input.trim().to_string();
        match typed.as_str() {
            "" => return false,
            // typing it is the yes; commands DeepSeek asks for still need one
            t if t.starts_with('!') => {
                self.run_typed(t[1..].trim());
                return false;
            }
            "/system" => {
                self.input.clear();
                return true;
            }
            t if t == "/skills" || t == "/skill" || t.starts_with("/skill ") => {
                self.pick_skills(t.split_whitespace().skip(1).collect());
            }
            t if t == "/allow" || t.starts_with("/allow ") => {
                self.allow_command(t["/allow".len()..].trim());
            }
            t if t == "/access" || t.starts_with("/access ") => {
                self.access_command(t["/access".len()..].trim());
            }
            t if matches!(
                t.split_whitespace().next(),
                Some("/say" | "/voice" | "/mic")
            ) =>
            {
                self.voice_command(t)
            }
            "/undo" => self.undo(),
            "/continue" => match self.view.clone() {
                Some(chat) => {
                    let browser = self.browser.clone();
                    self.request(Request::Continue { chat, browser });
                }
                None => self.status = "Open a chat first.".into(),
            },
            t if t == "/rename" || t.starts_with("/rename ") => {
                let title = t["/rename".len()..].trim().to_string();
                match self.view.clone() {
                    Some(chat) if !title.is_empty() => {
                        let browser = self.browser.clone();
                        self.request(Request::Rename {
                            chat,
                            title,
                            browser,
                        });
                    }
                    _ => self.status = "Open a chat, then /rename NEW TITLE".into(),
                }
            }
            "/delete" => {
                self.status = match &self.open {
                    Some(c) => format!(
                        "\"{}\" goes from DeepSeek for good. Type /delete yes",
                        c.title
                    ),
                    None => "Open a chat first.".into(),
                };
            }
            "/delete yes" => match self.view.clone() {
                Some(chat) => {
                    self.open_chat(None);
                    let browser = self.browser.clone();
                    self.request(Request::Delete { chat, browser });
                }
                None => self.status = "Open a chat first.".into(),
            },
            "/blocks" => {
                self.status = match &self.open {
                    Some(c) => format!("This chat: {} blocks read, {} broken.", c.blocks, c.bad),
                    None => "Open a chat first.".into(),
                };
            }
            "/system resend" => match self.view.clone() {
                Some(chat) => {
                    self.request(Request::ResendSystem { chat });
                    self.status = "The system prompt goes with your next message.".into();
                }
                None => self.status = "Open a chat first.".into(),
            },
            "/think" => {
                self.think = !self.think;
                self.status = format!("thinking {}", if self.think { "on" } else { "off" });
            }
            "/search" => {
                self.search = !self.search;
                self.status = format!("search {}", if self.search { "on" } else { "off" });
            }
            _ => {
                return {
                    self.send_typed(&typed);
                    false
                };
            }
        }
        self.input.clear();
        false
    }

    /// `/skill a b` picks skills for the next message; without names, lists them.
    fn pick_skills(&mut self, names: Vec<&str>) {
        let Ok(dir) = store::skills_dir() else {
            return;
        };
        let known = store::skills(&dir);
        if names.is_empty() {
            let sent = self.open.as_ref().map(|c| c.skills.clone());
            let list: Vec<String> = known
                .iter()
                .map(|n| match &sent {
                    Some(sent) if sent.contains(n) => format!("{n} (sent)"),
                    _ => n.clone(),
                })
                .collect();
            self.status = match list.is_empty() {
                true => visible(&format!(
                    "No skills. Add NAME.md files in {}",
                    dir.display()
                )),
                false => visible(&format!("Skills: {}", list.join(", "))),
            };
        } else if let Some(bad) = names.iter().find(|n| !known.iter().any(|k| k == *n)) {
            self.status = visible(&format!("No skill named {bad}."));
        } else {
            let names = names.iter().map(|n| n.to_string()).collect();
            self.skills = (self.view.clone(), names);
            self.status = format!(
                "Goes with your next message: {}",
                visible(&self.skills.1.join(", "))
            );
        }
    }

    /// What commands of this folder may use besides it.
    fn granted(&self) -> Vec<PathBuf> {
        let list = Allow::file().map(|f| Allow::load(&f));
        list.unwrap_or_default().granted(&self.root())
    }

    /// `/access`, `/access PATH`, `/access remove N`, for the chat's folder.
    fn access_command(&mut self, rest: &str) {
        if rest.is_empty() {
            let here: Vec<String> = self
                .granted()
                .iter()
                .enumerate()
                .map(|(i, p)| format!("{}. {}", i + 1, p.display()))
                .collect();
            self.status = match here.is_empty() {
                true => "Commands reach only this folder. /access PATH adds a place.".into(),
                false => visible(&format!("Commands also reach: {}", here.join("  "))),
            };
        } else if let Some(number) = rest.strip_prefix("remove ") {
            if self.change_allow(|list, dir| list.revoke(dir, number.trim())) {
                self.status = "Removed.".into();
            }
        } else if self.change_allow(|list, dir| list.grant(dir, rest).map(drop)) {
            self.status = visible(&format!("Commands may now use {rest}"));
        }
    }

    fn allows(&self, command: &str) -> bool {
        Allow::file().is_ok_and(|f| Allow::load(&f).runs(&self.root(), command))
    }

    fn run_allowed(&mut self, id: u64, command: String) {
        match actions::start(&self.root(), &command, Some(&self.granted())) {
            Ok(running) => {
                self.status = visible(&format!("auto-ran: {command}"));
                self.auto_ran = true;
                self.running = Some((Some(id), command, running));
            }
            Err(why) => self.resolve(id, why),
        }
    }

    /// Changes the saved allow list; false, with the reason shown, if it failed.
    fn change_allow(
        &mut self,
        change: impl FnOnce(&mut Allow, &Path) -> Result<(), String>,
    ) -> bool {
        let root = self.root();
        let done = Allow::file().and_then(|file| {
            let mut list = Allow::load(&file);
            change(&mut list, &root)?;
            list.save(&file)
        });
        match done {
            Ok(()) => true,
            Err(why) => {
                self.status = visible(&why);
                false
            }
        }
    }

    /// `/allow`, `/allow COMMAND`, `/allow remove N`, for the chat's folder.
    fn allow_command(&mut self, rest: &str) {
        if rest.is_empty() {
            let root = self.root();
            let list = Allow::file().map(|f| Allow::load(&f)).unwrap_or_default();
            let here: Vec<String> = list
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| e.dir == root)
                .map(|(i, e)| format!("{}. {}", i + 1, e.command))
                .collect();
            self.status = match here.is_empty() {
                true => "Nothing is allowed here. /allow COMMAND adds one.".into(),
                false => visible(&format!("Allowed here: {}", here.join("  "))),
            };
        } else if let Some(number) = rest.strip_prefix("remove ") {
            if self.change_allow(|list, _| list.remove(number.trim()).map(drop)) {
                self.status = "Removed.".into();
            }
        } else if self.change_allow(|list, dir| list.add(dir, rest)) {
            self.status = visible(&format!("Auto mode now runs without asking: {rest}"));
        }
    }

    fn undo(&mut self) {
        let Some((root, change)) = self.changes.pop() else {
            self.status = "Nothing to undo since ds agents started.".into();
            return;
        };
        self.status = match change.undo(&root) {
            Ok(()) => {
                // DeepSeek should hear that its change is gone
                self.results
                    .push(format!("The user undid your change to {}.", change.path));
                visible(&format!("Undone: {}", change.path))
            }
            Err(why) => visible(&why),
        };
    }

    fn run_typed(&mut self, command: &str) {
        if self.view.is_none() {
            self.status = "Open a chat to run !commands.".into();
        } else if self.running.is_some() {
            self.status = "A command is already running.".into();
        } else if self.pastes.iter().any(|(tag, _)| command.contains(tag)) {
            self.status = "Type the command: a long paste is not run.".into();
        } else if !command.is_empty() {
            match actions::start(&self.root(), command, None) {
                Ok(running) => {
                    self.auto_ran = false;
                    self.running = Some((None, command.into(), running));
                    self.input.clear();
                    self.status.clear();
                    self.scroll = 0;
                }
                Err(why) => self.status = why,
            }
        }
    }

    fn send_typed(&mut self, typed: &str) {
        let mut text = typed.to_string();
        for (tag, pasted) in &self.pastes {
            text = text.replacen(tag, pasted, 1);
        }
        let root = self.root();
        let mut parts = Vec::new();
        let mut uploads = Vec::new();
        for word in typed.split_whitespace() {
            let Some(path) = word
                .strip_prefix('@')
                .map(|p| root.join(p))
                .filter(|p| p.exists())
            else {
                continue;
            };
            if let Some(mime) = context::upload_type(&path) {
                uploads.push((path, mime));
                continue;
            }
            match context::gather(&path) {
                Ok((found, _)) => parts.extend(found),
                Err(why) => return self.status = visible(&why),
            }
        }
        if !(parts.is_empty() && uploads.is_empty()) && self.listed != typed {
            let list: Vec<String> = parts
                .iter()
                .map(|p| format!("{} ({} B)", p.name, p.text.len()))
                .chain(uploads.iter().map(|(p, _)| p.display().to_string()))
                .collect();
            let total: usize = parts.iter().map(|p| p.text.len()).sum();
            let warn = match parts.iter().any(context::looks_secret) {
                true => " ⚠ MAY HOLD SECRETS.",
                false => "",
            };
            self.status = visible(&format!(
                "Sending {total} B: {}.{warn} Enter again to send.",
                list.join(", ")
            ));
            self.listed = typed.into();
            return;
        }
        let chat = match (&self.view, self.peek) {
            (Some(id), _) => Some(id.clone()),
            (None, true) => self.selected_id(),
            (None, false) => None,
        };
        let skills = match self.skills.0 == self.view {
            true => self.skills.1.clone(),
            false => Vec::new(),
        };
        let above = match store::skills_dir()
            .map_err(|e| e.to_string())
            .and_then(|dir| store::skill_text(&dir, &skills))
        {
            Ok(above) => above,
            Err(why) => return self.status = visible(&why),
        };
        let prompt = above + &context::prompt(&parts, &text);
        self.uploads.clear();
        for (path, mime) in uploads {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let sent = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|bytes| {
                    let window = self.browser.as_deref().map(crate::window).transpose()?;
                    let api = self.api.via(window);
                    api.upload(&name, mime, &bytes).map_err(|e| e.to_string())
                });
            match sent {
                Ok(id) => self.uploads.push(id),
                Err(why) => return self.status = visible(&format!("{name}: {why}")),
            }
        }
        if self.send_to(chat, prompt, typed.into(), skills) {
            self.skills = Default::default();
            self.input.clear();
            self.pastes.clear();
            self.listed.clear();
            self.status.clear();
            self.scroll = 0;
        }
    }

    /// Returns true when the editor should open.
    fn key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && key.code == KeyCode::Char('c') {
            match self.running.as_mut() {
                Some((_, _, command)) => command.kill(),
                None => self.quit = true,
            }
            return false;
        }
        self.status.clear(); // any other key dismisses the last message
        match key.code {
            KeyCode::PageUp => {
                return {
                    self.scroll += 10;
                    false
                };
            }
            KeyCode::PageDown => {
                return {
                    self.scroll = self.scroll.saturating_sub(10);
                    false
                };
            }
            _ => {}
        }
        if self.ask.is_some() {
            self.key_ask(key);
            return false;
        }
        if self.help {
            self.help = false;
            return false;
        }
        match key.code {
            KeyCode::Char('o') if ctrl => self.expanded = !self.expanded,
            KeyCode::Char('r') if ctrl => self.microphone(),
            KeyCode::Char('f') if ctrl => {
                self.open_chat(None);
                self.find = Some(String::new());
                self.selected = 0;
            }
            KeyCode::Char('t') if ctrl => {
                if let Some(chat) = self.view.clone().or_else(|| self.selected_id()) {
                    let browser = self.browser.clone();
                    self.request(Request::Pin { chat, browser });
                }
            }
            KeyCode::Char('x') if ctrl => {
                if let Some(chat) = self.view.clone().or_else(|| self.selected_id()) {
                    self.request(Request::Stop { chat });
                }
            }
            KeyCode::Char(c @ '1'..='9') if alt => {
                let id = self
                    .ordered()
                    .get(c as usize - '1' as usize)
                    .map(|(_, r)| r.id.clone());
                if id.is_some() {
                    self.open_chat(id);
                }
            }
            KeyCode::BackTab => {
                self.auto = !self.auto;
                self.status = format!(
                    "auto mode {}",
                    if self.auto {
                        "on: new files are written without asking"
                    } else {
                        "off"
                    }
                );
            }
            KeyCode::Tab => self.tab(),
            KeyCode::Esc => {
                if self.saving.take().is_some() || self.picked.take().is_some() {
                } else if self.peek || self.find.is_some() {
                    self.peek = false;
                    self.find = None;
                } else if !self.input.is_empty() {
                    self.input.clear();
                    self.pastes.clear();
                } else if self.view.is_some() {
                    self.open_chat(None);
                } else {
                    self.quit = true;
                }
            }
            KeyCode::Backspace => match (&mut self.find, &mut self.saving) {
                (_, Some(path)) => drop(path.pop()),
                (Some(find), _) => drop(find.pop()),
                _ => match self.pastes.last() {
                    // a folded paste goes as a whole
                    Some((tag, _)) if self.input.ends_with(tag) => {
                        self.input.truncate(self.input.len() - tag.len());
                        self.pastes.pop();
                    }
                    _ => drop(self.input.pop()),
                },
            },
            KeyCode::Up if self.view.is_none() => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down if self.view.is_none() => {
                self.selected = (self.selected + 1).min(self.ordered().len().saturating_sub(1));
            }
            KeyCode::Up => self.scroll += 1,
            KeyCode::Down => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Left if self.input.is_empty() && self.view.is_some() => self.open_chat(None),
            KeyCode::Right if self.input.is_empty() && self.view.is_none() => {
                let id = self.selected_id();
                self.find = None;
                self.open_chat(id);
            }
            KeyCode::Enter if self.sound.recording.is_some() => self.microphone(),
            KeyCode::Enter => {
                if let Some(path) = self.saving.take() {
                    self.save_picked(path);
                } else if !self.input.trim().is_empty() {
                    return self.submit();
                } else if self.view.is_none() {
                    let id = self.selected_id();
                    self.find = None;
                    self.open_chat(id);
                }
            }
            KeyCode::Char(c) if !ctrl && !alt => self.typed(c),
            _ => {}
        }
        false
    }

    fn typed(&mut self, c: char) {
        if let Some(path) = &mut self.saving {
            return path.push(c);
        }
        if let Some(find) = &mut self.find {
            self.selected = 0;
            return find.push(c);
        }
        if self.input.is_empty() {
            match c {
                '?' => return self.help = true,
                ' ' if self.view.is_none() => return self.peek = !self.peek,
                's' if self.picked.is_some() => return self.saving = Some(String::new()),
                'r' if self.picked.is_some() => {
                    if let Some(code) = self.picked_code() {
                        self.ask = Some((Ask::Run(None, code.trim().into()), Instant::now()));
                    }
                    return;
                }
                'a' if self
                    .open
                    .as_ref()
                    .is_some_and(|c| c.broken && c.work.is_none()) =>
                {
                    let body = "Your last block was cut off or malformed. Send it again, complete.";
                    self.send_to(
                        self.view.clone(),
                        body.into(),
                        "(asked for the block again)".into(),
                        Vec::new(),
                    );
                    return;
                }
                _ => {}
            }
        }
        self.picked = None;
        self.input.push(c);
    }

    fn key_ask(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Left {
            return self.open_chat(None); // decide later: it stays pending
        }
        if self
            .ask
            .as_ref()
            .is_some_and(|(_, since)| since.elapsed() < SETTLE)
        {
            return;
        }
        // `a`: run it, and let auto mode run it from now on
        if let (KeyCode::Char('a'), Some((Ask::Run(Some(_), command), _))) = (key.code, &self.ask)
            && key.modifiers.is_empty()
        {
            let command = command.clone();
            if !self.change_allow(|list, dir| list.add(dir, &command)) {
                return; // the question stays
            }
            if let Some((ask, _)) = self.ask.take() {
                self.answer(ask, true);
            }
            return;
        }
        if let (KeyCode::Char('g'), Some((Ask::Run(_, command), _))) = (key.code, &self.ask)
            && key.modifiers.is_empty()
        {
            let places = sandbox::outside(command, &self.root(), &self.granted());
            if places.is_empty() {
                return;
            }
            let given = self.change_allow(|list, dir| {
                places
                    .iter()
                    .try_for_each(|p| list.grant(dir, &p.display().to_string()).map(drop))
            });
            if given && let Some((ask, _)) = self.ask.take() {
                self.answer(ask, true);
            }
            return;
        }
        let yes = match key.code {
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if actions::is_yes(c) {
                    true
                } else if c.eq_ignore_ascii_case(&'n') {
                    false
                } else {
                    return;
                }
            }
            KeyCode::Enter | KeyCode::Esc => false,
            _ => return,
        };
        if let Some((ask, _)) = self.ask.take() {
            self.answer(ask, yes);
        }
    }

    fn tab(&mut self) {
        let word = self
            .input
            .rsplit(char::is_whitespace)
            .next()
            .unwrap_or_default();
        if let Some(path) = word.strip_prefix('@') {
            if let Some(done) = complete(&self.root(), path) {
                self.input.truncate(self.input.len() - path.len());
                self.input += &done;
            }
        } else if self.input.starts_with("/skill ") {
            if let Ok(dir) = store::skills_dir()
                && let Some(done) = complete(&dir, word)
            {
                self.input.truncate(self.input.len() - word.len());
                self.input += done.trim_end_matches(".md");
            }
        } else if self.input.is_empty() {
            let count = self.open.as_ref().map_or(0, |c| code_blocks(c).len());
            // newest first, then older ones
            self.picked = (count > 0).then(|| match self.picked {
                Some(i) if i > 0 => i - 1,
                _ => count - 1,
            });
        }
    }

    fn picked_code(&self) -> Option<String> {
        code_blocks(self.open.as_ref()?)
            .into_iter()
            .nth(self.picked?)
    }

    fn save_picked(&mut self, path: String) {
        let Some(content) = self.picked_code() else {
            return;
        };
        match actions::plan(&self.root(), &Block::File { path, content }) {
            Ok(change) => {
                // saving was asked for by name: still show it before writing
                self.ask = Some((Ask::Change(None, change), Instant::now()));
                self.picked = None;
            }
            Err(why) => self.status = visible(&why),
        }
    }

    fn edit_system(&mut self, terminal: &mut DefaultTerminal) {
        let Ok(path) = store::dir().map(|d| d.join("system.md")) else {
            return;
        };
        let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR"));
        let editor =
            editor.unwrap_or_else(|_| if cfg!(windows) { "notepad" } else { "nano" }.into());
        stop_terminal();
        let mut words = editor.split_whitespace();
        let program = words.next().unwrap_or("nano");
        let ran = std::process::Command::new(program)
            .args(words)
            .arg(&path)
            .status();
        *terminal = start_terminal();
        let _ = terminal.clear();
        self.status = match ran {
            Ok(_) => {
                "Saved prompt is used in new chats; /system resend adds it to this one.".into()
            }
            Err(e) => format!("could not start {program}: {e}"),
        };
    }

    fn draw(&self, f: &mut Frame) {
        let question = self.question_lines(f.area().width as usize);
        let bottom = match question.len() {
            0 => 3,
            n => (n as u16).min(f.area().height.saturating_sub(6)).max(3),
        };
        let [head, body, box_, hints] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(bottom),
            Constraint::Length(1),
        ])
        .areas(f.area());
        let width = body.width as usize;
        let dim = Style::new().add_modifier(Modifier::DIM);

        let title = match (&self.view, &self.open) {
            (Some(_), Some(chat)) => format!("ds · {}", visible(&chat.title)),
            _ => {
                let need = self.rows.iter().filter(|r| r.needs_input).count();
                let working = self.rows.iter().filter(|r| r.working.is_some()).count();
                let done = self.rows.len() - need - working;
                format!("ds · {need} need input · {working} working · {done} completed")
            }
        };
        f.render_widget(
            Line::styled(title, Style::new().add_modifier(Modifier::BOLD)),
            head,
        );

        if self.view.is_some() {
            let lines = self.chat_lines(width);
            let height = body.height as usize;
            let top = lines.len().saturating_sub(height);
            let start = top.saturating_sub(self.scroll);
            f.render_widget(Paragraph::new(lines[start..].to_vec()), body);
        } else {
            let (lines, at) = self.list_lines(width);
            let skip = at.saturating_sub((body.height as usize).saturating_sub(3));
            f.render_widget(
                Paragraph::new(lines[skip.min(lines.len())..].to_vec()),
                body,
            );
        }

        if question.is_empty() {
            let (label, text) = match (&self.saving, &self.find) {
                (Some(path), _) => ("save as", path.as_str()),
                (_, Some(find)) => ("find", find.as_str()),
                _ if self.peek => ("reply", self.input.as_str()),
                _ if self.view.is_some() => ("message", self.input.as_str()),
                _ => ("new chat", self.input.as_str()),
            };
            // keep the end of a long line in sight
            let room = (box_.width as usize).saturating_sub(3);
            let text = visible(text).replace('\n', "⏎");
            let skip = text.chars().count().saturating_sub(room);
            let shown: String = text.chars().skip(skip).collect();
            let frame = Frame_::new().borders(Borders::ALL).title(label);
            f.render_widget(Paragraph::new(format!("{shown}▏")).block(frame), box_);
        } else {
            f.render_widget(Paragraph::new(question), box_);
        }

        let hint = match (&self.running, self.status.is_empty()) {
            (Some((_, _, c)), _) => format!(
                "{} Running… {}s · Ctrl+C stops it",
                self.spinner(),
                c.seconds()
            ),
            (_, false) => self.status.clone(),
            _ => format!(
                "? help · Enter open · ← back · Esc close{}{}{}",
                if self.auto { " · AUTO" } else { "" },
                if self.think { " · think" } else { "" },
                if self.search { " · search" } else { "" },
            ),
        };
        f.render_widget(Line::styled(hint, dim), hints);

        if self.help {
            let area = f.area();
            f.render_widget(Clear, area);
            let frame = Frame_::new()
                .borders(Borders::ALL)
                .title(" help · any key closes ");
            let inside = frame.inner(area);
            f.render_widget(frame, area);
            if inside.width >= COLUMN * 2 {
                let [left, right] =
                    Layout::horizontal([Constraint::Length(COLUMN), Constraint::Min(COLUMN)])
                        .areas(inside);
                f.render_widget(Paragraph::new(help_lines(KEYS)), left);
                f.render_widget(Paragraph::new(help_lines(COMMANDS)), right);
            } else {
                // ponytail: a narrow and short window cuts the end off; scroll if that bites
                let mut lines = help_lines(KEYS);
                lines.push(Line::default());
                lines.extend(help_lines(COMMANDS));
                f.render_widget(Paragraph::new(lines), inside);
            }
        }
    }

    fn spinner(&self) -> &'static str {
        SPINNER[self.tick % SPINNER.len()]
    }

    /// The question and what it is about; empty when nothing is asked.
    fn question_lines(&self, width: usize) -> Vec<Line<'static>> {
        let Some((ask, _)) = &self.ask else {
            return Vec::new();
        };
        let (detail, question) = match ask {
            Ask::Change(_, change) => (
                change.preview(),
                format!("Write {}? [y/N]", visible(&change.path)),
            ),
            Ask::Read(_, path) => (
                String::new(),
                format!("Send {} to DeepSeek? [y/N]", visible(path)),
            ),
            Ask::Run(id, command) => {
                let always = id.is_some() && actions::dangers(command).is_empty();
                let mut keys = String::from("y/N");
                if always {
                    keys += "/a=always";
                }
                if sandbox::ENFORCED
                    && !sandbox::outside(command, &self.root(), &self.granted()).is_empty()
                {
                    keys += "/g=give access";
                }
                (command.clone(), format!("Run? [{keys}]"))
            }
            Ask::SendResults => (
                self.results.join("\n\n"),
                "Send this to DeepSeek? [y/N]".to_string(),
            ),
        };
        // the whole text can be read: PageUp and PageDown move through it
        let all: Vec<String> = visible(&detail)
            .lines()
            .flat_map(|l| wrap(l, width))
            .collect();
        let room = 12;
        let start = self.scroll.min(all.len().saturating_sub(room));
        let start = match ask {
            Ask::Run(..) | Ask::Change(..) => start,
            _ => 0,
        };
        let mut out: Vec<Line> = all
            .iter()
            .skip(start)
            .take(room)
            .map(|l| {
                let color = match l.chars().next() {
                    Some('+') => Color::Green,
                    Some('-') => Color::Red,
                    _ => Color::Reset,
                };
                Line::styled(l.clone(), Style::new().fg(color))
            })
            .collect();
        if all.len() > room {
            out.push(Line::raw(format!(
                "… {} lines in all, PageUp/PageDown to read them",
                all.len()
            )));
        }
        if let Ask::Run(_, command) = ask {
            let root = self.root();
            let warn = |text: String| Line::styled(text, Style::new().fg(Color::Yellow));
            if !sandbox::ENFORCED {
                out.push(warn("⚠ This system cannot limit it to the folder.".into()));
            } else {
                for place in sandbox::outside(command, &root, &self.granted()) {
                    let place = visible(&place.display().to_string());
                    out.push(warn(format!("⚠ outside this folder, blocked: {place}")));
                }
                let own = store::dir().and_then(|d| d.canonicalize());
                if own.is_ok_and(|own| root.canonicalize().is_ok_and(|r| own.starts_with(r))) {
                    out.push(warn("⚠ This folder holds your ds login.".into()));
                }
            }
            let dangers = actions::dangers(command);
            if !dangers.is_empty() {
                out.push(Line::styled(
                    format!("⚠ DANGER: {}", dangers.join(", ")),
                    Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
                ));
            }
        }
        let warn = Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD);
        out.push(Line::styled(question, warn));
        out
    }

    /// The list, and the line the selection is on.
    fn list_lines(&self, width: usize) -> (Vec<Line<'static>>, usize) {
        let (mut lines, mut at, mut last) = (Vec::new(), 0, "");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        for (i, (group, row)) in self.ordered().into_iter().enumerate() {
            if group != last {
                lines.push(Line::styled(
                    group,
                    Style::new().add_modifier(Modifier::BOLD),
                ));
                last = group;
            }
            let (icon, color) = match (&row.working, row.needs_input) {
                (Some(_), _) => (self.spinner(), Color::Cyan),
                (None, true) => ("✻", Color::Yellow),
                _ => ("✔", Color::Green),
            };
            let summary = match &row.working {
                Some(w) => format!("{} {}s", w.step, now.saturating_sub(w.since)),
                None => row.summary.clone(),
            };
            let age = age(now.saturating_sub(row.updated as u64));
            let title = cut(&visible(&row.title), width / 3);
            let room = width.saturating_sub(title.chars().count() + age.len() + 8);
            let summary = cut(&visible(&summary).replace('\n', " "), room);
            let gap = " ".repeat(room.saturating_sub(summary.chars().count()));
            let mut style = Style::new();
            if i == self.selected {
                style = style.add_modifier(Modifier::REVERSED);
                at = lines.len();
            }
            lines.push(Line::from(vec![
                Span::styled(format!(" {icon} "), Style::new().fg(color)),
                Span::styled(format!("{title}  "), style),
                Span::styled(
                    format!("{summary}{gap}  {age}"),
                    style.add_modifier(Modifier::DIM),
                ),
            ]));
            if self.peek && i == self.selected {
                let peek = if row.summary.is_empty() {
                    "(nothing to show)"
                } else {
                    &row.summary
                };
                for l in wrap(&visible(peek), width.saturating_sub(6)) {
                    lines.push(Line::raw(format!("     │ {l}")));
                }
            }
        }
        if lines.is_empty() {
            lines.push(Line::raw("No chats yet. Type a message and press Enter."));
        }
        (lines, at)
    }

    fn chat_lines(&self, width: usize) -> Vec<Line<'static>> {
        let mut out = Vec::new();
        let Some(chat) = &self.open else { return out };
        let dim = Style::new().add_modifier(Modifier::DIM);
        if !chat.ours {
            out.push(Line::raw("The history of this chat is not loaded."));
        }
        let folded = |text: &str| -> String {
            let n = text.lines().count();
            if self.expanded || n <= FOLD {
                return text.into();
            }
            let head: Vec<&str> = text.lines().take(3).collect();
            format!("{}\n… {} more lines (Ctrl+O)", head.join("\n"), n - 3)
        };
        let mut block = 0;
        for m in &chat.messages {
            out.push(Line::raw(""));
            match m.who {
                Who::You => {
                    let style = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
                    for l in folded(&visible(&m.text))
                        .lines()
                        .flat_map(|l| wrap(l, width.saturating_sub(2)))
                    {
                        out.push(Line::styled(format!("> {l}"), style));
                    }
                }
                Who::Note => {
                    for l in folded(&visible(&m.text))
                        .lines()
                        .flat_map(|l| wrap(l, width))
                    {
                        out.push(Line::styled(l, dim.fg(Color::Yellow)));
                    }
                }
                Who::Reply => {
                    if !m.think.is_empty() {
                        match self.expanded {
                            true => out.extend(
                                m.think
                                    .lines()
                                    .flat_map(|l| wrap(l, width))
                                    .map(|l| Line::styled(l, dim)),
                            ),
                            false => out.push(Line::styled(
                                format!("▸ Thinking ({} lines, Ctrl+O)", m.think.lines().count()),
                                dim,
                            )),
                        }
                    }
                    let text = match self.expanded {
                        true => m.text.clone(),
                        false => blocks::fold(&m.text, &chat.code),
                    };
                    markdown(&visible(&text), width, &mut block, self.picked, &mut out);
                }
            }
        }
        if let Some(work) = &chat.work {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let line = format!(
                "{} {} {}s",
                self.spinner(),
                work.step,
                now.saturating_sub(work.since)
            );
            out.push(Line::styled(line, Style::new().fg(Color::Cyan)));
        } else if self.ask.is_some() {
            out.push(Line::styled(
                format!("{} Waiting for your approval", self.spinner()),
                Style::new().fg(Color::Yellow),
            ));
        }
        out
    }
}

/// Headings, code fences, `code` and **bold**.
// ponytail: line by line; a style cut by wrapping is lost.
fn markdown(
    text: &str,
    width: usize,
    block: &mut usize,
    picked: Option<usize>,
    out: &mut Vec<Line<'static>>,
) {
    let mut fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fence = !fence;
            if !fence {
                *block += 1;
            }
            out.push(Line::styled(
                "───",
                Style::new().add_modifier(Modifier::DIM),
            ));
            continue;
        }
        for piece in wrap(line, width) {
            if fence {
                let mut style = Style::new().fg(Color::Green);
                if picked == Some(*block) {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                out.push(Line::styled(piece, style));
            } else if line.starts_with('#') {
                out.push(Line::styled(
                    piece,
                    Style::new().add_modifier(Modifier::BOLD),
                ));
            } else {
                let mut spans = Vec::new();
                for (i, part) in piece.split('`').enumerate() {
                    if i % 2 == 1 {
                        spans.push(Span::styled(
                            part.to_string(),
                            Style::new().fg(Color::Magenta),
                        ));
                        continue;
                    }
                    for (j, part) in part.split("**").enumerate() {
                        let style = match j % 2 {
                            1 => Style::new().add_modifier(Modifier::BOLD),
                            _ => Style::new(),
                        };
                        spans.push(Span::styled(part.to_string(), style));
                    }
                }
                out.push(Line::from(spans));
            }
        }
    }
}

/// The ordinary code blocks of a chat's replies, oldest first.
fn code_blocks(chat: &Chat) -> Vec<String> {
    let mut found = Vec::new();
    for m in chat.messages.iter().filter(|m| m.who == Who::Reply) {
        let mut open: Option<String> = None;
        for line in blocks::fold(&m.text, &chat.code).lines() {
            match (line.trim_start().starts_with("```"), open.as_mut()) {
                (true, None) => open = Some(String::new()),
                (true, Some(_)) => found.extend(open.take()),
                (false, Some(code)) => *code += &format!("{line}\n"),
                (false, None) => {}
            }
        }
    }
    found
}

/// Completes the path after `@` as far as all matches agree.
fn complete(root: &Path, typed: &str) -> Option<String> {
    let (dir, start) = match typed.rfind('/') {
        Some(i) => typed.split_at(i + 1),
        None => ("", typed),
    };
    let mut names: Vec<String> = std::fs::read_dir(root.join(dir))
        .ok()?
        .filter_map(|e| {
            let e = e.ok()?;
            let name = e.file_name().into_string().ok()?;
            let end = if e.file_type().ok()?.is_dir() {
                "/"
            } else {
                ""
            };
            name.starts_with(start).then(|| name + end)
        })
        .collect();
    names.sort();
    let first = names.first()?;
    let common = names.iter().fold(first.len(), |n, name| {
        first[..n]
            .char_indices()
            .zip(name.chars())
            .take_while(|((_, a), b)| a == b)
            .last()
            .map_or(0, |((i, c), _)| i + c.len_utf8())
    });
    Some(format!("{dir}{}", &first[..common]))
}

fn wrap(line: &str, width: usize) -> Vec<String> {
    let width = width.max(10);
    let mut out = Vec::new();
    let mut rest: Vec<char> = line.replace('\t', "    ").chars().collect();
    while rest.len() > width {
        let cut = rest[..width]
            .iter()
            .rposition(|c| *c == ' ')
            .filter(|i| *i > width / 2)
            .map_or(width, |i| i + 1);
        out.push(rest.drain(..cut).collect());
    }
    out.push(rest.into_iter().collect());
    out
}

fn cut(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.into();
    }
    text.chars()
        .take(width.saturating_sub(1))
        .chain(['…'])
        .collect()
}

fn age(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_fits_two_columns_of_a_small_terminal() {
        for text in [KEYS, COMMANDS] {
            assert!(text.lines().count() <= 22);
            assert!(text.lines().all(|l| l.chars().count() <= COLUMN.into()));
        }
    }

    #[test]
    fn helpers() {
        assert_eq!(wrap("aaaa bbbb cccc", 10), ["aaaa bbbb ", "cccc"]);
        assert_eq!(cut("abcdef", 4), "abc…");
        assert_eq!(age(7200), "2h");
        assert_eq!(
            complete(Path::new(env!("CARGO_MANIFEST_DIR")), "Carg").as_deref(),
            Some("Cargo.")
        );
    }
}
