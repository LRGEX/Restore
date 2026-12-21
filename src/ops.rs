//! Shared core operations for LRGEX Restore.
//!
//! Single source of truth consumed by BOTH the Slint GUI (`src/gui.rs`) and the
//! terminal CLI (`src/cli.rs`). Never imports `slint` or `rfd` — all dialogs,
//! confirmations, and presentation live in the frontends.

// Some operations and typed report fields are consumed by the CLI frontend (Phase 2).
#![allow(dead_code)]

use serde::Serialize;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::config::{self, Config, Junction};
use crate::gamescan;
use crate::health;
use crate::pathutil;
use crate::sync;
use crate::synclog;

// ==================== ERRORS ====================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    NotFound {
        target: String,
        suggestions: Vec<String>,
    },
    Ambiguous {
        target: String,
        matches: Vec<String>,
    },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::NotFound { target, suggestions } => {
                write!(f, "Folder '{}' is not in your protected list.", target)?;
                if !suggestions.is_empty() {
                    write!(f, " Did you mean: {}?", suggestions.join(", "))?;
                }
                Ok(())
            }
            ResolveError::Ambiguous { target, matches } => {
                write!(
                    f,
                    "Multiple protected folders match '{}' — specify the full path:\n  {}",
                    target,
                    matches.join("\n  ")
                )
            }
        }
    }
}

// ==================== TYPED REPORTS (Serialize for --json) ====================

#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    pub home: String,
    pub initialized: bool,
    pub health_status: String,
    pub health_label: String,
    pub folder_count: usize,
    pub task_registered: bool,
    pub right_click_enabled: bool,
    pub sync_interval_minutes: i32,
    pub max_versions: i32,
    pub last_sync: Option<String>,
    pub last_ok: i32,
    pub last_fail: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct FolderInfo {
    pub name: String,
    pub path: String,
    pub auto_restore: bool,
    pub is_game: bool,
    pub created: String,
    pub source_exists: bool,
    pub has_backup: bool,
    pub backup_size_bytes: u64,
    pub backup_age_secs: Option<u64>,
    pub version_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct HealthCheckItem {
    pub name: String,
    pub path: String,
    pub has_backup: bool,
    pub size_bytes: u64,
    pub age_hours: Option<u64>,
    pub source_exists: bool,
    pub stale: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct HealthCheckReport {
    pub total: usize,
    pub backed_up: usize,
    pub sync_stale: bool,
    pub items: Vec<HealthCheckItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AddConfigOutcome {
    pub path: String,
    pub name: String,
    pub already_tracked: bool,
    pub auto_restore: bool,
    pub is_game: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AddFolderResult {
    pub path: String,
    pub name: String,
    pub already_tracked: bool,
    pub auto_restore: bool,
    pub synced: bool,
    pub sync_ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RemoveFolderResult {
    pub path: String,
    pub name: String,
    pub had_backup: bool,
    pub backup_deleted: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncPairResult {
    pub name: String,
    pub path: String,
    /// One of: `"ok"`, `"restored"`, `"skipped"`, `"failed"`.
    pub outcome: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncReport {
    pub results: Vec<SyncPairResult>,
    pub ok_count: usize,
    pub restored_count: usize,
    pub skipped_count: usize,
    pub fail_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreSkip {
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestorePairResult {
    pub name: String,
    pub path: String,
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreReport {
    pub aborted: bool,
    pub precheck_skipped: Vec<RestoreSkip>,
    pub results: Vec<RestorePairResult>,
    pub ok_count: usize,
    pub fail_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct VersionInfo {
    pub id: String,
    pub display: String,
    #[serde(skip_serializing)]
    pub path: PathBuf,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FoundSaveInfo {
    pub name: String,
    pub protect_path: String,
    pub found_path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RepairResult {
    pub old_path: String,
    pub new_path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigView {
    pub sync_interval_minutes: i32,
    pub max_versions: i32,
    pub excluded_names: Vec<String>,
    pub folder_count: usize,
    pub right_click_enabled: bool,
}

#[derive(Debug, Clone)]
pub struct InitOptions {
    pub direct: bool,
    pub register_schedule: bool,
    pub enable_right_click: bool,
    pub copy_exe: bool,
    /// Write HKCU registry `HomePath`, Task Scheduler task, and Explorer context menu.
    /// Set to `false` in unit/integration tests so host OS state is never modified.
    pub write_system_hooks: bool,
}

impl Default for InitOptions {
    fn default() -> Self {
        Self {
            direct: false,
            register_schedule: true,
            enable_right_click: true,
            copy_exe: true,
            write_system_hooks: true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct InitResult {
    pub home: String,
    pub reconnected: bool,
    pub existing_folders: usize,
    pub schedule_registered: bool,
    pub right_click_enabled: bool,
}

// ==================== PATH & TARGET HELPERS ====================

/// Lexically normalize `.` and `..` components without calling `canonicalize()`
/// (which requires existence and resolves symlinks).
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::Prefix(_)) | Some(Component::RootDir)
                ) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve a user-supplied path (supporting `.`, `..`, relative paths, and
/// `%ENV%` / `%KNOWNFOLDER:...%` tokens) to a clean absolute path string.
pub fn normalize_user_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches('"');
    let expanded = pathutil::expand(trimmed);
    let p = Path::new(&expanded);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(p)
    };
    let normalized = lexical_normalize(&abs);
    let s = normalized.to_string_lossy();
    // Preserve drive roots like "C:\", strip redundant trailing slashes elsewhere
    if s.len() > 3 && (s.ends_with('\\') || s.ends_with('/')) {
        PathBuf::from(s.trim_end_matches(['\\', '/']))
    } else {
        normalized
    }
}

pub fn leaf_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string())
}

/// Shared target resolver for commands accepting `<target>` (`sync`, `restore`,
/// `remove`, `versions`, `repair`, `config set auto-restore`).
///
/// Resolution order:
/// 1. Exact or normalized path match (`config::same_path`).
/// 2. If `target` looks like a relative path (`.`, `..`, or contains `/` / `\`),
///    resolve against `current_dir()` and match via `config::same_path`.
/// 3. Exact case-insensitive folder leaf name match.
///    - 1 match  -> `Ok(idx)`
///    - >1 match -> `Err(Ambiguous)` listing all full paths
///    - 0 match  -> `Err(NotFound)` with fuzzy suggestions (never guesses blindly)
pub fn resolve_folder(cfg: &Config, target: &str) -> Result<usize, ResolveError> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(ResolveError::NotFound {
            target: target.to_string(),
            suggestions: vec![],
        });
    }

    // 1. Direct exact/normalized path match (also handles contracted %TOKEN%\...)
    if let Some(idx) = cfg
        .junctions
        .iter()
        .position(|j| config::same_path(&j.source_path, trimmed))
    {
        return Ok(idx);
    }

    // 2. Relative path match (., .., .\foo, subdir/bar)
    let looks_relative = trimmed == "."
        || trimmed == ".."
        || trimmed.contains('\\')
        || trimmed.contains('/');
    if looks_relative {
        let abs = normalize_user_path(trimmed);
        let abs_str = abs.to_string_lossy();
        if let Some(idx) = cfg
            .junctions
            .iter()
            .position(|j| config::same_path(&j.source_path, &abs_str))
        {
            return Ok(idx);
        }
    }

    // 3. Case-insensitive leaf name match
    let target_lower = trimmed.to_lowercase();
    let leaf_matches: Vec<usize> = cfg
        .junctions
        .iter()
        .enumerate()
        .filter(|(_, j)| leaf_name(&j.source_path).to_lowercase() == target_lower)
        .map(|(i, _)| i)
        .collect();

    match leaf_matches.len() {
        1 => Ok(leaf_matches[0]),
        n if n > 1 => Err(ResolveError::Ambiguous {
            target: target.to_string(),
            matches: leaf_matches
                .into_iter()
                .map(|i| cfg.junctions[i].source_path.clone())
                .collect(),
        }),
        _ => {
            // Collect helpful substring/prefix suggestions without guessing
            let mut suggestions: Vec<String> = cfg
                .junctions
                .iter()
                .map(|j| leaf_name(&j.source_path))
                .filter(|name| {
                    let nl = name.to_lowercase();
                    nl.contains(&target_lower) || target_lower.contains(&nl)
                })
                .collect();
            suggestions.sort();
            suggestions.dedup();
            suggestions.truncate(5);
            Err(ResolveError::NotFound {
                target: target.to_string(),
                suggestions,
            })
        }
    }
}

// ==================== STATUS & LIST ====================

pub fn status() -> StatusReport {
    let home_path = config::script_dir();
    let initialized = config::is_home();
    let cfg = config::load_config();
    let h = health::get_health();
    let task_registered = health::task_exists();
    let right_click_enabled = is_rightclick_enabled();

    let (last_sync, last_ok, last_fail) = std::fs::read_to_string(health::status_path())
        .ok()
        .and_then(|data| serde_json::from_str::<health::SyncStatus>(&data).ok())
        .map(|s| (Some(s.last_sync), s.ok, s.fail))
        .unwrap_or((None, 0, 0));

    StatusReport {
        home: home_path.to_string_lossy().to_string(),
        initialized,
        health_status: h.status,
        health_label: h.label,
        folder_count: cfg.junctions.len(),
        task_registered,
        right_click_enabled,
        sync_interval_minutes: cfg.sync_interval_minutes,
        max_versions: cfg.max_versions,
        last_sync,
        last_ok,
        last_fail,
    }
}

/// Fast folder list for GUI UI-thread refresh: reads config + caches newly
/// detected `is_game = true` flags WITHOUT hitting OneDrive for backup `stat`
/// or `_versions` `read_dir` calls.
pub fn list_folders_basic() -> Vec<FolderInfo> {
    let mut cfg = config::load_config();
    let mut cfg_changed = false;

    let out: Vec<FolderInfo> = cfg
        .junctions
        .iter_mut()
        .map(|j| {
            let is_game = if j.is_game {
                true
            } else {
                let detected =
                    gamescan::is_game_path(&j.source_path) || sync::is_game_folder(&j.source_path);
                if detected {
                    j.is_game = true;
                    cfg_changed = true;
                }
                detected
            };
            FolderInfo {
                name: leaf_name(&j.source_path),
                path: j.source_path.clone(),
                auto_restore: j.auto_restore,
                is_game,
                created: j.created.clone(),
                source_exists: false,
                has_backup: false,
                backup_size_bytes: 0,
                backup_age_secs: None,
                version_count: 0,
            }
        })
        .collect();

    if cfg_changed {
        let _ = config::save_config(&cfg);
    }
    out
}

/// List all protected folders with full live metadata (exists, backup size/age,
/// version count). Used by CLI `list` (and any caller needing backup details).
pub fn list_folders() -> Vec<FolderInfo> {
    let mut out = list_folders_basic();
    for f in &mut out {
        f.source_exists = Path::new(&f.path).exists();
        let backup_file = config::backup_file_for(&f.path);
        if let Ok(meta) = std::fs::metadata(&backup_file) {
            f.has_backup = true;
            f.backup_size_bytes = meta.len();
            f.backup_age_secs = meta
                .modified()
                .ok()
                .and_then(|t| t.elapsed().ok())
                .map(|d| d.as_secs());
        }
        f.version_count = count_versions_for_path(&f.path);
    }
    out
}

pub fn health_check() -> HealthCheckReport {
    let cfg = config::load_config();
    let total = cfg.junctions.len();
    let sync_age_hours: i32 = std::fs::metadata(health::status_path())
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.elapsed().ok())
        .map(|e| (e.as_secs() / 3600) as i32)
        .unwrap_or(999);
    let sync_stale = sync_age_hours > (cfg.sync_interval_minutes / 60) * 2;

    let mut items = Vec::with_capacity(total);
    let mut backed_up = 0usize;
    for j in &cfg.junctions {
        let name = leaf_name(&j.source_path);
        let backup = config::backup_file_for(&j.source_path);
        let source_exists = Path::new(&j.source_path).exists();
        if let Ok(meta) = std::fs::metadata(&backup) {
            backed_up += 1;
            let age_hours = meta
                .modified()
                .ok()
                .and_then(|t| t.elapsed().ok())
                .map(|e| e.as_secs() / 3600);
            items.push(HealthCheckItem {
                name,
                path: j.source_path.clone(),
                has_backup: true,
                size_bytes: meta.len(),
                age_hours,
                source_exists,
                stale: sync_stale,
            });
        } else {
            items.push(HealthCheckItem {
                name,
                path: j.source_path.clone(),
                has_backup: false,
                size_bytes: 0,
                age_hours: None,
                source_exists,
                stale: false,
            });
        }
    }

    HealthCheckReport {
        total,
        backed_up,
        sync_stale,
        items,
    }
}

// ==================== ADD / REMOVE / TOGGLE ====================

/// Add a folder to `junction-config.json` (deduped via `config::same_path`).
/// Does NOT run compression — callers can invoke `sync::sync_pair_to_cloud`
/// synchronously or on a GUI worker thread.
pub fn add_folder_config(
    raw_path: &str,
    auto_restore: bool,
    is_game: bool,
) -> Result<AddConfigOutcome, String> {
    let norm = normalize_user_path(raw_path);
    let path_str = norm.to_string_lossy().to_string();
    if path_str.is_empty() || !norm.exists() {
        return Err(format!("Folder does not exist: {}", raw_path));
    }
    if !norm.is_dir() {
        return Err(format!("Path is not a directory: {}", path_str));
    }

    let name = leaf_name(&path_str);
    let mut cfg = config::load_config();
    if let Some(existing) = cfg
        .junctions
        .iter()
        .find(|j| config::same_path(&j.source_path, &path_str))
    {
        return Ok(AddConfigOutcome {
            path: existing.source_path.clone(),
            name,
            already_tracked: true,
            auto_restore: existing.auto_restore,
            is_game: existing.is_game,
        });
    }

    cfg.junctions.push(Junction {
        source_path: path_str.clone(),
        auto_restore,
        created: synclog::timestamp(),
        is_game,
        volume_id: None,
    });
    if !config::save_config(&cfg) {
        return Err(
            "Could not save the config (disk full or OneDrive lock?) — the folder was NOT added."
                .into(),
        );
    }

    Ok(AddConfigOutcome {
        path: path_str,
        name,
        already_tracked: false,
        auto_restore,
        is_game,
    })
}

/// Add a folder to config and optionally compress it immediately.
pub fn add_folder(
    raw_path: &str,
    auto_restore: bool,
    is_game: bool,
    sync_now: bool,
) -> Result<AddFolderResult, String> {
    let outcome = add_folder_config(raw_path, auto_restore, is_game)?;
    if !sync_now {
        let msg = if outcome.already_tracked {
            format!("'{}' is already protected.", outcome.name)
        } else {
            format!("Added '{}' (initial sync skipped).", outcome.name)
        };
        return Ok(AddFolderResult {
            path: outcome.path,
            name: outcome.name,
            already_tracked: outcome.already_tracked,
            auto_restore: outcome.auto_restore,
            synced: false,
            sync_ok: true,
            message: msg,
        });
    }

    let cfg = config::load_config();
    synclog::write_progress(&format!("Compressing {}...", outcome.name));
    let (ok, msg) =
        sync::sync_pair_to_cloud(&outcome.path, &cfg.excluded_names, cfg.max_versions, true);
    synclog::write_progress("");
    if ok {
        health::write_status(1, 0, 0, &[]);
    }

    Ok(AddFolderResult {
        path: outcome.path,
        name: outcome.name,
        already_tracked: outcome.already_tracked,
        auto_restore: outcome.auto_restore,
        synced: true,
        sync_ok: ok,
        message: msg,
    })
}

/// Remove a folder from `junction-config.json` only (leaves backup files intact).
/// Returns `(resolved_source_path, leaf_name, has_backup_files)`.
pub fn remove_folder_from_config(target: &str) -> Result<(String, String, bool), String> {
    let mut cfg = config::load_config();
    let idx = resolve_folder(&cfg, target).map_err(|e| e.to_string())?;
    let source_path = cfg.junctions[idx].source_path.clone();
    let name = leaf_name(&source_path);
    cfg.junctions.remove(idx);
    if !config::save_config(&cfg) {
        return Err("Could not save the config — the folder may still be in the list.".into());
    }
    let backup_dir = config::backup_dir_for(&source_path);
    let versions_dir = config::trash_path_for(&source_path);
    let has_backup = !name.is_empty() && (backup_dir.exists() || versions_dir.exists());
    Ok((source_path, name, has_backup))
}

/// Delete backup and snapshot directories for `source_path` under the global
/// mutation lock (`acquire_pair_lock`). Returns `Ok(true)` if deleted,
/// `Err(...)` if the lock timed out while a sync is running.
pub fn delete_folder_backup(source_path: &str, timeout_ms: u32) -> Result<bool, String> {
    let backup_dir = config::backup_dir_for(source_path);
    let versions_dir = config::trash_path_for(source_path);
    if !backup_dir.exists() && !versions_dir.exists() {
        return Ok(false);
    }
    match sync::acquire_pair_lock(timeout_ms) {
        Some(_lock) => {
            if backup_dir.exists() {
                let _ = std::fs::remove_dir_all(&backup_dir);
            }
            if versions_dir.exists() {
                let _ = std::fs::remove_dir_all(&versions_dir);
            }
            Ok(true)
        }
        None => Err(
            "A sync is running — the backup files could not be deleted now. Try again when the sync finishes."
                .into(),
        ),
    }
}

pub fn remove_folder(target: &str, delete_backup: bool) -> Result<RemoveFolderResult, String> {
    let (source_path, name, had_backup) = remove_folder_from_config(target)?;
    let (backup_deleted, message) = if delete_backup && had_backup {
        match delete_folder_backup(&source_path, 10_000) {
            Ok(deleted) => (
                deleted,
                format!("'{}' and its backup fully removed.", name),
            ),
            Err(e) => return Err(e),
        }
    } else if had_backup {
        (
            false,
            format!("'{}' removed from sync list (backup files kept).", name),
        )
    } else {
        (false, format!("'{}' removed from sync list.", name))
    };

    Ok(RemoveFolderResult {
        path: source_path,
        name,
        had_backup,
        backup_deleted,
        message,
    })
}

pub fn set_auto_restore(target: &str, enabled: bool) -> Result<(String, bool), String> {
    let mut cfg = config::load_config();
    let idx = resolve_folder(&cfg, target).map_err(|e| e.to_string())?;
    cfg.junctions[idx].auto_restore = enabled;
    let source_path = cfg.junctions[idx].source_path.clone();
    if !config::save_config(&cfg) {
        return Err("Could not save the config — change NOT saved.".into());
    }
    Ok((source_path, enabled))
}

pub fn toggle_auto_restore(target: &str) -> Result<(String, bool), String> {
    let mut cfg = config::load_config();
    let idx = resolve_folder(&cfg, target).map_err(|e| e.to_string())?;
    let next = !cfg.junctions[idx].auto_restore;
    cfg.junctions[idx].auto_restore = next;
    let source_path = cfg.junctions[idx].source_path.clone();
    if !config::save_config(&cfg) {
        return Err("Could not save the config — change NOT saved.".into());
    }
    Ok((source_path, next))
}

// ==================== SYNC & RESTORE ====================

pub fn sync_one(target: &str, force: bool) -> Result<SyncPairResult, String> {
    let cfg = config::load_config();
    let idx = resolve_folder(&cfg, target).map_err(|e| e.to_string())?;
    let source = cfg.junctions[idx].source_path.clone();
    let name = leaf_name(&source);

    synclog::write_progress(&format!("Compressing {}...", name));
    let (ok, msg) = sync::sync_pair_to_cloud(&source, &cfg.excluded_names, cfg.max_versions, force);
    synclog::write_progress("");

    if ok {
        health::write_status(1, 0, 0, &[]);
        Ok(SyncPairResult {
            name,
            path: source,
            outcome: "ok".into(),
            message: msg,
        })
    } else if msg.contains("another LRGEX operation") {
        Ok(SyncPairResult {
            name,
            path: source,
            outcome: "skipped".into(),
            message: msg,
        })
    } else {
        Ok(SyncPairResult {
            name,
            path: source,
            outcome: "failed".into(),
            message: msg,
        })
    }
}

/// Sync all configured pairs — identical logic to scheduled `-sync`, with
/// optional `force` override and structured `SyncReport` output.
pub fn sync_all(force: bool) -> SyncReport {
    let cfg = config::load_config();
    let mut results: Vec<SyncPairResult> = Vec::with_capacity(cfg.junctions.len());
    let mut ok = 0i32;
    let mut fail = 0i32;
    let mut restored = 0i32;
    let mut lock_skipped = 0i32;
    let mut restored_names: Vec<String> = vec![];

    synclog::write("------------------------------------------------------------");
    synclog::write(&format!(
        "Sync cycle — {}",
        crate::crashlog::version_stamp()
    ));
    synclog::write_progress("");

    for j in &cfg.junctions {
        let leaf = leaf_name(&j.source_path);
        // M-5: re-validate against the LIVE config each iteration so a
        // mid-cycle Remove never resurrects a deleted backup.
        let live = config::load_config();
        if !live
            .junctions
            .iter()
            .any(|lj| config::same_path(&lj.source_path, &j.source_path))
        {
            synclog::write(&format!(
                "  [SKIP] {}  -  removed from config mid-cycle",
                leaf
            ));
            results.push(SyncPairResult {
                name: leaf,
                path: j.source_path.clone(),
                outcome: "skipped".into(),
                message: "removed from config mid-cycle".into(),
            });
            continue;
        }

        let missing = !Path::new(&j.source_path).exists() || sync::is_dir_empty(&j.source_path);
        if missing && j.auto_restore {
            let (success, reason) = sync::restore_pair_from_cloud(&j.source_path);
            if success {
                restored += 1;
                restored_names.push(leaf.clone());
                synclog::write(&format!("  [RESTORE] {}  -  was missing, restored", leaf));
                sync::set_migration_pending();
                let mig = sync::migrate_save_ids(Path::new(&j.source_path));
                for m in &mig {
                    synclog::write(&format!("  [MIGRATE] {}", m));
                }
                results.push(SyncPairResult {
                    name: leaf,
                    path: j.source_path.clone(),
                    outcome: "restored".into(),
                    message: "was missing, restored from backup".into(),
                });
            } else if reason.contains("another LRGEX operation") {
                lock_skipped += 1;
                synclog::write(&format!(
                    "  [SKIP] {}  -  concurrent operation holds the lock",
                    leaf
                ));
                results.push(SyncPairResult {
                    name: leaf,
                    path: j.source_path.clone(),
                    outcome: "skipped".into(),
                    message: reason,
                });
            } else {
                fail += 1;
                synclog::write(&format!("  [FAIL] {}  -  restore failed", leaf));
                results.push(SyncPairResult {
                    name: leaf,
                    path: j.source_path.clone(),
                    outcome: "failed".into(),
                    message: reason,
                });
            }
        } else {
            synclog::write_progress(&format!("Compressing {}...", leaf));
            let (success, reason) = sync::sync_pair_to_cloud(
                &j.source_path,
                &cfg.excluded_names,
                cfg.max_versions,
                force,
            );
            synclog::write_progress("");
            if success {
                ok += 1;
                synclog::write(&format!("  [ OK ] {}", leaf));
                if sync::migration_pending() {
                    let mig = sync::migrate_save_ids(Path::new(&j.source_path));
                    for m in &mig {
                        synclog::write(&format!("  [MIGRATE] {}", m));
                    }
                }
                results.push(SyncPairResult {
                    name: leaf,
                    path: j.source_path.clone(),
                    outcome: "ok".into(),
                    message: reason,
                });
            } else if reason.contains("another LRGEX operation") {
                lock_skipped += 1;
                synclog::write(&format!(
                    "  [SKIP] {}  -  concurrent operation holds the lock",
                    leaf
                ));
                results.push(SyncPairResult {
                    name: leaf,
                    path: j.source_path.clone(),
                    outcome: "skipped".into(),
                    message: reason,
                });
            } else {
                fail += 1;
                synclog::write(&format!("  [FAIL] {}  -  {}", leaf, reason));
                results.push(SyncPairResult {
                    name: leaf,
                    path: j.source_path.clone(),
                    outcome: "failed".into(),
                    message: reason,
                });
            }
        }
    }

    if ok + restored + fail == 0 && lock_skipped > 0 {
        synclog::write(&format!(
            "Done: all {} skipped (lock held) — previous status kept.",
            lock_skipped
        ));
    } else {
        synclog::write(&format!(
            "Done: {} compressed, {} restored, {} failed.",
            ok, restored, fail
        ));
        health::write_status(ok + restored, fail, restored, &restored_names);
        if ok + restored + fail > 0 {
            config::write_last_sync_marker();
        }
    }

    let skipped_count = results.iter().filter(|r| r.outcome == "skipped").count();
    SyncReport {
        results,
        ok_count: ok as usize,
        restored_count: restored as usize,
        skipped_count,
        fail_count: fail as usize,
    }
}

pub fn sync(target: Option<&str>, force: bool) -> Result<SyncReport, String> {
    match target {
        Some(t) => {
            let r = sync_one(t, force)?;
            let ok_count = usize::from(r.outcome == "ok");
            let restored_count = usize::from(r.outcome == "restored");
            let skipped_count = usize::from(r.outcome == "skipped");
            let fail_count = usize::from(r.outcome == "failed");
            Ok(SyncReport {
                results: vec![r],
                ok_count,
                restored_count,
                skipped_count,
                fail_count,
            })
        }
        None => Ok(sync_all(force)),
    }
}

/// Resolve the list of paths that a `restore` request targets.
pub fn resolve_restore_targets(target: Option<&str>, all: bool) -> Result<Vec<String>, String> {
    let cfg = config::load_config();
    if cfg.junctions.is_empty() {
        return Err("No protected folders configured.".into());
    }
    if all {
        Ok(cfg.junctions.into_iter().map(|j| j.source_path).collect())
    } else if let Some(t) = target {
        let idx = resolve_folder(&cfg, t).map_err(|e| e.to_string())?;
        Ok(vec![cfg.junctions[idx].source_path.clone()])
    } else {
        Err("Specify a folder target or pass --all to restore every folder.".into())
    }
}

/// True if any target folder currently exists and contains files (so CLI can
/// warn & require confirmation / `--yes` before overwriting).
pub fn any_destination_non_empty(targets: &[String]) -> bool {
    targets
        .iter()
        .any(|p| Path::new(p).exists() && !sync::is_dir_empty(p))
}

/// Restore a list of resolved folder paths with pre-check, logging, and
/// post-restore migration marker. Invokes `on_each(index, total, leaf)` before
/// each folder so GUI/CLI can show progress.
pub fn restore_targets_with_progress<F>(targets: &[String], mut on_each: F) -> RestoreReport
where
    F: FnMut(usize, usize, &str),
{
    if targets.is_empty() {
        return RestoreReport {
            aborted: false,
            precheck_skipped: vec![],
            results: vec![],
            ok_count: 0,
            fail_count: 0,
        };
    }

    let failures = sync::pre_check_restore(targets);
    let precheck_skipped: Vec<RestoreSkip> = failures
        .iter()
        .map(|(n, r)| RestoreSkip {
            name: n.clone(),
            reason: r.clone(),
        })
        .collect();

    if failures.len() >= targets.len() {
        return RestoreReport {
            aborted: true,
            precheck_skipped,
            results: vec![],
            ok_count: 0,
            fail_count: 0,
        };
    }

    let runnable: Vec<String> = if failures.is_empty() {
        targets.to_vec()
    } else {
        targets
            .iter()
            .filter(|path| {
                let leaf = leaf_name(path);
                !failures.iter().any(|(n, _)| n == &leaf)
            })
            .cloned()
            .collect()
    };

    let total = runnable.len();
    let mut results = Vec::with_capacity(total);
    let mut ok_count = 0usize;
    let mut fail_count = 0usize;

    for (i, source) in runnable.iter().enumerate() {
        let leaf = leaf_name(source);
        on_each(i, total, &leaf);
        let (ok, reason) = sync::restore_pair_from_cloud(source);
        synclog::write(&format!(
            "  [RESTORE] {} — {} — {}",
            if ok { "OK" } else { "FAIL" },
            leaf,
            reason
        ));
        if ok {
            ok_count += 1;
        } else {
            fail_count += 1;
        }
        results.push(RestorePairResult {
            name: leaf,
            path: source.clone(),
            ok,
            message: reason,
        });
    }

    if ok_count > 0 {
        sync::set_migration_pending();
    }

    RestoreReport {
        aborted: false,
        precheck_skipped,
        results,
        ok_count,
        fail_count,
    }
}

pub fn restore(target: Option<&str>, all: bool) -> Result<RestoreReport, String> {
    let targets = resolve_restore_targets(target, all)?;
    Ok(restore_targets_with_progress(&targets, |_, _, _| {}))
}

// ==================== VERSIONS ====================

fn count_versions_for_path(source_path: &str) -> usize {
    let versions_folder = config::trash_path_for(source_path);
    std::fs::read_dir(&versions_folder)
        .ok()
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    sync::is_snapshot_name(&name) && e.path().is_dir()
                })
                .count()
        })
        .unwrap_or(0)
}

fn dir_size_shallow(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .ok()
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| e.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

pub fn list_versions_for_source(source: &str) -> Vec<VersionInfo> {
    let versions_folder = config::trash_path_for(source);
    let mut snapshots: Vec<VersionInfo> = vec![];
    if let Ok(entries) = std::fs::read_dir(&versions_folder) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if sync::is_snapshot_name(&name) && entry.path().is_dir() {
                let display = format!(
                    "{}-{}-{} {}:{}:{}",
                    &name[0..4],
                    &name[4..6],
                    &name[6..8],
                    &name[9..11],
                    &name[11..13],
                    &name[13..15]
                );
                let size_bytes = dir_size_shallow(&entry.path());
                snapshots.push(VersionInfo {
                    id: name,
                    display,
                    path: entry.path(),
                    size_bytes,
                });
            }
        }
    }
    snapshots.sort_by(|a, b| b.id.cmp(&a.id)); // newest first
    snapshots
}

pub fn list_versions(target: &str) -> Result<(String, Vec<VersionInfo>), String> {
    let cfg = config::load_config();
    let idx = resolve_folder(&cfg, target).map_err(|e| e.to_string())?;
    let source = cfg.junctions[idx].source_path.clone();
    let versions = list_versions_for_source(&source);
    Ok((source, versions))
}

pub fn restore_version(target: &str, version_id: &str) -> Result<String, String> {
    let (source, versions) = list_versions(target)?;
    if versions.is_empty() {
        return Err(format!("No versions saved for '{}' yet.", leaf_name(&source)));
    }
    let needle = version_id.trim();
    let snap = versions
        .iter()
        .find(|v| v.id == needle || v.display == needle)
        .ok_or_else(|| {
            let available: Vec<&str> = versions.iter().map(|v| v.id.as_str()).collect();
            format!(
                "Version '{}' not found for '{}'. Available: {}",
                version_id,
                leaf_name(&source),
                available.join(", ")
            )
        })?;
    let (ok, msg) = sync::restore_snapshot(&snap.path, &source);
    if ok {
        Ok(format!(
            "Restored '{}' from snapshot {} ({}).",
            leaf_name(&source),
            snap.id,
            snap.display
        ))
    } else {
        Err(if msg.is_empty() {
            "Snapshot restore failed.".into()
        } else {
            msg
        })
    }
}

// ==================== SCAN & REPAIR ====================

pub fn scan_games() -> Vec<FoundSaveInfo> {
    let existing: Vec<String> = config::load_config()
        .junctions
        .iter()
        .map(|j| j.source_path.clone())
        .collect();
    gamescan::find_game_saves(&existing)
        .into_iter()
        .map(|f| FoundSaveInfo {
            name: f
                .protect
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            protect_path: f.protect.to_string_lossy().to_string(),
            found_path: f.found.to_string_lossy().to_string(),
            reason: f.reason,
        })
        .collect()
}

pub fn repair_folder(target: &str, new_raw_path: &str) -> Result<RepairResult, String> {
    let new_norm = normalize_user_path(new_raw_path);
    if !new_norm.is_dir() {
        return Err(format!("New folder path does not exist: {}", new_raw_path));
    }
    let new_path = new_norm.to_string_lossy().to_string();

    let mut cfg = config::load_config();
    let idx = resolve_folder(&cfg, target).map_err(|e| e.to_string())?;
    let old_path = cfg.junctions[idx].source_path.clone();

    if config::same_path(&old_path, &new_path) {
        return Ok(RepairResult { old_path, new_path });
    }
    if cfg
        .junctions
        .iter()
        .enumerate()
        .any(|(i, j)| i != idx && config::same_path(&j.source_path, &new_path))
    {
        return Err(format!("'{}' is already in your protected list.", new_path));
    }

    // Serialize against any active backup/restore before renaming the backup folder.
    let _pair_lock = sync::acquire_pair_lock(10_000).ok_or_else(|| {
        "A sync is running — cannot repair folder while backup is active. Try again in a moment."
            .to_string()
    })?;
    synclog::write(&format!("  [REPAIR] {} -> {}", old_path, new_path));
    config::rekey_backup(&old_path, &new_path);
    cfg.junctions[idx].source_path = new_path.clone();
    cfg.junctions[idx].volume_id = None; // save_config will re-populate fresh volume GUID
    if !config::save_config(&cfg) {
        return Err("Could not save the config — repair NOT saved.".into());
    }

    Ok(RepairResult { old_path, new_path })
}

// ==================== LOG & CONFIG ====================

pub fn read_log(tail_lines: usize) -> Vec<String> {
    let n = tail_lines.max(1);
    match std::fs::read_to_string(synclog::log_path()) {
        Ok(data) => {
            let lines: Vec<String> = data.lines().map(|l| l.to_string()).collect();
            let start = lines.len().saturating_sub(n);
            lines[start..].to_vec()
        }
        Err(_) => vec![],
    }
}

pub fn get_config() -> ConfigView {
    let cfg = config::load_config();
    ConfigView {
        sync_interval_minutes: cfg.sync_interval_minutes,
        max_versions: cfg.max_versions,
        excluded_names: cfg.excluded_names,
        folder_count: cfg.junctions.len(),
        right_click_enabled: is_rightclick_enabled(),
    }
}

/// Update sync interval (1..=44640 minutes, matching Task Scheduler's 31-day cap).
/// Returns `(minutes, task_registered)`.
pub fn set_interval(minutes: i32, register_task: bool) -> Result<(i32, bool), String> {
    if !(1..=44640).contains(&minutes) {
        return Err("Interval must be between 1 and 44640 minutes (31 days max).".into());
    }
    let mut cfg = config::load_config();
    cfg.sync_interval_minutes = minutes;
    if !config::save_config(&cfg) {
        return Err(
            "Config could not be saved (disk full or OneDrive lock?) — interval NOT changed.".into(),
        );
    }
    let registered = if register_task {
        sync::register_sync_task(minutes)
    } else {
        true
    };
    Ok((minutes, registered))
}

pub fn set_max_versions(n: i32) -> Result<i32, String> {
    if n < 1 {
        return Err("Max versions must be 1 or more.".into());
    }
    let mut cfg = config::load_config();
    cfg.max_versions = n;
    if !config::save_config(&cfg) {
        return Err("Config could not be saved — max versions NOT changed.".into());
    }
    Ok(n)
}

pub fn set_exclusions(names: Vec<String>) -> Result<Vec<String>, String> {
    let cleaned: Vec<String> = names
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let mut cfg = config::load_config();
    cfg.excluded_names = cleaned.clone();
    if !config::save_config(&cfg) {
        return Err("Config could not be saved — exclusions NOT changed.".into());
    }
    Ok(cleaned)
}

pub fn export_config(out_path: &Path) -> Result<usize, String> {
    let mut cfg = config::load_config();
    let count = cfg.junctions.len();
    for j in &mut cfg.junctions {
        j.source_path = pathutil::contract(&j.source_path);
    }
    let data = serde_json::to_string_pretty(&cfg)
        .map_err(|e| format!("Failed to serialize configuration: {}", e))?;
    config::write_atomic(out_path, &data, false)
        .map_err(|e| format!("Failed to write '{}': {}", out_path.display(), e))?;
    Ok(count)
}

pub fn import_config(in_path: &Path) -> Result<usize, String> {
    let raw = std::fs::read_to_string(in_path)
        .map_err(|e| format!("Could not read '{}': {}", in_path.display(), e))?;
    let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let cfg: Config = serde_json::from_str(clean)
        .map_err(|_| "Could not read configuration file. Invalid format.".to_string())?;
    let count = cfg.junctions.len();
    if !config::save_config(&cfg) {
        return Err(
            "Import parsed but could not be saved (disk full or OneDrive lock?) — NOTHING changed."
                .into(),
        );
    }
    Ok(count)
}

// ==================== RIGHT-CLICK & INIT HOME ====================

pub fn is_rightclick_enabled() -> bool {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Classes\Directory\shell\LRGEXRestore")
        .is_ok()
}

pub fn set_rightclick_enabled(enable: bool, exe_override: Option<&Path>) -> bool {
    let sep = std::path::MAIN_SEPARATOR;
    let shell_path = format!("Software{}Classes{}Directory{}shell", sep, sep, sep);
    let shell = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .create_subkey(&shell_path)
        .map(|(k, _)| k);
    if enable {
        if let Ok(shell) = shell {
            if let Ok((key, _)) = shell.create_subkey("LRGEXRestore") {
                let _ = key.set_value("", &"Add to LRGEX Restore");
                let exe = exe_override
                    .map(|p| p.to_string_lossy().to_string())
                    .or_else(|| {
                        std::env::current_exe()
                            .ok()
                            .map(|p| p.to_string_lossy().to_string())
                    })
                    .unwrap_or_default();
                if !exe.is_empty() {
                    let _ = key.set_value("Icon", &exe);
                }
                if let Ok((cmd, _)) = key.create_subkey("command") {
                    let cmd_str = format!("\"{}\" -link \"%V\"", exe);
                    let _ = cmd.set_value("", &cmd_str);
                }
            }
        }
    } else if let Ok(shell) = shell {
        let _ = shell.delete_subkey_all("LRGEXRestore");
    }
    is_rightclick_enabled()
}

/// Detect whether `picked` (or `picked\LRGEX-Restore`) already holds an
/// existing LRGEX Restore backup home (e.g. after a Windows reinstall).
pub fn detect_existing_home(picked: &Path) -> Option<PathBuf> {
    let direct_cfg = picked.join(".lrgex").join("junction-config.json");
    if direct_cfg.is_file() {
        return Some(picked.to_path_buf());
    }
    let sub = picked.join("LRGEX-Restore");
    let sub_cfg = sub.join(".lrgex").join("junction-config.json");
    if sub_cfg.is_file() {
        return Some(sub);
    }
    None
}

/// Initialize (or reconnect) a cloud backup home directory.
/// Used by CLI `init`; GUI `setup_home()` keeps its interactive dialogs + Desktop shortcut.
pub fn init_home(picked: &Path, opts: &InitOptions) -> Result<InitResult, String> {
    let norm_picked = normalize_user_path(&picked.to_string_lossy());
    if norm_picked.as_os_str().is_empty() {
        return Err("Destination folder path is empty.".into());
    }

    let (home, reconnected) = if let Some(existing) = detect_existing_home(&norm_picked) {
        (existing, true)
    } else if opts.direct {
        (norm_picked, false)
    } else {
        (norm_picked.join("LRGEX-Restore"), false)
    };

    std::fs::create_dir_all(&home)
        .map_err(|e| format!("Could not create home directory '{}': {}", home.display(), e))?;
    let lrgex_dir = home.join(".lrgex");
    std::fs::create_dir_all(&lrgex_dir)
        .map_err(|e| format!("Could not create '{}': {}", lrgex_dir.display(), e))?;
    std::fs::write(lrgex_dir.join("home"), "LRGEX Restore Home")
        .map_err(|e| format!("Could not write home marker: {}", e))?;

    let dest_exe = home.join("LRGEXRestore.exe");
    if opts.copy_exe {
        if let Ok(cur_exe) = std::env::current_exe() {
            if !config::same_path(&cur_exe.to_string_lossy(), &dest_exe.to_string_lossy()) {
                let _ = std::fs::copy(&cur_exe, &dest_exe);
            }
        }
    }

    let cfg_path = lrgex_dir.join("junction-config.json");
    if !cfg_path.exists() {
        let data = serde_json::to_string_pretty(&Config::default())
            .map_err(|e| format!("Failed to serialize default config: {}", e))?;
        config::write_atomic(&cfg_path, &data, false)
            .map_err(|e| format!("Failed to write default config: {}", e))?;
    }

    // Update registry canonical home + OS hooks unless disabled (tests or LRGEX_RESTORE_HOME)
    let allow_hooks = opts.write_system_hooks && std::env::var_os("LRGEX_RESTORE_HOME").is_none();
    if allow_hooks {
        config::set_canonical_home(&home);
        config::set_home_override(Some(home.clone()));
    } else {
        #[cfg(test)]
        config::set_test_home_override(Some(home.clone()));
        #[cfg(not(test))]
        config::set_home_override(Some(home.clone()));
    }

    let cfg = config::load_config();
    let existing_folders = cfg.junctions.len();

    let schedule_registered = if opts.register_schedule && allow_hooks {
        sync::register_sync_task(cfg.sync_interval_minutes)
    } else {
        false
    };

    let right_click_enabled = if opts.enable_right_click && allow_hooks {
        let target_exe = if dest_exe.exists() {
            Some(dest_exe.as_path())
        } else {
            None
        };
        set_rightclick_enabled(true, target_exe)
    } else {
        false
    };

    Ok(InitResult {
        home: home.to_string_lossy().to_string(),
        reconnected,
        existing_folders,
        schedule_registered,
        right_click_enabled,
    })
}

// ==================== UNIT TESTS ====================

#[cfg(test)]
mod tests {
    use super::*;

    struct TempHome {
        root: PathBuf,
        home: PathBuf,
        sources: PathBuf,
    }

    impl TempHome {
        fn new(tag: &str) -> Self {
            let unique = format!(
                "lrgex_ops_test_{}_{}_{}",
                tag,
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            let root = std::env::temp_dir().join(unique);
            let _ = std::fs::remove_dir_all(&root);
            let home = root.join("home");
            let sources = root.join("sources");
            std::fs::create_dir_all(home.join(".lrgex")).expect("create temp home");
            std::fs::create_dir_all(&sources).expect("create temp sources");
            std::fs::write(home.join(".lrgex").join("home"), "test").expect("write home marker");
            config::set_test_home_override(Some(home.clone()));
            TempHome {
                root,
                home,
                sources,
            }
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            config::set_test_home_override(None);
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn make_cfg(paths: &[&str]) -> Config {
        Config {
            junctions: paths
                .iter()
                .map(|p| Junction {
                    source_path: (*p).to_string(),
                    auto_restore: true,
                    created: "2026-01-01 12:00:00 PM".into(),
                    is_game: false,
                    volume_id: None,
                })
                .collect(),
            ..Config::default()
        }
    }

    #[test]
    fn test_resolve_folder_exact_and_leaf_case_insensitive() {
        let cfg = make_cfg(&[
            r"C:\Games\Cyberpunk 2077",
            r"D:\Work\Projects",
        ]);
        assert_eq!(resolve_folder(&cfg, r"C:\Games\Cyberpunk 2077"), Ok(0));
        assert_eq!(resolve_folder(&cfg, r"c:\games\cyberpunk 2077\"), Ok(0));
        assert_eq!(resolve_folder(&cfg, "cyberpunk 2077"), Ok(0));
        assert_eq!(resolve_folder(&cfg, "PROJECTS"), Ok(1));
    }

    #[test]
    fn test_resolve_folder_ambiguous_leaf_errors_with_both_paths() {
        let cfg = make_cfg(&[
            r"C:\Games\GameA\Saves",
            r"D:\Games\GameB\Saves",
        ]);
        match resolve_folder(&cfg, "Saves") {
            Err(ResolveError::Ambiguous { matches, .. }) => {
                assert_eq!(matches.len(), 2);
                assert!(matches[0].contains("GameA"));
                assert!(matches[1].contains("GameB"));
            }
            other => panic!("expected Ambiguous, got {:?}", other),
        }
        // Full path disambiguates cleanly
        assert_eq!(resolve_folder(&cfg, r"D:\Games\GameB\Saves"), Ok(1));
    }

    #[test]
    fn test_resolve_folder_not_found_suggests_close_names() {
        let cfg = make_cfg(&[
            r"C:\Games\Cyberpunk 2077",
            r"D:\Games\EldenRing",
        ]);
        match resolve_folder(&cfg, "Cyber") {
            Err(ResolveError::NotFound { suggestions, .. }) => {
                assert_eq!(suggestions, vec!["Cyberpunk 2077".to_string()]);
            }
            other => panic!("expected NotFound with suggestion, got {:?}", other),
        }
    }

    #[test]
    fn test_lexical_normalize_resolves_dots() {
        let p = lexical_normalize(Path::new(r"C:\Games\Alpha\..\Beta\.\Saves"));
        assert_eq!(p, PathBuf::from(r"C:\Games\Beta\Saves"));
    }

    #[test]
    fn test_add_list_toggle_remove_config_roundtrip() {
        let th = TempHome::new("roundtrip");
        let src = th.sources.join("my_folder");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("save.dat"), b"hello").unwrap();

        // Add without syncing
        let added = add_folder(&src.to_string_lossy(), true, false, false).expect("add");
        assert!(!added.already_tracked);
        assert!(added.auto_restore);
        assert!(!added.synced);

        // Duplicate add is detected cleanly
        let dup = add_folder(&src.to_string_lossy(), false, false, false).expect("dup add");
        assert!(dup.already_tracked);
        assert_eq!(list_folders().len(), 1);

        // Toggle auto-restore by leaf name
        let (_, ar1) = toggle_auto_restore("my_folder").expect("toggle 1");
        assert!(!ar1);
        let (_, ar2) = set_auto_restore("my_folder", true).expect("set true");
        assert!(ar2);

        // Settings validation + roundtrip
        assert!(set_interval(0, false).is_err());
        assert!(set_interval(44641, false).is_err());
        assert_eq!(set_interval(60, false).unwrap(), (60, true));
        assert!(set_max_versions(0).is_err());
        assert_eq!(set_max_versions(5).unwrap(), 5);
        assert_eq!(
            set_exclusions(vec![" node_modules ".into(), "".into(), "tmp".into()]).unwrap(),
            vec!["node_modules".to_string(), "tmp".to_string()]
        );

        let view = get_config();
        assert_eq!(view.sync_interval_minutes, 60);
        assert_eq!(view.max_versions, 5);
        assert_eq!(view.excluded_names, vec!["node_modules", "tmp"]);
        assert_eq!(view.folder_count, 1);

        // Export & re-import roundtrip
        let exp = th.root.join("exported.json");
        assert_eq!(export_config(&exp).unwrap(), 1);
        assert_eq!(import_config(&exp).unwrap(), 1);

        // Remove by leaf name
        let rem = remove_folder("my_folder", false).expect("remove");
        assert_eq!(rem.name, "my_folder");
        assert_eq!(list_folders().len(), 0);
    }

    #[test]
    fn test_repair_folder_rekeys_backup_and_updates_config() {
        let th = TempHome::new("repair");
        let old_dir = th.sources.join("old_loc").join("MySaves");
        let new_dir = th.sources.join("new_loc").join("MySaves");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();
        std::fs::write(old_dir.join("slot1.sav"), b"save-data").unwrap();

        // Add & create a real backup archive under old_dir's key
        let res = add_folder(&old_dir.to_string_lossy(), true, false, true).expect("add+sync");
        assert!(res.sync_ok, "initial sync failed: {}", res.message);
        let old_backup = config::backup_file_for(&old_dir.to_string_lossy());
        assert!(old_backup.exists(), "old backup archive must exist");

        // Repair to new_dir
        let rep = repair_folder("MySaves", &new_dir.to_string_lossy()).expect("repair");
        assert!(config::same_path(&rep.new_path, &new_dir.to_string_lossy()));

        // Backup archive moved to new_dir's key
        let new_backup = config::backup_file_for(&new_dir.to_string_lossy());
        assert!(new_backup.exists(), "re-keyed backup archive must exist");
        assert!(!old_backup.exists(), "old backup archive should have moved");
    }

    #[test]
    fn test_detect_existing_home_direct_and_subfolder() {
        let th = TempHome::new("detect_home");
        let direct = th.root.join("cloud_direct");
        std::fs::create_dir_all(direct.join(".lrgex")).unwrap();
        std::fs::write(direct.join(".lrgex").join("junction-config.json"), "{}").unwrap();
        assert_eq!(detect_existing_home(&direct), Some(direct.clone()));

        let parent = th.root.join("cloud_parent");
        let sub = parent.join("LRGEX-Restore");
        std::fs::create_dir_all(sub.join(".lrgex")).unwrap();
        std::fs::write(sub.join(".lrgex").join("junction-config.json"), "{}").unwrap();
        assert_eq!(detect_existing_home(&parent), Some(sub));

        let empty = th.root.join("cloud_empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(detect_existing_home(&empty), None);
    }

    #[test]
    fn test_sync_restore_versions_and_log_roundtrip() {
        let th = TempHome::new("sync_restore");
        let src = th.sources.join("AlphaSaves");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("save1.bin"), b"version-1-data").unwrap();

        // Add & initial sync
        let added = add_folder(&src.to_string_lossy(), true, false, true).expect("add+sync");
        assert!(added.sync_ok, "initial sync failed: {}", added.message);

        // Modify file and sync again (creates a snapshot version in _versions)
        std::fs::write(src.join("save1.bin"), b"version-2-data-longer").unwrap();
        let rep = sync(Some("AlphaSaves"), true).expect("sync_one");
        assert_eq!(rep.ok_count, 1);
        assert_eq!(rep.fail_count, 0);

        // Versions list should have at least 1 snapshot
        let (_, versions) = list_versions("AlphaSaves").expect("list_versions");
        assert!(!versions.is_empty(), "expected at least 1 saved snapshot version");

        // Delete local file and restore latest backup (version-2)
        std::fs::remove_file(src.join("save1.bin")).unwrap();
        let rest = restore(Some("AlphaSaves"), false).expect("restore");
        assert!(!rest.aborted);
        assert_eq!(rest.ok_count, 1);
        assert_eq!(
            std::fs::read(src.join("save1.bin")).unwrap(),
            b"version-2-data-longer"
        );

        // Restore older snapshot version (version-1)
        let msg = restore_version("AlphaSaves", &versions[0].id).expect("restore_version");
        assert!(msg.contains("AlphaSaves"));
        assert_eq!(
            std::fs::read(src.join("save1.bin")).unwrap(),
            b"version-1-data"
        );

        // Unknown version fails cleanly
        assert!(restore_version("AlphaSaves", "99999999_999999").is_err());

        // Log tail is populated
        let lines = read_log(20);
        assert!(!lines.is_empty(), "expected sync.log entries");
    }

    #[test]
    fn test_restore_empty_targets_is_not_aborted() {
        let report = restore_targets_with_progress(&[], |_, _, _| {});
        assert!(!report.aborted);
        assert_eq!(report.ok_count, 0);
        assert_eq!(report.fail_count, 0);
    }

    #[test]
    fn test_init_home_creates_and_reconnects_without_touching_os() {
        let th = TempHome::new("init_home");
        let cloud_root = th.sources.join("OneDrive");
        std::fs::create_dir_all(&cloud_root).unwrap();

        let opts = InitOptions {
            direct: false,
            register_schedule: false,
            enable_right_click: false,
            copy_exe: false,
            write_system_hooks: false,
        };

        // First init creates cloud_root\LRGEX-Restore
        let r1 = init_home(&cloud_root, &opts).expect("first init");
        assert!(!r1.reconnected);
        assert_eq!(r1.existing_folders, 0);
        let expected_home = cloud_root.join("LRGEX-Restore");
        assert!(expected_home.join(".lrgex").join("home").exists());
        assert!(expected_home.join(".lrgex").join("junction-config.json").exists());

        // Add a folder, then re-init the parent dir — should detect & reconnect!
        let sample = th.sources.join("GameA");
        std::fs::create_dir_all(&sample).unwrap();
        let _ = add_folder_config(&sample.to_string_lossy(), true, false).unwrap();

        let r2 = init_home(&cloud_root, &opts).expect("reconnect init");
        assert!(r2.reconnected);
        assert_eq!(r2.existing_folders, 1);
    }
}
