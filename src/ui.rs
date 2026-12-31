//! The `ds agents` screen. It shows what the background process holds and is
//! the only place where anything a reply asks for gets approved.

use std::collections::HashMap;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use ratatui::layout::{Alignment, Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block as Frame_, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};
use ratatui::{DefaultTerminal, Frame};

use crate::actions::{self, Change, Running, readable, visible};
use crate::allow::Allow;
use crate::blocks::{self, Block};
use crate::daemon::{self, Action, Chat, Reply, Request, Row, Who};
use crate::net::Client;
use crate::sandbox;
use crate::speech::{self, Language};
use crate::voice;
use crate::{bar, context, export, store};

const SPINNER: [&str; 6] = ["·", "✢", "✳", "✶", "✻", "✽"];
/// Longer messages are folded until Ctrl+O.
const FOLD: usize = 20;
/// The second Ctrl+X deletes if it comes this soon.
const TWICE: Duration = Duration::from_secs(3);
/// How long a deleted chat can be brought back.
const UNDO: Duration = Duration::from_secs(5);
/// Chats side by side, at most, and the columns each needs.
const PANES: usize = 4;
const NARROW: u16 = 30;
/// Ctrl+X repeats faster than this while it is held down.
const HELD: Duration = Duration::from_millis(700);
/// The message box grows up to this many lines.
const BOX: usize = 6;
/// The microphone's level, silent to loud.
const METER: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
/// Keys pressed sooner than this after a question appears are not answers to it.
const SETTLE: Duration = Duration::from_millis(400);

/// The two columns of `?`. A line that does not start with a space is a heading.
const KEYS: &str = "\
Chats
  ↑ ↓ PgUp PgDn move (Home, End: the ends)
  Alt+1..9      jump to one
  Enter →       open
  ← Esc         back, close
  Space         peek and reply
  Ctrl+F        find in titles and messages
  Ctrl+N        new chat
  Ctrl+T        pin or unpin
  F2            rename
  Ctrl+X        stop its reply
  Ctrl+X twice  delete it
  Ctrl+Z        bring it back (5 seconds)
  Ctrl+E        save as Markdown

Speak
  Ctrl+R        speak; again to stop
  Ctrl+L        languages you speak
  Ctrl+P        hear the reply, or hush

Side by side
  Ctrl+K        open the chosen one beside
  Shift+← →     switch (also Ctrl or Alt)
  Ctrl+Q        close this one
  drag the line resize; click twice: equal
  Alt+Shift+← → resize (or Ctrl+Shift)

In a chat
  ↑ ↓ wheel     scroll (PgUp PgDn: a page)
  Home End      oldest, newest
  Alt+↑ Alt+↓   from message to message
  Enter, click  fold or open that message
  Ctrl+O        open or fold everything
  Ctrl+F        find here; twice: in all
  Ctrl+Y        copy the reply
  Tab           pick a code block:
                c copy, s save, r run
  Shift+drag    select text by mouse
  Ctrl+G        rest of a stopped reply
  a             re-ask a broken block
  Ctrl+C        stop command, or quit

Write
  text Enter    new chat (in the list)
  Alt+Enter     new line
  ← → Home End  move in the text
  Ctrl+W        delete a word
  Ctrl+U        delete to the start
  @path         attach
  Tab ↑ ↓       complete /commands, @paths
  !command      run it yourself
  Ctrl+D        DeepThink
  Ctrl+S        web search
  Shift+Tab     auto mode";

const COMMANDS: &str = "\
This chat
  /continue         rest of a stopped reply
  /export [F.md]    save it as Markdown
  /rename TITLE     rename it
  /delete           delete it (Ctrl+Z: undo)
  /undo             take back a file change
  /blocks           count broken blocks

Sending
  /think  /search   DeepThink, web search
  /skills           list your skills
  /skill NAME...    send with next message
  /system [resend]  the system prompt
  /say [on|off|stop] hear the replies
  /voice [NAME]     list or pick a voice
  /speech [LANG...] languages you speak
  /speech remove L  delete its model

What commands may do
  /access [PATH]    places outside folder
  /access remove N
  /allow [COMMAND]  unasked in auto mode
  /allow remove N";

/// What the list above the box offers after `/`. A name that ends with a space
/// takes more words.
const OFFERED: &[(&str, &str)] = &[
    ("/continue", "rest of a stopped reply"),
    ("/rename ", "rename this chat"),
    ("/export ", "save this chat as Markdown"),
    ("/delete", "delete this chat (Ctrl+Z brings it back)"),
    ("/undo", "take back a file change"),
    ("/blocks", "count broken blocks"),
    ("/think", "DeepThink on or off"),
    ("/search", "web search on or off"),
    ("/skills", "list your skills"),
    ("/skill ", "send skills with the next message"),
    ("/system ", "edit the system prompt, or resend it"),
    ("/mic", "speak"),
    ("/say ", "hear the latest reply, or every new one"),
    ("/voice ", "list or pick the voice you hear"),
    ("/speech ", "languages you speak"),
    ("/access ", "places commands may use"),
    ("/allow ", "commands that run unasked in auto mode"),
];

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

/// A thread that ends with a line to show, or what went wrong.
type Written = JoinHandle<Result<String, String>>;
type Playing = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// Speaking and being spoken to.
#[derive(Default)]
struct Sound {
    /// A reply being read aloud: how to stop it, and its end.
    playing: Option<Playing>,
    recording: Option<voice::Recording>,
    /// A recording being turned into text.
    writing: Option<Written>,
    /// Languages being downloaded: the percentage, and the end.
    setup: Option<(Arc<AtomicU64>, Written)>,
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

/// Picking the languages to speak (Ctrl+L).
struct Languages {
    find: String,
    at: usize,
    picked: Vec<&'static Language>,
    /// All of them, the downloaded first; the order stays while this is open.
    all: Vec<&'static Language>,
    /// The one a second Ctrl+X removes.
    cut: Option<(&'static Language, Instant)>,
    note: String,
}

impl Languages {
    fn shown(&self) -> Vec<&'static Language> {
        let find = self.find.to_lowercase();
        self.all
            .iter()
            .copied()
            .filter(|l| l.code.starts_with(&find) || l.name.to_lowercase().contains(&find))
            .collect()
    }
}

/// A deleted chat that DeepSeek has not been told about, or is being told.
struct Gone {
    id: String,
    title: String,
    since: Instant,
    telling: Option<JoinHandle<io::Result<Reply>>>,
}

/// What an upload ends with: the ids, the prompt, and a remark.
type Sent = (Vec<String>, String, String);

/// A message whose files are still going up.
struct Sending {
    percent: Arc<AtomicU64>,
    name: Arc<Mutex<String>>,
    job: JoinHandle<Result<Sent, String>>,
    chat: Option<String>,
    typed: String,
    pastes: Vec<(String, String)>,
    skills: Vec<String>,
}

/// What a mouse click does.
#[derive(Clone)]
enum Click {
    Open(String),
    Copy(String),
    /// A message, or only its thinking.
    Fold(usize, bool),
    Newest,
}

/// Where drawing should bring the chat.
enum Aim {
    Message(usize),
    Match,
}

/// A chat as lines.
#[derive(Default)]
struct Page {
    lines: Vec<Line<'static>>,
    /// Line, first column, width.
    clicks: Vec<(usize, usize, usize, Click)>,
    /// The first line of each message.
    starts: Vec<usize>,
}

impl Page {
    fn button(&mut self, text: &str, click: Click) {
        let at = self.lines.len() - 1;
        let line = &mut self.lines[at];
        line.push_span("  ");
        let style = Style::new()
            .fg(Color::Cyan)
            .add_modifier(Modifier::REVERSED);
        let start = line.width();
        line.push_span(Span::styled(format!(" {text} "), style));
        let wide = line.width() - start;
        self.clicks.push((at, start, wide, click));
    }
}

/// One of the chats side by side, while another one has the keys. `App` holds
/// the same fields for the one that has them; `App::go` swaps them.
#[derive(Default)]
struct Pane {
    /// The selected chat: its row may have moved since.
    chosen: Option<String>,
    open: Option<Chat>,
    view: Option<String>,
    selected: usize,
    input: String,
    after: String,
    pastes: Vec<(String, String)>,
    peek: bool,
    find: Option<String>,
    offer: (String, usize),
    expanded: bool,
    sending: Option<Sending>,
    found: Vec<(String, String)>,
    hit: (usize, usize),
    aim: Option<Aim>,
    focus: Option<usize>,
    folds: HashMap<(usize, bool), bool>,
    tall: usize,
    page: usize,
    clicks: Vec<(Rect, Click)>,
    bar: Option<Rect>,
    scroll: usize,
    ask: Option<(Ask, Instant)>,
    results: Vec<String>,
    running: Option<(Option<u64>, String, Running)>,
    picked: Option<usize>,
    saving: Option<String>,
    listed: String,
    auto_ran: bool,
    skills: (Option<String>, Vec<String>),
}

struct App {
    /// Left to right; the one at `at` is empty, its fields are below.
    panes: Vec<Pane>,
    at: usize,
    /// Where each was drawn; empty if it did not fit.
    areas: Vec<Rect>,
    wide: u16,
    /// Their widths, as shares of the window; none while all are equal.
    shares: Vec<u16>,
    /// The line between two panes that is being dragged: the pane left of it.
    drag: Option<usize>,
    /// When which line was last clicked: twice makes all equal.
    grabbed: Option<(usize, Instant)>,
    rows: Vec<Row>,
    open: Option<Chat>,
    view: Option<String>,
    selected: usize,
    /// The text before the cursor, and the text after it.
    input: String,
    after: String,
    pastes: Vec<(String, String)>,
    peek: bool,
    find: Option<String>,
    /// The text the list of completions was moved in, and the row it is on.
    offer: (String, usize),
    /// How far `?` is scrolled, while it is open.
    help: Option<usize>,
    languages: Option<Languages>,
    /// The chat a second Ctrl+X deletes, or None just after that; and when.
    cut: Option<(Option<String>, Instant)>,
    expanded: bool,
    auto: bool,
    think: bool,
    search: bool,
    browser: Option<String>,
    api: Client,
    sending: Option<Sending>,
    gone: Vec<Gone>,
    /// Chats whose messages hold what is searched for, each with a line.
    found: Vec<(String, String)>,
    /// The match shown, counted from the newest, and how many there are.
    hit: (usize, usize),
    aim: Option<Aim>,
    /// The message Alt+↑ and Alt+↓ are on.
    focus: Option<usize>,
    /// Messages (or their thinking) folded or opened by hand.
    folds: HashMap<(usize, bool), bool>,
    /// The chat's lines when last drawn, and how many fit.
    tall: usize,
    page: usize,
    clicks: Vec<(Rect, Click)>,
    bar: Option<Rect>,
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
        panes: vec![Pane::default()],
        at: 0,
        areas: Vec::new(),
        wide: 0,
        shares: Vec::new(),
        drag: None,
        grabbed: None,
        rows: Vec::new(),
        open: None,
        view: None,
        selected: 0,
        input: String::new(),
        after: String::new(),
        pastes: Vec::new(),
        peek: false,
        find: None,
        offer: Default::default(),
        help: None,
        languages: None,
        cut: None,
        expanded: false,
        auto: false,
        think: false,
        search: false,
        browser,
        api,
        sending: None,
        gone: Vec::new(),
        found: Vec::new(),
        hit: (0, 0),
        aim: None,
        focus: None,
        folds: HashMap::new(),
        tall: 0,
        page: 10,
        clicks: Vec::new(),
        bar: None,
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
    app.each(|app| {
        if let Some((_, _, mut command)) = app.running.take() {
            command.kill();
        }
    });
    app.finish_deletes();
    result
}

fn start_terminal() -> DefaultTerminal {
    let terminal = ratatui::init(); // restores itself after a panic
    let _ = execute!(io::stdout(), EnableBracketedPaste, EnableMouseCapture);
    terminal
}

fn stop_terminal() {
    let _ = execute!(io::stdout(), DisableMouseCapture, DisableBracketedPaste);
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
                self.poll_deletes(); // before the rows are asked for again
                let mut answered = true;
                self.each(|app| {
                    let open = app.view.clone();
                    answered &= app.request(Request::State { open }).is_some();
                    app.poll_command();
                    app.poll_sending();
                    app.next_question();
                });
                if !answered {
                    daemon::ensure(debug)?;
                }
                self.poll_sound();
                if matches!(&self.cut, Some((Some(_), since)) if since.elapsed() >= TWICE) {
                    self.cut = None;
                    self.status.clear();
                }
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
                    Event::Mouse(mouse) => {
                        self.mouse(mouse);
                        continue; // it moves too often to ask for the state each time
                    }
                    _ => {}
                }
                polled = Instant::now() - Duration::from_secs(1);
            }
        }
        Ok(())
    }

    /// Exchanges the fields of `App` that belong to a pane with those kept at `at`.
    fn swap(&mut self) {
        macro_rules! swap {
            ($($field:ident)*) => {
                $(std::mem::swap(&mut self.$field, &mut self.panes[self.at].$field);)*
            };
        }
        swap!(open view selected input after pastes peek find offer expanded sending found hit
            aim focus folds tall page clicks bar scroll ask results running picked saving listed
            auto_ran skills);
    }

    /// Works on another pane from here on.
    fn go(&mut self, to: usize) {
        if to == self.at {
            return;
        }
        let chosen = self.selected_id();
        self.swap();
        self.panes[self.at].chosen = chosen;
        self.at = to;
        self.swap();
        let chosen = self.panes[to].chosen.take();
        let rows = self.ordered();
        let at = rows
            .iter()
            .position(|(_, r)| Some(&r.id) == chosen.as_ref());
        self.selected = at.unwrap_or(self.selected.min(rows.len().saturating_sub(1)));
    }

    /// Does something in every pane; the keys stay where they are.
    fn each(&mut self, mut act: impl FnMut(&mut Self)) {
        let home = self.at;
        for i in 0..self.panes.len() {
            self.go(i);
            act(self);
        }
        self.go(home);
    }

    /// Gives a pane the keys.
    fn switch(&mut self, to: usize) {
        if to == self.at {
            return;
        }
        self.go(to);
        self.cut = None;
        // a key meant for the pane before must not answer this one's question
        if let Some((_, since)) = &mut self.ask {
            *since = Instant::now();
        }
    }

    /// The other pane that shows this chat.
    fn shown_in(&self, id: &str) -> Option<usize> {
        let mut panes = self.panes.iter();
        panes.position(|p| p.view.as_deref() == Some(id))
    }

    /// Opens a pane on the right: with the selected chat, or with the list.
    fn split(&mut self) {
        let chat = match self.view {
            Some(_) => None,
            None => self.selected_id(),
        };
        if let Some(i) = chat.as_deref().and_then(|id| self.shown_in(id)) {
            return self.switch(i);
        }
        let count = self.panes.len() as u16 + 1;
        if usize::from(count) > PANES {
            self.status = format!("{PANES} side by side is the most.");
        } else if !fits(self.wide, count) {
            self.status = "The window is too narrow for one more.".into();
        } else {
            let right = self.at + 1;
            self.panes.insert(right, Pane::default());
            self.shares.clear();
            self.switch(right);
            self.open_chat(chat);
        }
    }

    /// Puts the line right of pane `i` in column `x`, as far as both sides allow.
    fn resize(&mut self, i: usize, x: u16) {
        let (Some(left), Some(right)) = (self.areas.get(i), self.areas.get(i + 1)) else {
            return;
        };
        let both = left.width + right.width;
        if right.is_empty() || both < 2 * NARROW {
            return;
        }
        let wide = x.saturating_sub(left.x).clamp(NARROW, both - NARROW);
        self.shares = self.areas.iter().map(|a| a.width).collect();
        self.shares[i] = wide;
        self.shares[i + 1] = both - wide;
    }

    fn close(&mut self) {
        if self.panes.len() == 1 {
            self.status = "This is the only one. Ctrl+C leaves ds.".into();
        } else if self.running.is_some() {
            self.status = "A command runs here: Ctrl+C stops it first.".into();
        } else if self.sending.is_some() || self.typing() {
            self.status = "Send or clear the text first (Esc).".into();
        } else {
            let gone = self.at;
            self.switch(if gone == 0 { 1 } else { gone - 1 });
            self.panes.remove(gone);
            self.shares.clear();
            if gone < self.at {
                self.at -= 1;
            }
        }
    }

    /// Sends a request and takes over the state that comes back.
    fn request(&mut self, request: Request) -> Option<Reply> {
        let is_state = matches!(request, Request::State { .. });
        let mut reply = daemon::call(request).ok()?;
        // the selection stays on its chat when the rows change places
        let selected = self.selected_id();
        self.rows = std::mem::take(&mut reply.rows);
        let rows = self.ordered();
        let at = rows
            .iter()
            .position(|(_, r)| Some(&r.id) == selected.as_ref());
        self.selected = at.unwrap_or(self.selected.min(rows.len().saturating_sub(1)));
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
            .filter(|r| self.gone.iter().all(|g| g.id != r.id))
            .filter(|r| {
                r.title.to_lowercase().contains(&find) || self.found.iter().any(|f| f.0 == r.id)
            })
            .collect();
        rows.sort_by_key(|r| group(r));
        rows.into_iter().map(|r| (groups[group(r)], r)).collect()
    }

    fn selected_id(&self) -> Option<String> {
        self.ordered().get(self.selected).map(|(_, r)| r.id.clone())
    }

    fn open_chat(&mut self, id: Option<String>) {
        // never twice: both would answer, and run, what it asks for
        if let Some(i) = id.as_deref().and_then(|id| self.shown_in(id)) {
            return self.switch(i);
        }
        self.view = id;
        self.open = None;
        self.peek = false;
        self.ask = None;
        self.results.clear();
        self.picked = None;
        self.scroll = 0;
        self.tall = 0;
        self.focus = None;
        self.folds.clear();
        self.aim = None;
        self.hit = (0, 0);
    }

    /// Looks again after the searched text changed.
    fn refind(&mut self) {
        self.selected = 0;
        self.hit.0 = 0;
        self.aim = Some(Aim::Match);
        self.found.clear();
        if let (None, Some(text)) = (&self.view, self.find.clone())
            && let Some(reply) = self.request(Request::Find { text })
        {
            self.found = reply.found;
            self.selected = 0;
        }
    }

    /// Opens the chat a search is on, at the match if its text has one.
    fn open_found(&mut self, id: Option<String>) {
        let inside = self.found.iter().any(|f| Some(&f.0) == id.as_ref());
        if !inside {
            self.find = None;
        }
        self.found.clear();
        self.open_chat(id);
        self.aim = inside.then_some(Aim::Match);
    }

    /// Hides a chat, and deletes it once it can no longer be missed.
    fn delete(&mut self, id: String) {
        let row = self.rows.iter().find(|r| r.id == id);
        let title = row.map_or_else(String::new, |r| cut(&readable(&r.title), 30));
        self.each(|app| {
            if app.view.as_ref() == Some(&id) {
                app.open_chat(None);
            }
        });
        self.gone.push(Gone {
            id,
            title,
            since: Instant::now(),
            telling: None,
        });
        self.selected = self.selected.min(self.ordered().len().saturating_sub(1));
    }

    fn undo_delete(&mut self) {
        match self.gone.iter().rposition(|g| g.telling.is_none()) {
            Some(i) => {
                let back = self.gone.remove(i);
                let at = self.ordered().iter().position(|(_, r)| r.id == back.id);
                self.selected = at.unwrap_or(self.selected);
                self.status = format!("\"{}\" is back.", back.title);
            }
            None => self.status = "No deleted chat can be brought back.".into(),
        }
    }

    fn poll_deletes(&mut self) {
        let mut wrong = None;
        for gone in &mut self.gone {
            if gone.telling.is_none() && gone.since.elapsed() >= UNDO {
                let (chat, browser) = (gone.id.clone(), self.browser.clone());
                let call = move || daemon::call(Request::Delete { chat, browser });
                gone.telling = Some(std::thread::spawn(call));
            }
        }
        self.gone.retain_mut(|gone| {
            if !gone.telling.as_ref().is_some_and(|t| t.is_finished()) {
                return true;
            }
            let why = match gone.telling.take().map(|t| t.join()) {
                Some(Ok(Ok(reply))) => reply.error,
                _ => Some("the background process did not answer".into()),
            };
            if let Some(why) = why {
                wrong = Some(format!("\"{}\" was not deleted: {why}", gone.title));
            }
            false
        });
        if let Some(why) = wrong {
            self.status = visible(&why);
        }
    }

    /// Leaving is no undo: what was deleted goes now.
    fn finish_deletes(&mut self) {
        for gone in self.gone.drain(..) {
            let done = match gone.telling {
                Some(thread) => thread.join().unwrap_or(Err(io::ErrorKind::Other.into())),
                None => daemon::call(Request::Delete {
                    chat: gone.id,
                    browser: self.browser.clone(),
                }),
            };
            let why = done.map_or_else(|e| Some(e.to_string()), |reply| reply.error);
            if let Some(why) = why {
                eprintln!("\"{}\" was not deleted: {}", gone.title, visible(&why));
            }
        }
    }

    /// Puts the next pending action of the open chat in front of the user.
    fn next_question(&mut self) {
        if self.ask.is_some()
            || self.running.is_some()
            || self.typing()
            || self.find.is_some()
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
                    self.send_to(self.view.clone(), body, shown, Vec::new(), Vec::new());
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
            self.sound.writing = Some(std::thread::spawn(move || recording.text()));
            return;
        }
        if self.sound.writing.is_some() || self.sound.setup.is_some() {
            return; // its progress is on the screen
        }
        if !voice::ready() {
            return self.pick_languages();
        }
        self.sound.hush(); // or it would hear itself
        match voice::Recording::start() {
            Ok(recording) => self.sound.recording = Some(recording),
            Err(why) => self.status = why,
        }
    }

    fn pick_languages(&mut self) {
        self.languages = Some(Languages {
            find: String::new(),
            at: 0,
            picked: speech::picked(),
            all: speech::listed(),
            cut: None,
            note: String::new(),
        });
    }

    /// Downloads what these languages need, while the screen goes on.
    fn set_up(&mut self, picked: Vec<&'static Language>) {
        if self.sound.setup.is_some() {
            self.status = "languages are still being downloaded".into();
            return;
        }
        let done = Arc::new(AtomicU64::new(0));
        let percent = done.clone();
        let thread = std::thread::spawn(move || {
            speech::set_up(&picked, &mut |n| percent.store(n, Ordering::Relaxed))
        });
        self.sound.setup = Some((done, thread));
    }

    fn key_languages(&mut self, key: KeyEvent) {
        let Some(list) = &mut self.languages else {
            return;
        };
        let shown = list.shown();
        let cut = list.cut.take();
        list.note.clear();
        match key.code {
            KeyCode::Char('x') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                let Some(language) = shown.get(list.at).copied() else {
                    return;
                };
                if self.sound.setup.is_some() || self.sound.writing.is_some() {
                    list.note = "The models are in use, try again soon".into();
                } else if cut.is_some_and(|(l, at)| l == language && at.elapsed() < TWICE) {
                    list.note = speech::remove(language).unwrap_or_else(|why| why);
                    list.picked.retain(|l| *l != language);
                } else if speech::on_disk(language).is_none() {
                    list.note = format!("{} is not downloaded", language.name);
                } else {
                    list.note = format!("Ctrl+X again removes {}", language.name);
                    list.cut = Some((language, Instant::now()));
                }
            }
            KeyCode::Esc => self.languages = None,
            KeyCode::Up => list.at = list.at.saturating_sub(1),
            KeyCode::Down => list.at = (list.at + 1).min(shown.len().saturating_sub(1)),
            KeyCode::Char(' ') => {
                if let Some(language) = shown.get(list.at) {
                    match list.picked.iter().position(|l| l == language) {
                        Some(i) => drop(list.picked.remove(i)),
                        None => list.picked.push(language),
                    }
                }
            }
            KeyCode::Enter => {
                // Enter alone takes the one it is on
                let mut picked = std::mem::take(&mut list.picked);
                if picked.is_empty() {
                    picked.extend(shown.get(list.at));
                }
                self.languages = None;
                if !picked.is_empty() {
                    self.set_up(picked);
                }
            }
            KeyCode::Backspace => {
                list.find.pop();
                list.at = 0;
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                list.find.push(c);
                list.at = 0;
            }
            _ => {}
        }
    }

    fn speech_command(&mut self, codes: &str) {
        if let Some(code) = codes.trim().strip_prefix("remove ") {
            self.status = match speech::find(code.trim()) {
                _ if self.sound.setup.is_some() || self.sound.writing.is_some() => {
                    "The models are in use, try again soon".into()
                }
                Some(language) => speech::remove(language).unwrap_or_else(|why| why),
                None => visible(&format!("No language {code}: /speech lists them")),
            };
            return;
        }
        let found: Result<Vec<_>, _> = codes
            .split_whitespace()
            .map(|c| speech::find(c).ok_or(c))
            .collect();
        match found {
            Ok(picked) if picked.is_empty() => self.pick_languages(),
            Ok(picked) => self.set_up(picked),
            Err(bad) => self.status = visible(&format!("No language {bad}: /speech lists them")),
        }
    }

    fn poll_sound(&mut self) {
        // the recorder stopped by itself: use what there is, or say why
        if self.sound.recording.as_ref().is_some_and(|r| r.ended()) {
            self.microphone();
        }
        let sound = &mut self.sound;
        if sound.playing.as_ref().is_some_and(|p| p.1.is_finished())
            && let Some((_, thread)) = sound.playing.take()
            && let Ok(Err(why)) = thread.join()
        {
            self.status = why;
        }
        if sound.setup.as_ref().is_some_and(|s| s.1.is_finished())
            && let Some((_, thread)) = sound.setup.take()
        {
            self.status = match thread.join() {
                Ok(Ok(done)) => format!("{done} · Ctrl+R to speak"),
                Ok(Err(why)) => visible(&why),
                Err(_) => "the download was lost".into(),
            };
        }
        if sound.writing.as_ref().is_some_and(|w| w.is_finished())
            && let Some(thread) = sound.writing.take()
        {
            match thread.join() {
                // into the box, never sent unseen
                Ok(Ok(text)) => {
                    if !self.input.is_empty() && !self.input.ends_with(char::is_whitespace) {
                        self.input.push(' ');
                    }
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
        files: Vec<String>,
    ) -> bool {
        let request = Request::Send {
            files,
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
        if self.languages.is_some() {
            return;
        }
        if let Some(find) = &mut self.find {
            find.push_str(text.lines().next().unwrap_or_default());
            return self.refind();
        }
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
        self.input += &std::mem::take(&mut self.after);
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
            t if t == "/speech" || t.starts_with("/speech ") => {
                self.speech_command(&t["/speech".len()..]);
            }
            t if matches!(
                t.split_whitespace().next(),
                Some("/say" | "/voice" | "/mic")
            ) =>
            {
                self.voice_command(t)
            }
            "/undo" => self.undo(),
            "/continue" => self.resume(),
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
            t if t == "/export" || t.starts_with("/export ") => {
                let name = t["/export".len()..].trim();
                self.export((!name.is_empty()).then_some(name));
            }
            // it can be brought back for a moment, so nothing is asked
            "/delete" | "/delete yes" => match self.view.clone() {
                Some(chat) => self.delete(chat),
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
            "/think" => self.think = !self.think,
            "/search" => self.search = !self.search,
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
        let long = |tag: &str, text: &str| {
            context::is_long(text) && self.browser.is_none() && typed.contains(tag)
        };
        if uploads.is_empty() && !self.pastes.iter().any(|(tag, text)| long(tag, text)) {
            let text = with_pastes(typed, &self.pastes, |_, pasted| pasted.into());
            let prompt = above + &context::prompt(&parts, &text);
            if self.send_to(chat, prompt, typed.into(), skills, Vec::new()) {
                self.sent();
            }
            return;
        }
        if self.sending.is_some() {
            self.status = "Another message is still going up.".into();
            return;
        }
        // the files go up while the screen goes on
        let window = match self.browser.as_deref().map(crate::window).transpose() {
            Ok(window) => window,
            Err(why) => return self.status = visible(&why),
        };
        let api = self.api.via(window);
        let percent = Arc::new(AtomicU64::new(0));
        let name = Arc::new(Mutex::new(String::new()));
        let (done, now) = (percent.clone(), name.clone());
        let (words, pastes) = (typed.to_string(), self.pastes.clone());
        let plain = self.browser.is_some();
        let job = std::thread::spawn(move || {
            let mut ids = Vec::new();
            let mut remark = String::new();
            for (path, mime) in uploads {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                now.lock().unwrap().clone_from(&name.clone().into_owned());
                let bytes = std::fs::read(&path).map_err(|e| format!("{name}: {e}"))?;
                let sent = api.upload(&name, mime, &bytes, &done);
                ids.push(sent.map_err(|e| format!("{name}: {e}"))?);
            }
            let text = with_pastes(&words, &pastes, |i, pasted| {
                if plain || !context::is_long(pasted) {
                    return pasted.into();
                }
                let name = format!("pasted-{}.txt", i + 1);
                now.lock().unwrap().clone_from(&name);
                match api.upload(&name, "text/plain", pasted.as_bytes(), &done) {
                    Ok(id) => {
                        ids.push(id);
                        format!("[{name}, attached]")
                    }
                    Err(why) => {
                        remark = format!("The paste went inside the message: {why}");
                        pasted.into()
                    }
                }
            });
            Ok((ids, above + &context::prompt(&parts, &text), remark))
        });
        self.sending = Some(Sending {
            percent,
            name,
            job,
            chat,
            typed: typed.into(),
            pastes: self.pastes.clone(),
            skills,
        });
        self.sent();
    }

    /// Clears the box once its message is on its way.
    fn sent(&mut self) {
        self.skills = Default::default();
        self.input.clear();
        self.pastes.clear();
        self.listed.clear();
        self.status.clear();
        self.scroll = 0;
    }

    /// Puts a message that was not sent back in the box, before anything new.
    fn unsend(&mut self, typed: &str, pastes: Vec<(String, String)>, skills: Vec<String>) {
        let space = if self.input.is_empty() { "" } else { " " };
        self.input = format!("{typed}{space}{}", self.input);
        let newer = std::mem::replace(&mut self.pastes, pastes);
        self.pastes.extend(newer);
        self.skills = (self.view.clone(), skills);
    }

    fn poll_sending(&mut self) {
        let Some(s) = self.sending.take_if(|s| s.job.is_finished()) else {
            return;
        };
        let ended = s.job.join().unwrap_or(Err("the upload was lost".into()));
        let why = match ended {
            Ok((ids, prompt, remark)) => {
                if self.send_to(s.chat, prompt, s.typed.clone(), s.skills.clone(), ids) {
                    self.status = visible(&remark);
                    return;
                }
                self.status.clone()
            }
            Err(why) => visible(&why),
        };
        self.unsend(&s.typed, s.pastes, s.skills);
        self.status = why;
    }

    /// Saves the open or selected chat as Markdown.
    fn export(&mut self, name: Option<&str>) {
        let Some(id) = self.target() else {
            return self.status = "Open a chat first.".into();
        };
        // asked for again, so that a chat only selected has its messages too
        let got = daemon::call(Request::State { open: Some(id) });
        let Some(chat) = got.ok().and_then(|reply| reply.open) else {
            return self.status = "The chat could not be read.".into();
        };
        let dir = match &self.view {
            Some(_) => self.root(),
            None => self.dir.clone(),
        };
        self.status = match export::save(&chat, &dir, name) {
            Ok(path) => visible(&format!("Saved {}", path.display())),
            Err(why) => visible(&why),
        };
    }

    fn copy(&mut self, text: &str) {
        let lines = text.trim_end().lines().count();
        let end = if lines == 1 { "" } else { "s" };
        self.status = match copy(text.trim_end()) {
            Ok(()) => format!("Copied {lines} line{end}."),
            Err(why) => format!("Could not copy: {why}"),
        };
    }

    fn copy_reply(&mut self) {
        let chat = self.open.as_ref();
        let reply = chat.and_then(|c| {
            let at = self.focus.and_then(|i| c.messages.get(i));
            at.or_else(|| c.messages.iter().rfind(|m| m.who == Who::Reply))
                .map(|m| blocks::fold(&m.text, &c.code))
        });
        match reply {
            Some(text) => self.copy(&text),
            None => self.status = "No reply to copy here.".into(),
        }
    }

    fn mouse(&mut self, mouse: MouseEvent) {
        let at = Position::new(mouse.column, mouse.row);
        if let Some(i) = self.drag {
            match mouse.kind {
                MouseEventKind::Drag(_) => {
                    self.grabbed = None; // moving it is no click
                    self.resize(i, at.x);
                }
                MouseEventKind::Up(_) => self.drag = None,
                _ => {}
            }
            return;
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && self.help.is_none()
            && self.languages.is_none()
            && let Some(i) = self.line_at(at.x)
        {
            match self.grabbed.take() {
                Some((last, since)) if last == i && since.elapsed() < SETTLE => self.shares.clear(),
                _ => self.grabbed = Some((i, Instant::now())),
            }
            self.drag = Some(i);
            return;
        }
        let over = self.areas.iter().position(|area| area.contains(at));
        match over.filter(|i| *i != self.at && self.help.is_none() && self.languages.is_none()) {
            Some(i) if matches!(mouse.kind, MouseEventKind::Down(_)) => self.switch(i),
            // the wheel turns what it is over, and leaves the keys alone
            Some(i) if !matches!(mouse.kind, MouseEventKind::Drag(_)) => {
                let home = self.at;
                self.go(i);
                self.mouse_here(mouse, at);
                return self.go(home);
            }
            _ => {}
        }
        self.mouse_here(mouse, at);
    }

    /// The pane whose right edge is the line in this column.
    fn line_at(&self, x: u16) -> Option<usize> {
        let mut pairs = self.areas.windows(2);
        pairs.position(|p| !p[0].is_empty() && !p[1].is_empty() && p[0].right() == x)
    }

    fn mouse_here(&mut self, mouse: MouseEvent, at: Position) {
        let up = match mouse.kind {
            MouseEventKind::ScrollUp => 3,
            MouseEventKind::ScrollDown => -3,
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => {
                if self.help.is_some() || self.languages.is_some() {
                    return;
                }
                if let Some(bar) = self.bar.filter(|b| b.contains(at)) {
                    let all = self.tall.saturating_sub(self.page);
                    let below = (bar.bottom() - 1 - at.y) as usize;
                    self.scroll = all * below / (bar.height as usize - 1).max(1);
                } else if matches!(mouse.kind, MouseEventKind::Down(_)) {
                    let hit = self.clicks.iter().rev().find(|(area, _)| area.contains(at));
                    if let Some((_, click)) = hit.cloned() {
                        self.click(click);
                    }
                }
                return;
            }
            _ => return,
        };
        if let Some(at) = &mut self.help {
            *at = at.saturating_add_signed(-up);
        } else if let Some(list) = &mut self.languages {
            let last = list.shown().len().saturating_sub(1);
            list.at = list.at.saturating_add_signed(-up.signum()).min(last);
        } else if self.view.is_some() {
            self.scroll_by(up);
        } else {
            let last = self.ordered().len().saturating_sub(1);
            self.selected = self.selected.saturating_add_signed(-up.signum()).min(last);
        }
    }

    fn click(&mut self, click: Click) {
        self.status.clear();
        self.cut = None;
        match click {
            Click::Open(id) => self.open_found(Some(id)),
            Click::Copy(text) => self.copy(&text),
            Click::Fold(i, think) => self.toggle(i, think),
            Click::Newest => self.scroll = 0,
        }
    }

    /// Up is positive. A question is read from its top, a chat from its end.
    fn scroll_by(&mut self, up: isize) {
        let up = if self.ask.is_some() { -up } else { up };
        self.scroll = self.scroll.saturating_add_signed(up);
    }

    /// Whether a message, or its thinking, is folded now.
    fn is_folded(&self, chat: &Chat, i: usize, think: bool) -> bool {
        if self.find.is_some() {
            return false; // or a match could hide in it
        }
        let by_itself = || {
            let m = &chat.messages[i];
            let long = m.who != Who::Reply && m.text.lines().count() > FOLD;
            !self.expanded && (think || long)
        };
        let by_hand = self.folds.get(&(i, think)).copied();
        by_hand.unwrap_or_else(by_itself)
    }

    fn toggle(&mut self, i: usize, think: bool) {
        let Some(chat) = self.open.as_ref().filter(|c| i < c.messages.len()) else {
            return;
        };
        let folded = self.is_folded(chat, i, think);
        self.folds.insert((i, think), !folded);
        self.aim = Some(Aim::Message(i));
    }

    /// Alt+↑ and Alt+↓: from message to message.
    fn step(&mut self, back: bool) {
        let count = self.open.as_ref().map_or(0, |c| c.messages.len());
        if count == 0 {
            return;
        }
        let to = match (self.focus, back) {
            (None, _) => count - 1,
            (Some(i), true) => i.saturating_sub(1),
            (Some(i), false) => (i + 1).min(count - 1),
        };
        self.focus = Some(to);
        self.aim = Some(Aim::Message(to));
    }

    fn typing(&self) -> bool {
        !(self.input.is_empty() && self.after.is_empty())
    }

    /// The chat a key is about: the open one, or the selected one.
    fn target(&self) -> Option<String> {
        self.view.clone().or_else(|| self.selected_id())
    }

    fn resume(&mut self) {
        match self.view.clone() {
            Some(chat) => {
                let browser = self.browser.clone();
                self.request(Request::Continue { chat, browser });
            }
            None => self.status = "Open a chat first.".into(),
        }
    }

    /// Ctrl+X stops a reply; again, it deletes the chat.
    fn stop_or_delete(&mut self) {
        match self.cut.take() {
            // still held down: it must not go on to the next chat
            Some((None, since)) if since.elapsed() < HELD => {
                self.cut = Some((None, Instant::now()));
            }
            // the chat that was named, wherever its row is by now
            Some((Some(chat), since)) if since.elapsed() < TWICE => {
                self.delete(chat);
                self.cut = Some((None, Instant::now()));
            }
            _ => {
                let Some(chat) = self.target() else { return };
                let title = self.rows.iter().find(|r| r.id == chat);
                let title = title.map_or_else(String::new, |r| cut(&visible(&r.title), 30));
                self.request(Request::Stop { chat: chat.clone() });
                if self.status.is_empty() {
                    self.status = format!("Ctrl+X again deletes \"{title}\"");
                    self.cut = Some((Some(chat), Instant::now()));
                }
            }
        }
    }

    /// Bytes the cursor passes going left: a character, or a whole folded paste.
    fn step_left(&self) -> usize {
        let tag = self.pastes.iter().find(|(t, _)| self.input.ends_with(t));
        tag.map(|(t, _)| t.len())
            .or_else(|| self.input.chars().next_back().map(char::len_utf8))
            .unwrap_or(0)
    }

    fn step_right(&self) -> usize {
        let tag = self.pastes.iter().find(|(t, _)| self.after.starts_with(t));
        tag.map(|(t, _)| t.len())
            .or_else(|| self.after.chars().next().map(char::len_utf8))
            .unwrap_or(0)
    }

    fn move_left(&mut self) {
        let moved = self.input.split_off(self.input.len() - self.step_left());
        self.after.insert_str(0, &moved);
    }

    fn move_right(&mut self) {
        let moved: String = self.after.drain(..self.step_right()).collect();
        self.input += &moved;
    }

    /// Deletes what is left of the cursor and returns it.
    fn erase(&mut self) -> String {
        let gone = self.input.split_off(self.input.len() - self.step_left());
        if let Some(i) = self.pastes.iter().position(|(tag, _)| *tag == gone) {
            self.pastes.remove(i);
        }
        gone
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
        let side = key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL);
        if side && self.help.is_none() && self.languages.is_none() {
            let count = self.panes.len();
            // Ctrl+Shift or Alt+Shift: terminals differ in which one they keep
            let resizing = key.modifiers.contains(KeyModifiers::SHIFT) && (ctrl || alt);
            match key.code {
                KeyCode::Left | KeyCode::Right if count > 1 && resizing => {
                    // the last one has a line only on its left
                    let i = self.at.min(count - 2);
                    let x = self.areas.get(i).map_or(0, |a| a.right());
                    let x = match key.code {
                        KeyCode::Left => x.saturating_sub(4),
                        _ => x + 4,
                    };
                    self.resize(i, x);
                    return false;
                }
                KeyCode::Left if count > 1 => {
                    self.switch((self.at + count - 1) % count);
                    return false;
                }
                KeyCode::Right if count > 1 => {
                    self.switch((self.at + 1) % count);
                    return false;
                }
                KeyCode::Char('q') if ctrl => {
                    self.close();
                    return false;
                }
                _ => {}
            }
        }
        if self.languages.is_some() {
            self.key_languages(key);
            return false;
        }
        if let Some(at) = self.help {
            self.help = match key.code {
                KeyCode::Down => Some(at + 1),
                KeyCode::Up => Some(at.saturating_sub(1)),
                KeyCode::PageDown => Some(at + 10),
                KeyCode::PageUp => Some(at.saturating_sub(10)),
                _ => None,
            };
            return false;
        }
        if !(ctrl && key.code == KeyCode::Char('x')) {
            self.cut = None;
        }
        let reading = self.view.is_some() || self.ask.is_some();
        match key.code {
            KeyCode::PageUp | KeyCode::PageDown if reading => {
                let page = match self.ask {
                    Some(_) => 10,
                    None => self.page.saturating_sub(2).max(1) as isize,
                };
                self.scroll_by(if key.code == KeyCode::PageUp {
                    page
                } else {
                    -page
                });
                return false;
            }
            _ => {}
        }
        if self.ask.is_some() {
            self.key_ask(key);
            return false;
        }
        let last = self.ordered().len().saturating_sub(1);
        let offers = self.offers();
        let at = self.offer_at(offers.len());
        match key.code {
            KeyCode::Up if !offers.is_empty() => {
                let before = at.checked_sub(1).unwrap_or(offers.len() - 1);
                self.offer = (self.input.clone(), before);
            }
            KeyCode::Down if !offers.is_empty() => {
                self.offer = (self.input.clone(), (at + 1) % offers.len());
            }
            // half a command is completed, not sent to DeepSeek
            KeyCode::Enter
                if !alt
                    && self.sound.recording.is_none()
                    && !self.input.contains(char::is_whitespace)
                    && self.input.starts_with('/')
                    && offers
                        .get(at)
                        .is_some_and(|(name, _)| name.trim_end() != self.input) =>
            {
                self.take_offer(&offers[at].0);
            }
            KeyCode::Up | KeyCode::Down if alt && self.view.is_some() => {
                self.step(key.code == KeyCode::Up);
            }
            // in a chat, a search goes from match to match
            KeyCode::Up | KeyCode::Down | KeyCode::Enter
                if self.find.is_some() && self.view.is_some() =>
            {
                let count = self.hit.1.max(1);
                self.hit.0 = match key.code {
                    KeyCode::Down => (self.hit.0 + count - 1) % count,
                    _ => (self.hit.0 + 1) % count,
                };
                self.aim = Some(Aim::Match);
            }
            KeyCode::Char('o') if ctrl => {
                self.expanded = !self.expanded;
                self.folds.clear();
            }
            KeyCode::Char('y') if ctrl => self.copy_reply(),
            KeyCode::Char('k') if ctrl => self.split(),
            KeyCode::Char('e') if ctrl => self.export(None),
            KeyCode::Char('z') if ctrl => self.undo_delete(),
            KeyCode::Char('r') if ctrl => self.microphone(),
            KeyCode::Char('l') if ctrl => self.pick_languages(),
            KeyCode::Char('d') if ctrl => self.think = !self.think,
            KeyCode::Char('s') if ctrl => self.search = !self.search,
            KeyCode::Char('g') if ctrl => self.resume(),
            KeyCode::Char('p') if ctrl => match (&self.sound.playing, self.target()) {
                (None, Some(chat)) => self.read_aloud(chat),
                _ => self.sound.hush(),
            },
            KeyCode::Char('n') if ctrl => {
                self.open_chat(None);
                self.find = None;
            }
            KeyCode::Char('w') if ctrl => {
                while self.input.ends_with(char::is_whitespace) {
                    self.input.pop();
                }
                while !self.input.is_empty() && !self.input.ends_with(char::is_whitespace) {
                    if self.erase().len() > 4 {
                        break; // that was a folded paste
                    }
                }
            }
            KeyCode::Char('u') if ctrl => while !self.erase().is_empty() {},
            KeyCode::F(2) if self.typing() => {
                self.status = "Send or clear the text first, then F2.".into();
            }
            KeyCode::F(2) => {
                let chat = self.target();
                if let Some(row) = self.rows.iter().find(|r| Some(&r.id) == chat.as_ref()) {
                    let title = visible(&row.title).replace('\n', " ");
                    if self.view.is_none() {
                        self.find = None;
                        self.open_chat(chat);
                    }
                    if self.typing() {
                        return false; // it was open beside, with a text begun
                    }
                    self.input = format!("/rename {title}");
                }
            }
            // in a chat it searches there; again, in all of them
            KeyCode::Char('f') if ctrl => {
                if self.view.is_none() || self.find.is_some() {
                    self.open_chat(None);
                }
                self.find.get_or_insert_default();
                self.refind();
            }
            KeyCode::Char('t') if ctrl => {
                if let Some(chat) = self.target() {
                    let browser = self.browser.clone();
                    self.request(Request::Pin { chat, browser });
                }
            }
            KeyCode::Char('x') if ctrl => self.stop_or_delete(),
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
                if let Some(recording) = self.sound.recording.take() {
                    recording.cancel();
                    self.status = "The recording was dropped.".into();
                } else if let Some(sending) = self.sending.take() {
                    self.unsend(&sending.typed, sending.pastes, sending.skills);
                    self.status = "The message was not sent.".into();
                } else if self.focus.take().is_some()
                    || self.saving.take().is_some()
                    || self.picked.take().is_some()
                {
                } else if self.peek || self.find.is_some() {
                    self.peek = false;
                    self.find = None;
                    self.found.clear();
                } else if self.typing() {
                    self.input.clear();
                    self.after.clear();
                    self.pastes.clear();
                } else if self.view.is_some() {
                    self.open_chat(None);
                } else if self.panes.len() > 1 {
                    self.close();
                } else {
                    self.quit = true;
                }
            }
            KeyCode::Backspace => match (&mut self.find, &mut self.saving) {
                (_, Some(path)) => drop(path.pop()),
                (Some(find), _) => {
                    find.pop();
                    self.refind();
                }
                _ => drop(self.erase()),
            },
            KeyCode::Delete => {
                let before = self.input.len();
                self.move_right();
                if self.input.len() > before {
                    self.erase();
                }
            }
            KeyCode::Up if self.view.is_none() => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down if self.view.is_none() => {
                self.selected = (self.selected + 1).min(last);
            }
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(10),
            KeyCode::PageDown => self.selected = (self.selected + 10).min(last),
            KeyCode::Home if self.typing() => {
                let before = std::mem::take(&mut self.input);
                self.after.insert_str(0, &before);
            }
            KeyCode::End if self.typing() => self.input += &std::mem::take(&mut self.after),
            KeyCode::Home if self.view.is_none() => self.selected = 0,
            KeyCode::End if self.view.is_none() => self.selected = last,
            KeyCode::Home => self.scroll = usize::MAX, // drawing brings it back in range
            KeyCode::End => self.scroll = 0,
            KeyCode::Up => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Down => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Left if self.typing() => self.move_left(),
            KeyCode::Right if self.typing() => self.move_right(),
            KeyCode::Left if self.view.is_some() => self.open_chat(None),
            KeyCode::Right if self.view.is_none() => self.open_found(self.selected_id()),
            KeyCode::Enter if self.sound.recording.is_some() => self.microphone(),
            KeyCode::Enter if alt => self.input.push('\n'),
            KeyCode::Enter => {
                if let Some(path) = self.saving.take() {
                    self.save_picked(path);
                } else if !(self.input.trim().is_empty() && self.after.trim().is_empty()) {
                    return self.submit();
                } else if self.view.is_none() {
                    self.open_found(self.selected_id());
                } else if let Some(i) = self.focus {
                    self.toggle(i, false);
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
            find.push(c);
            return self.refind();
        }
        if !self.typing() {
            match c {
                '?' => return self.help = Some(0),
                ' ' if self.view.is_none() => return self.peek = !self.peek,
                's' if self.picked.is_some() => return self.saving = Some(String::new()),
                'c' if self.picked.is_some() => {
                    if let Some(code) = self.picked_code() {
                        self.copy(&code);
                    }
                    return;
                }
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

    /// What could complete the word being typed, and a note on each.
    fn offers(&self) -> Vec<(String, String)> {
        let asked = self.ask.is_some() || self.find.is_some() || self.saving.is_some();
        if asked || !self.after.is_empty() {
            return Vec::new();
        }
        let word = self.word();
        let plain = |name: &str| (name.to_string(), String::new());
        let mut found: Vec<(String, String)> = if let Some(path) = word.strip_prefix('@') {
            let files = files(&self.root(), path).into_iter();
            files.map(|f| (format!("@{f}"), String::new())).collect()
        } else {
            match self.input.split_once(' ') {
                None if word.starts_with('/') => OFFERED
                    .iter()
                    .map(|(name, about)| (name.to_string(), about.to_string()))
                    .collect(),
                Some(("/skill", _)) => store::skills_dir()
                    .map(|dir| store::skills(&dir).iter().map(|s| plain(s)).collect())
                    .unwrap_or_default(),
                Some(("/speech", _)) => speech::LANGUAGES
                    .iter()
                    .map(|l| (l.code.to_string(), l.name.to_string()))
                    .chain([("remove ".into(), "give one up, delete its model".into())])
                    .collect(),
                Some(("/say", "" | "o" | "s" | "of" | "st" | "sto")) => {
                    ["on", "off", "stop"].map(plain).into()
                }
                Some(("/system", rest)) if !rest.contains(' ') => vec![plain("resend")],
                _ => Vec::new(),
            }
        };
        let low = word.to_lowercase();
        found.retain(|(name, about)| {
            name.starts_with(word) || (!low.is_empty() && about.to_lowercase().starts_with(&low))
        });
        found.sort_by_key(|(name, _)| name.trim_end() != word);
        if matches!(&found[..], [(only, _)] if only.trim_end() == word) {
            found.clear(); // nothing left to complete
        }
        found
    }

    fn is_command(&self) -> bool {
        let first = self.input.split_whitespace().next().unwrap_or_default();
        first.starts_with('!') || OFFERED.iter().any(|(name, _)| name.trim_end() == first)
    }

    /// The word the cursor is at the end of.
    fn word(&self) -> &str {
        let words = self.input.rsplit(char::is_whitespace);
        words.into_iter().next().unwrap_or_default()
    }

    /// The row of the list that Tab takes; typing goes back to the first.
    fn offer_at(&self, count: usize) -> usize {
        match self.offer.0 == self.input {
            true => self.offer.1.min(count.saturating_sub(1)),
            false => 0,
        }
    }

    fn take_offer(&mut self, name: &str) {
        self.input.truncate(self.input.len() - self.word().len());
        self.input += name;
    }

    fn tab(&mut self) {
        let offers = self.offers();
        if let Some((name, _)) = offers.get(self.offer_at(offers.len())) {
            self.take_offer(name);
        } else if !self.typing() {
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

    /// The line under the box: what is going on, or the keys that matter here.
    fn hint(&self, active: bool) -> Line<'static> {
        let color = |c| Style::new().fg(c);
        let dim = Style::new().add_modifier(Modifier::DIM);
        if let Some((_, _, c)) = &self.running {
            let text = format!("Running… {}s · Ctrl+C stops it", c.seconds());
            return Line::styled(format!("{} {text}", self.spinner()), color(Color::Cyan));
        }
        if !active && self.sending.is_none() {
            return match self.ask {
                Some(_) => Line::styled("Waits for your answer", color(Color::Yellow)),
                None => Line::default(),
            };
        }
        if let Some(r) = self.sound.recording.as_ref().filter(|_| active) {
            let meter = METER[..=r.level()].concat();
            return Line::from(vec![
                Span::styled(
                    format!("● {}:{:02} ", r.seconds() / 60, r.seconds() % 60),
                    color(Color::Red).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("{meter:<8}"), color(Color::Green)),
                Span::raw("  Enter writes it down · Esc drops it"),
            ]);
        }
        if let Some(gone) = self.gone.iter().rfind(|g| g.telling.is_none())
            && self.status.is_empty()
            && active
        {
            let left = UNDO.saturating_sub(gone.since.elapsed()).as_secs() + 1;
            let text = format!(
                "Deleted \"{}\" · Ctrl+Z brings it back ({left})",
                gone.title
            );
            return Line::styled(text, color(Color::Yellow));
        }
        if active && matches!(self.cut, Some((Some(_), _))) {
            let style = color(Color::Red).add_modifier(Modifier::BOLD);
            return Line::styled(self.status.clone(), style);
        }
        if !self.status.is_empty() && active {
            return Line::styled(self.status.clone(), color(Color::Yellow));
        }
        if let Some(sending) = &self.sending {
            let done = sending.percent.load(Ordering::Relaxed);
            let name = cut(&visible(&sending.name.lock().unwrap()), 24);
            let what = match done {
                0 => "preparing…".into(),
                100 => "DeepSeek is reading it…".into(),
                _ => bar(done),
            };
            let text = format!("{} {name}  {what} · Esc cancels", self.spinner());
            return Line::styled(text, color(Color::Cyan));
        }
        if self.sound.writing.is_some() {
            let text = format!("{} Writing down what you said…", self.spinner());
            return Line::styled(text, color(Color::Cyan));
        }
        if let Some((done, _)) = &self.sound.setup {
            let done = done.load(Ordering::Relaxed);
            let text = format!(
                "{} Downloading your languages  {}",
                self.spinner(),
                bar(done)
            );
            return Line::styled(text, color(Color::Cyan));
        }
        let keys = if self.find.is_some() && self.view.is_some() {
            "Enter ↑ older · ↓ newer · Ctrl+F search all chats · Esc done"
        } else if self.find.is_some() {
            "Enter open · ↑ ↓ choose · Esc done"
        } else if self.focus.is_some() && !self.typing() {
            "Enter fold or open · Ctrl+Y copy · Alt+↑ ↓ next message · Esc done"
        } else if self.picked.is_some() {
            "c copy · s save · r run · Tab next block · Esc done"
        } else if self.scroll > 0 && self.view.is_some() && self.ask.is_none() {
            "End newest · PgUp PgDn scroll · Alt+↑ ↓ by message · ← back · ? help"
        } else if !self.offers().is_empty() {
            "Tab takes it · ↑ ↓ choose · Esc clear"
        } else if self.is_command() {
            "Enter run it · Esc clear"
        } else if self.typing() {
            "Enter send · Alt+Enter new line · Ctrl+R speak · Esc clear"
        } else if self.panes.len() > 1 {
            "Shift+← → switch · Ctrl+K one more · Ctrl+Q close · ? help"
        } else if self.view.is_some() {
            "? help · Ctrl+R speak · Alt+↑ ↓ messages · Tab code · Ctrl+F find · ← back"
        } else {
            "? help · Enter open · Ctrl+R speak · Ctrl+F find · Ctrl+X twice delete"
        };
        Line::styled(keys, dim)
    }

    /// The completions, right above the message box.
    fn draw_offers(&self, f: &mut Frame, body: Rect) {
        let offers = self.offers();
        let rows = offers.len().min(8).min(body.height.into());
        if rows == 0 {
            return;
        }
        let at = self.offer_at(offers.len());
        let skip = (at + 1).saturating_sub(rows);
        let shown = &offers[skip..skip + rows];
        let wide = shown.iter().map(|(name, _)| name.chars().count()).max();
        let wide = wide.unwrap_or(0).max(12);
        let area = Rect::new(body.x, body.bottom() - rows as u16, body.width, rows as u16);
        let lines: Vec<Line> = shown
            .iter()
            .enumerate()
            .map(|(i, (name, about))| {
                let mut style = Style::new().fg(Color::Cyan);
                if skip + i == at {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                Line::from(vec![
                    Span::styled(format!(" {:<wide$} ", visible(name)), style),
                    Span::styled(
                        format!("  {about}"),
                        Style::new().add_modifier(Modifier::DIM),
                    ),
                ])
            })
            .collect();
        f.render_widget(Clear, area);
        f.render_widget(Paragraph::new(lines), area);
    }

    fn draw_languages(&self, f: &mut Frame, list: &Languages) {
        let area = f.area();
        let (width, height) = (area.width.min(56), area.height.min(20));
        let area = Rect::new(
            (area.width - width) / 2,
            (area.height - height) / 2,
            width,
            height,
        );
        let shown = list.shown();
        let room = height.saturating_sub(4) as usize;
        let skip = (list.at + 1).saturating_sub(room);
        let mut lines = vec![Line::from(vec![
            Span::styled("find ", Style::new().add_modifier(Modifier::DIM)),
            Span::raw(format!("{}▏", visible(&list.find))),
        ])];
        for (i, l) in shown.iter().enumerate().skip(skip).take(room) {
            let mark = if list.picked.contains(l) {
                "[x]"
            } else {
                "[ ]"
            };
            let size = speech::on_disk(l).map_or(String::new(), |bytes| {
                format!("on disk, {} MB", bytes.div_ceil(1_000_000))
            });
            let mut style = Style::new();
            if i == list.at {
                style = style.add_modifier(Modifier::REVERSED);
            }
            lines.push(Line::styled(
                format!(" {mark} {:<24}{:<9}{size:>14} ", l.name, l.code),
                style,
            ));
        }
        if shown.is_empty() {
            lines.push(Line::raw(" No language is called that."));
        }
        lines.resize(room + 1, Line::default());
        let names: Vec<&str> = list.picked.iter().map(|l| l.name).collect();
        let size = speech::download_size(&list.picked).div_ceil(1_000_000);
        lines.push(Line::raw(match (names.is_empty(), size) {
            _ if !list.note.is_empty() => format!(" {}", list.note),
            (true, _) => " Space picks, Enter takes this one".into(),
            (_, 0) => format!(" {}", names.join(", ")),
            _ => format!(" {size} MB for {}", names.join(", ")),
        }));
        let frame = Frame_::new()
            .borders(Borders::ALL)
            .title(" languages you speak ")
            .title_bottom(" Space pick · Enter download · Ctrl+X twice remove ");
        f.render_widget(Clear, area);
        f.render_widget(Paragraph::new(lines).block(frame), area);
    }

    fn draw(&mut self, f: &mut Frame) {
        let (all, home, count) = (f.area(), self.at, self.panes.len());
        self.wide = all.width;
        self.areas = if fits(all.width, count as u16) {
            columns(all, count, &self.shares)
        } else {
            // no room: only the one with the keys
            let mut areas = vec![Rect::ZERO; count];
            areas[home] = all;
            areas
        };
        for i in 0..count {
            let area = self.areas[i];
            if area.is_empty() {
                continue;
            }
            self.go(i);
            self.draw_pane(f, area, i == home);
            if area.right() < all.right() {
                let line = Rect::new(area.right(), all.y, 1, all.height);
                let edge = Frame_::new().borders(Borders::LEFT);
                let color = match self.drag == Some(i) {
                    true => Color::Cyan,
                    false => Color::DarkGray,
                };
                f.render_widget(edge.border_style(Style::new().fg(color)), line);
            }
        }
        self.go(home);
        self.draw_over(f);
    }

    fn draw_pane(&mut self, f: &mut Frame, area: Rect, active: bool) {
        let question = self.question_lines(area.width as usize);
        self.clicks.clear();
        self.bar = None;
        // what is being said shows up where it will be written
        let mut before = self.input.clone();
        if let Some(recording) = self.sound.recording.as_ref().filter(|_| active) {
            let said = recording.live.lock().unwrap();
            if !said.is_empty() && !before.is_empty() && !before.ends_with(char::is_whitespace) {
                before.push(' ');
            }
            before += &said;
        }
        let find_label = match (&self.view, self.hit) {
            (None, _) => "find in all chats".into(),
            (_, (_, 0)) => "find in this chat".into(),
            (_, (at, count)) => format!("find in this chat · {} of {count}", at + 1),
        };
        let (label, text, after) = match (&self.saving, &self.find) {
            (Some(path), _) => ("save as", path.as_str(), ""),
            (_, Some(find)) => (find_label.as_str(), find.as_str(), ""),
            _ if active && self.sound.recording.is_some() => {
                ("listening", before.as_str(), self.after.as_str())
            }
            _ if self.peek => ("reply", before.as_str(), self.after.as_str()),
            _ if self.view.is_some() => ("message", before.as_str(), self.after.as_str()),
            _ => ("new chat", before.as_str(), self.after.as_str()),
        };
        let (typed, cursor) = box_lines(
            &readable(text),
            &readable(after),
            area.width.saturating_sub(3).into(),
        );
        let bottom = match question.len() {
            0 => (typed.len().min(BOX) as u16 + 2).min(area.height.saturating_sub(3).max(3)),
            n => (n as u16).min(area.height.saturating_sub(6)).max(3),
        };
        let [head, body, box_, hints] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(bottom),
            Constraint::Length(1),
        ])
        .areas(area);
        let width = body.width as usize;
        let several = self.panes.len() > 1;

        let title = match (&self.view, &self.open) {
            (Some(_), Some(chat)) => format!("ds · {}", readable(&chat.title)),
            _ => {
                let rows = self.ordered();
                let need = rows.iter().filter(|(_, r)| r.needs_input).count();
                let working = rows.iter().filter(|(_, r)| r.working.is_some()).count();
                let done = rows.len() - need - working;
                format!("ds · {need} need input · {working} working · {done} completed")
            }
        };
        // when not all fit, which one this is
        let title = match several && self.areas.iter().any(|a| a.is_empty()) {
            true => format!("[{}/{}] {title}", self.at + 1, self.panes.len()),
            false => title,
        };
        let style = match (several, active) {
            (true, true) => Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            (true, false) => Style::new().add_modifier(Modifier::DIM),
            _ => Style::new().add_modifier(Modifier::BOLD),
        };
        f.render_widget(Line::styled(title, style), head);
        let badge = |on: bool, name: &str, color| {
            let style = Style::new().fg(color).add_modifier(Modifier::BOLD);
            on.then(|| Span::styled(format!(" {name}"), style))
        };
        let badges: Vec<Span> = [
            badge(active && self.auto, "AUTO", Color::Yellow),
            badge(active && self.think, "THINK", Color::Magenta),
            badge(active && self.search, "SEARCH", Color::Cyan),
            badge(active && self.sound.aloud, "ALOUD", Color::Green),
        ]
        .into_iter()
        .flatten()
        .collect();
        let badges = Line::from(badges).alignment(Alignment::Right);
        let wide = (badges.width() as u16).min(head.width);
        let corner = Rect::new(head.right() - wide, head.y, wide, head.height);
        f.render_widget(Clear, corner);
        f.render_widget(badges, corner);

        if self.view.is_some() {
            self.draw_chat(f, body);
        } else {
            let (lines, at, rows) = self.list_lines(width);
            let skip = at.saturating_sub((body.height as usize).saturating_sub(3));
            for (line, id) in rows {
                if let Some(y) = line.checked_sub(skip).filter(|y| *y < body.height.into()) {
                    let area = Rect::new(body.x, body.y + y as u16, body.width, 1);
                    self.clicks.push((area, Click::Open(id)));
                }
            }
            f.render_widget(
                Paragraph::new(lines[skip.min(lines.len())..].to_vec()),
                body,
            );
        }

        if question.is_empty() {
            let edge = match (several, active) {
                (true, true) => Style::new().fg(Color::Cyan),
                (true, false) => Style::new().fg(Color::DarkGray),
                _ => Style::new(),
            };
            let frame = Frame_::new().borders(Borders::ALL).border_style(edge);
            let frame = frame.title(label);
            let inside = frame.inner(box_);
            // the line with the cursor stays in sight
            let skip = (cursor.0 + 1).saturating_sub(inside.height.into());
            let shown: Vec<Line> = typed.into_iter().skip(skip).map(Line::raw).collect();
            f.render_widget(Paragraph::new(shown).block(frame), box_);
            if active && self.help.is_none() && self.languages.is_none() {
                f.set_cursor_position((
                    inside.x + cursor.1 as u16,
                    inside.y + (cursor.0 - skip) as u16,
                ));
            }
        } else {
            f.render_widget(Paragraph::new(question), box_);
        }

        f.render_widget(self.hint(active), hints);
        if active {
            self.draw_offers(f, body);
        }
    }

    /// What lies over everything: the languages and the help.
    fn draw_over(&mut self, f: &mut Frame) {
        if let Some(list) = &self.languages {
            self.draw_languages(f, list);
        }
        if let Some(at) = self.help {
            let area = f.area();
            f.render_widget(Clear, area);
            let frame = Frame_::new()
                .borders(Borders::ALL)
                .title(" help · ↑ ↓ scroll · any other key closes ");
            let inside = frame.inner(area);
            f.render_widget(frame, area);
            let (mut left, right) = (help_lines(KEYS), help_lines(COMMANDS));
            let columns = if inside.width >= COLUMN * 2 {
                vec![left, right]
            } else {
                left.push(Line::default());
                left.extend(right);
                vec![left]
            };
            let longest = columns.iter().map(Vec::len).max().unwrap_or(0);
            let at = at.min(longest.saturating_sub(inside.height.into()));
            self.help = Some(at);
            let areas = Layout::horizontal(vec![Constraint::Fill(1); columns.len()]).split(inside);
            for (lines, area) in columns.into_iter().zip(areas.iter()) {
                f.render_widget(Paragraph::new(lines).scroll((at as u16, 0)), *area);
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
    /// Last, the line of each chat.
    #[allow(clippy::type_complexity)]
    fn list_lines(&self, width: usize) -> (Vec<Line<'static>>, usize, Vec<(usize, String)>) {
        let mut rows = Vec::new();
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
            let found = self.found.iter().find(|f| f.0 == row.id);
            let summary = match (&row.working, found) {
                (_, Some((_, line))) => line.clone(),
                (Some(w), _) => format!("{} {}s", w.step, now.saturating_sub(w.since)),
                (None, _) => row.summary.clone(),
            };
            rows.push((lines.len(), row.id.clone()));
            let age = age(now.saturating_sub(row.updated as u64));
            let title = cut(&readable(&row.title), width / 3);
            let room = width.saturating_sub(title.chars().count() + age.len() + 8);
            let summary = cut(&readable(&summary).replace('\n', " "), room);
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
                for l in wrap(&readable(peek), width.saturating_sub(6)) {
                    lines.push(Line::raw(format!("     │ {l}")));
                }
            }
        }
        if lines.is_empty() && self.find.is_some() {
            lines.push(Line::raw(
                "Nothing found. Website chats count once opened here.",
            ));
        } else if lines.is_empty() {
            lines.push(Line::raw(
                "No chats yet. Type a message and press Enter, or press Ctrl+R and speak.",
            ));
        }
        (lines, at, rows)
    }

    fn draw_chat(&mut self, f: &mut Frame, body: Rect) {
        let width = body.width.saturating_sub(1) as usize; // the scroll bar's column
        let mut page = self.chat_page(width);
        let height = body.height as usize;
        let top = page.lines.len().saturating_sub(height);
        if let Some(find) = self.find.as_deref().filter(|t| !t.is_empty()) {
            let found = matches(&page.lines, find);
            self.hit = (self.hit.0.min(found.len().saturating_sub(1)), found.len());
            let current = found.len().checked_sub(self.hit.0 + 1);
            for (i, pieces) in found.iter().enumerate() {
                let color = match Some(i) == current {
                    true => Color::Yellow,
                    false => Color::DarkGray,
                };
                let style = Style::new().bg(color).fg(match color {
                    Color::Yellow => Color::Black,
                    _ => Color::White,
                });
                for (line, from, to) in pieces {
                    paint(&mut page.lines[*line], *from, *to, style);
                }
            }
            if let (Some(Aim::Match), Some(i)) = (&self.aim, current) {
                self.scroll = top.saturating_sub(found[i][0].0.saturating_sub(height / 3));
                self.aim = None;
            }
        } else {
            self.hit = (0, 0);
        }
        if let Some(Aim::Message(i)) = self.aim {
            let start = page.starts.get(i).copied().unwrap_or(0);
            self.scroll = top.saturating_sub(start);
        } else if self.scroll > 0 && self.tall > 0 && self.ask.is_none() {
            // what is being read stays in place while a reply grows
            self.scroll += page.lines.len().saturating_sub(self.tall);
        }
        // a match in a chat still being loaded is looked for again
        if !matches!(self.aim, Some(Aim::Match)) || !page.starts.is_empty() {
            self.aim = None;
        }
        (self.tall, self.page) = (page.lines.len(), height);
        if self.ask.is_none() {
            self.scroll = self.scroll.min(top); // or the way back down seems stuck
        }
        let start = top.saturating_sub(self.scroll);
        let shown = page.lines.drain(start..).take(height).collect::<Vec<_>>();
        f.render_widget(Paragraph::new(shown), body);
        for (line, x, wide, click) in page.clicks {
            if (start..start + height).contains(&line) && x < width {
                let wide = wide.min(width - x) as u16;
                let y = body.y + (line - start) as u16;
                self.clicks
                    .push((Rect::new(body.x + x as u16, y, wide, 1), click));
            }
        }
        if top == 0 {
            return;
        }
        let side = Rect::new(body.right() - 1, body.y, 1, body.height);
        let mut state = ScrollbarState::new(top + 1).position(start);
        let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None);
        f.render_stateful_widget(bar, side, &mut state);
        self.bar = Some(side);
        if self.scroll > 0 && self.ask.is_none() {
            let text = " ↓ newest ";
            let wide = (text.chars().count() as u16).min(body.width);
            let area = Rect::new(body.x + (body.width - wide) / 2, body.bottom() - 1, wide, 1);
            let style = Style::new()
                .fg(Color::Cyan)
                .add_modifier(Modifier::REVERSED);
            f.render_widget(Line::styled(text, style), area);
            self.clicks.push((area, Click::Newest));
        }
    }

    fn chat_page(&self, width: usize) -> Page {
        let mut page = Page::default();
        let Some(chat) = &self.open else { return page };
        let dim = Style::new().add_modifier(Modifier::DIM);
        if !chat.ours {
            let text = "The history of this chat is not loaded.";
            page.lines.push(Line::raw(text));
        }
        let mut block = 0;
        for (i, m) in chat.messages.iter().enumerate() {
            page.lines.push(Line::raw(""));
            page.starts.push(page.lines.len());
            let folded = self.is_folded(chat, i, false);
            let mark = if folded { "▸" } else { "▾" };
            let first = page.lines.len();
            let more = |n: usize| format!("… {n} more lines");
            match m.who {
                Who::You | Who::Note => {
                    let style = match m.who {
                        Who::You => Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                        _ => dim.fg(Color::Yellow),
                    };
                    let text = readable(&m.text);
                    let count = text.lines().count();
                    let keep = if folded { 3.min(count) } else { count };
                    let lines = text.lines().take(keep);
                    for (n, l) in lines
                        .flat_map(|l| wrap(l, width.saturating_sub(2)))
                        .enumerate()
                    {
                        let edge = match (n, &m.who) {
                            (0, Who::Note) => mark,
                            (0, _) if folded => mark,
                            (_, Who::You) => ">",
                            _ => " ",
                        };
                        page.lines.push(Line::styled(format!("{edge} {l}"), style));
                    }
                    if count > keep {
                        let text = format!("  {}", more(count - keep));
                        page.lines.push(Line::styled(text, dim));
                        let at = page.lines.len() - 1;
                        page.clicks.push((at, 0, width, Click::Fold(i, false)));
                    }
                }
                Who::Reply => {
                    let text = match self.expanded {
                        true => m.text.clone(),
                        false => blocks::fold(&m.text, &chat.code),
                    };
                    let mut head = format!("{mark} DeepSeek");
                    if folded {
                        let line = text.lines().find(|l| !l.trim().is_empty());
                        let line = readable(line.unwrap_or_default());
                        let count = text.lines().count();
                        head += &format!("  {} ({count} lines)", cut(&line, width / 2));
                    }
                    page.lines.push(Line::styled(head, dim));
                    if !text.trim().is_empty() {
                        page.button("copy", Click::Copy(text.clone()));
                    }
                    if !m.think.is_empty() && !folded {
                        let hidden = self.is_folded(chat, i, true);
                        let mark = if hidden { "▸" } else { "▾" };
                        let line = format!("{mark} Thinking ({} lines)", m.think.lines().count());
                        page.clicks
                            .push((page.lines.len(), 0, width, Click::Fold(i, true)));
                        page.lines.push(Line::styled(line, dim));
                        if !hidden {
                            let think = readable(&m.think);
                            let lines = think.lines().flat_map(|l| wrap(l, width));
                            page.lines.extend(lines.map(|l| Line::styled(l, dim)));
                        }
                    }
                    if folded {
                        // its blocks keep their numbers
                        markdown(&text, width, &mut block, None, &mut Page::default());
                    } else {
                        markdown(&readable(&text), width, &mut block, self.picked, &mut page);
                    }
                }
            }
            // the whole first line folds; buttons on it were added later and win
            page.clicks
                .insert(0, (first, 0, width, Click::Fold(i, false)));
            if self.focus == Some(i)
                && let Some(line) = page.lines.get_mut(first)
            {
                let end = line.spans.first().map_or(0, |s| s.content.chars().count());
                paint(line, 0, end, Style::new().add_modifier(Modifier::REVERSED));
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
            page.lines
                .push(Line::styled(line, Style::new().fg(Color::Cyan)));
        } else if self.ask.is_some() {
            page.lines.push(Line::styled(
                format!("{} Waiting for your approval", self.spinner()),
                Style::new().fg(Color::Yellow),
            ));
        }
        page
    }
}

/// Whether this many panes, and the lines between them, have room.
fn fits(wide: u16, count: u16) -> bool {
    (wide + 1) / count > NARROW
}

/// Side by side by their shares; equal if there are none, or if the window
/// shrank so that one would become too narrow.
fn columns(all: Rect, count: usize, shares: &[u16]) -> Vec<Rect> {
    let split = |shares: &[u16]| {
        let sizes = shares.iter().map(|s| Constraint::Fill(*s));
        Layout::horizontal(sizes).spacing(1).split(all).to_vec()
    };
    let shared = split(shares);
    match shares.len() == count && shared.iter().all(|a| a.width >= NARROW) {
        true => shared,
        false => split(&vec![1; count]),
    }
}

/// The typed text with each paste's tag replaced.
fn with_pastes(
    typed: &str,
    pastes: &[(String, String)],
    mut goes: impl FnMut(usize, &str) -> String,
) -> String {
    let mut text = typed.to_string();
    for (i, (tag, pasted)) in pastes.iter().enumerate() {
        if text.contains(tag) {
            text = text.replacen(tag, &goes(i, pasted), 1);
        }
    }
    text
}

/// Puts text on the clipboard: with the desktop's program, or through the
/// terminal, which also works over SSH.
fn copy(text: &str) -> io::Result<()> {
    let set = |name| std::env::var_os(name).is_some();
    let program: Option<&[&str]> = if set("SSH_CONNECTION") {
        None
    } else if cfg!(target_os = "macos") {
        Some(&["pbcopy"])
    } else if set("WAYLAND_DISPLAY") {
        Some(&["wl-copy"])
    } else if set("DISPLAY") {
        Some(&["xclip", "-selection", "clipboard"])
    } else {
        None
    };
    if let Some(line) = program {
        use std::process::{Command, Stdio};
        let child = Command::new(line[0])
            .args(&line[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut child) = child {
            let wrote = child
                .stdin
                .take()
                .map(|mut input| input.write_all(text.as_bytes()));
            if matches!(wrote, Some(Ok(()))) && child.wait().is_ok_and(|s| s.success()) {
                return Ok(());
            }
        }
    }
    let mut out = io::stdout();
    write!(out, "\x1b]52;c;{}\x07", crate::net::base64(text.as_bytes()))?;
    out.flush()
}

/// Every place `text` is in, whatever its case: line, first and last column in
/// characters. A match across a wrapped line has several pieces.
fn matches(lines: &[Line], text: &str) -> Vec<Vec<(usize, usize, usize)>> {
    let low = |c: char| c.to_lowercase().next().unwrap_or(c);
    let wanted: Vec<char> = text.chars().map(low).collect();
    let mut all = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let chars = line.spans.iter().flat_map(|s| s.content.chars());
        all.extend(chars.enumerate().map(|(column, c)| (low(c), i, column)));
    }
    let mut found = Vec::new();
    let mut at = 0;
    while !wanted.is_empty() && at + wanted.len() <= all.len() {
        let here = &all[at..at + wanted.len()];
        if !here.iter().map(|c| c.0).eq(wanted.iter().copied()) {
            at += 1;
            continue;
        }
        let mut pieces: Vec<(usize, usize, usize)> = Vec::new();
        for (_, line, column) in here {
            match pieces.last_mut() {
                Some(last) if last.0 == *line => last.2 = column + 1,
                _ => pieces.push((*line, *column, column + 1)),
            }
        }
        found.push(pieces);
        at += wanted.len();
    }
    found
}

/// Styles some characters of a line.
fn paint(line: &mut Line<'static>, from: usize, to: usize, style: Style) {
    let mut at = 0;
    let mut spans = Vec::new();
    for span in line.spans.drain(..) {
        let count = span.content.chars().count();
        let (a, b) = (
            from.clamp(at, at + count) - at,
            to.clamp(at, at + count) - at,
        );
        let part = |x: usize, y: usize| -> String {
            span.content
                .chars()
                .skip(x)
                .take(y.saturating_sub(x))
                .collect()
        };
        for (text, style) in [
            (part(0, a), span.style),
            (part(a, b), span.style.patch(style)),
            (part(b.max(a), count), span.style),
        ] {
            if !text.is_empty() {
                spans.push(Span::styled(text, style));
            }
        }
        at += count;
    }
    line.spans = spans;
}

/// Headings, code fences, `code` and **bold**.
// ponytail: line by line; a style cut by wrapping is lost.
fn markdown(text: &str, width: usize, block: &mut usize, picked: Option<usize>, page: &mut Page) {
    // the line a block starts on, and its code so far
    let mut open: Option<(usize, String)> = None;
    for line in text.lines() {
        let dim = Style::new().add_modifier(Modifier::DIM);
        if let Some(name) = line.trim_start().strip_prefix("```") {
            match open.take() {
                None => {
                    open = Some((page.lines.len(), String::new()));
                    let name = format!("─── {}", cut(name.trim(), 20));
                    page.lines.push(Line::styled(name, dim));
                }
                Some((start, code)) => {
                    *block += 1;
                    // the button goes on the line above the code
                    let rest = page.lines.split_off(start + 1);
                    page.button("copy", Click::Copy(code));
                    page.lines.extend(rest);
                    page.lines.push(Line::styled("───", dim));
                }
            }
            continue;
        }
        if let Some((_, code)) = &mut open {
            *code += line;
            code.push('\n');
        }
        let fence = open.is_some();
        let out = &mut page.lines;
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

/// The files whose path starts with what was typed after `@`, folders with a `/`.
fn files(root: &Path, typed: &str) -> Vec<String> {
    let (dir, start) = match typed.rfind('/') {
        Some(i) => typed.split_at(i + 1),
        None => ("", typed),
    };
    let mut names: Vec<String> = std::fs::read_dir(root.join(dir))
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let e = e.ok()?;
            let name = e.file_name().into_string().ok()?;
            let end = if e.file_type().ok()?.is_dir() {
                "/"
            } else {
                ""
            };
            // hidden files only when asked for
            let hidden = name.starts_with('.') && !start.starts_with('.');
            (name.starts_with(start) && !hidden).then(|| format!("{dir}{name}{end}"))
        })
        .collect();
    names.sort();
    names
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

/// The text of the message box in lines, and the cursor's line and column.
fn box_lines(before: &str, after: &str, width: usize) -> (Vec<String>, (usize, usize)) {
    let (mut lines, mut column, mut cursor) = (vec![String::new()], 0, (0, 0));
    let end = before.len();
    let mut place = 0;
    for c in before.chars().chain(after.chars()) {
        let wide = Line::raw(c.to_string()).width();
        if c != '\n' && column + wide > width.max(2) {
            // the word begun on this line goes along, unless it fills the line
            let line = lines.last_mut().expect("never empty");
            let at = line.rfind(' ').map_or(line.len(), |i| i + 1);
            let word = line.split_off(at);
            let start = Line::raw(line.as_str()).width();
            column = Line::raw(word.as_str()).width();
            lines.push(word);
            if cursor.0 + 2 == lines.len() && cursor.1 >= start && place > end {
                cursor = (lines.len() - 1, cursor.1 - start);
            }
        }
        if place == end {
            cursor = (lines.len() - 1, column);
        }
        if c == '\n' {
            lines.push(String::new());
            column = 0;
        } else {
            lines.last_mut().expect("never empty").push(c);
            column += wide;
        }
        place += c.len_utf8();
    }
    if place == end {
        cursor = (lines.len() - 1, column);
    }
    (lines, cursor)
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
    fn help_fits_its_columns() {
        for text in [KEYS, COMMANDS] {
            assert!(text.lines().all(|l| l.chars().count() <= COLUMN.into()));
        }
    }

    #[test]
    fn the_box_wraps_and_knows_the_cursor() {
        let lines = |b, a| box_lines(b, a, 4);
        assert_eq!(lines("", ""), (vec!["".into()], (0, 0)));
        assert_eq!(
            lines("abcde", ""),
            (vec!["abcd".into(), "e".into()], (1, 1))
        );
        assert_eq!(lines("ab", "cd"), (vec!["abcd".into()], (0, 2)));
        assert_eq!(lines("a\n", "b"), (vec!["a".into(), "b".into()], (1, 0)));
        // a word moves down whole, and the cursor with it
        assert_eq!(
            lines("a bcd", ""),
            (vec!["a ".into(), "bcd".into()], (1, 3))
        );
        assert_eq!(
            lines("a b", "cd"),
            (vec!["a ".into(), "bcd".into()], (1, 1))
        );
        // wide characters take two columns
        assert_eq!(
            lines("日本", "語"),
            (vec!["日本".into(), "語".into()], (1, 0))
        );
    }

    #[test]
    fn the_list_offers_every_command_of_the_help() {
        let words = COMMANDS.split_whitespace().filter(|w| w.starts_with('/'));
        for word in words {
            assert!(OFFERED.iter().any(|(n, _)| n.trim_end() == word), "{word}");
        }
    }

    #[test]
    fn finds_and_paints_across_wrapped_lines() {
        let mut lines = vec![Line::raw("the borrow "), Line::raw("Checker, the end")];
        let found = matches(&lines, "Borrow checker");
        assert_eq!(found, [vec![(0, 4, 11), (1, 0, 7)]]);
        assert_eq!(matches(&lines, "THE").len(), 2);
        assert!(matches(&lines, "").is_empty());
        let red = Style::new().fg(Color::Red);
        paint(&mut lines[0], 4, 10, red);
        let got: Vec<_> = lines[0]
            .spans
            .iter()
            .map(|s| (&*s.content, s.style))
            .collect();
        let plain = Style::new();
        assert_eq!(got, [("the ", plain), ("borrow", red), (" ", plain)]);
    }

    #[test]
    fn a_code_block_has_a_copy_button() {
        let mut page = Page::default();
        let mut block = 0;
        markdown(
            "Hi\n```rust\nlet a;\n```\nbye",
            40,
            &mut block,
            None,
            &mut page,
        );
        assert_eq!((block, page.lines.len()), (1, 5));
        let (line, x, wide, click) = &page.clicks[0];
        assert_eq!((*line, *wide), (1, 6));
        assert!(page.lines[1].to_string()[..].contains("rust") && *x > 8);
        assert!(matches!(click, Click::Copy(code) if code == "let a;\n"));
    }

    #[test]
    fn panes_share_the_window() {
        let widths = |wide, count, shares: &[u16]| -> Vec<u16> {
            let all = columns(Rect::new(0, 0, wide, 9), count, shares);
            all.iter().map(|a| a.width).collect()
        };
        assert_eq!(widths(121, 2, &[]), [60, 60]);
        assert_eq!(widths(121, 2, &[80, 40]), [80, 40]);
        // the shares hold in a wider window; in a small one all are equal
        assert_eq!(widths(241, 2, &[80, 40]), [160, 80]);
        assert_eq!(widths(71, 2, &[80, 40]), [35, 35]);
        assert!(fits(61, 2) && !fits(60, 2));
    }

    #[test]
    fn helpers() {
        assert_eq!(wrap("aaaa bbbb cccc", 10), ["aaaa bbbb ", "cccc"]);
        assert_eq!(cut("abcdef", 4), "abc…");
        assert_eq!(age(7200), "2h");
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert_eq!(files(root, "Carg"), ["Cargo.lock", "Cargo.toml"]);
        assert_eq!(files(root, "src/net/po"), ["src/net/pow.rs"]);
    }
}
