mod account;
mod actions;
mod allow;
mod blocks;
mod context;
mod daemon;
mod export;
mod net;
mod sandbox;
mod speech;
mod store;
mod ui;
mod voice;

use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crossterm::event::{self, Event as Key, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal;

use net::{Client, Event, Message};

const USAGE: &str = "\
ds: DeepSeek's web chat in the terminal

Ask
  ds question...                     new chat; also reads piped text
  ds -c question...                  continue the latest chat
  ds :CODE question...               continue one, by code or a word of its title
      -f PATH                        attach a file (repeat for more)
      -k NAME                        send a skill along (see `ds skills`)
      -t, --think                    DeepThink
      -s, --search                   web search

Voice
  ds --say question...               ask, then hear the answer
  ds listen [-c | :CODE] [--say]     ask by speaking
  ds speech [LANGUAGE...]            list the languages it understands, or pick
                                     yours: `ds speech en fa` downloads them
  ds speech remove LANGUAGE          give one up and delete its model
  ds say [:CODE [FILE.wav]]          read the latest reply aloud, or save it
  ds voice [NAME]                    list the voices, or pick one

Chats
  ds agents                          the full screen (? for its keys)
  ds ls [TEXT]                       list the chats and their codes, or those
                                     with TEXT in the title or the messages
  ds export :CODE [FILE.md]          save one as Markdown
  ds stop|continue|delete :CODE
  ds pin :CODE                       again to unpin
  ds rename :CODE new title
  ds delete --all                    every chat

Account
  ds login [--token | --cookies FILE]
  ds logout [--all]                  --all: every device
  ds devices                         where you are signed in
  ds training [on|off]               may DeepSeek train on your chats
  ds export [FILE.zip]               download your data export
  ds doctor [--send]                 check that the calls work

What commands may do
  ds allow [add COMMAND | remove N]  run without asking in auto mode
  ds access [add PATH | remove N]    places outside this folder

Anywhere
  --browser [NAME]                   use a real browser window: chrome (default),
                                     chromium, edge, brave, vivaldi, opera, firefox
  --debug                            log each call
  -h, --help                         this text";

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let debug = args.iter().any(|a| a == "--debug");
    args.retain(|a| a != "--debug");
    let browser = match take_browser(&mut args) {
        Ok(browser) => browser,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match words[..] {
        ["login"] => sign_in(&browser, net::browser_login),
        ["login", "--token"] => login(),
        ["login", "--cookies", file] => {
            sign_in(&browser, |b| net::cookie_login(b, Path::new(file)))
        }
        ["help" | "-h" | "--help"] => {
            let _ = writeln!(io::stdout(), "{USAGE}"); // a closed pipe is fine
            Ok(())
        }
        ["say"] => read_aloud(debug, &browser, None, None),
        ["say", code] if code.starts_with(':') => read_aloud(debug, &browser, Some(code), None),
        ["say", code, file] if code.starts_with(':') && file.ends_with(".wav") => {
            read_aloud(debug, &browser, Some(code), Some(file))
        }
        ["voice"] => direct(debug, &browser).and_then(|api| say_voice(&api, None)),
        ["voice", name] => direct(debug, &browser).and_then(|api| say_voice(&api, Some(name))),
        ["listen", ref rest @ ..] if rest.iter().all(|w| w.starts_with(['-', ':'])) => {
            listen(debug, browser, rest)
        }
        ["speech", "remove", code] if code.len() == 2 || speech::find(code).is_some() => {
            speech::find(code)
                .ok_or_else(|| format!("no language {code:?}: see `ds speech`"))
                .and_then(speech::remove)
                .map(|done| println!("{done}"))
        }
        // two letters are a mistyped code, not a question
        ["speech", ref codes @ ..]
            if codes
                .iter()
                .all(|c| c.len() == 2 || speech::find(c).is_some()) =>
        {
            speech_languages(codes)
        }
        ["logout"] => logout(false),
        ["logout", "--all"] => direct(debug, &browser)
            .and_then(|api| account::logout_all(&api))
            .and_then(|()| logout(true)),
        ["delete", "--all"] => direct(debug, &browser).and_then(|api| account::delete_all(&api)),
        ["devices"] => direct(debug, &browser).and_then(|api| account::devices(&api)),
        ["training"] => direct(debug, &browser).and_then(|api| account::training(&api, None)),
        ["training", set @ ("on" | "off")] => {
            direct(debug, &browser).and_then(|api| account::training(&api, Some(set == "on")))
        }
        ["export"] => {
            direct(debug, &browser).and_then(|api| account::export(&api, "deepseek_data.zip"))
        }
        ["export", path] if path.ends_with(".zip") => {
            direct(debug, &browser).and_then(|api| account::export(&api, path))
        }
        ["export", code] if code.starts_with(':') => export_chat(debug, code, None),
        ["export", code, path] if code.starts_with(':') && path.ends_with(".md") => {
            export_chat(debug, code, Some(path))
        }
        ["ls" | "list"] => list(debug, browser),
        ["ls", ..] => find(debug, browser, &words[1..].join(" ")),
        ["skills"] => list_skills(),
        ["allow"] => allowed(None),
        ["allow", "remove", number] => allowed(Some(number)),
        ["allow", "add", _, ..] => allow_add(&words[2..].join(" ")),
        ["access"] => access(None),
        ["access", verb @ ("add" | "remove"), what] => access(Some((verb, what))),
        ["stop" | "continue" | "pin" | "delete", code] if code.starts_with(':') => {
            manage(debug, browser, words[0], code, String::new())
        }
        ["rename", code, _, ..] if code.starts_with(':') => {
            manage(debug, browser, "rename", code, words[2..].join(" "))
        }
        ["doctor"] => doctor(debug, &browser, false),
        ["doctor", "--send"] => doctor(debug, &browser, true),
        // the screen uploads with this client, so it must not log over the screen
        ["agents"] => client(false).and_then(|c| ui::run(debug, browser.clone(), c)),
        ["__daemon"] => client(debug).and_then(|c| daemon::serve(c).map_err(|e| e.to_string())),
        // anything else is a question, even one that starts with "login" or "doctor"
        _ => ask(debug, browser, &words),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

/// Removes `--browser [NAME]` or `--browser=NAME`. A word that is not a
/// browser's name after a bare `--browser` belongs to the question.
fn take_browser(args: &mut Vec<String>) -> Result<Option<String>, String> {
    let is_flag = |a: &String| a == "--browser" || a.starts_with("--browser=");
    let Some(at) = args.iter().take_while(|a| *a != "--").position(is_flag) else {
        return Ok(None);
    };
    let flag = args.remove(at);
    let name = match flag.strip_prefix("--browser=") {
        Some(name) if net::known_browser(name) => name.to_string(),
        Some(name) => return Err(format!("unknown browser {name:?}\n{USAGE}")),
        None if args.get(at).is_some_and(|w| net::known_browser(w)) => args.remove(at),
        None => "chrome".into(),
    };
    Ok(Some(name))
}

fn window(name: &str) -> Result<net::Browser, String> {
    let profile = store::profile(name).map_err(|e| e.to_string())?;
    Ok(net::Browser::new(name, profile))
}

/// Which chat a question goes to.
#[derive(Debug, PartialEq)]
enum To<'a> {
    New,
    Latest,
    Named(&'a str),
}

/// The files, the question, the chat it is for, DeepThink and Search, and skills.
type Parsed<'a> = (Vec<&'a str>, String, To<'a>, (bool, bool), Vec<String>);

/// Splits the flags from the question; `@path` words also attach.
fn parse<'a>(words: &[&'a str]) -> Result<Parsed<'a>, String> {
    let (mut files, mut question, mut to) = (Vec::new(), Vec::new(), To::New);
    let mut words = words.iter().copied();
    let (mut think, mut search) = (false, false);
    let mut skills = Vec::new();
    while let Some(word) = words.next() {
        match word {
            "-f" => files.push(words.next().ok_or(USAGE)?),
            "-c" => to = To::Latest,
            "-t" | "--think" => think = true,
            "-k" | "--skill" => skills.push(words.next().ok_or(USAGE)?.to_string()),
            "-s" | "--search" => search = true,
            // only before the question: ":wq" inside one is just a word
            w if question.is_empty() && to == To::New && w.len() > 1 && w.starts_with(':') => {
                to = To::Named(&w[1..]);
            }
            "--" => question.extend(words.by_ref()),
            w if w.starts_with('-') && w.len() > 1 => return Err(USAGE.into()),
            w => question.push(w),
        }
    }
    for word in question.iter().copied().flat_map(str::split_whitespace) {
        match word.strip_prefix('@') {
            Some(path) if Path::new(path).exists() => files.push(path),
            _ => {}
        }
    }
    Ok((files, question.join(" "), to, (think, search), skills))
}

/// DeepSeek text is data: no control sequences reach the terminal.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

fn client(debug: bool) -> Result<Client, String> {
    let token = store::token().ok_or("login: no saved login, run `ds login --token`")?;
    let log: Option<PathBuf> = match debug {
        true => Some(store::dir().map_err(|e| e.to_string())?.join("debug.log")),
        false => None,
    };
    Ok(Client::new(token, log))
}

fn say_voice(api: &Client, name: Option<&str>) -> Result<(), String> {
    println!("{}", voice::choose(api, name)?);
    Ok(())
}

/// The latest reply of a chat, to the speakers or a file.
fn read_aloud(
    debug: bool,
    browser: &Option<String>,
    code: Option<&str>,
    file: Option<&str>,
) -> Result<(), String> {
    let api = direct(debug, browser)?;
    daemon::ensure(debug)?;
    let to = code.map_or(To::Latest, |c| To::Named(&c[1..]));
    let chat = find_chat(&to)?.ok_or("no such chat")?;
    match file {
        Some(file) => voice::save(&api, &chat, Path::new(file)),
        None => voice::say(&api, &chat, &AtomicBool::new(false)),
    }
}

/// `ds speech` lists the languages; with some, downloads what they need.
fn speech_languages(codes: &[&str]) -> Result<(), String> {
    if codes.is_empty() {
        let picked = speech::picked();
        let mut out = io::stdout();
        let mut here = Vec::new();
        for l in speech::listed() {
            let mark = if picked.contains(&l) { "*" } else { " " };
            let size = speech::on_disk(l).map_or(String::new(), |bytes| {
                here.push(l.code);
                format!("downloaded, {} MB", bytes.div_ceil(1_000_000))
            });
            let line = format!("{mark} {:<12} {:<24} {size}", l.code, l.name);
            let _ = writeln!(out, "{}", line.trim_end());
        }
        let here = match here.is_empty() {
            true => "none".into(),
            false => here.join(" "),
        };
        eprintln!("\nDownloaded: {here}   (* are the ones you speak)");
        eprintln!("ds speech CODE... picks yours, ds speech remove CODE deletes one");
        return Ok(());
    }
    let languages = codes
        .iter()
        .map(|c| speech::find(c).ok_or_else(|| format!("no language {c:?}: see `ds speech`")))
        .collect::<Result<Vec<_>, _>>()?;
    let size = speech::download_size(&languages);
    if size > 0 {
        eprintln!("downloading {} MB", size.div_ceil(1_000_000));
    }
    let (shown, mut last) = (io::stderr().is_terminal(), None);
    let done = speech::set_up(&languages, &mut |percent| {
        if shown && last != Some(percent) {
            eprint!("\r{}", bar(percent));
            last = Some(percent);
        }
    });
    if last.is_some() {
        eprintln!();
    }
    println!("{}", done?);
    Ok(())
}

/// A question spoken into the microphone, shown before it is sent.
fn listen(debug: bool, browser: Option<String>, flags: &[&str]) -> Result<(), String> {
    client(debug)?; // a missing login is said before anything is recorded
    let terminal = "`ds listen` needs a terminal";
    if !voice::ready() {
        let said =
            line("Which languages do you speak? (`ds speech` lists them)\nFor example: en fa\n> ");
        let said = said.ok_or(terminal)?;
        speech_languages(&said.split_whitespace().collect::<Vec<_>>())?;
        if !voice::ready() {
            return Ok(()); // just Enter: the list was shown
        }
    }
    let recording = voice::Recording::start()?;
    let stop = AtomicBool::new(false);
    let live = recording.live.clone();
    let stopped = std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut shown = String::new();
            while !stop.load(Ordering::Relaxed) {
                let said = clean(&live.lock().unwrap());
                if said != shown {
                    let width = terminal::size().map_or(80, |(w, _)| w as usize);
                    eprint!("\r\x1b[K{}", end_of(&said, width.saturating_sub(1)));
                    shown = said;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let stopped = line("● Recording. Press Enter to stop.\n");
        stop.store(true, Ordering::Relaxed);
        stopped
    });
    if stopped.is_none() {
        recording.cancel();
        return Err(terminal.into());
    }
    let text = recording.text()?;
    let answer = line(&format!("> {text}\nEnter sends it, n drops it: "));
    if !answer.is_some_and(|a| matches!(a.to_lowercase().as_str(), "" | "y" | "yes")) {
        return Err("Nothing was sent.".into());
    }
    let mut words = flags.to_vec();
    words.push(&text);
    ask(debug, browser, &words)
}

/// The end of a text that fits in this many columns.
fn end_of(text: &str, width: usize) -> String {
    let (mut start, mut room) = (text.len(), width);
    for (i, c) in text.char_indices().rev() {
        let wide = ratatui::text::Line::raw(c.to_string()).width();
        if wide > room {
            break;
        }
        room -= wide;
        start = i;
    }
    text[start..].to_string()
}

/// A line typed on the terminal itself, since stdin may be a pipe. None without one.
fn line(prompt: &str) -> Option<String> {
    let tty = if cfg!(windows) { "CONIN$" } else { "/dev/tty" };
    let tty = std::fs::File::open(tty).ok()?;
    eprint!("{prompt}");
    let mut typed = String::new();
    match io::BufReader::new(tty).read_line(&mut typed) {
        Ok(1..) => Some(typed.trim().into()),
        _ => None, // Ctrl+D is not Enter
    }
}

/// For account commands, which are only ever sent directly.
fn direct(debug: bool, browser: &Option<String>) -> Result<Client, String> {
    match browser {
        Some(_) => Err("this command does not work with --browser".into()),
        None => client(debug),
    }
}

/// What piped text is called.
const PIPED: &str = "piped input";

/// One question, one new chat. Never writes files or runs commands.
fn ask(debug: bool, browser: Option<String>, words: &[&str]) -> Result<(), String> {
    let aloud = words.contains(&"--say");
    let words: Vec<&str> = words.iter().copied().filter(|w| *w != "--say").collect();
    let words = &words[..];
    let (files, question, to, (think, search), skills) = parse(words)?;
    if browser.is_some() && (think || search) {
        eprintln!("--think and --search are ignored with --browser: the page has its own switches");
    }
    let mut parts = Vec::new();
    let mut uploads = Vec::new();
    for file in files {
        if let Some(mime) = context::upload_type(Path::new(file)) {
            uploads.push((Path::new(file), mime));
            continue;
        }
        let (found, skipped) = context::gather(Path::new(file))?;
        parts.extend(found);
        for name in skipped {
            eprintln!("left out, not text: {name}");
        }
    }
    if !io::stdin().is_terminal() {
        let mut piped = String::new();
        io::stdin()
            .take(context::LIMIT as u64 + 1)
            .read_to_string(&mut piped)
            .map_err(|e| format!("piped input: {e}"))?;
        if !piped.is_empty() {
            parts.push(context::Part {
                name: PIPED.into(),
                text: piped,
            });
        }
    }
    if question.is_empty() {
        return Err(USAGE.into());
    }
    let api = client(debug)?; // a missing login is said before anything starts
    daemon::ensure(debug)?;
    let chat = find_chat(&to)?;
    let above = store::skill_text(&store::skills_dir().map_err(|e| e.to_string())?, &skills)?;
    let mut prompt = above.clone() + &context::prompt(&parts, &question);
    if prompt.len() > context::LIMIT {
        return Err(format!(
            "too large: one message holds {} characters",
            context::LIMIT
        ));
    }
    for p in &parts {
        eprintln!("attached: {} ({} bytes)", p.name, p.text.len());
    }
    if !parts.is_empty() {
        eprintln!("sending {} bytes", prompt.len());
    }
    let secrets: Vec<&str> = parts
        .iter()
        .filter(|p| context::looks_secret(p))
        .map(|p| p.name.as_str())
        .collect();
    if !secrets.is_empty()
        && !confirm(&format!(
            "These may hold secrets: {}. Send?",
            secrets.join(", ")
        ))
    {
        return Err("Nothing was sent.".into());
    }
    let mut names: String = parts.iter().map(|p| format!(" [{}]", p.name)).collect();
    let api = api.via(browser.as_deref().map(window).transpose()?);
    let mut ids = Vec::new();
    for (path, mime) in uploads {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let bytes = std::fs::read(path).map_err(|e| format!("{name}: {e}"))?;
        ids.push(upload(&api, &name, mime, &bytes)?);
        names += &format!(" [{name}]");
    }
    let piped = |p: &context::Part| p.name == PIPED && context::is_long(&p.text);
    if browser.is_none()
        && let Some(part) = parts.iter().find(|p| piped(p))
    {
        match upload(&api, "piped.txt", "text/plain", part.text.as_bytes()) {
            Ok(id) => {
                ids.push(id);
                parts.retain(|p| !piped(p));
                prompt = above + &context::prompt(&parts, &question);
            }
            Err(why) => eprintln!("sent inside the message instead: {why}"),
        }
    }
    let sent = daemon::call(daemon::Request::Send {
        chat,
        prompt,
        shown: format!("{question}{names}"),
        dir: std::env::current_dir().map_err(|e| e.to_string())?,
        think,
        search,
        browser,
        plain: true,
        files: ids,
        skills,
    })
    .map_err(|e| format!("background process: {e}"))?;
    match (sent.error, sent.sent) {
        (None, Some(id)) => {
            follow(id.clone())?;
            match aloud {
                true => voice::say(&client(debug)?, &id, &AtomicBool::new(false)),
                false => Ok(()),
            }
        }
        (error, _) => Err(error.unwrap_or_else(|| "nothing was sent".into())),
    }
}

/// The chats that can be continued, newest first.
fn chats() -> Result<Vec<daemon::Row>, String> {
    let rows = daemon::call(daemon::Request::State { open: None })
        .map_err(|e| e.to_string())?
        .rows;
    Ok(rows)
}

fn list(debug: bool, browser: Option<String>) -> Result<(), String> {
    client(debug)?;
    daemon::ensure(debug)?;
    // chats made on the website too; without a connection, what is known
    let got = daemon::call(daemon::Request::Refresh { browser }).map_err(|e| e.to_string())?;
    if let Some(error) = got.error {
        eprintln!("list not refreshed: {error}");
    }
    let mut out = io::stdout();
    for chat in chats()?.iter().take(20) {
        let _ = writeln!(
            out,
            ":{}  {}{}",
            chat.code,
            if chat.pinned { "* " } else { "" },
            clean(&chat.title).replace('\n', " ")
        );
    }
    Ok(())
}

/// `ds ls TEXT`: titles, and the messages of chats used here.
fn find(debug: bool, browser: Option<String>, text: &str) -> Result<(), String> {
    client(debug)?;
    daemon::ensure(debug)?;
    // for new titles; without a connection, what is known
    let _ = daemon::call(daemon::Request::Refresh { browser });
    let got = daemon::call(daemon::Request::Find { text: text.into() });
    let got = got.map_err(|e| e.to_string())?;
    let mut out = io::stdout();
    let mut none = true;
    for chat in &got.rows {
        let line = got.found.iter().find(|(id, _)| *id == chat.id);
        if line.is_none() && !chat.title.to_lowercase().contains(&text.to_lowercase()) {
            continue;
        }
        none = false;
        let title = clean(&chat.title).replace('\n', " ");
        let _ = writeln!(out, ":{}  {title}", chat.code);
        if let Some((_, line)) = line {
            let _ = writeln!(out, "       {}", clean(line).trim());
        }
    }
    match none {
        true => Err(format!(
            "no chat holds {text:?} (website chats count once opened here)"
        )),
        false => Ok(()),
    }
}

fn export_chat(debug: bool, code: &str, path: Option<&str>) -> Result<(), String> {
    client(debug)?;
    daemon::ensure(debug)?;
    let id = find_chat(&To::Named(&code[1..]))?;
    let got = daemon::call(daemon::Request::State { open: id }).map_err(|e| e.to_string())?;
    let chat = got.open.ok_or("no such chat")?;
    let path = export::save(&chat, Path::new(""), path)
        .map_err(|why| got.error.map_or(why.clone(), |e| format!("{why}: {e}")))?;
    println!("saved {}", path.display());
    Ok(())
}

/// A progress bar, the same everywhere.
fn bar(percent: u64) -> String {
    let full = (percent.min(100) / 5) as usize;
    format!(
        "{}{} {percent:>3}%",
        "█".repeat(full),
        "░".repeat(20 - full)
    )
}

/// Uploads with a bar on the terminal.
fn upload(api: &Client, name: &str, mime: &str, bytes: &[u8]) -> Result<String, String> {
    eprintln!("uploading: {name} ({} bytes)", bytes.len());
    let percent = AtomicU64::new(0);
    std::thread::scope(|scope| {
        let job = scope.spawn(|| api.upload(name, mime, bytes, &percent));
        while io::stderr().is_terminal() && !job.is_finished() {
            let done = percent.load(Ordering::Relaxed);
            let shown = match done {
                0 => "preparing…".into(),
                100 => "DeepSeek is reading it…".into(),
                _ => bar(done),
            };
            eprint!("\r\x1b[K{shown}");
            std::thread::sleep(Duration::from_millis(100));
        }
        if io::stderr().is_terminal() {
            eprint!("\r\x1b[K");
        }
        match job.join() {
            Ok(sent) => sent.map_err(|e| e.to_string()),
            Err(_) => Err("the upload was lost".into()),
        }
    })
}

/// `ds stop|continue|pin|delete|rename :CODE`
fn manage(
    debug: bool,
    browser: Option<String>,
    what: &str,
    code: &str,
    title: String,
) -> Result<(), String> {
    client(debug)?;
    daemon::ensure(debug)?;
    let chat = find_chat(&To::Named(&code[1..]))?.ok_or("no such chat")?;
    let name = chats()?
        .into_iter()
        .find(|r| r.id == chat)
        .map_or_else(String::new, |r| clean(&r.title));
    let request = match what {
        "stop" => daemon::Request::Stop { chat: chat.clone() },
        "continue" => daemon::Request::Continue {
            chat: chat.clone(),
            browser,
        },
        "pin" => daemon::Request::Pin {
            chat: chat.clone(),
            browser,
        },
        "rename" => daemon::Request::Rename {
            chat: chat.clone(),
            title,
            browser,
        },
        _ => {
            if !confirm(&format!("Delete \"{name}\" from DeepSeek for good?")) {
                return Err("Nothing was deleted.".into());
            }
            for left in (1..=5).rev() {
                eprint!("\r\x1b[KDeleting in {left}… Ctrl+C keeps it");
                std::thread::sleep(Duration::from_secs(1));
            }
            eprintln!("\r\x1b[K");
            daemon::Request::Delete {
                chat: chat.clone(),
                browser,
            }
        }
    };
    let reply = daemon::call(request).map_err(|e| format!("background process: {e}"))?;
    if let Some(error) = reply.error {
        return Err(error);
    }
    if what == "continue" {
        return follow(chat);
    }
    let done = match what {
        "stop" => "stopped",
        "rename" => "renamed",
        "delete" => "deleted",
        _ if reply.rows.iter().any(|r| r.id == chat && r.pinned) => "pinned",
        _ => "unpinned",
    };
    let _ = writeln!(io::stdout(), "{done}: {name}");
    Ok(())
}

fn allow_add(command: &str) -> Result<(), String> {
    let file = allow::Allow::file()?;
    let mut list = allow::Allow::load(&file);
    let dir = std::env::current_dir().map_err(|e| e.to_string())?;
    list.add(&dir, command)?;
    list.save(&file)
}

/// `ds access`: what commands may use outside the current folder.
fn access(change: Option<(&str, &str)>) -> Result<(), String> {
    let file = allow::Allow::file()?;
    let mut list = allow::Allow::load(&file);
    let dir = std::env::current_dir().map_err(|e| e.to_string())?;
    match change {
        Some(("add", path)) => {
            list.grant(&dir, path)?;
            list.save(&file)
        }
        Some((_, number)) => {
            list.revoke(&dir, number)?;
            list.save(&file)
        }
        None => {
            for (i, path) in list.granted(&dir).iter().enumerate() {
                let path = clean(&path.display().to_string());
                let _ = writeln!(io::stdout(), "{}  {path}", i + 1);
            }
            Ok(())
        }
    }
}

/// `ds allow`: what auto mode runs without asking.
fn allowed(remove: Option<&str>) -> Result<(), String> {
    let file = allow::Allow::file()?;
    let mut list = allow::Allow::load(&file);
    let mut out = io::stdout();
    if let Some(number) = remove {
        let gone = list.remove(number)?;
        list.save(&file)?;
        let _ = writeln!(out, "removed: {}", clean(&gone.command));
        return Ok(());
    }
    for (i, e) in list.entries.iter().enumerate() {
        let dir = e.dir.display().to_string();
        let _ = writeln!(out, "{}  {}  ({})", i + 1, clean(&e.command), clean(&dir));
    }
    Ok(())
}

fn list_skills() -> Result<(), String> {
    let dir = store::skills_dir().map_err(|e| e.to_string())?;
    let names = store::skills(&dir);
    if names.is_empty() {
        eprintln!("no skills yet: add NAME.md files in {}", dir.display());
    }
    let mut out = io::stdout();
    for name in names {
        let _ = writeln!(out, "{}", clean(&name));
    }
    Ok(())
}

fn find_chat(to: &To) -> Result<Option<String>, String> {
    if *to == To::New {
        return Ok(None);
    }
    let rows = chats()?;
    let chats: Vec<_> = rows
        .iter()
        .map(|r| (r.id.as_str(), r.code.as_str(), r.title.as_str()))
        .collect();
    match_chat(&chats, to).map(Some)
}

/// `chats` are `(id, code, title)`, newest first.
fn match_chat(chats: &[(&str, &str, &str)], to: &To) -> Result<String, String> {
    let none = "ds can only continue chats it started on this computer (see `ds ls`)";
    let To::Named(name) = to else {
        return chats
            .first()
            .map(|c| c.0.into())
            .ok_or_else(|| format!("no chat yet: {none}"));
    };
    let wanted = name.to_lowercase();
    if let Some(chat) = chats
        .iter()
        .find(|c| c.1 == wanted || c.0 == *name || c.2.to_lowercase() == wanted)
    {
        return Ok(chat.0.into());
    }
    let part: Vec<_> = chats
        .iter()
        .filter(|c| c.2.to_lowercase().contains(&wanted))
        .collect();
    match part[..] {
        [one] => Ok(one.0.into()),
        [] => Err(format!(
            "no chat called {name:?}: {none}. To ask about it, start with `--`"
        )),
        _ => {
            let list: Vec<String> = part
                .iter()
                .map(|c| format!("  :{}  {}", c.1, clean(c.2)))
                .collect();
            Err(format!(
                "{name:?} matches several chats:\n{}",
                list.join("\n")
            ))
        }
    }
}

/// Prints the reply as the background process receives it.
fn follow(id: String) -> Result<(), String> {
    let mut out = io::stdout();
    let (mut printed, mut at_line_start) = (0, true);
    loop {
        let request = daemon::Request::State {
            open: Some(id.clone()),
        };
        let state = daemon::call(request).map_err(|e| format!("background process: {e}"))?;
        let chat = state.open.ok_or("the chat is gone")?;
        // what came after the last message of ours
        let from = chat
            .messages
            .iter()
            .rposition(|m| m.who == daemon::Who::You)
            .map_or(0, |i| i + 1);
        let answer = &chat.messages[from..];
        let text = answer
            .iter()
            .rfind(|m| m.who == daemon::Who::Reply)
            .map_or("", |m| m.text.as_str());
        if let Some(new) = text.get(printed..).filter(|n| !n.is_empty()) {
            printed = text.len();
            at_line_start = new.ends_with('\n');
            // a closed pipe must not crash; the reply is simply not shown
            let _ = out.write_all(new.as_bytes()).and_then(|()| out.flush());
        }
        if chat.work.is_none() {
            if !at_line_start {
                let _ = writeln!(out);
            }
            if let Some(note) = answer
                .iter()
                .rev()
                .take_while(|m| m.who != daemon::Who::Reply)
                .find(|m| m.who == daemon::Who::Note)
            {
                return Err(clean(&note.text));
            }
            if io::stderr().is_terminal() {
                eprintln!("(continue: ds -c ...   or   ds :{} ...)", chat.code);
            }
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// `[y/N]`. No terminal means no.
fn confirm(question: &str) -> bool {
    line(&format!("{question} [y/N] ")).is_some_and(|a| a.eq_ignore_ascii_case("y"))
}

/// Reads a line without showing it.
fn hidden_line() -> io::Result<String> {
    let mut line = String::new();
    if !io::stdin().is_terminal() {
        io::stdin().read_line(&mut line)?;
        return Ok(line);
    }
    eprint!("Paste the token (it stays hidden), then Enter: ");
    io::stderr().flush()?;
    terminal::enable_raw_mode()?;
    let read = loop {
        match event::read() {
            Ok(Key::Key(k)) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Enter => break Ok(()),
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    break Err(io::Error::other("cancelled"));
                }
                KeyCode::Char(c) => line.push(c),
                KeyCode::Backspace => {
                    line.pop();
                }
                _ => {}
            },
            Ok(_) => {}
            Err(e) => break Err(e),
        }
    };
    terminal::disable_raw_mode()?;
    eprintln!();
    read.map(|()| line)
}

fn login() -> Result<(), String> {
    let input = hidden_line().map_err(|e| e.to_string())?;
    let token = store::clean_token(&input).ok_or("That is not a token; nothing was saved.")?;
    store::save_token(&token).map_err(|e| format!("could not save the login: {e}"))?;
    println!("Saved. Check it with `ds doctor`.");
    Ok(())
}

/// Signs in through the Chrome profile and keeps only the token.
fn sign_in(
    browser: &Option<String>,
    with: impl FnOnce(&net::Browser) -> Result<String, net::Error>,
) -> Result<(), String> {
    let window = window(browser.as_deref().unwrap_or("chrome"))?;
    let entry = with(&window).map_err(|e| e.to_string())?;
    let token =
        store::clean_token(&entry).ok_or("The site holds no login token; nothing was saved.")?;
    store::save_token(&token).map_err(|e| format!("could not save the login: {e}"))?;
    println!("Signed in. Check it with `ds doctor`.");
    Ok(())
}

/// Stops the background process and removes what is kept here.
/// `ended`: DeepSeek has already cancelled the token.
fn logout(ended: bool) -> Result<(), String> {
    let _ = daemon::call(daemon::Request::Quit); // none running is fine
    let failed = store::forget();
    if !ended {
        // the recording only has signing out everywhere, not one session
        println!("DeepSeek was not told: `ds logout --all` or the website cancels the token.");
    }
    if failed.is_empty() {
        println!(
            "Removed the saved login, the browser profiles and the saved chats. system.md is kept."
        );
        Ok(())
    } else {
        Err(format!("Could not remove: {}", failed.join(", ")))
    }
}

/// Stops at the first broken call.
fn doctor(debug: bool, browser: &Option<String>, send: bool) -> Result<(), String> {
    let client = client(debug)?.via(browser.as_deref().map(window).transpose()?);
    println!("login: saved token found");
    let sessions = client.list_sessions().map_err(|e| e.to_string())?;
    println!(
        "session list: ok ({} chats on the first page)",
        sessions.len()
    );
    println!("history: not checked, the recording does not include it yet");
    client.check_pow().map_err(|e| e.to_string())?;
    println!("proof of work: ok");
    if !send {
        println!("No message was sent. `ds doctor --send` creates a chat and sends one.");
        return Ok(());
    }
    let chat = client.create_session().map_err(|e| e.to_string())?;
    println!("create chat: ok");
    let mut reply = String::new();
    let message = Message {
        chat: &chat,
        parent: None,
        prompt: "Reply with the single word: ok",
        think: false,
        search: false,
        files: &[],
    };
    client
        .send_message(message, &mut |e| {
            if let Event::Text(t) = e {
                reply += &t;
            }
            true
        })
        .map_err(|e| e.to_string())?;
    let shown: String = reply
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    println!("send message: ok, reply: {shown}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn think_and_search_flags() {
        for words in [["-t", "-s", "hi"], ["--search", "--think", "hi"]] {
            let parsed = parse(&words).unwrap();
            assert_eq!((parsed.1.as_str(), parsed.3), ("hi", (true, true)));
        }
        assert_eq!(
            parse(&["what", "does", "--", "-s"]).unwrap().3,
            (false, false)
        );
    }

    #[test]
    fn arguments() {
        let (files, question, to, ..) =
            parse(&["-f", "a", "what", "@Cargo.toml", "@nobody", "--", "-x"]).unwrap();
        assert_eq!(files, ["a", "Cargo.toml"]);
        assert_eq!(question, "what @Cargo.toml @nobody -x");
        assert_eq!(to, To::New);
        assert_eq!(parse(&["-c", "and", "then?"]).unwrap().2, To::Latest);
        assert_eq!(parse(&[":k3x9", "hi"]).unwrap().2, To::Named("k3x9"));
        assert_eq!(parse(&["what", "is", ":wq"]).unwrap().2, To::New);
        assert!(parse(&["--nope"]).is_err());
        assert!(parse(&["-f"]).is_err());
    }

    #[test]
    fn browser_flag() {
        let take = |words: &[&str]| {
            let mut args: Vec<String> = words.iter().map(|w| w.to_string()).collect();
            take_browser(&mut args).map(|b| (b, args.join(" ")))
        };
        let some = |b: &str, rest: &str| Ok((Some(b.to_string()), rest.to_string()));
        assert_eq!(take(&["--browser", "firefox", "hi"]), some("firefox", "hi"));
        assert_eq!(take(&["--browser=edge", "hi"]), some("edge", "hi"));
        assert_eq!(take(&["--browser", "why?"]), some("chrome", "why?"));
        assert_eq!(
            take(&["--", "--browser"]),
            Ok((None, "-- --browser".into()))
        );
        assert!(take(&["--browser=lynx"]).is_err());
    }

    #[test]
    fn bars_and_ends_fit() {
        assert_eq!(bar(0), format!("{}   0%", "░".repeat(20)));
        assert_eq!(bar(100), format!("{} 100%", "█".repeat(20)));
        assert_eq!(end_of("hello", 3), "llo");
        assert_eq!(end_of("日本語", 5), "本語");
    }

    #[test]
    fn chats_by_code_or_name() {
        let chats = [
            ("id2", "b7q1", "Rust errors"),
            ("id1", "k3x9", "Rust traits"),
        ];
        let find = |name| match_chat(&chats, &To::Named(name));
        assert_eq!(match_chat(&chats, &To::Latest).unwrap(), "id2");
        assert_eq!(find("k3x9").unwrap(), "id1");
        assert_eq!(find("rust TRAITS").unwrap(), "id1");
        assert_eq!(find("error").unwrap(), "id2");
        assert!(find("rust").unwrap_err().contains("several"));
        assert!(find("python").is_err());
        assert!(match_chat(&[], &To::Latest).is_err());
    }

    #[test]
    fn control_sequences_are_removed() {
        assert_eq!(clean("a\x1b[31m\r\n\tb\x07"), "a[31m\n\tb");
    }
}
