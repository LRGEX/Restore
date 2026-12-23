//! What the last restores put back: the folders that are named by the ID of a player. After a
//! restore on a new PC a game can create a new ID, and `sync` copies the save into it. This
//! file remembers which IDs came from the backup, so nothing has to be guessed.
//!
//! It is the marker `migration-pending` of 1.7.5, which was an empty file. It still says "a
//! restore happened" and still expires 7 days after the restore.
use crate::{config, synclog};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One folder with ID folders in it, for example `...\users` with `111` and `222`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoredIds {
    pub parent: PathBuf,
    pub ids: Vec<String>,
    /// The list of known games says that these folders are the IDs of players, and not for
    /// example the numbers of save slots.
    pub is_player_id: bool,
    /// The save is in the new ID. This never happens twice, or a save that the customer
    /// deleted there would come back.
    pub moved: bool,
}

pub fn marker_file() -> PathBuf {
    config::data_dir().join("migration-pending")
}

pub fn is_id(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_digit())
}

/// `None` when the marker was written by 1.7.5, which did not remember anything.
pub fn load() -> Option<Vec<RestoredIds>> {
    let text = std::fs::read_to_string(marker_file()).unwrap_or_default();
    if text.is_empty() {
        return None;
    }
    // Damaged: nothing is known for sure, so nothing is moved
    Some(serde_json::from_str(&text).unwrap_or_default())
}

/// Call this after a restore, with the folders that were restored.
pub fn remember(sources: &[&str]) {
    let mut restored = Vec::new();
    for source in sources {
        find(Path::new(source), &mut restored);
    }
    let parents: Vec<PathBuf> = restored.iter().map(|r| r.parent.clone()).collect();
    for (r, is_player_id) in restored.iter_mut().zip(crate::gamescan::are_player_id_folders(&parents)) {
        r.is_player_id = is_player_id;
    }
    // Other games of the same restore, or of one in the last days
    if crate::sync::migration_pending() {
        let others = load().unwrap_or_default();
        restored.extend(others.into_iter().filter(|r| !sources.iter().any(|s| is_inside(&r.parent, Path::new(s)))));
    }
    save(&restored);
}

pub fn mark_moved(parent: &Path) {
    let Some(mut all) = load() else { return };
    let marker = marker_file();
    let date = std::fs::metadata(&marker).and_then(|m| m.modified());
    for r in all.iter_mut().filter(|r| is_same(&r.parent, parent)) {
        r.moved = true;
    }
    save(&all);
    // The 7 days count from the restore
    if let (Ok(date), Ok(file)) = (date, std::fs::File::options().write(true).open(&marker)) {
        let _ = file.set_modified(date);
    }
}

fn save(all: &[RestoredIds]) {
    let written = serde_json::to_string(all)
        .map_err(|e| e.to_string())
        .and_then(|text| config::write_atomic(&marker_file(), text, false).map_err(|e| e.to_string()));
    if let Err(e) = written {
        synclog::write(&format!("  [MIGRATE-WARN] could not remember the restored IDs: {}", e));
    }
}

fn find(dir: &Path, found: &mut Vec<RestoredIds>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut ids = Vec::new();
    for path in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if is_id(&name) {
            ids.push(name);
        } else if !crate::sync::should_skip_pub(&name) {
            find(&path, found);
        }
    }
    if !ids.is_empty() {
        ids.sort();
        found.push(RestoredIds { parent: dir.to_path_buf(), ids, is_player_id: false, moved: false });
    }
}

pub fn is_same(a: &Path, b: &Path) -> bool {
    config::same_path(&a.to_string_lossy(), &b.to_string_lossy())
}

fn is_inside(dir: &Path, outer: &Path) -> bool {
    dir.ancestors().any(|above| is_same(above, outer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::{self, MigrationOutcome};
    use crate::testdir::TestDir;
    use std::collections::BTreeMap;

    /// A home and protected folders, for the current thread.
    struct Pc {
        dir: TestDir,
        _lock: sync::PairLock,
    }

    impl Pc {
        fn new(protected: &[&str]) -> Self {
            let lock = sync::acquire_pair_lock(60_000).expect("test pair lock");
            let dir = TestDir::new("restored_ids");
            dir.file("home/.lrgex/home", "test");
            config::set_test_home_override(Some(dir.path("home")));
            for folder in protected {
                std::fs::create_dir_all(dir.path(folder)).unwrap();
                crate::ops::add_folder_config(&dir.path(folder).to_string_lossy(), true, true).unwrap();
            }
            Self { dir, _lock: lock }
        }

        fn remember(&self, folder: &str) {
            remember(&[&self.dir.path(folder).to_string_lossy()]);
        }

        fn files(&self, folder: &str) -> BTreeMap<String, String> {
            fn walk(base: &Path, dir: &Path, files: &mut BTreeMap<String, String>) {
                for path in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
                    if path.is_dir() {
                        walk(base, &path, files);
                    } else {
                        let name = path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                        files.insert(name, std::fs::read_to_string(&path).unwrap());
                    }
                }
            }
            let mut files = BTreeMap::new();
            walk(&self.dir.path(folder), &self.dir.path(folder), &mut files);
            files
        }

        /// Put the folder on the PC, as a restore of `ids` and then the game left it.
        fn set_up(&self, files: &[(&str, &str)], ids: &[&str], is_player_id: bool) {
            let _ = std::fs::remove_dir_all(self.dir.path("Game"));
            for (path, text) in files {
                if path.ends_with('/') {
                    std::fs::create_dir_all(self.dir.path(&format!("Game/{path}"))).unwrap();
                } else {
                    self.dir.file(&format!("Game/{path}"), text);
                }
            }
            save(&[RestoredIds {
                parent: self.dir.path("Game"),
                ids: ids.iter().map(|id| id.to_string()).collect(),
                is_player_id,
                moved: false,
            }]);
        }
    }

    impl Drop for Pc {
        fn drop(&mut self) {
            config::set_test_home_override(None);
        }
    }

    fn moved(outcomes: &[MigrationOutcome]) -> Vec<&str> {
        outcomes.iter().filter_map(|m| m.moved_message()).collect()
    }

    const YES: &[&str] = &["Game: 111 → 222"];
    const NO: &[&str] = &[];

    #[test]
    fn test_when_a_save_moves_to_the_new_id() {
        let pc = Pc::new(&["Game"]);
        for (what, files, ids, is_player_id, expected) in [
            ("save folder, new ID empty", &[("111/savedata/a.sav", "OLD"), ("222/", "")][..], &["111"][..], true, YES),
            ("save folder, game not in the list", &[("111/savedata/a.sav", "OLD"), ("222/", "")], &["111"], false, YES),
            ("files directly in the ID", &[("111/slot1.dat", "OLD"), ("111/slot2.dat", "2"), ("222/", "")], &["111"], true, YES),
            ("one .sav file", &[("111/game.sav", "OLD"), ("222/", "")], &["111"], true, YES),
            ("the new ID has only settings", &[("111/slot1.dat", "OLD"), ("222/options.cfg", "NEW")], &["111"], true, YES),
            ("a folder with another name", &[("111/campaign/c1.bin", "OLD"), ("222/", "")], &["111"], true, YES),
            ("the new ID is already played", &[("111/slot1.dat", "OLD"), ("222/Slot1.dat", "NEW")], &["111"], true, NO),
            ("the new ID has many files", &[("111/s.dat", "OLD"), ("222/1", ""), ("222/2", ""), ("222/3", ""), ("222/4", ""), ("222/5", ""), ("222/6", "")], &["111"], true, NO),
            ("the restored ID is empty", &[("111/", ""), ("222/", "")], &["111"], true, NO),
            ("files directly, game not in the list", &[("111/slot1.dat", "OLD"), ("222/", "")], &["111"], false, NO),
            ("two new IDs", &[("111/slot1.dat", "OLD"), ("222/", ""), ("333/", "")], &["111"], true, NO),
            ("two players restored", &[("111/slot1.dat", "A"), ("222/slot1.dat", "B")], &["111", "222"], true, NO),
            ("two players restored and a new ID", &[("111/slot1.dat", "A"), ("222/slot1.dat", "B"), ("333/", "")], &["111", "222"], true, NO),
            ("two players restored, one never played", &[("111/slot1.dat", "A"), ("222/", "")], &["111", "222"], true, NO),
            // 1.7.5 guessed in these two
            ("two players with save folders and a new ID", &[("111/savedata/a", "A"), ("222/savedata/a", "B"), ("333/", "")], &["111", "222"], true, NO),
            ("two players with save folders, one never played", &[("111/savedata/a", "A"), ("222/", "")], &["111", "222"], true, NO),
        ] {
            pc.set_up(files, ids, is_player_id);
            let before = pc.files("Game");
            let outcomes = sync::run_migration_check();
            assert_eq!(moved(&outcomes), expected, "{what}: {outcomes:?}");
            let after = pc.files("Game");
            for (name, text) in &before {
                assert_eq!(after.get(name), Some(text), "{what}: {name} must stay as it is");
                if let (Some(rest), false) = (name.strip_prefix("111/"), expected.is_empty()) {
                    assert_eq!(after.get(&format!("222/{rest}")), Some(text), "{what}: {name} must arrive");
                }
            }
            if expected.is_empty() {
                assert_eq!(after, before, "{what}");
            }
            assert_eq!(sync::migration_pending(), expected.is_empty(), "{what}");
        }
    }

    /// Random folders: nothing the customer has may change, and no move that is not allowed.
    fn random_folders(count: usize, mut seed: u64) {
        let pc = Pc::new(&["Game"]);
        let mut random = |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let names = ["slot1.dat", "slot2.dat", "options.cfg", "game.sav", "savedata/a.sav", "campaign/c.bin", "autosave1.x"];
        let all_ids = ["111", "222", "333", "444"];
        let mut moves = 0;
        for round in 0..count {
            let ids = &all_ids[..2 + random(3) as usize];
            let restored = &ids[..1 + random(ids.len() as u64) as usize];
            let mut files = Vec::new();
            for id in ids {
                files.push((format!("{id}/"), String::new()));
                for name in names {
                    if random(if restored.contains(id) { 3 } else { 8 }) == 0 {
                        files.push((format!("{id}/{name}"), format!("{id} {name} {}", random(9))));
                    }
                }
            }
            let files: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            let is_player_id = random(4) > 0;
            pc.set_up(&files, restored, is_player_id);
            let before = pc.files("Game");
            let outcomes = sync::run_migration_check();
            let after = pc.files("Game");
            for (name, text) in &before {
                assert_eq!(after.get(name), Some(text), "round {round}: {name} changed\n{files:?}");
            }
            let messages = moved(&outcomes);
            if messages.is_empty() {
                assert_eq!(after, before, "round {round}\n{files:?}");
            } else {
                moves += 1;
                assert_eq!(restored.len(), 1, "round {round}: two players\n{files:?}");
            }
            // Every new file is a copy of a file of the ID that the message names
            for (name, text) in after.iter().filter(|(name, _)| !before.contains_key(*name)) {
                let (id, rest) = name.split_once('/').unwrap();
                let is_told = messages.iter().any(|m| {
                    let (old, new) = m.strip_prefix("Game: ").unwrap().split_once(" → ").unwrap();
                    new == id && before.get(&format!("{old}/{rest}")) == Some(text)
                });
                assert!(is_told, "round {round}: {name} is from nowhere\n{files:?}\n{messages:?}");
            }
            let leftovers = std::fs::read_dir(pc.dir.path("Game")).unwrap().count();
            assert_eq!(leftovers, ids.len(), "round {round}");
        }
        println!("{count} random folders, {moves} moves");
        assert!(moves > count / 50, "{moves}");
    }

    #[test]
    fn test_random_folders() {
        random_folders(200, 88_172_645_463_325_252);
    }

    /// Takes minutes: `cargo test -- --ignored random`
    #[test]
    #[ignore]
    fn test_random_folders_long() {
        // In parts, because a test holds the sync lock of the whole PC
        for seed in 1..=40 {
            random_folders(500, seed * 88_172_645_463_325_252 / 41);
        }
    }

    /// 1.7.5 forgot the other games as soon as the first one was done.
    #[test]
    fn test_games_that_are_started_one_after_the_other() {
        let pc = Pc::new(&["GameA", "GameB"]);
        pc.dir.file("GameA/users/111/savedata/a.sav", "A");
        pc.dir.file("GameB/users/111/savedata/b.sav", "B");
        remember(&[&pc.dir.path("GameA").to_string_lossy(), &pc.dir.path("GameB").to_string_lossy()]);
        assert!(sync::run_migration_check().is_empty());

        std::fs::create_dir_all(pc.dir.path("GameA/users/222")).unwrap();
        assert_eq!(moved(&sync::run_migration_check()), ["users: 111 → 222"]);
        assert!(sync::migration_pending(), "game B is still waiting");

        // The customer deletes the save in the new ID. It must not come back.
        std::fs::remove_dir_all(pc.dir.path("GameA/users/222/savedata")).unwrap();
        assert!(sync::run_migration_check().is_empty());
        assert!(!pc.dir.path("GameA/users/222/savedata").exists());

        std::fs::create_dir_all(pc.dir.path("GameB/users/333")).unwrap();
        assert_eq!(moved(&sync::run_migration_check()), ["users: 111 → 333"]);
        assert_eq!(pc.files("GameB/users/333")["savedata/b.sav"], "B");
        assert!(!sync::migration_pending(), "all games are done");
    }

    #[test]
    fn test_a_folder_that_was_not_restored_is_not_touched() {
        let pc = Pc::new(&["Restored", "Other"]);
        pc.dir.file("Restored/111/savedata/a.sav", "A");
        pc.dir.file("Other/111/savedata/a.sav", "O");
        std::fs::create_dir_all(pc.dir.path("Other/222")).unwrap();
        pc.remember("Restored");
        assert!(sync::run_migration_check().is_empty());
        assert_eq!(pc.files("Other").len(), 1);
    }

    #[test]
    fn test_remember() {
        let pc = Pc::new(&["Game", "Next"]);
        pc.dir.file("Game/users/222/a", "");
        pc.dir.file("Game/users/111/9/b", "");
        pc.dir.file("Game/node_modules/2015/c", "");
        pc.dir.file("Next/5/d", "");
        pc.remember("Game");
        let known = |folder: &str, ids: &[&str]| RestoredIds {
            parent: pc.dir.path(folder),
            ids: ids.iter().map(|i| i.to_string()).collect(),
            is_player_id: false,
            moved: false,
        };
        let game = known("Game/users", &["111", "222"]);
        assert_eq!(load(), Some(vec![game.clone()]));
        pc.remember("Next");
        assert_eq!(load(), Some(vec![known("Next", &["5"]), game]));
        // Restored again: only the new state counts
        std::fs::remove_dir_all(pc.dir.path("Game/users/222")).unwrap();
        pc.remember("Game");
        assert_eq!(load(), Some(vec![known("Game/users", &["111"]), known("Next", &["5"])]));
    }

    #[test]
    fn test_a_move_does_not_make_the_7_days_longer() {
        let pc = Pc::new(&["Game"]);
        pc.dir.file("Game/111/savedata/a.sav", "A");
        pc.remember("Game");
        let six_days_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(6 * 86_400);
        std::fs::File::options().write(true).open(marker_file()).unwrap().set_modified(six_days_ago).unwrap();
        mark_moved(&pc.dir.path("Game"));
        assert!(load().unwrap()[0].moved);
        let age = std::fs::metadata(marker_file()).unwrap().modified().unwrap().elapsed().unwrap();
        assert!(age.as_secs() > 5 * 86_400, "{age:?}");
    }

    #[test]
    fn test_damaged_marker_moves_nothing() {
        let pc = Pc::new(&["Game"]);
        pc.dir.file("Game/111/savedata/a.sav", "A");
        std::fs::create_dir_all(pc.dir.path("Game/222")).unwrap();
        std::fs::write(marker_file(), "{ damaged").unwrap();
        assert!(sync::run_migration_check().is_empty());
        assert_eq!(pc.files("Game").len(), 1);
    }
}
