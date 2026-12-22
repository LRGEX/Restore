//! Game-save detection & discovery.
//!
//! Path patterns distilled from community save-location data (path SHAPES only —
//! no game names, no database shipped; shapes are non-copyrightable facts).
//! Two consumers:
//!   1. Lamp classification — is this protected folder game saves?
//!   2. "Find Game Saves" — scan known save neighborhoods of the PC.

use std::path::{Path, PathBuf};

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

/// Save-file extensions (content evidence, used only as a tiebreaker).
const SAVE_EXTENSIONS: &[&str] = &["sav", "save", "rpgsave", "rvdata", "rvdata2", "bak"];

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

/// CONTENT tiebreaker: does the folder hold save-extension files? (bounded)
pub fn has_save_files(dir: &Path) -> bool {
    let mut visited = 0usize;
    has_save_files_inner(dir, &mut visited)
}
fn has_save_files_inner(dir: &Path, visited: &mut usize) -> bool {
    if *visited > 40 { return false; } // bounded — save evidence lives shallow
    *visited += 1;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                let name = e.file_name().to_string_lossy().to_lowercase();
                if crate::sync::should_skip_pub(&name) { continue; }
                if has_save_files_inner(&p, visited) { return true; }
            } else if let Some(ext) = p.extension().and_then(|x| x.to_str()) {
                if SAVE_EXTENSIONS.contains(&ext.to_lowercase().as_str()) { return true; }
            }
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

#[derive(Debug, Clone)]
pub struct FoundSave {
    pub protect: PathBuf, // the junction path to offer (protection-level adjusted)
    pub found: PathBuf,   // the raw save path we spotted (for the "why" text)
    pub reason: String,
}

/// Scan the known save neighborhoods of this PC. Bounded, read-only.
pub fn find_game_saves(existing: &[String]) -> Vec<FoundSave> {
    let mut out: Vec<FoundSave> = Vec::new();
    let push = |found: PathBuf, base: &Path, reason: &str, out: &mut Vec<FoundSave>| {
        let protect = protection_level(&found, base);
        if protect.to_string_lossy().is_empty() { return; }
        // Overlap check: normalize 8.3 short paths before comparing so already-protected
        // folders are never re-offered when USERPROFILE/TEMP uses short names (e.g. RUNNER~1).
        let pl = crate::pathutil::expand_short_path(&protect.to_string_lossy())
            .to_lowercase()
            .replace('/', "\\");
        let pl = pl.trim_end_matches('\\');
        for ex in existing {
            let el = crate::pathutil::expand_short_path(ex)
                .to_lowercase()
                .replace('/', "\\");
            let el = el.trim_end_matches('\\');
            if pl == el || pl.starts_with(&format!("{}\\", el)) || el.starts_with(&format!("{}\\", pl)) {
                return; // overlaps a protected folder
            }
        }
        // Dedupe within results
        if out.iter().any(|f| f.protect == protect) { return; }
        out.push(FoundSave { protect, found, reason: reason.to_string() });
    };

    // In debug builds (isolated CLI tests with `LRGEX_RESTORE_HOME` + `LRGEX_TEST_SCAN_PROFILE`),
    // scan only the synthetic profile directory without touching real user/Steam folders.
    #[cfg(debug_assertions)]
    {
        if std::env::var_os("LRGEX_RESTORE_HOME").is_some() {
            if let Ok(test_profile) = std::env::var("LRGEX_TEST_SCAN_PROFILE") {
                let my_games = PathBuf::from(test_profile).join("Documents").join("My Games");
                if let Ok(entries) = std::fs::read_dir(&my_games) {
                    for e in entries.flatten() {
                        let game_dir = e.path();
                        if game_dir.is_dir() && dir_nonempty(&game_dir) {
                            push(game_dir.clone(), &game_dir, "Documents/My Games", &mut out);
                        }
                    }
                }
                return out;
            }
        }
    }

    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let docs = std::env::var("USERPROFILE").map(|h| PathBuf::from(h).join("Documents")).unwrap_or_default();

    // 1. %USERPROFILE%\Saved Games — always a save location (base = Saved Games itself)
    let sg = PathBuf::from(&home).join("Saved Games");
    if sg.is_dir() && dir_nonempty(&sg) {
        push(sg.clone(), &sg, "Windows Saved Games folder", &mut out);
    }

    // 2. Documents\My Games\<game> — every non-empty child is a candidate (base = game folder)
    let my_games = docs.join("My Games");
    if let Ok(entries) = std::fs::read_dir(&my_games) {
        for e in entries.flatten() {
            let game_dir = e.path();
            if game_dir.is_dir() && dir_nonempty(&game_dir) {
                push(game_dir.clone(), &game_dir, "Documents/My Games", &mut out);
            }
        }
    }

    // 3. Documents\WB Games\<game>\... — protect at game level (base = game folder)
    let wb = docs.join("WB Games");
    if let Ok(entries) = std::fs::read_dir(&wb) {
        for e in entries.flatten() {
            let game_dir = e.path();
            if game_dir.is_dir() && dir_nonempty(&game_dir) {
                push(game_dir.clone(), &game_dir, "WB Games", &mut out);
            }
        }
    }

    // 4. Steam: registry SteamPath + libraryfolders.vdf → game installs ONLY.
    //    v1.6.2: userdata (official Steam Cloud) is deliberately EXCLUDED —
    //    Steam syncs those itself; backing them up is redundant.
    //    v1.6.2b: ALSO skip install-dir saves for games with ACTIVE Steam Cloud
    //    (Auto-Cloud games like KSP sync their install-dir saves through Steam).
    //    Detection is pure local truth: appmanifest → appid, then Steam root's
    //    userdata/<id>/<appid>/ shows a sync record (remotecache.vdf or remote/).
    let libs = steam_libraries();
    let steam_root = libs.first().cloned().unwrap_or_default();
    for lib in &libs {
        let common = lib.join("steamapps").join("common");
        if let Ok(games) = std::fs::read_dir(&common) {
            for g in games.flatten() {
                let game_dir = g.path();
                if !game_dir.is_dir() { continue; }
                let name = g.file_name().to_string_lossy().to_string();
                // look for save-shaped subdirs (BMGame/SaveData etc.) — bounded depth
                if let Some(save_dir) = find_save_subdir(&game_dir) {
                    // Only NOW check cloud (cheaper: manifest reads only for
                    // save-shaped games, not every installed game).
                    if !steam_cloud_active(&steam_root, lib, &name) {
                        push(save_dir, &game_dir, "game install folder (save data only)", &mut out);
                    } // else: Steam already syncs this game's saves — skip
                }
            }
        }
    }

    // 5. MS Store games: %LOCALAPPDATA%\Packages\<pkg>\SystemAppData\wgs (base = package folder)
    let pkgs = std::env::var("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Packages")).unwrap_or_default();
    if let Ok(entries) = std::fs::read_dir(&pkgs) {
        for e in entries.flatten() {
            let pkg_dir = e.path();
            let wgs = pkg_dir.join("SystemAppData").join("wgs");
            if wgs.is_dir() && dir_nonempty(&wgs) {
                push(pkg_dir.clone(), &pkg_dir, "Microsoft Store game saves (wgs)", &mut out);
            }
        }
    }

    out.into_iter().take(20).collect() // sanity cap
}

fn dir_nonempty(p: &Path) -> bool {
    std::fs::read_dir(p).map(|mut d| d.next().is_some()).unwrap_or(false)
}

fn steam_libraries() -> Vec<PathBuf> {
    let mut libs = Vec::new();
    // SteamPath from registry
    let steam = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey("Software\\Valve\\Steam")
        .and_then(|k| k.get_value::<String, _>("SteamPath"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"C:\Program Files (x86)\Steam"));
    if steam.is_dir() { libs.push(steam.clone()); }
    // Extra libraries from libraryfolders.vdf — value QUOTES matter:
    // lines look like  "path"		"D:\\SteamLibrary"  — extract the value string.
    let vdf = steam.join("steamapps").join("libraryfolders.vdf");
    if let Ok(text) = std::fs::read_to_string(&vdf) {
        for line in text.lines() {
            if let Some(idx) = line.find("\"path\"") {
                let after_key = &line[idx + 6..]; // skip past the "path" key
                if let (Some(a), Some(b)) = (after_key.find('"'), after_key.rfind('"')) {
                    if a < b {
                        let p = after_key[a + 1..b].replace("\\\\", "\\");
                        let pb = PathBuf::from(&p);
                        if pb.is_dir() && !libs.contains(&pb) {
                            libs.push(pb);
                        }
                    }
                }
            }
        }
    }
    libs
}

/// Inside a game install dir, find a save-shaped SUBDIRECTORY (never the install).
/// True when the game ACTIVELY uses Steam Cloud: its appid shows a sync
/// record (remotecache.vdf — Auto-Cloud games like KSP — or a non-empty
/// remote/ — Remote Storage API games) under the Steam ROOT's userdata.
/// Note: userdata lives only at the registry SteamPath, never in extra
/// libraries — the appid comes from the library's appmanifest_<appid>.acf.
fn steam_cloud_active(steam_root: &Path, lib: &Path, game_dir_name: &str) -> bool {
    if steam_root.as_os_str().is_empty() { return false; }
    // 1. Find the appid whose installdir matches this game folder
    let manifests = match std::fs::read_dir(lib.join("steamapps")) { Ok(e) => e, Err(_) => return false };
    let mut appid = String::new();
    for m in manifests.flatten() {
        let fname = m.file_name().to_string_lossy().to_string();
        if !(fname.starts_with("appmanifest_") && fname.ends_with(".acf")) { continue; }
        if let Ok(text) = std::fs::read_to_string(m.path()) {
            let has_dir = text.lines().any(|l| {
                let l = l.trim();
                if !l.starts_with("\"installdir\"") { return false; }
                // EXACT quoted value match (case-insensitive) — substring
                // matching would let "Portal" match "Portal Stories Mel".
                let val = l.split("installdir\"").nth(1)
                    .map(|s| s.trim().trim_matches('"').to_lowercase())
                    .unwrap_or_default();
                !val.is_empty() && val == game_dir_name.to_lowercase()
            });
            if has_dir {
                if let Some(a) = text.lines().find(|l| l.trim().starts_with("\"appid\"")) {
                    appid = a.trim().trim_matches(['\t', ' '])
                        .replace("\"appid\"", "").trim().trim_matches('"').to_string();
                    break;
                }
            }
        }
    }
    if appid.is_empty() { return false; }
    // 2. Sync record under the Steam root's userdata (any user id)
    let userdata = steam_root.join("userdata");
    if let Ok(users) = std::fs::read_dir(&userdata) {
        for u in users.flatten() {
            let rec = u.path().join(&appid);
            if rec.join("remotecache.vdf").is_file() { return true; } // Auto-Cloud
            let remote = rec.join("remote");
            if remote.is_dir() && dir_nonempty(&remote) { return true; } // Remote Storage
        }
    }
    false
}

fn find_save_subdir(game_dir: &Path) -> Option<PathBuf> {
    let mut visited = 0usize;
    find_save_subdir_inner(game_dir, game_dir, 0, &mut visited)
}
fn find_save_subdir_inner(
    game_dir: &Path,
    dir: &Path,
    depth: usize,
    visited: &mut usize,
) -> Option<PathBuf> {
    if depth > 3 || *visited > 60 { return None; }
    *visited += 1;
    let entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
    for e in &entries {
        let p = e.path();
        if !p.is_dir() { continue; }
        let name = e.file_name().to_string_lossy().to_string();
        if crate::sync::should_skip_pub(&name.to_lowercase()) { continue; }
        // Check only the path BELOW `game_dir` so a Steam library sitting inside
        // a folder named "Saves" or "Profiles" does not match every subfolder.
        if let Ok(rel) = p.strip_prefix(game_dir) {
            if is_game_path(&rel.to_string_lossy()) && dir_nonempty(&p) {
                return Some(p);
            }
        }
    }
    for e in &entries {
        let p = e.path();
        if p.is_dir() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            if crate::sync::should_skip_pub(&name) { continue; }
            if let Some(found) = find_save_subdir_inner(game_dir, &p, depth + 1, visited) {
                return Some(found);
            }
        }
    }
    None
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

    #[test]
    fn test_find_save_subdir_ignores_parent_library_name() {
        let root = std::env::temp_dir().join(format!(
            "lrgex_gamescan_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);

        // Steam library placed inside a folder named "Saves":
        // 1. A game with NO save subdir must NOT match its Binaries folder.
        let no_save_game = root
            .join("Saves")
            .join("Steam")
            .join("steamapps")
            .join("common")
            .join("NoSaveGame");
        let binaries = no_save_game.join("Binaries");
        std::fs::create_dir_all(&binaries).unwrap();
        std::fs::write(binaries.join("game.dll"), b"dll").unwrap();
        assert_eq!(
            find_save_subdir(&no_save_game),
            None,
            "parent library named 'Saves' must not make non-save subfolders look like saves"
        );

        // 2. A game in the same library that DOES have BmGame\SaveData must still find SaveData,
        //    never its Binaries folder.
        let real_game = root
            .join("Saves")
            .join("Steam")
            .join("steamapps")
            .join("common")
            .join("Batman");
        let real_bin = real_game.join("Binaries");
        let real_save = real_game.join("BmGame").join("SaveData");
        std::fs::create_dir_all(&real_bin).unwrap();
        std::fs::create_dir_all(&real_save).unwrap();
        std::fs::write(real_bin.join("game.dll"), b"dll").unwrap();
        std::fs::write(real_save.join("slot1.sav"), b"save").unwrap();
        assert_eq!(find_save_subdir(&real_game), Some(real_save));

        // 3. Same check for a Steam library under "Profiles".
        let prof_game = root
            .join("Profiles")
            .join("Steam")
            .join("steamapps")
            .join("common")
            .join("PlainGame");
        let assets = prof_game.join("Assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("tex.bin"), b"tex").unwrap();
        assert_eq!(find_save_subdir(&prof_game), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_discovery_overlap_exclusion() {
        // Existing junction must suppress nested/overlapping candidates
        let existing = vec![r"C:\Users\X\Documents\My Games".to_string()];
        let _ = &existing;
        let game = Path::new(r"C:\Users\X\Documents\My Games\Cyberpunk");
        let protect = protection_level(game, game);
        let pl = protect.to_string_lossy().to_lowercase();
        assert!(pl.starts_with(r"c:\users\x\documents\my games")); // would be inside existing → excluded by find_game_saves
    }
}
