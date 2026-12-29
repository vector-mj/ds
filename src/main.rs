mod net;
mod store;

use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;

use crossterm::event::{self, Event as Key, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal;

use net::{Client, Event, Message};

const USAGE: &str = "usage: ds login --token | ds doctor [--send]   (--debug logs each call)
Asking questions and `ds agents` are not built yet.";

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let debug = args.iter().any(|a| a == "--debug");
    args.retain(|a| a != "--debug");
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["login", "--token"] => login(),
        ["doctor"] => doctor(debug, false),
        ["doctor", "--send"] => doctor(debug, true),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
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

/// Stops at the first broken call.
fn doctor(debug: bool, send: bool) -> Result<(), String> {
    let token = store::token().ok_or("login: no saved login, run `ds login --token`")?;
    println!("login: saved token found");
    let log = match debug {
        true => Some(store::dir().map_err(|e| e.to_string())?.join("debug.log")),
        false => None,
    };
    let client = Client::new(token, log);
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
