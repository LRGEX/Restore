//! The list of known games and where they save: the Ludusavi Manifest, made from PCGamingWiki.
//! A copy is built into the app. A newer one is fetched in the background, straight from
//! GitHub, so the list stays fresh without a new version of the app.
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

const URL: &str =
    "https://raw.githubusercontent.com/mtkennerly/ludusavi-manifest/data/data/manifest.yaml";

/// The same kind of file as the one on the PC. To refresh it before a release, copy the file
/// that the app wrote (`file_in`).
const BUILT_IN: &[u8] = include_bytes!("../assets/games-list.zst");

/// A part that is the ID of the player and nothing else. `*` can also be a save slot.
pub const PLAYER_ID: &str = "<id>";

const ASK_AGAIN_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// The list has 18 MB. More than this is not the list.
const MAX_BYTES: u64 = 100 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    SavedGames,
    Documents,
    PublicDocuments,
    LocalLow,
    Local,
    Roaming,
    ProgramData,
    Home,
    /// The folder of the installed game.
    Game,
}

/// One save place, for example `Documents` and `["My Game", "save*.dat"]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavePath {
    pub place: Place,
    /// In small letters. `*` and `?` stand for anything, `PLAYER_ID` too.
    pub parts: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Game {
    pub name: String,
    /// Names of its install folder in small letters. The name of the game is one of them.
    pub folders: Vec<String>,
    pub saves: Vec<SavePath>,
}

// ==================== THE FILE ====================

/// The text of the list and the version tag that GitHub gave it.
struct Copy {
    tag: String,
    yaml: String,
}

impl Copy {
    fn unpack(file: &[u8]) -> Result<Self, String> {
        let mut text = String::new();
        zstd::Decoder::new(file)
            .and_then(|d| d.take(MAX_BYTES).read_to_string(&mut text))
            .map_err(|e| e.to_string())?;
        let (tag, yaml) = text.split_once('\n').ok_or("no version tag")?;
        Ok(Self { tag: tag.to_string(), yaml: yaml.to_string() })
    }

    fn pack(&self) -> std::io::Result<Vec<u8>> {
        zstd::encode_all(format!("{}\n{}", self.tag, self.yaml).as_bytes(), 0)
    }

    /// The copy on the PC, or the built-in one when there is none or it is damaged.
    fn current(file: &Path) -> Self {
        std::fs::read(file)
            .ok()
            .and_then(|bytes| Self::unpack(&bytes).ok())
            .unwrap_or_else(|| Self::unpack(BUILT_IN).expect("the built-in games list is valid"))
    }
}

/// On this PC and not in the backup folder, so it uses no space in the cloud drive.
fn file_in(local_app_data: &Path) -> PathBuf {
    local_app_data.join("LRGEX").join("Restore").join("games-list.zst")
}

pub fn load(local_app_data: Option<&Path>) -> Vec<Game> {
    let file = local_app_data.map(file_in).unwrap_or_default();
    parse(&Copy::current(&file).yaml)
}

/// Get a newer list, at most once a day. The customer is never asked or told. When it fails,
/// the last good list stays and the log gets one line.
#[cfg(windows)]
pub fn update_in_background() {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    std::thread::spawn(move || {
        if let Err(e) = update(&file_in(Path::new(&local)), URL) {
            crate::synclog::write(&format!("[GAMES-LIST] not updated, the last list is used: {}", e));
        }
    });
}

fn update(file: &Path, url: &str) -> Result<(), String> {
    let age = std::fs::metadata(file).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    if age.is_some_and(|age| age < ASK_AGAIN_AFTER) {
        return Ok(());
    }
    let mut copy = Copy::current(file);
    let answer = ureq::get(url)
        .set("If-None-Match", &copy.tag)
        .timeout(Duration::from_secs(120))
        .call()
        .map_err(|e| e.to_string())?;
    // 304: our copy is still the newest. It is written again, so its date says "asked today".
    if answer.status() != 304 {
        copy = Copy {
            tag: answer.header("ETag").unwrap_or_default().to_string(),
            yaml: checked_download(answer.into_reader(), &copy)?,
        };
    }
    let bytes = copy.pack().map_err(|e| e.to_string())?;
    crate::config::write_atomic(file, &bytes, false).map_err(|e| e.to_string())
}

/// A cut or changed file must never replace a good list.
fn checked_download(answer: impl Read, current: &Copy) -> Result<String, String> {
    let mut yaml = String::new();
    answer.take(MAX_BYTES).read_to_string(&mut yaml).map_err(|e| e.to_string())?;
    let with_saves = |yaml: &str| parse(yaml).iter().filter(|g| !g.saves.is_empty()).count();
    let (new, old) = (with_saves(&yaml), with_saves(&current.yaml));
    if new * 10 < old * 9 {
        return Err(format!("the new list knows only {} games, the last one {}", new, old));
    }
    Ok(yaml)
}

// ==================== READING IT ====================

/// Read what the search needs. The file is written by a program and always looks like this:
///
/// ```yaml
/// Name of the game:
///   files:
///     "<winDocuments>/My Game":
///       tags:
///         - save
///       when:
///         - os: windows
///           store: steam
///   installDir:
///     My Game: {}
/// ```
fn parse(yaml: &str) -> Vec<Game> {
    let mut games: Vec<Game> = Vec::new();
    let mut section = "";
    let mut entry = Entry::default();
    let mut field = "";
    for line in yaml.lines() {
        let body = line.trim_start_matches(' ');
        let depth = line.len() - body.len();
        if depth <= 4 {
            if let Some(game) = games.last_mut() {
                std::mem::take(&mut entry).add_to(game);
            }
        }
        match depth {
            0 => {
                if let Some(name) = key(body) {
                    games.push(Game { folders: vec![name.to_lowercase()], name, ..Game::default() });
                }
            }
            2 => section = body,
            4 => match (section, key(body), games.last_mut()) {
                ("files:", Some(path), _) => entry.path = path,
                ("installDir:", Some(folder), Some(game)) => game.folders.push(folder.to_lowercase()),
                _ => {}
            },
            6 => field = body,
            _ if entry.path.is_empty() => {}
            _ => match field {
                "tags:" => entry.is_save |= body == "- save",
                "when:" => {
                    entry.conditions += usize::from(body.starts_with("- "));
                    let system = body.trim_start_matches("- ").strip_prefix("os: ");
                    entry.other_systems += usize::from(system.is_some_and(|os| os != "windows"));
                }
                _ => {}
            },
        }
    }
    if let Some(game) = games.last_mut() {
        entry.add_to(game);
    }
    games
}

/// One path below `files:`.
#[derive(Default)]
struct Entry {
    path: String,
    is_save: bool,
    conditions: usize,
    other_systems: usize,
}

impl Entry {
    fn add_to(self, game: &mut Game) {
        let is_for_windows = self.conditions == 0 || self.other_systems < self.conditions;
        if self.is_save && is_for_windows {
            game.saves.extend(save_path(&self.path));
        }
    }
}

/// The key of a `key:` or `key: {}` line. Names with special characters are in quotes.
fn key(line: &str) -> Option<String> {
    if line.starts_with('"') {
        return serde_json::Deserializer::from_str(line).into_iter::<String>().next()?.ok();
    }
    let key = line.strip_suffix(": {}").or_else(|| line.strip_suffix(':'))?;
    Some(key.to_string())
}

/// `None` for a store's own folder, the registry and everything that is not a normal place.
fn save_path(path: &str) -> Option<SavePath> {
    let lower = path.to_lowercase();
    let mut parts = lower.split('/').filter(|p| !p.is_empty()).peekable();
    let place = match parts.next()? {
        "<base>" => Place::Game,
        "<windocuments>" => Place::Documents,
        "<winappdata>" => Place::Roaming,
        "<winlocalappdata>" => Place::Local,
        "<winlocalappdata>low" => Place::LocalLow,
        "<winprogramdata>" => Place::ProgramData,
        "<winpublic>" => (parts.next()? == "documents").then_some(Place::PublicDocuments)?,
        "<home>" => Place::Home,
        _ => return None,
    };
    let mut parts: Vec<&str> = parts.collect();
    // The same places are also written in other ways
    let other_ways: &[(Place, &[&str], Place)] = &[
        (Place::Local, &["..", "locallow"], Place::LocalLow),
        (Place::Roaming, &["..", "locallow"], Place::LocalLow),
        (Place::Roaming, &["..", "local"], Place::Local),
        (Place::Home, &["appdata", "locallow"], Place::LocalLow),
        (Place::Home, &["appdata", "local"], Place::Local),
        (Place::Home, &["appdata", "roaming"], Place::Roaming),
        (Place::Home, &["documents"], Place::Documents),
        (Place::Home, &["saved games"], Place::SavedGames),
    ];
    let other = other_ways.iter().find(|(from, start, _)| *from == place && parts.starts_with(start));
    let place = other.map_or(place, |(_, start, to)| {
        parts.drain(..start.len());
        *to
    });
    if parts.is_empty() || parts.contains(&"..") {
        return None;
    }
    Some(SavePath { place, parts: parts.into_iter().map(without_placeholders).collect() })
}

/// `<storeUserId>` and the like can be anything.
fn without_placeholders(part: &str) -> String {
    if part == "<storeuserid>" {
        return PLAYER_ID.to_string();
    }
    let mut out = String::new();
    let mut rest = part;
    while let Some((before, after)) = rest.split_once('<') {
        let Some((_, end)) = after.split_once('>') else { break };
        out.push_str(before);
        out.push('*');
        rest = end;
    }
    out + rest
}

/// Does `name` fit `pattern`? Both in small letters.
pub fn fits(pattern: &str, name: &str) -> bool {
    fn fits(p: &[char], n: &[char]) -> bool {
        match (p.first(), n.first()) {
            (None, None) => true,
            (Some('*'), _) => fits(&p[1..], n) || (!n.is_empty() && fits(p, &n[1..])),
            (Some('?'), Some(_)) => fits(&p[1..], &n[1..]),
            (Some(a), Some(b)) if a == b => fits(&p[1..], &n[1..]),
            _ => false,
        }
    }
    if pattern == PLAYER_ID {
        return true;
    }
    if !is_pattern(pattern) {
        return pattern == name;
    }
    let chars = |s: &str| s.chars().collect::<Vec<_>>();
    fits(&chars(pattern), &chars(name))
}

pub fn is_pattern(part: &str) -> bool {
    part == PLAYER_ID || part.contains(['*', '?'])
}

/// The games whose folder is in `installed` (small letters).
pub fn installed_games<'a>(games: &'a [Game], installed: &HashSet<String>) -> Vec<&'a Game> {
    games.iter().filter(|g| g.folders.iter().any(|f| installed.contains(f))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;
    use std::io::Write;

    const SMALL: &str = r#"---
"\"Quoted\": Game":
  files:
    "<base>/Saves":
      tags:
        - config
        - save
      when:
        - os: windows
    "<home>/AppData/LocalLow/Studio/Game/<storeUserId>/slot?.dat":
      tags:
        - save
    "<winDocuments>/Only Settings":
      tags:
        - config
    "<winDocuments>/For Linux":
      tags:
        - save
      when:
        - os: linux
        - bit: 64
          os: mac
    "<winDocuments>/Both":
      tags:
        - save
      when:
        - os: linux
        - store: gog
  installDir:
    QuotedGame: {}
  steam:
    id: 10
Registry Game:
  registry:
    HKEY_CURRENT_USER/Software/Game:
      tags:
        - save
Unknown Game:
  steam:
    id: 20
"#;

    fn path(place: Place, parts: &[&str]) -> SavePath {
        SavePath { place, parts: parts.iter().map(|p| p.to_string()).collect() }
    }

    #[test]
    fn test_parse() {
        let games = parse(SMALL);
        assert_eq!(games.len(), 3);
        assert_eq!(games[0].name, "\"Quoted\": Game");
        assert_eq!(games[0].folders, ["\"quoted\": game", "quotedgame"]);
        assert_eq!(games[0].saves, [
            path(Place::Game, &["saves"]),
            path(Place::LocalLow, &["studio", "game", PLAYER_ID, "slot?.dat"]),
            path(Place::Documents, &["both"]),
        ]);
        assert!(games[1].saves.is_empty() && games[2].saves.is_empty());
        assert!(parse("").is_empty());
        assert!(parse("<html>\n  not a list\n        - save\n").is_empty());
    }

    #[test]
    fn test_save_path() {
        for (text, expected) in [
            ("<winLocalAppData>Low/A", Some(path(Place::LocalLow, &["a"]))),
            ("<winLocalAppData>/../LocalLow/A", Some(path(Place::LocalLow, &["a"]))),
            ("<home>/Documents/My Games/A", Some(path(Place::Documents, &["my games", "a"]))),
            ("<home>/Saved Games/A", Some(path(Place::SavedGames, &["a"]))),
            ("<home>/.game", Some(path(Place::Home, &[".game"]))),
            ("<winPublic>/Documents/A", Some(path(Place::PublicDocuments, &["a"]))),
            ("<winAppData>/A/user_<storeUserId>", Some(path(Place::Roaming, &["a", "user_*"]))),
            // Whole places, stores and everything outside the normal places
            ("<winDocuments>", None),
            ("<home>/AppData/Local", None),
            ("<base>/../Other", None),
            ("<winDocuments>/A/../../..", None),
            ("<root>/userdata/<storeUserId>/10/remote", None),
            ("<winDir>/game.ini", None),
            ("C:/Game", None),
            ("", None),
        ] {
            assert_eq!(save_path(text), expected, "{text}");
        }
    }

    #[test]
    fn test_fits() {
        for (pattern, name, expected) in [
            ("saves", "saves", true),
            ("saves", "saves2", false),
            ("*", "anything", true),
            ("save*.dat", "save_01.dat", true),
            ("save*.dat", "save_01.data", false),
            ("slot?", "slot1", true),
            ("slot?", "slot", false),
            (PLAYER_ID, "765", true),
            ("*a*b", "xxaxxb", true),
            ("حفظ?", "حفظ1", true),
        ] {
            assert_eq!(fits(pattern, name), expected, "{pattern} {name}");
        }
    }

    #[test]
    fn test_built_in_list_is_complete() {
        let games = load(None);
        assert!(games.len() > 50_000, "{}", games.len());
        let with_saves = games.iter().filter(|g| !g.saves.is_empty()).count();
        assert!(with_saves > 10_000, "{with_saves}");
        assert!(!Copy::unpack(BUILT_IN).unwrap().tag.is_empty());
        let witcher = games.iter().find(|g| g.name == "The Witcher 3: Wild Hunt").unwrap();
        assert!(witcher.saves.contains(&path(Place::Documents, &["the witcher 3", "gamesaves", "*.sav"])), "{witcher:?}");
    }

    #[test]
    fn test_damaged_copy_on_the_pc_is_not_used() {
        let t = TestDir::new("list_damaged");
        let good = Copy { tag: "t".into(), yaml: SMALL.into() }.pack().unwrap();
        let file = file_in(&t.path(""));
        crate::config::write_atomic(&file, &good, false).unwrap();
        assert_eq!(load(Some(&t.path(""))).len(), 3);
        for bad in [&good[..good.len() / 2], b"no list".as_slice(), b"".as_slice()] {
            std::fs::write(&file, bad).unwrap();
            assert!(load(Some(&t.path(""))).len() > 50_000);
        }
    }

    /// A web server for one answer. Gives back what the app asked.
    fn serve(answer: Vec<u8>) -> (String, std::thread::JoinHandle<String>) {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/list", server.local_addr().unwrap());
        let asked = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let mut question = Vec::new();
            let mut byte = [0];
            while !question.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() == 1 {
                question.push(byte[0]);
            }
            stream.write_all(&answer).unwrap();
            String::from_utf8(question).unwrap()
        });
        (url, asked)
    }

    fn ok(body: &str, length: usize) -> Vec<u8> {
        format!("HTTP/1.1 200 OK\r\nETag: \"new\"\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}").into_bytes()
    }

    /// A list that is old enough to ask again.
    fn old_list(t: &TestDir) -> (PathBuf, Vec<u8>) {
        let file = file_in(&t.path(""));
        let bytes = Copy { tag: "\"old\"".into(), yaml: SMALL.into() }.pack().unwrap();
        crate::config::write_atomic(&file, &bytes, false).unwrap();
        let two_days_ago = std::time::SystemTime::now() - Duration::from_secs(48 * 60 * 60);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(two_days_ago).unwrap();
        (file, bytes)
    }

    #[test]
    fn test_update_takes_a_new_list_and_then_waits_a_day() {
        let t = TestDir::new("list_new");
        let (file, _) = old_list(&t);
        let new = format!("{SMALL}New Game:\n  steam:\n    id: 30\n");
        let (url, asked) = serve(ok(&new, new.len()));
        update(&file, &url).unwrap();
        assert!(asked.join().unwrap().contains("If-None-Match: \"old\""));
        let copy = Copy::current(&file);
        assert_eq!((copy.tag.as_str(), copy.yaml), ("\"new\"", new));
        // Nobody answers at this address, so asking again would be an error
        update(&file, "http://127.0.0.1:1/").unwrap();
    }

    #[test]
    fn test_update_with_nothing_new_keeps_the_list_and_waits_a_day() {
        let t = TestDir::new("list_same");
        let (file, _) = old_list(&t);
        let (url, asked) = serve(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n".to_vec());
        update(&file, &url).unwrap();
        asked.join().unwrap();
        let copy = Copy::current(&file);
        assert_eq!((copy.tag.as_str(), copy.yaml.as_str()), ("\"old\"", SMALL));
        update(&file, "http://127.0.0.1:1/").unwrap();
    }

    #[test]
    fn test_failed_update_keeps_the_last_good_list() {
        for (what, answer) in [
            ("cut", ok(SMALL, SMALL.len() + 500)),
            ("another page", ok("<html></html>", 13)),
            ("empty", ok("", 0)),
            ("error", b"HTTP/1.1 500 Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()),
        ] {
            let t = TestDir::new("list_bad");
            let (file, bytes) = old_list(&t);
            let (url, asked) = serve(answer);
            assert!(update(&file, &url).is_err(), "{what}");
            asked.join().unwrap();
            assert_eq!(std::fs::read(&file).unwrap(), bytes, "{what}");
            assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1, "{what}");
        }
        // Without internet
        let t = TestDir::new("list_offline");
        let (file, bytes) = old_list(&t);
        assert!(update(&file, "http://127.0.0.1:1/").is_err());
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
    }
}
