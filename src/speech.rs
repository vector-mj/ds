//! Speech to text on this machine, with Telegram's TinyASR. The program holds no
//! model: the ones for the languages the user picks are downloaded and checked.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};

use crate::store;

/// One fixed revision, so that the checksums below stay true.
const SOURCE: &str = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/\
                      0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239/models";
/// Bytes of one second of sound.
const SECOND: usize = 32_000;
/// Tells speech from silence.
const VAD: &str = "silero_vad.onnx";
/// Tells languages apart; only needed for more than one.
const DETECTOR: &str = "tinylid.bin";

#[derive(Debug, PartialEq)]
pub struct Language {
    pub code: &'static str,
    pub name: &'static str,
    model: &'static str,
    pack: &'static str,
}

/// What the user types, its name, what the model calls it, and its pack.
#[rustfmt::skip]
pub const LANGUAGES: &[Language] = &[
    Language { code: "af", name: "Afrikaans", model: "af", pack: "nl-sv-no-da-is-af.tzf" },
    Language { code: "sq", name: "Albanian", model: "sq", pack: "ro-sq.tzf" },
    Language { code: "am", name: "Amharic", model: "am", pack: "am.tzf" },
    Language { code: "ar", name: "Arabic", model: "ar", pack: "ar.tzf" },
    Language { code: "hy", name: "Armenian", model: "hy", pack: "ka-hy.tzf" },
    Language { code: "as", name: "Assamese", model: "as", pack: "gu-bn-pa-si-or-as.tzf" },
    Language { code: "az", name: "Azerbaijani", model: "az", pack: "tr-az.tzf" },
    Language { code: "ba", name: "Bashkir", model: "ba", pack: "tt-ba.tzf" },
    Language { code: "be", name: "Belarusian", model: "be", pack: "be.tzf" },
    Language { code: "bn", name: "Bengali", model: "bn", pack: "bn.tzf" },
    Language { code: "bs", name: "Bosnian", model: "bs", pack: "bg-sr-hr-bs-sl-mk.tzf" },
    Language { code: "bg", name: "Bulgarian", model: "bg", pack: "bg-sr-hr-bs-sl-mk.tzf" },
    Language { code: "my", name: "Burmese", model: "my", pack: "my.tzf" },
    Language { code: "yue", name: "Cantonese", model: "yue", pack: "yue.tzf" },
    Language { code: "zh", name: "Chinese (Simplified)", model: "zh-Hans", pack: "zh.tzf" },
    Language { code: "zh-hant", name: "Chinese (Traditional)", model: "zh-Hant", pack: "zh.tzf" },
    Language { code: "hr", name: "Croatian", model: "hr", pack: "bg-sr-hr-bs-sl-mk.tzf" },
    Language { code: "cs", name: "Czech", model: "cs", pack: "pl-cs-sk.tzf" },
    Language { code: "da", name: "Danish", model: "da", pack: "nl-sv-no-da-is-af.tzf" },
    Language { code: "nl", name: "Dutch", model: "nl", pack: "nl-sv-no-da-is-af.tzf" },
    Language { code: "en", name: "English", model: "en", pack: "en-ru-uk.tzf" },
    Language { code: "et", name: "Estonian", model: "et", pack: "hu-fi-et.tzf" },
    Language { code: "fi", name: "Finnish", model: "fi", pack: "hu-fi-et.tzf" },
    Language { code: "fr", name: "French", model: "fr", pack: "fr-de.tzf" },
    Language { code: "ka", name: "Georgian", model: "ka", pack: "ka-hy.tzf" },
    Language { code: "de", name: "German", model: "de", pack: "fr-de.tzf" },
    Language { code: "el", name: "Greek", model: "el", pack: "el.tzf" },
    Language { code: "gu", name: "Gujarati", model: "gu", pack: "gu-bn-pa-si-or-as.tzf" },
    Language { code: "he", name: "Hebrew", model: "he", pack: "he.tzf" },
    Language { code: "hi", name: "Hindi", model: "hi", pack: "hi-mr-ur.tzf" },
    Language { code: "hu", name: "Hungarian", model: "hu", pack: "hu-fi-et.tzf" },
    Language { code: "is", name: "Icelandic", model: "is", pack: "nl-sv-no-da-is-af.tzf" },
    Language { code: "id", name: "Indonesian", model: "id", pack: "id-ms.tzf" },
    Language { code: "it", name: "Italian", model: "it", pack: "en-es-it-pt.tzf" },
    Language { code: "ja", name: "Japanese", model: "ja", pack: "ja.tzf" },
    Language { code: "kn", name: "Kannada", model: "kn", pack: "ta-te-kn-ml.tzf" },
    Language { code: "kk", name: "Kazakh", model: "kk", pack: "kk-ky.tzf" },
    Language { code: "km", name: "Khmer", model: "km", pack: "en-km.tzf" },
    Language { code: "ko", name: "Korean", model: "ko", pack: "ko.tzf" },
    Language { code: "ku-kurmanji", name: "Kurdish (Kurmanji)", model: "ku-Kurmanji", pack: "ku.tzf" },
    Language { code: "ku-sorani", name: "Kurdish (Sorani)", model: "ku-Sorani", pack: "ku.tzf" },
    Language { code: "ky", name: "Kyrgyz", model: "ky", pack: "kk-ky.tzf" },
    Language { code: "lo", name: "Lao", model: "lo", pack: "th-lo.tzf" },
    Language { code: "lv", name: "Latvian", model: "lv", pack: "lt-lv.tzf" },
    Language { code: "lt", name: "Lithuanian", model: "lt", pack: "lt-lv.tzf" },
    Language { code: "mk", name: "Macedonian", model: "mk", pack: "bg-sr-hr-bs-sl-mk.tzf" },
    Language { code: "ms", name: "Malay", model: "ms", pack: "id-ms.tzf" },
    Language { code: "ml", name: "Malayalam", model: "ml", pack: "ta-te-kn-ml.tzf" },
    Language { code: "mr", name: "Marathi", model: "mr", pack: "hi-mr-ur.tzf" },
    Language { code: "mn", name: "Mongolian", model: "mn", pack: "mn.tzf" },
    Language { code: "nb", name: "Norwegian (Bokmål)", model: "no-Bokmål", pack: "nl-sv-no-da-is-af.tzf" },
    Language { code: "nn", name: "Norwegian (Nynorsk)", model: "no-Nynorsk", pack: "nl-sv-no-da-is-af.tzf" },
    Language { code: "or", name: "Odia", model: "or", pack: "gu-bn-pa-si-or-as.tzf" },
    Language { code: "fa", name: "Persian", model: "fa", pack: "fa.tzf" },
    Language { code: "pl", name: "Polish", model: "pl", pack: "pl-cs-sk.tzf" },
    Language { code: "pt", name: "Portuguese", model: "pt", pack: "en-es-it-pt.tzf" },
    Language { code: "pa", name: "Punjabi", model: "pa", pack: "gu-bn-pa-si-or-as.tzf" },
    Language { code: "ro", name: "Romanian", model: "ro", pack: "ro-sq.tzf" },
    Language { code: "ru", name: "Russian", model: "ru", pack: "en-ru-uk.tzf" },
    Language { code: "sr", name: "Serbian (Cyrillic)", model: "sr", pack: "bg-sr-hr-bs-sl-mk.tzf" },
    Language { code: "sr-latn", name: "Serbian (Latin)", model: "sr_latn", pack: "bg-sr-hr-bs-sl-mk.tzf" },
    Language { code: "si", name: "Sinhala", model: "si", pack: "gu-bn-pa-si-or-as.tzf" },
    Language { code: "sk", name: "Slovak", model: "sk", pack: "pl-cs-sk.tzf" },
    Language { code: "sl", name: "Slovenian", model: "sl", pack: "bg-sr-hr-bs-sl-mk.tzf" },
    Language { code: "es", name: "Spanish", model: "es", pack: "en-es-it-pt.tzf" },
    Language { code: "sv", name: "Swedish", model: "sv", pack: "nl-sv-no-da-is-af.tzf" },
    Language { code: "tg", name: "Tajik", model: "tg", pack: "tg.tzf" },
    Language { code: "ta", name: "Tamil", model: "ta", pack: "ta-te-kn-ml.tzf" },
    Language { code: "tt", name: "Tatar", model: "tt", pack: "tt-ba.tzf" },
    Language { code: "te", name: "Telugu", model: "te", pack: "ta-te-kn-ml.tzf" },
    Language { code: "th", name: "Thai", model: "th", pack: "th-lo.tzf" },
    Language { code: "tr", name: "Turkish", model: "tr", pack: "tr-az.tzf" },
    Language { code: "tk", name: "Turkmen", model: "tk", pack: "tk.tzf" },
    Language { code: "uk", name: "Ukrainian", model: "uk", pack: "en-ru-uk.tzf" },
    Language { code: "ur", name: "Urdu", model: "ur", pack: "hi-mr-ur.tzf" },
    Language { code: "uz-cyrl", name: "Uzbek (Cyrillic)", model: "uz-Cyrl", pack: "uz.tzf" },
    Language { code: "uz", name: "Uzbek (Latin)", model: "uz-Latn", pack: "uz.tzf" },
    Language { code: "vi", name: "Vietnamese", model: "vi", pack: "vi.tzf" },
];

/// Every file `ds` may download: name, bytes and SHA-256, all of the packed file.
#[rustfmt::skip]
const FILES: &[(&str, u64, &str)] = &[
    ("silero_vad.onnx", 1936861, "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13"),
    ("tinylid.bin", 3877996, "40237963d6012b31ac8a62a3efe887f0a1a1a07ed6dd99bf0b3e48b739029876"),
    ("am.tzf", 36730123, "51a75b6df8bdc1b1d220015c5a9849499dfe63b8e1c59b7e9d4fa5777f6bb827"),
    ("ar.tzf", 31288180, "ab77dcb6a17fd2b4b0d0ecf1534f6b1147ab28dbabcd6e5a4c4340bdd5eeb4e3"),
    ("be.tzf", 36771925, "550c75a2e67f7d9a8f9a294a30d174ea3d4e6823035ce7905581f034c406f744"),
    ("bg-sr-hr-bs-sl-mk.tzf", 36792910, "5a0818f88129b4ca15a6e5684901329a056661d9b8b8025d69ac8bb242d9d189"),
    ("bn.tzf", 35834382, "acf676cdf33b97072f83224a5af7af105f1a4d86d7e448b6a4afc5d387cba791"),
    ("el.tzf", 35845004, "d3f8672c1908d2bcc34c92ee33b32ea89deea0c0e94559b923d5b4a7f3cc2361"),
    ("en-es-it-pt.tzf", 32201841, "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20"),
    ("en-km.tzf", 30127841, "3c967ecf85208ef859f8610084df306b844f01a82f072aeda1413f960774d590"),
    ("en-ru-uk.tzf", 33400935, "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53"),
    ("fa.tzf", 35815690, "88dce8f9af55e337f325834222808017fe5764a35e5a8ac52375b4779808e71f"),
    ("fr-de.tzf", 32274593, "bad824503ae2250abab9004e36e863746e540209e01200a2294314e185a6b226"),
    ("gu-bn-pa-si-or-as.tzf", 38290793, "5199fb8981ed019731d7baa1b078043607814b9c10ee76f0ef741a4583d9c83d"),
    ("he.tzf", 37799563, "dcda824d137c690816796803af6dfccaab82beb3a1d9387e446803b12aa2d365"),
    ("hi-mr-ur.tzf", 31845582, "e3e961db0dfb0fc7508b70015280a1e7aae97d5a458840ca08b7d475e59a94ed"),
    ("hu-fi-et.tzf", 37774766, "1a9748a89206e1dd0d34111d36e9c26e6ce81118da9258287601adcaaebca353"),
    ("id-ms.tzf", 31307736, "5f4dc3a9a59b4ffbac3dfcef3cbd487c1859cb3967f38c1400e7a85230ae7eac"),
    ("ja.tzf", 38764152, "a45ae9ceefd835f445129186d305162ee40a2c7603b2c8bd762e4a51cbb303d7"),
    ("ka-hy.tzf", 36813389, "28977ea8f4dae34968e1bc8f717dc8c34773fdbad97e5991c4fa369e22e5d73b"),
    ("kk-ky.tzf", 37766858, "9af0bc3bb49824d7c5e02a9f81118b19d5d8984af75479a8ab18e8e0ccc7bd12"),
    ("ko.tzf", 37771646, "90628502ceb88b0d06f7d47a0d01f2a2c5be7ff5df940050c8a58837396a24f0"),
    ("ku.tzf", 36787158, "142e1985f19571e75761fecd7d40d27d67f6c21090e4245cdebbb28205b08ae8"),
    ("lt-lv.tzf", 36807639, "908d833e27a77289c20ff114b9567e45836d33eb7b79af037df649906b7d6991"),
    ("mn.tzf", 36715471, "4ad0c074a4996f2e7de27a96504b5967fb53dc218b1c701c7c7b34d87f50f295"),
    ("my.tzf", 35838550, "d0deec7b8c745e5f66424c3b98e745d300b0c5f881372a040216dfcbdffda7ce"),
    ("nl-sv-no-da-is-af.tzf", 38278216, "f3953e13b986071c11fc333ae6d9ca973fc0a67e9364fb5203e4ac7082e8d234"),
    ("pl-cs-sk.tzf", 31813763, "66ecf9a7b787e9dc77e8b1eb56357e38f309101ea8c531825b34961f8da891fd"),
    ("ro-sq.tzf", 36809390, "3ded1e7a2330cf38ebabbf1521d90f91ab6f3c32fbf01be009910fc190546d91"),
    ("ta-te-kn-ml.tzf", 38749394, "650a602c38c3472f0edc7aed79419fa059dc1b8887dc2e49e2333503add04853"),
    ("tg.tzf", 36742394, "362f72d70df36b7c7dfeb78b440165d2c3035468dcb39eed0997aa371ebe2f69"),
    ("th-lo.tzf", 36804870, "0293cfe94a3a344c308365e348570427d6436f7bcc737da961d69eedc4c2b7d8"),
    ("tk.tzf", 36778359, "17c8a03f92f6a80f3d20536fea81b685b8fe801f7b2226c767cf0f27fb27c967"),
    ("tr-az.tzf", 31313496, "8c24de3262e4615cb0734a32be7ebf9e48eaddf60d9a9bfd4f95d16bb0691a78"),
    ("tt-ba.tzf", 37754681, "3417ec872ce7cd9fff0935534a01d788d05b66d5c3e1b6c84f2b46d020442052"),
    ("uz.tzf", 34192838, "28593eb4d94907077162a508c3953913e25ee1ae7e1c49888812e86e4a955546"),
    ("vi.tzf", 36794068, "57435cb0ccc03aabd571b15fe550dcb5474f7abc75d4e7f541aaa7d5cf6d25fe"),
    ("yue.tzf", 39728127, "8e7cce5aed5c546930259bb7f0eb5073b72194c2a403775b5b30e00c32fec29e"),
    ("zh.tzf", 37248428, "533cd1ccf30fc6f4e0308dfa81f80f0323bacc51a927c1850a24e7a8e176bb59"),
];

/// A language by its code or its English name.
pub fn find(word: &str) -> Option<&'static Language> {
    let word = word.to_lowercase();
    LANGUAGES
        .iter()
        .find(|l| l.code == word || l.name.to_lowercase() == word)
}

fn folder() -> io::Result<PathBuf> {
    Ok(store::dir()?.join("speech"))
}

/// The languages picked before, in that order.
pub fn picked() -> Vec<&'static Language> {
    let text = folder().and_then(|dir| fs::read_to_string(dir.join("languages")));
    text.unwrap_or_default()
        .split_whitespace()
        .filter_map(find)
        .collect()
}

/// What these languages need, each file once.
fn needed(languages: &[&Language]) -> Vec<&'static (&'static str, u64, &'static str)> {
    let wanted = |name: &str| {
        name == VAD
            || (name == DETECTOR && languages.len() > 1)
            || languages.iter().any(|l| l.pack == name)
    };
    FILES.iter().filter(|f| wanted(f.0)).collect()
}

fn missing(dir: &Path, languages: &[&Language]) -> Vec<&'static (&'static str, u64, &'static str)> {
    let mut files = needed(languages);
    files.retain(|f| !dir.join(f.0).exists());
    files
}

/// Bytes still to download for these languages.
pub fn download_size(languages: &[&Language]) -> u64 {
    folder().map_or(0, |dir| missing(&dir, languages).iter().map(|f| f.1).sum())
}

fn save(dir: &Path, picked: &[&Language]) -> Result<(), String> {
    let codes: Vec<&str> = picked.iter().map(|l| l.code).collect();
    store::write_private(&dir.join("languages"), codes.join(" ").as_bytes())
        .map_err(|e| format!("could not save the languages: {e}"))
}

/// Bytes this language's model takes on the disk; None if it is not there.
pub fn on_disk(language: &Language) -> Option<u64> {
    let file = folder().ok()?.join(language.pack);
    file.metadata().ok().map(|m| m.len())
}

/// Every language, the downloaded ones first.
pub fn listed() -> Vec<&'static Language> {
    let mut all: Vec<_> = LANGUAGES.iter().collect();
    all.sort_by_key(|l| on_disk(l).is_none());
    all
}

/// Gives up a language, and its model unless another picked one shares it.
pub fn remove(language: &'static Language) -> Result<String, String> {
    remove_from(&folder().map_err(|e| e.to_string())?, picked(), language)
}

fn remove_from(
    dir: &Path,
    mut picked: Vec<&'static Language>,
    language: &'static Language,
) -> Result<String, String> {
    let had = picked.len();
    picked.retain(|l| *l != language);
    if picked.len() < had {
        save(dir, &picked)?;
    }
    let name = language.name;
    if let Some(other) = picked.iter().find(|l| l.pack == language.pack) {
        return Ok(match picked.len() < had {
            true => format!("removed {name}; its model stays, {} uses it", other.name),
            false => format!("{} uses this model: remove that first", other.name),
        });
    }
    let there = dir.join(language.pack).exists();
    if !there && picked.len() == had {
        return Err(format!("{name} is not downloaded"));
    }
    let still = needed(&picked);
    for file in [language.pack, DETECTOR, VAD] {
        if !picked.is_empty() && still.iter().any(|f| f.0 == file) {
            continue;
        }
        match fs::remove_file(dir.join(file)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(format!("{file}: {e}")),
            _ => {}
        }
    }
    Ok(format!("removed {name}"))
}

/// Downloads what is missing and remembers the languages. `progress` is given
/// the percentage done.
pub fn set_up(
    languages: &[&'static Language],
    progress: &mut dyn FnMut(u64),
) -> Result<String, String> {
    let mut picked: Vec<&Language> = Vec::new();
    for language in languages {
        if !picked.contains(language) {
            picked.push(language);
        }
    }
    if picked.is_empty() {
        return Err("no language was picked".into());
    }
    let dir = folder().map_err(|e| e.to_string())?;
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let files = missing(&dir, &picked);
    let total: u64 = files.iter().map(|f| f.1).sum();
    let mut before = 0;
    for (name, size, sum) in files {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .build()
            .new_agent();
        let body = agent
            .get(format!("{SOURCE}/{name}.gz"))
            .call()
            .map_err(|e| format!("could not download {name}: {e}"))?
            .into_body();
        let mut each = |done| progress((before + done) * 100 / total);
        keep(body.into_reader(), &dir.join(name), *size, sum, &mut each)
            .map_err(|e| format!("could not download {name}: {e}"))?;
        before += size;
    }
    save(&dir, &picked)?;
    let names: Vec<&str> = picked.iter().map(|l| l.name).collect();
    Ok(format!("ready to listen: {}", names.join(", ")))
}

/// Unpacks a download to `path`, which appears only once the checksum is right.
fn keep(
    from: impl Read,
    path: &Path,
    size: u64,
    sum: &str,
    progress: &mut dyn FnMut(u64),
) -> io::Result<()> {
    let (mut from, mut packed) = (from.take(size + 1), Vec::new());
    let mut piece = [0; 65536];
    loop {
        match from.read(&mut piece)? {
            0 => break,
            n => packed.extend_from_slice(&piece[..n]),
        }
        progress((packed.len() as u64).min(size));
    }
    let got: String = Sha256::digest(&packed)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got != sum {
        return Err(io::Error::other("it arrived damaged, try again"));
    }
    let temp = path.with_extension(format!("{}.part", std::process::id()));
    let written = fs::File::create(&temp)
        .and_then(|mut file| {
            io::copy(&mut GzDecoder::new(&packed[..]), &mut file)?;
            file.flush()
        })
        .and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

/// 16-bit samples as the engine wants them.
fn sound(samples: &[u8]) -> Vec<f32> {
    let samples = samples.as_chunks::<2>().0.iter();
    samples
        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
        .collect()
}

fn add(text: &mut String, words: &[tinyasr::Word]) {
    for word in words {
        if !word.join && !text.is_empty() {
            text.push(' ');
        }
        *text += &word.text;
    }
}

/// The picked languages, ready to listen.
struct Ears {
    picked: Vec<&'static Language>,
    dir: PathBuf,
    vad: Vec<u8>,
    threads: usize,
}

impl Ears {
    fn open() -> Result<Self, String> {
        let picked = picked();
        let dir = folder().map_err(|e| e.to_string())?;
        if picked.is_empty() || !missing(&dir, &picked).is_empty() {
            return Err("no speech language yet: `ds speech en`, or Ctrl+L in `ds agents`".into());
        }
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
        let vad = read(&dir, VAD)?;
        Ok(Ears {
            picked,
            dir,
            vad,
            threads,
        })
    }

    /// Which of the languages is spoken; None while nobody speaks.
    fn language(&self, sound: &[f32]) -> Result<Option<&'static Language>, String> {
        if let [only] = self.picked[..] {
            return Ok(Some(only));
        }
        let mut detector = tinyasr::lid::Model::from_bytes(&read(&self.dir, DETECTOR)?)?;
        detector.set_vad(&self.vad)?;
        detector.set_threads(self.threads);
        let codes: Vec<&str> = self.picked.iter().map(|l| l.model).collect();
        let heard = detector.detect(sound, &codes);
        Ok(heard.and_then(|(code, _)| self.picked.iter().copied().find(|l| l.model == code)))
    }

    fn models(&self, language: &Language) -> Result<tinyasr::Models, String> {
        let mut models = tinyasr::Models::load(tinyasr::Files {
            asr: &read(&self.dir, language.pack)?,
            vad: &self.vad,
        })?;
        models.set_threads(self.threads);
        Ok(models)
    }
}

fn read(dir: &Path, name: &str) -> Result<Vec<u8>, String> {
    fs::read(dir.join(name)).map_err(|e| format!("{name}: {e}"))
}

/// Writes what is being said into `text` while `samples` grows, until `stop`.
/// It is a preview: `transcribe` hears the whole and does better.
pub fn live(
    samples: &Mutex<Vec<u8>>,
    text: &Mutex<String>,
    stop: &AtomicBool,
) -> Result<(), String> {
    let ears = Ears::open()?;
    let ended = || stop.load(Ordering::Relaxed);
    // a moment of speech is needed to tell languages apart
    let mut enough = if ears.picked.len() > 1 { 2 * SECOND } else { 0 };
    let language = loop {
        if ended() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
        let heard = samples.lock().unwrap().clone();
        if heard.len() >= enough {
            match ears.language(&sound(&heard))? {
                Some(language) => break language,
                None => enough = heard.len() + SECOND,
            }
        }
    };
    let models = ears.models(language)?;
    let since = Instant::now();
    let options = tinyasr::Options {
        clock: Some(Box::new(move || since.elapsed().as_secs_f64())),
        low_cpu: true,
        ..Default::default()
    };
    let mut session = tinyasr::Session::new(&models, language.model, options)?;
    let (mut at, mut sure) = (0, String::new());
    while !ended() {
        let piece = {
            let samples = samples.lock().unwrap();
            let end = (at + SECOND / 2).min(samples.len() / 2 * 2);
            samples[at..end].to_vec()
        };
        if piece.is_empty() {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        at += piece.len();
        for event in session.push(&sound(&piece)) {
            match event {
                tinyasr::Event::Commit(words) => {
                    add(&mut sure, &words);
                    text.lock().unwrap().clone_from(&sure);
                }
                tinyasr::Event::Partial { open, tail } => {
                    let mut all = sure.clone();
                    add(&mut all, &open);
                    add(&mut all, &tail);
                    *text.lock().unwrap() = all;
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Turns 16-bit mono samples, 16,000 a second, into text.
pub fn transcribe(samples: &[u8]) -> Result<String, String> {
    let ears = Ears::open()?;
    let sound = sound(samples);
    let Some(language) = ears.language(&sound)? else {
        return Ok(String::new()); // nobody spoke
    };
    let models = ears.models(language)?;
    let mut speech = tinyasr::Transcription::new(&models, language.model, tinyasr::DEFAULT_BEAM)?;
    speech.push(&sound);
    speech.finish();
    let mut text = String::new();
    for words in speech {
        add(&mut text, &words);
    }
    Ok(text)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_have_a_file_and_unique_names() {
        for (i, l) in LANGUAGES.iter().enumerate() {
            assert!(FILES.iter().any(|f| f.0 == l.pack), "{}", l.pack);
            assert_eq!(find(l.code), Some(&LANGUAGES[i]));
            assert_eq!(find(&l.name.to_uppercase()), Some(&LANGUAGES[i]));
        }
        let names = |codes: &[&str]| -> Vec<&str> {
            let picked: Vec<_> = codes.iter().filter_map(|c| find(c)).collect();
            needed(&picked).iter().map(|f| f.0).collect()
        };
        assert_eq!(names(&["en"]), [VAD, "en-ru-uk.tzf"]);
        // one pack serves both, but they still have to be told apart
        assert_eq!(names(&["en", "ru"]), [VAD, DETECTOR, "en-ru-uk.tzf"]);
    }

    #[test]
    fn removing_keeps_what_the_others_need() {
        let dir = std::env::temp_dir().join(format!("ds-remove-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let of = |codes: &str| -> Vec<_> { codes.split(' ').filter_map(find).collect() };
        for file in needed(&of("en ru de")) {
            fs::write(dir.join(file.0), "").unwrap();
        }
        let remove = |from: &str, code| remove_from(&dir, of(from), find(code).unwrap());
        let there = |name: &str| dir.join(name).exists();
        // not picked, but its model serves another
        assert!(remove("ru de", "en").unwrap().contains("remove that first"));
        assert!(remove("en ru de", "en").unwrap().contains("stays"));
        assert!(there("en-ru-uk.tzf"));
        assert_eq!(fs::read_to_string(dir.join("languages")).unwrap(), "ru de");
        remove("ru de", "de").unwrap();
        assert!(!there("fr-de.tzf") && !there(DETECTOR) && there(VAD));
        remove("ru", "ru").unwrap();
        assert!(!there("en-ru-uk.tzf") && !there(VAD));
        assert!(remove("", "ru").is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_a_whole_download_is_kept() {
        let mut packer = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        packer.write_all(b"model").unwrap();
        let packed = packer.finish().unwrap();
        let sum: String = Sha256::digest(&packed)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let path = std::env::temp_dir().join(format!("ds-speech-{}.tzf", std::process::id()));
        let size = packed.len() as u64;
        let cut = &packed[..packed.len() - 1];
        assert!(keep(cut, &path, size, &sum, &mut |_| ()).is_err());
        assert!(!path.exists());
        let mut last = 0;
        keep(&packed[..], &path, size, &sum, &mut |n| last = n).unwrap();
        assert_eq!((fs::read(&path).unwrap(), last), (b"model".to_vec(), size));
        fs::remove_file(&path).unwrap();
    }
}
