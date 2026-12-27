//! Game-save detection & discovery.
//!
//! Path patterns distilled from community save-location data.
//! Two consumers:
//!   1. Lamp classification — is this protected folder game saves?
//!   2. "Find Game Saves" — search the save places of this PC (`gameplaces`). A folder needs
//!      two signs of a save, for example a save-like name and files in it. With one sign it
//!      is offered, but not selected. The list of known games (`games_list`) comes first, then
//!      the patterns here find the games that are not in it.

use crate::gameplaces::Places;
use crate::games_list::{self, Game, Place, SavePath};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;

// ==================== PATTERN KNOWLEDGE ====================

/// Single path segments that mark a save location (case-insensitive).
const SAVE_SEGMENTS: &[&str] = &[
    "save", "saves", "savedata", "savegame", "savegames", "savedgames",
    "saved games", "savesdir", "profiles", "remote", "wgs",
    "my games",
];

/// Multi-segment suffixes (specific engine/store layouts).
const SUFFIX_SHAPES: &[&str] = &[
    "bmgame/savedata",
    "game/saves",
    "www/save",
    "data/save",
];

/// Folder names that games use only for saves (small letters, exact match).
const SAVE_DIRS: &[&str] = &[
    "save", "saves", "savedata", "save data", "save_data", "savegame", "savegames",
    "save games", "save_games", "gamesave", "gamesaves", "game saves", "savedgames", "saved games", "savefiles", "autosaves",
    "quicksave", "quicksaves",
];

/// The same at the end of a longer name, like `MyGameSaves`. Weaker, because other
/// programs have such names too.
const SAVE_DIR_ENDINGS: &[&str] = &["saves", "savegames", "savedata", "savegame", "savefiles"];

/// Save files of game engines. Every extension with `sav` in it counts too. `.bak`, `.dat`
/// or `.json` never count alone, every program uses them.
const ENGINE_SAVE_EXTENSIONS: &[&str] = &["es3", "rvdata", "rvdata2", "rxdata", "lsd", "plr", "sol"];

/// Extensions that count only when the file name says that it is a save (`slot1.dat`).
const GENERIC_EXTENSIONS: &[&str] = &["dat", "bin", "json", "txt", "ini", "xml", "cfg", "data"];

/// File names of saves, compared without digits and signs: `Save_Slot 01` is `saveslot`.
const SAVE_FILE_NAMES: &[&str] = &[
    "save", "saves", "savegame", "savedgame", "savedata", "savefile", "saveslot", "slot",
    "autosave", "quicksave",
];

/// Folders in AppData that belong to a store. The saves in them are kept by that store.
const STORE_FOLDERS: &[&str] =
    &["packages", "epicgameslauncher", "gog.com", "origin", "ea desktop", "ubisoft game launcher"];

/// Folders in the user's places that belong to Windows and big programs.
const NOT_GAMES: &[&str] = &[
    "microsoft", "programs", "temp", "google", "mozilla", "adobe", "apple",
    "nvidia", "nvidia corporation", "epic", "unrealengine",
];

/// Folders inside a program that never hold saves. Skipping them keeps the search fast.
const NO_SAVES_INSIDE: &[&str] = &[
    "cache", "caches", "code cache", "gpucache", "shadercache", "webcache", "logs", "crashes",
    "crashpad", "crashreports", "crashdumps", "analytics", "indexeddb", "service worker", "local storage",
];

/// How deep to look below the folder of a program or game.
const MAX_DEPTH: usize = 4;
/// How many folders to open for one program or game. The limit is for each one, so a huge
/// project folder in Documents cannot hide the games next to it.
const MAX_FOLDERS: usize = 5_000;

fn segments(path: &str) -> Vec<String> {
    path.replace('\\', "/")
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase())
        .collect()
}

/// CLASSIFICATION: does this path LOOK like a game-save location?
/// Pure path-shape check (no disk access) — case-insensitive, any depth.
pub fn is_game_path(path: &str) -> bool {
    let segs = segments(path);
    if segs.is_empty() { return false; }

    // 1. Any save-named segment → strong shape match
    if segs.iter().any(|s| SAVE_SEGMENTS.contains(&s.as_str())) {
        return true;
    }
    // 2. Multi-segment suffix shapes (e.g. .../BMGame/SaveData)
    let joined = segs.join("/");
    if SUFFIX_SHAPES.iter().any(|s| joined.ends_with(s)) {
        return true;
    }
    // 3. Numeric-ID followed by a save segment (Steam/WB pattern):
    //    .../<id>/remote, .../<id>/savedata, .../<id>/saves …
    for w in segs.windows(2) {
        if w[0].chars().all(|c| c.is_ascii_digit()) && !w[0].is_empty()
            && SAVE_SEGMENTS.contains(&w[1].as_str()) {
            return true;
        }
    }
    false
}

/// PROTECTION LEVEL: numeric-ID paths must be protected at the level where the
/// ID folders become DIRECT children — that's what keeps Save-ID migration
/// (renumbering) working after a reinstall. Walks up to the parent of the
/// TOPMOST numeric segment BELOW `base`, so the result can never climb above
/// `base` (e.g. a numeric Windows username `12345`, a `D:\2024\Steam` library,
/// or a game folder named `140`). No numeric segment below `base` → path unchanged.
pub fn protection_level(path: &Path, base: &Path) -> PathBuf {
    let path_parts: Vec<_> = path.components().collect();
    let base_parts: Vec<_> = base.components().collect();
    if base_parts.is_empty() || path_parts.len() <= base_parts.len() {
        return path.to_path_buf();
    }
    let under_base = base_parts.iter().zip(path_parts.iter()).all(|(b, p)| {
        b.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&p.as_os_str().to_string_lossy())
    });
    if !under_base {
        return path.to_path_buf();
    }
    for i in base_parts.len()..path_parts.len() {
        let name = path_parts[i].as_os_str().to_string_lossy();
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
            // parent of this numeric segment (guaranteed >= base)
            return path_parts[..i].iter().collect();
        }
    }
    path.to_path_buf()
}

// ==================== DISCOVERY ====================

/// Note shown when Windows confirms a found save is inside a cloud sync root.
pub const CLOUD_DRIVE_NOTE: &str = "In your cloud drive";
/// Note shown when a found save sits beside the backup folder on a non-Windows drive.
pub const OTHER_DRIVE_NOTE: &str = "Not on your Windows drive";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundSave {
    /// The folder to offer.
    pub protect: PathBuf,
    /// The folder where the save was seen. `protect` can be above it, see `protection_level`.
    pub found: PathBuf,
    /// Name of the game, as far as the folders tell it.
    pub name: String,
    /// Where it was found, shown to the customer.
    pub reason: String,
    /// `false`: only one sign says that it is a save. It is offered, but not selected.
    pub sure: bool,
    /// `Some(...)` when this save is already in a cloud drive or beside the backup folder
    /// on another drive, so Find Game Saves leaves it unticked by default.
    pub skip_reason: Option<String>,
}

/// Search the known save places of this PC. Read-only and bounded. `taken` are the folders
/// that must not be offered again, also not a part of them or a folder around them.
/// `home` is the active LRGEX Restore backup folder, used to recognize saves beside it on
/// a non-Windows drive.
#[cfg(windows)]
pub fn find_game_saves(taken: &[String], home: &Path) -> Vec<FoundSave> {
    let places = Places::of_this_pc();
    let games = games_list::load(places.local.as_deref());
    let mut found = find_in(&places, &games, taken);
    let win_drive = crate::config::system_drive();
    apply_location_classification(&mut found, home, &win_drive, is_cloud_drive_path, path_has_link);
    found
}

fn find_in(places: &Places, games: &[Game], taken: &[String]) -> Vec<FoundSave> {
    let mut all = Vec::new();
    // The list first: it knows the real name of the game
    known_games(places, games, &mut all);
    saved_games(places, &mut all);
    for place in [Place::Documents, Place::PublicDocuments, Place::Local, Place::Roaming, Place::ProgramData] {
        if let Some(dir) = places.dir(place) {
            search_place(dir, label(place), &mut all);
        }
    }
    if let Some(place) = &places.local_low {
        unity_games(place, &mut all);
    }
    for game in places.games.iter().filter(|g| !g.in_steam_cloud) {
        game_folder(&game.dir, &mut all);
    }

    all.retain(|f| !is_too_big(&f.protect, places) || Some(&f.protect) == places.saved_games.as_ref());
    without_overlaps(all, taken)
}

/// Where it was found, for the customer.
fn label(place: Place) -> &'static str {
    match place {
        Place::SavedGames => "Windows Saved Games folder",
        Place::Documents => "Documents",
        Place::PublicDocuments => "Public Documents",
        Place::LocalLow => "AppData\\LocalLow",
        Place::Local => "AppData\\Local",
        Place::Roaming => "AppData\\Roaming",
        Place::ProgramData => "ProgramData",
        Place::Home => "User folder",
        Place::Game => "game install folder (save data only)",
    }
}

/// Saved Games as a whole, as in 1.7.5.
fn saved_games(places: &Places, all: &mut Vec<FoundSave>) {
    if let Some(dir) = places.saved_games.as_deref().filter(|d| dir_nonempty(d)) {
        all.push(found(dir, dir, dir, label(Place::SavedGames), true));
    }
}

/// One of the user's places, where every folder belongs to a program, a game or a company.
fn search_place(place: &Path, label: &str, all: &mut Vec<FoundSave>) {
    for app in subdirs(place) {
        let name = lower_name(&app);
        if is_no_game(&name) || crate::sync::should_skip_pub(&name) {
            continue;
        }
        // Folders that hold one folder for each game
        let games_reason = match name.as_str() {
            "my games" => Some("Documents/My Games"),
            "wb games" => Some("WB Games"),
            _ => None,
        };
        if let (Some(reason), "Documents") = (games_reason, label) {
            for game in subdirs(&app).into_iter().filter(|g| dir_nonempty(g)) {
                all.push(found(&game, &game, &game, reason, true));
            }
            continue;
        }
        let engine_games = match name.as_str() {
            "renpy" => Some(app.clone()),
            "godot" => Some(app.join("app_userdata")),
            _ => None,
        };
        if let Some(games) = engine_games {
            for game in subdirs(&games) {
                let is_shared = ["persistent", "tokens"].contains(&lower_name(&game).as_str());
                if !is_shared && has_file(&game) {
                    all.push(found(&game, &game, &game, label, true));
                }
            }
            continue;
        }
        for hit in search_app(&app) {
            all.push(found(&hit.dir, &hit.dir, &app, label, hit.sure));
        }
    }
}

/// `AppData\LocalLow\<company>\<game>` is where games made with Unity keep everything. The
/// save can be any file in it, so the whole game folder is offered.
fn unity_games(local_low: &Path, all: &mut Vec<FoundSave>) {
    let label = label(Place::LocalLow);
    for company in subdirs(local_low) {
        if is_no_game(&lower_name(&company)) {
            continue;
        }
        let mut games = subdirs(&company);
        // Some games have no company folder and save right here
        if has_save_file(&company) {
            games = vec![company];
        }
        for game in games {
            if NO_SAVES_INSIDE.contains(&lower_name(&game).as_str()) {
                continue;
            }
            if !search_app(&game).is_empty() {
                all.push(found(&game, &game, &game, label, true));
            } else if game.join("Player.log").is_file() && has_file(&game) {
                all.push(found(&game, &game, &game, label, false));
            }
        }
    }
}

/// The save folders inside the folder of an installed game. Never the game itself.
fn game_folder(game: &Path, all: &mut Vec<FoundSave>) {
    for save in find_save_subdirs(game) {
        let mut save = found(&save, &save, game, label(Place::Game), true);
        // Folders inside a game have technical names, like `BmGame`
        save.name = folder_name(game);
        if save.protect == game {
            // The ID folder is directly in the game folder: offer only the save
            save.protect = save.found.clone();
        }
        all.push(save);
    }
}

fn is_no_game(name: &str) -> bool {
    NOT_GAMES.contains(&name) || STORE_FOLDERS.contains(&name)
}

/// `base` is the folder of the game or program: nothing above it is ever offered.
fn found(protect: &Path, seen: &Path, base: &Path, reason: &str, sure: bool) -> FoundSave {
    FoundSave {
        protect: protection_level(protect, base),
        found: seen.to_path_buf(),
        name: game_name(protect, base),
        reason: if sure { reason.to_string() } else { format!("Maybe a game, {}", reason) },
        sure,
        skip_reason: None,
    }
}

/// The nearest folder name that is not only a word for saves, an ID or a user.
fn game_name(save: &Path, base: &Path) -> String {
    let says_nothing = |name: &str| {
        SAVE_DIRS.contains(&name)
            || [
                "saved", "remote", "data", "user", "users", "player", "players", "profiles",
                "settings", "system", "nand",
            ]
            .contains(&name)
            || is_number(name)
    };
    let named = save
        .ancestors()
        .take_while(|p| p.starts_with(base))
        .find(|p| !says_nothing(&lower_name(p)));
    folder_name(named.unwrap_or(base))
}

// ==================== KNOWN GAMES ====================

/// Search the places of the games in the list. It is written by many people, so it is never
/// trusted: a folder must really have a save in it and must belong to this game alone.
fn known_games(places: &Places, games: &[Game], all: &mut Vec<FoundSave>) {
    let mut disk = Disk::default();
    let mut hits = Vec::new();
    for game in games {
        for save in &game.saves {
            if let Some(dir) = places.dir(save.place) {
                known_save(dir, game, save, games, &mut disk, &mut hits);
            }
        }
    }
    let installed: HashSet<String> = places.games.iter().map(|g| lower_name(&g.dir)).collect();
    for game in games_list::installed_games(games, &installed) {
        let dirs = places.games.iter().filter(|g| game.folders.contains(&lower_name(&g.dir)));
        for dir in dirs.filter(|g| !g.in_steam_cloud) {
            for save in game.saves.iter().filter(|s| s.place == Place::Game) {
                known_save(&dir.dir, game, save, games, &mut disk, &mut hits);
            }
        }
    }
    // Two editions of a game can share a folder. The short name fits both.
    hits.sort_by_key(|f| f.name.len());
    all.extend(hits);
}

/// Look for one path of the list below `root`.
fn known_save(root: &Path, game: &Game, save: &SavePath, games: &[Game], disk: &mut Disk, hits: &mut Vec<FoundSave>) {
    if STORE_FOLDERS.contains(&save.parts[0].as_str()) {
        return;
    }
    // Up to the first part that can be anything, for example the ID of the player. Protecting
    // the folder above it also protects the next ID.
    let fixed = save.parts.iter().take_while(|p| !games_list::is_pattern(p)).count();
    for (path, is_dir) in disk.find(root, &save.parts) {
        if is_dir && !has_file(&path) {
            continue;
        }
        let dir = if is_dir { path.as_path() } else { path.parent().unwrap_or(root) };
        let above = path.ancestors().nth(save.parts.len() - fixed).unwrap_or(dir);
        let above_number = protection_level(above, root);
        let offer = [above_number.as_path(), above, dir]
            .into_iter()
            .filter(|d| dir.starts_with(d) && *d != root)
            .find(|d| save.place == Place::Game || !is_shared(d, root, save.place, game, games));
        if let Some(offer) = offer {
            hits.push(known(offer, dir, game, save.place));
        }
    }
}

fn known(protect: &Path, seen: &Path, game: &Game, place: Place) -> FoundSave {
    FoundSave {
        protect: protect.to_path_buf(),
        found: seen.to_path_buf(),
        name: game.name.clone(),
        reason: label(place).to_string(),
        sure: true,
        skip_reason: None,
    }
}

/// For each folder: does the games list know it as a game save on this PC?
/// Reuses the same `known_games` search as Find Game Saves. A folder counts when
/// it is the folder Find Game Saves would offer (`protect`), the folder where the
/// save was seen (`found`), or any folder between those two — never a parent like
/// `Documents`, `My Games`, or a shared company folder.
#[cfg(windows)]
pub fn are_known_game_saves(folders: &[PathBuf]) -> Vec<bool> {
    if folders.is_empty() {
        return Vec::new();
    }
    let places = Places::of_this_pc();
    if !folders.iter().any(|f| could_be_known_save(f, &places)) {
        return vec![false; folders.len()];
    }
    let games = games_list::load(places.local.as_deref());
    are_known_game_saves_in(folders, &places, &games)
}

fn could_be_known_save(folder: &Path, places: &Places) -> bool {
    if is_too_big(folder, places) {
        return false;
    }
    let dir = comparable(&folder.to_string_lossy());
    places
        .roots()
        .any(|root| is_inside(&dir, &comparable(&root.to_string_lossy())))
}

fn are_known_game_saves_in(folders: &[PathBuf], places: &Places, games: &[Game]) -> Vec<bool> {
    if folders.is_empty() || !folders.iter().any(|f| could_be_known_save(f, places)) {
        return vec![false; folders.len()];
    }
    let mut hits = Vec::new();
    known_games(places, games, &mut hits);
    hits.retain(|f| !is_too_big(&f.protect, places));
    let ranges: Vec<(String, String)> = hits
        .iter()
        .map(|f| (comparable(&f.protect.to_string_lossy()), comparable(&f.found.to_string_lossy())))
        .collect();
    folders
        .iter()
        .map(|folder| {
            if is_too_big(folder, places) {
                return false;
            }
            let dir = comparable(&folder.to_string_lossy());
            ranges
                .iter()
                .any(|(protect, found)| is_inside(&dir, protect) && is_inside(found, &dir))
        })
        .collect()
}

/// For each folder: does the list say that the folders in it are the IDs of players?
#[cfg(windows)]
pub fn are_player_id_folders(parents: &[PathBuf]) -> Vec<bool> {
    if parents.is_empty() {
        return Vec::new();
    }
    let places = Places::of_this_pc();
    let games = games_list::load(places.local.as_deref());
    parents.iter().map(|p| is_player_id_folder(p, &places, &games)).collect()
}

fn is_player_id_folder(parent: &Path, places: &Places, games: &[Game]) -> bool {
    let parent = comparable(&parent.to_string_lossy());
    let fits_in = |root: &Path, above_id: &[String]| {
        let root = comparable(&root.to_string_lossy());
        let below: Vec<&str> = match parent.strip_prefix(&root).and_then(|b| b.strip_prefix('\\')) {
            Some(below) => below.split('\\').collect(),
            None => return false,
        };
        below.len() == above_id.len()
            && above_id.iter().zip(below).all(|(pattern, name)| games_list::fits(pattern, name))
    };
    games.iter().any(|game| {
        game.saves.iter().any(|save| {
            let Some(id) = save.parts.iter().position(|p| p == games_list::PLAYER_ID) else {
                return false;
            };
            if save.place != Place::Game {
                return places.dir(save.place).is_some_and(|root| fits_in(root, &save.parts[..id]));
            }
            let mut dirs = places.games.iter().filter(|g| game.folders.contains(&lower_name(&g.dir)));
            dirs.any(|g| fits_in(&g.dir, &save.parts[..id]))
        })
    })
}

/// Do two other games save deeper in this folder? Then it is a folder for many games, like
/// `My Games` or the one of a company, and not the save of this game.
fn is_shared(dir: &Path, root: &Path, place: Place, game: &Game, games: &[Game]) -> bool {
    let Ok(below) = dir.strip_prefix(root) else {
        return true;
    };
    let parts: Vec<String> = below.iter().map(|p| p.to_string_lossy().to_lowercase()).collect();
    let is_deeper = |s: &SavePath| s.place == place && s.parts.len() > parts.len() && s.parts.starts_with(&parts);
    games.iter().filter(|g| g.name != game.name && g.saves.iter().any(is_deeper)).take(2).count() == 2
}

/// The folders that were already opened. Thousands of games share a few places, so this
/// makes the search of the whole list fast.
#[derive(Default)]
struct Disk(HashMap<PathBuf, Rc<Entries>>);

/// (name in small letters, path, is it a folder)
type Entries = Vec<(String, PathBuf, bool)>;

impl Disk {
    /// Everything in `dir`, without links.
    fn list(&mut self, dir: &Path) -> Rc<Entries> {
        if let Some(known) = self.0.get(dir) {
            return known.clone();
        }
        let entries = std::fs::read_dir(dir).map(|entries| -> Entries {
            entries
                .flatten()
                .filter_map(|e| {
                    let kind = e.file_type().ok()?;
                    let path = e.path();
                    (kind.is_dir() || kind.is_file()).then(|| (lower_name(&path), path, kind.is_dir()))
                })
                .collect()
        });
        let list = Rc::new(entries.unwrap_or_default());
        self.0.insert(dir.to_path_buf(), list.clone());
        list
    }

    /// Everything below `root` that fits `parts`, and if it is a folder.
    fn find(&mut self, root: &Path, parts: &[String]) -> Vec<(PathBuf, bool)> {
        let mut found = vec![(root.to_path_buf(), true)];
        for part in parts {
            let mut next = Vec::new();
            for (dir, _) in found.into_iter().filter(|(_, is_dir)| *is_dir) {
                let entries = self.list(&dir);
                let fitting = entries.iter().filter(|(name, _, _)| games_list::fits(part, name));
                next.extend(fitting.map(|(_, path, is_dir)| (path.clone(), *is_dir)));
            }
            found = next;
        }
        found
    }
}

// ==================== SIGNS OF A SAVE ====================

#[derive(Debug, Clone, PartialEq, Eq)]
struct Hit {
    dir: PathBuf,
    sure: bool,
}

/// Every folder below `app` (or `app` itself) that shows a sign of a save.
fn search_app(app: &Path) -> Vec<Hit> {
    let mut hits = Vec::new();
    // The upper folders first, saves are rarely deep
    let mut to_open = VecDeque::from([(app.to_path_buf(), 0)]);
    let mut opened = 0;
    while let Some((dir, depth)) = to_open.pop_front() {
        opened += 1;
        if opened > MAX_FOLDERS {
            break;
        }
        if let Some(sure) = save_files(&dir) {
            hits.push(Hit { dir: dir.clone(), sure });
        }
        for sub in subdirs(&dir) {
            let name = lower_name(&sub);
            if NO_SAVES_INSIDE.contains(&name.as_str()) || crate::sync::should_skip_pub(&name) {
                continue;
            }
            // `<ID>\remote` is the folder that games write through the Steam API
            let is_steam_api = name == "remote" && is_number(&lower_name(&dir));
            if SAVE_DIRS.contains(&name.as_str()) || is_steam_api {
                if has_file(&sub) {
                    hits.push(Hit { dir: sub, sure: true });
                }
                continue;
            }
            if SAVE_DIR_ENDINGS.iter().any(|end| name.ends_with(end)) && has_file(&sub) {
                hits.push(Hit { dir: sub.clone(), sure: false });
            }
            if depth < MAX_DEPTH {
                to_open.push_back((sub, depth + 1));
            }
        }
    }
    hits
}

/// Do the files directly in `dir` look like saves? `Some(true)` when both the name and the
/// extension of a file fit, `Some(false)` when only the extension does.
fn save_files(dir: &Path) -> Option<bool> {
    let mut only_extension = false;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let extension = path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
        let is_save_extension = (extension.contains("sav") && extension != "saver")
            || ENGINE_SAVE_EXTENSIONS.contains(&extension.as_str());
        if !is_save_extension && !GENERIC_EXTENSIONS.contains(&extension.as_str()) {
            continue;
        }
        let word: String = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default()
            .chars()
            .filter(|c| c.is_alphabetic())
            .collect();
        if SAVE_FILE_NAMES.contains(&word.as_str()) {
            return Some(true);
        }
        only_extension |= is_save_extension;
    }
    only_extension.then_some(false)
}

fn has_save_file(dir: &Path) -> bool {
    save_files(dir).is_some()
}

/// Is there a file in `dir` or up to three folders below? Logs, caches and the files that
/// Windows itself puts into folders do not count.
fn has_file(dir: &Path) -> bool {
    fn counts(file: &Path) -> bool {
        let name = lower_name(file);
        !name.ends_with(".log") && !["output_log.txt", "desktop.ini", "thumbs.db"].contains(&name.as_str())
    }
    fn look(dir: &Path, depth: usize) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        let mut below = Vec::new();
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(t) if t.is_file() && counts(&entry.path()) => return true,
                Ok(t) if t.is_dir() => below.push(entry.path()),
                _ => {}
            }
        }
        below.retain(|d| !NO_SAVES_INSIDE.contains(&lower_name(d).as_str()));
        depth < 3 && below.iter().any(|d| look(d, depth + 1))
    }
    look(dir, 0)
}

/// Every save-named folder inside a game install folder.
fn find_save_subdirs(game_dir: &Path) -> Vec<PathBuf> {
    let mut saves = Vec::new();
    let mut to_open = VecDeque::from([(game_dir.to_path_buf(), 0)]);
    let mut opened = 0;
    while let Some((dir, depth)) = to_open.pop_front() {
        opened += 1;
        if opened > MAX_FOLDERS {
            break;
        }
        for sub in subdirs(&dir) {
            if crate::sync::should_skip_pub(&lower_name(&sub)) {
                continue;
            }
            // Check only the path BELOW `game_dir` so a Steam library sitting inside
            // a folder named "Saves" or "Profiles" does not match every subfolder.
            let is_save = sub
                .strip_prefix(game_dir)
                .is_ok_and(|rel| is_game_path(&rel.to_string_lossy()));
            if is_save && has_file(&sub) {
                saves.push(sub);
            } else if depth < 3 {
                to_open.push_back((sub, depth + 1));
            }
        }
    }
    saves
}

// ==================== WHAT MAY BE OFFERED ====================

/// A whole place, a whole game or anything above them, like a drive or the user folder.
fn is_too_big(dir: &Path, places: &Places) -> bool {
    let dir = comparable(&dir.to_string_lossy());
    places.roots().any(|root| is_inside(&comparable(&root.to_string_lossy()), &dir))
}

/// Offer every folder once. A sure result wins over an unsure one, then the outer folder.
fn without_overlaps(mut all: Vec<FoundSave>, taken: &[String]) -> Vec<FoundSave> {
    all.sort_by_key(|f| (!f.sure, f.protect.components().count()));
    let mut seen: Vec<String> = taken.iter().map(|t| comparable(t)).collect();
    all.retain(|f| {
        let dir = comparable(&f.protect.to_string_lossy());
        let is_new = !seen.iter().any(|s| is_inside(&dir, s) || is_inside(s, &dir));
        if is_new {
            seen.push(dir);
        }
        is_new
    });
    all.sort_by_key(|f| (!f.sure, f.name.to_lowercase()));
    all
}

/// Small letters, one kind of slash and no short 8.3 names (`RUNNER~1`), so the same folder
/// is always the same text.
fn comparable(path: &str) -> String {
    let path = crate::pathutil::expand_short_path(path).to_lowercase().replace('/', "\\");
    path.trim_end_matches('\\').to_string()
}

/// Is `dir` the same folder as `outer` or below it? Both from `comparable`.
fn is_inside(dir: &str, outer: &str) -> bool {
    dir.strip_prefix(outer).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

// ==================== FORMAT-SAFE LOCATION CHECK ====================

#[cfg(windows)]
type CfGetSyncRootInfoByPathFn = unsafe extern "system" fn(
    file_path: *const u16,
    info_class: u32,
    info_buffer: *mut std::ffi::c_void,
    info_buffer_len: u32,
    returned_len: *mut u32,
) -> i32;

/// Load `CldApi.dll!CfGetSyncRootInfoByPath` dynamically from System32 once per process,
/// so the app still starts on Windows builds without `CldApi.dll`.
#[cfg(windows)]
fn load_cf_get_sync_root_info() -> Option<CfGetSyncRootInfoByPathFn> {
    static FN: std::sync::OnceLock<Option<CfGetSyncRootInfoByPathFn>> = std::sync::OnceLock::new();
    *FN.get_or_init(|| {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn LoadLibraryExW(
                lp_lib_file_name: *const u16,
                h_file: *mut std::ffi::c_void,
                dw_flags: u32,
            ) -> *mut std::ffi::c_void;
            fn GetProcAddress(
                h_module: *mut std::ffi::c_void,
                lp_proc_name: *const u8,
            ) -> *const std::ffi::c_void;
        }
        // LOAD_LIBRARY_SEARCH_SYSTEM32: load only from System32, never cwd/app dir.
        const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
        let dll: Vec<u16> = std::ffi::OsStr::new("CldApi.dll")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let module = LoadLibraryExW(
                dll.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            if module.is_null() {
                return None;
            }
            let sym = GetProcAddress(module, b"CfGetSyncRootInfoByPath\0".as_ptr());
            if sym.is_null() {
                return None;
            }
            Some(std::mem::transmute::<*const std::ffi::c_void, CfGetSyncRootInfoByPathFn>(sym))
        }
    })
}

/// True only when Windows (`CldApi.dll!CfGetSyncRootInfoByPath`) confirms that `path`
/// is inside a registered cloud sync root. Queries metadata only (never downloads cloud
/// files) and returns `false` on any error or when `CldApi.dll` is unavailable.
#[cfg(windows)]
pub(crate) fn is_cloud_drive_path(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let Some(cf_fn) = load_cf_get_sync_root_info() else {
        return false;
    };
    const CF_SYNC_ROOT_INFO_BASIC: u32 = 0;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut buf = [0u64; 8];
    let mut returned = 0u32;
    let hr = unsafe {
        cf_fn(
            wide.as_ptr(),
            CF_SYNC_ROOT_INFO_BASIC,
            buf.as_mut_ptr() as *mut std::ffi::c_void,
            std::mem::size_of_val(&buf) as u32,
            &mut returned,
        )
    };
    hr >= 0
}

#[cfg(not(windows))]
pub(crate) fn is_cloud_drive_path(_path: &Path) -> bool {
    false
}

/// Returns `true` if `path` or any ancestor directory component is a symlink or
/// directory junction, or if metadata cannot be read (doubt -> fail safe, keep ticked).
/// Cloud Files reparse points are NOT symlinks or junctions (`is_symlink()` is `false`).
fn path_has_link(path: &Path) -> bool {
    if !path.is_absolute() {
        return true;
    }
    for ancestor in path.ancestors() {
        if ancestor.parent().is_none() {
            break;
        }
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return true;
                }
            }
            Err(_) => return true,
        }
    }
    false
}

/// Single shared rule for whether a found save is left unticked by default because a
/// Windows format will not delete it:
/// 1. Windows confirms it is inside a cloud sync root -> `Some(CLOUD_DRIVE_NOTE)`.
/// 2. Else it is inside the backup home's parent (or the home itself) AND that folder
///    is not on the Windows system drive -> `Some(OTHER_DRIVE_NOTE)`.
/// 3. Everything else, every error, and any symlink/junction -> `None` (keep normal ticking).
pub(crate) fn classify_save_location(
    save: &Path,
    home: &Path,
    windows_drive: &str,
    is_cloud: impl Fn(&Path) -> bool,
    has_link: impl Fn(&Path) -> bool,
) -> Option<&'static str> {
    if has_link(save) {
        return None;
    }
    if is_cloud(save) {
        return Some(CLOUD_DRIVE_NOTE);
    }
    let scope = home.parent().unwrap_or(home);
    if has_link(scope) {
        return None;
    }
    let scope_str = comparable(&scope.to_string_lossy());
    let Some(scope_drive) = crate::config::drive_letter(&scope_str) else {
        return None;
    };
    let Some(win_drive) = crate::config::drive_letter(windows_drive) else {
        return None;
    };
    if scope_drive.eq_ignore_ascii_case(&win_drive) {
        return None;
    }
    let save_str = comparable(&save.to_string_lossy());
    if is_inside(&save_str, &scope_str) {
        return Some(OTHER_DRIVE_NOTE);
    }
    None
}

fn apply_location_classification(
    found: &mut [FoundSave],
    home: &Path,
    windows_drive: &str,
    is_cloud: impl Fn(&Path) -> bool,
    has_link: impl Fn(&Path) -> bool,
) {
    for item in found.iter_mut() {
        item.skip_reason = if item.found != item.protect && has_link(&item.found) {
            None
        } else {
            classify_save_location(&item.protect, home, windows_drive, &is_cloud, &has_link)
                .map(str::to_string)
        };
    }
    found.sort_by_key(|f| (f.skip_reason.is_some(), !f.sure, f.name.to_lowercase()));
}

// ==================== HELPERS ====================

fn folder_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

fn lower_name(path: &Path) -> String {
    folder_name(path).to_lowercase()
}

fn is_number(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_digit())
}

/// The folders in `dir`, without links: they lead to a folder that is somewhere else.
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default()
}

fn dir_nonempty(p: &Path) -> bool {
    std::fs::read_dir(p).map(|mut d| d.next().is_some()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_friend_batman_paths() {
        // The two real-world paths that started this feature — MUST light up.
        assert!(is_game_path(r"C:\Users\pCd\Documents\WB Games\Batman Arkham Knight\208650\SaveData\backup"));
        assert!(is_game_path(r"C:\Games\Batman - Arkham Knight\BmGame\SaveData"));
    }

    #[test]
    fn test_game_path_shapes() {
        assert!(is_game_path(r"C:\Users\X\Documents\My Games\Some Game"));
        assert!(is_game_path(r"D:\Steam\userdata\123\208650\remote"));
        assert!(is_game_path(r"E:\Games\Weird\save"));
        assert!(is_game_path(r"C:\Anything\Saved Games"));
        assert!(!is_game_path(r"C:\Users\X\Documents\homework"));
        assert!(!is_game_path(r"C:\Program Files\App\logs"));
        assert!(!is_game_path(""));
    }

    #[test]
    fn test_protection_level_numeric_walkup() {
        // numeric ID below base → protect at parent of the topmost numeric segment below base
        let p = protection_level(
            Path::new(r"C:\Steam\userdata\12345\208650\remote"),
            Path::new(r"C:\Steam\userdata"),
        );
        assert_eq!(p, Path::new(r"C:\Steam\userdata"));

        let p = protection_level(
            Path::new(r"C:\Docs\WB Games\Batman Arkham Knight\313100\SaveData"),
            Path::new(r"C:\Docs\WB Games\Batman Arkham Knight"),
        );
        assert_eq!(p, Path::new(r"C:\Docs\WB Games\Batman Arkham Knight"));

        // Same Batman path even when the Windows user folder is numeric
        let p = protection_level(
            Path::new(r"C:\Users\12345\Documents\WB Games\Batman Arkham Knight\313100\SaveData"),
            Path::new(r"C:\Users\12345\Documents\WB Games\Batman Arkham Knight"),
        );
        assert_eq!(
            p,
            Path::new(r"C:\Users\12345\Documents\WB Games\Batman Arkham Knight")
        );

        // Normal cases unchanged
        let p = protection_level(
            Path::new(r"C:\Games\Batman\BmGame\SaveData"),
            Path::new(r"C:\Games\Batman"),
        );
        assert_eq!(p, Path::new(r"C:\Games\Batman\BmGame\SaveData"));

        let p = protection_level(
            Path::new(r"C:\Users\X\Saved Games"),
            Path::new(r"C:\Users\X\Saved Games"),
        );
        assert_eq!(p, Path::new(r"C:\Users\X\Saved Games"));

        let p = protection_level(
            Path::new(r"C:\Users\X\Documents\My Games\Cyberpunk"),
            Path::new(r"C:\Users\X\Documents\My Games\Cyberpunk"),
        );
        assert_eq!(p, Path::new(r"C:\Users\X\Documents\My Games\Cyberpunk"));

        let p = protection_level(
            Path::new(r"C:\Users\X\AppData\Local\Packages\Studio.Game_abc"),
            Path::new(r"C:\Users\X\AppData\Local\Packages\Studio.Game_abc"),
        );
        assert_eq!(
            p,
            Path::new(r"C:\Users\X\AppData\Local\Packages\Studio.Game_abc")
        );
    }

    #[test]
    fn test_protection_level_never_climbs_above_base() {
        // Bad case 1: Windows username is all digits ("12345") — must NOT offer C:\Users
        let sg = Path::new(r"C:\Users\12345\Saved Games");
        assert_eq!(protection_level(sg, sg), sg);

        let my_game = Path::new(r"C:\Users\12345\Documents\My Games\Skyrim");
        assert_eq!(protection_level(my_game, my_game), my_game);

        let ms_pkg = Path::new(r"C:\Users\12345\AppData\Local\Packages\Studio.Game_abc");
        assert_eq!(protection_level(ms_pkg, ms_pkg), ms_pkg);

        // Bad case 2: Steam library under a numeric folder ("D:\2024\Steam") — must NOT offer D:\
        let lib_game = Path::new(r"D:\2024\Steam\steamapps\common\Batman");
        let lib_save = Path::new(r"D:\2024\Steam\steamapps\common\Batman\BmGame\SaveData");
        assert_eq!(protection_level(lib_save, lib_game), lib_save);

        // Bad case 3: Steam game folder named "140" — must NOT offer steamapps\common
        let game_140 = Path::new(r"D:\Steam\steamapps\common\140");
        let save_140 = Path::new(r"D:\Steam\steamapps\common\140\SaveData");
        assert_eq!(protection_level(save_140, game_140), save_140);

        let save_140_nested_id = Path::new(r"D:\Steam\steamapps\common\140\313100\SaveData");
        assert_eq!(protection_level(save_140_nested_id, game_140), game_140);

        // Number-only game folder in Documents\My Games — must NOT offer My Games or C:\Users
        let numeric_my_game = Path::new(r"C:\Users\Player\Documents\My Games\2048");
        assert_eq!(protection_level(numeric_my_game, numeric_my_game), numeric_my_game);

        let numeric_user_and_game = Path::new(r"C:\Users\12345\Documents\My Games\140");
        assert_eq!(
            protection_level(numeric_user_and_game, numeric_user_and_game),
            numeric_user_and_game
        );
    }

    use crate::gameplaces::InstalledGame;
    use crate::testdir::TestDir;

    /// (folder below the test folder with `/`, name, selected) of everything found.
    fn search(t: &TestDir, taken: &[&str]) -> Vec<(String, String, bool)> {
        search_with_games(t, &[], taken)
    }

    fn search_with_games(t: &TestDir, games: &[(&str, bool)], taken: &[&str]) -> Vec<(String, String, bool)> {
        search_with_list(t, games, &[], taken)
    }

    fn search_with_list(t: &TestDir, games: &[(&str, bool)], list: &[Game], taken: &[&str]) -> Vec<(String, String, bool)> {
        let mut places = Places::of_profile(&t.path(""));
        places.games = games
            .iter()
            .map(|(dir, in_steam_cloud)| InstalledGame { dir: t.path(dir), in_steam_cloud: *in_steam_cloud })
            .collect();
        let taken: Vec<String> = taken.iter().map(|p| t.path(p).to_string_lossy().to_string()).collect();
        let mut found: Vec<_> = find_in(&places, list, &taken)
            .into_iter()
            .map(|f| {
                let below = f.protect.strip_prefix(t.path("")).unwrap().to_string_lossy().replace('\\', "/");
                (below, f.name, f.sure)
            })
            .collect();
        found.sort();
        found
    }

    fn one(dir: &str, name: &str, sure: bool) -> Vec<(String, String, bool)> {
        vec![(dir.to_string(), name.to_string(), sure)]
    }

    /// The folders of real games, as they are on a real PC.
    #[test]
    fn test_games_that_must_be_found() {
        for (file, dir, name) in [
            // Unreal
            ("AppData/Local/ReadyOrNot/Saved/SaveGames/Slot.sav", "AppData/Local/ReadyOrNot/Saved/SaveGames", "ReadyOrNot"),
            ("AppData/Local/Chameleon/Saved/SaveGames/a.sav", "AppData/Local/Chameleon/Saved/SaveGames", "Chameleon"),
            ("AppData/Local/Studio/Game/Saved/SaveGames/765/a.sav", "AppData/Local/Studio/Game/Saved/SaveGames", "Game"),
            // Unity
            ("AppData/LocalLow/It's Happening/PlateUp/Profile/16.plateupsave", "AppData/LocalLow/It's Happening/PlateUp", "PlateUp"),
            ("AppData/LocalLow/Lizard/Shape of Dreams/QuickSave/a.json", "AppData/LocalLow/Lizard/Shape of Dreams", "Shape of Dreams"),
            ("AppData/LocalLow/Not Knowing/Cleared Hot/savegame.json", "AppData/LocalLow/Not Knowing/Cleared Hot", "Cleared Hot"),
            ("AppData/LocalLow/OneFolderGame/save.dat", "AppData/LocalLow/OneFolderGame", "OneFolderGame"),
            // Other engines
            ("AppData/Roaming/RenPy/Novel-123/1-1-LT1.save", "AppData/Roaming/RenPy/Novel-123", "Novel-123"),
            ("AppData/Roaming/Godot/app_userdata/Tiny Game/x.tres", "AppData/Roaming/Godot/app_userdata/Tiny Game", "Tiny Game"),
            // A save folder with files
            ("AppData/Roaming/StardewValley/Saves/Farm_1/Farm_1", "AppData/Roaming/StardewValley/Saves", "StardewValley"),
            ("Documents/Studio/Big Game/Save Games/1.x", "Documents/Studio/Big Game/Save Games", "Big Game"),
            ("ProgramData/Old Game/savegame/a.x", "ProgramData/Old Game/savegame", "Old Game"),
            ("Documents/The Witcher 3/gamesaves/AutoSave_51d43.sav", "Documents/The Witcher 3/gamesaves", "The Witcher 3"),
            ("Documents/Bannerlord/Game Saves/Native/lrg.sav", "Documents/Bannerlord/Game Saves", "Bannerlord"),
            // The file name and the extension say it
            ("Documents/Racer/slot1.dat", "Documents/Racer", "Racer"),
            ("AppData/Roaming/Racer/Save_Slot 02.json", "AppData/Roaming/Racer", "Racer"),
            // The folder above the ID, so a new ID is protected too
            ("AppData/Roaming/Shooter/players/76561/save.dat", "AppData/Roaming/Shooter/players", "Shooter"),
            ("Documents/The Game/123/SaveData/a.x", "Documents/The Game", "The Game"),
            ("Public/Documents/Emu/RUNE/3768760/remote/x", "Public/Documents/Emu/RUNE", "RUNE"),
            // As in 1.7.5
            ("Documents/My Games/Skyrim/anything.txt", "Documents/My Games/Skyrim", "Skyrim"),
            ("Documents/WB Games/Batman/313100/SaveData/a", "Documents/WB Games/Batman", "Batman"),
            ("Saved Games/id Software/base/a.x", "Saved Games", "Saved Games"),
        ] {
            let t = TestDir::new("found");
            t.file(file, "x");
            assert_eq!(search(&t, &[]), one(dir, name, true), "{file}");
        }
    }

    /// Programs of a real PC that look a little like games.
    #[test]
    fn test_programs_that_must_not_be_offered() {
        let t = TestDir::new("programs");
        for file in [
            "AppData/Roaming/kdenlive/profiles/customprofile",
            "AppData/Roaming/Typora/profile.data",
            "AppData/Roaming/ElegooSlicer/ota/profiles/Elegoo.json",
            "AppData/Roaming/Ulanzi/UlanziDeck/System/Images/ScreenSave/a.png",
            "AppData/Roaming/Ulanzi/UlanziDeck/ProfilesV2/a.ulanziProfile/Profiles/a.json",
            "AppData/Roaming/DisplayFusion/settings.xml",
            "AppData/Roaming/Editor/settings.json",
            "AppData/Roaming/Editor/saved_searches.json",
            "AppData/Local/CrashReportClient/Saved/Config/a.ini",
            "AppData/Local/EpicGamesLauncher/Saved/SaveGames/a.sav",
            "AppData/Local/UnrealEngine/5.6/Saved/SaveGames/a.sav",
            "AppData/Local/Epic Games/Epic Online Services/InstallHelper/CrashLogs/Saved/a.txt",
            "AppData/Local/Autodesk/Autodesk Fusion 360/X/CrashRecovery/AutoSavedFileList.xml",
            "AppData/Local/PowerToys/DSCModules/microsoft.powertoys.KeyboardManager.profile.dsc.resource.json",
            "AppData/Local/NVIDIA Corporation/NVIDIA App/NvBackend/Recommendations/squad/a.json",
            "AppData/Local/hermes/skills/.archive/game-save-management/SKILL.md",
            "AppData/Local/Origin/Cloud Saves/a.x",
            "AppData/Local/Google/Chrome/User Data/Saves/a.x",
            "AppData/Local/Packages/Studio.Game_abc/SystemAppData/wgs/a",
            "AppData/Local/Player/screen.saver",
            "ProgramData/Mozilla-1de4eec8/profile_count_308046B0AF4A39CB.json",
            "Documents/backup.bak",
            "Documents/loose.sav",
            "Documents/Work/report.txt",
            "Documents/Project/node_modules/lib/saves/a.js",
            // Only logs: the save of these games is somewhere else
            "AppData/LocalLow/Squad/Kerbal Space Program/Player.log",
            "AppData/LocalLow/Squad/Kerbal Space Program/Unity/39811e89-d29d/Analytics/values",
            "AppData/LocalLow/Eleon/Empyrion/output_log.txt",
            "AppData/LocalLow/Unity/CrashReports/a.x",
            // No files in it
            "AppData/Roaming/Empty Game/Saves/desktop.ini",
        ] {
            t.file(file, "x");
        }
        std::fs::create_dir_all(t.path("Documents/Never Played/Saves/Slot")).unwrap();
        assert_eq!(search(&t, &[]), []);
    }

    #[test]
    fn test_one_sign_is_offered_but_not_selected() {
        for (file, dir, name) in [
            // SPSS saves its data as .sav
            ("Documents/Statistics/answers.sav", "Documents/Statistics", "Statistics"),
            ("AppData/Roaming/Tool/MyToolSaves/a.x", "AppData/Roaming/Tool/MyToolSaves", "MyToolSaves"),
        ] {
            let t = TestDir::new("unsure");
            t.file(file, "x");
            assert_eq!(search(&t, &[]), one(dir, name, false), "{file}");
        }
        // Unity without any sign of a save
        let t = TestDir::new("unsure");
        t.file("AppData/LocalLow/Keepsake/Jump Space/Player.log", "x");
        t.file("AppData/LocalLow/Keepsake/Jump Space/state.x", "x");
        assert_eq!(search(&t, &[]), one("AppData/LocalLow/Keepsake/Jump Space", "Jump Space", false));
    }

    #[test]
    fn test_every_save_folder_once() {
        let t = TestDir::new("once");
        // Both save folders of a game, but nothing inside them again
        t.file("AppData/Local/Game/Saved/SaveGames/Slots/slot1.sav", "x");
        t.file("AppData/Local/Game/Other/Saves/slot1.sav", "x");
        // A sure folder wins over the unsure one around it
        t.file("Documents/Lab/a.sav", "x");
        t.file("Documents/Lab/Game/Saves/a.x", "x");
        // Two users of one game are one folder
        t.file("Documents/Shooter/users/111/savedata/a", "x");
        t.file("Documents/Shooter/users/222/savedata/a", "x");
        let dirs: Vec<String> = search(&t, &[]).into_iter().map(|f| f.0).collect();
        assert_eq!(dirs, [
            "AppData/Local/Game/Other/Saves",
            "AppData/Local/Game/Saved/SaveGames",
            "Documents/Lab/Game/Saves",
            "Documents/Shooter/users",
        ]);
    }

    #[test]
    fn test_more_than_twenty_games_are_all_shown() {
        let t = TestDir::new("many");
        for i in 0..45 {
            t.file(&format!("Documents/My Games/Game {i}/a.x"), "x");
        }
        assert_eq!(search(&t, &[]).len(), 45);
    }

    #[test]
    fn test_protected_folders_are_not_offered_again() {
        let t = TestDir::new("taken");
        t.file("AppData/Local/Game/Saved/SaveGames/a.sav", "x");
        t.file("AppData/Local/Game 2/Saved/SaveGames/a.sav", "x");
        let second = one("AppData/Local/Game 2/Saved/SaveGames", "Game 2", true);
        for taken in [
            "AppData/Local/Game/Saved/SaveGames",
            "AppData/Local/Game",
            "AppData/Local/Game/Saved/SaveGames/deeper",
            "appdata/local/GAME/saved",
        ] {
            // "Game 2" starts with the same letters, but is another folder
            assert_eq!(search(&t, &[taken]), second, "{taken}");
        }
    }

    #[test]
    fn test_installed_games() {
        let t = TestDir::new("installed");
        t.file("Saves/common/Batman/Binaries/game.dll", "x");
        t.file("Saves/common/Batman/BmGame/SaveData/slot1.sav", "x");
        t.file("Saves/common/Batman/Second/Saves/slot1.sav", "x");
        t.file("Saves/common/140/313100/SaveData/a", "x");
        t.file("Saves/common/Cloudy/saves/a", "x");
        t.file("Saves/common/No Save/Binaries/game.dll", "x");
        let games = [
            ("Saves/common/Batman", false),
            ("Saves/common/140", false),
            ("Saves/common/Cloudy", true),
            ("Saves/common/No Save", false),
        ];
        let found = search_with_games(&t, &games, &[]);
        assert_eq!(found, [
            // Never the whole game, and never because the library is in a folder named "Saves"
            ("Saves/common/140/313100/SaveData".to_string(), "140".to_string(), true),
            ("Saves/common/Batman/BmGame/SaveData".to_string(), "Batman".to_string(), true),
            ("Saves/common/Batman/Second/Saves".to_string(), "Batman".to_string(), true),
        ]);
    }

    #[test]
    fn test_too_big_folders_are_never_offered() {
        let t = TestDir::new("big");
        let mut places = Places::of_profile(&t.path(""));
        places.games = vec![InstalledGame { dir: t.path("Games/One"), in_steam_cloud: false }];
        for dir in ["", "Documents", "AppData", "AppData/Local", "AppData/Roaming", "Games", "Games/One", "ProgramData"] {
            assert!(is_too_big(&t.path(dir), &places), "{dir}");
        }
        for dir in ["Documents/Game", "AppData/Local/Game", "Games/One/Saves", "Other"] {
            assert!(!is_too_big(&t.path(dir), &places), "{dir}");
        }
    }

    fn listed(name: &str, saves: &[(Place, &str)]) -> Game {
        Game {
            name: name.to_string(),
            folders: vec![name.to_lowercase()],
            saves: saves
                .iter()
                .map(|(place, path)| SavePath { place: *place, parts: path.split('/').map(String::from).collect() })
                .collect(),
        }
    }

    #[test]
    fn test_known_games() {
        for (save, file, dir) in [
            // Nothing in these names says that it is a save
            ((Place::Documents, "studio/thing"), "Documents/Studio/Thing/world.x", "Documents/Studio/Thing"),
            ((Place::Home, ".thing"), ".thing/world.x", ".thing"),
            // A file: its folder
            ((Place::Roaming, "thing/world.x"), "AppData/Roaming/Thing/World.x", "AppData/Roaming/Thing"),
            ((Place::Local, "thing/data/w*.x"), "AppData/Local/Thing/data/world.x", "AppData/Local/Thing/data"),
            // The folder above the ID, also when the ID is not a number
            ((Place::Local, "thing/*/data"), "AppData/Local/Thing/a1b2/data/w.x", "AppData/Local/Thing"),
            ((Place::Documents, "thing/765/data"), "Documents/Thing/765/data/w.x", "Documents/Thing"),
        ] {
            let t = TestDir::new("known");
            t.file(file, "x");
            assert_eq!(search_with_list(&t, &[], &[listed("The Thing", &[save])], &[]), one(dir, "The Thing", true), "{save:?}");
        }
    }

    #[test]
    fn test_wrong_or_dangerous_paths_in_the_list_are_not_offered() {
        for (save, file) in [
            // A whole place, because the file is directly in it
            ((Place::Documents, "world.x"), "Documents/world.x"),
            ((Place::Home, "*/world.x"), "Documents/world.x"),
            ((Place::Home, "appdata"), "AppData/Local/a.x"),
            // A store keeps these
            ((Place::Local, "packages/thing/systemappdata/wgs"), "AppData/Local/Packages/Thing/SystemAppData/wgs/a"),
            // Not there, or nothing in it
            ((Place::Documents, "thing"), "Documents/Other/world.x"),
            ((Place::Documents, "thing"), "Documents/Thing/desktop.ini"),
        ] {
            let t = TestDir::new("wrong");
            t.file(file, "x");
            assert_eq!(search_with_list(&t, &[], &[listed("Thing", &[save])], &[]), [], "{save:?}");
        }
    }

    #[test]
    fn test_a_folder_of_many_games_is_not_offered() {
        let t = TestDir::new("shared");
        t.file("Documents/Company/One/a.x", "x");
        t.file("Documents/Company/Tax/a.x", "x");
        let one_game = |name: &str| listed(name, &[(Place::Documents, &format!("company/{}", name.to_lowercase()))]);
        let mut list = vec![listed("Wrong", &[(Place::Documents, "company")]), one_game("One")];
        // One other game can be another edition of the same game
        assert_eq!(search_with_list(&t, &[], &list, &[]), one("Documents/Company", "Wrong", true));
        // The same with a number as the folder: the folder above it belongs to others
        t.file("Documents/Company/42/a.x", "x");
        let number = listed("Number", &[(Place::Documents, "company/42")]);
        list.push(one_game("Two"));
        list.push(number);
        assert_eq!(search_with_list(&t, &[], &list, &[]), [
            ("Documents/Company/42".to_string(), "Number".to_string(), true),
            ("Documents/Company/One".to_string(), "One".to_string(), true),
        ]);
    }

    #[test]
    fn test_player_id_folders() {
        let t = TestDir::new("player_id");
        let mut places = Places::of_profile(&t.path(""));
        places.games = vec![InstalledGame { dir: t.path("Games/Thing"), in_steam_cloud: true }];
        let games = [
            listed("Game", &[(Place::Local, "game/users/<id>/slot*.dat")]),
            listed("Slots", &[(Place::Local, "slots/*/save.dat")]),
            listed("Thing", &[(Place::Game, "profiles/<id>")]),
            listed("Not Installed", &[(Place::Game, "users/<id>")]),
        ];
        for (dir, expected) in [
            ("AppData/Local/Game/Users", true),
            ("AppData/Local/Game", false),
            ("AppData/Local/Game/Users/deeper", false),
            ("AppData/Roaming/Game/Users", false),
            // A number here can be a save slot
            ("AppData/Local/Slots", false),
            ("Games/Thing/profiles", true),
            ("Games/Thing/users", false),
            ("Other/Game/Users", false),
        ] {
            assert_eq!(is_player_id_folder(&t.path(dir), &places, &games), expected, "{dir}");
        }
    }

    #[test]
    fn test_known_games_in_the_install_folder() {
        let t = TestDir::new("known_installed");
        t.file("Games/Thing/slots/a.x", "x");
        t.file("Games/Whole/world.x", "x");
        t.file("Games/Cloudy/slots/a.x", "x");
        t.file("Games/Player/777/data/a.x", "x");
        let list = [
            listed("Thing", &[(Place::Game, "slots")]),
            listed("Whole", &[(Place::Game, "*.x")]),
            listed("Cloudy", &[(Place::Game, "slots")]),
            listed("Player", &[(Place::Game, "*/data")]),
            listed("Not Installed", &[(Place::Game, "slots")]),
        ];
        let games = [("Games/Thing", false), ("Games/Whole", false), ("Games/Cloudy", true), ("Games/Player", false)];
        assert_eq!(search_with_list(&t, &games, &list, &[]), [
            ("Games/Player/777/data".to_string(), "Player".to_string(), true),
            ("Games/Thing/slots".to_string(), "Thing".to_string(), true),
        ]);
    }

    #[test]
    fn test_the_list_gives_the_name_and_protected_folders_stay_hidden() {
        let t = TestDir::new("list_name");
        t.file("AppData/Local/ReadyOrNot/Saved/SaveGames/a.sav", "x");
        let list = [
            listed("Ready or Not: Long Edition", &[(Place::Local, "readyornot/saved/savegames")]),
            listed("Ready or Not", &[(Place::Local, "readyornot/saved/savegames")]),
        ];
        let dir = "AppData/Local/ReadyOrNot/Saved/SaveGames";
        assert_eq!(search_with_list(&t, &[], &list, &[]), one(dir, "Ready or Not", true));
        assert_eq!(search_with_list(&t, &[], &list, &["AppData/Local/ReadyOrNot"]), []);
    }

    #[test]
    fn test_are_known_game_saves_matches_games_and_rejects_parents_and_programs() {
        let t = TestDir::new("known_circle");
        // Known game whose protect folder (Thing) is above an ID and found folder (765/data)
        t.file("AppData/Local/Thing/765/data/slot.x", "x");
        t.file("AppData/Local/Thing/765/data/extra/misc.txt", "x");
        // Shared company parent with multiple games inside
        t.file("Documents/Company/One/a.x", "x");
        t.file("Documents/Company/Two/a.x", "x");
        t.file("Documents/My Games/Skyrim/a.x", "x");
        // Program & unknown folder
        t.file("AppData/Roaming/RobotProgram/settings.json", "x");
        t.file("Documents/Work/Notes/todo.txt", "x");

        let places = Places::of_profile(&t.path(""));
        let list = [
            listed("The Thing", &[(Place::Local, "thing/*/data")]),
            listed("Wrong", &[(Place::Documents, "company")]),
            listed("One", &[(Place::Documents, "company/one")]),
            listed("Two", &[(Place::Documents, "company/two")]),
            listed("Skyrim", &[(Place::Documents, "my games/skyrim")]),
            listed("Fallout", &[(Place::Documents, "my games/fallout")]),
            listed("Oblivion", &[(Place::Documents, "my games/oblivion")]),
        ];

        assert!(are_known_game_saves_in(&[], &places, &list).is_empty());

        let cases = [
            // Offered folder (`protect`), folder between `protect` and `found`, and `found`
            (t.path("AppData/Local/Thing"), true),
            (t.path("AppData/Local/Thing/765"), true),
            (t.path("AppData/Local/Thing/765/data"), true),
            // Below `found`: does not count
            (t.path("AppData/Local/Thing/765/data/extra"), false),
            // Known game inside shared parent counts, but the shared parents never do
            (t.path("Documents/Company/One"), true),
            (t.path("Documents/Company"), false),
            (t.path("Documents/My Games"), false),
            (t.path("Documents"), false),
            (t.path("AppData/Roaming"), false),
            // Program and unknown folders never count
            (t.path("AppData/Roaming/RobotProgram"), false),
            (t.path("Documents/Work/Notes"), false),
            (PathBuf::from(r"C:\Completely\Outside\Folder"), false),
        ];
        let inputs: Vec<PathBuf> = cases.iter().map(|(p, _)| p.clone()).collect();
        let got = are_known_game_saves_in(&inputs, &places, &list);
        for ((path, expected), actual) in cases.iter().zip(got) {
            assert_eq!(actual, *expected, "path={}", path.display());
        }
    }

    #[test]
    fn test_are_known_game_saves_with_built_in_list_recognizes_sekiro() {
        let t = TestDir::new("known_circle_builtin");
        t.file("AppData/Roaming/Sekiro/76561190000000001/S0000.sl2", "x");
        t.file("AppData/Roaming/RobotProgram/settings.json", "x");
        t.file("Documents/My Games/Something/a.txt", "x");
        t.file("Documents/UnknownFolder/a.txt", "x");

        let places = Places::of_profile(&t.path(""));
        let t0 = std::time::Instant::now();
        let games = games_list::load(None);
        let load_ms = t0.elapsed().as_millis();
        let cases = [
            (t.path("AppData/Roaming/Sekiro"), true),
            (t.path("AppData/Roaming/Sekiro/76561190000000001"), true),
            (t.path("AppData/Roaming/RobotProgram"), false),
            (t.path("Documents/My Games"), false),
            (t.path("Documents"), false),
            (t.path("Documents/UnknownFolder"), false),
        ];
        let inputs: Vec<PathBuf> = cases.iter().map(|(p, _)| p.clone()).collect();
        let t1 = std::time::Instant::now();
        let got = are_known_game_saves_in(&inputs, &places, &games);
        let match_ms = t1.elapsed().as_millis();
        println!(
            "list check timing: load={}ms, match={}ms, total={}ms ({} games)",
            load_ms,
            match_ms,
            load_ms + match_ms,
            games.len()
        );
        for ((path, expected), actual) in cases.iter().zip(got) {
            assert_eq!(actual, *expected, "path={}", path.display());
        }
    }

    #[test]
    fn test_classify_save_location_truth_table_and_sorting() {
        let no_cloud = |_: &Path| false;
        let yes_cloud = |_: &Path| true;
        let no_link = |_: &Path| false;

        // Every row of the agreed truth table (backup folder, save, is_cloud, expected note)
        let cases: &[(&str, &str, bool, Option<&str>)] = &[
            // 1. Backup parent on another drive -> Not on your Windows drive
            (r"E:\CloudBox\LRGEX-Restore", r"E:\CloudBox\Documents\X", false, Some(OTHER_DRIVE_NOTE)),
            // 2. Virtual/second drive parent -> Not on your Windows drive
            (r"G:\My Drive\LRGEX-Restore", r"G:\My Drive\Documents\X", false, Some(OTHER_DRIVE_NOTE)),
            // 3. Backup on data drive, save on Windows drive -> ticked (None)
            (r"D:\Backup\LRGEX-Restore", r"C:\Users\Ali\Documents\X", false, None),
            // 4. Backup on Windows drive Documents, no cloud -> ticked (None)
            (r"C:\Users\Ali\Documents\LRGEX-Restore", r"C:\Users\Ali\Documents\X", false, None),
            // 5. Backup on Windows drive user folder, save in AppData, no cloud -> ticked (None)
            (r"C:\Users\Ali\LRGEX-Restore", r"C:\Users\Ali\AppData\Local\X", false, None),
            // 6. Backup on Windows drive cloud folder not recognized by Windows -> ticked (None)
            (r"C:\Users\Ali\SyncBox\LRGEX-Restore", r"C:\Users\Ali\SyncBox\Documents\X", false, None),
            // 7. Any backup folder + path Windows calls cloud -> In your cloud drive
            (r"C:\Users\Ali\LRGEX-Restore", r"C:\Users\Ali\Sync\Documents\X", true, Some(CLOUD_DRIVE_NOTE)),
            (r"E:\CloudBox\LRGEX-Restore", r"E:\CloudBox\Documents\X", true, Some(CLOUD_DRIVE_NOTE)),
            // 8. Similar sibling name (E:\CloudBox2 vs E:\CloudBox) -> ticked (None)
            (r"E:\CloudBox\LRGEX-Restore", r"E:\CloudBox2\X", false, None),
            // 9. Cloud check fails / DLL missing (returns false) -> like today (None)
            (r"D:\Backup\LRGEX-Restore", r"C:\Users\Ali\Sync\Documents\X", false, None),
            // Inside the backup home itself on a non-Windows drive -> Not on your Windows drive
            (r"E:\CloudBox\LRGEX-Restore", r"E:\CloudBox\LRGEX-Restore\Sub\X", false, Some(OTHER_DRIVE_NOTE)),
            // Upper / lower case mix and forward slashes
            (r"e:/cloudbox/LRGEX-Restore", r"E:\CLOUDBOX\documents\Game", false, Some(OTHER_DRIVE_NOTE)),
            // Arabic folder names
            (r"E:\سحابة\LRGEX-Restore", r"E:\سحابة\مستندات\لعبة", false, Some(OTHER_DRIVE_NOTE)),
            (r"e:\سحابة\LRGEX-Restore", r"E:\سحابة2\مستندات\لعبة", false, None),
            (r"C:\Users\علي\LRGEX-Restore", r"C:\Users\علي\مستندات\لعبة", true, Some(CLOUD_DRIVE_NOTE)),
        ];

        for &(home, save, cloud, expected) in cases {
            let got = classify_save_location(
                Path::new(save),
                Path::new(home),
                "C:",
                if cloud { yes_cloud } else { no_cloud },
                no_link,
            );
            assert_eq!(got, expected, "home={home} save={save} cloud={cloud}");
        }

        // Non-C: Windows drive (e.g. Windows installed on D:) follows the real system drive
        assert_eq!(
            classify_save_location(
                Path::new(r"D:\CloudBox\Documents\X"),
                Path::new(r"D:\CloudBox\LRGEX-Restore"),
                "D:",
                no_cloud,
                no_link,
            ),
            None
        );
        assert_eq!(
            classify_save_location(
                Path::new(r"C:\CloudBox\Documents\X"),
                Path::new(r"C:\CloudBox\LRGEX-Restore"),
                "D:",
                no_cloud,
                no_link,
            ),
            Some(OTHER_DRIVE_NOTE)
        );

        // Symlink / junction anywhere in save OR home parent counts as doubt -> None (stay ticked)
        assert_eq!(
            classify_save_location(
                Path::new(r"C:\Users\Ali\Sync\Game"),
                Path::new(r"D:\Backup\LRGEX-Restore"),
                "C:",
                yes_cloud,
                |p| p == Path::new(r"C:\Users\Ali\Sync\Game"),
            ),
            None
        );
        assert_eq!(
            classify_save_location(
                Path::new(r"E:\CloudBox\Documents\Game"),
                Path::new(r"E:\CloudBox\LRGEX-Restore"),
                "C:",
                no_cloud,
                |p| p == Path::new(r"E:\CloudBox"),
            ),
            None
        );

        // Sorting order: sure normal -> maybe normal -> cloud / other-drive at the bottom
        let mk = |name: &str, protect: &str, found: &str, sure: bool| FoundSave {
            protect: PathBuf::from(protect),
            found: PathBuf::from(found),
            name: name.to_string(),
            reason: if sure { "Documents".into() } else { "Maybe a game, Documents".into() },
            sure,
            skip_reason: None,
        };
        let mut items = vec![
            mk("Alpha Cloud", r"C:\Users\Ali\Cloud\Alpha", r"C:\Users\Ali\Cloud\Alpha", true),
            mk("Beta Other", r"E:\CloudBox\Docs\Beta", r"E:\CloudBox\Docs\Beta", true),
            mk("Gamma Maybe", r"C:\Users\Ali\Docs\Gamma", r"C:\Users\Ali\Docs\Gamma", false),
            mk("Delta Local", r"C:\Users\Ali\AppData\Local\Delta", r"C:\Users\Ali\AppData\Local\Delta", true),
            // Junction between protect and found -> doubt -> stays normal & ticked
            mk("Epsilon Linked", r"E:\CloudBox\Docs\Epsilon", r"E:\CloudBox\Docs\Epsilon\LinkedSub", true),
        ];
        apply_location_classification(
            &mut items,
            Path::new(r"E:\CloudBox\LRGEX-Restore"),
            "C:",
            |p| p.to_string_lossy().contains(r"\Cloud\"),
            |p| p.to_string_lossy().ends_with("LinkedSub"),
        );
        let summary: Vec<(&str, bool, Option<&str>)> = items
            .iter()
            .map(|f| (f.name.as_str(), f.sure, f.skip_reason.as_deref()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("Delta Local", true, None),
                ("Epsilon Linked", true, None),
                ("Gamma Maybe", false, None),
                ("Alpha Cloud", true, Some(CLOUD_DRIVE_NOTE)),
                ("Beta Other", true, Some(OTHER_DRIVE_NOTE)),
            ]
        );
    }

    #[cfg(windows)]
    #[test]
    fn test_path_has_link_detects_real_directory_junction() {
        let t = TestDir::new("junction_doubt");
        let real_target = t.path("real_target/SaveFiles");
        std::fs::create_dir_all(&real_target).unwrap();
        let normal_dir = t.path("normal/Game/Saves");
        std::fs::create_dir_all(&normal_dir).unwrap();
        let link_parent = t.path("parent");
        std::fs::create_dir_all(&link_parent).unwrap();
        let junction = link_parent.join("LinkedDocs");

        #[cfg(windows)]
        let status = {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("cmd")
                .args([
                    "/c",
                    "mklink",
                    "/J",
                    &junction.to_string_lossy(),
                    &t.path("real_target").to_string_lossy(),
                ])
                .creation_flags(0x08000000u32)
                .status()
                .expect("spawn cmd mklink /J")
        };
        assert!(status.success(), "mklink /J failed");

        assert!(!path_has_link(&normal_dir), "normal folder must not be a link");
        assert!(path_has_link(&junction), "junction itself must be detected as a link");
        assert!(
            path_has_link(&junction.join("SaveFiles")),
            "subfolder inside a junction must be detected as a link"
        );
        // Clean up the junction before TempDir drop removes real_target
        let _ = std::fs::remove_dir(&junction);
    }

    #[cfg(windows)]
    #[test]
    fn test_real_windows_cf_sync_root_detection() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::core::GUID;

        #[repr(C)]
        struct CfSyncRegistration {
            struct_size: u32,
            provider_name: *const u16,
            provider_version: *const u16,
            sync_root_identity: *const std::ffi::c_void,
            sync_root_identity_length: u32,
            file_identity: *const std::ffi::c_void,
            file_identity_length: u32,
            provider_id: GUID,
        }

        #[repr(C)]
        struct CfSyncPolicies {
            struct_size: u32,
            hydration_primary: u16,
            hydration_modifier: u16,
            population_primary: u16,
            population_modifier: u16,
            in_sync_policy: u32,
            hard_link_policy: u32,
            placeholder_management_policy: u32,
        }

        type CfRegisterFn = unsafe extern "system" fn(
            sync_root_path: *const u16,
            registration: *const CfSyncRegistration,
            policies: *const CfSyncPolicies,
            register_flags: u32,
        ) -> i32;
        type CfUnregisterFn = unsafe extern "system" fn(sync_root_path: *const u16) -> i32;

        #[link(name = "kernel32")]
        extern "system" {
            fn LoadLibraryExW(
                lp_lib_file_name: *const u16,
                h_file: *mut std::ffi::c_void,
                dw_flags: u32,
            ) -> *mut std::ffi::c_void;
            fn GetProcAddress(
                h_module: *mut std::ffi::c_void,
                lp_proc_name: *const u8,
            ) -> *const std::ffi::c_void;
        }

        let wide = |s: &str| -> Vec<u16> {
            std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
        };
        let dll = wide("CldApi.dll");
        let module = unsafe { LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), 0x0000_0800) };
        assert!(!module.is_null(), "CldApi.dll could not be loaded from System32");

        let reg_ptr = unsafe { GetProcAddress(module, b"CfRegisterSyncRoot\0".as_ptr()) };
        let unreg_ptr = unsafe { GetProcAddress(module, b"CfUnregisterSyncRoot\0".as_ptr()) };
        assert!(!reg_ptr.is_null() && !unreg_ptr.is_null(), "CfRegisterSyncRoot/CfUnregisterSyncRoot missing");
        let cf_register: CfRegisterFn = unsafe { std::mem::transmute(reg_ptr) };
        let cf_unregister: CfUnregisterFn = unsafe { std::mem::transmute(unreg_ptr) };

        let t = TestDir::new("cf_sync_root");
        let sync_root = t.path("SyncRoot");
        let nested = sync_root.join("Documents").join("Game").join("Saves");
        let outside = t.path("Outside/Game/Saves");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        struct UnregGuard {
            path_w: Vec<u16>,
            unreg: CfUnregisterFn,
            active: bool,
        }
        impl Drop for UnregGuard {
            fn drop(&mut self) {
                if self.active {
                    unsafe {
                        let _ = (self.unreg)(self.path_w.as_ptr());
                    }
                }
            }
        }

        let root_w = wide(&sync_root.to_string_lossy());
        let prov_name = wide("LRGEXRestoreTest");
        let prov_ver = wide("1.0");
        let root_id = b"lrgex-test-sync-root";
        let reg = CfSyncRegistration {
            struct_size: std::mem::size_of::<CfSyncRegistration>() as u32,
            provider_name: prov_name.as_ptr(),
            provider_version: prov_ver.as_ptr(),
            sync_root_identity: root_id.as_ptr() as *const std::ffi::c_void,
            sync_root_identity_length: root_id.len() as u32,
            file_identity: std::ptr::null(),
            file_identity_length: 0,
            provider_id: GUID {
                data1: 0x7A91_42B3,
                data2: 0x5C8E,
                data3: 0x4D1F,
                data4: [0x91, 0xA2, 0x3B, 0x4C, 0x5D, 0x6E, 0x7F, 0x80],
            },
        };
        let policies = CfSyncPolicies {
            struct_size: std::mem::size_of::<CfSyncPolicies>() as u32,
            hydration_primary: 2,   // CF_HYDRATION_POLICY_FULL
            hydration_modifier: 0,  // CF_HYDRATION_POLICY_MODIFIER_NONE
            population_primary: 2,  // CF_POPULATION_POLICY_FULL
            population_modifier: 0, // CF_POPULATION_POLICY_MODIFIER_NONE
            in_sync_policy: 0,
            hard_link_policy: 0,
            placeholder_management_policy: 0,
        };

        assert!(!is_cloud_drive_path(&sync_root), "unregistered folder must not be detected as cloud");
        let hr = unsafe { cf_register(root_w.as_ptr(), &reg, &policies, 0) };
        assert!(
            hr >= 0,
            "CfRegisterSyncRoot failed on '{}' with HRESULT 0x{:08X}",
            sync_root.display(),
            hr as u32
        );
        let mut guard = UnregGuard {
            path_w: root_w,
            unreg: cf_unregister,
            active: true,
        };

        assert!(is_cloud_drive_path(&sync_root), "registered sync root must be detected as cloud");
        assert!(is_cloud_drive_path(&nested), "nested folder inside sync root must be detected as cloud");
        assert!(!path_has_link(&nested), "Cloud Files sync root must NOT be treated as a symlink/junction");
        assert!(!is_cloud_drive_path(&outside), "folder outside sync root must not be detected as cloud");
        assert_eq!(
            classify_save_location(
                &nested,
                &t.path("Home"),
                &crate::config::system_drive(),
                is_cloud_drive_path,
                path_has_link,
            ),
            Some(CLOUD_DRIVE_NOTE)
        );

        let hr_unreg = unsafe { cf_unregister(guard.path_w.as_ptr()) };
        guard.active = false;
        assert!(hr_unreg >= 0, "CfUnregisterSyncRoot failed with HRESULT 0x{:08X}", hr_unreg as u32);
        assert!(!is_cloud_drive_path(&sync_root), "after unregistering, folder must no longer be cloud");
    }
}
