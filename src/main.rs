mod actions;
mod blocks;
mod context;
mod daemon;
mod net;
mod store;
mod ui;

use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crossterm::event::{self, Event as Key, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal;

use net::{Client, Event, Message};

const USAGE: &str = "usage: ds [-f PATH]... \"question\"   (also reads piped text)
       ds agents
       ds login [--token | --cookies FILE] | ds logout | ds doctor [--send]
       --debug logs each call. --browser [NAME] uses a real browser window: chrome (default), chromium,
       edge, brave, vivaldi, opera or firefox.";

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
        ["logout"] => logout(),
        ["doctor"] => doctor(debug, &browser, false),
        ["doctor", "--send"] => doctor(debug, &browser, true),
        ["agents"] => client(debug).and_then(|_| ui::run(debug, browser.clone())),
        ["__daemon"] => client(debug).and_then(|c| daemon::serve(c).map_err(|e| e.to_string())),
        ["login" | "logout" | "doctor" | "agents" | "__daemon", ..] => Err(USAGE.to_string()),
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

/// Splits `-f PATH` from the question; `@path` words also attach.
fn parse<'a>(words: &[&'a str]) -> Result<(Vec<&'a str>, String), String> {
    let (mut files, mut question) = (Vec::new(), Vec::new());
    let mut words = words.iter().copied();
    while let Some(word) = words.next() {
        match word {
            "-f" => files.push(words.next().ok_or(USAGE)?),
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
    Ok((files, question.join(" ")))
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

/// One question, one new chat. Never writes files or runs commands.
fn ask(debug: bool, browser: Option<String>, words: &[&str]) -> Result<(), String> {
    let (files, question) = parse(words)?;
    let mut parts = Vec::new();
    for file in files {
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
                name: "piped input".into(),
                text: piped,
            });
        }
    }
    if question.is_empty() {
        return Err(USAGE.into());
    }
    let client = client(debug)?;
    let client = client.via(browser.as_deref().map(window).transpose()?);
    let mut prompt = context::prompt(&parts, &question);
    if let Some(system) = store::system_prompt() {
        prompt = format!("{system}\n\n{prompt}");
    }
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
    let chat = client.create_session().map_err(|e| e.to_string())?;
    let message = Message {
        chat: &chat,
        parent: None,
        prompt: &prompt,
        think: false,
        search: false,
    };
    let mut out = io::stdout();
    let mut at_line_start = true;
    let result = client.send_message(message, &mut |e| {
        if let Event::Text(t) = e {
            let t = clean(&t);
            at_line_start = t.ends_with('\n') || (t.is_empty() && at_line_start);
            // a closed pipe must not crash; the reply is simply not shown
            let _ = out.write_all(t.as_bytes()).and_then(|()| out.flush());
        }
        true
    });
    if !at_line_start {
        let _ = writeln!(out);
    }
    result.map_err(|e| e.to_string())
}

/// `[y/N]`, asked on the terminal itself since stdin may be a pipe. No terminal means no.
fn confirm(question: &str) -> bool {
    let tty = if cfg!(windows) { "CONIN$" } else { "/dev/tty" };
    let Ok(tty) = std::fs::File::open(tty) else {
        return false;
    };
    eprint!("{question} [y/N] ");
    let mut answer = String::new();
    io::BufReader::new(tty).read_line(&mut answer).is_ok()
        && answer.trim().eq_ignore_ascii_case("y")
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
fn logout() -> Result<(), String> {
    // DeepSeek's own logout call is not in the recording, so it is not made
    let _ = daemon::call(daemon::Request::Quit); // none running is fine
    let failed = store::forget();
    println!("DeepSeek was not told: end the session on the website to cancel the token.");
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
    fn arguments() {
        let (files, question) =
            parse(&["-f", "a", "what", "@Cargo.toml", "@nobody", "--", "-x"]).unwrap();
        assert_eq!(files, ["a", "Cargo.toml"]);
        assert_eq!(question, "what @Cargo.toml @nobody -x");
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
    fn control_sequences_are_removed() {
        assert_eq!(clean("a\x1b[31m\r\n\tb\x07"), "a[31m\n\tb");
    }
}
