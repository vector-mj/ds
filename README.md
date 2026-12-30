# ds

A terminal client for DeepSeek's free web chat.

> **Account risk.** DeepSeek's [terms of use](https://cdn.deepseek.com/policies/en-US/deepseek-terms-of-use.html)
> restrict automated use and allow them to close accounts. Neither mode of `ds`
> (direct requests or the browser window) is guaranteed to go unnoticed. Using a
> spare account is safer.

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

```sh
ds --help | typing "?" in "ds agents" # Help message for all commands. 
ds Hey how are you?                   # new chat, streams the answer, exits
ds -c and why is that?                # continue your latest chat
ds --say What is your name?           # hear and see your answer.
cat error.log | ds "why?"             # with piped text
ds -f main.rs "explain this"          # with a file or folder (or @path in the question)
ds -s what is new in Rust             # with Search
ds -t what is new in Rust             # with DeepThink
ds ls                                 # the chats and their codes (also: ds list)
ds :k3x9 show an example              # continue one, by the code shown after it
ds agents                             # all your chats; press ? for the keys
ds doctor                             # which DeepSeek call is broken, if any
```
