//! Sound in and out: replies read aloud with whatever player the machine has,
//! and questions spoken into the microphone and turned into text locally.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::net::{Client, VOICE_RATE};
use crate::{clean, speech};

/// These take a WAV stream on stdin, so sound starts at once.
const PLAYERS: [&[&str]; 3] = [
    &[
        "ffplay",
        "-nodisp",
        "-autoexit",
        "-loglevel",
        "quiet",
        "-i",
        "-",
    ],
    &["mpv", "--no-video", "--really-quiet", "-"],
    &["aplay", "-q", "-"],
];

/// The header of a 16-bit mono WAV file holding `length` bytes of samples.
fn wav_header(length: u32, rate: u32) -> Vec<u8> {
    let mut h = b"RIFF".to_vec();
    h.extend((length.saturating_add(36)).to_le_bytes());
    h.extend(b"WAVEfmt ");
    h.extend(16u32.to_le_bytes());
    h.extend(1u16.to_le_bytes()); // plain samples
    h.extend(1u16.to_le_bytes()); // one channel
    h.extend(rate.to_le_bytes());
    h.extend((rate * 2).to_le_bytes());
    h.extend(2u16.to_le_bytes());
    h.extend(16u16.to_le_bytes());
    h.extend(b"data");
    h.extend(length.to_le_bytes());
    h
}

fn player() -> Option<Child> {
    PLAYERS.iter().find_map(|line| {
        Command::new(line[0])
            .args(&line[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()
    })
}

/// Mac and Windows come with a player, but one that only takes a file.
fn built_in(file: &Path) -> Option<Command> {
    if cfg!(target_os = "macos") {
        let mut c = Command::new("afplay");
        c.arg(file);
        Some(c)
    } else if cfg!(windows) {
        let quoted = file.display().to_string().replace('\'', "''");
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-Command"]).arg(format!(
            "(New-Object Media.SoundPlayer '{quoted}').PlaySync()"
        ));
        Some(c)
    } else {
        None
    }
}

/// Waits for the player, ending it when `stop` is set.
fn finish(mut child: Child, stop: &AtomicBool) {
    while matches!(child.try_wait(), Ok(None)) {
        if stop.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The reply to read: the chat's latest one.
fn latest(api: &Client, chat: &str) -> Result<i64, String> {
    let history = api.history(chat).map_err(|e| e.to_string())?;
    match (history.parent, history.messages.last()) {
        (Some(id), Some(last)) if !last.user => Ok(id),
        _ => Err("this chat has no reply to read yet".into()),
    }
}

fn whole(api: &Client, chat: &str, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    let message = latest(api, chat)?;
    let mut samples = Vec::new();
    api.speak(chat, message, stop, &mut |bytes| {
        samples.extend_from_slice(bytes);
        Ok(())
    })
    .map_err(|e| e.to_string())?;
    let mut wav = wav_header(samples.len().try_into().unwrap_or(u32::MAX), VOICE_RATE);
    wav.append(&mut samples);
    Ok(wav)
}

pub fn write_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Saves the latest reply of a chat as a WAV file.
pub fn save(api: &Client, chat: &str, path: &Path) -> Result<(), String> {
    let wav = whole(api, chat, &AtomicBool::new(false))?;
    write_new(path, &wav)?;
    println!("saved {}", path.display());
    Ok(())
}

/// Reads the latest reply of a chat aloud. Returns when it has been heard.
pub fn say(api: &Client, chat: &str, stop: &AtomicBool) -> Result<(), String> {
    if let Some(mut child) = player() {
        let played = latest(api, chat).and_then(|message| {
            let mut input = child.stdin.take().ok_or("the player has no input")?;
            input
                .write_all(&wav_header(u32::MAX, VOICE_RATE))
                .map_err(|e| e.to_string())?;
            api.speak(chat, message, stop, &mut |bytes| input.write_all(bytes))
                .map_err(|e| e.to_string())
            // dropping `input` tells the player that was all
        });
        if played.is_err() {
            stop.store(true, Ordering::Relaxed);
        }
        finish(child, stop);
        return played;
    }
    let file = std::env::temp_dir().join(format!("ds-say-{}.wav", std::process::id()));
    let mut command = built_in(&file).ok_or("no audio player: install ffmpeg (ffplay) or mpv")?;
    let wav = whole(api, chat, stop)?;
    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    let _ = std::fs::remove_file(&file);
    write_new(&file, &wav)?;
    let child = command.spawn().map_err(|e| e.to_string());
    let done = child.map(|child| finish(child, stop));
    let _ = std::fs::remove_file(&file);
    done
}

/// `ds voice` lists them; `ds voice NAME` picks one.
pub fn choose(api: &Client, name: Option<&str>) -> Result<String, String> {
    let voices = api.voices().map_err(|e| e.to_string())?;
    let Some(name) = name else {
        return Ok(voices
            .iter()
            .map(|v| {
                let mark = if v.current { "*" } else { " " };
                format!("{mark} {:<8} {}", clean(&v.name), clean(&v.about))
            })
            .collect::<Vec<_>>()
            .join("\n"));
    };
    let voice = voices
        .iter()
        .find(|v| v.id.eq_ignore_ascii_case(name) || v.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("no voice called {name:?}: `ds voice` lists them"))?;
    api.set_voice(&voice.id).map_err(|e| e.to_string())?;
    Ok(format!("voice: {}", clean(&voice.name)))
}

/// Samples a second asked of the microphone: what speech-to-text expects.
const MIC_RATE: u32 = 16_000;

/// A microphone being recorded.
pub struct Recording {
    child: Child,
    samples: Arc<Mutex<Vec<u8>>>,
    /// What has been said so far, roughly.
    pub live: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
    reader: JoinHandle<()>,
    since: Instant,
}

/// Programs that write raw 16-bit mono samples to stdout. `DS_MIC` replaces them.
fn recorders() -> Vec<String> {
    if let Ok(own) = std::env::var("DS_MIC") {
        return vec![own];
    }
    let tail = "-ac 1 -ar 16000 -f s16le -";
    if cfg!(target_os = "macos") {
        vec![format!(
            "ffmpeg -loglevel quiet -f avfoundation -i :0 {tail}"
        )]
    } else {
        vec![
            "arecord -q -t raw -f S16_LE -r 16000 -c 1".into(),
            format!("ffmpeg -loglevel quiet -f pulse -i default {tail}"),
        ]
    }
}

impl Recording {
    pub fn start() -> Result<Self, String> {
        let mut child = recorders()
            .iter()
            .find_map(|line| {
                let mut words = line.split_whitespace();
                Command::new(words.next()?)
                    .args(words)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .ok()
            })
            .ok_or("no recorder: install ffmpeg or alsa-utils, or set DS_MIC")?;
        let mut out = child.stdout.take().ok_or("the recorder has no output")?;
        let samples = Arc::new(Mutex::new(Vec::new()));
        let heard = samples.clone();
        let reader = std::thread::spawn(move || {
            let mut piece = [0; 4096];
            // ten minutes at most; a question is much shorter
            let most = MIC_RATE as usize * 2 * 600;
            while let Ok(n @ 1..) = out.read(&mut piece) {
                let mut samples = heard.lock().unwrap();
                samples.extend_from_slice(&piece[..n]);
                if samples.len() >= most {
                    break;
                }
            }
        });
        let live = Arc::new(Mutex::new(String::new()));
        let stop = Arc::new(AtomicBool::new(false));
        if std::env::var_os("DS_STT").is_none() {
            let (samples, live, stop) = (samples.clone(), live.clone(), stop.clone());
            // only a preview: what goes wrong is said when the recording ends
            std::thread::spawn(move || speech::live(&samples, &live, &stop));
        }
        Ok(Recording {
            child,
            live,
            stop,
            samples,
            reader,
            since: Instant::now(),
        })
    }

    pub fn seconds(&self) -> u64 {
        self.since.elapsed().as_secs()
    }

    /// The recorder gave up, or the recording is as long as it may get.
    pub fn ended(&self) -> bool {
        self.reader.is_finished()
    }

    /// How loud the last tenth of a second was, 0 to 7.
    pub fn level(&self) -> usize {
        let samples = self.samples.lock().unwrap();
        let whole = &samples[..samples.len() / 2 * 2];
        loudness(&whole[whole.len().saturating_sub(MIC_RATE as usize / 5)..])
    }

    /// Stops and throws the sound away.
    pub fn cancel(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Stops and turns what was said into text. Nothing leaves the machine.
    pub fn text(mut self) -> Result<String, String> {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.reader.join().map_err(|_| "the recording was lost")?;
        let samples = std::mem::take(&mut *self.samples.lock().unwrap());
        if samples.len() < MIC_RATE as usize / 2 {
            return Err("nothing was recorded: check the microphone, or set DS_MIC".into());
        }
        let text = match std::env::var("DS_STT") {
            Ok(line) => own_program(&line, &samples)?,
            Err(_) => speech::transcribe(&samples)?,
        };
        let text = spoken(&text);
        if text.is_empty() {
            return Err("no words were heard".into());
        }
        Ok(text)
    }
}

/// The peak of 16-bit samples, each step twice as loud.
fn loudness(samples: &[u8]) -> usize {
    let peak = samples
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b).unsigned_abs())
        .max()
        .unwrap_or(0);
    (peak / 256)
        .checked_ilog2()
        .map_or(0, |n| n as usize + 1)
        .min(7)
}

/// Whether speech can be turned into text yet.
pub fn ready() -> bool {
    std::env::var_os("DS_STT").is_some() || !speech::picked().is_empty()
}

/// `DS_STT` is a command that is given a WAV file and prints its text.
fn own_program(line: &str, samples: &[u8]) -> Result<String, String> {
    let mut words = line.split_whitespace();
    let mut command = Command::new(words.next().ok_or("DS_STT is empty")?);
    let mut wav = wav_header(samples.len().try_into().unwrap_or(u32::MAX), MIC_RATE);
    wav.extend(samples);
    let dir = std::env::temp_dir().join(format!("ds-mic-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    private_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let file = dir.join("question.wav");
    let out = write_new(&file, &wav).and_then(|()| {
        let ran = command.args(words).arg(&file).stdin(Stdio::null()).output();
        ran.map_err(|e| format!("DS_STT did not start: {e}"))
    });
    let _ = std::fs::remove_dir_all(&dir);
    let out = out?;
    match out.status.success() {
        true => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        false => Err("the DS_STT program failed".into()),
    }
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();

    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);

    builder.create(dir)
}

/// One line, without the notes some programs add for silence or noise.
fn spoken(output: &str) -> String {
    let words: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !(l.starts_with('[') && l.ends_with(']')))
        .flat_map(str::split_whitespace)
        .collect();
    // a leading dash or colon would read as a flag or a chat code
    clean(&words.join(" "))
        .trim_start_matches(['-', ':', ' '])
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcripts_become_one_line() {
        assert_eq!(spoken(" - Hello\n[BLANK_AUDIO]\n there  \n"), "Hello there");
        assert_eq!(spoken("[BLANK_AUDIO]\n"), "");
    }

    #[test]
    fn the_meter_goes_from_silence_to_full() {
        let level = |v: i16| loudness(&v.to_le_bytes());
        assert_eq!([level(0), level(300), level(i16::MIN)], [0, 1, 7]);
    }

    #[test]
    fn the_wav_header_is_44_bytes_and_says_the_length() {
        let h = wav_header(10, 16_000);
        assert_eq!(h.len(), 44);
        assert_eq!(h[4..8], 46u32.to_le_bytes());
        assert_eq!(h[40..], 10u32.to_le_bytes());
        assert_eq!(wav_header(u32::MAX, 16_000)[4..8], u32::MAX.to_le_bytes());
    }
}
