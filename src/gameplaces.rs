//! Where games keep their saves on this PC: the user folders and the installed games.
//! `gamescan` decides what in these places is a save.
use crate::games_list::Place;
use std::path::{Path, PathBuf};

/// The places to search. A place that does not exist on this PC is `None` or simply empty.
#[derive(Debug, Default)]
pub struct Places {
    pub saved_games: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub public_documents: Option<PathBuf>,
    pub local_low: Option<PathBuf>,
    pub local: Option<PathBuf>,
    pub roaming: Option<PathBuf>,
    pub program_data: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub games: Vec<InstalledGame>,
}

#[derive(Debug, Clone)]
pub struct InstalledGame {
    pub dir: PathBuf,
    /// Steam Cloud already keeps the saves that are inside `dir`.
    pub in_steam_cloud: bool,
}

impl Places {
    /// The real places of the current Windows user. Documents and Saved Games are asked
    /// from Windows, because a cloud drive or the user may have moved them.
    #[cfg(windows)]
    pub fn of_this_pc() -> Self {
        // Unit tests never search the real PC or its AppData.
        #[cfg(test)]
        if crate::config::has_test_home_override() {
            return Self::default();
        }
        // In debug builds (isolated CLI tests), search only the synthetic profile folder
        // and never the real user or game folders.
        #[cfg(debug_assertions)]
        if std::env::var_os("LRGEX_RESTORE_HOME").is_some() {
            if let Some(profile) = std::env::var_os("LRGEX_TEST_SCAN_PROFILE") {
                return Self::of_profile(Path::new(&profile));
            }
        }
        let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let local = env("LOCALAPPDATA");
        let program_data = env("ProgramData");
        Self {
            saved_games: crate::pathutil::known_folder("SavedGames"),
            documents: crate::pathutil::known_folder("Documents"),
            public_documents: env("PUBLIC").map(|p| p.join("Documents")),
            local_low: local.as_ref().map(|p| p.with_file_name("LocalLow")),
            local,
            roaming: env("APPDATA"),
            home: env("USERPROFILE"),
            games: installed_games(program_data.as_deref()),
            program_data,
        }
    }

    /// The usual layout below one user folder, without installed games.
    #[cfg(any(test, debug_assertions))]
    pub fn of_profile(profile: &Path) -> Self {
        let app_data = profile.join("AppData");
        Self {
            saved_games: Some(profile.join("Saved Games")),
            documents: Some(profile.join("Documents")),
            public_documents: Some(profile.join("Public").join("Documents")),
            local_low: Some(app_data.join("LocalLow")),
            local: Some(app_data.join("Local")),
            roaming: Some(app_data.join("Roaming")),
            program_data: Some(profile.join("ProgramData")),
            home: Some(profile.to_path_buf()),
            games: Vec::new(),
        }
    }

    /// `None` for `Place::Game`: that is a folder for each game, see `games`.
    pub fn dir(&self, place: Place) -> Option<&Path> {
        match place {
            Place::SavedGames => &self.saved_games,
            Place::Documents => &self.documents,
            Place::PublicDocuments => &self.public_documents,
            Place::LocalLow => &self.local_low,
            Place::Local => &self.local,
            Place::Roaming => &self.roaming,
            Place::ProgramData => &self.program_data,
            Place::Home => &self.home,
            Place::Game => &None,
        }
        .as_deref()
    }

    /// Every folder that is too big to be offered: the places themselves and whole games.
    pub fn roots(&self) -> impl Iterator<Item = &Path> {
        [
            &self.saved_games,
            &self.documents,
            &self.public_documents,
            &self.local_low,
            &self.local,
            &self.roaming,
            &self.program_data,
            &self.home,
        ]
        .into_iter()
        .filter_map(|p| p.as_deref())
        .chain(self.games.iter().map(|g| g.dir.as_path()))
    }
}

#[cfg(windows)]
fn installed_games(program_data: Option<&Path>) -> Vec<InstalledGame> {
    let steam = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey("Software\\Valve\\Steam")
        .and_then(|k| k.get_value::<String, _>("SteamPath"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"C:\Program Files (x86)\Steam"));
    let mut games = steam_games(&steam);

    let mut other: Vec<PathBuf> = registry_dirs("SOFTWARE\\GOG.com\\Games", "path");
    other.extend(registry_dirs("SOFTWARE\\Ubisoft\\Launcher\\Installs", "InstallDir"));
    if let Some(p) = program_data {
        other.extend(epic_game_dirs(&p.join(r"Epic\EpicGamesLauncher\Data\Manifests")));
    }
    games.extend(
        other
            .into_iter()
            .filter(|dir| dir.is_dir())
            .map(|dir| InstalledGame { dir, in_steam_cloud: false }),
    );
    games
}

/// The folder in `value` of every subkey. The game stores write into the 32-bit registry.
#[cfg(windows)]
fn registry_dirs(key: &str, value: &str) -> Vec<PathBuf> {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY};
    let Ok(key) = winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(key, KEY_READ | KEY_WOW64_32KEY)
    else {
        return Vec::new();
    };
    key.enum_keys()
        .flatten()
        .filter_map(|id| key.open_subkey(id).ok()?.get_value::<String, _>(value).ok())
        // Ubisoft writes "C:/Games/Name/"
        .map(|dir| PathBuf::from(dir.replace('/', "\\").trim_end_matches('\\')))
        .collect()
}

/// Epic writes one JSON file for each installed game.
fn epic_game_dirs(manifests: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(manifests) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("item")))
        .filter_map(|p| {
            let game: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()?;
            Some(PathBuf::from(game["InstallLocation"].as_str()?))
        })
        .collect()
}

/// Every game folder in every Steam library.
fn steam_games(steam: &Path) -> Vec<InstalledGame> {
    let mut games = Vec::new();
    for library in steam_libraries(steam) {
        let apps = library.join("steamapps");
        let ids = steam_app_ids(&apps);
        let Ok(entries) = std::fs::read_dir(apps.join("common")) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            let in_steam_cloud = ids
                .iter()
                .any(|(id, installdir)| *installdir == name && steam_cloud_has(steam, id));
            games.push(InstalledGame { dir, in_steam_cloud });
        }
    }
    games
}

/// The Steam folder itself and the libraries on other drives.
fn steam_libraries(steam: &Path) -> Vec<PathBuf> {
    let mut libraries = vec![steam.to_path_buf()];
    let list = steam.join("steamapps").join("libraryfolders.vdf");
    for line in std::fs::read_to_string(list).unwrap_or_default().lines() {
        if let Some(path) = vdf_value(line, "path") {
            let path = PathBuf::from(path.replace("\\\\", "\\"));
            if !libraries.contains(&path) {
                libraries.push(path);
            }
        }
    }
    libraries
}

/// (app ID, folder name in small letters) of every game installed in this library.
fn steam_app_ids(apps: &Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(apps) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            name.starts_with("appmanifest_") && name.ends_with(".acf")
        })
        .filter_map(|e| {
            let text = std::fs::read_to_string(e.path()).ok()?;
            let value = |key| text.lines().find_map(|line| vdf_value(line, key));
            Some((value("appid")?, value("installdir")?.to_lowercase()))
        })
        .collect()
}

/// The value of a `"key"   "value"` line in a Steam text file.
fn vdf_value(line: &str, key: &str) -> Option<String> {
    let mut parts = line.trim().split('"');
    // Before the first quote, the key, the space between, the value
    let (_, found, _, value) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    (found.eq_ignore_ascii_case(key) && !value.is_empty()).then(|| value.to_string())
}

/// Does Steam have a sync record of this game, for any Steam user of this PC?
/// `remotecache.vdf` is written for games that Steam syncs by itself, `remote` for games
/// that use the Steam API. The records exist only in the main Steam folder.
fn steam_cloud_has(steam: &Path, app_id: &str) -> bool {
    let Ok(users) = std::fs::read_dir(steam.join("userdata")) else {
        return false;
    };
    users.flatten().any(|user| {
        let record = user.path().join(app_id);
        record.join("remotecache.vdf").is_file()
            || std::fs::read_dir(record.join("remote")).is_ok_and(|mut d| d.next().is_some())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn test_vdf_value() {
        assert_eq!(vdf_value("\t\"path\"\t\t\"D:\\\\Games\"", "path").as_deref(), Some("D:\\\\Games"));
        assert_eq!(vdf_value("\"installdir\" \"Portal\"", "installdir").as_deref(), Some("Portal"));
        assert_eq!(vdf_value("\"appid\"", "appid"), None);
        assert_eq!(vdf_value("\"name\" \"path\"", "path"), None);
        assert_eq!(vdf_value("", "path"), None);
    }

    #[test]
    fn test_steam_games_in_two_libraries_and_steam_cloud() {
        let t = TestDir::new("steam");
        let (steam, second) = (t.path("Steam"), t.path("Second"));
        t.file("Steam/steamapps/libraryfolders.vdf", &format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}",
            second.to_string_lossy().replace('\\', "\\\\")
        ));
        let manifest = |id: &str, dir: &str| format!("\"AppState\"\n{{\n\t\"appid\"\t\t\"{id}\"\n\t\"installdir\"\t\t\"{dir}\"\n}}");
        t.file("Steam/steamapps/appmanifest_10.acf", &manifest("10", "Portal"));
        t.file("Steam/steamapps/common/Portal/a", "");
        // A longer name must not count as the same game
        t.file("Steam/steamapps/common/Portal Stories Mel/a", "");
        t.file("Second/steamapps/appmanifest_20.acf", &manifest("20", "other game"));
        t.file("Second/steamapps/common/Other Game/a", "");
        t.file("Steam/userdata/777/10/remotecache.vdf", "x");
        t.file("Steam/userdata/777/20/remote/save", "x");

        let mut games: Vec<(String, bool)> = steam_games(&steam)
            .into_iter()
            .map(|g| (g.dir.file_name().unwrap().to_string_lossy().to_string(), g.in_steam_cloud))
            .collect();
        games.sort();
        assert_eq!(games, [
            ("Other Game".to_string(), true),
            ("Portal".to_string(), true),
            ("Portal Stories Mel".to_string(), false),
        ]);
        std::fs::remove_dir_all(steam.join("userdata")).unwrap();
        assert!(steam_games(&steam).iter().all(|g| !g.in_steam_cloud));
    }

    #[test]
    fn test_epic_game_dirs() {
        let t = TestDir::new("epic");
        t.file("m/a.item", r#"{"DisplayName":"Game","InstallLocation":"D:\\Epic\\Game"}"#);
        t.file("m/broken.item", "{");
        t.file("m/other.txt", r#"{"InstallLocation":"D:\\No"}"#);
        assert_eq!(epic_game_dirs(&t.path("m")), [PathBuf::from("D:\\Epic\\Game")]);
        assert!(epic_game_dirs(&t.path("missing")).is_empty());
    }
}
