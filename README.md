# ds

A terminal client for DeepSeek's free web chat.

> **Account risk.** DeepSeek's [terms of use](https://cdn.deepseek.com/policies/en-US/deepseek-terms-of-use.html)
> restrict automated use and allow them to close accounts. Neither mode of `ds`
> (direct requests or the browser window) is guaranteed to go unnoticed. Using a
> spare account is safer.

## Install

### Linux and Mac

```sh
curl -fsSL https://raw.githubusercontent.com/vector-mj/ds/main/install.sh | sh
```

Run the same line again to update. [`install.sh`](install.sh) downloads the latest release for your system and
processor, checks it, and puts it in `~/.local/bin`, without `sudo`. For another folder, end the line with
`| DS_DIR=/some/folder sh`. On Linux it is one static file, so it runs on every distribution.

### Windows

Download `ds-x86_64-pc-windows-msvc.exe` (or `ds-aarch64-pc-windows-msvc.exe` for ARM) from the
[latest release](https://github.com/vector-mj/ds/releases/latest), rename it to `ds.exe`, and put it in a folder on your
`PATH`. It is not signed, so SmartScreen may warn you before the first run.

The Mac and Windows programs join a release some time after the Linux ones, when GitHub has machines free to build them.

### For voice and copying

Chatting needs nothing else. Speaking, hearing replies and copying on Linux use a few small packages. The install line
finds your distribution's package manager and offers to install the ones you lack. By hand:

| Distribution | Command |
|---|---|
| Debian, Ubuntu, Mint | `sudo apt install alsa-utils wl-clipboard xclip` |
| Fedora | `sudo dnf install alsa-utils wl-clipboard xclip` |
| Arch, Manjaro | `sudo pacman -S alsa-utils wl-clipboard xclip` |
| openSUSE | `sudo zypper install alsa-utils wl-clipboard xclip` |
| Alpine | `sudo apk add alsa-utils wl-clipboard xclip` |
| Void | `sudo xbps-install alsa-utils wl-clipboard xclip` |

`ds login` opens a browser: Chrome, or another one with `--browser NAME`. On a server, use `ds login --token`.

### From source

With [Rust](https://rustup.rs) and a C compiler:

```sh
git clone https://github.com/vector-mj/ds
cd ds
cargo build --release     # makes target/release/ds
sudo install -Dm755 target/release/ds /usr/bin/ds
```

On a Mac, speaking also needs `ffmpeg` (`brew install ffmpeg`).

| For the C compiler | |
|---|---|
| Debian, Ubuntu, Mint | `sudo apt install build-essential` |
| Fedora, openSUSE | `sudo dnf install gcc`, `sudo zypper install gcc` |
| Arch, Void | `sudo pacman -S base-devel`, `sudo xbps-install base-devel` |
| Alpine | `sudo apk add build-base` |
| Mac | `xcode-select --install` |
| Windows | Visual Studio Build Tools, with "Desktop development with C++" |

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

`ds --help` lists every command. A chat's code, like `:k3x9`, is shown by `ds ls`; a word of its title works too.

```sh
# Ask
ds Hey how are you?                   # new chat, streams the answer, exits
ds -c and why is that?                # continue your latest chat
ds :k3x9 show an example              # continue another one
ds -s what is new in Rust             # with web search
ds -t is this proof right?            # with DeepThink
ds -f main.rs "explain this"          # with a file or folder (or @path in the question)
cat error.log | ds "why?"             # with piped text

# Speak and listen
ds speech                             # the languages it understands, and what is downloaded
ds speech en fa                       # pick yours; downloads what they need
ds speech remove fa                   # give one up and delete its model
ds listen                             # ask by speaking
ds listen -c --say                    # the same in your latest chat, and hear the answer
ds --say What is your name?           # type, and hear the answer
ds say :k3x9 reply.wav                # save the latest reply as sound
ds voice                              # the voices; ds voice NAME picks one

# Your chats
ds agents                             # all of them, full screen
ds ls                                 # the chats and their codes
ds ls borrow checker                  # those that mention something
ds export :k3x9                       # save one as Markdown, named after its title
ds export :k3x9 notes.md              # or named by you
ds rename :k3x9 Lifetimes             # a new title
ds pin :k3x9                          # keep it on top; again to unpin
ds delete :k3x9                       # Ctrl+C within 5 seconds keeps it

# When something is wrong
ds doctor                             # which DeepSeek call is broken, if any
```

## Keys in `ds agents`

`?` shows them there too. Type `/` for a list of all commands and `@` for files; `Tab` takes one.

**Chats**

| Key | |
|---|---|
| `↑` `↓`, `PgUp` `PgDn`, `Home` `End` | move in the list; `Alt+1` to `Alt+9` jumps to one |
| `Enter` or `→` | open; `←` or `Esc` goes back |
| `Space` | peek at the reply and answer it |
| `Ctrl+N` | new chat |
| `Ctrl+F` | search titles and messages; in a chat, that chat (twice: all) |
| `Ctrl+T`, `F2` | pin, rename |
| `Ctrl+E` | save as Markdown (`/export FILE.md` to name it) |
| `Ctrl+X` | stop its reply |
| `Ctrl+X` twice | delete it (within 3 seconds) |
| `Ctrl+Z` | bring it back, for 5 seconds; then DeepSeek deletes it for good |

**Side by side**

| Key | |
|---|---|
| `Ctrl+K` | open the selected chat beside, up to 4. From a chat, it opens the list there |
| `Shift+←` `Shift+→` | switch (`Ctrl` or `Alt` work too, or click) |
| `Ctrl+Q` | close this one |
| `Alt+Shift+←` `Alt+Shift+→` | resize (or `Ctrl+Shift`), or drag the line between two |
| click the line twice | make all equal |

**In a chat**

| Key | |
|---|---|
| `↑` `↓`, wheel, `PgUp` `PgDn` | scroll; `Home` and `End` go to the oldest and newest |
| `Alt+↑` `Alt+↓` | go from message to message |
| `Enter` or click | fold or open that message; `Ctrl+O` does all |
| `Ctrl+Y` | copy the reply, or click `copy` |
| `Tab` | pick a code block: `c` copies, `s` saves, `r` runs it |
| `Ctrl+G` | get the rest of a stopped reply |
| `a` | ask again for a broken block |
| `Ctrl+C` | stop the running command, or quit |

**Speaking**

| Key | |
|---|---|
| `Ctrl+R` | speak; again (or `Enter`) to stop. You can fix the text before sending |
| `Ctrl+L` | pick the languages you speak |
| `Ctrl+P` | hear the latest reply, or stop it |

**Writing**

| Key | |
|---|---|
| `Enter`, `Alt+Enter` | send, new line |
| `Ctrl+W`, `Ctrl+U` | delete a word, or everything before the cursor |
| `Ctrl+D`, `Ctrl+S` | DeepThink, web search |
| `Shift+Tab` | auto mode: new files, and commands you allowed (`/allow`), go through without asking |
| `!command` | run a command yourself |

The mouse belongs to `ds` there: hold `Shift` (`Option` in iTerm2) to select text as usual. Copying uses `wl-copy`,
`xclip` or `pbcopy`, or else the terminal itself (OSC 52), which works over SSH in most terminals; tmux needs
`set -s set-clipboard on`.

Search covers the messages of chats used in `ds`. A chat made on the website counts once it was opened here.

## Files

Images and PDFs are uploaded; text files go inside the message. Pasted text (in `ds agents`) and
piped text of 10,000 bytes or more is uploaded as a `.txt`; if that fails, it goes inside the message.

## Speaking

Speech becomes text on your computer, with Telegram's
[TinyASR](https://huggingface.co/TelegramMessenger/TinyASR); the sound is never sent anywhere.
`ds` comes without its models. When you pick your languages (`ds speech`, or `Ctrl+L`), it downloads
theirs once, about 35 MB each, checks them, and keeps them in `~/.config/ds/speech`. With more than one language,
it hears which one you are speaking. `ds speech` and `Ctrl+L` show what is downloaded;
`ds speech remove CODE`, or `Ctrl+X` twice in that list, deletes a model.

Recording uses `arecord` (from alsa-utils) or `ffmpeg`. `DS_MIC` names another command that writes raw
16 kHz 16-bit mono sound; `DS_STT` one that is given a WAV file and prints its text, instead of TinyASR.

`vendor/tinyasr` is the source of TinyASR's engine, without models, under the Apache License 2.0.
