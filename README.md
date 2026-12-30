# ds

A terminal client for DeepSeek's free web chat.

> **Account risk.** DeepSeek's [terms of use](https://cdn.deepseek.com/policies/en-US/deepseek-terms-of-use.html)
> restrict automated use and allow them to close accounts. Neither mode of `ds`
> (direct requests or the browser window) is guaranteed to go unnoticed. Using a
> spare account is safer. `ds` does not pretend to be a browser and does not
> solve CAPTCHAs.

## Install

Download the program for your system from the releases page, check it against
`SHA256SUMS`, and put it on your `PATH` as `ds` (`ds.exe` on Windows).

| System | File |
|---|---|
| Linux x86-64 | `ds-x86_64-unknown-linux-musl` |
| Linux ARM64 | `ds-aarch64-unknown-linux-musl` |
| Windows x86-64 | `ds-x86_64-pc-windows-msvc.exe` |
| Windows ARM64 | `ds-aarch64-pc-windows-msvc.exe` |
| Mac, Apple silicon | `ds-aarch64-apple-darwin` |
| Mac, Intel | `ds-x86_64-apple-darwin` |

On Linux and Mac, `chmod +x` it. The Mac programs are not signed: run
`xattr -d com.apple.quarantine ds` once, or macOS refuses to open it. **The Windows programs are unsigned**, so Windows
SmartScreen may warn you before the first run.

From source: `cargo build --release`.

## Log in and out

- `ds login` opens Chrome (or `--browser NAME`) with its own `ds` profile. Sign in, then close the
  window; `ds` reopens it briefly to read the login token.
- `ds login --token` asks for the token with a hidden prompt. In your browser,
  on chat.deepseek.com, it is the `userToken` entry in local storage. This works
  without a desktop.
- `ds login --cookies FILE` loads DeepSeek cookies (`cookies.txt` or JSON) into
  the browser profiles and reads the token from the site.
- `ds logout` removes the token, the browser profiles and the saved chats, and
  keeps your `system.md`. It does **not** end the session at DeepSeek; do that
  on the website.

Files live in `~/.config/ds` (`%APPDATA%\ds` on Windows).

## Use

```
ds Hey how are you?              # new chat, streams the answer, exits
ds -f main.rs "explain this"     # with a file or folder (or @path in the question)
ds -s what is new in Rust       # with Search; -t for DeepThink (not with --browser)
ds -c and why is that?          # continue your latest chat
ds :k3x9 show an example        # continue one, by the code shown after it
ds :rust show an example        # or by a word of its title
ds ls                           # the chats and their codes (also: ds list)
cat error.log | ds "why?"        # with piped text
ds agents                        # all your chats; press ? for the keys
ds doctor                        # which DeepSeek call is broken, if any
```

One-shot questions are kept by the background process, so they also appear in
`ds agents`. Only chats started by `ds` on this computer can be continued.
Ctrl+C stops the printing, not the reply.

`ds` cannot type into your shell. In zsh, this pre-fills the next line after
each answer:

```sh
ds() { command ds "$@" && [[ -t 1 && $1 != (agents|login|logout|doctor|ls|list|skills) ]] && print -z "ds -c " }
```

Quotes are optional, but your shell reads the line before `ds` does. Quote
questions containing `' " ; & | < > ( ) $` or a backquote. In zsh a `?` or `*`
needs quotes too, unless you add `alias ds='noglob ds'`.

`--browser [NAME]` uses a real browser window instead of direct requests, where
you can solve any human check. `NAME` is `chrome` (the default), `chromium`,
`edge`, `brave`, `vivaldi`, `opera` or `firefox`, as in
`ds --browser firefox "question"`. In this mode every call to DeepSeek is made
by the browser itself, with its own identity, cookies and login; `ds` changes
none of it. Sign that browser in first with `ds login --browser NAME`. It needs
a desktop.

- Firefox tells websites it is being automated (`navigator.webdriver`), and `ds`
  does not hide that. Its replies appear all at once instead of streaming.
- The page's own thinking and search switches apply, not `/think` or `/search`.

`--debug` logs each direct call to `debug.log`.

`system.md` in the config folder holds your own instructions; `/system` edits it.

## Approvals

**A command from a reply never runs without your `y`.** You see the exact text,
one command at a time, also in auto mode. No flag, setting or environment
variable skips this, and without a terminal the answer is no.

Auto mode (`Shift+Tab`, off by default) only lets new, non-hidden files be
written without asking. Edits, overwrites and hidden files always ask. Paths
outside the folder the chat started in, and anything inside `.git`, are refused.
`ds "question"` never writes files or runs commands.

## Your own commands

In an open chat in `ds agents`, a line starting with `!` runs on your machine, in
the chat's folder, at once: `!python3 hello.py`. The output appears in the chat,
and `ds` asks before sending it to DeepSeek. It cannot take keyboard input.

## Dangerous commands

A command DeepSeek asks to run gets a red `⚠ DANGER` line above `Run?` when its
words suggest it deletes, overwrites, sends data, needs administrator rights and
the like. It is a hint, not a filter: read the command even without it.

## Commands that run without asking

Answer `a` at `Run? [y/N/a=always]` to run a command and allow it from then on,
in that folder. In auto mode (Shift+Tab) an allowed command then runs with no
question, shown as `Auto-ran`; its output is still only sent after you agree.

```
/allow                 # what is allowed here
/allow cargo test      # that exact command
/allow git log *       # anything starting so, without ; | & > < $ ( )
/allow remove 2
ds allow               # all folders; also ds allow remove 2
```

A command marked `⚠ DANGER` is always asked, and so is the next command after
DeepSeek changes a file there. An allowed command runs code from your project, so
use this only where you could undo damage.

## Commands stay in their folder

On Linux, a command DeepSeek asks for can read and write only the chat's folder
and `/tmp`, and read system folders such as `/usr` and `/etc`. The kernel
enforces this. Give it another place when it needs one:

```
/access ~/.cargo       # for this folder's commands, read and write
/access                # list
/access remove 1
```

At `Run?`, a named path outside is shown, and `g` gives access and runs. This
limits files only, not the network or local services, so it guards against
mistakes, not a determined attack. Your own `!` commands are not limited.
Windows and macOS have no such limit.

## Stop, pin, rename, delete

In `ds agents`, Ctrl+X asks DeepSeek to stop writing and `/continue` asks for the
rest. Ctrl+T pins or unpins a chat on DeepSeek. `/rename TITLE`
renames the open chat. `/delete` removes it from DeepSeek
for good, after you type `/delete yes`.

The same from the shell: `ds stop :CODE`, `ds continue :CODE`, `ds pin :CODE`,
`ds rename :CODE new title`, `ds delete :CODE`, `ds allow add COMMAND` and
`ds access add PATH`. In `ds agents`, `@photo.png` or `@paper.pdf` attaches an
image or PDF (direct mode only).

## Undo

`/undo` in `ds agents` takes back DeepSeek's last file change, unless the file
has changed since. It remembers changes only until you close `ds agents`, and it
does not undo what commands did. `/blocks` shows how many blocks of this chat
arrived broken.

## Skills

Instructions you can add to a chat: one Markdown file per skill in
`~/.config/ds/skills/` (`%APPDATA%\ds\skills\` on Windows), such as
`review.md`. Nothing is sent unless you pick it.

```
ds skills                                  # list them
ds -k review -k rust -f main.rs check this
```

In `ds agents`, `/skill review rust` (Tab completes) sends them with your next
message, and `/skills` lists them, marking those already sent in the chat. A skill
stays in the chat's history; start a new chat to drop it.

## Limits

- Only the first page of the chat list is fetched.
- Images and PDFs attach only in direct mode, not in browser mode.
- A chat made on the website is loaded the first time it is opened or continued.
- On a Mac, as on Windows, commands are not limited to their folder.

## Account

```sh
ds devices              # where the account is signed in
ds training off         # or on; without a word, shows the setting
ds export chats.zip     # saves the last export asked for on the website
ds delete --all         # every chat, after a yes
ds logout --all         # every device and browser, after a yes
```

These work only without `--browser`, and have not been run against DeepSeek.

## Voice

```sh
ds --say what is new in Rust   # ask, then hear the answer
ds listen                      # speak a question; you see the text before it is sent
ds say :CODE                   # read a chat's latest reply aloud
ds say :CODE reply.wav         # or save it
ds voice                       # list the voices; `ds voice echo` picks one
```

In `ds agents`: Ctrl+R (or `/mic`) records and puts the text in the box, `/say`
reads the latest reply, `/say on` reads every new one, `/voice` picks a voice.

- **Playback** needs `ffplay`, `mpv` or `aplay`; macOS and Windows also have a
  built-in player.
- **Speaking** needs a recorder (`arecord` or `ffmpeg`) and a local
  speech-to-text program: `pip install openai-whisper`, or set `DS_STT` to a
  command that takes a WAV file and prints its text, such as
  `DS_STT="whisper-cli -m /path/model.bin -nt -f"`. DeepSeek has no voice input,
  so your recording never leaves the machine. `DS_MIC` can name another
  recorder that writes 16 kHz 16-bit mono to stdout.
- Voice has not been run against DeepSeek. It works with an `http://` proxy
  only, and a voice change applies to the whole account.
