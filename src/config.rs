use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "PascalCase")]
pub struct Junction {
    #[serde(default)]
    pub source_path: String,
    #[serde(default)]
    pub auto_restore: bool,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub is_game: bool,
    /// v1.7: stable volume GUID of the junction's drive ("{GUID}") — recorded
    /// so a drive-LETTER reshuffle after a format can be healed automatically.
    /// None in pre-v1.7 configs (legacy relative-path fallback applies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<String>,
    /// v1.8: Unix epoch seconds when this folder first started waiting on a
    /// locked backup move (short-path or drive-letter heal). Cleared once the
    /// move succeeds or the folder is removed/repaired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_since: Option<u64>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "PascalCase")]
pub struct Config {
    /// See `LIST_FORMAT`. Lists up to 1.7.5 have no number, they are format 1.
    #[serde(default = "default_format")]
    pub format: u64,
    #[serde(default, rename = "Junctions")]
    pub junctions: Vec<Junction>,
    #[serde(default = "default_interval", rename = "SyncIntervalMinutes")]
    pub sync_interval_minutes: i32,
    #[serde(default, rename = "ExcludedNames")]
    pub excluded_names: Vec<String>,
    #[serde(default = "default_max_versions", rename = "MaxVersions")]
    pub max_versions: i32,
    /// True ONLY when `load_config` could not read the real folder list (file/bak
    /// corrupt or unreadable, OR backups exist with no config file). Never serialized.
    /// `save_config` always refuses to save an unread `Config`. A fresh `Config::default()`
    /// or imported `Config` has `unread = false`.
    #[serde(skip)]
    pub unread: bool,
}

/// The format of everything in the backup folder: the folder list and the backups.
///
/// It is not the version of the app. Raise it only when an older app could misread or damage what
/// this app writes. Every app from 1.8.0 on then stops, changes nothing and asks for an update.
/// The other direction must ALWAYS work: this app reads and restores every format from 1 up to
/// this number. Never remove the code that reads an older one.
pub const LIST_FORMAT: u64 = 1;

fn default_format() -> u64 { 1 }
fn default_interval() -> i32 { 1440 }
fn default_max_versions() -> i32 { 2 }

impl Default for Config {
    fn default() -> Self {
        Config {
            format: LIST_FORMAT,
            junctions: vec![],
            sync_interval_minutes: 1440,
            excluded_names: vec![],
            max_versions: 2,
            unread: false,
        }
    }
}

/// Shared customer-facing message when `junction-config.json` cannot be read.
pub const UNREAD_CONFIG_MSG: &str =
    "Your folder list can't be read right now. Nothing was changed, and your backups are not deleted.";

/// The same, when the reason is an older app than the one that wrote the list.
pub const NEWER_LIST_MSG: &str =
    "This backup folder was made by a newer version of LRGEX Restore. Please update LRGEX Restore on this PC. Nothing was changed, and your backups are not deleted.";

/// The number is read alone, because the rest of a newer list can look completely different.
pub fn is_newer_format(json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|list| list.get("Format")?.as_u64())
        .is_some_and(|format| format > LIST_FORMAT)
}

/// True when the folder list, or its copy, was written by a newer app.
pub fn list_is_newer() -> bool {
    let path = config_path();
    [path.with_file_name("junction-config.json.bak"), path]
        .iter()
        .any(|p| std::fs::read_to_string(p).is_ok_and(|raw| is_newer_format(raw.trim_start_matches('\u{feff}'))))
}

/// Why the folder list cannot be used, for the customer.
pub fn unread_msg() -> &'static str {
    if list_is_newer() { NEWER_LIST_MSG } else { UNREAD_CONFIG_MSG }
}

/// The same for the health bar of the window.
pub fn unread_label() -> &'static str {
    if list_is_newer() {
        "⚠ Backup folder is from a newer version — please update"
    } else {
        "⚠ Folder list can't be read — nothing changed"
    }
}

static HOME_OVERRIDE: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

#[cfg(test)]
thread_local! {
    static TEST_HOME_OVERRIDE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Directory containing the currently running executable (ignores home override).
pub fn exe_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    exe.parent().unwrap_or(std::path::Path::new(".")).to_path_buf()
}

/// Override the active LRGEX Restore home directory for this process.
/// Used by CLI mode (when invoked from an Inno install dir or via `LRGEX_RESTORE_HOME`).
/// GUI/scheduled-task mode leaves this `None`.
pub fn set_home_override(path: Option<PathBuf>) {
    if let Ok(mut guard) = HOME_OVERRIDE.write() {
        *guard = path;
    }
}

/// Thread-local home override for parallel unit tests (never leaks into sibling tests).
#[cfg(test)]
pub fn set_test_home_override(path: Option<PathBuf>) {
    TEST_HOME_OVERRIDE.with(|cell| {
        *cell.borrow_mut() = path;
    });
}

#[cfg(test)]
pub fn has_test_home_override() -> bool {
    TEST_HOME_OVERRIDE.with(|cell| cell.borrow().is_some())
}

pub fn script_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = TEST_HOME_OVERRIDE.with(|cell| cell.borrow().clone()) {
        return p;
    }
    if let Ok(guard) = HOME_OVERRIDE.read() {
        if let Some(ref p) = *guard {
            return p.clone();
        }
    }
    exe_dir()
}

/// Internal state directory — all config/log/marker files live here.
/// Hidden folder (.lrgex), auto-created on first access.
pub fn data_dir() -> PathBuf {
    let d = script_dir().join(".lrgex");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Legacy shared marker path inside `.lrgex/` (pre-1.8.0); removed automatically
/// once this PC writes its per-PC marker so two PCs never block each other.
fn old_shared_last_sync_marker_path() -> PathBuf {
    data_dir().join("last-sync-complete")
}

/// Per-PC interval-guard marker (`%LOCALAPPDATA%\LRGEX\Restore\last-sync-<home_hash>`),
/// stored in the exact same per-PC directory as `problem-state-<home_hash>.json`.
/// Holds the Unix epoch START timestamp of the last completed sync cycle on THIS PC.
pub fn last_sync_marker_path() -> PathBuf {
    crate::health::pc_state_dir().join(format!("last-sync-{}", active_home_hash()))
}

/// Record the START timestamp of a completed sync cycle on this PC and remove
/// any leftover legacy shared `.lrgex/last-sync-complete` file.
pub fn write_last_sync_marker(started_at_secs: u64) {
    let _ = write_atomic(&last_sync_marker_path(), started_at_secs.to_string(), false);
    let _ = std::fs::remove_file(old_shared_last_sync_marker_path());
}

/// Remove this PC's last-sync marker (and any legacy shared marker). Called on Unlink.
pub fn remove_last_sync_marker() {
    let _ = std::fs::remove_file(last_sync_marker_path());
    let _ = std::fs::remove_file(old_shared_last_sync_marker_path());
}

// ==================== OLD-BACKUP PROTECTION LIST & HOME ID (PER PC) ====================
// When this Windows connects to a backup folder it was not connected to before
// and existing backups are already inside, we remember their pair keys (and any
// reserved `before_this_windows_*` entry ID) here:
//   - `%LOCALAPPDATA%\LRGEX\Restore\old-backups-<home_hash>.json`
//   - `%LOCALAPPDATA%\LRGEX\Restore\connected-home-id`
//   - `<home>\.lrgex\home-id` (small random 32-hex ID proving a real folder move)
// Until a folder's live backup is completely restored, verified unchanged, or
// safely preserved under its reserved "From before this Windows" ID, a backup on
// this PC will never overwrite it.

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct OldBackupsList {
    #[serde(default)]
    entries: std::collections::BTreeMap<String, Option<String>>,
}

/// Path of the random per-backup-folder ID stored inside `<home>\.lrgex\home-id`.
pub fn home_id_path(home: &Path) -> PathBuf {
    home.join(".lrgex").join("home-id")
}

/// Path of the connected home ID remembered on this PC (`%LOCALAPPDATA%\LRGEX\Restore\connected-home-id`).
pub fn pc_connected_home_id_path() -> PathBuf {
    crate::health::pc_state_dir().join("connected-home-id")
}

fn generate_home_id() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn read_trimmed_id(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed))
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read '{}': {}", path.display(), e)),
    }
}

/// Ensure `<home>\.lrgex\home-id` exists and return `(id, created_now)`.
fn ensure_home_id_in_folder(home: &Path) -> Result<(String, bool), String> {
    let p = home_id_path(home);
    if let Some(existing) = read_trimmed_id(&p)? {
        return Ok((existing, false));
    }
    let id = generate_home_id();
    write_atomic(&p, &id, false)
        .map_err(|e| format!("cannot write '{}': {}", p.display(), e))?;
    Ok((id, true))
}

/// Remove this PC's remembered connected-home-id. Called on Unlink from Windows.
pub fn remove_pc_connected_home_id() {
    let _ = std::fs::remove_file(pc_connected_home_id_path());
}

/// Path of this PC's protected old-backups list for `home`.
pub fn old_backups_list_path_for_home(home: &Path) -> PathBuf {
    crate::health::pc_state_dir().join(format!("old-backups-{}.json", home_hash(home)))
}

/// Path of this PC's protected old-backups list for the active home.
pub fn old_backups_list_path() -> PathBuf {
    old_backups_list_path_for_home(&script_dir())
}

/// Scan `home_dir/backup/` for real existing backup keys (`backup/<key>/<key>.tar.zst`).
pub fn scan_existing_backup_keys(home_dir: &Path) -> Vec<String> {
    let mut keys = Vec::new();
    let backup_root = home_dir.join("backup");
    if let Ok(entries) = std::fs::read_dir(&backup_root) {
        for e in entries.flatten() {
            let dir = e.path();
            if !dir.is_dir() {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            if !name.is_empty() && dir.join(format!("{}.tar.zst", name)).is_file() {
                keys.push(name);
            }
        }
    }
    keys.sort();
    keys.dedup();
    keys
}

fn load_old_backups_map_at(
    path: &Path,
) -> Result<Option<std::collections::BTreeMap<String, Option<String>>>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            let parsed: OldBackupsList = serde_json::from_str(&raw)
                .map_err(|e| format!("invalid JSON in '{}': {}", path.display(), e))?;
            Ok(Some(parsed.entries))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read '{}': {}", path.display(), e)),
    }
}

fn save_old_backups_map_at(
    path: &Path,
    entries: &std::collections::BTreeMap<String, Option<String>>,
) -> Result<(), String> {
    if entries.is_empty() {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("cannot remove '{}': {}", path.display(), e)),
        };
    }
    let payload = OldBackupsList {
        entries: entries.clone(),
    };
    let json = serde_json::to_string_pretty(&payload)
        .map_err(|e| format!("cannot serialize old-backups list: {}", e))?;
    write_atomic(path, json, false)
        .map_err(|e| format!("cannot write '{}': {}", path.display(), e))
}

/// Returns `Ok(true)` if `key` is currently protected as an existing backup from
/// before this Windows connected. Returns `Err` if the list file exists on disk
/// but cannot be read or parsed (callers must refuse to overwrite the backup).
pub fn is_old_backup_protected(key: &str) -> Result<bool, String> {
    let path = old_backups_list_path();
    match load_old_backups_map_at(&path)? {
        Some(entries) => Ok(entries.keys().any(|k| k.eq_ignore_ascii_case(key))),
        None => Ok(false),
    }
}

/// Choose and persist a deterministic `before_this_windows_*` entry ID for `key`
/// BEFORE creating the snapshot folder. If an ID is already reserved for `key`
/// (e.g. after a lock failure or mid-step crash), returns that exact same ID so
/// retries never create a double entry while a second format gets a brand-new ID.
pub fn reserve_before_this_windows_id(key: &str, versions_folder: &Path) -> Result<String, String> {
    let path = old_backups_list_path();
    let Some(mut entries) = load_old_backups_map_at(&path)? else {
        return Err("old-backups list disappeared before reserving entry ID".into());
    };
    let Some(stored_key) = entries
        .keys()
        .find(|k| k.eq_ignore_ascii_case(key))
        .cloned()
    else {
        return Err(format!("key '{}' is not in the old-backups list", key));
    };
    if let Some(Some(existing_id)) = entries.get(&stored_key) {
        if !existing_id.is_empty() {
            return Ok(existing_id.clone());
        }
    }

    let now = chrono::Local::now();
    let base_id = format!(
        "{}{}",
        crate::sync::BEFORE_THIS_WINDOWS_PREFIX,
        now.format("%Y%m%d_%H%M%S")
    );
    let mut chosen = base_id.clone();
    let mut suffix = 1usize;
    while versions_folder.join(&chosen).exists() {
        chosen = format!("{}_{}", base_id, suffix);
        suffix += 1;
    }

    entries.insert(stored_key, Some(chosen.clone()));
    save_old_backups_map_at(&path, &entries)?;
    Ok(chosen)
}

/// Remove `key` from this PC's protected old-backups list.
/// No-op (`Ok(false)`) if the list does not exist or does not contain `key`.
/// Returns `Err` if the list exists and cannot be read or updated.
pub fn remove_old_backup_key(key: &str) -> Result<bool, String> {
    let path = old_backups_list_path();
    let Some(mut entries) = load_old_backups_map_at(&path)? else {
        return Ok(false);
    };
    let before = entries.len();
    entries.retain(|k, _| !k.eq_ignore_ascii_case(key));
    if entries.len() == before {
        return Ok(false);
    }
    save_old_backups_map_at(&path, &entries)?;
    Ok(true)
}

/// Rename a protected key in this PC's old-backups list when a backup is migrated
/// (short-path migration, drive-letter rekey, or legacy leaf-only migration).
pub fn rename_old_backup_key(old_key: &str, new_key: &str) -> Result<(), String> {
    if old_key.eq_ignore_ascii_case(new_key) {
        return Ok(());
    }
    let path = old_backups_list_path();
    let Some(mut entries) = load_old_backups_map_at(&path)? else {
        return Ok(());
    };
    let Some(matched_key) = entries
        .keys()
        .find(|k| k.eq_ignore_ascii_case(old_key))
        .cloned()
    else {
        return Ok(());
    };
    let val = entries.remove(&matched_key).flatten();
    if !entries.keys().any(|k| k.eq_ignore_ascii_case(new_key)) {
        entries.insert(new_key.to_string(), val);
    }
    save_old_backups_map_at(&path, &entries)?;
    Ok(())
}

/// Remove this PC's protected old-backups list. Called on Unlink from Windows.
pub fn remove_old_backups_list() {
    let _ = std::fs::remove_file(old_backups_list_path());
}

/// Best-effort home-id stamping for an ALREADY-connected backup folder (normal day
/// or first start after a 1.7.5 update). Never fails, never blocks the window or
/// daily backup, and never rewrites `HomePath` in the registry.
fn stamp_home_id_best_effort(home: &Path) {
    let pc_id_path = pc_connected_home_id_path();
    let hid = match ensure_home_id_in_folder(home) {
        Ok((id, _)) => id,
        Err(e) => {
            crate::synclog::write(&format!(
                "[HOME-ID-WARN] could not read or write home-id ({}) — continuing normally, will retry next start",
                e
            ));
            return;
        }
    };
    match read_trimmed_id(&pc_id_path) {
        Ok(Some(existing)) if existing == hid => {}
        Ok(_) => {
            if let Err(e) = write_atomic(&pc_id_path, &hid, false) {
                crate::synclog::write(&format!(
                    "[HOME-ID-WARN] could not write connected-home-id ({}) — continuing normally, will retry next start",
                    e
                ));
            }
        }
        Err(e) => {
            crate::synclog::write(&format!(
                "[HOME-ID-WARN] could not read connected-home-id ({}) — continuing normally, will retry next start",
                e
            ));
        }
    }
}

/// ONE shared entry point for connecting this Windows to a backup folder
/// (first setup in the window, starting the exe in the backup folder, `lr init`,
/// connecting to another existing backup folder, or direct mutating CLI / legacy
/// `-sync`/`-link`/`-autorestore` commands on an unconnected Windows).
///
/// - Already connected to `new_home` (normal day / update from 1.7.5 on same PC):
///   stamps `.lrgex/home-id` and `connected-home-id` best-effort (never fails,
///   never rewrites `HomePath`, never creates an old-backups list).
/// - Proven real move (`prev_home` existed in registry, its exe is now gone, AND
///   `<new_home>\.lrgex\home-id` matches this PC's `connected-home-id`): carries
///   over any existing old-backups list and does NOT seed a new list.
/// - Everything else (fresh Windows, old drive disconnected + another folder,
///   old home deleted + another folder, or switching to another existing folder):
///   strict — writes the per-PC list + home ID atomically BEFORE setting `HomePath`.
///   If writing fails, rolls back cleanly and refuses to connect.
pub fn connect_home(new_home: &Path, moved_from: Option<&Path>) -> Result<(), String> {
    let prev_home = moved_from.map(PathBuf::from).or_else(canonical_home);
    let new_str = new_home.to_string_lossy();
    let pc_id_path = pc_connected_home_id_path();

    // 1. Already connected to this exact folder (normal day / 1.7.5 update / repeat init):
    //    best-effort ID stamp only — never blocks the window or daily backup, never rewrites HomePath.
    if let Some(ref prev) = prev_home {
        if same_path(&prev.to_string_lossy(), &new_str) {
            stamp_home_id_best_effort(new_home);
            return Ok(());
        }
    }

    // 2. Proven real move: previous home's exe is gone AND `<new_home>\.lrgex\home-id`
    //    matches this PC's remembered `connected-home-id` (both non-empty).
    let prev_exe_gone = prev_home
        .as_ref()
        .map(|prev| !prev.join("LRGEXRestore.exe").exists())
        .unwrap_or(false);
    let pc_known_id = read_trimmed_id(&pc_id_path).ok().flatten();
    let new_folder_id = read_trimmed_id(&home_id_path(new_home)).ok().flatten();
    let is_proven_move = prev_exe_gone
        && matches!((pc_known_id.as_deref(), new_folder_id.as_deref()), (Some(a), Some(b)) if a == b);

    if is_proven_move {
        let old_path = old_backups_list_path_for_home(prev_home.as_ref().unwrap());
        let new_path = old_backups_list_path_for_home(new_home);
        let carried = load_old_backups_map_at(&old_path).map_err(|e| {
            format!(
                "Could not read the existing backup list while moving home ({}). Nothing was changed.",
                e
            )
        })?;
        let mut wrote_new = false;
        if let Some(ref entries) = carried {
            if !entries.is_empty()
                && !same_path(&old_path.to_string_lossy(), &new_path.to_string_lossy())
            {
                save_old_backups_map_at(&new_path, entries).map_err(|e| {
                    format!(
                        "Could not save the list of existing backups on this PC ({}). Nothing was changed.",
                        e
                    )
                })?;
                wrote_new = true;
            }
        }
        if let Err(e) = try_set_canonical_home(new_home) {
            if wrote_new {
                let _ = std::fs::remove_file(&new_path);
            }
            return Err(e);
        }
        if wrote_new {
            let _ = std::fs::remove_file(&old_path);
        }
        return Ok(());
    }

    // 3. New connection (fresh Windows, disconnected/deleted old home + another folder,
    //    or switching to another existing backup folder).
    let list_path = old_backups_list_path_for_home(new_home);
    let prior_list_bytes = std::fs::read(&list_path).ok();
    let prior_pc_id_bytes = std::fs::read(&pc_id_path).ok();

    let (hid, created_hid) = ensure_home_id_in_folder(new_home).map_err(|e| {
        format!(
            "Could not save backup folder ID ({}). Nothing was changed.",
            e
        )
    })?;

    let rollback_new = |wrote_list: bool, wrote_pc_id: bool| {
        if wrote_pc_id {
            match prior_pc_id_bytes.as_ref() {
                Some(b) => {
                    let _ = write_atomic(&pc_id_path, b, false);
                }
                None => {
                    let _ = std::fs::remove_file(&pc_id_path);
                }
            }
        }
        if wrote_list {
            match prior_list_bytes.as_ref() {
                Some(b) => {
                    let _ = write_atomic(&list_path, b, false);
                }
                None => {
                    let _ = std::fs::remove_file(&list_path);
                }
            }
        }
        if created_hid {
            let _ = std::fs::remove_file(home_id_path(new_home));
        }
    };

    let existing_keys = scan_existing_backup_keys(new_home);
    let mut wrote_list = false;
    if !existing_keys.is_empty() {
        let mut entries = std::collections::BTreeMap::new();
        for k in existing_keys {
            entries.insert(k, None);
        }
        if let Err(e) = save_old_backups_map_at(&list_path, &entries) {
            rollback_new(false, false);
            return Err(format!(
                "Could not save the list of existing backups on this PC ({}). Nothing was changed.",
                e
            ));
        }
        wrote_list = true;
    }

    if let Err(e) = write_atomic(&pc_id_path, &hid, false) {
        rollback_new(wrote_list, false);
        return Err(format!(
            "Could not save the connected backup folder ID on this PC ({}). Nothing was changed.",
            e
        ));
    }

    if let Err(e) = try_set_canonical_home(new_home) {
        rollback_new(wrote_list, true);
        return Err(e);
    }

    Ok(())
}

#[derive(Debug, Clone)]
pub enum CommandHomeError {
    WrongHome(String),
    ConnectFailed(String),
}

impl std::fmt::Display for CommandHomeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CommandHomeError::WrongHome(s) | CommandHomeError::ConnectFailed(s) => f.write_str(s),
        }
    }
}

/// Ensure this Windows has connected `home` when NOT connected at all, before
/// any mutating CLI command (`sync`, `add`, `restore`, etc.) or legacy `-sync`,
/// `-link`, `-autorestore` runs directly from a backup folder.
/// - Not connected at all (`HomePath` missing): connects strictly via `connect_home`.
/// - Already connected to THIS folder: best-effort home-id stamp only (never fails).
/// - Already connected to ANOTHER folder: NEVER silently switches!
///   - `reject_other_home == true` (mutating CLI): returns `WrongHome` (exit 2).
///   - `reject_other_home == false` (legacy `-sync`, `-link`, `-autorestore`): returns `Ok(())` (as on dev).
/// Never touches the host PC's real registry when `LRGEX_RESTORE_HOME` is used by tests.
pub fn ensure_home_connected_for_command(
    home: &Path,
    reject_other_home: bool,
) -> Result<(), CommandHomeError> {
    if std::env::var_os("LRGEX_RESTORE_HOME").is_some() {
        #[cfg(debug_assertions)]
        let seam_active = test_os_seam::active_path().is_some();
        #[cfg(not(debug_assertions))]
        let seam_active = false;
        if !seam_active {
            return Ok(());
        }
    }
    if !is_home_dir(home) {
        return Ok(());
    }
    match canonical_home() {
        None => connect_home(home, None).map_err(CommandHomeError::ConnectFailed),
        Some(cur) if same_path(&cur.to_string_lossy(), &home.to_string_lossy()) => {
            stamp_home_id_best_effort(home);
            Ok(())
        }
        Some(cur) => {
            if reject_other_home {
                Err(CommandHomeError::WrongHome(format!(
                    "This PC is connected to a different backup folder:\n  {}\n\nNothing was changed. To switch to '{}' on purpose, run 'lr init \"{}\"' or open LRGEX Restore from that folder.",
                    cur.display(),
                    home.display(),
                    home.display()
                )))
            } else {
                Ok(())
            }
        }
    }
}

/// True ONLY when less than half of `interval_minutes` has passed since the START
/// time of the last completed sync cycle on THIS PC.
/// - A timestamp in the future (system clock moved back) NEVER skips.
/// - A missing or unreadable marker NEVER skips.
pub fn sync_completed_recently(interval_minutes: i64) -> bool {
    let Some(last_start) = std::fs::read_to_string(last_sync_marker_path())
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
    else {
        return false;
    };
    let now = now_unix_secs();
    if now < last_start {
        return false;
    }
    let half_interval_secs = (interval_minutes.max(1) as u64).saturating_mul(30);
    now - last_start < half_interval_secs
}

pub fn migrate_to_data_dir() {
    let dd = data_dir();
    let sd = script_dir();
    let moves = [
        ("junction-config.json", "junction-config.json"),
        ("sync.log", "sync.log"),
        ("sync-progress.txt", "sync-progress.txt"),
        ("sync-status.json", "sync-status.json"),
        (".lrgex-home", "home"),
        (".legacy-tasks-cleaned", "legacy-cleaned"),
        (".migration-pending", "migration-pending"),
    ];
    for (old, new) in &moves {
        let old_path = sd.join(old);
        let new_path = dd.join(new);
        if old_path.exists() && !new_path.exists() {
            let _ = std::fs::rename(&old_path, &new_path);
        }
    }
}

pub fn config_path() -> PathBuf {
    data_dir().join("junction-config.json")
}

/// Write `data` atomically via PID+sequence-suffixed temp file + rename.
/// When `keep_bak` is true, `<filename>.bak` gets the same data afterwards. It is written
/// second, so at every moment at least one of the two files is complete.
pub fn write_atomic(path: &Path, data: impl AsRef<[u8]>, keep_bak: bool) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() {
        let _ = std::fs::create_dir_all(parent);
    }
    let fname = path.file_name().unwrap_or_default().to_string_lossy();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{}.{}.{}.tmp", fname, std::process::id(), seq));

    // Write + flush to temp file first
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        if let Err(e) = f.write_all(data.as_ref()).and_then(|_| f.sync_all()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let src_w: Vec<u16> = tmp.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let dst_w: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let ok = unsafe {
            MoveFileExW(
                src_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
    }
    #[cfg(not(windows))]
    {
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }
    if keep_bak {
        write_copy(&parent.join(format!("{}.bak", fname)), data.as_ref());
    }
    Ok(())
}

/// The file itself is saved already, so a locked copy is no error for the customer. The next
/// sync tries again (`update_list_copy`).
fn write_copy(bak: &Path, data: &[u8]) {
    if let Err(e) = write_atomic(bak, data, false) {
        crate::synclog::write(&format!("[CONFIG-COPY] '{}' is not up to date: {}", bak.display(), e));
    }
}

/// Make the copy of the folder list the same as the list. Up to 1.7.5 the copy was always one
/// change behind, so after a damaged list the newest folder was not protected any more.
pub fn update_list_copy() {
    let path = config_path();
    let PrimaryReadState::Ok(cfg, clean) = read_primary_config(&path) else {
        return;
    };
    let bak = path.with_file_name("junction-config.json.bak");
    // An empty list never replaces a copy with folders in it, and an older one never a newer copy
    if !cfg.junctions.is_empty() && !list_is_newer() && std::fs::read(&bak).ok().as_deref() != Some(clean.as_bytes()) {
        write_copy(&bak, clean.as_bytes());
    }
}

pub(crate) fn parse_config_file(path: &Path) -> Option<(Config, String)> {
    let raw = std::fs::read_to_string(path).ok()?;
    let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw).to_string();
    if is_newer_format(&clean) {
        return None;
    }
    let cfg: Config = serde_json::from_str(&clean).ok()?;
    Some((cfg, clean))
}

#[cfg(test)]
thread_local! {
    static TEST_NOW_SECS: std::cell::RefCell<Option<u64>> = const { std::cell::RefCell::new(None) };
}

/// Test-only thread-local Unix timestamp override (zero code in release builds).
#[cfg(test)]
pub fn set_test_now_secs(now: Option<u64>) {
    TEST_NOW_SECS.with(|cell| {
        *cell.borrow_mut() = now;
    });
}

/// Current Unix epoch seconds (uses `TEST_NOW_SECS` in unit tests).
pub fn now_unix_secs() -> u64 {
    #[cfg(test)]
    if let Some(t) = TEST_NOW_SECS.with(|cell| *cell.borrow()) {
        return t;
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Local `DateTime` for a Unix epoch second timestamp.
pub fn local_datetime_for_unix(ts: u64) -> chrono::DateTime<chrono::Local> {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_opt(ts as i64, 0)
        .earliest()
        .unwrap_or_else(Local::now)
}

/// Current local `DateTime`, respecting `TEST_NOW_SECS` in unit tests.
pub fn now_local_datetime() -> chrono::DateTime<chrono::Local> {
    local_datetime_for_unix(now_unix_secs())
}

/// Local calendar date `"YYYY-MM-DD"` for a Unix timestamp.
pub fn local_date_string(ts: u64) -> String {
    local_datetime_for_unix(ts).format("%Y-%m-%d").to_string()
}

/// Stable short hash of a home directory path (case-insensitive),
/// used to isolate per-PC local state files across multiple homes on the same PC.
pub fn home_hash(home: &Path) -> String {
    let dir = home.to_string_lossy().to_ascii_lowercase();
    let trimmed = dir.trim_end_matches(['\\', '/']);
    fnv1a_hex(trimmed)
}

/// Stable short hash of the active home directory path (case-insensitive).
pub fn active_home_hash() -> String {
    home_hash(&script_dir())
}

/// Record or normalize `waiting_since` for a waiting junction.
/// - `None` -> stamps `now`.
/// - `Some(ts)` with `ts > now` (system clock jumped backwards) -> clamps to `now`
///   so a backward clock jump can never hide the 24h warning forever.
/// - `Some(ts)` with `ts <= now` -> preserves the original start time.
fn record_waiting_since(slot: &mut Option<u64>, now: u64) -> bool {
    match *slot {
        None => {
            *slot = Some(now);
            true
        }
        Some(ts) if ts > now => {
            *slot = Some(now);
            true
        }
        Some(_) => false,
    }
}

#[cfg(not(test))]
static UNREAD_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    static TEST_UNREAD_LOGGED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Reset the unread-state log transition tracker in unit tests.
#[cfg(test)]
pub fn reset_test_unread_log_state() {
    TEST_UNREAD_LOGGED.with(|c| c.set(false));
}

/// Log only on transitions into/out of the unread state so repeated health-timer
/// ticks never flood `sync.log`.
fn note_config_read_state(unread: bool, detail: &str) {
    #[cfg(test)]
    let prev = TEST_UNREAD_LOGGED.with(|c| {
        let old = c.get();
        c.set(unread);
        old
    });
    #[cfg(not(test))]
    let prev = UNREAD_LOGGED.swap(unread, std::sync::atomic::Ordering::AcqRel);

    if unread && !prev {
        crate::synclog::write(&format!("[CONFIG-ERROR] {}", detail));
    } else if !unread && prev {
        crate::synclog::write("[CONFIG-OK] folder list readable again");
    }
}

/// One shared check for reading `junction-config.json` — distinguishes:
/// - `Ok`: opened, read, and parsed cleanly
/// - `Missing`: file does not exist (`NotFound`)
/// - `Damaged`: file was opened and read, but contains invalid JSON
/// - `LockedOrUnopenable`: file exists (or metadata failed for non-NotFound reason)
///   and could not be opened/read (e.g. cloud drive lock or offline placeholder).
/// - `Newer`: written by a newer app, so its copy is not used either (see `LIST_FORMAT`)
enum PrimaryReadState {
    Ok(Config, String),
    Newer,
    Missing,
    Damaged,
    LockedOrUnopenable,
}

fn read_primary_config(path: &Path) -> PrimaryReadState {
    match std::fs::read(path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(raw) => {
                let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw).to_string();
                if is_newer_format(&clean) {
                    return PrimaryReadState::Newer;
                }
                match serde_json::from_str::<Config>(&clean) {
                    Ok(cfg) => PrimaryReadState::Ok(cfg, clean),
                    Err(_) => PrimaryReadState::Damaged,
                }
            }
            Err(_) => PrimaryReadState::Damaged,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => PrimaryReadState::Missing,
        Err(_) => PrimaryReadState::LockedOrUnopenable,
    }
}

/// Fail-closed existence check: `true` if `p` exists OR if metadata lookup failed
/// for a reason other than `NotFound` (e.g. cloud drive offline / access denied).
pub(crate) fn file_present_or_blocked(p: &Path) -> bool {
    match std::fs::symlink_metadata(p) {
        Ok(_) => true,
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Returns `true` ONLY when `home_dir` contains real LRGEX backup archives in
/// the exact layout the app itself writes:
/// - `backup/<key>/<key>.tar.zst`
/// - `_versions/<key>/<YYYYMMDD_HHMMSS>/*.tar.zst`
/// Arbitrary user folders or files like `desktop.ini` inside `backup/` do NOT match.
pub fn home_has_backups(home_dir: &Path) -> bool {
    let backup_root = home_dir.join("backup");
    if let Ok(entries) = std::fs::read_dir(&backup_root) {
        for e in entries.flatten() {
            let dir = e.path();
            if !dir.is_dir() {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            if !name.is_empty() && dir.join(format!("{}.tar.zst", name)).is_file() {
                return true;
            }
        }
    }
    let versions_root = home_dir.join("_versions");
    if let Ok(keys) = std::fs::read_dir(&versions_root) {
        for k in keys.flatten() {
            let key_dir = k.path();
            if !key_dir.is_dir() {
                continue;
            }
            if let Ok(snaps) = std::fs::read_dir(&key_dir) {
                for s in snaps.flatten() {
                    let snap_dir = s.path();
                    let snap_name = s.file_name().to_string_lossy().to_string();
                    if !snap_dir.is_dir() || !crate::sync::is_snapshot_name(&snap_name) {
                        continue;
                    }
                    if let Ok(files) = std::fs::read_dir(&snap_dir) {
                        for f in files.flatten() {
                            let p = f.path();
                            if p.is_file()
                                && p.file_name()
                                    .and_then(|n| n.to_str())
                                    .map(|n| n.to_lowercase().ends_with(".tar.zst"))
                                    .unwrap_or(false)
                            {
                                return true;
                            }
                        }
                    }
                }
            }
        }
    }
    false
}

/// Lightweight fingerprint of user-visible config state (paths, auto-restore,
/// game flag, waiting state, and settings) so the open GUI window refreshes
/// whenever the CLI or another process modifies any entry — even when the
/// number of folders stays the same (e.g. `repair`, `config set auto-restore`,
/// or `config import`).
pub fn config_state_fingerprint(cfg: &Config) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    };
    feed(&cfg.sync_interval_minutes.to_le_bytes());
    feed(&cfg.max_versions.to_le_bytes());
    feed(&(cfg.excluded_names.len() as u64).to_le_bytes());
    for ex in &cfg.excluded_names {
        feed(ex.as_bytes());
    }
    feed(&(cfg.junctions.len() as u64).to_le_bytes());
    for j in &cfg.junctions {
        feed(j.source_path.as_bytes());
        feed(&[u8::from(j.auto_restore), u8::from(j.is_game)]);
        feed(&j.waiting_since.unwrap_or(0).to_le_bytes());
    }
    h
}

/// Lightweight read-only peek for the GUI 500ms refresh timer (no healing, no
/// writes, no log lines): returns `(is_unread, fingerprint)`.
pub fn peek_config_state() -> (bool, u64) {
    let path = config_path();
    let primary_state = read_primary_config(&path);
    if let PrimaryReadState::Ok(cfg, _) = primary_state {
        return (false, config_state_fingerprint(&cfg));
    }
    if matches!(primary_state, PrimaryReadState::Newer) {
        return (true, 0);
    }
    let bak = path.with_file_name("junction-config.json.bak");
    if let Some((cfg, _)) = parse_config_file(&bak) {
        return (false, config_state_fingerprint(&cfg));
    }
    let home_dir = script_dir();
    if !matches!(primary_state, PrimaryReadState::Missing)
        || file_present_or_blocked(&bak)
        || home_has_backups(&home_dir)
    {
        (true, 0)
    } else {
        (false, config_state_fingerprint(&Config::default()))
    }
}

/// Pure read-only inspection of a home folder's list for `ops::init_home`.
/// Never writes files, never repairs `.bak`, and never writes to `sync.log`.
/// Returns `Ok((folder_count, sync_interval_minutes))` when readable (including
/// a brand-new empty home with no backups), or `Err(UNREAD_CONFIG_MSG)` when the
/// list is damaged/unopenable without a valid `.bak` or backups exist without a list.
pub fn peek_config_for_init(home_dir: &Path) -> Result<(usize, i32), String> {
    let path = home_dir.join(".lrgex").join("junction-config.json");
    let bak = home_dir.join(".lrgex").join("junction-config.json.bak");
    let primary_state = read_primary_config(&path);
    if let PrimaryReadState::Ok(cfg, _) = primary_state {
        return Ok((cfg.junctions.len(), cfg.sync_interval_minutes));
    }
    if matches!(primary_state, PrimaryReadState::Newer) {
        return Err(NEWER_LIST_MSG.to_string());
    }
    if let Some((cfg, _)) = parse_config_file(&bak) {
        return Ok((cfg.junctions.len(), cfg.sync_interval_minutes));
    }
    if !matches!(primary_state, PrimaryReadState::Missing)
        || file_present_or_blocked(&bak)
        || home_has_backups(home_dir)
    {
        Err(UNREAD_CONFIG_MSG.to_string())
    } else {
        let def = Config::default();
        Ok((def.junctions.len(), def.sync_interval_minutes))
    }
}

/// Handle returned by `archive_unreadable_config()` so callers can restore the
/// original files verbatim if a subsequent save fails ("nothing changed").
pub struct ArchivedConfigFiles {
    /// `(original_path, archived_path, was_moved)`
    entries: Vec<(PathBuf, PathBuf, bool)>,
}

impl ArchivedConfigFiles {
    /// Put archived files back into their original locations (best-effort reverse order).
    pub fn rollback(&self) {
        for (orig, dst, was_moved) in self.entries.iter().rev() {
            if *was_moved {
                let _ = std::fs::rename(dst, orig);
            } else {
                let _ = std::fs::remove_file(dst);
            }
        }
    }
}

/// Preserve any existing unreadable `junction-config.json` and `.bak` under a
/// dated filename before replacing the list (via Import Config or explicit user
/// confirmation to start a new list). If archiving fails partway through, rolls
/// back any already-archived file so nothing on disk changed.
pub fn archive_unreadable_config() -> Result<ArchivedConfigFiles, String> {
    // It is not damaged, so nothing may take its place
    if list_is_newer() {
        return Err(NEWER_LIST_MSG.to_string());
    }
    let path = config_path();
    let bak = path.with_file_name("junction-config.json.bak");
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();

    let pick_dated_path = |ext: &str| -> PathBuf {
        let base = dir.join(format!("junction-config.unreadable-{}.{}", stamp, ext));
        if !base.exists() {
            return base;
        }
        for n in 1..1000u32 {
            let cand = dir.join(format!("junction-config.unreadable-{}-{}.{}", stamp, n, ext));
            if !cand.exists() {
                return cand;
            }
        }
        dir.join(format!(
            "junction-config.unreadable-{}-{}.{}",
            stamp,
            std::process::id(),
            ext
        ))
    };

    let mut archived = ArchivedConfigFiles { entries: vec![] };
    for (src, ext) in [(&path, "json"), (&bak, "json.bak")] {
        if !file_present_or_blocked(src) {
            continue;
        }
        let dst = pick_dated_path(ext);
        let was_moved = if std::fs::rename(src, &dst).is_ok() {
            true
        } else if std::fs::copy(src, &dst).is_ok() {
            false
        } else {
            archived.rollback();
            return Err(format!(
                "Could not preserve unreadable '{}' before replacing it — nothing changed.",
                src.display()
            ));
        };
        crate::synclog::write(&format!(
            "[CONFIG-ARCHIVE] preserved unreadable '{}' as '{}'",
            src.display(),
            dst.display()
        ));
        archived.entries.push((src.to_path_buf(), dst, was_moved));
    }
    Ok(archived)
}

/// Save config with path contraction (absolute → portable).
/// Always refuses to save:
/// - an unread `Config` (`cfg.unread == true`), OR
/// - when `junction-config.json` currently exists but cannot be opened (locked/offline).
pub fn save_config(cfg: &Config) -> bool {
    if cfg.unread {
        crate::synclog::write(
            "[CONFIG-REFUSE] refusing to save an unread folder list — existing file untouched",
        );
        return false;
    }
    // L5/M-T2: returns success AND logs on failure — a silently-dropped
    // junction (full disk, cloud drive lock) was invisible to the user.
    let path = config_path();
    if matches!(read_primary_config(&path), PrimaryReadState::LockedOrUnopenable) {
        crate::synclog::write(
            "[CONFIG-REFUSE] refusing to replace junction-config.json while it exists but cannot be opened — existing file untouched",
        );
        return false;
    }
    // Another PC with a newer app may have written it since this app has read it
    if list_is_newer() {
        crate::synclog::write("[CONFIG-REFUSE] the folder list is from a newer version — existing file untouched");
        return false;
    }
    let mut cfg = cfg.clone();
    cfg.format = LIST_FORMAT;
    let now = now_unix_secs();
    for j in &mut cfg.junctions {
        // While a folder is waiting for a locked backup move (short-path or
        // drive-letter heal), keep its stored volume_id, raw path, and original
        // waiting_since untouched so retries and the 24h timer are never lost.
        if pending_move_for_junction(&j.source_path, j.volume_id.as_deref()).is_some() {
            let _ = record_waiting_since(&mut j.waiting_since, now);
            j.source_path = crate::pathutil::contract_raw(&j.source_path);
        } else {
            j.waiting_since = None;
            // v1.7: record the volume GUID from the EXPANDED path before contracting.
            // Only overwrite on SUCCESS — a temporarily-unplugged drive must not
            // wipe the stored GUID (it's needed exactly when the drive returns
            // with a different letter).
            let expanded = crate::pathutil::expand(&j.source_path);
            if let Some(letter) = drive_letter(&expanded) {
                if let Some(g) = volume_guid(&letter) {
                    j.volume_id = Some(g);
                }
            }
            j.source_path = crate::pathutil::contract(&j.source_path);
        }
    }
    match serde_json::to_string_pretty(&cfg) {
        Ok(data) => {
            if write_atomic(&path, &data, true).is_ok() {
                true
            } else {
                crate::synclog::write("[CONFIG-FAIL] could not write junction-config.json — change NOT saved");
                false
            }
        }
        Err(_) => {
            crate::synclog::write("[CONFIG-FAIL] could not serialize config — change NOT saved");
            false
        }
    }
}

/// Load config with path expansion and healing.
/// When loading fails (file/.bak corrupt or unreadable, OR backups exist with no
/// list file), returns a default `Config` marked `unread = true` so `save_config`
/// refuses to overwrite the real list and callers can react safely.
pub fn load_config() -> Config {
    load_config_from(&config_path())
}

/// Strict config load for CLI / ops callers that must never treat a damaged,
/// unreadable, or missing-with-backups folder list as an empty list.
/// - Fresh home with no config file and no backups -> `Ok(Config::default())`.
/// - Corrupt/unreadable primary with a valid `.bak` -> recovers from `.bak`.
/// - Existing config/.bak that cannot be read/parsed, or missing config when
///   backups exist -> `Err(...)` without overwriting or deleting any file.
pub fn try_load_config() -> Result<Config, String> {
    load_config_from_result(&config_path())
}

fn load_config_from(path: &Path) -> Config {
    match load_config_from_result(path) {
        Ok(cfg) => cfg,
        Err(_) => Config {
            unread: true,
            ..Config::default()
        },
    }
}

fn load_config_from_result(path: &Path) -> Result<Config, String> {
    let bak = path.with_file_name("junction-config.json.bak");
    let mut read_only_from_bak = false;
    let (mut cfg, raw) = match read_primary_config(path) {
        PrimaryReadState::Ok(cfg, clean) => (cfg, clean),
        state @ (PrimaryReadState::Missing | PrimaryReadState::Damaged) => {
            let primary_damaged = matches!(state, PrimaryReadState::Damaged);
            match parse_config_file(&bak) {
                Some((recovered, clean)) => {
                    // Only repair primary from .bak when primary is missing or was read and damaged.
                    crate::synclog::write(
                        "[CONFIG-RECOVER] junction-config.json missing/damaged — recovered from .bak",
                    );
                    let _ = write_atomic(path, &clean, false);
                    (recovered, clean)
                }
                None => {
                    if primary_damaged || file_present_or_blocked(&bak) {
                        note_config_read_state(
                            true,
                            "junction-config.json and .bak could not be read or parsed — nothing changed",
                        );
                        return Err(format!(
                            "Could not read or parse '{}' (and backup recovery failed). {}",
                            path.display(),
                            unread_msg()
                        ));
                    }
                    let home_dir = path
                        .parent()
                        .and_then(|p| p.parent())
                        .unwrap_or_else(|| Path::new("."));
                    if home_has_backups(home_dir) {
                        note_config_read_state(
                            true,
                            "junction-config.json and .bak are missing while backups exist (cloud drive may still be syncing) — nothing changed",
                        );
                        return Err(format!(
                            "Folder list '{}' is missing while backups exist in this home (cloud drive may still be syncing). {}",
                            path.display(),
                            unread_msg()
                        ));
                    }
                    note_config_read_state(false, "");
                    return Ok(Config::default());
                }
            }
        }
        PrimaryReadState::Newer => {
            note_config_read_state(true, "the folder list is from a newer version — nothing changed");
            return Err(NEWER_LIST_MSG.to_string());
        }
        PrimaryReadState::LockedOrUnopenable => {
            // Primary file exists but cannot be opened (e.g. short cloud drive lock / offline).
            // May read from .bak so syncing is not blocked, but MUST write nothing to disk.
            match parse_config_file(&bak) {
                Some((recovered, clean)) => {
                    read_only_from_bak = true;
                    (recovered, clean)
                }
                None => {
                    note_config_read_state(
                        true,
                        "junction-config.json could not be opened and .bak is unavailable — nothing changed",
                    );
                    return Err(format!(
                        "Could not open '{}' (and backup recovery failed). {}",
                        path.display(),
                        unread_msg()
                    ));
                }
            }
        }
    };
    cfg.unread = false;
    note_config_read_state(false, "");

    // Read-only fallback from .bak while main file is locked/unopenable: expand
    // paths in memory only and write NOTHING (no backup migration, no healing save).
    if read_only_from_bak {
        for j in &mut cfg.junctions {
            let expanded_raw = crate::pathutil::expand(&j.source_path);
            j.source_path = crate::pathutil::expand_short_path(&expanded_raw);
        }
        return Ok(cfg);
    }
    let mut needs_save = false;
    let now = now_unix_secs();
    let user_profile = std::env::var("USERPROFILE").unwrap_or_default();
    let current_user = user_profile.rsplit(std::path::MAIN_SEPARATOR).next().unwrap_or("").to_lowercase();
    let mut deferred_short_raw: Vec<Option<String>> = vec![None; cfg.junctions.len()];

    for (idx, j) in cfg.junctions.iter_mut().enumerate() {
        let raw_on_disk = j.source_path.clone();
        let expanded_raw = crate::pathutil::expand(&j.source_path);
        let long_path = crate::pathutil::expand_short_path(&expanded_raw);

        // Migrate any pre-1.8.0 backup/_versions stored under an 8.3 short-path key
        // BEFORE saving the expanded long path to config. If the move fails (e.g.
        // cloud drive lock), preserve the raw short path on disk, record when
        // waiting started, and retry next load.
        if long_path != expanded_raw {
            let old_key = legacy_short_pair_key(&expanded_raw);
            let new_key = pair_key(&long_path);
            if old_key != new_key {
                if migrate_pair_dir(&old_key, &new_key) {
                    crate::synclog::write(&format!(
                        "  [MIGRATE-SHORT] {} -> {} (key {} -> {})",
                        expanded_raw, long_path, old_key, new_key
                    ));
                    j.source_path = long_path;
                    j.waiting_since = None;
                    crate::health::clear_folder_waiting(&j.source_path);
                    needs_save = true;
                } else {
                    j.source_path = expanded_raw;
                    if record_waiting_since(&mut j.waiting_since, now) {
                        needs_save = true;
                    }
                    crate::health::record_folder_waiting(&j.source_path, j.waiting_since);
                    deferred_short_raw[idx] = Some(raw_on_disk);
                    continue;
                }
            } else {
                j.source_path = long_path;
            }
        } else {
            j.source_path = long_path;
        }
        let lower = j.source_path.to_lowercase();
        let sep = std::path::MAIN_SEPARATOR;
        // L4: heal on the ACTUAL system drive (%SystemDrive%, not hardcoded c:) —
        // Windows installed on D:/E: previously never healed after a reinstall.
        let sys_drive = system_drive();
        let prefix = format!("{}{}users{}", sys_drive.to_lowercase(), sep, sep);
        if lower.starts_with(&prefix) && !current_user.is_empty() {
            let after_prefix = &j.source_path[prefix.len()..];
            if let Some(bs) = after_prefix.find(sep) {
                let old_user = after_prefix[..bs].to_lowercase();
                if old_user != current_user && old_user != "public" {
                    let suffix = &after_prefix[bs..];
                    let healed = format!("{}{}", user_profile, suffix);
                    crate::synclog::write(&format!("  [HEAL] {} -> {}", j.source_path, healed));
                    j.source_path = healed;
                    needs_save = true;
                }
            }
        }

        // v1.7 DRIVE HEALING: drive letters reshuffle after a format (E:→D:).
        // Volume GUIDs don't. Heal + re-key the backup so it follows the path.
        // If rekey_backup fails (e.g. cloud drive lock), do NOT save the new path —
        // record when waiting started and keep the old path on disk to retry next load.
        let mut heal_failed = false;
        {
            let stored = j.volume_id.clone();
            if let Some(healed) = heal_drive_letter(&j.source_path, stored.as_deref()) {
                if rekey_backup(&j.source_path, &healed) {
                    crate::synclog::write(&format!(
                        "  [HEAL-DRIVE] {} -> {}", j.source_path, healed));
                    let old_waiting_path = j.source_path.clone();
                    j.source_path = healed;
                    j.waiting_since = None;
                    crate::health::clear_folder_waiting(&old_waiting_path);
                    needs_save = true;
                } else {
                    crate::synclog::write(&format!(
                        "  [HEAL-DRIVE-RETRY] {} -> {} deferred (backup move failed — will retry next load)",
                        j.source_path, healed));
                    if record_waiting_since(&mut j.waiting_since, now) {
                        needs_save = true;
                    }
                    crate::health::record_folder_waiting(&j.source_path, j.waiting_since);
                    heal_failed = true;
                }
            }
        }

        // Clear stale waiting_since if this junction is no longer waiting on a move.
        if !heal_failed && j.waiting_since.is_some()
            && pending_move_for_junction(&j.source_path, j.volume_id.as_deref()).is_none()
        {
            j.waiting_since = None;
            crate::health::clear_folder_waiting(&j.source_path);
            needs_save = true;
        }
    }

    let has_absolute = raw.contains("SourcePath") && raw.contains(":\\");
    if needs_save || has_absolute {
        // Idempotent migrate: only write if contraction actually changes the content.
        // (Otherwise un-contractable paths like E:\ re-save on every load_config call,
        //  flipping the file mtime and looping any mtime-watching caller.)
        let mut contracted = cfg.clone();
        for (i, j) in contracted.junctions.iter_mut().enumerate() {
            if let Some(ref raw_short) = deferred_short_raw[i] {
                j.source_path = raw_short.clone();
            } else if pending_move_for_junction(&j.source_path, j.volume_id.as_deref()).is_some() {
                j.source_path = crate::pathutil::contract_raw(&j.source_path);
            } else {
                j.source_path = crate::pathutil::contract(&j.source_path);
            }
        }
        if let Ok(new_raw) = serde_json::to_string_pretty(&contracted) {
            if new_raw != raw {
                crate::synclog::write("  [MIGRATE] Saving portable config");
                let _ = write_atomic(path, &new_raw, true);
            }
        }
    }

    Ok(cfg)
}

/// Check whether `dir` is an initialized LRGEX Restore home WITHOUT creating `.lrgex`.
pub fn is_home_dir(dir: &Path) -> bool {
    dir.join(".lrgex").join("home").exists()
}

pub fn is_home() -> bool {
    // Check WITHOUT creating .lrgex (prevents stray folder on Desktop/Downloads).
    is_home_dir(&script_dir())
}

/// Resolve the active home directory for CLI mode WITHOUT creating any files or folders.
/// - When `LRGEX_RESTORE_HOME` is present (tests), it is authoritative and never falls
///   back to `exe_dir()` or the machine's HKCU registry `HomePath`.
/// - In debug builds when `LRGEX_TEST_OS_STATE` is active, uses ONLY the seam's
///   `home_path` so real-exe init tests never read the host PC's HKCU registry.
/// - Otherwise: `exe_dir()` if it is a real home, else registry `HomePath` if it is a
///   real home, else `None`.
pub fn resolve_cli_home() -> Option<PathBuf> {
    if let Some(env_val) = std::env::var_os("LRGEX_RESTORE_HOME") {
        if env_val.is_empty() {
            return None;
        }
        let p = PathBuf::from(env_val);
        return if is_home_dir(&p) { Some(p) } else { None };
    }
    let exe = exe_dir();
    if is_home_dir(&exe) {
        return Some(exe);
    }
    if let Some(reg_home) = canonical_home() {
        if is_home_dir(&reg_home) {
            return Some(reg_home);
        }
    }
    None
}

/// True when running from an Inno Setup install directory (unins000.exe sits alongside the exe).
pub fn is_inno_install() -> bool {
    exe_dir().join("unins000.exe").exists()
}

/// Debug-only test seam for OS-level hooks (HKCU HomePath, Windows Task Scheduler,
/// and Explorer right-click menu). Compiled ONLY with `debug_assertions` so ZERO
/// seam code exists in the release executable.
#[cfg(debug_assertions)]
pub(crate) mod test_os_seam {
    use serde::{Deserialize, Serialize};
    use std::path::PathBuf;

    #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
    pub struct TestOsState {
        #[serde(default)]
        pub home_path: Option<String>,
        #[serde(default)]
        pub task_registered: bool,
        #[serde(default)]
        pub task_exe: Option<String>,
        #[serde(default)]
        pub task_interval: Option<i32>,
        #[serde(default)]
        pub right_click_enabled: bool,
        #[serde(default)]
        pub right_click_exe: Option<String>,
        /// `None`: PATH cannot be read.
        #[serde(default)]
        pub user_path: Option<String>,
        #[serde(default)]
        pub machine_path: String,
        #[serde(default)]
        pub lr_path: Option<String>,
        #[serde(default)]
        pub fail_registry: bool,
        #[serde(default)]
        pub fail_schedule: bool,
        #[serde(default)]
        pub fail_right_click: bool,
    }

    #[cfg(test)]
    thread_local! {
        static THREAD_STATE_PATH: std::cell::RefCell<Option<PathBuf>> =
            const { std::cell::RefCell::new(None) };
    }

    #[cfg(test)]
    pub fn set_thread_state_path(path: Option<PathBuf>) {
        THREAD_STATE_PATH.with(|c| *c.borrow_mut() = path);
    }

    pub fn active_path() -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(p) = THREAD_STATE_PATH.with(|c| c.borrow().clone()) {
            return Some(p);
        }
        std::env::var_os("LRGEX_TEST_OS_STATE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }

    pub fn load() -> Option<TestOsState> {
        let p = active_path()?;
        match std::fs::read_to_string(&p) {
            Ok(raw) => Some(serde_json::from_str(&raw).unwrap_or_default()),
            Err(_) => Some(TestOsState::default()),
        }
    }

    pub fn save(state: &TestOsState) -> Result<(), String> {
        let Some(p) = active_path() else {
            return Err("Test OS seam is not active.".into());
        };
        let data = serde_json::to_string_pretty(state)
            .map_err(|e| format!("Failed to serialize test OS state: {}", e))?;
        super::write_atomic(&p, &data, false)
            .map_err(|e| format!("Failed to write test OS state '{}': {}", p.display(), e))
    }
}

const REG_PATH: &str = r"SOFTWARE\LRGEX\Restore";

pub fn canonical_home() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(st) = test_os_seam::load() {
        return st.home_path.map(PathBuf::from);
    }
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(REG_PATH)
        .ok()
        .and_then(|k| k.get_value::<String, _>("HomePath").ok())
        .map(PathBuf::from)
}

/// Write `HKCU\SOFTWARE\LRGEX\Restore\HomePath` and verify it reads back cleanly.
pub fn try_set_canonical_home(path: &Path) -> Result<(), String> {
    let target = path.to_string_lossy().to_string();
    #[cfg(debug_assertions)]
    if let Some(mut st) = test_os_seam::load() {
        if st.fail_registry {
            // Simulate a half-finished write so tests prove the failed step itself is undone.
            st.home_path = Some(format!("{}.partial", target));
            let _ = test_os_seam::save(&st);
            return Err("Failed to write the HomePath registry entry.".into());
        }
        st.home_path = Some(target.clone());
        test_os_seam::save(&st)?;
        let verified = canonical_home()
            .map(|p| same_path(&p.to_string_lossy(), &target))
            .unwrap_or(false);
        if !verified {
            return Err("Failed to verify the HomePath registry entry.".into());
        }
        return Ok(());
    }
    let (key, _) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .create_subkey(REG_PATH)
        .map_err(|e| format!("Failed to open registry key '{}': {}", REG_PATH, e))?;
    key.set_value("HomePath", &target)
        .map_err(|e| format!("Failed to write the HomePath registry entry: {}", e))?;
    let verified = canonical_home()
        .map(|p| same_path(&p.to_string_lossy(), &target))
        .unwrap_or(false);
    if !verified {
        return Err("HomePath registry entry was not verified after writing.".into());
    }
    Ok(())
}

pub fn clear_canonical_home() {
    // Our PATH entry is remembered in the same registry key, so it goes first.
    crate::lr_path::remove();
    #[cfg(debug_assertions)]
    if let Some(mut st) = test_os_seam::load() {
        st.home_path = None;
        let _ = test_os_seam::save(&st);
        return;
    }
    if let Ok(parent) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey_with_flags(r"SOFTWARE\LRGEX", winreg::enums::KEY_WRITE) {
        let _ = parent.delete_subkey_all("Restore");
    }
}

#[allow(dead_code)]
pub fn pair_cloud_path(source: &str) -> PathBuf {
    let leaf = std::path::Path::new(source)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    script_dir().join(&leaf)
}

pub fn trash_base() -> PathBuf {
    script_dir().join("_versions")
}

pub fn ensure_versions_setup() {
    let versions = trash_base();
    if !versions.exists() {
        let old = script_dir().join("_trash");
        if old.exists() {
            let _ = std::fs::rename(&old, &versions);
        }
    }
    if versions.exists() {
        use std::os::windows::fs::MetadataExt;
        let already_set = std::fs::metadata(&versions)
            .map(|m| m.file_attributes() & 0x6 == 0x6)
            .unwrap_or(false);
        if !already_set {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("attrib")
                .args(["+H", "+S", versions.to_str().unwrap_or("")])
                .creation_flags(0x08000000u32)
                .spawn();
        }
    }
}

// ==================== PAIR IDENTITY (C2) ====================
// Backup identity is leaf + short hash of the full (lowercased) source path.
// Two junctions named "Saves" in different games are DIFFERENT pairs — the old
// leaf-only keys made them overwrite each other's backups and restore the
// wrong game's data into the other's folder.
fn fnv1a_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.to_lowercase().bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:08x}", (h & 0xFFFF_FFFF) as u32) // 8 hex chars — display-friendly
}

/// L2: true when two source paths refer to the SAME folder — compares the
/// EXPANDED, case-folded, trailing-slash-trimmed forms, so contracted config
/// paths (%APPDATA%\Foo) match picker-expanded ones (C:\Users\X\...\Foo).
pub fn same_path(a: &str, b: &str) -> bool {
    let norm = |p: &str| {
        crate::pathutil::expand_short_path(&crate::pathutil::expand(p))
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    norm(a) == norm(b)
}
/// Hash base is the CONTRACTED form (pathutil::contract) — stable across
/// username changes (the app's core purpose). contract() is idempotent on
/// already-contracted input (contracting a contracted path is identity).
/// ROOT-CAUSE GUARD (the Saved Games incident): every string that becomes a
/// Windows path component passes through here. Replaces illegal chars
/// (<>:"/\|?* and control chars), strips trailing dots/spaces, and neutralizes
/// reserved device names (CON, NUL, COM1…). A token leak like
/// %KNOWNFOLDER:SavedGames% (colon!) can never produce an invalid path again.
pub fn safe_filename(name: &str) -> String {
    let mut s: String = name.chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .collect();
    while s.ends_with('.') || s.ends_with(' ') { s.pop(); }
    // Reserved device names — bare or with an extension stem
    let lower = s.to_lowercase();
    let stem = lower.split('.').next().unwrap_or("");
    let reserved = matches!(stem, "con" | "prn" | "aux" | "nul")
        || (stem.len() >= 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem[3..].parse::<u32>().map(|n| (1..=9).contains(&n)).unwrap_or(false));
    if reserved { s.push_str("_lrgex"); }
    if s.is_empty() { s = "pair".into(); }
    s
}

/// Compute the pre-1.8.0 (1.7.5) pair key WITHOUT expanding 8.3 short paths.
/// Used to locate and migrate existing 1.7.5 backups/versions created from
/// short paths (e.g. `C:\PROGRA~2\Game\Saves`) to their expanded long-path key.
pub fn legacy_short_pair_key(raw_path: &str) -> String {
    let contracted = crate::pathutil::contract_raw(raw_path);
    let leaf = match Path::new(raw_path).file_name() {
        Some(n) => n.to_string_lossy().to_string(),
        None => "pair".into(),
    };
    format!("{}_{}", safe_filename(&leaf), fnv1a_hex(&contracted))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingMoveKind {
    ShortPath,
    DriveHeal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMove {
    pub kind: PendingMoveKind,
    pub old_key: String,
    pub new_key: String,
    pub new_path: String,
}

fn has_unmoved_store(old_key: &str, new_key: &str) -> bool {
    let old_b = script_dir().join("backup").join(old_key);
    let new_b = script_dir().join("backup").join(new_key);
    let old_v = trash_base().join(old_key);
    let new_v = trash_base().join(new_key);
    (old_b.is_dir() && !new_b.exists()) || (old_v.is_dir() && !new_v.exists())
}

/// ONE shared check for whether a folder is waiting on a locked backup move
/// (either a 1.7.5 8.3 short-path move OR a drive-letter heal move).
/// Pure/read-only (never logs or mutates disk).
pub fn pending_move_for_junction(source: &str, volume_id: Option<&str>) -> Option<PendingMove> {
    let expanded = crate::pathutil::expand(source);

    // 1. Short-path move (1.7.5 short path -> expanded long path)
    if expanded.contains('~') {
        let long = crate::pathutil::expand_short_path(&expanded);
        if long != expanded {
            let old_key = legacy_short_pair_key(&expanded);
            let new_key = pair_key(&long);
            if old_key != new_key && has_unmoved_store(&old_key, &new_key) {
                return Some(PendingMove {
                    kind: PendingMoveKind::ShortPath,
                    old_key,
                    new_key,
                    new_path: long,
                });
            }
        }
    }

    // 2. Drive-letter heal move (stored GUID moved to another letter, or legacy unique match)
    if let Some(healed) = heal_drive_letter_inner(&expanded, volume_id, false) {
        let old_key = pair_key(&expanded);
        let new_key = pair_key(&healed);
        if old_key != new_key && has_unmoved_store(&old_key, &new_key) {
            return Some(PendingMove {
                kind: PendingMoveKind::DriveHeal,
                old_key,
                new_key,
                new_path: healed,
            });
        }
    }

    None
}

/// Look up whether `source` is waiting on a locked backup move, consulting the
/// raw on-disk config (without triggering recursive `load_config()`) for its
/// stored path and `volume_id`.
pub fn pending_move_for_source(source: &str) -> Option<PendingMove> {
    if let Some((cfg, _)) = parse_config_file(&config_path()) {
        if let Some(j) = cfg
            .junctions
            .iter()
            .find(|j| same_path(&j.source_path, source))
        {
            return pending_move_for_junction(&j.source_path, j.volume_id.as_deref());
        }
    }
    pending_move_for_junction(source, None)
}

/// Collision-proof + reinstall-stable storage key for a junction source path.
/// Hash base is the CONTRACTED form (pathutil::contract) — stable across
/// username changes (the app's core purpose). The DISPLAY leaf comes from the
/// EXPANDED path: a junction that IS a known-folder root (e.g. Saved Games →
/// %KNOWNFOLDER:SavedGames%) has no trailing component, and taking the leaf
/// from the token leaked a COLON into the folder name — Windows rejects it.
pub fn pair_key(source: &str) -> String {
    let long = crate::pathutil::expand_short_path(source);
    let contracted = crate::pathutil::contract(&long);
    let leaf = match Path::new(&long).file_name() {
        Some(n) => n.to_string_lossy().to_string(),
        None => "pair".into(),
    };
    format!("{}_{}", safe_filename(&leaf), fnv1a_hex(&contracted))
}

/// One-time migration: if the old leaf-only dir exists and the new keyed dir
/// does not, rename DIR + rename the archive/sidecar FILES inside (they keep
/// their old <leaf>.* names — the new code expects <key>.*). Idempotent — a
/// no-op once migrated. Runs from sync AND restore paths (fresh reinstall may
/// only ever run restore, so both entry points must migrate).
/// v1.6.1: >1 configured pair sharing a leaf name makes the leaf dir
/// AMBIGUOUS — migration/cleanup must not touch it (could be another pair's
/// only backup). Returns true when the leaf is exclusively this source's.
fn leaf_is_unique(source: &str, leaf: &str) -> bool {
    let cfg = load_config();
    if cfg.unread {
        return false;
    }
    let same = cfg.junctions.iter()
        .filter(|j| Path::new(&j.source_path).file_name()
            .map(|n| n.to_string_lossy().to_string())
            .as_deref() == Some(leaf))
        .count();
    let unique = same <= 1;
    if !unique {
        crate::synclog::write(&format!(
            "  [MIGRATE-SKIP] leaf '{}' is shared by {} pairs — leaving legacy dir untouched", leaf, same));
    }
    unique
}

pub fn migrate_pair_key(source: &str) {
    let leaf = match Path::new(source).file_name() {
        Some(n) => n.to_string_lossy().to_string(),
        None => return,
    };
    let key = pair_key(source);
    if key == leaf { return; }
    if !leaf_is_unique(source, &leaf) { return; } // ambiguous — never touch
    let old_dir = script_dir().join("backup").join(&leaf);
    let new_dir = script_dir().join("backup").join(&key);
    if old_dir.is_dir() && !new_dir.exists() {
        match std::fs::rename(&old_dir, &new_dir) {
            Ok(()) => {
                // Rename files inside: <leaf>.tar.zst -> <key>.tar.zst, same for .size
                let old_arch = new_dir.join(format!("{}.tar.zst", leaf));
                let new_arch = new_dir.join(format!("{}.tar.zst", key));
                if old_arch.exists() { let _ = std::fs::rename(&old_arch, &new_arch); }
                let old_side = new_dir.join(format!("{}.tar.zst.size", leaf));
                let new_side = new_dir.join(format!("{}.tar.zst.size", key));
                if old_side.exists() { let _ = std::fs::rename(&old_side, &new_side); }
                if let Err(e) = rename_old_backup_key(&leaf, &key) {
                    crate::synclog::write(&format!(
                        "  [OLD-BACKUP-LIST-WARN] could not update migrated key {} -> {}: {}",
                        leaf, key, e
                    ));
                }
            }
            Err(e) => {
                // v1.6.1: NEVER silent — a failed migration is retried on every
                // sync until OneDrive releases the folder.
                crate::synclog::write(&format!(
                    "  [MIGRATE-RETRY] rename {} -> {} failed ({}): will retry next sync",
                    leaf, key, e));
            }
        }
    }
    // Same for versions
    let old_v = trash_base().join(&leaf);
    let new_v = trash_base().join(&key);
    if old_v.is_dir() && !new_v.exists() {
        if let Err(e) = std::fs::rename(&old_v, &new_v) {
            crate::synclog::write(&format!(
                "  [MIGRATE-RETRY] versions rename {} failed ({}): will retry next sync", leaf, e));
        }
    }
}

/// v1.6.1 ORPHAN CLEANUP: when a migration rename failed (cloud drive lock), the
/// sync created the keyed folder and the old leaf dir was abandoned forever —
/// duplicate backups eating cloud space. This removes the superseded leaf dir
/// when (and only when) the live keyed twin exists AND the leaf dir looks like
/// OUR backup (contains <leaf>.tar.zst) — never touches unknown/user folders.
/// Idempotent + retried every sync until it succeeds.
pub fn cleanup_pair_orphan(source: &str) {
    if load_config().unread {
        return;
    }
    let leaf = match Path::new(source).file_name() {
        Some(n) => n.to_string_lossy().to_string(),
        None => return,
    };
    let key = pair_key(source);
    if key == leaf { return; }
    if !leaf_is_unique(source, &leaf) { return; } // ambiguous — never delete
    // Safety gate: the keyed twin must hold a COMPLETE backup (archive + sidecar
    // marker) — a partial keyed dir must never justify deleting the leaf copy.
    let keyed_dir = script_dir().join("backup").join(&key);
    let live = keyed_dir.join(format!("{}.tar.zst", key)).exists()
        && keyed_dir.join(format!("{}.tar.zst.size", key)).exists();
    if !live { return; }
    let orphan = script_dir().join("backup").join(&leaf);
    if orphan.is_dir() {
        // Safety: only delete what is provably ours
        let is_ours = orphan.join(format!("{}.tar.zst", leaf)).exists()
            || orphan.join(format!("{}.tar.zst.size", leaf)).exists();
        if is_ours {
            match std::fs::remove_dir_all(&orphan) {
                Ok(()) => crate::synclog::write(&format!(
                    "  [CLEANUP] removed superseded backup folder '{}' (live: {})", leaf, key)),
                Err(e) => crate::synclog::write(&format!(
                    "  [CLEANUP-RETRY] removing old '{}' failed ({}): will retry next sync", leaf, e)),
            }
        }
    }
}

// C-1: names the app itself owns under script_dir() — a legacy raw-folder can
// NEVER be one of these, and a user source named "backup" must not make the
// migration path compress-and-delete the app's own backup store.
const RESERVED_LEAVES: &[&str] = &["backup", "_versions", ".lrgex"];

/// C-1: resolves the pre-C2 raw backup folder for a source, SAFELY.
/// Returns None for reserved names (the app's own store) and for folders that
/// contain the app's own structure (i.e. the home itself).
pub fn legacy_raw_folder(source: &str) -> Option<PathBuf> {
    let leaf = Path::new(source).file_name()?.to_string_lossy().to_string();
    if RESERVED_LEAVES.iter().any(|r| r.eq_ignore_ascii_case(&leaf)) {
        return None; // never touch our own store via the legacy path
    }
    let p = script_dir().join(&leaf);
    // A genuine pre-C2 raw backup never contains our own store dirs.
    if p.join("backup").is_dir() || p.join(".lrgex").is_dir() || p.join("_versions").is_dir() {
        return None;
    }
    if p.is_dir() { Some(p) } else { None }
}

#[cfg(test)]
thread_local! {
    static TEST_VOLUME_GUIDS: std::cell::RefCell<Option<std::collections::HashMap<String, String>>> =
        const { std::cell::RefCell::new(None) };
    static TEST_SYSTEM_DRIVE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Test-only thread-local volume GUID override (zero code in release builds).
#[cfg(test)]
pub fn set_test_volume_guids(map: Option<std::collections::HashMap<String, String>>) {
    TEST_VOLUME_GUIDS.with(|cell| {
        *cell.borrow_mut() = map;
    });
}

/// Test-only thread-local Windows system drive override (zero code in release builds).
#[cfg(test)]
pub fn set_test_system_drive(drive: Option<&str>) {
    TEST_SYSTEM_DRIVE.with(|cell| {
        *cell.borrow_mut() = drive.map(|d| d.to_string());
    });
}

/// Stable volume identity of a drive root — the partition's GUID survives
/// drive-LETTER reshuffles (format C: → E: becomes D:), because the data
/// partition itself is untouched. Returns "{GUID}" form, or None.
#[cfg(target_os = "windows")]
pub fn volume_guid(letter_root: &str) -> Option<String> {
    #[cfg(test)]
    {
        let key = letter_root.trim_end_matches('\\').to_ascii_uppercase();
        let overridden = TEST_VOLUME_GUIDS.with(|cell| {
            cell.borrow().as_ref().map(|m| m.get(&key).cloned())
        });
        if let Some(val) = overridden {
            return val;
        }
    }
    use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
    use std::os::windows::ffi::OsStrExt;
    let root = format!("{}\\", letter_root.trim_end_matches('\\')); // API needs trailing backslash
    let wide: Vec<u16> = std::ffi::OsStr::new(&root).encode_wide().chain(std::iter::once(0)).collect();
    let mut buf = [0u16; 100];
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32)
    };
    if ok == 0 { return None; }
    let s = String::from_utf16_lossy(&buf);
    match (s.find('{'), s.find('}')) {
        (Some(a), Some(b)) if b > a => Some(s[a..=b].to_string()),
        _ => None,
    }
}

#[cfg(not(target_os = "windows"))]
pub fn volume_guid(_letter_root: &str) -> Option<String> { None }

/// "E:" from "E:\anything" (drive-letter paths only).
pub(crate) fn drive_letter(path: &str) -> Option<String> {
    let b = path.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        Some(path[..2].to_string())
    } else {
        None
    }
}

/// Active Windows system drive letter (e.g. `"C:"`) from `%SystemDrive%`.
/// Shared by user-name healing, drive-letter healing, and Find Game Saves — never hardcoded.
pub(crate) fn system_drive() -> String {
    #[cfg(test)]
    if let Some(d) = TEST_SYSTEM_DRIVE.with(|cell| cell.borrow().clone()) {
        if let Some(letter) = drive_letter(d.trim()) {
            return letter;
        }
    }
    std::env::var("SystemDrive")
        .ok()
        .and_then(|v| drive_letter(v.trim()))
        .unwrap_or_else(|| "C:".to_string())
}

/// Find which drive letter currently hosts the given volume GUID.
/// `lookup` is injectable for tests.
fn find_guid_letter(guid: &str, lookup: impl Fn(&str) -> Option<String>) -> Option<String> {
    for l in b'A'..=b'Z' {
        let letter = format!("{}:", l as char);
        if lookup(&letter).as_deref() == Some(guid) {
            return Some(letter);
        }
    }
    None
}

/// v1.7 DRIVE HEALING: called from load_config (and read-only from
/// pending_move_for_junction) for each junction's expanded path.
/// Folders on the Windows system drive (%SystemDrive%) are NEVER followed to
/// another drive — if an old Windows disk is plugged into a new PC as G:,
/// saves on the new Windows drive must stay on the Windows drive.
/// For all other drives, three cases:
///   1. Stored GUID, letter missing or reassigned → find GUID on another letter → heal + re-key.
///   2. No stored GUID (pre-v1.7 config) + path missing → LEGACY fallback:
///      scan other drives for the SAME relative path — accept only if exactly one match.
///   3. Nothing found → leave untouched, log clearly (GUI Repair tool handles it).
fn heal_drive_letter(source: &str, stored_guid: Option<&str>) -> Option<String> {
    heal_drive_letter_inner(source, stored_guid, true)
}

fn heal_drive_letter_inner(source: &str, stored_guid: Option<&str>, log: bool) -> Option<String> {
    let letter = drive_letter(source)?; // only drive-letter paths
    if letter.eq_ignore_ascii_case(&system_drive()) { return None; } // never follow Windows drive to another disk
    if source.len() < 4 { return None; } // bare "E:" — nothing relative to keep
    let rel = &source[3..]; // after "X:\"
    let current = volume_guid(&letter);
    let ok = match stored_guid {
        Some(g) => current.as_deref() == Some(g), // GUID matches → healthy
        // No stored GUID (pre-v1.7 config): only heal when the path is GONE
        // (letter vanished or reassigned to a different disk).
        None => std::path::Path::new(source).exists(),
    };
    if ok { return None; }

    // Case 1: GUID hunt
    if let Some(g) = stored_guid {
        if let Some(new_letter) = find_guid_letter(g, volume_guid) {
            return Some(format!("{}\\{}", new_letter, rel));
        }
        if log {
            crate::synclog::write(&format!(
                "  [HEAL-DRIVE-FAIL] volume {} of '{}' not found on any drive", g, source));
        }
        return None;
    }

    // Case 2: legacy — same relative path on exactly one OTHER drive
    let mut hits = Vec::new();
    for l in b'A'..=b'Z' {
        let letter = format!("{}:", l as char);
        if letter.eq_ignore_ascii_case(&letter_of(source)) { continue; }
        if volume_guid(&letter).is_none() { continue; } // drive exists?
        let candidate = format!("{}\\{}", letter, rel);
        if std::path::Path::new(&candidate).is_dir() {
            hits.push(candidate);
        }
    }
    if hits.len() == 1 {
        if log {
            crate::synclog::write(&format!(
                "  [HEAL-DRIVE-LEGACY] unique relative-path match: {} → {}", source, hits[0]));
        }
        return Some(hits[0].clone());
    }
    if hits.len() > 1 && log {
        crate::synclog::write(&format!(
            "  [HEAL-DRIVE-FAIL] '{}' ambiguous — matches multiple drives; use Repair Paths", source));
    }
    None
}

fn letter_of(path: &str) -> String {
    drive_letter(path).unwrap_or_default()
}

/// Rename a keyed backup dir (and versions dir) from one pair key to another —
/// shared by short-path migration and drive-letter re-keying. Idempotent.
/// - Never overwrites an existing `new_key` backup or versions dir.
/// - Returns `true` if migrated (or nothing to move / `new_key` already exists),
///   `false` if any rename failed (e.g. cloud drive lock) so the caller can retry
///   next time without losing data.
fn migrate_pair_dir(old_key: &str, new_key: &str) -> bool {
    if old_key == new_key { return true; }
    let mut moved_backup = false;

    let old_dir = script_dir().join("backup").join(old_key);
    let new_dir = script_dir().join("backup").join(new_key);
    let inner_pairs = [
        (
            new_dir.join(format!("{}.tar.zst", old_key)),
            new_dir.join(format!("{}.tar.zst", new_key)),
        ),
        (
            new_dir.join(format!("{}.tar.zst.size", old_key)),
            new_dir.join(format!("{}.tar.zst.size", new_key)),
        ),
    ];

    if old_dir.is_dir() {
        if new_dir.exists() {
            crate::synclog::write(&format!(
                "  [MIGRATE-KEEP] backup dir '{}' already exists — not overwriting (old: '{}')",
                new_key, old_key
            ));
        } else {
            match std::fs::rename(&old_dir, &new_dir) {
                Ok(()) => {
                    let mut inner_ok = true;
                    for (from, to) in &inner_pairs {
                        if from.exists() && !to.exists() {
                            if let Err(e) = std::fs::rename(from, to) {
                                crate::synclog::write(&format!(
                                    "  [MIGRATE-RETRY] file rename {} -> {} failed ({}): rolling back",
                                    from.display(), to.display(), e
                                ));
                                inner_ok = false;
                                break;
                            }
                        }
                    }
                    if !inner_ok {
                        for (from, to) in &inner_pairs {
                            if to.exists() && !from.exists() {
                                let _ = std::fs::rename(to, from);
                            }
                        }
                        let _ = std::fs::rename(&new_dir, &old_dir);
                        return false;
                    }
                    moved_backup = true;
                }
                Err(e) => {
                    crate::synclog::write(&format!(
                        "  [MIGRATE-RETRY] backup rename {} -> {} failed ({}): will retry next load",
                        old_key, new_key, e
                    ));
                    return false;
                }
            }
        }
    }

    let old_v = trash_base().join(old_key);
    let new_v = trash_base().join(new_key);
    let mut moved_versions = false;
    if old_v.is_dir() {
        if new_v.exists() {
            crate::synclog::write(&format!(
                "  [MIGRATE-KEEP] versions dir '{}' already exists — not overwriting (old: '{}')",
                new_key, old_key
            ));
        } else if let Err(e) = std::fs::rename(&old_v, &new_v) {
            crate::synclog::write(&format!(
                "  [MIGRATE-RETRY] versions rename {} -> {} failed ({}): will retry next load",
                old_key, new_key, e
            ));
            // Roll back the backup rename we just performed so backup + versions stay together.
            if moved_backup {
                for (from, to) in &inner_pairs {
                    if to.exists() && !from.exists() {
                        let _ = std::fs::rename(to, from);
                    }
                }
                let _ = std::fs::rename(&new_dir, &old_dir);
            }
            return false;
        } else {
            moved_versions = true;
        }
    }

    if let Err(e) = rename_old_backup_key(old_key, new_key) {
        crate::synclog::write(&format!(
            "  [MIGRATE-RETRY] updating old-backups list {} -> {} failed ({}): rolling back",
            old_key, new_key, e
        ));
        if moved_versions {
            let _ = std::fs::rename(&new_v, &old_v);
        }
        if moved_backup {
            for (from, to) in &inner_pairs {
                if to.exists() && !from.exists() {
                    let _ = std::fs::rename(to, from);
                }
            }
            let _ = std::fs::rename(&new_dir, &old_dir);
        }
        return false;
    }

    true
}

/// DRIVE RE-KEY: after a healed path or Repair changes a folder's path, the pair
/// key (hash of the contracted path) changes — move backup and versions so they
/// follow. Returns `false` if any rename failed (callers must NOT save the new path).
pub fn rekey_backup(old_source: &str, new_source: &str) -> bool {
    let old_key = match pending_move_for_source(old_source) {
        Some(pm) if pm.kind == PendingMoveKind::ShortPath => pm.old_key,
        _ => pair_key(old_source),
    };
    migrate_pair_dir(&old_key, &pair_key(new_source))
}

pub fn trash_path_for(source: &str) -> PathBuf {
    trash_base().join(pair_key(source))
}

pub fn backup_dir_for(source: &str) -> PathBuf {
    script_dir().join("backup").join(pair_key(source))
}

pub fn backup_file_for(source: &str) -> PathBuf {
    let key = pair_key(source);
    script_dir().join("backup").join(&key).join(format!("{}.tar.zst", key))
}

pub fn sidecar_for(source: &str) -> PathBuf {
    let key = pair_key(source);
    script_dir().join("backup").join(&key).join(format!("{}.tar.zst.size", key))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// THE regression: a junction that IS a known-folder root (Saved Games)
    /// leaked its token — and its COLON — into the folder name, which Windows
    /// rejects. The key must derive its leaf from the EXPANDED path and NEVER
    /// contain an illegal filename character.
    #[test]
    fn test_pair_key_known_folder_root_no_illegal_chars() {
        // Real-world shape from the incident (expanded path of the token):
        let key = pair_key(r"C:\Users\lrg4you\Saved Games");
        assert!(key.starts_with("Saved Games_"), "leaf must be the real folder name: {}", key);
        assert!(!key.contains(':'), "colon must never appear in a key: {}", key);
        assert!(!key.contains('\\') && !key.contains('/'), "no separators: {}", key);
    }

    /// CLASS GUARD: any derived key is a legal Windows path component.
    #[test]
    fn test_pair_key_always_legal_filename() {
        for src in [
            r"C:\Users\x\Saved Games",
            r"C:\Users\x\hermes",
            r"D:\Games\weird?name<>",
            r"E:\a|b*c",
            "%KNOWNFOLDER:SavedGames%",          // raw token passed as source
            "%LOCALAPPDATA%\\app dir",
            r"C:\",                                // drive root — no leaf
        ] {
            let key = pair_key(src);
            assert!(!key.is_empty());
            for c in key.chars() {
                assert!(
                    !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'),
                    "illegal char {:?} in key {} for source {}", c, key, src
                );
                assert!((c as u32) >= 0x20, "control char in key {} for {}", key, src);
            }
            assert!(!key.ends_with('.') && !key.ends_with(' '), "trailing dot/space: {} for {}", key, src);
        }
    }

    #[test]
    fn test_safe_filename_matrix() {
        assert_eq!(safe_filename("%KNOWNFOLDER:SavedGames%"), "%KNOWNFOLDER_SavedGames%");
        assert_eq!(safe_filename("a/b\\c"), "a_b_c");
        assert_eq!(safe_filename("trailing.. "), "trailing");
        assert_eq!(safe_filename("CON"), "CON_lrgex");
        assert_eq!(safe_filename("com1.txt"), "com1.txt_lrgex");
        assert!(safe_filename("").starts_with("pair"));
        assert_eq!(safe_filename("lpt9"), "lpt9_lrgex");
        assert_eq!(safe_filename("lpt10"), "lpt10"); // 10+ not reserved
    }

    /// Stability contract: the same folder under two usernames contracts to
    /// the same token → same hash → same key (restore-after-reinstall works).
    /// Simulated without env access: contract() leaves non-matching paths as-is.
    #[test]
    fn test_pair_key_deterministic() {
        let a = pair_key(r"E:\Games\MySaves");
        let b = pair_key(r"E:\Games\MySaves");
        let c = pair_key(r"E:\Games\OtherSaves");
        assert_eq!(a, b, "same source must produce the same key");
        assert_ne!(a, c, "different sources must not collide");
    }

    #[test]
    fn test_drive_letter_parse() {
        assert_eq!(drive_letter(r"E:\Steam\KSP"), Some("E:".into()));
        assert_eq!(drive_letter(r"C:\"), Some("C:".into()));
        assert_eq!(drive_letter(r"E:"), Some("E:".into()));
        assert_eq!(drive_letter(r"\\\\?\\Volume{X}\\path"), None);
        assert_eq!(drive_letter("relative/path"), None);
    }

    #[test]
    fn test_find_guid_letter_scan() {
        let lookup = |l: &str| if l == "D:" { Some("{ABCD}".to_string()) } else { None };
        assert_eq!(find_guid_letter("{ABCD}", &lookup), Some("D:".to_string()));
        assert_eq!(find_guid_letter("{MISSING}", &lookup), None);
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn test_volume_guid_c_drive() {
        let g = volume_guid("C:");
        assert!(g.is_some(), "C: should have a volume GUID");
        let g = g.unwrap();
        assert!(g.starts_with('{') && g.ends_with('}'));
        assert_eq!(volume_guid("C:"), Some(g), "GUID must be stable across calls");
    }

    #[test]
    fn test_drive_rekey_migration() {
        let old_key = pair_key(r"E:\Games\TestRekey");
        let new_key = pair_key(r"D:\Games\TestRekey");
        assert_ne!(old_key, new_key);
        let old_dir = script_dir().join("backup").join(&old_key);
        let new_dir = script_dir().join("backup").join(&new_key);
        let _ = std::fs::remove_dir_all(&old_dir);
        let _ = std::fs::remove_dir_all(&new_dir);
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::write(old_dir.join(format!("{}.tar.zst", old_key)), b"x").unwrap();
        migrate_pair_dir(&old_key, &new_key);
        assert!(new_dir.join(format!("{}.tar.zst", new_key)).exists(), "archive must follow the re-key");
        assert!(!old_dir.exists());
        let _ = std::fs::remove_dir_all(&new_dir);
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn test_legacy_heal_no_guid() {
        // Pre-v1.7 config (no stored GUID): dead letter + the SAME relative
        // path on exactly one other drive → legacy fallback heals.
        // Uses the real H: disk (same constraint as the e2e test).
        if volume_guid("H:").is_none() { return; } // disk absent — skip
        let dir = r"H:\LRGEX-HealTest\Saves";
        std::fs::create_dir_all(dir).ok();
        let healed = heal_drive_letter(r"X:\LRGEX-HealTest\Saves", None);
        assert_eq!(healed.as_deref(), Some(dir), "legacy fallback must find the H: match");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn test_e2e_drive_heal_real_guid() {
        // REAL end-to-end through load_config: junction on a dead letter (X:),
        // volume_id = the REAL GUID of H: (this machine has H:), backup keyed
        // by the old path. load_config must heal X:→H: AND re-key the backup.
        // Donor drive: any existing non-system letter (H: may be renamed mid-session
        // — the physical test moves it to X:!). Prefer fixed data drives.
        // Donor: the letter that ACTUALLY hosts LRGEX-HealTest\Saves (the
        // physical-test flash moves around — H: became X: mid-session!).
        // Self-contained: pick any live non-system drive, CREATE the folder
        // (no dependency on the physical-test flash, which moves/cleans up).
        let candidates = ["E:", "F:", "D:", "T:", "H:", "X:"];
        let donor = candidates.iter().find(|l| volume_guid(l).is_some() && *l != &"C:".to_string())
            .copied().expect("test machine must have a second drive");
        let sep = std::path::MAIN_SEPARATOR;
        let live_dir = format!("{}{}lrgex_e2e_heal{}Saves", donor, sep, sep);
        std::fs::create_dir_all(&live_dir).ok();
        std::fs::write(std::path::Path::new(&live_dir).join("seed.sav"), b"x").ok();
        // Dead letter: any letter with no volume at all (runtime scan).
        let dead = (b'A'..=b'Z').map(|c| format!("{}:", c as char))
            .find(|l| volume_guid(l).is_none() && l != &donor)
            .expect("a free drive letter must exist");
        let h_guid = volume_guid(donor).unwrap();
        let sep = std::path::MAIN_SEPARATOR;
        let old_path = format!("{}{}LRGEX-HealTest{}Saves", dead, sep, sep);

        // Seed the config (test binary's script_dir)
        let cfg_path = config_path();
        let backup = std::fs::read_to_string(&cfg_path).unwrap_or_default();
        let seeded = serde_json::json!({
            "Junctions": [{
                "SourcePath": old_path,
                "AutoRestore": false,
                "Created": "test",
                "IsGame": false,
                "VolumeId": h_guid,
            }],
            "SyncIntervalMinutes": 1440,
            "MaxVersions": 2,
            "ExcludedNames": []
        });
        std::fs::write(&cfg_path, seeded.to_string()).unwrap();

        // Old-keyed backup dir + archive
        let old_key = pair_key(&old_path);
        let old_dir = script_dir().join("backup").join(&old_key);
        let _ = std::fs::remove_dir_all(&old_dir);
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::write(old_dir.join(format!("{}.tar.zst", old_key)), b"fake-archive").unwrap();

        // HEAL: the exact function the app runs at every startup
        let cfg = load_config();

        let healed = cfg.junctions[0].source_path.clone();
        assert!(healed.starts_with(&format!("{}\\", donor)), "junction must heal to {}, got: {}", donor, healed);
        assert!(healed.ends_with("LRGEX-HealTest\\Saves"), "relative path preserved: {}", healed);

        // Backup followed the re-key
        let new_key = pair_key(&healed);
        let new_dir = script_dir().join("backup").join(&new_key);
        assert!(new_dir.join(format!("{}.tar.zst", new_key)).exists(),
            "backup archive must follow the healed path");
        assert!(!old_dir.exists(), "old-keyed dir must be gone");

        // Cleanup: restore original config (if any) + test dirs
        if backup.is_empty() { let _ = std::fs::remove_file(&cfg_path); }
        else { let _ = std::fs::write(&cfg_path, &backup); }
        let _ = std::fs::remove_dir_all(&new_dir);
        let _ = std::fs::remove_dir_all(&live_dir);
    }

    #[test]
    fn test_atomic_write_and_bak_recovery() {
        let dir = std::env::temp_dir().join(format!("lrgex_cfg_bak_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("junction-config.json");
        let bak_path = dir.join("junction-config.json.bak");

        let v1 = serde_json::json!({
            "Junctions": [{
                "SourcePath": "%USERPROFILE%\\Saved Games\\TestGame",
                "AutoRestore": true,
                "Created": "2026-12-19",
                "IsGame": true
            }],
            "SyncIntervalMinutes": 60,
            "MaxVersions": 3,
            "ExcludedNames": []
        });
        let v2 = serde_json::json!({
            "Junctions": [
                {
                    "SourcePath": "%USERPROFILE%\\Saved Games\\TestGame",
                    "AutoRestore": true,
                    "Created": "2026-12-19",
                    "IsGame": true
                },
                {
                    "SourcePath": "%USERPROFILE%\\Documents\\Notes",
                    "AutoRestore": false,
                    "Created": "2026-12-19",
                    "IsGame": false
                }
            ],
            "SyncIntervalMinutes": 30,
            "MaxVersions": 4,
            "ExcludedNames": []
        });

        // Every write also updates the copy, so the newest folder is never lost
        for v in [&v1, &v2] {
            write_atomic(&cfg_path, v.to_string(), true).unwrap();
            assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), v.to_string());
            assert_eq!(std::fs::read_to_string(&bak_path).unwrap(), v.to_string());
        }

        // Simulate mid-write corruption on primary
        std::fs::write(&cfg_path, "{truncated corrupt json").unwrap();

        let recovered = load_config_from(&cfg_path);
        assert_eq!(recovered.junctions.len(), 2, "must recover all junctions from .bak");
        assert_eq!(recovered.sync_interval_minutes, 30);
        assert_eq!(recovered.max_versions, 4);

        // Primary file must be repaired and .bak must STILL be valid JSON (not clobbered by corrupt primary)
        assert!(parse_config_file(&cfg_path).is_some(), "primary must be repaired after recovery");
        assert!(parse_config_file(&bak_path).is_some(), ".bak must not be overwritten with corrupt primary");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn test_windows_drive_never_follows_to_other_drive_while_data_drive_heals() {
        struct Guard(PathBuf);
        impl Drop for Guard {
            fn drop(&mut self) {
                set_test_system_drive(None);
                set_test_volume_guids(None);
                set_test_home_override(None);
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let root = std::env::temp_dir().join(format!(
            "lrgex_win_drive_stays_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let home = root.join("home");
        std::fs::create_dir_all(home.join(".lrgex")).unwrap();
        let _guard = Guard(root.clone());
        set_test_home_override(Some(home.clone()));

        // Real Windows drive (%SystemDrive%, e.g. C:), old Windows disk plugged in as G:,
        // and a separate data drive that moved from D: to E:.
        let sys = std::env::var("SystemDrive")
            .ok()
            .and_then(|v| drive_letter(v.trim()))
            .unwrap_or_else(|| "C:".to_string())
            .to_ascii_uppercase();
        let old_win_disk = if sys == "G:" { "H:" } else { "G:" };
        let data_old = if sys == "D:" { "M:" } else { "D:" };
        let data_new = if sys == "E:" { "N:" } else { "E:" };

        let mut guids = std::collections::HashMap::new();
        guids.insert(sys.clone(), "{NEW-PC-WIN-DISK-GUID}".to_string());
        guids.insert(old_win_disk.to_string(), "{OLD-PC-WIN-DISK-GUID}".to_string());
        guids.insert(data_old.to_string(), "{OTHER-DATA-DISK-GUID}".to_string());
        guids.insert(data_new.to_string(), "{MOVED-DATA-DISK-GUID}".to_string());
        set_test_volume_guids(Some(guids));

        // 1. User folder on Windows drive with stored GUID of old C: now on G: -> MUST stay on C:.
        let user_folder = format!("{}\\Users\\Player\\AppData\\Roaming\\Sekiro", sys);
        assert_eq!(
            heal_drive_letter(&user_folder, Some("{OLD-PC-WIN-DISK-GUID}")),
            None,
            "user folder on Windows drive must never follow old Windows disk GUID to {}",
            old_win_disk
        );

        // 2. Non-user folder on Windows drive (e.g. C:\Games\Saves) with old GUID -> MUST stay on C:.
        let win_games = format!("{}\\Games\\Saves", sys);
        assert_eq!(
            heal_drive_letter(&win_games, Some("{OLD-PC-WIN-DISK-GUID}")),
            None,
            "folder on Windows drive must never follow old Windows disk GUID to {}",
            old_win_disk
        );

        // 3. Data drive D: that became E: -> MUST still be followed.
        let data_old_path = format!("{}\\Games\\Saves", data_old);
        let data_new_path = format!("{}\\Games\\Saves", data_new);
        assert_eq!(
            heal_drive_letter(&data_old_path, Some("{MOVED-DATA-DISK-GUID}")).as_deref(),
            Some(data_new_path.as_str()),
            "data drive {} must still heal to {}",
            data_old,
            data_new
        );

        // 4. End-to-end load_config + pending_move_for_junction with backups present:
        //    Windows-drive folders stay on C: (and are not waiting); data drive heals D: -> E:.
        let appdata_sekiro = crate::pathutil::expand(r"%APPDATA%\Sekiro");
        for src in [&appdata_sekiro, &win_games, &data_old_path] {
            let k = pair_key(src);
            let bdir = home.join("backup").join(&k);
            std::fs::create_dir_all(&bdir).unwrap();
            std::fs::write(bdir.join(format!("{}.tar.zst", k)), b"archive").unwrap();
        }
        assert!(
            pending_move_for_junction(&appdata_sekiro, Some("{OLD-PC-WIN-DISK-GUID}")).is_none(),
            "Windows-drive user folder must not be marked as pending drive move"
        );
        assert!(
            pending_move_for_junction(&win_games, Some("{OLD-PC-WIN-DISK-GUID}")).is_none(),
            "Windows-drive non-user folder must not be marked as pending drive move"
        );
        assert!(
            pending_move_for_junction(&data_old_path, Some("{MOVED-DATA-DISK-GUID}")).is_some(),
            "data-drive folder with moved GUID must still report pending move"
        );

        let seeded = serde_json::json!({
            "Junctions": [
                {
                    "SourcePath": "%APPDATA%\\Sekiro",
                    "AutoRestore": true,
                    "Created": "test",
                    "IsGame": true,
                    "VolumeId": "{OLD-PC-WIN-DISK-GUID}"
                },
                {
                    "SourcePath": win_games,
                    "AutoRestore": true,
                    "Created": "test",
                    "IsGame": false,
                    "VolumeId": "{OLD-PC-WIN-DISK-GUID}"
                },
                {
                    "SourcePath": data_old_path,
                    "AutoRestore": true,
                    "Created": "test",
                    "IsGame": false,
                    "VolumeId": "{MOVED-DATA-DISK-GUID}"
                }
            ],
            "SyncIntervalMinutes": 1440,
            "MaxVersions": 2,
            "ExcludedNames": []
        });
        std::fs::write(config_path(), serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

        let cfg = load_config();
        assert!(
            same_path(&cfg.junctions[0].source_path, &appdata_sekiro),
            "AppData\\Roaming\\Sekiro must stay on {}, got {}",
            sys,
            cfg.junctions[0].source_path
        );
        assert!(
            same_path(&cfg.junctions[1].source_path, &win_games),
            "C:\\Games\\Saves must stay on {}, got {}",
            sys,
            cfg.junctions[1].source_path
        );
        assert!(
            same_path(&cfg.junctions[2].source_path, &data_new_path),
            "data drive folder must heal to {}, got {}",
            data_new_path,
            cfg.junctions[2].source_path
        );
        assert_eq!(cfg.junctions[0].waiting_since, None);
        assert_eq!(cfg.junctions[1].waiting_since, None);

        // 5. Legacy branch (no stored GUID): missing on Windows drive, exists uniquely on another drive.
        //    Create a real dir under temp and override SystemDrive to a non-existent letter W:
        //    so this works deterministically even on single-drive CI runners AND verifies we use
        //    SystemDrive instead of a hardcoded "C:".
        let legacy_real = root.join("LegacyOldDisk").join("Sekiro");
        std::fs::create_dir_all(&legacy_real).unwrap();
        let legacy_real_str = crate::pathutil::expand_short_path(&legacy_real.to_string_lossy());
        let real_drive = drive_letter(&legacy_real_str).unwrap().to_ascii_uppercase();
        let rel = &legacy_real_str[3..];
        let fake_win = if real_drive == "W:" { "V:" } else { "W:" };
        let fake_data = if real_drive == "Q:" || fake_win == "Q:" { "P:" } else { "Q:" };

        set_test_system_drive(Some(fake_win));
        let mut legacy_guids = std::collections::HashMap::new();
        legacy_guids.insert(fake_win.to_string(), "{NEW-WIN-DISK}".to_string());
        legacy_guids.insert(real_drive.clone(), "{OLD-WIN-DISK}".to_string());
        set_test_volume_guids(Some(legacy_guids));

        let missing_on_win = format!("{}\\{}", fake_win, rel);
        assert!(
            !std::path::Path::new(&missing_on_win).exists(),
            "test precondition: {} must not exist",
            missing_on_win
        );
        assert_eq!(
            heal_drive_letter(&missing_on_win, None),
            None,
            "legacy no-GUID heal must never follow a missing Windows-drive folder to {}",
            real_drive
        );

        // Contrast: same missing relative path on a DATA drive (not SystemDrive) still legacy-heals.
        let missing_on_data = format!("{}\\{}", fake_data, rel);
        assert_eq!(
            heal_drive_letter(&missing_on_data, None).as_deref(),
            Some(legacy_real_str.as_str()),
            "legacy no-GUID heal must still work for non-system data drives"
        );
    }
}
