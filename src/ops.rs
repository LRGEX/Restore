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
use crate::restored_ids;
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
pub struct WaitingFolderInfo {
    pub name: String,
    pub path: String,
    pub waiting_since: u64,
    pub waiting_secs: u64,
    pub overdue: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct MissingFolderInfo {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FolderCounts {
    pub folder_count: usize,
    pub backed_up_count: usize,
    pub no_backup_count: usize,
    pub waiting_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    pub home: String,
    pub initialized: bool,
    pub health_status: String,
    pub health_label: String,
    pub stale_backup: bool,
    pub problem_limit_secs: u64,
    pub problem_folders: Vec<health::FolderProblemSummary>,
    pub folder_count: usize,
    pub backed_up_count: usize,
    pub no_backup_count: usize,
    pub waiting_count: usize,
    pub overdue_waiting_count: usize,
    pub waiting_folders: Vec<WaitingFolderInfo>,
    pub missing_source_count: usize,
    pub missing_source_folders: Vec<MissingFolderInfo>,
    pub task_registered: bool,
    pub right_click_enabled: bool,
    pub sync_interval_minutes: i32,
    pub max_versions: i32,
    pub last_sync: Option<String>,
    pub last_ok: i32,
    pub last_fail: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListReport {
    pub folder_count: usize,
    pub backed_up_count: usize,
    pub no_backup_count: usize,
    pub waiting_count: usize,
    pub missing_source_count: usize,
    pub folders: Vec<FolderInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FolderInfo {
    pub name: String,
    pub path: String,
    pub auto_restore: bool,
    pub is_game: bool,
    pub created: String,
    pub source_exists: Option<bool>,
    pub has_backup: Option<bool>,
    pub backup_size_bytes: Option<u64>,
    pub backup_age_secs: Option<u64>,
    pub version_count: Option<usize>,
    pub before_restore_count: Option<usize>,
    pub before_restore_files: Option<usize>,
    pub from_before_windows: Option<bool>,
    pub waiting_for_move: bool,
    pub waiting_since: Option<u64>,
    pub waiting_secs: Option<u64>,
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
    pub waiting_for_move: bool,
    pub waiting_hours: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HealthCheckReport {
    pub total: usize,
    pub backed_up: usize,
    pub waiting_count: usize,
    pub overdue_waiting_count: usize,
    pub sync_stale: bool,
    pub config_unread: bool,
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
    /// True when the backup succeeded but left out at least one non-empty file or unreadable subfolder.
    #[serde(skip)]
    pub incomplete: bool,
    /// Number of files written to the archive when a backup ran, or `None` when nothing changed.
    #[serde(skip)]
    pub files_backed_up: Option<usize>,
}

impl SyncPairResult {
    fn simple(name: String, path: String, outcome: &str, message: impl Into<String>) -> Self {
        Self {
            name,
            path,
            outcome: outcome.into(),
            message: message.into(),
            incomplete: false,
            files_backed_up: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncReport {
    pub results: Vec<SyncPairResult>,
    pub ok_count: usize,
    pub restored_count: usize,
    pub skipped_count: usize,
    pub fail_count: usize,
    pub aborted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreSkip {
    pub path: String,
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestorePairResult {
    pub name: String,
    pub path: String,
    pub ok: bool,
    pub message: String,
    pub kept_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_restore_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreReport {
    pub aborted: bool,
    pub precheck_skipped: Vec<RestoreSkip>,
    pub results: Vec<RestorePairResult>,
    pub ok_count: usize,
    pub fail_count: usize,
    pub total_kept_files: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct VersionInfo {
    pub id: String,
    pub display: String,
    #[serde(skip_serializing)]
    pub path: PathBuf,
    pub size_bytes: u64,
    pub is_before_restore: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_count: Option<usize>,
}

impl VersionInfo {
    /// True for any permanent kept entry (`Before restore` or `From before this Windows`)
    /// that is never pruned by Max Versions and can be deleted by the customer.
    pub fn is_kept(&self) -> bool {
        self.kind.is_some()
    }

    pub fn is_from_before_windows(&self) -> bool {
        self.kind.as_deref() == Some("before_this_windows")
    }
}

#[derive(Debug, Clone)]
pub struct VersionRestoreOutcome {
    pub message: String,
    pub kept_count: usize,
    pub before_restore_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FoundSaveInfo {
    pub name: String,
    pub protect_path: String,
    pub found_path: String,
    pub reason: String,
    /// `false`: it may be something else than a game, so the customer has to select it.
    pub sure: bool,
    /// What a backup would take. `None` until `measure_found_save`, or when unreadable.
    pub size_bytes: Option<u64>,
    /// Why this folder is left unticked by default (`"In your cloud drive"` or
    /// `"Not on your Windows drive"`), or `None` for normal local saves.
    pub skip_reason: Option<String>,
}

impl FoundSaveInfo {
    /// One shared rule for both the Find Game Saves window and `lr scan --add`:
    /// ticked by default only when it is a sure game save and not already in a
    /// cloud drive or beside the backup folder on another drive.
    pub fn default_selected(&self) -> bool {
        self.sure && self.skip_reason.is_none()
    }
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
pub struct InitPlan {
    pub picked: PathBuf,
    pub target_home: PathBuf,
    pub reconnected: bool,
    pub switching_from: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct InitOptions {
    pub direct: bool,
    /// When `true` (CLI default), auto-detect and reconnect an existing home at
    /// `<picked>` or `<picked>\LRGEX-Restore`. Set `false` when caller already
    /// resolved the exact target folder.
    pub detect_existing: bool,
    pub register_schedule: bool,
    pub enable_right_click: bool,
    pub copy_exe: bool,
    /// Write HKCU registry `HomePath`, Task Scheduler task, and Explorer context menu.
    /// Set to `false` in unit tests that do not configure the test OS seam.
    pub write_system_hooks: bool,
}

impl Default for InitOptions {
    fn default() -> Self {
        Self {
            direct: false,
            detect_existing: true,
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
    pub exe_path: String,
    pub reconnected: bool,
    pub switched_from: Option<String>,
    pub existing_folders: Option<usize>,
    pub list_unreadable: bool,
    pub exe_updated: bool,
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
    let expanded_long = pathutil::expand_short_path(&normalized.to_string_lossy());
    // Preserve drive roots like "C:\", strip redundant trailing slashes elsewhere
    if expanded_long.len() > 3 && (expanded_long.ends_with('\\') || expanded_long.ends_with('/')) {
        PathBuf::from(expanded_long.trim_end_matches(['\\', '/']))
    } else {
        PathBuf::from(expanded_long)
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

/// Single source of truth for folder status counts shared by both `status` and `list`.
/// Invariant: `backed_up_count + no_backup_count + waiting_count == folder_count`.
pub fn summarize_folders(folders: &[FolderInfo]) -> FolderCounts {
    let folder_count = folders.len();
    let mut backed_up_count = 0usize;
    let mut no_backup_count = 0usize;
    let mut waiting_count = 0usize;
    for f in folders {
        if f.waiting_for_move {
            waiting_count += 1;
        } else if f.has_backup == Some(true) {
            backed_up_count += 1;
        } else {
            no_backup_count += 1;
        }
    }
    FolderCounts {
        folder_count,
        backed_up_count,
        no_backup_count,
        waiting_count,
    }
}

fn build_status_report(cfg: &Config) -> StatusReport {
    let home_path = config::script_dir();
    let initialized = config::is_home();
    let eval = health::get_health_detailed();
    let task_registered = health::task_exists();
    let right_click_enabled = is_rightclick_enabled();

    let folders = list_folders_from_cfg(cfg);
    let counts = summarize_folders(&folders);

    let mut problem_folders = eval.overdue_problems.clone();
    problem_folders.extend(eval.pending_problems.clone());

    let mut waiting_folders = Vec::new();
    let mut overdue_waiting_count = 0usize;
    let mut missing_source_folders = Vec::new();
    for f in &folders {
        if f.waiting_for_move {
            let since = f.waiting_since.unwrap_or_else(config::now_unix_secs);
            let secs = f.waiting_secs.unwrap_or(0);
            let overdue = eval.overdue_problems.iter().any(|p| {
                p.kind == health::ProblemKind::WaitingMove && config::same_path(&p.path, &f.path)
            });
            if overdue {
                overdue_waiting_count += 1;
            }
            waiting_folders.push(WaitingFolderInfo {
                name: f.name.clone(),
                path: f.path.clone(),
                waiting_since: since,
                waiting_secs: secs,
                overdue,
            });
        } else if f.source_exists == Some(false) {
            missing_source_folders.push(MissingFolderInfo {
                name: f.name.clone(),
                path: f.path.clone(),
            });
        }
    }
    let missing_source_count = missing_source_folders.len();

    let (last_sync, last_ok, last_fail) = std::fs::read_to_string(health::status_path())
        .ok()
        .and_then(|data| serde_json::from_str::<health::SyncStatus>(&data).ok())
        .map(|s| (Some(s.last_sync), s.ok, s.fail))
        .unwrap_or((None, 0, 0));

    StatusReport {
        home: home_path.to_string_lossy().to_string(),
        initialized,
        health_status: eval.status,
        health_label: eval.label,
        stale_backup: eval.stale_backup,
        problem_limit_secs: eval.limit_secs,
        problem_folders,
        folder_count: counts.folder_count,
        backed_up_count: counts.backed_up_count,
        no_backup_count: counts.no_backup_count,
        waiting_count: counts.waiting_count,
        overdue_waiting_count,
        waiting_folders,
        missing_source_count,
        missing_source_folders,
        task_registered,
        right_click_enabled,
        sync_interval_minutes: cfg.sync_interval_minutes,
        max_versions: cfg.max_versions,
        last_sync,
        last_ok,
        last_fail,
    }
}

pub fn try_status() -> Result<StatusReport, String> {
    let cfg = config::try_load_config()?;
    Ok(build_status_report(&cfg))
}

fn list_folders_basic_from_cfg(cfg: &mut Config, persist_is_game: bool) -> Vec<FolderInfo> {
    let mut cfg_changed = false;

    let out: Vec<FolderInfo> = cfg
        .junctions
        .iter_mut()
        .map(|j| {
            let is_game = if j.is_game {
                true
            } else if config::pending_move_for_junction(&j.source_path, j.volume_id.as_deref())
                .is_some()
            {
                gamescan::is_game_path(&j.source_path)
            } else {
                let detected =
                    gamescan::is_game_path(&j.source_path) || sync::is_game_folder(&j.source_path);
                if detected && persist_is_game {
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
                source_exists: None,
                has_backup: None,
                backup_size_bytes: None,
                backup_age_secs: None,
                version_count: None,
                before_restore_count: None,
                before_restore_files: None,
                from_before_windows: None,
                waiting_for_move: false,
                waiting_since: j.waiting_since,
                waiting_secs: None,
            }
        })
        .collect();

    if persist_is_game && cfg_changed {
        let _ = config::save_config(cfg);
    }
    out
}

/// Fast folder list for GUI UI-thread refresh: reads config + caches newly
/// detected `is_game = true` flags WITHOUT hitting the cloud drive for backup
/// `stat` or `_versions` `read_dir` calls.
pub fn list_folders_basic() -> Vec<FolderInfo> {
    let mut cfg = config::load_config();
    list_folders_basic_from_cfg(&mut cfg, true)
}

pub const OLD_WINDOWS_BACKUP_LABEL: &str = "Backup from your old Windows";
pub const SAVED_FOR_YOU_TITLE: &str = "Saved for you";
pub const SAVED_FOR_YOU_HINT: &str = "Don't need it any more? Select it and press Delete.";
pub const OLDER_VERSIONS_TITLE: &str = "Older versions";
pub const RESTORE_OVERWRITE_NOTE: &str =
    "Replaced files are saved in Versions (new files in normal folders stay).";
pub const DELETE_SELECT_SAVED_FIRST: &str = "Select an entry under \"Saved for you\" first.";
pub const DELETE_ONLY_SAVED_ERR: &str =
    "Delete works only on saved entries (files from before a restore or a backup from your old Windows). Normal older versions cannot be deleted here.";

pub fn no_saved_entries_err(name: &str) -> String {
    format!(
        "No saved entries (files from before a restore or a backup from your old Windows) found for '{}'.",
        name
    )
}

/// Format `"YYYY-MM-DD HH:MM:SS"` as `"25 Dec 23:40"`, adding the year when it is not `current_year`.
pub fn format_short_date(raw: &str, current_year: i32) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let bytes = raw.as_bytes();
    if bytes.len() >= 16
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b' '
        && bytes[13] == b':'
    {
        let year = raw[0..4].parse::<i32>().ok();
        let month = raw[5..7].parse::<usize>().ok();
        let day = raw[8..10].parse::<u32>().ok();
        let hh = raw[11..13].parse::<u32>().ok();
        let mm = raw[14..16].parse::<u32>().ok();
        if let (Some(y), Some(m), Some(d), Some(h), Some(min)) = (year, month, day, hh, mm) {
            if (1..=12).contains(&m) && (1..=31).contains(&d) && h <= 23 && min <= 59 {
                let mon = MONTHS[m - 1];
                return if y == current_year {
                    format!("{} {} {:02}:{:02}", d, mon, h, min)
                } else {
                    format!("{} {} {} {:02}:{:02}", d, mon, y, h, min)
                };
            }
        }
    }
    raw.to_string()
}

pub fn current_local_year() -> i32 {
    use chrono::Datelike;
    chrono::Local::now().year()
}

/// Single shared hint text for the Versions button tooltip and `lr list`.
pub fn format_kept_hint(ks: sync::KeptSummary) -> String {
    match (ks.from_before_windows_count > 0, ks.before_restore_count > 0) {
        (false, false) => String::new(),
        (false, true) => {
            if ks.before_restore_files == 1 {
                "1 file that was here before the restore".into()
            } else {
                format!(
                    "{} files that were here before the restore",
                    ks.before_restore_files
                )
            }
        }
        (true, false) => OLD_WINDOWS_BACKUP_LABEL.into(),
        (true, true) => {
            let br = if ks.before_restore_files == 1 {
                "1 file from before the restore".to_string()
            } else {
                format!("{} files from before the restore", ks.before_restore_files)
            };
            format!("{} · {}", OLD_WINDOWS_BACKUP_LABEL, br)
        }
    }
}

/// Single shared display label for kept entries in the Versions window, `lr versions`, and JSON.
pub fn format_kept_version_display(
    is_btw: bool,
    file_count: Option<usize>,
    created: &str,
    current_year: i32,
) -> String {
    let date = format_short_date(created, current_year);
    if is_btw {
        format!("{}, {}", OLD_WINDOWS_BACKUP_LABEL, date)
    } else {
        match file_count {
            Some(1) => format!("1 file from before the restore, {}", date),
            Some(n) => format!("{} files from before the restore, {}", n, date),
            None => format!("Files from before the restore, {}", date),
        }
    }
}

/// Single shared message shown after a restore when files from this PC were saved in Versions.
pub fn format_kept_after_restore(count: usize) -> String {
    if count == 1 {
        "1 file that was here before the restore is saved in Versions.".into()
    } else {
        format!(
            "{} files that were here before the restore are saved in Versions.",
            count
        )
    }
}

/// Compact inline note for per-folder `lr restore` text output.
pub fn format_kept_inline(count: usize, id: Option<&str>) -> String {
    let label = if count == 1 {
        "1 file from before the restore saved".to_string()
    } else {
        format!("{} files from before the restore saved", count)
    };
    match id {
        Some(i) if !i.is_empty() => format!(" ({}: {})", label, i),
        _ => format!(" ({})", label),
    }
}

/// Customer-readable sync.log line when files are saved before a restore.
pub fn format_kept_log_line(count: usize, id: &str) -> String {
    format!("  [KEEP] {} ({})", format_kept_after_restore(count), id)
}

/// Customer-readable error when saving one file before a restore fails.
pub fn format_save_file_before_restore_err(name: &dyn std::fmt::Display, err: &dyn std::fmt::Display) -> String {
    format!("could not save '{}' before the restore: {}", name, err)
}

/// Customer-readable error when saving existing files before a restore fails.
pub fn format_save_before_restore_err(err: &dyn std::fmt::Display) -> String {
    format!("could not save existing files before the restore: {}", err)
}

/// Customer-readable error when saving the backup from your old Windows fails.
pub fn format_save_old_windows_err(err: &dyn std::fmt::Display) -> String {
    format!(
        "could not save the {} ({}) — previous backup kept untouched",
        OLD_WINDOWS_BACKUP_LABEL.to_ascii_lowercase().replace("windows", "Windows"),
        err
    )
}

/// Single shared confirmation question before deleting a saved entry (GUI & CLI).
pub fn format_delete_kept_question(snap: &VersionInfo) -> String {
    if snap.is_from_before_windows() {
        "Delete this backup from your old Windows for good?".into()
    } else {
        match snap.file_count {
            Some(1) => "Delete this file from before the restore for good?".into(),
            Some(n) => format!("Delete these {} files from before the restore for good?", n),
            None => "Delete these files from before the restore for good?".into(),
        }
    }
}

/// Single shared confirmation text before restoring an entry from the Versions window.
pub fn format_restore_version_confirm(snap: &VersionInfo) -> &'static str {
    if snap.is_from_before_windows() {
        "Restore entire folder from this backup from your old Windows?\nAny replaced or removed files are saved in Versions."
    } else if snap.is_before_restore {
        "Restore these files from before the restore?\nAny replaced files are also saved in Versions."
    } else {
        "Restore entire folder from this version?\nAny replaced or removed files are saved in Versions."
    }
}

/// Read permanent kept-entry summaries (files from before a restore and backups from your old Windows)
/// for the given folder paths (intended for background worker threads so the GUI window
/// never waits on the cloud).
pub fn kept_summaries(paths: &[String]) -> Vec<(String, sync::KeptSummary)> {
    paths
        .iter()
        .map(|p| (p.clone(), sync::kept_summary(&config::trash_path_for(p))))
        .collect()
}

fn list_folders_from_cfg(cfg: &Config) -> Vec<FolderInfo> {
    let mut cfg_clone = cfg.clone();
    let mut out = list_folders_basic_from_cfg(&mut cfg_clone, false);
    let now = config::now_unix_secs();
    for (idx, f) in out.iter_mut().enumerate() {
        let j_opt = cfg.junctions.get(idx);
        let volume_id = j_opt.and_then(|j| j.volume_id.as_deref());
        let waiting = config::pending_move_for_junction(&f.path, volume_id).is_some();
        if waiting {
            // Unchecked while waiting (old key / other disk not probed): leave
            // source_exists, has_backup, backup_size_bytes, backup_age_secs,
            // and version_count as None (serialized as null in JSON).
            let since = j_opt.and_then(|j| j.waiting_since).or(f.waiting_since).unwrap_or(now);
            f.waiting_for_move = true;
            f.waiting_since = Some(since);
            f.waiting_secs = Some(now.saturating_sub(since));
            continue;
        }
        f.waiting_for_move = false;
        f.waiting_since = None;
        f.waiting_secs = None;
        f.source_exists = Some(Path::new(&f.path).exists());
        let backup_file = config::backup_file_for(&f.path);
        if let Ok(meta) = std::fs::metadata(&backup_file) {
            f.has_backup = Some(true);
            f.backup_size_bytes = Some(meta.len());
            f.backup_age_secs = meta
                .modified()
                .ok()
                .and_then(|t| t.elapsed().ok())
                .map(|d| d.as_secs());
        } else {
            f.has_backup = Some(false);
            f.backup_size_bytes = Some(0);
            f.backup_age_secs = None;
        }
        f.version_count = Some(count_versions_for_path(&f.path));
        let ks = sync::kept_summary(&config::trash_path_for(&f.path));
        f.before_restore_count = Some(ks.before_restore_count);
        f.before_restore_files = Some(ks.before_restore_files);
        f.from_before_windows = Some(ks.from_before_windows_count > 0);
    }
    out
}

/// List all folders with full live metadata and shared summary counts.
/// Strictly read-only (never persists `is_game` back to `junction-config.json`)
/// and fails with an error if `junction-config.json` exists but is damaged.
pub fn try_list_report() -> Result<ListReport, String> {
    let cfg = config::try_load_config()?;
    let folders = list_folders_from_cfg(&cfg);
    let counts = summarize_folders(&folders);
    let missing_source_count = folders
        .iter()
        .filter(|f| f.source_exists == Some(false))
        .count();
    Ok(ListReport {
        folder_count: counts.folder_count,
        backed_up_count: counts.backed_up_count,
        no_backup_count: counts.no_backup_count,
        waiting_count: counts.waiting_count,
        missing_source_count,
        folders,
    })
}

pub fn health_check() -> HealthCheckReport {
    let cfg = config::load_config();
    if cfg.unread {
        return HealthCheckReport {
            total: 0,
            backed_up: 0,
            waiting_count: 0,
            overdue_waiting_count: 0,
            sync_stale: false,
            config_unread: true,
            items: vec![],
        };
    }
    let eval = health::evaluate_health_detailed(health::task_exists(), false);
    let total = cfg.junctions.len();
    let now = config::now_unix_secs();
    let sync_stale = eval.stale_backup;

    let problem_for = |path: &str| -> Option<&health::FolderProblemSummary> {
        eval.overdue_problems
            .iter()
            .chain(eval.pending_problems.iter())
            .find(|p| config::same_path(&p.path, path))
    };

    let mut items = Vec::with_capacity(total);
    let mut backed_up = 0usize;
    let mut waiting_count = 0usize;
    let mut overdue_waiting_count = 0usize;
    for j in &cfg.junctions {
        let name = leaf_name(&j.source_path);
        let prob = problem_for(&j.source_path);
        if config::pending_move_for_junction(&j.source_path, j.volume_id.as_deref()).is_some() {
            waiting_count += 1;
            let secs = j.waiting_since.map(|ts| now.saturating_sub(ts)).unwrap_or(0);
            if prob.is_some_and(|p| p.overdue && p.kind == health::ProblemKind::WaitingMove) {
                overdue_waiting_count += 1;
            }
            items.push(HealthCheckItem {
                name,
                path: j.source_path.clone(),
                has_backup: false,
                size_bytes: 0,
                age_hours: None,
                source_exists: false,
                stale: false,
                waiting_for_move: true,
                waiting_hours: Some(secs / 3600),
                problem_reason: prob.map(|p| p.reason.clone()),
            });
            continue;
        }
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
                waiting_for_move: false,
                waiting_hours: None,
                problem_reason: prob.map(|p| p.reason.clone()),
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
                waiting_for_move: false,
                waiting_hours: None,
                problem_reason: prob.map(|p| p.reason.clone()),
            });
        }
    }

    HealthCheckReport {
        total,
        backed_up,
        waiting_count,
        overdue_waiting_count,
        sync_stale,
        config_unread: false,
        items,
    }
}

// ==================== ADD / REMOVE / TOGGLE ====================

/// Classify whether a folder is a game save: uses any caller-known flag first,
/// then fast path/content heuristics, and finally the big games list.
fn detect_is_game(path_str: &str, already_game: bool) -> bool {
    if already_game
        || gamescan::is_game_path(path_str)
        || sync::is_game_folder(path_str)
    {
        return true;
    }
    #[cfg(windows)]
    {
        gamescan::are_known_game_saves(&[PathBuf::from(path_str)])
            .into_iter()
            .next()
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Background startup check: inspect protected folders that are still grey
/// (`!is_game`) against the games list once. Never loads the list when every
/// folder is already green (or none exist). Reloads the newest config before
/// saving and updates ONLY `is_game`, never writing when unread or newer format.
#[cfg(windows)]
pub fn mark_known_game_folders() {
    let Ok(cfg) = config::try_load_config() else {
        return;
    };
    let grey: Vec<PathBuf> = cfg
        .junctions
        .iter()
        .filter(|j| {
            !j.is_game
                && config::pending_move_for_junction(&j.source_path, j.volume_id.as_deref())
                    .is_none()
        })
        .map(|j| PathBuf::from(&j.source_path))
        .collect();
    if grey.is_empty() {
        return;
    }
    let flags = gamescan::are_known_game_saves(&grey);
    let matched: Vec<String> = grey
        .into_iter()
        .zip(flags)
        .filter_map(|(p, is_game)| is_game.then(|| p.to_string_lossy().to_string()))
        .collect();
    mark_is_game_flags(&matched);
}

/// Reload the newest config and flip ONLY `is_game = true` for matching folders,
/// preserving any concurrent changes. Never writes when unread or newer format.
fn mark_is_game_flags(paths: &[String]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let Ok(mut latest) = config::try_load_config() else {
        return false;
    };
    if latest.unread || config::list_is_newer() {
        return false;
    }
    let mut changed = false;
    for j in &mut latest.junctions {
        if !j.is_game
            && config::pending_move_for_junction(&j.source_path, j.volume_id.as_deref()).is_none()
            && paths.iter().any(|p| config::same_path(&j.source_path, p))
        {
            j.is_game = true;
            changed = true;
        }
    }
    if changed {
        config::save_config(&latest)
    } else {
        false
    }
}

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

    // Detect before loading config so load -> mutate -> save stays tight.
    let is_game = detect_is_game(&path_str, is_game);
    add_folder_config_with_flag(&path_str, auto_restore, is_game)
}

fn add_folder_config_with_flag(
    path_str: &str,
    auto_restore: bool,
    is_game: bool,
) -> Result<AddConfigOutcome, String> {
    let name = leaf_name(path_str);
    let mut cfg = config::load_config();
    if cfg.unread {
        return Err(config::unread_msg().into());
    }
    if let Some(existing) = cfg
        .junctions
        .iter()
        .find(|j| config::same_path(&j.source_path, path_str))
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
        source_path: path_str.to_string(),
        auto_restore,
        created: synclog::timestamp(),
        is_game,
        volume_id: None,
        waiting_since: None,
    });
    if !config::save_config(&cfg) {
        return Err(
            "Could not save the config (disk full or cloud drive lock?) — the folder was NOT added."
                .into(),
        );
    }

    Ok(AddConfigOutcome {
        path: path_str.to_string(),
        name,
        already_tracked: false,
        auto_restore,
        is_game,
    })
}

/// Explicit recovery path when the folder list cannot be read and the user
/// confirmed "Start a new folder list" (default No):
/// - First re-checks whether the list became readable while the confirmation
///   dialog was open; if so, adds the folder normally and archives nothing.
/// - Otherwise preserves any unreadable `junction-config.json` / `.bak` under a
///   dated filename first, then saves a fresh list. If saving fails, puts the
///   archived files back so nothing on disk changed.
pub fn start_new_list_and_add_folder(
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

    // Detect before loading config or archiving unreadable files.
    let is_game = detect_is_game(&path_str, is_game);

    // Re-check live config after the Yes answer: if the cloud drive finished
    // downloading/unlocking the real list while the question was open, add to
    // it the normal way and archive nothing.
    if config::try_load_config().is_ok() {
        return add_folder_config_with_flag(&path_str, auto_restore, is_game);
    }

    let archived = config::archive_unreadable_config()?;

    let name = leaf_name(&path_str);
    let mut cfg = Config::default();
    cfg.junctions.push(Junction {
        source_path: path_str.clone(),
        auto_restore,
        created: synclog::timestamp(),
        is_game,
        volume_id: None,
        waiting_since: None,
    });
    if !config::save_config(&cfg) {
        archived.rollback();
        return Err(
            "Could not save the new folder list (disk full or cloud drive lock?) — nothing changed."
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

fn has_recorded_sync_failure() -> bool {
    std::fs::read_to_string(health::status_path())
        .ok()
        .and_then(|d| serde_json::from_str::<health::SyncStatus>(&d).ok())
        .map(|s| s.fail > 0)
        .unwrap_or(false)
}

/// Add a folder to config and optionally compress it immediately.
/// When already in the list, changes nothing and does not re-sync.
/// When initial sync fails, the folder stays in the list and `sync_ok` is `false`.
pub fn add_folder(
    raw_path: &str,
    auto_restore: bool,
    is_game: bool,
    sync_now: bool,
) -> Result<AddFolderResult, String> {
    let outcome = add_folder_config(raw_path, auto_restore, is_game)?;
    if outcome.already_tracked {
        let message = format!(
            "'{}' is already in your protected list — nothing changed.",
            outcome.name
        );
        return Ok(AddFolderResult {
            path: outcome.path,
            name: outcome.name,
            already_tracked: true,
            auto_restore: outcome.auto_restore,
            synced: false,
            sync_ok: true,
            message,
        });
    }
    if !sync_now {
        let message = format!(
            "Added '{}' (not backed up yet — --no-sync).",
            outcome.name
        );
        return Ok(AddFolderResult {
            path: outcome.path,
            name: outcome.name,
            already_tracked: false,
            auto_restore: outcome.auto_restore,
            synced: false,
            sync_ok: true,
            message,
        });
    }

    let cfg = config::load_config();
    synclog::write_progress(&format!("Compressing {}...", outcome.name));
    let sync_out =
        sync::sync_pair_to_cloud_detailed(&outcome.path, &cfg.excluded_names, cfg.max_versions, true);
    synclog::write_progress("");
    if !sync_out.message.contains("another LRGEX operation") {
        health::record_folder_sync_outcome(&outcome.path, &sync_out);
    }
    let ok = sync_out.ok;
    let msg = sync_out.message;
    if ok && !has_recorded_sync_failure() {
        health::write_status(1, 0, 0, &[]);
    }

    Ok(AddFolderResult {
        path: outcome.path,
        name: outcome.name,
        already_tracked: false,
        auto_restore: outcome.auto_restore,
        synced: ok,
        sync_ok: ok,
        message: msg,
    })
}

/// Right-click (`-link`) upsert matching exact 1.7.5 behavior:
/// replaces any existing junction entry for `raw_path` with `auto_restore = true`,
/// saves config, and immediately runs a forced sync to cloud.
/// If the existing entry is waiting on a locked backup move (short-path or
/// drive-letter heal), keeps it waiting without replacing the path or creating
/// a new-key backup.
pub fn link_folder(raw_path: &str) -> Result<AddFolderResult, String> {
    let norm = normalize_user_path(raw_path);
    let path_str = norm.to_string_lossy().to_string();
    let name = leaf_name(&path_str);
    // Detect before loading config so load -> mutate -> save stays tight.
    let is_game = detect_is_game(&path_str, false);

    let mut cfg = config::load_config();
    if cfg.unread {
        return Err(config::unread_msg().into());
    }
    if let Some(existing) = cfg
        .junctions
        .iter()
        .find(|j| config::same_path(&j.source_path, &path_str))
    {
        if let Some(pm) =
            config::pending_move_for_junction(&existing.source_path, existing.volume_id.as_deref())
        {
            synclog::write(&format!(
                "  [SKIP] {}  -  waiting for locked backup move ({} -> {}), keeping folder waiting on -link",
                name, pm.old_key, pm.new_key
            ));
            return Ok(AddFolderResult {
                path: existing.source_path.clone(),
                name,
                already_tracked: true,
                auto_restore: existing.auto_restore,
                synced: false,
                sync_ok: false,
                message: "backup move is waiting on a file lock — will retry when unlocked".into(),
            });
        }
    }

    let already_tracked = cfg
        .junctions
        .iter()
        .any(|j| config::same_path(&j.source_path, &path_str));
    cfg.junctions
        .retain(|j| !config::same_path(&j.source_path, &path_str));
    cfg.junctions.push(Junction {
        source_path: path_str.clone(),
        auto_restore: true,
        created: synclog::timestamp(),
        is_game,
        volume_id: None,
        waiting_since: None,
    });
    if !config::save_config(&cfg) {
        return Err(
            "Could not save the config (disk full or cloud drive lock?) — the folder was NOT added."
                .into(),
        );
    }

    let sync_out =
        sync::sync_pair_to_cloud_detailed(&path_str, &cfg.excluded_names, cfg.max_versions, true);
    if !sync_out.message.contains("another LRGEX operation") {
        health::record_folder_sync_outcome(&path_str, &sync_out);
    }
    let ok = sync_out.ok;
    let msg = sync_out.message;
    if ok {
        health::write_status(1, 0, 0, &[]);
    }

    Ok(AddFolderResult {
        path: path_str,
        name,
        already_tracked,
        auto_restore: true,
        synced: true,
        sync_ok: ok,
        message: msg,
    })
}

/// Remove a folder from `junction-config.json` only (leaves backup files intact).
/// Returns `(resolved_source_path, leaf_name, has_backup_files)`.
pub fn remove_folder_from_config(target: &str) -> Result<(String, String, bool), String> {
    let mut cfg = config::load_config();
    if cfg.unread {
        return Err(config::unread_msg().into());
    }
    let idx = resolve_folder(&cfg, target).map_err(|e| e.to_string())?;
    let source_path = cfg.junctions[idx].source_path.clone();
    let name = leaf_name(&source_path);
    cfg.junctions.remove(idx);
    if !config::save_config(&cfg) {
        return Err("Could not save the config — the folder may still be in the list.".into());
    }
    health::clear_folder_problem(&source_path);
    let backup_dir = config::backup_dir_for(&source_path);
    let versions_dir = config::trash_path_for(&source_path);
    let has_backup = !name.is_empty() && (backup_dir.exists() || versions_dir.exists());
    Ok((source_path, name, has_backup))
}

/// Delete backup and snapshot directories for `source_path` (plus any old-key
/// backup/snapshot directories if the folder is waiting on a locked backup move).
/// Caller must hold `acquire_pair_lock`. Returns `Ok(true)` if anything was
/// deleted, `Ok(false)` if no backup directories existed, or `Err` if any
/// deletion failed (never hides `remove_dir_all` errors).
fn remove_backup_dirs(source_path: &str, volume_id: Option<&str>) -> Result<bool, String> {
    let mut dirs: Vec<PathBuf> = vec![
        config::backup_dir_for(source_path),
        config::trash_path_for(source_path),
    ];
    if let Some(pm) = config::pending_move_for_junction(source_path, volume_id) {
        let home = config::script_dir();
        let old_b = home.join("backup").join(&pm.old_key);
        let old_v = home.join("_versions").join(&pm.old_key);
        if !dirs.iter().any(|d| d == &old_b) {
            dirs.push(old_b);
        }
        if !dirs.iter().any(|d| d == &old_v) {
            dirs.push(old_v);
        }
    }

    let existing: Vec<PathBuf> = dirs.into_iter().filter(|d| d.exists()).collect();
    if existing.is_empty() {
        return Ok(false);
    }

    let mut errors: Vec<String> = Vec::new();
    for dir in &existing {
        if let Err(e) = std::fs::remove_dir_all(dir) {
            errors.push(format!("'{}': {}", dir.display(), e));
        }
    }
    if !errors.is_empty() {
        return Err(format!(
            "Could not delete backup files (file may be locked by a cloud drive or another app): {}",
            errors.join("; ")
        ));
    }
    Ok(true)
}

/// Delete backup and snapshot directories for `source_path` under the global
/// mutation lock (`acquire_pair_lock`). Returns `Ok(true)` if deleted,
/// `Ok(false)` if no backup existed, or `Err(...)` if the lock timed out or
/// any backup file could not be deleted.
pub fn delete_folder_backup(source_path: &str, timeout_ms: u32) -> Result<bool, String> {
    let backup_dir = config::backup_dir_for(source_path);
    let versions_dir = config::trash_path_for(source_path);
    if !backup_dir.exists() && !versions_dir.exists() {
        return Ok(false);
    }
    match sync::acquire_pair_lock(timeout_ms) {
        Some(_lock) => remove_backup_dirs(source_path, None),
        None => Err(
            "A sync is running — the backup files could not be deleted now. Remove it again when the sync finishes."
                .into(),
        ),
    }
}

/// Resolve a user-supplied target (`path` or leaf name) against the live config
/// without modifying anything. Fails cleanly on unreadable config, unknown target,
/// or ambiguous leaf name so interactive prompts can show the exact full path.
pub fn resolve_folder_path(target: &str) -> Result<(String, String), String> {
    let cfg = config::try_load_config()?;
    let idx = resolve_folder(&cfg, target).map_err(|e| e.to_string())?;
    let source_path = cfg.junctions[idx].source_path.clone();
    let name = leaf_name(&source_path);
    Ok((source_path, name))
}

pub fn remove_folder(target: &str, delete_backup: bool) -> Result<RemoveFolderResult, String> {
    remove_folder_with_timeout(target, delete_backup, sync::effective_lock_timeout_ms(10_000))
}

/// Remove a folder from config and (when `delete_backup == true`) delete its
/// backups atomically under the global mutation lock. If the lock cannot be
/// acquired while a sync is active, or if any backup file cannot be deleted,
/// the folder stays in config and an error is returned.
pub fn remove_folder_with_timeout(
    target: &str,
    delete_backup: bool,
    lock_timeout_ms: u32,
) -> Result<RemoveFolderResult, String> {
    remove_folder_with_timeout_and_hook(target, delete_backup, lock_timeout_ms, || {})
}

pub(crate) fn remove_folder_with_timeout_and_hook(
    target: &str,
    delete_backup: bool,
    lock_timeout_ms: u32,
    after_backup_delete: impl FnOnce(),
) -> Result<RemoveFolderResult, String> {
    if !delete_backup {
        let (source_path, name, had_backup) = remove_folder_from_config(target)?;
        let message = if had_backup {
            format!("'{}' removed from sync list (backup files kept).", name)
        } else {
            format!("'{}' removed from sync list.", name)
        };
        return Ok(RemoveFolderResult {
            path: source_path,
            name,
            had_backup,
            backup_deleted: false,
            message,
        });
    }

    // Hold the global lock BEFORE modifying config or backups so a lock timeout
    // or locked backup file never drops the folder from config while leaving
    // backups orphaned on disk.
    let _pair_lock = sync::acquire_pair_lock(lock_timeout_ms).ok_or_else(|| {
        "A sync is running — cannot remove folder and delete its backup right now. Try again when the sync finishes."
            .to_string()
    })?;

    let mut cfg = config::load_config();
    if cfg.unread {
        return Err(config::unread_msg().into());
    }
    let idx = resolve_folder(&cfg, target).map_err(|e| e.to_string())?;
    let source_path = cfg.junctions[idx].source_path.clone();
    let volume_id = cfg.junctions[idx].volume_id.clone();
    let name = leaf_name(&source_path);

    let backup_deleted = remove_backup_dirs(&source_path, volume_id.as_deref())?;
    let had_backup = backup_deleted;
    after_backup_delete();

    cfg.junctions.remove(idx);
    if !config::save_config(&cfg) {
        if backup_deleted {
            return Err(format!(
                "Backup files for '{}' were already deleted, but the config could not be saved — the folder may still appear in the list.",
                name
            ));
        }
        return Err("Could not save the config — the folder may still be in the list.".into());
    }
    health::clear_folder_problem(&source_path);

    let message = if backup_deleted {
        format!("'{}' and its backup fully removed.", name)
    } else {
        format!("'{}' removed from sync list.", name)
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
    if cfg.unread {
        return Err(config::unread_msg().into());
    }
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
    if cfg.unread {
        return Err(config::unread_msg().into());
    }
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
    sync_one_pair(target, force, true)
}

/// Sync a single configured folder. Set `update_health_status = false` when the
/// caller must not overwrite `sync-status.json` (e.g. Find Game Saves, matching 1.7.5).
pub fn sync_one_pair(
    target: &str,
    force: bool,
    update_health_status: bool,
) -> Result<SyncPairResult, String> {
    let cfg = config::load_config();
    if cfg.unread {
        return Err(config::unread_msg().into());
    }
    let idx = resolve_folder(&cfg, target).map_err(|e| e.to_string())?;
    let j = &cfg.junctions[idx];
    let source = j.source_path.clone();
    let name = leaf_name(&source);

    if let Some(pm) = config::pending_move_for_junction(&j.source_path, j.volume_id.as_deref()) {
        health::record_folder_waiting(&j.source_path, j.waiting_since);
        synclog::write(&format!(
            "  [SKIP] {}  -  waiting for locked backup move ({} -> {}), skipping sync",
            name, pm.old_key, pm.new_key
        ));
        return Ok(SyncPairResult::simple(
            name,
            source,
            "skipped",
            "backup move is waiting on a file lock — will retry when unlocked",
        ));
    }

    synclog::write_progress(&format!("Compressing {}...", name));
    let sync_out =
        sync::sync_pair_to_cloud_detailed(&source, &cfg.excluded_names, cfg.max_versions, force);
    synclog::write_progress("");

    let ok = sync_out.ok;
    let incomplete = sync_out.has_incomplete_items();
    let files_backed_up = sync_out.files_backed_up;
    let msg = sync_out.message.clone();
    if ok {
        health::record_folder_sync_outcome(&source, &sync_out);
        if update_health_status {
            health::write_status(1, 0, 0, &[]);
        }
        Ok(SyncPairResult {
            name,
            path: source,
            outcome: "ok".into(),
            message: msg,
            incomplete,
            files_backed_up,
        })
    } else if msg.contains("another LRGEX operation") {
        Ok(SyncPairResult::simple(name, source, "skipped", msg))
    } else if msg.contains("backup move is waiting on a file lock") {
        health::record_folder_waiting(&source, j.waiting_since);
        Ok(SyncPairResult::simple(name, source, "skipped", msg))
    } else {
        health::record_folder_sync_outcome(&source, &sync_out);
        Ok(SyncPairResult::simple(name, source, "failed", msg))
    }
}

enum AutoRestoreOutcome {
    Restored,
    Skipped(String),
    Failed(String),
}

/// Shared auto-restore + `sync.log` outcome logger used by both `sync_all` and
/// `try_run_auto_restore` so success, lock/waiting skips, and the real failure
/// reason are always logged the same way from one place.
fn attempt_auto_restore_and_log(source_path: &str, leaf: &str) -> AutoRestoreOutcome {
    let (success, reason) = sync::restore_pair_from_cloud(source_path);
    if success {
        synclog::write(&format!("  [RESTORE] {}  -  was missing, restored", leaf));
        AutoRestoreOutcome::Restored
    } else if reason.contains("another LRGEX operation")
        || reason.contains("backup move is waiting on a file lock")
    {
        synclog::write(&format!("  [SKIP] {}  -  {}", leaf, reason));
        AutoRestoreOutcome::Skipped(reason)
    } else {
        let detail = if reason.is_empty() {
            "unknown error"
        } else {
            reason.as_str()
        };
        synclog::write(&format!("  [FAIL] {}  -  restore failed: {}", leaf, detail));
        AutoRestoreOutcome::Failed(reason)
    }
}

#[derive(Debug)]
pub enum ScheduledSyncOutcome {
    Aborted,
    SkippedRecent,
    Ran(SyncReport),
}

/// Single entry point for scheduled background `-sync` runs (used by `main.rs` and tests).
pub fn run_scheduled_sync() -> ScheduledSyncOutcome {
    run_scheduled_sync_with_hook(|_| {})
}

pub(crate) fn run_scheduled_sync_with_hook(
    after_pair: impl FnMut(usize),
) -> ScheduledSyncOutcome {
    config::migrate_to_data_dir();
    // Step 4a: never run cleanup, migration, or sync when the folder list cannot be read.
    let cfg_guard = config::load_config();
    if cfg_guard.unread {
        synclog::write("[SYNC-ABORT] folder list cannot be read — sync skipped, nothing changed");
        return ScheduledSyncOutcome::Aborted;
    }
    config::ensure_versions_setup();
    if config::sync_completed_recently(cfg_guard.sync_interval_minutes as i64) {
        synclog::write(&format!(
            "[SYNC-SKIP] Scheduled backup skipped — last cycle started less than half an interval ({} min) ago.",
            cfg_guard.sync_interval_minutes
        ));
        return ScheduledSyncOutcome::SkippedRecent;
    }
    sync::sweep_orphaned_temps(); // L7: headless machines never launch the GUI
    sync::sweep_orphaned_restore_dirs(&cfg_guard); // M-5
    let report = sync_all_with_hook(false, after_pair);
    if report.aborted {
        return ScheduledSyncOutcome::Aborted;
    }
    health::maybe_notify_after_background_sync();
    ScheduledSyncOutcome::Ran(report)
}

/// Sync all configured pairs — identical logic to scheduled `-sync`, with
/// optional `force` override and structured `SyncReport` output.
pub fn sync_all(force: bool) -> SyncReport {
    sync_all_with_hook(force, |_| {})
}

pub(crate) fn sync_all_with_hook(force: bool, mut after_pair: impl FnMut(usize)) -> SyncReport {
    let cfg = config::load_config();
    if cfg.unread {
        synclog::write("[SYNC-ABORT] folder list cannot be read — sync skipped, nothing changed");
        return SyncReport {
            results: vec![SyncPairResult::simple(
                "junction-config.json".into(),
                config::config_path().to_string_lossy().to_string(),
                "failed",
                config::unread_msg(),
            )],
            ok_count: 0,
            restored_count: 0,
            skipped_count: 0,
            fail_count: 1,
            aborted: true,
        };
    }
    // Capture the START time of this cycle; written to the per-PC marker ONLY if
    // the cycle completes without aborting.
    let cycle_start = config::now_unix_secs();
    config::update_list_copy();
    let mut results: Vec<SyncPairResult> = Vec::with_capacity(cfg.junctions.len());
    let mut ok = 0i32;
    let mut fail = 0i32;
    let mut restored = 0i32;
    let mut lock_skipped = 0i32;
    let mut aborted = false;
    let mut restored_names: Vec<String> = vec![];

    synclog::write("------------------------------------------------------------");
    synclog::write(&format!(
        "Sync cycle — {}",
        crate::crashlog::version_stamp()
    ));
    synclog::write_progress("");

    for (pair_idx, j) in cfg.junctions.iter().enumerate() {
        let leaf = leaf_name(&j.source_path);
        // M-5: re-validate against the LIVE config each iteration so a
        // mid-cycle Remove never resurrects a deleted backup.
        let live = config::load_config();
        if live.unread {
            synclog::write("[SYNC-ABORT] folder list became unreadable mid-cycle — stopping sync, nothing changed");
            aborted = true;
            fail += 1;
            results.push(SyncPairResult::simple(
                leaf,
                j.source_path.clone(),
                "failed",
                config::unread_msg(),
            ));
            break;
        }
        if !live
            .junctions
            .iter()
            .any(|lj| config::same_path(&lj.source_path, &j.source_path))
        {
            synclog::write(&format!(
                "  [SKIP] {}  -  removed from config mid-cycle",
                leaf
            ));
            results.push(SyncPairResult::simple(
                leaf,
                j.source_path.clone(),
                "skipped",
                "removed from config mid-cycle",
            ));
            continue;
        }

        if let Some(pm) = config::pending_move_for_junction(&j.source_path, j.volume_id.as_deref())
        {
            lock_skipped += 1;
            health::record_folder_waiting(&j.source_path, j.waiting_since);
            synclog::write(&format!(
                "  [SKIP] {}  -  waiting for locked backup move ({} -> {})",
                leaf, pm.old_key, pm.new_key
            ));
            results.push(SyncPairResult::simple(
                leaf,
                j.source_path.clone(),
                "skipped",
                "backup move is waiting on a file lock — will retry when unlocked",
            ));
            continue;
        }

        let missing = !Path::new(&j.source_path).exists() || sync::is_dir_empty(&j.source_path);
        if missing && j.auto_restore {
            match attempt_auto_restore_and_log(&j.source_path, &leaf) {
                AutoRestoreOutcome::Restored => {
                    restored += 1;
                    restored_names.push(leaf.clone());
                    health::record_folder_clean(&j.source_path);
                    restored_ids::remember(&[&j.source_path]);
                    let _ = sync::migrate_save_ids(Path::new(&j.source_path));
                    results.push(SyncPairResult::simple(
                        leaf,
                        j.source_path.clone(),
                        "restored",
                        "was missing, restored from backup",
                    ));
                }
                AutoRestoreOutcome::Skipped(reason) => {
                    lock_skipped += 1;
                    if reason.contains("backup move is waiting on a file lock") {
                        health::record_folder_waiting(&j.source_path, j.waiting_since);
                    }
                    results.push(SyncPairResult::simple(
                        leaf,
                        j.source_path.clone(),
                        "skipped",
                        reason,
                    ));
                }
                AutoRestoreOutcome::Failed(reason) => {
                    fail += 1;
                    health::record_folder_fail(&j.source_path, &reason);
                    results.push(SyncPairResult::simple(
                        leaf,
                        j.source_path.clone(),
                        "failed",
                        reason,
                    ));
                }
            }
        } else {
            synclog::write_progress(&format!("Compressing {}...", leaf));
            let sync_out = sync::sync_pair_to_cloud_detailed(
                &j.source_path,
                &cfg.excluded_names,
                cfg.max_versions,
                force,
            );
            synclog::write_progress("");
            let success = sync_out.ok;
            let incomplete = sync_out.has_incomplete_items();
            let files_backed_up = sync_out.files_backed_up;
            let reason = sync_out.message.clone();
            if success {
                ok += 1;
                health::record_folder_sync_outcome(&j.source_path, &sync_out);
                if incomplete {
                    synclog::write(&format!("  [WARN] {}  -  {}", leaf, reason));
                } else {
                    synclog::write(&format!("  [ OK ] {}", leaf));
                }
                if sync::migration_pending() {
                    let _ = sync::migrate_save_ids(Path::new(&j.source_path));
                }
                results.push(SyncPairResult {
                    name: leaf,
                    path: j.source_path.clone(),
                    outcome: "ok".into(),
                    message: reason,
                    incomplete,
                    files_backed_up,
                });
            } else if reason.contains("another LRGEX operation") {
                lock_skipped += 1;
                synclog::write(&format!("  [SKIP] {}  -  {}", leaf, reason));
                results.push(SyncPairResult::simple(
                    leaf,
                    j.source_path.clone(),
                    "skipped",
                    reason,
                ));
            } else if reason.contains("backup move is waiting on a file lock") {
                lock_skipped += 1;
                health::record_folder_waiting(&j.source_path, j.waiting_since);
                synclog::write(&format!("  [SKIP] {}  -  {}", leaf, reason));
                results.push(SyncPairResult::simple(
                    leaf,
                    j.source_path.clone(),
                    "skipped",
                    reason,
                ));
            } else {
                fail += 1;
                health::record_folder_sync_outcome(&j.source_path, &sync_out);
                synclog::write(&format!("  [FAIL] {}  -  {}", leaf, reason));
                results.push(SyncPairResult::simple(
                    leaf,
                    j.source_path.clone(),
                    "failed",
                    reason,
                ));
            }
        }
        after_pair(pair_idx);
    }

    if aborted {
        synclog::write(
            "Sync aborted because folder list became unreadable — previous status and last-sync marker kept.",
        );
    } else if ok + restored + fail == 0 && lock_skipped > 0 {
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
            config::write_last_sync_marker(cycle_start);
        }
    }

    let skipped_count = results.iter().filter(|r| r.outcome == "skipped").count();
    SyncReport {
        results,
        ok_count: ok as usize,
        restored_count: restored as usize,
        skipped_count,
        fail_count: fail as usize,
        aborted,
    }
}

pub fn sync(target: Option<&str>, force: bool) -> Result<SyncReport, String> {
    match target {
        Some(t) => {
            // Do not overwrite an existing failed sync status when syncing one folder.
            let r = sync_one_pair(t, force, !has_recorded_sync_failure())?;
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
                aborted: false,
            })
        }
        None => Ok(sync_all(force)),
    }
}

/// Resolve the list of paths that a `restore` request targets.
pub fn resolve_restore_targets(target: Option<&str>, all: bool) -> Result<Vec<String>, String> {
    let cfg = config::load_config();
    if cfg.unread {
        return Err(config::unread_msg().into());
    }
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

/// Return the subset of target folder paths that currently exist and contain
/// files (so CLI can list each full path and require confirmation / `--yes`
/// before replacing them).
pub fn non_empty_destinations(targets: &[String]) -> Vec<String> {
    targets
        .iter()
        .filter(|p| Path::new(p).exists() && !sync::is_dir_empty(p))
        .cloned()
        .collect()
}

/// True if any target folder currently exists and contains files (so CLI can
/// warn & require confirmation / `--yes` before overwriting).
pub fn any_destination_non_empty(targets: &[String]) -> bool {
    !non_empty_destinations(targets).is_empty()
}

/// Guard for async restore progress polling: once the restore has finished,
/// late heartbeat ticks must never overwrite the final result message.
pub fn should_apply_restore_progress(restore_done: bool, msg: &str) -> bool {
    !restore_done && !msg.is_empty()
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
            total_kept_files: 0,
        };
    }

    let failures = sync::pre_check_restore(targets);
    let precheck_skipped: Vec<RestoreSkip> = failures
        .iter()
        .map(|(p, r)| RestoreSkip {
            path: p.clone(),
            name: leaf_name(p),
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
            total_kept_files: 0,
        };
    }

    let runnable: Vec<String> = if failures.is_empty() {
        targets.to_vec()
    } else {
        targets
            .iter()
            .filter(|path| !failures.iter().any(|(failed_path, _)| config::same_path(failed_path, path)))
            .cloned()
            .collect()
    };

    let total = runnable.len();
    let mut results = Vec::with_capacity(total);
    let mut ok_count = 0usize;
    let mut fail_count = 0usize;
    let mut total_kept_files = 0usize;

    for (i, source) in runnable.iter().enumerate() {
        let leaf = leaf_name(source);
        on_each(i, total, &leaf);
        let det = sync::restore_pair_from_cloud_detailed(source);
        synclog::write(&format!(
            "  [RESTORE] {} — {} — {}",
            if det.ok { "OK" } else { "FAIL" },
            leaf,
            det.message
        ));
        if det.ok {
            ok_count += 1;
            total_kept_files += det.kept_count;
        } else {
            fail_count += 1;
        }
        results.push(RestorePairResult {
            name: leaf,
            path: source.clone(),
            ok: det.ok,
            message: det.message,
            kept_count: det.kept_count,
            before_restore_id: det.before_restore_id,
        });
    }

    let restored: Vec<&str> = results.iter().filter(|r| r.ok).map(|r| r.path.as_str()).collect();
    if !restored.is_empty() {
        restored_ids::remember(&restored);
    }

    RestoreReport {
        aborted: false,
        precheck_skipped,
        results,
        ok_count,
        fail_count,
        total_kept_files,
    }
}

/// Headless `-autorestore` entry point returning `Err` when the folder list
/// cannot be read (does nothing, writes no status or marker).
/// Uses the same `attempt_auto_restore_and_log()` helper as `sync_all`.
pub fn try_run_auto_restore() -> Result<usize, String> {
    let cfg = config::load_config();
    if cfg.unread {
        synclog::write(
            "[AUTORESTORE-ABORT] folder list cannot be read — autorestore skipped, nothing changed",
        );
        return Err(config::unread_msg().into());
    }
    let mut restored = 0usize;
    for j in &cfg.junctions {
        if !j.auto_restore {
            continue;
        }
        let leaf = leaf_name(&j.source_path);
        if let Some(pm) = config::pending_move_for_junction(&j.source_path, j.volume_id.as_deref())
        {
            synclog::write(&format!(
                "  [SKIP] {}  -  waiting for locked backup move ({} -> {})",
                leaf, pm.old_key, pm.new_key
            ));
            continue;
        }
        let p = Path::new(&j.source_path);
        if !p.exists() || sync::is_dir_empty(&j.source_path) {
            if matches!(
                attempt_auto_restore_and_log(&j.source_path, &leaf),
                AutoRestoreOutcome::Restored
            ) {
                restored += 1;
            }
        }
    }
    Ok(restored)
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
    let mut before_restores: Vec<VersionInfo> = vec![];
    let current_year = current_local_year();
    let mut snapshots: Vec<VersionInfo> = vec![];
    if let Ok(entries) = std::fs::read_dir(&versions_folder) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !entry.path().is_dir() {
                continue;
            }
            if sync::is_kept_snapshot_name(&name) {
                let is_btw = sync::is_before_this_windows_name(&name);
                let prefix = if is_btw {
                    sync::BEFORE_THIS_WINDOWS_PREFIX
                } else {
                    sync::BEFORE_RESTORE_PREFIX
                };
                let meta = sync::read_before_restore_meta(&entry.path());
                let created = meta
                    .as_ref()
                    .map(|m| m.created.clone())
                    .unwrap_or_else(|| {
                        let ts = &name[prefix.len()..];
                        if ts.len() >= 15 && sync::is_snapshot_name(&ts[..15]) {
                            format!(
                                "{}-{}-{} {}:{}:{}",
                                &ts[0..4],
                                &ts[4..6],
                                &ts[6..8],
                                &ts[9..11],
                                &ts[11..13],
                                &ts[13..15]
                            )
                        } else {
                            ts.to_string()
                        }
                    });
                let file_count = meta.as_ref().map(|m| m.file_count);
                let display = format_kept_version_display(is_btw, file_count, &created, current_year);
                let size_bytes = dir_size_shallow(&entry.path());
                before_restores.push(VersionInfo {
                    id: name,
                    display,
                    path: entry.path(),
                    size_bytes,
                    is_before_restore: !is_btw,
                    kind: Some(if is_btw {
                        "before_this_windows".into()
                    } else {
                        "before_restore".into()
                    }),
                    file_count,
                });
            } else if sync::is_snapshot_name(&name) {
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
                    is_before_restore: false,
                    kind: None,
                    file_count: None,
                });
            }
        }
    }
    before_restores.sort_by(|a, b| b.id.cmp(&a.id)); // newest first
    snapshots.sort_by(|a, b| b.id.cmp(&a.id)); // newest first
    before_restores.extend(snapshots);
    before_restores
}

pub fn list_versions(target: &str) -> Result<(String, Vec<VersionInfo>), String> {
    let cfg = config::try_load_config()?;
    let idx = resolve_folder(&cfg, target).map_err(|e| e.to_string())?;
    let j = &cfg.junctions[idx];
    if config::pending_move_for_junction(&j.source_path, j.volume_id.as_deref()).is_some() {
        return Err(format!(
            "Folder '{}' is waiting for a locked backup move — versions cannot be checked now.",
            leaf_name(&j.source_path)
        ));
    }
    let source = j.source_path.clone();
    let versions = list_versions_for_source(&source);
    Ok((source, versions))
}

pub fn restore_version_detailed(
    target: &str,
    version_id: &str,
) -> Result<VersionRestoreOutcome, String> {
    let cfg = config::try_load_config()?;
    let idx = resolve_folder(&cfg, target).map_err(|e| e.to_string())?;
    let j = &cfg.junctions[idx];
    if let Some(pm) = config::pending_move_for_junction(&j.source_path, j.volume_id.as_deref()) {
        synclog::write(&format!(
            "  [SKIP] {}  -  waiting for locked backup move ({} -> {}), skipping version restore",
            leaf_name(&j.source_path),
            pm.old_key,
            pm.new_key
        ));
        return Err("backup move is waiting on a file lock — will retry when unlocked".into());
    }

    let (source, versions) = list_versions(target)?;
    if versions.is_empty() {
        return Err(format!("No versions saved for '{}' yet.", leaf_name(&source)));
    }
    let needle = version_id.trim();
    let snap = versions
        .iter()
        .find(|v| v.id == needle)
        .ok_or_else(|| {
            let available: Vec<&str> = versions.iter().map(|v| v.id.as_str()).collect();
            format!(
                "Version '{}' not found for '{}'. Available: {}",
                version_id,
                leaf_name(&source),
                available.join(", ")
            )
        })?;
    let det = sync::restore_snapshot_detailed(&snap.path, &source);
    if det.ok {
        let mut msg = format!(
            "Restored '{}' from {} ({}).",
            leaf_name(&source),
            snap.id,
            snap.display
        );
        if det.kept_count > 0 {
            msg.push(' ');
            msg.push_str(&format_kept_after_restore(det.kept_count));
        }
        Ok(VersionRestoreOutcome {
            message: msg,
            kept_count: det.kept_count,
            before_restore_id: det.before_restore_id,
        })
    } else {
        Err(if det.message.is_empty() {
            "Version restore failed.".into()
        } else {
            det.message
        })
    }
}

pub fn restore_version(target: &str, version_id: &str) -> Result<String, String> {
    restore_version_detailed(target, version_id).map(|o| o.message)
}

/// Delete a `"Before restore"` entry for `target`. Refuses normal version snapshots.
pub fn delete_before_restore(target: &str, version_id: &str) -> Result<String, String> {
    let cfg = config::try_load_config()?;
    let idx = resolve_folder(&cfg, target).map_err(|e| e.to_string())?;
    let j = &cfg.junctions[idx];
    if config::pending_move_for_junction(&j.source_path, j.volume_id.as_deref()).is_some() {
        return Err(format!(
            "Folder '{}' is waiting for a locked backup move — cannot delete saved entries now.",
            leaf_name(&j.source_path)
        ));
    }

    let (source, versions) = list_versions(target)?;
    let needle = version_id.trim();
    let snap = versions
        .iter()
        .find(|v| v.id == needle)
        .ok_or_else(|| {
            let available: Vec<&str> = versions
                .iter()
                .filter(|v| v.is_kept())
                .map(|v| v.id.as_str())
                .collect();
            if available.is_empty() {
                no_saved_entries_err(&leaf_name(&source))
            } else {
                format!(
                    "Saved entry '{}' not found for '{}'. Available: {}",
                    version_id,
                    leaf_name(&source),
                    available.join(", ")
                )
            }
        })?;
    if !snap.is_kept() || !sync::is_kept_snapshot_name(&snap.id) {
        return Err(DELETE_ONLY_SAVED_ERR.into());
    }

    let _pair_lock = sync::acquire_pair_lock(sync::effective_lock_timeout_ms(10_000)).ok_or_else(
        || {
            "A sync is running — cannot delete saved entries right now. Try again in a moment."
                .to_string()
        },
    )?;

    sync::remove_tree_readonly_safe(&snap.path);
    if snap.path.exists() {
        return Err(format!(
            "Could not delete '{}' (a file may be locked by a cloud drive or another app).",
            snap.id
        ));
    }
    Ok(format!(
        "Deleted '{}' for '{}'.",
        snap.display,
        leaf_name(&source)
    ))
}

// ==================== SCAN & REPAIR ====================

pub fn try_scan_games() -> Result<Vec<FoundSaveInfo>, String> {
    let cfg = config::try_load_config()?;
    let mut taken: Vec<String> = cfg
        .junctions
        .iter()
        .map(|j| j.source_path.clone())
        .collect();
    let home = config::script_dir();
    // The backups themselves are full of saves
    taken.push(home.to_string_lossy().to_string());
    Ok(gamescan::find_game_saves(&taken, &home)
        .into_iter()
        .map(|f| FoundSaveInfo {
            name: f.name,
            protect_path: f.protect.to_string_lossy().to_string(),
            found_path: f.found.to_string_lossy().to_string(),
            reason: f.reason,
            sure: f.sure,
            size_bytes: None,
            skip_reason: f.skip_reason,
        })
        .collect())
}

/// Fill in the size, counted like a backup does it. Can take long for a big folder, so it is
/// not a part of the search.
pub fn measure_found_save(save: &mut FoundSaveInfo) {
    let excluded = config::load_config().excluded_names;
    save.size_bytes =
        sync::walk_tree(Path::new(&save.protect_path), &excluded).map(|(_, bytes, _)| bytes);
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1_048_576 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1_073_741_824 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else {
        format!("{:.2} GB", bytes as f64 / 1_073_741_824.0)
    }
}

pub fn repair_folder(target: &str, new_raw_path: &str) -> Result<RepairResult, String> {
    repair_folder_with_timeout(target, new_raw_path, sync::effective_lock_timeout_ms(10_000))
}

pub fn repair_folder_with_timeout(
    target: &str,
    new_raw_path: &str,
    lock_timeout_ms: u32,
) -> Result<RepairResult, String> {
    let new_norm = normalize_user_path(new_raw_path);
    if !new_norm.is_dir() {
        return Err(format!("New folder path does not exist: {}", new_raw_path));
    }
    let new_path = new_norm.to_string_lossy().to_string();

    // Serialize against any active backup/restore FIRST, then reload live config
    // under the lock so concurrent edits or syncs are never overwritten.
    let _pair_lock = sync::acquire_pair_lock(lock_timeout_ms).ok_or_else(|| {
        "A sync is running — cannot repair folder while backup is active. Try again in a moment."
            .to_string()
    })?;

    let mut cfg = config::load_config();
    if cfg.unread {
        return Err(config::unread_msg().into());
    }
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

    if !config::rekey_backup(&old_path, &new_path) {
        return Err(
            "Could not move backup files to the new folder key (files may be locked) — repair cancelled, nothing changed."
                .into(),
        );
    }
    synclog::write(&format!("  [REPAIR] {} -> {}", old_path, new_path));
    cfg.junctions[idx].source_path = new_path.clone();
    cfg.junctions[idx].volume_id = None; // save_config will re-populate fresh volume GUID
    cfg.junctions[idx].waiting_since = None;
    if !config::save_config(&cfg) {
        return Err("Could not save the config — repair NOT saved.".into());
    }
    health::clear_folder_problem(&old_path);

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

pub fn try_get_config() -> Result<ConfigView, String> {
    let cfg = config::try_load_config()?;
    Ok(ConfigView {
        sync_interval_minutes: cfg.sync_interval_minutes,
        max_versions: cfg.max_versions,
        excluded_names: cfg.excluded_names,
        folder_count: cfg.junctions.len(),
        right_click_enabled: is_rightclick_enabled(),
    })
}

/// Update sync interval (1..=44640 minutes, matching Task Scheduler's 31-day cap).
/// Returns `(minutes, task_registered)`. If task registration fails, restores the
/// previous interval in config and reports honestly if restoring config also fails.
pub fn set_interval(minutes: i32, register_task: bool) -> Result<(i32, bool), String> {
    set_interval_with_register(minutes, |m| {
        if register_task {
            sync::register_sync_task(m)
        } else {
            true
        }
    })
}

pub(crate) fn set_interval_with_register(
    minutes: i32,
    register_fn: impl FnOnce(i32) -> bool,
) -> Result<(i32, bool), String> {
    if !(1..=44640).contains(&minutes) {
        return Err("Interval must be between 1 and 44640 minutes (31 days max).".into());
    }
    let mut cfg = config::load_config();
    if cfg.unread {
        return Err(config::unread_msg().into());
    }
    let old_minutes = cfg.sync_interval_minutes;
    cfg.sync_interval_minutes = minutes;
    if !config::save_config(&cfg) {
        return Err(
            "Config could not be saved (disk full or cloud drive lock?) — interval NOT changed."
                .into(),
        );
    }
    let registered = register_fn(minutes);
    if !registered {
        cfg.sync_interval_minutes = old_minutes;
        if !config::save_config(&cfg) {
            return Err(format!(
                "Failed to register the scheduled task, and could not restore the previous interval ({} minute(s)) in config — config still has {} minute(s) while the schedule was NOT updated.",
                old_minutes, minutes
            ));
        }
    }
    Ok((minutes, registered))
}

pub fn set_max_versions(n: i32) -> Result<i32, String> {
    if n < 1 {
        return Err("Max versions must be 1 or more.".into());
    }
    let mut cfg = config::load_config();
    if cfg.unread {
        return Err(config::unread_msg().into());
    }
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
    if cfg.unread {
        return Err(config::unread_msg().into());
    }
    cfg.excluded_names = cleaned.clone();
    if !config::save_config(&cfg) {
        return Err("Config could not be saved — exclusions NOT changed.".into());
    }
    Ok(cleaned)
}

pub fn export_config(out_path: &Path) -> Result<usize, String> {
    let mut cfg = config::load_config();
    if cfg.unread {
        return Err(config::unread_msg().into());
    }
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
    if config::is_newer_format(clean) {
        return Err("This file was made by a newer version of LRGEX Restore. Please update LRGEX Restore first. Nothing was changed.".into());
    }
    let val: serde_json::Value = serde_json::from_str(clean)
        .map_err(|_| "Could not read configuration file. Invalid format.".to_string())?;
    let has_junctions_array = val
        .as_object()
        .and_then(|o| o.get("Junctions"))
        .and_then(|v| v.as_array())
        .is_some();
    if !has_junctions_array {
        return Err("Could not read configuration file. Invalid format.".to_string());
    }
    let cfg: Config = serde_json::from_value(val)
        .map_err(|_| "Could not read configuration file. Invalid format.".to_string())?;

    let prev_cfg = config::try_load_config().ok();
    let prev_interval = prev_cfg.as_ref().map(|c| c.sync_interval_minutes);

    // If the current home's folder list cannot be read, preserve any damaged
    // junction-config.json / .bak under a dated filename before replacing it.
    let archived = if prev_cfg.is_none() {
        Some(config::archive_unreadable_config()?)
    } else {
        None
    };
    let count = cfg.junctions.len();
    if !config::save_config(&cfg) {
        if let Some(ref a) = archived {
            a.rollback();
        }
        return Err(
            "Import parsed but could not be saved (disk full or cloud drive lock?) — NOTHING changed."
                .into(),
        );
    }

    if prev_interval != Some(cfg.sync_interval_minutes)
        && !sync::register_sync_task(cfg.sync_interval_minutes)
    {
        return Err(format!(
            "Configuration imported ({} folder(s)), but failed to register the scheduled task for {} minute(s) — schedule NOT applied.",
            count, cfg.sync_interval_minutes
        ));
    }

    Ok(count)
}

// ==================== RIGHT-CLICK & INIT HOME ====================

pub fn is_rightclick_enabled() -> bool {
    #[cfg(debug_assertions)]
    if let Some(st) = config::test_os_seam::load() {
        return st.right_click_enabled;
    }
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Classes\Directory\shell\LRGEXRestore")
        .is_ok()
}

fn get_rightclick_exe() -> Option<String> {
    #[cfg(debug_assertions)]
    if let Some(st) = config::test_os_seam::load() {
        return st.right_click_exe;
    }
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Classes\Directory\shell\LRGEXRestore")
        .ok()
        .and_then(|k| k.get_value::<String, _>("Icon").ok())
        .filter(|s| !s.is_empty())
}

fn get_rightclick_command() -> Option<String> {
    #[cfg(debug_assertions)]
    if let Some(st) = config::test_os_seam::load() {
        return st
            .right_click_exe
            .map(|exe| format!("\"{}\" -link \"%V\"", exe));
    }
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Classes\Directory\shell\LRGEXRestore\command")
        .ok()
        .and_then(|k| k.get_value::<String, _>("").ok())
        .filter(|s| !s.is_empty())
}

fn rightclick_points_to_home(old_home: &Path) -> bool {
    let exe_str = get_rightclick_exe().or_else(|| {
        get_rightclick_command().and_then(|cmd| {
            let trimmed = cmd.trim();
            if let Some(rest) = trimmed.strip_prefix('"') {
                rest.split('"').next().map(|s| s.to_string())
            } else {
                trimmed.split_whitespace().next().map(|s| s.to_string())
            }
        })
    });
    let Some(exe) = exe_str else {
        return false;
    };
    let old_exe = old_home.join("LRGEXRestore.exe");
    if config::same_path(&exe, &old_exe.to_string_lossy()) {
        return true;
    }
    Path::new(&exe)
        .parent()
        .map(|p| config::same_path(&p.to_string_lossy(), &old_home.to_string_lossy()))
        .unwrap_or(false)
}

pub fn set_rightclick_enabled(enable: bool, exe_override: Option<&Path>) -> bool {
    let exe = exe_override
        .map(|p| p.to_string_lossy().to_string())
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .map(|p| p.to_string_lossy().to_string())
        })
        .unwrap_or_default();

    #[cfg(debug_assertions)]
    if let Some(mut st) = config::test_os_seam::load() {
        if enable {
            if st.fail_right_click || exe.is_empty() {
                // Simulate a half-written key so tests prove the failed step itself is undone.
                st.right_click_enabled = true;
                st.right_click_exe = None;
                let _ = config::test_os_seam::save(&st);
                return false;
            }
            st.right_click_enabled = true;
            st.right_click_exe = Some(exe);
            return config::test_os_seam::save(&st).is_ok() && is_rightclick_enabled();
        } else {
            if st.fail_right_click {
                // Simulate a half-finished removal so tests prove the failed step itself is undone.
                st.right_click_exe = None;
                let _ = config::test_os_seam::save(&st);
                return true;
            }
            st.right_click_enabled = false;
            st.right_click_exe = None;
            let _ = config::test_os_seam::save(&st);
            return is_rightclick_enabled();
        }
    }

    let sep = std::path::MAIN_SEPARATOR;
    let shell_path = format!("Software{}Classes{}Directory{}shell", sep, sep, sep);
    let shell = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .create_subkey(&shell_path)
        .map(|(k, _)| k);
    if enable {
        if exe.is_empty() {
            return false;
        }
        let prev_existed = is_rightclick_enabled();
        let prev_icon = get_rightclick_exe();
        let prev_cmd = get_rightclick_command();

        let Ok(shell) = shell else {
            return false;
        };
        let restore_prev = || {
            if prev_existed {
                if let Ok((key, _)) = shell.create_subkey("LRGEXRestore") {
                    let _ = key.set_value("", &"Add to LRGEX Restore");
                    if let Some(ref ic) = prev_icon {
                        let _ = key.set_value("Icon", ic);
                    }
                    if let Some(ref c) = prev_cmd {
                        if let Ok((cmd, _)) = key.create_subkey("command") {
                            let _ = cmd.set_value("", c);
                        }
                    }
                }
            } else {
                let _ = shell.delete_subkey_all("LRGEXRestore");
            }
        };

        let Ok((key, _)) = shell.create_subkey("LRGEXRestore") else {
            return false;
        };
        if key.set_value("", &"Add to LRGEX Restore").is_err()
            || key.set_value("Icon", &exe).is_err()
        {
            restore_prev();
            return false;
        }
        let Ok((cmd, _)) = key.create_subkey("command") else {
            restore_prev();
            return false;
        };
        let cmd_str = format!("\"{}\" -link \"%V\"", exe);
        if cmd.set_value("", &cmd_str).is_err() {
            restore_prev();
            return false;
        }
        // Verify the command entry was really written with the expected target.
        let verified = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey(r"Software\Classes\Directory\shell\LRGEXRestore\command")
            .ok()
            .and_then(|k| k.get_value::<String, _>("").ok())
            .map(|v| v == cmd_str)
            .unwrap_or(false);
        if !verified || !is_rightclick_enabled() {
            restore_prev();
            return false;
        }
        return true;
    } else if let Ok(shell) = shell {
        let _ = shell.delete_subkey_all("LRGEXRestore");
    }
    is_rightclick_enabled()
}

/// Returns `true` when `dir` is an existing LRGEX Restore home: contains the
/// `.lrgex\home` marker, `junction-config.json`, `junction-config.json.bak`,
/// or real LRGEX backup archives (`backup/<key>/<key>.tar.zst` or `_versions`).
pub fn is_existing_home(dir: &Path) -> bool {
    let lrgex = dir.join(".lrgex");
    config::file_present_or_blocked(&lrgex.join("home"))
        || config::file_present_or_blocked(&lrgex.join("junction-config.json"))
        || config::file_present_or_blocked(&lrgex.join("junction-config.json.bak"))
        || config::home_has_backups(dir)
}

/// Detect whether `picked` (or `picked\LRGEX-Restore`) already holds an
/// existing LRGEX Restore backup home (e.g. after a Windows reinstall).
pub fn detect_existing_home(picked: &Path) -> Option<PathBuf> {
    if is_existing_home(picked) {
        return Some(picked.to_path_buf());
    }
    let sub = picked.join("LRGEX-Restore");
    if is_existing_home(&sub) {
        return Some(sub);
    }
    None
}

const MAX_HOME_SEARCH_DEPTH: usize = 3;
const MAX_HOME_SEARCH_DIRS: usize = 2_000;
const MAX_HOME_SEARCH_MS: u64 = 1_500;

/// Read-only breadth-first search below `root` for existing LRGEX Restore homes
/// (any folder name matching `is_existing_home`).
/// - Searches at most 3 levels deep below `root` (depth 1..=3).
/// - Bounded by folder count and wall-clock time so huge folders never freeze setup.
/// - Never descends into a home once found (so a nested home is never a second hit).
/// - Never follows symbolic links or directory junctions, while still descending
///   into cloud-drive reparse-point folders (OneDrive, iCloud, etc., where
///   `FileType::is_symlink()` is `false` and `FileType::is_dir()` is `true`).
pub fn find_existing_homes_below(root: &Path) -> Vec<PathBuf> {
    if !root.is_dir() || is_existing_home(root) {
        return Vec::new();
    }

    let deadline =
        std::time::Instant::now() + std::time::Duration::from_millis(MAX_HOME_SEARCH_MS);
    let mut visited_dirs: usize = 0;
    let mut found: Vec<PathBuf> = Vec::new();
    let mut queue: std::collections::VecDeque<(PathBuf, usize)> =
        std::collections::VecDeque::new();
    queue.push_back((root.to_path_buf(), 0));

    while let Some((dir, depth)) = queue.pop_front() {
        if depth >= MAX_HOME_SEARCH_DEPTH {
            continue;
        }
        if visited_dirs >= MAX_HOME_SEARCH_DIRS || std::time::Instant::now() >= deadline {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };

        let mut subdirs: Vec<PathBuf> = Vec::new();
        for entry in rd.flatten() {
            if visited_dirs >= MAX_HOME_SEARCH_DIRS || std::time::Instant::now() >= deadline {
                break;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_dir() {
                continue;
            }
            if entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(".lrgex")
            {
                continue;
            }
            subdirs.push(entry.path());
        }
        subdirs.sort_by_key(|p| p.to_string_lossy().to_ascii_lowercase());

        for sub in subdirs {
            if visited_dirs >= MAX_HOME_SEARCH_DIRS || std::time::Instant::now() >= deadline {
                break;
            }
            visited_dirs += 1;
            if is_existing_home(&sub) {
                if !found
                    .iter()
                    .any(|p| config::same_path(&p.to_string_lossy(), &sub.to_string_lossy()))
                {
                    found.push(sub);
                }
                continue;
            }
            if depth + 1 < MAX_HOME_SEARCH_DEPTH {
                queue.push_back((sub, depth + 1));
            }
        }
    }

    found
}

/// Parse `(major, minor, patch, 0)` from this crate's `CARGO_PKG_VERSION`.
pub fn current_app_version() -> (u16, u16, u16, u16) {
    let mut parts = env!("CARGO_PKG_VERSION")
        .split('.')
        .map(|s| s.parse::<u16>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    (major, minor, patch, 0)
}

/// Read the Win32 `VS_FIXEDFILEINFO` file version `(major, minor, patch, build)`
/// embedded in a Windows executable (via `version.dll`). Returns `None` if the
/// file cannot be read or carries no version resource.
#[cfg(windows)]
pub fn read_exe_version(path: &Path) -> Option<(u16, u16, u16, u16)> {
    use std::os::windows::ffi::OsStrExt;

    #[repr(C)]
    struct VsFixedFileInfo {
        dw_signature: u32,
        dw_struc_version: u32,
        dw_file_version_ms: u32,
        dw_file_version_ls: u32,
        dw_product_version_ms: u32,
        dw_product_version_ls: u32,
        dw_file_flags_mask: u32,
        dw_file_flags: u32,
        dw_file_os: u32,
        dw_file_type: u32,
        dw_file_subtype: u32,
        dw_file_date_ms: u32,
        dw_file_date_ls: u32,
    }

    #[link(name = "version")]
    extern "system" {
        fn GetFileVersionInfoSizeW(lptstr_filename: *const u16, lpdw_handle: *mut u32) -> u32;
        fn GetFileVersionInfoW(
            lptstr_filename: *const u16,
            dw_handle: u32,
            dw_len: u32,
            lp_data: *mut std::ffi::c_void,
        ) -> i32;
        fn VerQueryValueW(
            p_block: *const std::ffi::c_void,
            lp_sub_block: *const u16,
            lplp_buffer: *mut *const std::ffi::c_void,
            pu_len: *mut u32,
        ) -> i32;
    }

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut handle: u32 = 0;
    let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle) };
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let ok = unsafe {
        GetFileVersionInfoW(
            wide.as_ptr(),
            0,
            size,
            buf.as_mut_ptr() as *mut std::ffi::c_void,
        )
    };
    if ok == 0 {
        return None;
    }
    let root: [u16; 2] = [b'\\' as u16, 0];
    let mut ptr: *const std::ffi::c_void = std::ptr::null();
    let mut len: u32 = 0;
    let qok = unsafe {
        VerQueryValueW(
            buf.as_ptr() as *const std::ffi::c_void,
            root.as_ptr(),
            &mut ptr,
            &mut len,
        )
    };
    if qok == 0 || ptr.is_null() || (len as usize) < std::mem::size_of::<VsFixedFileInfo>() {
        return None;
    }
    let info = unsafe { std::ptr::read_unaligned(ptr as *const VsFixedFileInfo) };
    if info.dw_signature != 0xFEEF_04BD {
        return None;
    }
    let major = (info.dw_file_version_ms >> 16) as u16;
    let minor = (info.dw_file_version_ms & 0xFFFF) as u16;
    let patch = (info.dw_file_version_ls >> 16) as u16;
    let build = (info.dw_file_version_ls & 0xFFFF) as u16;
    Some((major, minor, patch, build))
}

#[cfg(not(windows))]
pub fn read_exe_version(_path: &Path) -> Option<(u16, u16, u16, u16)> {
    None
}

pub(crate) fn should_copy_exe(cur_exe: &Path, dest_exe: &Path) -> bool {
    if config::same_path(&cur_exe.to_string_lossy(), &dest_exe.to_string_lossy()) {
        return false;
    }
    if !dest_exe.exists() || dest_exe.is_dir() {
        return true;
    }
    match read_exe_version(dest_exe) {
        Some(dest_ver) if dest_ver >= current_app_version() => false,
        _ => true,
    }
}

fn is_file_in_use_error(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(5) | Some(32) | Some(33))
}

#[cfg(windows)]
fn move_file_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let src_w: Vec<u16> = src
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dst_w: Vec<u16> = dst
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let ok = unsafe {
        MoveFileExW(
            src_w.as_ptr(),
            dst_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn move_file_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::rename(src, dst)
}

/// Copy `cur_exe` into `dest_exe` via a same-directory temporary file and atomic
/// rename. If `dest_exe` already exists (an older exe being updated), keeps a
/// temporary backup copy so the caller can restore it verbatim if a later init
/// step fails. Never leaves a stray `.tmp` file behind on failure.
pub(crate) fn copy_exe_atomic(cur_exe: &Path, dest_exe: &Path) -> Result<Option<PathBuf>, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    if dest_exe.is_dir() {
        return Err(format!(
            "Could not copy executable to '{}': destination is a directory.",
            dest_exe.display()
        ));
    }

    let parent = dest_exe.parent().unwrap_or_else(|| Path::new("."));
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();

    let prev_backup = if dest_exe.is_file() {
        let bak_tmp = parent.join(format!(".LRGEXRestore.prev.{}.{}.tmp", pid, seq));
        if let Err(e) = std::fs::copy(dest_exe, &bak_tmp) {
            let _ = std::fs::remove_file(&bak_tmp);
            if is_file_in_use_error(&e) {
                return Err(format!(
                    "Could not update '{}' because LRGEX Restore is currently running or the file is in use. Please close LRGEX Restore and try again.",
                    dest_exe.display()
                ));
            }
            return Err(format!(
                "Could not copy executable to '{}': {}",
                dest_exe.display(),
                e
            ));
        }
        Some(bak_tmp)
    } else {
        None
    };

    let tmp_exe = parent.join(format!(".LRGEXRestore.{}.{}.tmp", pid, seq));
    if let Err(e) = std::fs::copy(cur_exe, &tmp_exe) {
        let _ = std::fs::remove_file(&tmp_exe);
        if let Some(ref b) = prev_backup {
            let _ = std::fs::remove_file(b);
        }
        return Err(format!(
            "Could not copy executable to '{}': {}",
            dest_exe.display(),
            e
        ));
    }

    if let Err(e) = move_file_replace(&tmp_exe, dest_exe) {
        let _ = std::fs::remove_file(&tmp_exe);
        if let Some(ref b) = prev_backup {
            let _ = std::fs::remove_file(b);
        }
        if dest_exe.is_file() && is_file_in_use_error(&e) {
            return Err(format!(
                "Could not update '{}' because LRGEX Restore is currently running or the file is in use. Please close LRGEX Restore and try again.",
                dest_exe.display()
            ));
        }
        return Err(format!(
            "Could not copy executable to '{}': {}",
            dest_exe.display(),
            e
        ));
    }

    Ok(prev_backup)
}

const INIT_WITH_ENV_HOME_ERR: &str =
    "Cannot run 'init' while LRGEX_RESTORE_HOME is set. Unset LRGEX_RESTORE_HOME and try again.";

/// Pure read-only planning for `init`: resolves `<picked>`, checks for an
/// existing home at `<picked>` or `<picked>\LRGEX-Restore`, and detects whether
/// this PC is already configured with a different home. Touches nothing on disk
/// or in the registry.
pub fn plan_init(picked: &Path, direct: bool) -> Result<InitPlan, String> {
    if std::env::var_os("LRGEX_RESTORE_HOME").is_some() {
        return Err(INIT_WITH_ENV_HOME_ERR.into());
    }
    if picked.to_string_lossy().trim().is_empty() {
        return Err("Destination folder path is empty.".into());
    }
    let norm_picked = normalize_user_path(&picked.to_string_lossy());
    if norm_picked.as_os_str().is_empty() {
        return Err("Destination folder path is empty.".into());
    }

    let (target_home, reconnected) = if let Some(existing) = detect_existing_home(&norm_picked) {
        (existing, true)
    } else if direct {
        (norm_picked.clone(), false)
    } else {
        (norm_picked.join("LRGEX-Restore"), false)
    };

    let switching_from = config::canonical_home().filter(|cur| {
        !cur.as_os_str().is_empty()
            && !config::same_path(&cur.to_string_lossy(), &target_home.to_string_lossy())
    });

    Ok(InitPlan {
        picked: norm_picked,
        target_home,
        reconnected,
        switching_from,
    })
}

struct InitFsRollback {
    created_dirs: Vec<PathBuf>,
    created_files: Vec<PathBuf>,
    replaced_exe_backup: Option<(PathBuf, PathBuf)>,
}

impl InitFsRollback {
    fn new() -> Self {
        Self {
            created_dirs: Vec::new(),
            created_files: Vec::new(),
            replaced_exe_backup: None,
        }
    }

    fn record_missing_dirs_for(&mut self, leaf: &Path) {
        let mut missing = Vec::new();
        let mut cur = leaf;
        while !cur.exists() {
            missing.push(cur.to_path_buf());
            match cur.parent() {
                Some(p) if !p.as_os_str().is_empty() && p != cur => cur = p,
                _ => break,
            }
        }
        missing.reverse();
        for d in missing {
            if !self.created_dirs.iter().any(|existing| existing == &d) {
                self.created_dirs.push(d);
            }
        }
    }

    fn commit(&mut self) {
        if let Some((_, ref bak)) = self.replaced_exe_backup {
            let _ = std::fs::remove_file(bak);
        }
        self.replaced_exe_backup = None;
        self.created_files.clear();
        self.created_dirs.clear();
    }

    fn rollback(&mut self) {
        if let Some((ref dest, ref bak)) = self.replaced_exe_backup {
            let _ = move_file_replace(bak, dest);
            let _ = std::fs::remove_file(bak);
        }
        for f in self.created_files.iter().rev() {
            let _ = std::fs::remove_file(f);
        }
        // Only remove empty directories that THIS init call created (never remove_dir_all).
        for d in self.created_dirs.iter().rev() {
            let _ = std::fs::remove_dir(d);
        }
        self.replaced_exe_backup = None;
        self.created_files.clear();
        self.created_dirs.clear();
    }
}

/// Initialize (or reconnect) a cloud backup home directory for the CLI.
/// - Never deletes any pre-existing file or folder.
/// - Never overwrites a newer (or equal-version) `LRGEXRestore.exe` in the home.
/// - Checks and copies everything first, registers schedule & right-click next,
///   and writes the `HomePath` registry entry LAST.
/// - Rolls back any changes made by this call if any step fails, leaving the PC
///   and both homes as before.
/// Note: GUI first-run setup (`gui::setup_home`) remains separate and untouched.
pub fn init_home(picked: &Path, opts: &InitOptions) -> Result<InitResult, String> {
    if opts.write_system_hooks && std::env::var_os("LRGEX_RESTORE_HOME").is_some() {
        return Err(INIT_WITH_ENV_HOME_ERR.into());
    }
    if picked.to_string_lossy().trim().is_empty() {
        return Err("Destination folder path is empty.".into());
    }
    let norm_picked = normalize_user_path(&picked.to_string_lossy());
    if norm_picked.as_os_str().is_empty() {
        return Err("Destination folder path is empty.".into());
    }

    let (home, reconnected) = if opts.detect_existing {
        if let Some(existing) = detect_existing_home(&norm_picked) {
            (existing, true)
        } else if opts.direct {
            (norm_picked, false)
        } else {
            (norm_picked.join("LRGEX-Restore"), false)
        }
    } else if opts.direct {
        let already = is_existing_home(&norm_picked);
        (norm_picked, already)
    } else {
        let target = norm_picked.join("LRGEX-Restore");
        let already = is_existing_home(&target);
        (target, already)
    };

    if home.exists() && !home.is_dir() {
        return Err(format!(
            "Could not create home directory '{}': path is an existing file.",
            home.display()
        ));
    }

    #[cfg(debug_assertions)]
    let seam_active = config::test_os_seam::active_path().is_some();
    #[cfg(not(debug_assertions))]
    let seam_active = false;

    let allow_hooks = opts.write_system_hooks;

    // Snapshot previous OS hook state BEFORE modifying anything so any failure
    // restores the PC to its exact prior state.
    #[cfg(debug_assertions)]
    let prev_seam_state = if allow_hooks && seam_active {
        config::test_os_seam::load()
    } else {
        None
    };

    let prev_home = if allow_hooks {
        config::canonical_home()
    } else {
        None
    };
    let switched_from = prev_home
        .as_ref()
        .filter(|cur| {
            !cur.as_os_str().is_empty()
                && !config::same_path(&cur.to_string_lossy(), &home.to_string_lossy())
        })
        .map(|p| p.to_string_lossy().to_string());

    let prev_task_existed = if allow_hooks && !seam_active {
        crate::health::task_exists()
    } else {
        false
    };
    let prev_task_interval = if allow_hooks && !seam_active && prev_task_existed {
        prev_home
            .as_ref()
            .and_then(|h| config::peek_config_for_init(h).ok())
            .map(|(_, iv)| iv)
            .unwrap_or(1440)
    } else {
        1440
    };
    let prev_rc_exe = if allow_hooks && !seam_active && is_rightclick_enabled() {
        get_rightclick_exe()
    } else {
        None
    };

    let mut fs_rb = InitFsRollback::new();

    // 1. Create target home directory (tracking newly created dirs for rollback).
    fs_rb.record_missing_dirs_for(&home);
    if let Err(e) = std::fs::create_dir_all(&home) {
        fs_rb.rollback();
        return Err(format!(
            "Could not create home directory '{}': {}",
            home.display(),
            e
        ));
    }

    // 2. Check & atomically copy LRGEXRestore.exe ONLY when missing or older.
    let dest_exe = home.join("LRGEXRestore.exe");
    let mut exe_updated = false;
    if opts.copy_exe {
        let cur_exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                fs_rb.rollback();
                return Err(format!("Could not locate current executable: {}", e));
            }
        };
        if should_copy_exe(&cur_exe, &dest_exe) {
            let existed_before = dest_exe.is_file();
            match copy_exe_atomic(&cur_exe, &dest_exe) {
                Ok(prev_bak) => {
                    exe_updated = true;
                    if let Some(bak) = prev_bak {
                        fs_rb.replaced_exe_backup = Some((dest_exe.clone(), bak));
                    } else if !existed_before {
                        fs_rb.created_files.push(dest_exe.clone());
                    }
                }
                Err(msg) => {
                    fs_rb.rollback();
                    return Err(msg);
                }
            }
        }
    }

    // 3. Create .lrgex directory and home marker (only if missing).
    let lrgex_dir = home.join(".lrgex");
    fs_rb.record_missing_dirs_for(&lrgex_dir);
    if let Err(e) = std::fs::create_dir_all(&lrgex_dir) {
        fs_rb.rollback();
        return Err(format!(
            "Could not create '{}': {}",
            lrgex_dir.display(),
            e
        ));
    }

    let marker_path = lrgex_dir.join("home");
    if !config::file_present_or_blocked(&marker_path) {
        if let Err(e) = std::fs::write(&marker_path, "LRGEX Restore Home") {
            fs_rb.rollback();
            return Err(format!("Could not write home marker: {}", e));
        }
        fs_rb.created_files.push(marker_path);
    }

    // 4. Create default junction-config.json ONLY for a genuinely new empty home
    //    (never when a config, .bak, or real LRGEX backups already exist).
    let cfg_path = lrgex_dir.join("junction-config.json");
    let bak_path = lrgex_dir.join("junction-config.json.bak");
    if !config::file_present_or_blocked(&cfg_path)
        && !config::file_present_or_blocked(&bak_path)
        && !config::home_has_backups(&home)
    {
        let data = match serde_json::to_string_pretty(&Config::default()) {
            Ok(d) => d,
            Err(e) => {
                fs_rb.rollback();
                return Err(format!("Failed to serialize default config: {}", e));
            }
        };
        if let Err(e) = config::write_atomic(&cfg_path, &data, false) {
            fs_rb.rollback();
            return Err(format!("Failed to write default config: {}", e));
        }
        fs_rb.created_files.push(cfg_path);
    }

    // 5. Pure read-only peek of the folder list (never repairs/mutates disk yet).
    let (existing_folders, interval_minutes, list_unreadable) =
        match config::peek_config_for_init(&home) {
            Ok((count, iv)) => (Some(count), iv, false),
            Err(_) => (None, 0, true),
        };

    // Refuse to switch away from an existing home if the new home's folder list
    // cannot be read right now (connecting with an unreadable list is allowed
    // ONLY when there is no other home configured).
    if list_unreadable {
        if let Some(ref old_home) = switched_from {
            fs_rb.rollback();
            return Err(format!(
                "Cannot switch from '{}' to '{}' because the new home's folder list cannot be read right now. Nothing was changed.",
                old_home,
                home.display()
            ));
        }
    }

    // 6. OS hooks — schedule, then right-click, then registry HomePath LAST.
    //    If any step fails, undo the failed step itself as well as all earlier
    //    hooks and newly created files so the PC and both homes stay as before.
    let mut schedule_registered = false;
    let mut right_click_enabled = false;
    let mut task_modified = false;
    let mut rc_modified = false;

    let rollback_hooks = |task_mod: bool, rc_mod: bool, reg_mod: bool| {
        #[cfg(debug_assertions)]
        if let Some(ref st) = prev_seam_state {
            let _ = config::test_os_seam::save(st);
            return;
        }
        if reg_mod {
            if let Some(ref old_home) = prev_home {
                let _ = config::try_set_canonical_home(old_home);
            } else {
                config::clear_canonical_home();
            }
        }
        if rc_mod {
            if let Some(ref old_exe) = prev_rc_exe {
                let _ = set_rightclick_enabled(true, Some(Path::new(old_exe)));
            } else {
                let _ = set_rightclick_enabled(false, None);
            }
        }
        if task_mod {
            if prev_task_existed {
                if let Some(ref old_home) = prev_home {
                    let _ = sync::register_sync_task_for_home(old_home, prev_task_interval);
                }
            } else {
                let _ = sync::unregister_sync_task();
            }
        }
    };

    if allow_hooks {
        // 6a. Scheduled task:
        // - Register for the new home when wanted and the list is readable.
        // - When switching homes with no schedule wanted, remove the old task
        //   so backups do not keep running against the old home.
        if opts.register_schedule && !list_unreadable {
            if !sync::register_sync_task_for_home(&home, interval_minutes) {
                rollback_hooks(true, false, false);
                fs_rb.rollback();
                return Err("Failed to register the scheduled backup task.".into());
            }
            schedule_registered = true;
            task_modified = true;
        } else if !opts.register_schedule
            && switched_from.is_some()
            && crate::health::task_exists()
        {
            if !sync::unregister_sync_task() {
                rollback_hooks(true, false, false);
                fs_rb.rollback();
                return Err("Failed to remove the previous home's scheduled backup task.".into());
            }
            task_modified = true;
        }

        // 6b. Right-click Explorer menu:
        // - Enable pointing at `<home>\LRGEXRestore.exe` when wanted.
        // - When switching homes with no right-click wanted, remove the old
        //   entry if it points to the old home.
        if opts.enable_right_click {
            if !set_rightclick_enabled(true, Some(&dest_exe)) {
                rollback_hooks(task_modified, true, false);
                fs_rb.rollback();
                return Err("Failed to enable the Explorer right-click menu.".into());
            }
            right_click_enabled = true;
            rc_modified = true;
        } else if let Some(ref old_home_str) = switched_from {
            if is_rightclick_enabled() && rightclick_points_to_home(Path::new(old_home_str)) {
                if set_rightclick_enabled(false, None) {
                    rollback_hooks(task_modified, true, false);
                    fs_rb.rollback();
                    return Err(
                        "Failed to remove the previous home's Explorer right-click menu.".into(),
                    );
                }
                rc_modified = true;
            }
        }

        // 6c. Registry HomePath + per-PC old-backups list — ONE shared connect path,
        //     ALWAYS written LAST and verified on readback.
        if let Err(e) = config::connect_home(&home, None) {
            rollback_hooks(task_modified, rc_modified, true);
            fs_rb.rollback();
            return Err(e);
        }
    }

    // All steps succeeded — commit filesystem changes (remove temp exe backup).
    fs_rb.commit();

    if allow_hooks {
        #[cfg(test)]
        if config::has_test_home_override() {
            config::set_test_home_override(Some(home.clone()));
        } else {
            config::set_home_override(Some(home.clone()));
        }
        #[cfg(not(test))]
        config::set_home_override(Some(home.clone()));
        crate::lr_path::ensure(&home);
    } else {
        #[cfg(test)]
        config::set_test_home_override(Some(home.clone()));
        #[cfg(not(test))]
        config::set_home_override(Some(home.clone()));
    }

    Ok(InitResult {
        home: home.to_string_lossy().to_string(),
        exe_path: dest_exe.to_string_lossy().to_string(),
        reconnected,
        switched_from,
        existing_folders,
        list_unreadable,
        exe_updated,
        schedule_registered,
        right_click_enabled,
    })
}

// ==================== UNIT TESTS ====================

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes tests that invoke `sync::run_migration_check()`, which uses a
    /// process-wide non-blocking `MIGRATION_LOCK.try_lock()` in production.
    static MIGRATION_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
            sync::set_test_task_register_result(None);
            config::set_test_now_secs(None);
            config::set_test_system_drive(None);
            config::set_test_volume_guids(None);
            config::set_test_home_override(None);
            config::reset_test_unread_log_state();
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
                    waiting_since: None,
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
        assert_eq!(try_list_report().unwrap().folders.len(), 1);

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

        let view = try_get_config().unwrap();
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
        assert_eq!(try_list_report().unwrap().folders.len(), 0);
    }

    #[test]
    fn test_repair_folder_rekeys_backup_and_updates_config() {
        let _pair_guard = sync::acquire_pair_lock(30_000).expect("test pair lock");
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
        let cloud_root = th.sources.join("CloudDrive");
        std::fs::create_dir_all(&cloud_root).unwrap();

        let opts = InitOptions {
            direct: false,
            detect_existing: true,
            register_schedule: false,
            enable_right_click: false,
            copy_exe: false,
            write_system_hooks: false,
        };

        // First init creates cloud_root\LRGEX-Restore
        let r1 = init_home(&cloud_root, &opts).expect("first init");
        assert!(!r1.reconnected);
        assert_eq!(r1.existing_folders, Some(0));
        assert!(!r1.list_unreadable);
        let expected_home = cloud_root.join("LRGEX-Restore");
        assert!(expected_home.join(".lrgex").join("home").exists());
        assert!(expected_home.join(".lrgex").join("junction-config.json").exists());

        // Add a folder, then re-init the parent dir — should detect & reconnect!
        let sample = th.sources.join("GameA");
        std::fs::create_dir_all(&sample).unwrap();
        let _ = add_folder_config(&sample.to_string_lossy(), true, false).unwrap();

        let r2 = init_home(&cloud_root, &opts).expect("reconnect init");
        assert!(r2.reconnected);
        assert_eq!(r2.existing_folders, Some(1));
        assert!(!r2.list_unreadable);
    }

    #[test]
    fn test_init_home_reports_error_when_exe_copy_fails() {
        let th = TempHome::new("init_copy_err");
        let target = th.sources.join("BadHome");
        // Pre-create a directory at LRGEXRestore.exe so std::fs::copy fails deterministically.
        std::fs::create_dir_all(target.join("LRGEXRestore.exe")).unwrap();

        let opts = InitOptions {
            direct: true,
            detect_existing: false,
            register_schedule: false,
            enable_right_click: false,
            copy_exe: true,
            write_system_hooks: false,
        };
        let err = init_home(&target, &opts).expect_err("copy over directory must fail");
        assert!(
            err.contains("Could not copy executable"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn test_short_83_path_matches_long_path_and_pair_key() {
        let th = TempHome::new("short83");
        let long_dir = th.sources.join("LongFolderNameForShortPathTest");
        std::fs::create_dir_all(&long_dir).unwrap();
        let long_str = pathutil::expand_short_path(&long_dir.to_string_lossy());

        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

            let wide: Vec<u16> = std::ffi::OsStr::new(&long_str)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let mut buf = vec![0u16; 512];
            let len = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
            assert!(len > 0, "GetShortPathNameW failed");
            let short_str = String::from_utf16_lossy(&buf[..len as usize]);

            assert_eq!(
                pathutil::expand_short_path(&short_str).to_lowercase(),
                long_str.to_lowercase()
            );
            assert!(config::same_path(&short_str, &long_str));
            assert_eq!(pathutil::contract(&short_str), pathutil::contract(&long_str));
            assert_eq!(config::pair_key(&short_str), config::pair_key(&long_str));

            // Non-existent child under a short path still resolves the existing ancestor
            let missing_short = format!("{}\\FutureSubdir", short_str);
            let missing_long = format!("{}\\FutureSubdir", long_str);
            assert_eq!(
                pathutil::expand_short_path(&missing_short).to_lowercase(),
                missing_long.to_lowercase()
            );
        }
    }

    #[test]
    fn test_already_tracked_folder_does_not_double_sync() {
        let th = TempHome::new("no_double_sync");
        let src = th.sources.join("GameNoDouble");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("slot.sav"), b"v1").unwrap();

        let first = add_folder(&src.to_string_lossy(), true, true, true).expect("first add");
        assert!(!first.already_tracked);
        assert!(first.sync_ok);
        assert!(list_versions_for_source(&first.path).is_empty());

        // Modify file, then run the findgames-confirm gate: add_folder_config
        // must report already_tracked=true so the caller skips syncing and
        // preserves existing settings without rotating a snapshot.
        std::fs::write(src.join("slot.sav"), b"v2-modified").unwrap();
        let second = add_folder_config(&src.to_string_lossy(), false, false).expect("second add");
        assert!(second.already_tracked);
        assert!(second.auto_restore, "existing auto_restore must be preserved");
        assert!(second.is_game, "existing is_game must be preserved");
        assert!(
            list_versions_for_source(&first.path).is_empty(),
            "already-tracked check must not trigger a second backup"
        );
    }

    #[test]
    fn test_migration_pending_marker_expires_after_7_days() {
        let _th = TempHome::new("mig_expiry");
        let marker = config::data_dir().join("migration-pending");

        sync::set_migration_pending();
        assert!(marker.exists());
        assert!(sync::migration_pending(), "fresh marker must be active");

        // Backdate marker mtime to 8 days ago — must expire and self-delete.
        let eight_days_ago = std::time::SystemTime::now()
            - std::time::Duration::from_secs(8 * 86_400);
        let f = std::fs::OpenOptions::new().write(true).open(&marker).unwrap();
        f.set_modified(eight_days_ago).unwrap();
        drop(f);

        assert!(
            !sync::migration_pending(),
            "marker older than 7 days must expire"
        );
        assert!(!marker.exists(), "expired marker file must be cleaned up");
    }

    /// Spawn a background thread that holds the process-wide Windows pair mutex
    /// until `release_tx` is dropped/sent. (Windows mutexes are re-entrant on
    /// the same thread, so lock contention MUST be held by another thread.)
    fn hold_pair_lock_on_other_thread() -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let _lock = sync::acquire_pair_lock(30_000).expect("bg thread acquire pair lock");
            let _ = locked_tx.send(());
            let _ = release_rx.recv();
        });
        locked_rx.recv().expect("wait for bg thread to acquire lock");
        (release_tx, handle)
    }

    #[test]
    fn test_repair_folder_refuses_while_lock_held_and_reloads_after_lock() {
        let th = TempHome::new("repair_lock");
        let old_dir = th.sources.join("old_drive").join("LockSaves");
        let new_dir = th.sources.join("new_drive").join("LockSaves");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();
        std::fs::write(old_dir.join("a.sav"), b"data").unwrap();

        let added = add_folder(&old_dir.to_string_lossy(), true, false, true).expect("add+sync");
        assert!(added.sync_ok);
        let old_backup = config::backup_file_for(&added.path);
        assert!(old_backup.exists());

        // Hold lock on another thread -> repair must fail without touching backup or config.
        let (release_tx, handle) = hold_pair_lock_on_other_thread();
        let err = repair_folder_with_timeout("LockSaves", &new_dir.to_string_lossy(), 150)
            .expect_err("repair must fail while pair lock is held");
        assert!(err.contains("sync is running"), "unexpected error: {}", err);
        assert!(old_backup.exists(), "backup must stay untouched on lock timeout");
        assert!(config::same_path(
            &config::load_config().junctions[0].source_path,
            &added.path
        ));

        drop(release_tx);
        handle.join().unwrap();

        // Once lock is released, repair succeeds and moves backup.
        let rep = repair_folder_with_timeout("LockSaves", &new_dir.to_string_lossy(), 30_000)
            .expect("repair after unlock");
        assert!(config::same_path(&rep.new_path, &new_dir.to_string_lossy()));
        assert!(config::backup_file_for(&rep.new_path).exists());
    }

    #[test]
    fn test_remove_with_delete_backup_during_sync_keeps_config_and_backup_intact() {
        let th = TempHome::new("remove_lock");
        let src = th.sources.join("BusyFolder");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("file.dat"), b"important").unwrap();

        let added = add_folder(&src.to_string_lossy(), true, false, true).expect("add+sync");
        assert!(added.sync_ok);
        let backup = config::backup_file_for(&added.path);
        assert!(backup.exists());

        // While sync lock is held, remove(--delete-backup) must fail BEFORE
        // touching config so neither config nor backup is left inconsistent.
        let (release_tx, handle) = hold_pair_lock_on_other_thread();
        let err = remove_folder_with_timeout("BusyFolder", true, 150)
            .expect_err("remove with delete_backup must fail while lock is held");
        assert!(err.contains("sync is running"), "unexpected error: {}", err);
        assert_eq!(
            config::load_config().junctions.len(),
            1,
            "folder must remain in config when delete-backup cannot take the lock"
        );
        assert!(backup.exists(), "backup archive must remain on disk");

        drop(release_tx);
        handle.join().unwrap();

        // Once lock is free, remove(--delete-backup) removes BOTH config and backup.
        let rem = remove_folder_with_timeout("BusyFolder", true, 30_000).expect("remove after unlock");
        assert!(rem.backup_deleted);
        assert_eq!(config::load_config().junctions.len(), 0);
        assert!(!backup.exists());
    }

    #[test]
    fn test_restore_precheck_skips_by_full_path_not_leaf_name() {
        let th = TempHome::new("skip_full_path");
        let game_a = th.sources.join("GameA").join("Saves");
        let game_b = th.sources.join("GameB").join("Saves");
        std::fs::create_dir_all(&game_a).unwrap();
        std::fs::create_dir_all(&game_b).unwrap();
        std::fs::write(game_b.join("progress.sav"), b"good-save-b").unwrap();

        // Only GameB/Saves has a backup; GameA/Saves shares leaf "Saves" and has NO backup.
        let added_b = add_folder(&game_b.to_string_lossy(), true, false, true).expect("backup B");
        assert!(added_b.sync_ok);
        std::fs::remove_file(game_b.join("progress.sav")).unwrap();

        let game_a_str = normalize_user_path(&game_a.to_string_lossy())
            .to_string_lossy()
            .to_string();
        let report = restore_targets_with_progress(&[game_a_str.clone(), added_b.path.clone()], |_, _, _| {});

        assert!(!report.aborted);
        assert_eq!(report.precheck_skipped.len(), 1);
        assert!(config::same_path(&report.precheck_skipped[0].path, &game_a_str));
        assert_eq!(report.ok_count, 1, "GameB/Saves must still be restored");
        assert_eq!(report.fail_count, 0);
        assert_eq!(
            std::fs::read(game_b.join("progress.sav")).unwrap(),
            b"good-save-b"
        );
    }

    #[test]
    fn test_should_apply_restore_progress_blocks_late_ticks() {
        assert!(should_apply_restore_progress(false, "Decompressing Saves..."));
        assert!(!should_apply_restore_progress(false, ""));
        assert!(!should_apply_restore_progress(true, "Decompressing Saves..."));
        assert!(!should_apply_restore_progress(true, ""));
    }

    #[test]
    fn test_link_folder_replaces_existing_entry_and_enables_auto_restore() {
        let th = TempHome::new("link_upsert");
        let src = th.sources.join("RightClickDir");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("doc.txt"), b"hello").unwrap();

        // Start with auto_restore = false (already tracked)
        let _ = add_folder_config(&src.to_string_lossy(), false, true).unwrap();
        assert!(!config::load_config().junctions[0].auto_restore);

        // Right-click -link on already tracked folder must match 1.7.5:
        // dedup/replace entry with auto_restore = true and sync immediately.
        let res = link_folder(&src.to_string_lossy()).expect("link_folder");
        assert!(res.already_tracked);
        assert!(res.sync_ok, "link sync failed: {}", res.message);
        let cfg = config::load_config();
        assert_eq!(cfg.junctions.len(), 1);
        assert!(cfg.junctions[0].auto_restore);
        assert!(!cfg.junctions[0].is_game);
    }

    #[cfg(windows)]
    fn win32_short_path(path: &str) -> String {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

        let wide: Vec<u16> = std::ffi::OsStr::new(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut buf = vec![0u16; 512];
        let len = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        assert!(len > 0, "GetShortPathNameW failed for {}", path);
        String::from_utf16_lossy(&buf[..len as usize])
    }

    #[test]
    #[cfg(windows)]
    fn test_v175_short_path_backup_migrates_for_restore_and_versions() {
        let th = TempHome::new("v175_short_mig");
        let game_dir = th.sources.join("LongGameDirectory175").join("Saves");
        std::fs::create_dir_all(&game_dir).unwrap();
        let long_str = pathutil::expand_short_path(&game_dir.to_string_lossy());
        let short_str = win32_short_path(&long_str);
        assert_ne!(
            short_str.to_lowercase(),
            long_str.to_lowercase(),
            "test requires a volume with 8.3 short names enabled"
        );

        let old_key = config::legacy_short_pair_key(&short_str);
        let new_key = config::pair_key(&long_str);
        assert_ne!(old_key, new_key, "1.7.5 short key and 1.8.0 long key must differ");

        // Build a 1.7.5-style backup archive (latest) and a snapshot version (older) under old_key.
        let old_bdir = th.home.join("backup").join(&old_key);
        let old_vdir = th.home.join("_versions").join(&old_key).join("20260101_120000");
        std::fs::create_dir_all(&old_bdir).unwrap();
        std::fs::create_dir_all(&old_vdir).unwrap();

        std::fs::write(game_dir.join("slot.sav"), b"older-175-version").unwrap();
        let (ok_v, _) = sync::compress_folder(
            &game_dir,
            &old_vdir.join(format!("{}.tar.zst", old_key)),
            &[],
            None,
        );
        assert!(ok_v, "compress snapshot archive");

        std::fs::write(game_dir.join("slot.sav"), b"latest-175-backup").unwrap();
        let (ok_b, _) = sync::compress_folder(
            &game_dir,
            &old_bdir.join(format!("{}.tar.zst", old_key)),
            &[],
            None,
        );
        assert!(ok_b, "compress latest archive");
        std::fs::write(old_bdir.join(format!("{}.tar.zst.size", old_key)), "17:1").unwrap();

        // Write a 1.7.5-style junction-config.json storing the raw 8.3 short path.
        let raw_cfg = serde_json::json!({
            "Junctions": [{
                "SourcePath": short_str,
                "AutoRestore": true,
                "Created": "2026-01-01 12:00:00 PM",
                "IsGame": true
            }],
            "SyncIntervalMinutes": 1440,
            "ExcludedNames": [],
            "MaxVersions": 2
        });
        std::fs::write(
            config::config_path(),
            serde_json::to_string_pretty(&raw_cfg).unwrap(),
        )
        .unwrap();

        // Delete local save file, then restore + list/restore versions using the migrated backup.
        std::fs::remove_file(game_dir.join("slot.sav")).unwrap();

        let rest = restore(Some(&long_str), false).expect("restore after 1.7.5 short-path migration");
        assert!(!rest.aborted, "precheck skipped: {:?}", rest.precheck_skipped);
        assert_eq!(rest.ok_count, 1);
        assert_eq!(std::fs::read(game_dir.join("slot.sav")).unwrap(), b"latest-175-backup");

        let (_, versions) = list_versions(&long_str).expect("list migrated versions");
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].id, "20260101_120000");

        let msg = restore_version(&long_str, "20260101_120000").expect("restore migrated version");
        assert!(msg.contains("20260101_120000"));
        assert_eq!(std::fs::read(game_dir.join("slot.sav")).unwrap(), b"older-175-version");

        // Old-key dirs are gone and new-key backup + sidecar + versions are in place.
        assert!(!old_bdir.exists());
        assert!(!th.home.join("_versions").join(&old_key).exists());
        assert!(config::backup_file_for(&long_str).exists());
        assert!(config::sidecar_for(&long_str).exists());
    }

    #[test]
    #[cfg(windows)]
    fn test_v175_short_path_migration_retries_on_lock_and_never_overwrites_new_key() {
        let th = TempHome::new("v175_short_lock");
        let game_dir = th.sources.join("LockedShortGameFolder").join("Saves");
        std::fs::create_dir_all(&game_dir).unwrap();
        let long_str = pathutil::expand_short_path(&game_dir.to_string_lossy());
        let short_str = win32_short_path(&long_str);
        assert_ne!(short_str.to_lowercase(), long_str.to_lowercase());

        let old_key = config::legacy_short_pair_key(&short_str);
        let new_key = config::pair_key(&long_str);
        assert_ne!(old_key, new_key);

        let old_bdir = th.home.join("backup").join(&old_key);
        let old_arch = old_bdir.join(format!("{}.tar.zst", old_key));
        let old_side = old_bdir.join(format!("{}.tar.zst.size", old_key));
        let old_vdir = th.home.join("_versions").join(&old_key).join("20260102_090000");
        std::fs::create_dir_all(&old_bdir).unwrap();
        std::fs::create_dir_all(&old_vdir).unwrap();
        std::fs::write(&old_arch, b"old-archive-bytes").unwrap();
        std::fs::write(&old_side, b"17:1").unwrap();
        std::fs::write(old_vdir.join("snap.tar.zst"), b"old-snap").unwrap();

        let write_short_cfg = || {
            let raw_cfg = serde_json::json!({
                "Junctions": [{
                    "SourcePath": short_str,
                    "AutoRestore": true,
                    "Created": "2026-01-01 12:00:00 PM",
                    "IsGame": false
                }],
                "SyncIntervalMinutes": 1440,
                "ExcludedNames": [],
                "MaxVersions": 2
            });
            std::fs::write(
                config::config_path(),
                serde_json::to_string_pretty(&raw_cfg).unwrap(),
            )
            .unwrap();
        };
        write_short_cfg();

        // Hold an open handle inside old_bdir so Windows refuses std::fs::rename (cloud drive lock simulation).
        let lock_handle = std::fs::File::open(&old_arch).expect("open handle to block dir rename");
        let _cfg_during_lock = config::load_config();
        assert!(old_arch.exists(), "failed move must keep old backup intact");
        assert!(old_side.exists(), "failed move must keep old sidecar intact");
        assert!(old_vdir.exists(), "failed move must keep old versions intact");
        let on_disk_raw = std::fs::read_to_string(config::config_path()).unwrap();
        assert!(
            on_disk_raw.contains('~'),
            "config must keep short path on disk when move fails so next load retries: {}",
            on_disk_raw
        );

        // Release the lock — next load_config() must retry and succeed.
        drop(lock_handle);
        let _cfg_after_unlock = config::load_config();
        assert!(!old_bdir.exists(), "old backup dir should move after unlock");
        assert_eq!(
            std::fs::read(config::backup_file_for(&long_str)).unwrap(),
            b"old-archive-bytes"
        );
        assert_eq!(std::fs::read(config::sidecar_for(&long_str)).unwrap(), b"17:1");
        assert!(config::trash_path_for(&long_str).join("20260102_090000").exists());

        // Never overwrite an existing new-key backup: recreate old_bdir + short config
        // while new_key already holds sentinel data, and prove new_key is untouched.
        std::fs::write(config::backup_file_for(&long_str), b"existing-new-key-backup").unwrap();
        std::fs::create_dir_all(&old_bdir).unwrap();
        std::fs::write(&old_arch, b"stale-old-key-backup").unwrap();
        write_short_cfg();

        let _ = config::load_config();
        assert_eq!(
            std::fs::read(config::backup_file_for(&long_str)).unwrap(),
            b"existing-new-key-backup",
            "migration must NEVER overwrite an existing new-key backup"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_short_path_pending_survives_settings_save_and_migrates_after_unlock() {
        let th = TempHome::new("short_settings_save");
        let game_dir = th.sources.join("ShortPendingSettingsGame").join("Saves");
        std::fs::create_dir_all(&game_dir).unwrap();
        let long_str = pathutil::expand_short_path(&game_dir.to_string_lossy());
        let short_str = win32_short_path(&long_str);
        assert_ne!(short_str.to_lowercase(), long_str.to_lowercase());

        let old_key = config::legacy_short_pair_key(&short_str);
        let new_key = config::pair_key(&long_str);
        assert_ne!(old_key, new_key);

        let old_bdir = th.home.join("backup").join(&old_key);
        let old_arch = old_bdir.join(format!("{}.tar.zst", old_key));
        let old_side = old_bdir.join(format!("{}.tar.zst.size", old_key));
        let old_vdir = th.home.join("_versions").join(&old_key).join("20260103_100000");
        std::fs::create_dir_all(&old_bdir).unwrap();
        std::fs::create_dir_all(&old_vdir).unwrap();

        std::fs::write(game_dir.join("save.dat"), b"v1-snap").unwrap();
        assert!(sync::compress_folder(&game_dir, &old_vdir.join(format!("{}.tar.zst", old_key)), &[], None).0);
        std::fs::write(game_dir.join("save.dat"), b"v2-latest").unwrap();
        assert!(sync::compress_folder(&game_dir, &old_arch, &[], None).0);
        std::fs::write(&old_side, "9:1").unwrap();

        let raw_cfg = serde_json::json!({
            "Junctions": [{
                "SourcePath": short_str,
                "AutoRestore": true,
                "Created": "2026-01-01 12:00:00 PM",
                "IsGame": false
            }],
            "SyncIntervalMinutes": 1440,
            "ExcludedNames": [],
            "MaxVersions": 2
        });
        std::fs::write(config::config_path(), serde_json::to_string_pretty(&raw_cfg).unwrap()).unwrap();

        // Lock old backup -> failed move on load_config -> now trigger unrelated settings save & toggle.
        let lock_handle = std::fs::File::open(&old_arch).unwrap();
        let _ = config::load_config();
        assert_eq!(set_max_versions(7).unwrap(), 7);
        let _ = toggle_auto_restore(&short_str).unwrap();

        let on_disk = std::fs::read_to_string(config::config_path()).unwrap();
        assert!(
            on_disk.contains('~'),
            "save_config must NOT overwrite a pending short path: {}",
            on_disk
        );
        assert!(on_disk.contains("\"MaxVersions\": 7"));

        // Release lock -> backup and versions migrate cleanly and are found by restore & list_versions.
        drop(lock_handle);
        std::fs::remove_file(game_dir.join("save.dat")).unwrap();
        let rest = restore(Some(&long_str), false).expect("restore after unlock");
        assert!(!rest.aborted);
        assert_eq!(rest.ok_count, 1);
        assert_eq!(std::fs::read(game_dir.join("save.dat")).unwrap(), b"v2-latest");

        let (_, versions) = list_versions(&long_str).expect("versions after unlock");
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].id, "20260103_100000");
        assert!(!old_bdir.exists());
    }

    #[test]
    #[cfg(windows)]
    fn test_short_path_pending_sync_skips_without_orphaning_then_migrates_after_unlock() {
        let th = TempHome::new("short_sync_skip");
        let game_dir = th.sources.join("ShortPendingSyncGame").join("Saves");
        std::fs::create_dir_all(&game_dir).unwrap();
        let long_str = pathutil::expand_short_path(&game_dir.to_string_lossy());
        let short_str = win32_short_path(&long_str);
        assert_ne!(short_str.to_lowercase(), long_str.to_lowercase());

        let old_key = config::legacy_short_pair_key(&short_str);
        let new_key = config::pair_key(&long_str);
        assert_ne!(old_key, new_key);

        let old_bdir = th.home.join("backup").join(&old_key);
        let new_bdir = th.home.join("backup").join(&new_key);
        let old_arch = old_bdir.join(format!("{}.tar.zst", old_key));
        let old_side = old_bdir.join(format!("{}.tar.zst.size", old_key));
        let old_vdir = th.home.join("_versions").join(&old_key).join("20260103_110000");
        std::fs::create_dir_all(&old_bdir).unwrap();
        std::fs::create_dir_all(&old_vdir).unwrap();

        std::fs::write(game_dir.join("save.dat"), b"initial-data").unwrap();
        assert!(sync::compress_folder(&game_dir, &old_arch, &[], None).0);
        std::fs::write(&old_side, "12:1").unwrap();
        std::fs::write(old_vdir.join("snap.tar.zst"), b"snap-bytes").unwrap();

        let raw_cfg = serde_json::json!({
            "Junctions": [{
                "SourcePath": short_str,
                "AutoRestore": true,
                "Created": "2026-01-01 12:00:00 PM",
                "IsGame": false
            }],
            "SyncIntervalMinutes": 1440,
            "ExcludedNames": [],
            "MaxVersions": 2
        });
        std::fs::write(config::config_path(), serde_json::to_string_pretty(&raw_cfg).unwrap()).unwrap();

        // While locked, sync MUST skip and MUST NOT create backup/<new_key>.
        let lock_handle = std::fs::File::open(&old_arch).unwrap();
        let report_locked = sync_all(true);
        assert_eq!(report_locked.skipped_count, 1);
        assert_eq!(report_locked.fail_count, 0);
        assert!(!new_bdir.exists(), "sync during pending migration must never create new-key dir");
        assert!(old_arch.exists());

        // Release lock -> sync migrates old backup + versions cleanly, nothing orphaned.
        drop(lock_handle);
        let report_unlocked = sync_all(false);
        assert_eq!(report_unlocked.ok_count, 1);
        assert_eq!(report_unlocked.fail_count, 0);
        assert!(!old_bdir.exists(), "old backup dir must be moved, not orphaned");
        assert!(!th.home.join("_versions").join(&old_key).exists(), "old versions dir must be moved");
        assert!(config::backup_file_for(&long_str).exists());
        assert!(config::trash_path_for(&long_str).join("20260103_110000").exists());
    }

    #[test]
    #[cfg(windows)]
    fn test_drive_heal_does_not_save_when_rekey_fails_and_retries_on_unlock() {
        let th = TempHome::new("heal_rekey_fail");
        let c_guid = config::volume_guid("C:").expect("C: must have volume GUID");
        let ghost = (b'A'..=b'Z')
            .rev()
            .map(|l| format!("{}:", l as char))
            .find(|l| config::volume_guid(l).is_none())
            .expect("need at least one unused drive letter");

        let old_path = format!("{}\\LRGEX-HealLockTest\\Saves", ghost);
        let healed_path = "C:\\LRGEX-HealLockTest\\Saves";
        let old_key = config::pair_key(&old_path);
        let new_key = config::pair_key(healed_path);
        assert_ne!(old_key, new_key);

        let old_bdir = th.home.join("backup").join(&old_key);
        let old_arch = old_bdir.join(format!("{}.tar.zst", old_key));
        let old_vdir = th.home.join("_versions").join(&old_key).join("20260104_120000");
        let old_vfile = old_vdir.join("snap.tar.zst");
        std::fs::create_dir_all(&old_bdir).unwrap();
        std::fs::create_dir_all(&old_vdir).unwrap();
        std::fs::write(&old_arch, b"archive-bytes").unwrap();
        std::fs::write(&old_vfile, b"snap-bytes").unwrap();

        let seeded = serde_json::json!({
            "Junctions": [{
                "SourcePath": old_path,
                "AutoRestore": false,
                "Created": "test",
                "IsGame": false,
                "VolumeId": c_guid
            }],
            "SyncIntervalMinutes": 1440,
            "MaxVersions": 2,
            "ExcludedNames": []
        });
        std::fs::write(config::config_path(), serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

        // Lock _versions so rekey_backup fails (and rolls back the backup rename too).
        let v_lock = std::fs::File::open(&old_vfile).unwrap();
        let cfg_locked = config::load_config();
        assert!(
            config::same_path(&cfg_locked.junctions[0].source_path, &old_path),
            "drive healing must NOT save new path when rekey fails, got: {}",
            cfg_locked.junctions[0].source_path
        );
        assert!(old_arch.exists(), "backup must be rolled back to old_key when versions move fails");
        assert!(old_vfile.exists());
        assert!(!th.home.join("backup").join(&new_key).exists());

        // Release lock -> next load retries healing and moves both backup and versions.
        drop(v_lock);
        let cfg_healed = config::load_config();
        assert!(config::same_path(&cfg_healed.junctions[0].source_path, healed_path));
        assert!(th.home.join("backup").join(&new_key).join(format!("{}.tar.zst", new_key)).exists());
        assert!(th.home.join("_versions").join(&new_key).join("20260104_120000").exists());
        assert!(!old_bdir.exists());
    }

    #[test]
    #[cfg(windows)]
    fn test_repair_folder_cancels_when_rekey_fails_and_preserves_backup_and_versions() {
        let _pair_guard = sync::acquire_pair_lock(30_000).expect("test pair lock");
        let th = TempHome::new("repair_rekey_fail");
        let old_dir = th.sources.join("old_loc_rekey").join("RepairSaves");
        let new_dir = th.sources.join("new_loc_rekey").join("RepairSaves");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();
        std::fs::write(old_dir.join("a.sav"), b"v1").unwrap();

        let added = add_folder(&old_dir.to_string_lossy(), true, false, true).expect("add");
        assert!(added.sync_ok);
        std::fs::write(old_dir.join("a.sav"), b"v2-longer").unwrap();
        let _ = sync_one(&added.path, true).expect("second sync creates version");

        let old_key = config::pair_key(&added.path);
        let old_vdir = th.home.join("_versions").join(&old_key);
        let snap_file = std::fs::read_dir(&old_vdir)
            .unwrap()
            .flatten()
            .find_map(|d| {
                std::fs::read_dir(d.path())
                    .ok()?
                    .flatten()
                    .map(|f| f.path())
                    .find(|p| p.is_file())
            })
            .expect("expected snapshot archive file in _versions");

        // Lock snapshot file inside _versions -> repair must fail and change nothing.
        let v_lock = std::fs::File::open(&snap_file).unwrap();
        let err = repair_folder("RepairSaves", &new_dir.to_string_lossy())
            .expect_err("repair must fail when rekey_backup fails");
        assert!(err.contains("Could not move backup files"), "unexpected err: {}", err);
        assert!(config::same_path(
            &config::load_config().junctions[0].source_path,
            &added.path
        ));
        assert!(config::backup_file_for(&added.path).exists(), "backup must stay under old key");
        assert!(snap_file.exists(), "versions must stay under old key");

        // Release lock -> repair succeeds cleanly.
        drop(v_lock);
        let rep = repair_folder("RepairSaves", &new_dir.to_string_lossy()).expect("repair after unlock");
        assert!(config::same_path(&rep.new_path, &new_dir.to_string_lossy()));
        assert!(config::backup_file_for(&rep.new_path).exists());
        assert!(!list_versions_for_source(&rep.new_path).is_empty());
    }

    #[test]
    fn test_find_games_sync_preserves_recorded_failure_status() {
        let th = TempHome::new("findgames_health");
        let game = th.sources.join("NewGameSaves");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("slot.sav"), b"game-save").unwrap();

        // Seed a recorded failure (RED lamp) in sync-status.json.
        health::write_status(0, 1, 0, &[]);

        // Find Games flow: add_folder_config + sync_one_pair(..., false) must NOT clear fail=1.
        let outcome = add_folder_config(&game.to_string_lossy(), true, true).expect("add game");
        let res = sync_one_pair(&outcome.path, true, false).expect("sync game");
        assert_eq!(res.outcome, "ok");

        let raw = std::fs::read_to_string(health::status_path()).unwrap();
        let st: health::SyncStatus = serde_json::from_str(&raw).unwrap();
        assert_eq!(st.fail, 1, "Find Games sync must not overwrite a recorded failure status");

        // Contrast: Browse/Backup Folder (sync_one -> update_health_status=true) DOES write ok=1, fail=0.
        let res2 = sync_one(&outcome.path, true).expect("sync_one");
        assert_eq!(res2.outcome, "ok");
        let raw2 = std::fs::read_to_string(health::status_path()).unwrap();
        let st2: health::SyncStatus = serde_json::from_str(&raw2).unwrap();
        assert_eq!(st2.ok, 1);
        assert_eq!(st2.fail, 0);
    }

    #[test]
    #[cfg(windows)]
    fn test_locked_drive_heal_with_other_disk_keeps_guid_across_settings_save_and_heals_on_unlock() {
        let th = TempHome::new("heal_other_disk_guid");
        // Use non-system data drive letters (Windows drive never heals to another drive).
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_ascii_uppercase();
        let old_letter = if sys == "X:" { "M:" } else { "X:" };
        let new_letter = if sys == "Y:" { "N:" } else { "Y:" };

        // Simulate another disk now holding `old_letter`, while our original disk moved to `new_letter`.
        let mut guids = std::collections::HashMap::new();
        guids.insert(old_letter.to_string(), "{WRONG-OTHER-DISK-GUID}".to_string());
        guids.insert(new_letter.to_string(), "{ORIGINAL-RIGHT-DISK-GUID}".to_string());
        config::set_test_volume_guids(Some(guids));

        // Use a non-contractable path on the old data drive so save_config records VolumeId cleanly.
        let non_contractable_old = format!("{}\\LRGEX-OtherDiskTest\\Saves", old_letter);
        let non_contractable_new = format!("{}\\LRGEX-OtherDiskTest\\Saves", new_letter);
        let old_key = config::pair_key(&non_contractable_old);
        let new_key = config::pair_key(&non_contractable_new);
        assert_ne!(old_key, new_key);

        let old_bdir = th.home.join("backup").join(&old_key);
        let old_arch = old_bdir.join(format!("{}.tar.zst", old_key));
        let old_vdir = th.home.join("_versions").join(&old_key).join("20260105_100000");
        std::fs::create_dir_all(&old_bdir).unwrap();
        std::fs::create_dir_all(&old_vdir).unwrap();
        std::fs::write(&old_arch, b"original-disk-archive").unwrap();
        std::fs::write(old_vdir.join("snap.tar.zst"), b"original-snap").unwrap();

        let seeded = serde_json::json!({
            "Junctions": [{
                "SourcePath": non_contractable_old,
                "AutoRestore": true,
                "Created": "test",
                "IsGame": false,
                "VolumeId": "{ORIGINAL-RIGHT-DISK-GUID}"
            }],
            "SyncIntervalMinutes": 1440,
            "MaxVersions": 2,
            "ExcludedNames": []
        });
        std::fs::write(config::config_path(), serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

        // Lock backup -> load_config cannot move it -> trigger settings save -> GUID must NOT be overwritten!
        let lock_handle = std::fs::File::open(&old_arch).unwrap();
        let cfg_locked = config::load_config();
        assert!(config::same_path(&cfg_locked.junctions[0].source_path, &non_contractable_old));
        assert_eq!(set_max_versions(9).unwrap(), 9);

        let raw_on_disk = std::fs::read_to_string(config::config_path()).unwrap();
        assert!(
            raw_on_disk.contains("{ORIGINAL-RIGHT-DISK-GUID}"),
            "save_config must keep original VolumeId while drive heal is waiting: {}",
            raw_on_disk
        );
        assert!(
            !raw_on_disk.contains("{WRONG-OTHER-DISK-GUID}"),
            "save_config must NEVER overwrite VolumeId with the wrong disk's GUID: {}",
            raw_on_disk
        );

        // Unlock -> next load heals to the right disk's letter and moves backup + versions.
        drop(lock_handle);
        let cfg_healed = config::load_config();
        assert!(config::same_path(&cfg_healed.junctions[0].source_path, &non_contractable_new));
        assert!(th.home.join("backup").join(&new_key).join(format!("{}.tar.zst", new_key)).exists());
        assert!(th.home.join("_versions").join(&new_key).join("20260105_100000").exists());
        assert!(!old_bdir.exists());
    }

    #[test]
    #[cfg(windows)]
    fn test_locked_drive_heal_sync_restore_versions_and_autorestore_never_touch_wrong_disk() {
        let th = TempHome::new("heal_no_wrong_disk");
        let wrong_dir = th.sources.join("WrongDiskActiveDir").join("Saves");
        let right_seed_dir = th.sources.join("RightSeedData");
        std::fs::create_dir_all(&wrong_dir).unwrap();
        std::fs::create_dir_all(&right_seed_dir).unwrap();
        std::fs::write(wrong_dir.join("wrong.txt"), b"WRONG-DISK-CONTENT").unwrap();
        std::fs::write(right_seed_dir.join("right.txt"), b"RIGHT-DISK-BACKUP").unwrap();

        let wrong_path = pathutil::expand_short_path(&wrong_dir.to_string_lossy());
        let old_letter = wrong_path[..2].to_ascii_uppercase();
        let new_letter = if old_letter == "Y:" { "Z:" } else { "Y:" };
        let new_path = format!("{}{}", new_letter, &wrong_path[2..]);

        // Treat `old_letter` (temp dir's drive) as a data drive, not the Windows system drive.
        let fake_sys = if old_letter == "W:" { "V:" } else { "W:" };
        config::set_test_system_drive(Some(fake_sys));

        // Put wrong disk GUID on `old_letter` (where `wrong_dir` lives) and original GUID on `new_letter`.
        let mut guids = std::collections::HashMap::new();
        guids.insert(old_letter.clone(), "{WRONG-DISK-GUID}".to_string());
        guids.insert(new_letter.to_string(), "{RIGHT-DISK-GUID}".to_string());
        config::set_test_volume_guids(Some(guids));

        let old_key = config::pair_key(&wrong_path);
        let new_key = config::pair_key(&new_path);
        assert_ne!(old_key, new_key);

        let old_bdir = th.home.join("backup").join(&old_key);
        let old_arch = old_bdir.join(format!("{}.tar.zst", old_key));
        let old_vdir = th.home.join("_versions").join(&old_key).join("20260105_110000");
        let old_varch = old_vdir.join(format!("{}.tar.zst", old_key));
        std::fs::create_dir_all(&old_bdir).unwrap();
        std::fs::create_dir_all(&old_vdir).unwrap();
        assert!(sync::compress_folder(&right_seed_dir, &old_arch, &[], None).0);
        assert!(sync::compress_folder(&right_seed_dir, &old_varch, &[], None).0);
        let orig_archive_bytes = std::fs::read(&old_arch).unwrap();

        let seeded = serde_json::json!({
            "Junctions": [{
                "SourcePath": wrong_path,
                "AutoRestore": true,
                "Created": "test",
                "IsGame": false,
                "VolumeId": "{RIGHT-DISK-GUID}"
            }],
            "SyncIntervalMinutes": 1440,
            "MaxVersions": 2,
            "ExcludedNames": []
        });
        std::fs::write(config::config_path(), serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

        // Lock _versions so the drive-heal move stays waiting (backup also stays rolled back to old_key).
        let _v_lock = std::fs::File::open(&old_varch).unwrap();

        // 1. sync_all and sync_one must SKIP and read nothing from the wrong disk.
        let rep_all = sync_all(true);
        assert_eq!(rep_all.skipped_count, 1);
        assert_eq!(rep_all.ok_count, 0);
        assert_eq!(rep_all.fail_count, 0);
        assert!(!th.home.join("backup").join(&new_key).exists());
        assert_eq!(std::fs::read(&old_arch).unwrap(), orig_archive_bytes);

        let rep_one = sync_one(&wrong_path, true).expect("sync_one skipped");
        assert_eq!(rep_one.outcome, "skipped");
        assert_eq!(std::fs::read(&old_arch).unwrap(), orig_archive_bytes);

        // 2. restore must abort/skip and write NOTHING to the wrong disk.
        let rest = restore(Some(&wrong_path), false).expect("restore report");
        assert!(rest.aborted);
        assert_eq!(rest.ok_count, 0);
        assert!(!wrong_dir.join("right.txt").exists(), "must never restore onto wrong disk");
        assert_eq!(std::fs::read(wrong_dir.join("wrong.txt")).unwrap(), b"WRONG-DISK-CONTENT");

        // 3. versions restore (both ops::restore_version and sync::restore_snapshot) must skip.
        let verr = restore_version(&wrong_path, "20260105_110000")
            .expect_err("restore_version must refuse waiting folder");
        assert!(verr.contains("waiting on a file lock"), "unexpected: {}", verr);
        let (snap_ok, _) = sync::restore_snapshot(&old_vdir, &wrong_path);
        assert!(!snap_ok);
        assert!(!wrong_dir.join("right.txt").exists());

        // 4. -autorestore (even if wrong_dir is empty) must skip and write NOTHING to wrong disk.
        std::fs::remove_file(wrong_dir.join("wrong.txt")).unwrap();
        assert_eq!(try_run_auto_restore().unwrap(), 0);
        assert!(!wrong_dir.join("right.txt").exists(), "autorestore must never write to wrong disk");
    }

    #[test]
    #[cfg(windows)]
    fn test_link_folder_while_short_path_move_locked_keeps_waiting_then_unlock_finds_all() {
        let th = TempHome::new("link_short_locked");
        let game_dir = th.sources.join("RightClickShortLockedGame").join("Saves");
        std::fs::create_dir_all(&game_dir).unwrap();
        let long_str = pathutil::expand_short_path(&game_dir.to_string_lossy());
        let short_str = win32_short_path(&long_str);
        assert_ne!(short_str.to_lowercase(), long_str.to_lowercase());

        let old_key = config::legacy_short_pair_key(&short_str);
        let new_key = config::pair_key(&long_str);
        assert_ne!(old_key, new_key);

        let old_bdir = th.home.join("backup").join(&old_key);
        let new_bdir = th.home.join("backup").join(&new_key);
        let old_arch = old_bdir.join(format!("{}.tar.zst", old_key));
        let old_side = old_bdir.join(format!("{}.tar.zst.size", old_key));
        let old_vdir = th.home.join("_versions").join(&old_key).join("20260105_120000");
        std::fs::create_dir_all(&old_bdir).unwrap();
        std::fs::create_dir_all(&old_vdir).unwrap();

        std::fs::write(game_dir.join("save.dat"), b"old-version-snap").unwrap();
        assert!(sync::compress_folder(&game_dir, &old_vdir.join(format!("{}.tar.zst", old_key)), &[], None).0);
        std::fs::write(game_dir.join("save.dat"), b"old-latest-backup").unwrap();
        assert!(sync::compress_folder(&game_dir, &old_arch, &[], None).0);
        std::fs::write(&old_side, "17:1").unwrap();

        let raw_cfg = serde_json::json!({
            "Junctions": [{
                "SourcePath": short_str,
                "AutoRestore": false,
                "Created": "2026-01-01 12:00:00 PM",
                "IsGame": false
            }],
            "SyncIntervalMinutes": 1440,
            "ExcludedNames": [],
            "MaxVersions": 2
        });
        std::fs::write(config::config_path(), serde_json::to_string_pretty(&raw_cfg).unwrap()).unwrap();

        // Lock old backup -> right-click -link (Explorer passes LONG path) must keep it waiting
        // without replacing the short path or creating backup/<new_key>.
        let lock_handle = std::fs::File::open(&old_arch).unwrap();
        let res = link_folder(&long_str).expect("link_folder returns waiting result");
        assert!(res.already_tracked);
        assert!(!res.sync_ok);
        assert!(!new_bdir.exists(), "link_folder must not create new-key backup while move is locked");
        let on_disk = std::fs::read_to_string(config::config_path()).unwrap();
        assert!(on_disk.contains('~'), "short path must stay on disk for retry: {}", on_disk);

        // Unlock -> old backup and versions are migrated and found cleanly.
        drop(lock_handle);
        std::fs::remove_file(game_dir.join("save.dat")).unwrap();
        let rest = restore(Some(&long_str), false).expect("restore after unlock");
        assert!(!rest.aborted);
        assert_eq!(rest.ok_count, 1);
        assert_eq!(std::fs::read(game_dir.join("save.dat")).unwrap(), b"old-latest-backup");

        let (_, versions) = list_versions(&long_str).expect("versions after unlock");
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].id, "20260105_120000");
        assert!(!old_bdir.exists());
    }

    #[test]
    #[cfg(windows)]
    fn test_normal_guid_update_unchanged_after_reformat_same_letter() {
        let th = TempHome::new("reformat_guid_update");
        let path = "Q:\\ReformattedDisk\\Saves";

        // Same drive letter Q: now has a brand-new GUID after reformat; old GUID is gone everywhere.
        let mut guids = std::collections::HashMap::new();
        guids.insert("Q:".to_string(), "{NEW-AFTER-REFORMAT-GUID}".to_string());
        config::set_test_volume_guids(Some(guids));

        let key = config::pair_key(path);
        let bdir = th.home.join("backup").join(&key);
        std::fs::create_dir_all(&bdir).unwrap();
        std::fs::write(bdir.join(format!("{}.tar.zst", key)), b"existing-backup").unwrap();

        let seeded = serde_json::json!({
            "Junctions": [{
                "SourcePath": path,
                "AutoRestore": true,
                "Created": "test",
                "IsGame": false,
                "VolumeId": "{OLD-BEFORE-REFORMAT-GUID}"
            }],
            "SyncIntervalMinutes": 1440,
            "MaxVersions": 2,
            "ExcludedNames": []
        });
        std::fs::write(config::config_path(), serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

        // Not waiting (old GUID not found on any other drive) -> normal save_config updates GUID as in 1.7.5.
        assert!(config::pending_move_for_junction(path, Some("{OLD-BEFORE-REFORMAT-GUID}")).is_none());
        assert_eq!(set_max_versions(4).unwrap(), 4);

        let raw = std::fs::read_to_string(config::config_path()).unwrap();
        assert!(
            raw.contains("{NEW-AFTER-REFORMAT-GUID}"),
            "normal reformat on same letter must update VolumeId: {}",
            raw
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_waiting_since_persists_across_restart_save_retry_and_handles_backward_clock() {
        let th = TempHome::new("waiting_since_persist");
        let t0: u64 = 1_700_000_000;
        config::set_test_now_secs(Some(t0));

        let game_dir = th.sources.join("WaitingSinceShortGame").join("Saves");
        std::fs::create_dir_all(&game_dir).unwrap();
        let long_str = pathutil::expand_short_path(&game_dir.to_string_lossy());
        let short_str = win32_short_path(&long_str);
        assert_ne!(short_str.to_lowercase(), long_str.to_lowercase());

        let old_key = config::legacy_short_pair_key(&short_str);
        let old_bdir = th.home.join("backup").join(&old_key);
        let old_arch = old_bdir.join(format!("{}.tar.zst", old_key));
        std::fs::create_dir_all(&old_bdir).unwrap();
        std::fs::write(&old_arch, b"archive-bytes").unwrap();

        let raw_cfg = serde_json::json!({
            "Junctions": [{
                "SourcePath": short_str,
                "AutoRestore": true,
                "Created": "2026-01-01 12:00:00 PM",
                "IsGame": false
            }],
            "SyncIntervalMinutes": 1440,
            "ExcludedNames": [],
            "MaxVersions": 2
        });
        std::fs::write(config::config_path(), serde_json::to_string_pretty(&raw_cfg).unwrap()).unwrap();

        // First failed move records waiting_since = t0 on disk.
        let lock_handle = std::fs::File::open(&old_arch).unwrap();
        let cfg1 = config::load_config();
        assert_eq!(cfg1.junctions[0].waiting_since, Some(t0));

        // 1 hour later: simulated restart (load_config), settings save, and sync must NOT reset t0.
        config::set_test_now_secs(Some(t0 + 3600));
        let cfg2 = config::load_config();
        assert_eq!(cfg2.junctions[0].waiting_since, Some(t0));
        assert_eq!(set_max_versions(6).unwrap(), 6);
        let _ = sync_all(true);
        let cfg3 = config::load_config();
        assert_eq!(cfg3.junctions[0].waiting_since, Some(t0), "waiting_since must not reset");

        // Clock goes backwards far below t0 -> must clamp to the new `now` so warning isn't hidden forever.
        let t_back = t0 - 500_000;
        config::set_test_now_secs(Some(t_back));
        let cfg_back = config::load_config();
        assert_eq!(cfg_back.junctions[0].waiting_since, Some(t_back));

        // Unified limit (default MaxVersions=6 * 1d = 6d) + 2 distinct days -> warning fires RED cleanly.
        let limit = health::problem_limit_secs(cfg_back.max_versions, cfg_back.sync_interval_minutes);
        config::set_test_now_secs(Some(t_back + limit));
        let _ = config::load_config();
        let h = health::evaluate_health(true, false);
        assert_eq!(h.status, "RED");
        assert!(h.label.contains("cloud drive is locking the backup"), "label: {}", h.label);

        drop(lock_handle);
    }

    #[test]
    #[cfg(windows)]
    fn test_waiting_health_under_and_over_limit_and_other_good_syncs_stay_red() {
        let th = TempHome::new("waiting_24h_health");
        let t0: u64 = 1_700_000_000;
        config::set_test_now_secs(Some(t0));

        let good_dir = th.sources.join("GoodProtectedFolder");
        let extra_dir = th.sources.join("BrowseAddedFolder");
        let findgame_dir = th.sources.join("FoundGameFolder");
        std::fs::create_dir_all(&good_dir).unwrap();
        std::fs::create_dir_all(&extra_dir).unwrap();
        std::fs::create_dir_all(&findgame_dir).unwrap();
        std::fs::write(good_dir.join("ok.dat"), b"good").unwrap();
        std::fs::write(extra_dir.join("extra.dat"), b"extra").unwrap();
        std::fs::write(findgame_dir.join("slot.sav"), b"game").unwrap();

        let good_path = pathutil::expand_short_path(&good_dir.to_string_lossy());
        let good_letter = good_path[..2].to_ascii_uppercase();
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_ascii_uppercase();
        // Waiting folder lives on a non-system data drive (Windows drive never heals to another drive).
        let old_letter = if sys != "X:" && good_letter != "X:" { "X:" } else { "M:" };
        let new_letter = if sys != "Y:" && good_letter != "Y:" { "Y:" } else { "N:" };

        // Normal drive has its own GUID; waiting folder's old data drive has another disk's GUID,
        // while its original disk moved to `new_letter`.
        let mut guids = std::collections::HashMap::new();
        guids.insert(good_letter, "{CURRENT-MAIN-DISK}".to_string());
        guids.insert(old_letter.to_string(), "{OTHER-DATA-DISK}".to_string());
        guids.insert(new_letter.to_string(), "{MOVED-DISK-GUID}".to_string());
        config::set_test_volume_guids(Some(guids));

        let waiting_old = format!("{}\\LRGEX-Wait24h\\WaitingSaves", old_letter);
        let old_key = config::pair_key(&waiting_old);
        let old_bdir = th.home.join("backup").join(&old_key);
        let old_arch = old_bdir.join(format!("{}.tar.zst", old_key));
        std::fs::create_dir_all(&old_bdir).unwrap();
        std::fs::write(&old_arch, b"waiting-archive").unwrap();

        let seeded = serde_json::json!({
            "Junctions": [
                {
                    "SourcePath": good_path,
                    "AutoRestore": true,
                    "Created": "test",
                    "IsGame": false,
                    "VolumeId": "{CURRENT-MAIN-DISK}"
                },
                {
                    "SourcePath": waiting_old,
                    "AutoRestore": true,
                    "Created": "test",
                    "IsGame": false,
                    "VolumeId": "{MOVED-DISK-GUID}"
                }
            ],
            "SyncIntervalMinutes": 1440,
            "MaxVersions": 2,
            "ExcludedNames": []
        });
        std::fs::write(config::config_path(), serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

        // Lock waiting backup, seed a normal sync status (even ok=2!) so we prove waiting is never counted.
        let lock_handle = std::fs::File::open(&old_arch).unwrap();
        let _ = config::load_config();
        let _ = sync_one(&good_path, true).expect("sync good folder");
        health::write_status(2, 0, 0, &[]);

        // Under unified 2-day limit (23h): light is AMBER (never GREEN while a folder has a problem!).
        config::set_test_now_secs(Some(t0 + 23 * 3600));
        let h_under = health::evaluate_health(true, false);
        assert_eq!(h_under.status, "AMBER");
        assert!(
            !h_under.label.contains("2 folders protected"),
            "waiting folder must never be counted as protected: {}",
            h_under.label
        );
        // ops::try_status & ops::try_list_report expose waiting data from minute 1
        let st_under = try_status().unwrap();
        assert_eq!(st_under.folder_count, 2);
        assert_eq!(st_under.backed_up_count, 1);
        assert_eq!(st_under.no_backup_count, 0);
        assert_eq!(st_under.waiting_count, 1);
        assert_eq!(st_under.overdue_waiting_count, 0);
        assert_eq!(st_under.waiting_folders[0].name, "WaitingSaves");
        let listed = try_list_report().unwrap().folders;
        let w_entry = listed.iter().find(|f| f.name == "WaitingSaves").unwrap();
        assert!(w_entry.waiting_for_move);
        assert_eq!(w_entry.waiting_since, Some(t0));
        assert_eq!(w_entry.waiting_secs, Some(23 * 3600));
        assert_eq!(w_entry.source_exists, None);
        assert_eq!(w_entry.has_backup, None);
        assert_eq!(w_entry.backup_size_bytes, None);
        assert_eq!(w_entry.version_count, None);

        // Over unified 2-day limit (48h) + 2nd distinct day retry: light turns RED and names folder + lock.
        config::set_test_now_secs(Some(t0 + 2 * 86_400));
        let _ = config::load_config();
        let h_over = health::evaluate_health(true, false);
        assert_eq!(h_over.status, "RED");
        assert!(
            h_over.label.contains("WaitingSaves") && h_over.label.contains("cloud drive is locking the backup"),
            "unexpected overdue label: {}",
            h_over.label
        );

        // Backup Health Check names the waiting folder and excludes it from backed_up count.
        let hc = health_check();
        assert_eq!(hc.total, 2);
        assert_eq!(hc.backed_up, 1);
        assert_eq!(hc.waiting_count, 1);
        assert_eq!(hc.overdue_waiting_count, 1);
        let hc_wait = hc.items.iter().find(|i| i.name == "WaitingSaves").unwrap();
        assert!(hc_wait.waiting_for_move);
        assert_eq!(hc_wait.waiting_hours, Some(48));

        // Good sync of another folder, Backup Folder, Browse add, and Find Games MUST NOT turn it GREEN!
        let _ = sync_all(true);
        assert_eq!(health::evaluate_health(true, false).status, "RED");
        let _ = sync_one(&good_path, true).unwrap();
        assert_eq!(health::evaluate_health(true, false).status, "RED");
        let _ = add_folder(&extra_dir.to_string_lossy(), true, false, true).unwrap();
        assert_eq!(health::evaluate_health(true, false).status, "RED");
        let fg = add_folder_config(&findgame_dir.to_string_lossy(), true, true).unwrap();
        let _ = sync_one_pair(&fg.path, true, false).unwrap();
        assert_eq!(health::evaluate_health(true, false).status, "RED");

        drop(lock_handle);
    }

    #[test]
    #[cfg(windows)]
    fn test_all_folders_waiting_never_claims_protected_and_clears_on_unlock_remove_repair() {
        let _pair_guard = sync::acquire_pair_lock(30_000).expect("test pair lock");
        let th = TempHome::new("all_waiting_and_clear");
        let t0: u64 = 1_700_100_000;
        config::set_test_now_secs(Some(t0));

        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_ascii_uppercase();
        // Use non-system data drive letters (Windows drive never heals to another drive).
        let old_letter = if sys == "X:" { "M:" } else { "X:" };
        let new_letter = if sys == "Y:" { "N:" } else { "Y:" };

        let mut guids = std::collections::HashMap::new();
        guids.insert(old_letter.to_string(), "{OTHER-DISK}".to_string());
        guids.insert(new_letter.to_string(), "{ORIG-DISK}".to_string());
        config::set_test_volume_guids(Some(guids));

        let wait_a = format!("{}\\LRGEX-AllWait\\FolderA", old_letter);
        let wait_b = format!("{}\\LRGEX-AllWait\\FolderB", old_letter);
        let key_a = config::pair_key(&wait_a);
        let key_b = config::pair_key(&wait_b);
        let bdir_a = th.home.join("backup").join(&key_a);
        let bdir_b = th.home.join("backup").join(&key_b);
        let arch_a = bdir_a.join(format!("{}.tar.zst", key_a));
        let arch_b = bdir_b.join(format!("{}.tar.zst", key_b));
        std::fs::create_dir_all(&bdir_a).unwrap();
        std::fs::create_dir_all(&bdir_b).unwrap();
        std::fs::write(&arch_a, b"a").unwrap();
        std::fs::write(&arch_b, b"b").unwrap();

        let seeded = serde_json::json!({
            "Junctions": [
                { "SourcePath": wait_a, "AutoRestore": true, "Created": "t", "IsGame": false, "VolumeId": "{ORIG-DISK}" },
                { "SourcePath": wait_b, "AutoRestore": true, "Created": "t", "IsGame": false, "VolumeId": "{ORIG-DISK}" }
            ],
            "SyncIntervalMinutes": 1440,
            "MaxVersions": 2,
            "ExcludedNames": []
        });
        std::fs::write(config::config_path(), serde_json::to_string_pretty(&seeded).unwrap()).unwrap();
        health::write_status(2, 0, 0, &[]);

        let lock_a = std::fs::File::open(&arch_a).unwrap();
        let lock_b = std::fs::File::open(&arch_b).unwrap();
        let _ = config::load_config();

        // All folders waiting (< 24h): never say folders are protected!
        config::set_test_now_secs(Some(t0 + 600));
        let h_all_under = health::evaluate_health(true, false);
        assert_eq!(h_all_under.status, "AMBER");
        assert!(
            !h_all_under.label.to_lowercase().contains("protected"),
            "must never claim folders are protected when all are waiting: {}",
            h_all_under.label
        );

        // 1) Clear on UNLOCK: unlock FolderA while FolderB is still locked -> FolderB still waiting (AMBER, never GREEN!)
        drop(lock_a);
        let cfg_partial = config::load_config();
        assert_eq!(cfg_partial.junctions[0].waiting_since, None);
        assert_eq!(try_status().unwrap().waiting_count, 1);
        let h_partial = health::evaluate_health(true, false);
        assert_eq!(h_partial.status, "AMBER", "FolderB is still waiting, must not show GREEN: {}", h_partial.label);

        // 2) Clear on REMOVE: remove FolderB while locked (config-only remove)
        let _ = remove_folder(&wait_b, false).expect("remove waiting folder");
        drop(lock_b);
        assert_eq!(try_status().unwrap().waiting_count, 0);
        let cfg_after_rem = config::load_config();
        assert_eq!(cfg_after_rem.junctions.len(), 1);
        assert_eq!(cfg_after_rem.junctions[0].waiting_since, None);
        assert_eq!(health::evaluate_health(true, false).status, "GREEN");

        // 3) Clear on REPAIR: seed a waiting folder, unlock, repair to new local dir -> waiting_since cleared!
        let repair_dest = th.sources.join("RepairedDest");
        std::fs::create_dir_all(&repair_dest).unwrap();
        let wait_c = format!("{}\\LRGEX-AllWait\\FolderC", old_letter);
        let key_c = config::pair_key(&wait_c);
        let bdir_c = th.home.join("backup").join(&key_c);
        let arch_c = bdir_c.join(format!("{}.tar.zst", key_c));
        std::fs::create_dir_all(&bdir_c).unwrap();
        std::fs::write(&arch_c, b"c").unwrap();
        let seeded_c = serde_json::json!({
            "Junctions": [
                { "SourcePath": wait_c, "AutoRestore": true, "Created": "t", "IsGame": false, "VolumeId": "{ORIG-DISK}", "WaitingSince": t0 }
            ],
            "SyncIntervalMinutes": 1440,
            "MaxVersions": 2,
            "ExcludedNames": []
        });
        std::fs::write(config::config_path(), serde_json::to_string_pretty(&seeded_c).unwrap()).unwrap();
        // Switch GUID map so FolderC is NOT auto-healed on repair_folder's load_config (simulate missing disk)
        let mut guids2 = std::collections::HashMap::new();
        guids2.insert(old_letter.to_string(), "{OTHER-DISK}".to_string());
        config::set_test_volume_guids(Some(guids2));
        let _ = repair_folder("FolderC", &repair_dest.to_string_lossy()).expect("repair waiting folder");
        let cfg_repaired = config::load_config();
        assert_eq!(cfg_repaired.junctions[0].waiting_since, None);
        assert!(!std::fs::read_to_string(config::config_path()).unwrap().contains("WaitingSince"));
    }

    #[test]
    #[cfg(windows)]
    fn test_migrate_save_ids_and_run_migration_check_skip_waiting_folder() {
        let th = TempHome::new("mig_skip_waiting");
        let wrong_dir = th.sources.join("WrongDiskSaveIdGame");
        let id_old = wrong_dir.join("11111111").join("savedata");
        let id_new = wrong_dir.join("22222222");
        std::fs::create_dir_all(&id_old).unwrap();
        std::fs::create_dir_all(&id_new).unwrap();
        std::fs::write(id_old.join("slot.sav"), b"wrong-disk-save").unwrap();

        let wrong_path = pathutil::expand_short_path(&wrong_dir.to_string_lossy());
        let old_letter = wrong_path[..2].to_ascii_uppercase();
        let new_letter = if old_letter == "Y:" { "Z:" } else { "Y:" };

        // Treat `old_letter` (temp dir's drive) as a data drive, not the Windows system drive.
        let fake_sys = if old_letter == "W:" { "V:" } else { "W:" };
        config::set_test_system_drive(Some(fake_sys));

        let mut guids = std::collections::HashMap::new();
        guids.insert(old_letter, "{WRONG-DISK}".to_string());
        guids.insert(new_letter.to_string(), "{RIGHT-DISK}".to_string());
        config::set_test_volume_guids(Some(guids));

        let old_key = config::pair_key(&wrong_path);
        let old_bdir = th.home.join("backup").join(&old_key);
        let old_arch = old_bdir.join(format!("{}.tar.zst", old_key));
        std::fs::create_dir_all(&old_bdir).unwrap();
        std::fs::write(&old_arch, b"archive").unwrap();

        let seeded = serde_json::json!({
            "Junctions": [{
                "SourcePath": wrong_path,
                "AutoRestore": true,
                "Created": "t",
                "IsGame": true,
                "VolumeId": "{RIGHT-DISK}"
            }],
            "SyncIntervalMinutes": 1440,
            "MaxVersions": 2,
            "ExcludedNames": []
        });
        std::fs::write(config::config_path(), serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

        let _lock = std::fs::File::open(&old_arch).unwrap();
        sync::set_migration_pending();

        // Both direct migrate_save_ids and run_migration_check must skip without touching wrong_dir!
        let _mig_guard = MIGRATION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _pair_guard = sync::acquire_pair_lock(30_000).expect("test pair lock");
        let m1 = sync::migrate_save_ids(&wrong_dir);
        let m2 = sync::run_migration_check();
        assert!(m1.is_empty(), "migrate_save_ids must skip waiting folder: {:?}", m1);
        assert!(m2.is_empty(), "run_migration_check must skip waiting folder: {:?}", m2);
        assert!(
            !id_new.join("savedata").exists(),
            "save-ID merge must never touch wrong disk while folder is waiting"
        );
    }

    #[test]
    fn test_no_folder_waiting_matches_exact_v175_health_texts() {
        let th = TempHome::new("v175_health_parity");

        // 0 folders -> exact 1.7.5 ready text
        let h0 = health::evaluate_health(true, false);
        assert_eq!(h0.status, "GREEN");
        assert_eq!(h0.label, "Ready — add a folder to start backing up");

        // Add 2 normal folders
        let d1 = th.sources.join("NormalA");
        let d2 = th.sources.join("NormalB");
        std::fs::create_dir_all(&d1).unwrap();
        std::fs::create_dir_all(&d2).unwrap();
        let _ = add_folder_config(&d1.to_string_lossy(), true, false).unwrap();
        let _ = add_folder_config(&d2.to_string_lossy(), true, false).unwrap();

        // Before first sync -> exact 1.7.5 AMBER text
        let h_start = health::evaluate_health(true, false);
        assert_eq!(h_start.status, "AMBER");
        assert_eq!(h_start.label, "Starting up — preparing your first backup");

        // Healthy sync -> exact 1.7.5 GREEN text
        health::write_status(2, 0, 0, &[]);
        let h_ok = health::evaluate_health(true, false);
        assert_eq!(h_ok.status, "GREEN");
        assert!(h_ok.label.starts_with("✔ 2 folders protected • "), "got: {}", h_ok.label);

        // The last backup had a third folder that is not in the list any more
        health::write_status(3, 0, 0, &[]);
        let h_removed = health::evaluate_health(true, false);
        assert!(h_removed.label.starts_with("✔ 2 folders protected • "), "got: {}", h_removed.label);

        // Day 1 failed sync -> AMBER (replaces immediate RED, approved by LRG)
        health::write_status(1, 1, 0, &[]);
        let h_fail = health::evaluate_health(true, false);
        assert_eq!(h_fail.status, "AMBER");
        assert!(h_fail.label.contains("1 folder failed"), "got: {}", h_fail.label);

        // Restored -> exact 1.7.5 GREEN text
        health::write_status(1, 0, 1, &["NormalA".to_string()]);
        let h_rest = health::evaluate_health(true, false);
        assert_eq!(h_rest.status, "GREEN");
        assert_eq!(h_rest.label, "✔ Restored 1 folder • auto-restored: NormalA");
    }

    #[test]
    fn test_unread_config_then_readable_again_never_overwrites_good_list_or_bak() {
        let th = TempHome::new("unread_race");
        let f1 = th.sources.join("ImportantSaves");
        std::fs::create_dir_all(&f1).unwrap();
        let _ = add_folder_config(&f1.to_string_lossy(), true, false).unwrap();
        // Trigger a second save so `.bak` is populated with the real good list too
        let _ = set_max_versions(3).unwrap();

        let cfg_path = config::config_path();
        let bak_path = cfg_path.with_file_name("junction-config.json.bak");
        let good_primary = std::fs::read_to_string(&cfg_path).unwrap();
        let good_bak = std::fs::read_to_string(&bak_path).unwrap();
        assert!(good_primary.contains("ImportantSaves"));
        assert!(good_bak.contains("ImportantSaves"));

        // 1. Corrupt both temporarily -> load_config returns an UNREAD Config
        std::fs::write(&cfg_path, "{ temporarily unreadable").unwrap();
        std::fs::write(&bak_path, "{ temporarily unreadable bak").unwrap();
        let mut stale_unread_cfg = config::load_config();
        assert!(stale_unread_cfg.unread, "failed load must mark Config.unread");

        // 2. File becomes readable again BEFORE save_config is called!
        std::fs::write(&cfg_path, &good_primary).unwrap();
        std::fs::write(&bak_path, &good_bak).unwrap();

        // 3. Even now that disk is readable, saving the previously-unread Config MUST be refused
        stale_unread_cfg.sync_interval_minutes = 60;
        assert!(
            !config::save_config(&stale_unread_cfg),
            "save_config must refuse an unread Config even after disk becomes readable again"
        );
        // Second save in a row must ALSO be refused — both primary and .bak remain intact!
        stale_unread_cfg.max_versions = 9;
        assert!(!config::save_config(&stale_unread_cfg));

        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), good_primary);
        assert_eq!(std::fs::read_to_string(&bak_path).unwrap(), good_bak);
    }

    #[test]
    fn test_two_settings_saves_in_a_row_while_corrupt_preserve_file_and_bak() {
        let th = TempHome::new("two_saves_corrupt");
        let cfg_path = config::config_path();
        let bak_path = cfg_path.with_file_name("junction-config.json.bak");
        let corrupt_primary = "{ damaged primary";
        let corrupt_bak = "{ damaged bak";
        std::fs::write(&cfg_path, corrupt_primary).unwrap();
        std::fs::write(&bak_path, corrupt_bak).unwrap();

        // Every mutating / export action must return Err (never false success)
        assert!(set_interval(30, false).is_err());
        assert!(set_max_versions(5).is_err());
        assert!(set_exclusions(vec!["tmp".into()]).is_err());
        assert!(export_config(&th.root.join("exported.json")).is_err());
        assert!(!th.root.join("exported.json").exists());

        let extra = th.sources.join("Extra");
        std::fs::create_dir_all(&extra).unwrap();
        assert!(add_folder_config(&extra.to_string_lossy(), true, false).is_err());
        assert!(link_folder(&extra.to_string_lossy()).is_err());

        // Both damaged files remain completely untouched after multiple save attempts
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), corrupt_primary);
        assert_eq!(std::fs::read_to_string(&bak_path).unwrap(), corrupt_bak);
    }

    #[test]
    fn test_missing_list_with_backups_is_unread_while_new_empty_home_is_normal() {
        // Part A: brand new empty home with no config and no backups -> normal empty list
        let fresh = TempHome::new("fresh_empty_ok");
        let cfg_fresh = config::load_config();
        assert!(!cfg_fresh.unread, "brand-new empty home must NOT be marked unread");
        assert!(config::try_load_config().is_ok());
        let h_fresh = health::evaluate_health(true, false);
        assert_eq!(h_fresh.status, "GREEN");
        assert_eq!(h_fresh.label, "Ready — add a folder to start backing up");
        assert!(config::save_config(&Config::default()), "fresh Config::default() must save");
        drop(fresh);

        // Part B: home with real backups in backup/ but NO junction-config.json and NO .bak -> UNREAD
        let th = TempHome::new("missing_list_with_backups");
        let bdir = th.home.join("backup").join("OldGame_deadbeef");
        std::fs::create_dir_all(&bdir).unwrap();
        std::fs::write(bdir.join("OldGame_deadbeef.tar.zst"), b"real-backup").unwrap();

        let cfg = config::load_config();
        assert!(cfg.unread, "missing config with existing backups must be marked unread");
        assert!(config::try_load_config().is_err());
        assert!(!config::save_config(&cfg));
        assert!(
            !config::config_path().exists(),
            "refused save must not create an empty junction-config.json"
        );

        let h = health::evaluate_health(true, false);
        assert_eq!(h.status, "RED");
        assert!(h.label.contains("Folder list can't be read"), "label={}", h.label);
        assert!(health_check().config_unread);
    }

    #[test]
    fn test_sync_autorestore_and_cleanup_abort_in_unread_state_without_deleting_or_ok_status() {
        let th = TempHome::new("unread_sync_abort");
        let cfg_path = config::config_path();
        std::fs::write(&cfg_path, "{ corrupt config").unwrap();

        // Seed an old-style orphan backup and a pending migration marker to prove neither is touched
        let orphan_dir = th.home.join("backup").join("LegacyFolder");
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::write(orphan_dir.join("LegacyFolder.tar.zst"), b"old-data").unwrap();
        sync::set_migration_pending();

        let rep = sync_all(true);
        assert_eq!(rep.ok_count, 0);
        assert_eq!(rep.restored_count, 0);
        assert_eq!(rep.fail_count, 1, "sync_all must report failure in unread state");
        assert!(
            !health::status_path().exists(),
            "sync_all must not write an OK sync-status.json in unread state"
        );
        assert!(
            !config::last_sync_marker_path().exists(),
            "sync_all must not write last-sync-complete marker in unread state"
        );

        assert!(
            try_run_auto_restore().is_err(),
            "try_run_auto_restore must fail in unread state"
        );
        {
            let _mig_guard = MIGRATION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let _pair_guard = sync::acquire_pair_lock(30_000).expect("test pair lock");
            assert!(sync::run_migration_check().is_empty());
        }
        assert!(
            sync::migration_pending(),
            "migration marker must remain intact when config is unread"
        );
        config::cleanup_pair_orphan(r"C:\Fake\LegacyFolder");
        assert!(
            orphan_dir.exists(),
            "orphan cleanup must not delete anything when config is unread"
        );
    }

    #[test]
    fn test_import_and_start_new_list_archive_unreadable_files_under_dated_name() {
        // Part A: Import Config preserves unreadable primary & .bak under dated names
        {
            let th = TempHome::new("import_archives");
            let cfg_path = config::config_path();
            let bak_path = cfg_path.with_file_name("junction-config.json.bak");
            let damaged = "{ damaged-for-import";
            let damaged_bak = "{ damaged-bak-for-import";
            std::fs::write(&cfg_path, damaged).unwrap();
            std::fs::write(&bak_path, damaged_bak).unwrap();

            let f1 = th.sources.join("ImportedSaves");
            std::fs::create_dir_all(&f1).unwrap();
            let import_file = th.root.join("good-import.json");
            let good_json = serde_json::json!({
                "Junctions": [{
                    "SourcePath": f1.to_string_lossy(),
                    "AutoRestore": true,
                    "Created": "2026-12-22 08:00:00 AM",
                    "IsGame": false
                }],
                "SyncIntervalMinutes": 120,
                "ExcludedNames": [],
                "MaxVersions": 4
            });
            std::fs::write(&import_file, serde_json::to_string_pretty(&good_json).unwrap()).unwrap();

            let count = import_config(&import_file).expect("import must succeed as recovery way out");
            assert_eq!(count, 1);
            let loaded = config::load_config();
            assert!(!loaded.unread);
            assert_eq!(loaded.junctions.len(), 1);
            assert_eq!(loaded.max_versions, 4);

            // Both damaged files were preserved under dated names
            let lrgex_entries: Vec<String> = std::fs::read_dir(th.home.join(".lrgex"))
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            let archived_json = lrgex_entries
                .iter()
                .find(|n| n.starts_with("junction-config.unreadable-") && n.ends_with(".json"))
                .expect("dated archive of primary config must exist");
            let archived_bak = lrgex_entries
                .iter()
                .find(|n| n.starts_with("junction-config.unreadable-") && n.ends_with(".json.bak"))
                .expect("dated archive of .bak config must exist");
            assert_eq!(
                std::fs::read_to_string(th.home.join(".lrgex").join(archived_json)).unwrap(),
                damaged
            );
            assert_eq!(
                std::fs::read_to_string(th.home.join(".lrgex").join(archived_bak)).unwrap(),
                damaged_bak
            );
        }

        // Part B: Explicit start_new_list_and_add_folder preserves unreadable file under dated name
        {
            let th = TempHome::new("start_new_archives");
            let cfg_path = config::config_path();
            let damaged = "{ damaged-for-start-new";
            std::fs::write(&cfg_path, damaged).unwrap();

            let f_new = th.sources.join("FreshFolder");
            std::fs::create_dir_all(&f_new).unwrap();
            let out = start_new_list_and_add_folder(&f_new.to_string_lossy(), true, false)
                .expect("start_new_list_and_add_folder must succeed");
            assert_eq!(out.name, "FreshFolder");

            let loaded = config::load_config();
            assert!(!loaded.unread);
            assert_eq!(loaded.junctions.len(), 1);

            let archived = std::fs::read_dir(th.home.join(".lrgex"))
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .find(|n| n.starts_with("junction-config.unreadable-") && n.ends_with(".json"))
                .expect("dated archive of unreadable config must exist");
            assert_eq!(
                std::fs::read_to_string(th.home.join(".lrgex").join(archived)).unwrap(),
                damaged
            );
        }
    }

    #[test]
    fn test_recovery_without_restart_and_no_log_flooding() {
        let th = TempHome::new("recover_no_flood");
        let f1 = th.sources.join("RecoveredFolder");
        std::fs::create_dir_all(&f1).unwrap();
        let _ = add_folder_config(&f1.to_string_lossy(), true, false).unwrap();
        health::write_status(1, 0, 0, &[]);

        let cfg_path = config::config_path();
        let good_raw = std::fs::read_to_string(&cfg_path).unwrap();

        // Corrupt primary and its copy -> enters unread state
        for file in [&cfg_path, &cfg_path.with_file_name("junction-config.json.bak")] {
            std::fs::write(file, "{ temporarily broken").unwrap();
        }
        assert_eq!(config::peek_config_state(), (true, 0));

        // Simulate 10 repeated health-timer ticks while unreadable
        for _ in 0..10 {
            let h = health::evaluate_health(true, false);
            assert_eq!(h.status, "RED");
            assert!(h.label.contains("Folder list can't be read"));
        }

        // File becomes readable again -> recovers automatically without restart!
        std::fs::write(&cfg_path, &good_raw).unwrap();
        let peek_rec = config::peek_config_state();
        assert!(!peek_rec.0, "peek_config_state must report readable after recovery");
        assert_ne!(peek_rec.1, 0, "recovered fingerprint must be non-zero");
        let h_rec = health::evaluate_health(true, false);
        assert_eq!(h_rec.status, "GREEN");
        assert!(h_rec.label.contains("1 folder protected"), "label={}", h_rec.label);
        let cfg_rec = config::load_config();
        assert!(!cfg_rec.unread);
        assert_eq!(cfg_rec.junctions.len(), 1);

        // Log must record transition ONCE on start and ONCE on recovery (no flood!)
        let log = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        let err_lines = log.lines().filter(|l| l.contains("[CONFIG-ERROR]")).count();
        let ok_lines = log.lines().filter(|l| l.contains("[CONFIG-OK]")).count();
        assert_eq!(err_lines, 1, "must log [CONFIG-ERROR] once, not flood:\n{}", log);
        assert_eq!(ok_lines, 1, "must log [CONFIG-OK] once on recovery:\n{}", log);
    }

    #[test]
    fn test_list_of_a_newer_app_is_never_changed() {
        let th = TempHome::new("newer_list");
        let folder = th.sources.join("Saves");
        let other = th.sources.join("Other");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        // This app writes its format, and a list up to 1.7.5 without a number is format 1
        let path = config::config_path();
        let bak = path.with_file_name("junction-config.json.bak");
        let mine = std::fs::read_to_string(&path).unwrap();
        assert!(mine.contains(&format!("\"Format\": {}", config::LIST_FORMAT)), "{}", mine);
        let stale = config::load_config();
        let old = mine.replace(&format!("\"Format\": {},", config::LIST_FORMAT), "");
        std::fs::write(&path, &old).unwrap();
        let loaded = config::try_load_config().unwrap();
        assert_eq!((loaded.format, loaded.junctions.len()), (1, 1));

        // A newer app wrote the list. Its copy is still the old one and must not come back
        let export = th.home.join("newer.json");
        for newer in [
            mine.replace(&format!("\"Format\": {}", config::LIST_FORMAT), "\"Format\": 99"),
            r#"{"Format": 99, "Junctions": "something completely different"}"#.to_string(),
        ] {
            std::fs::write(&path, &newer).unwrap();
            std::fs::write(&bak, &mine).unwrap();
            std::fs::write(&export, &newer).unwrap();

            assert!(config::load_config().unread);
            assert_eq!(config::try_load_config().err().unwrap(), config::NEWER_LIST_MSG);
            assert_eq!(config::peek_config_state(), (true, 0));
            assert_eq!(config::peek_config_for_init(&th.home).unwrap_err(), config::NEWER_LIST_MSG);
            let h = health::evaluate_health(true, false);
            assert_eq!(h.status, "RED");
            assert!(h.label.contains("newer version"), "label={}", h.label);

            let other = other.to_string_lossy();
            assert_eq!(add_folder_config(&other, true, false).err().unwrap(), config::NEWER_LIST_MSG);
            assert_eq!(start_new_list_and_add_folder(&other, true, false).err().unwrap(), config::NEWER_LIST_MSG);
            assert!(import_config(&export).unwrap_err().contains("newer version"));
            assert!(!config::save_config(&stale), "a list read before the update must not be saved over it");
            assert!(sync_all(true).ok_count == 0);
            config::update_list_copy();

            assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
            assert_eq!(std::fs::read_to_string(&bak).unwrap(), mine);
        }
    }

    #[test]
    fn test_start_new_list_rechecks_and_adds_normally_when_list_recovers_before_yes() {
        let th = TempHome::new("start_new_recheck");
        let existing = th.sources.join("ExistingSaves");
        let added = th.sources.join("NewSaves");
        std::fs::create_dir_all(&existing).unwrap();
        std::fs::create_dir_all(&added).unwrap();

        let _ = add_folder_config(&existing.to_string_lossy(), true, false).unwrap();
        let cfg_path = config::config_path();
        let good_raw = std::fs::read_to_string(&cfg_path).unwrap();

        // List was temporarily unreadable when the dialog opened, then cloud drive finished
        // downloading the good list BEFORE the user clicked Yes.
        for file in [&cfg_path, &cfg_path.with_file_name("junction-config.json.bak")] {
            std::fs::write(file, "{ temporarily unreadable").unwrap();
        }
        assert!(config::load_config().unread);
        std::fs::write(&cfg_path, &good_raw).unwrap();

        let out = start_new_list_and_add_folder(&added.to_string_lossy(), true, false)
            .expect("should add normally once list is readable");
        assert_eq!(out.name, "NewSaves");

        // Both ExistingSaves AND NewSaves must be present, and NOTHING archived.
        let final_cfg = config::load_config();
        assert!(!final_cfg.unread);
        assert_eq!(final_cfg.junctions.len(), 2, "must keep ExistingSaves and add NewSaves");
        let archived_count = std::fs::read_dir(th.home.join(".lrgex"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("junction-config.unreadable-"))
            .count();
        assert_eq!(archived_count, 0, "must archive nothing when list recovered before Yes");
    }

    #[test]
    #[cfg(windows)]
    fn test_locked_primary_uses_bak_readonly_without_overwriting_and_allows_sync() {
        use std::os::windows::fs::OpenOptionsExt;

        let th = TempHome::new("locked_primary_bak");
        let f_a = th.sources.join("FolderA");
        let f_b = th.sources.join("FolderB");
        std::fs::create_dir_all(&f_a).unwrap();
        std::fs::create_dir_all(&f_b).unwrap();
        std::fs::write(f_a.join("a.txt"), b"alpha").unwrap();
        std::fs::write(f_b.join("b.txt"), b"beta").unwrap();

        let cfg_path = config::config_path();
        let bak_path = cfg_path.with_file_name("junction-config.json.bak");
        let _ = add_folder_config(&f_a.to_string_lossy(), true, false).unwrap();
        let older = std::fs::read(&cfg_path).unwrap();
        let _ = add_folder_config(&f_b.to_string_lossy(), true, false).unwrap();
        // A copy from 1.7.5: .bak has OLDER [FolderA], primary has NEWER [FolderA, FolderB]
        std::fs::write(&bak_path, older).unwrap();

        let newer_primary = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(newer_primary.contains("FolderA") && newer_primary.contains("FolderB"));
        assert!(bak_path.exists());

        // Hold an EXCLUSIVE lock (share_mode = 0) on junction-config.json so it exists
        // but cannot be opened (simulating a short cloud drive lock).
        let lock_primary = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&cfg_path)
            .expect("exclusive lock on junction-config.json");

        // 1. load_config may read from .bak (not unread), and must write NOTHING.
        let cfg = config::load_config();
        assert!(!cfg.unread, "readable .bak during short primary lock must not mark unread");
        assert_eq!(cfg.junctions.len(), 1);
        assert!(cfg.junctions[0].source_path.contains("FolderA"));

        // 2. save_config must REFUSE to replace a primary that exists but cannot be opened.
        assert!(
            !config::save_config(&cfg),
            "save_config must refuse to replace an unopenable primary file"
        );
        assert!(set_max_versions(9).is_err());

        // 3. A short lock must NOT block syncing when .bak is readable.
        let rep = sync_all(true);
        assert!(!rep.aborted);
        assert_eq!(rep.ok_count, 1);
        assert_eq!(rep.fail_count, 0);

        // 4. Release the lock -> the NEWER primary file must still be intact (not overwritten by .bak!).
        drop(lock_primary);
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            newer_primary,
            "locked primary must never be overwritten by older .bak or healing save"
        );
        // 5. The next sync brings the old copy up to date.
        assert!(!sync_all(true).aborted);
        assert_eq!(std::fs::read(&bak_path).unwrap(), std::fs::read(&cfg_path).unwrap());
    }

    #[test]
    fn test_damaged_list_does_not_lose_the_newest_folder() {
        let th = TempHome::new("newest_folder");
        let cfg_path = config::config_path();
        for name in ["Minecraft", "GTA", "Sekiro"] {
            let folder = th.sources.join(name);
            std::fs::create_dir_all(&folder).unwrap();
            let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();
            std::fs::write(&cfg_path, "{ damaged").unwrap();
            let folders = config::load_config().junctions;
            assert!(folders.last().unwrap().source_path.ends_with(name), "{name} is lost");
        }
        assert_eq!(config::load_config().junctions.len(), 3);
    }

    #[test]
    fn test_empty_list_does_not_replace_a_copy_with_folders() {
        let th = TempHome::new("empty_list_copy");
        let folder = th.sources.join("Saves");
        std::fs::create_dir_all(&folder).unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();
        std::fs::write(config::config_path(), r#"{"Junctions":[]}"#).unwrap();
        config::update_list_copy();
        let copy = config::config_path().with_file_name("junction-config.json.bak");
        assert!(std::fs::read_to_string(copy).unwrap().contains("Saves"));
    }

    #[test]
    fn test_sync_all_mid_cycle_unread_aborts_without_writing_status_or_marker() {
        let th = TempHome::new("mid_cycle_unread");
        let f1 = th.sources.join("FirstFolder");
        let f2 = th.sources.join("SecondFolder");
        std::fs::create_dir_all(&f1).unwrap();
        std::fs::create_dir_all(&f2).unwrap();
        std::fs::write(f1.join("one.txt"), b"1").unwrap();
        std::fs::write(f2.join("two.txt"), b"2").unwrap();

        let _ = add_folder_config(&f1.to_string_lossy(), true, false).unwrap();
        let _ = add_folder_config(&f2.to_string_lossy(), true, false).unwrap();
        let cfg_path = config::config_path();
        let bak_path = cfg_path.with_file_name("junction-config.json.bak");
        let _ = std::fs::remove_file(health::status_path());
        let _ = std::fs::remove_file(config::last_sync_marker_path());

        let rep = sync_all_with_hook(true, |idx| {
            if idx == 0 {
                // Corrupt config and its copy right after the first folder finishes
                std::fs::write(&cfg_path, "{ unreadable mid-cycle").unwrap();
                std::fs::write(&bak_path, "{ unreadable mid-cycle").unwrap();
            }
        });

        assert!(rep.aborted, "sync_all must set aborted = true when config becomes unread mid-cycle");
        assert_eq!(rep.ok_count, 1);
        assert_eq!(rep.fail_count, 1);
        assert!(
            !health::status_path().exists(),
            "aborted mid-cycle sync must NOT write sync-status.json"
        );
        assert!(
            !config::last_sync_marker_path().exists(),
            "aborted mid-cycle sync must NOT write last-sync-complete marker"
        );
    }

    #[test]
    fn test_home_has_backups_ignores_user_files_and_desktop_ini_only_matches_real_archives() {
        let th = TempHome::new("home_has_backups_strict");

        // User's own backup/ folder with desktop.ini, photos, and non-matching files -> NOT LRGEX backups!
        std::fs::create_dir_all(th.home.join("backup").join("MyPhotos")).unwrap();
        std::fs::write(th.home.join("backup").join("desktop.ini"), b"[.ShellClassInfo]").unwrap();
        std::fs::write(th.home.join("backup").join("MyPhotos").join("pic.jpg"), b"jpg").unwrap();
        std::fs::write(th.home.join("backup").join("random.tar.zst"), b"not-in-key-subdir").unwrap();
        std::fs::create_dir_all(th.home.join("_versions").join("MyGame").join("not_a_stamp")).unwrap();
        std::fs::write(th.home.join("_versions").join("desktop.ini"), b"ini").unwrap();
        std::fs::write(
            th.home
                .join("_versions")
                .join("MyGame")
                .join("not_a_stamp")
                .join("fake.tar.zst"),
            b"fake",
        )
        .unwrap();

        assert!(
            !config::home_has_backups(&th.home),
            "user backup folder and desktop.ini must NOT trigger unread state"
        );
        assert!(!config::load_config().unread);
        let h = health::evaluate_health(true, false);
        assert_eq!(h.status, "GREEN");
        assert_eq!(h.label, "Ready — add a folder to start backing up");

        // Real LRGEX backup layout: backup/<key>/<key>.tar.zst -> detected!
        let real_bdir = th.home.join("backup").join("Saves_11223344");
        std::fs::create_dir_all(&real_bdir).unwrap();
        std::fs::write(real_bdir.join("Saves_11223344.tar.zst"), b"real-archive").unwrap();
        assert!(config::home_has_backups(&th.home));
        assert!(config::load_config().unread);

        // Remove real backup/, add real LRGEX snapshot layout: _versions/<key>/<YYYYMMDD_HHMMSS>/*.tar.zst -> detected!
        std::fs::remove_dir_all(&real_bdir).unwrap();
        assert!(!config::home_has_backups(&th.home));
        let real_vdir = th
            .home
            .join("_versions")
            .join("Saves_11223344")
            .join("20261222_083000");
        std::fs::create_dir_all(&real_vdir).unwrap();
        std::fs::write(real_vdir.join("Saves_11223344.tar.zst"), b"real-snap").unwrap();
        assert!(config::home_has_backups(&th.home));
        assert!(config::load_config().unread);
    }

    #[test]
    #[cfg(windows)]
    fn test_archive_rollback_restores_old_files_when_archiving_fails_halfway() {
        use std::os::windows::fs::OpenOptionsExt;

        let th = TempHome::new("archive_rollback");
        let cfg_path = config::config_path();
        let bak_path = cfg_path.with_file_name("junction-config.json.bak");
        let damaged_primary = "{ damaged primary to keep";
        let damaged_bak = "{ damaged bak locked";
        std::fs::write(&cfg_path, damaged_primary).unwrap();
        std::fs::write(&bak_path, damaged_bak).unwrap();

        // Exclusively lock .bak so primary renames to dated file, then .bak rename+copy BOTH fail ->
        // rollback MUST move primary right back to junction-config.json!
        let lock_bak = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&bak_path)
            .expect("exclusive lock on .bak");

        assert!(config::archive_unreadable_config().is_err());
        drop(lock_bak);

        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            damaged_primary,
            "primary file must be restored verbatim after mid-archive failure"
        );
        assert_eq!(std::fs::read_to_string(&bak_path).unwrap(), damaged_bak);
        let leftover_archives = std::fs::read_dir(th.home.join(".lrgex"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("junction-config.unreadable-"))
            .count();
        assert_eq!(leftover_archives, 0, "rollback must leave no partial archived files behind");
    }

    #[test]
    fn test_invalid_utf8_primary_with_good_bak_repairs_and_allows_save() {
        let th = TempHome::new("invalid_utf8_good_bak");
        let f_a = th.sources.join("FolderA");
        std::fs::create_dir_all(&f_a).unwrap();
        let _ = add_folder_config(&f_a.to_string_lossy(), true, false).unwrap();
        let _ = set_max_versions(3).unwrap(); // populates valid .bak

        let cfg_path = config::config_path();
        let bak_path = cfg_path.with_file_name("junction-config.json.bak");
        assert!(bak_path.exists());

        // Overwrite primary with invalid UTF-8 bytes — opened & read fine, so it is Damaged, NOT Locked!
        let bad_utf8: &[u8] = &[0xFF, 0xFE, 0x00, 0x80, b'{', b'}'];
        std::fs::write(&cfg_path, bad_utf8).unwrap();

        let cfg = config::load_config();
        assert!(!cfg.unread, "invalid UTF-8 primary with good .bak must repair from .bak");
        assert_eq!(cfg.junctions.len(), 1);
        assert!(cfg.junctions[0].source_path.contains("FolderA"));
        // Primary on disk must now be valid UTF-8 JSON repaired from .bak
        let repaired_text = std::fs::read_to_string(&cfg_path)
            .expect("repaired junction-config.json must be valid UTF-8");
        assert!(repaired_text.contains("FolderA"));

        // Subsequent settings save must succeed (not refused as LockedOrUnopenable!)
        assert_eq!(set_max_versions(6).expect("save after UTF-8 repair must work"), 6);
        assert_eq!(config::load_config().max_versions, 6);
    }

    #[test]
    fn test_invalid_utf8_primary_without_bak_is_unread_and_import_archives_it() {
        let th = TempHome::new("invalid_utf8_no_bak");
        let cfg_path = config::config_path();
        let bad_utf8: &[u8] = &[0xFF, 0xFE, 0x00, 0x80, 0xC0, 0xAF];
        std::fs::write(&cfg_path, bad_utf8).unwrap();

        assert!(config::load_config().unread, "invalid UTF-8 primary with no .bak must be unread");
        assert!(config::try_load_config().is_err());

        let f_imp = th.sources.join("ImportedAfterUtf8");
        std::fs::create_dir_all(&f_imp).unwrap();
        let import_file = th.root.join("import.json");
        let good_json = serde_json::json!({
            "Junctions": [{
                "SourcePath": f_imp.to_string_lossy(),
                "AutoRestore": true,
                "Created": "2026-12-22 09:00:00 AM",
                "IsGame": false
            }],
            "SyncIntervalMinutes": 180,
            "ExcludedNames": [],
            "MaxVersions": 4
        });
        std::fs::write(&import_file, serde_json::to_string_pretty(&good_json).unwrap()).unwrap();

        // Import must work (not blocked by save_config treating invalid UTF-8 as LockedOrUnopenable)
        let count = import_config(&import_file).expect("import must succeed over invalid UTF-8 primary");
        assert_eq!(count, 1);
        let loaded = config::load_config();
        assert!(!loaded.unread);
        assert_eq!(loaded.junctions.len(), 1);
        assert_eq!(loaded.sync_interval_minutes, 180);

        // Damaged invalid-UTF-8 file must be preserved verbatim under dated archive name
        let archived = std::fs::read_dir(th.home.join(".lrgex"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .find(|n| n.starts_with("junction-config.unreadable-") && n.ends_with(".json"))
            .expect("dated archive of invalid-UTF-8 primary must exist");
        assert_eq!(
            std::fs::read(th.home.join(".lrgex").join(archived)).unwrap(),
            bad_utf8
        );
    }

    #[test]
    fn test_auto_restore_logging_includes_real_reason_in_sync_all_and_try_run_auto_restore() {
        let th = TempHome::new("autorestore_log_reason");

        // 1. Missing folder with NO backup -> both sync_all and try_run_auto_restore must log
        //    the real reason ("backup missing") instead of bare "restore failed" or silence.
        let missing = th.sources.join("NoBackupSaves");
        std::fs::create_dir_all(&missing).unwrap();
        let _ = add_folder_config(&missing.to_string_lossy(), true, false).unwrap();
        std::fs::remove_dir_all(&missing).unwrap();

        let _ = std::fs::remove_file(synclog::log_path());
        let rep = sync_all(true);
        assert_eq!(rep.fail_count, 1);
        let log_sync = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(
            log_sync.contains("[FAIL] NoBackupSaves  -  restore failed: backup missing"),
            "sync_all must log the real restore failure reason:\n{}",
            log_sync
        );

        let _ = std::fs::remove_file(synclog::log_path());
        assert_eq!(try_run_auto_restore().unwrap(), 0);
        let log_ar_fail = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(
            log_ar_fail.contains("[FAIL] NoBackupSaves  -  restore failed: backup missing"),
            "try_run_auto_restore must log the real restore failure reason:\n{}",
            log_ar_fail
        );

        // 2. Missing folder WITH a real backup -> try_run_auto_restore restores it and logs [RESTORE]
        let restorable = th.sources.join("GoodSaves");
        std::fs::create_dir_all(&restorable).unwrap();
        std::fs::write(restorable.join("slot1.sav"), b"save-bytes").unwrap();
        let _ = add_folder(&restorable.to_string_lossy(), true, false, true).unwrap();
        let _ = remove_folder("NoBackupSaves", false).unwrap();
        std::fs::remove_dir_all(&restorable).unwrap();

        let _ = std::fs::remove_file(synclog::log_path());
        assert_eq!(try_run_auto_restore().unwrap(), 1);
        assert!(restorable.join("slot1.sav").exists());
        let log_ar_ok = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(
            log_ar_ok.contains("[RESTORE] GoodSaves  -  was missing, restored"),
            "try_run_auto_restore must log [RESTORE] on success:\n{}",
            log_ar_ok
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_save_move_locked_file_rolls_back_keeps_marker_dedups_log_then_retries_on_unlock() {
        use std::os::windows::fs::OpenOptionsExt;

        let _mig_guard = MIGRATION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _pair_guard = sync::acquire_pair_lock(30_000).expect("test pair lock");
        let th = TempHome::new("save_move_locked");
        let root = th.sources.join("Games");
        let game = root.join("GameA");
        let old_saves = game.join("111").join("savedata");
        let new_id = game.join("222");
        std::fs::create_dir_all(&old_saves).unwrap();
        std::fs::create_dir_all(&new_id).unwrap();
        std::fs::write(old_saves.join("aaa_first.sav"), b"first-save").unwrap();
        let locked_src = old_saves.join("zzz_locked.sav");
        std::fs::write(&locked_src, b"second-save").unwrap();

        let _ = add_folder_config(&root.to_string_lossy(), true, true).unwrap();
        sync::set_migration_pending();
        let _ = std::fs::remove_file(synclog::log_path());

        // Hold an exclusive lock on one source save file so copy fails mid-folder.
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked_src)
            .expect("open source file exclusively");

        let outcomes1 = sync::run_migration_check();
        assert_eq!(outcomes1.len(), 1, "expected one failed outcome: {:?}", outcomes1);
        assert!(
            matches!(outcomes1[0], sync::MigrationOutcome::Failed { .. }),
            "locked copy must report Failed: {:?}",
            outcomes1
        );
        assert!(
            outcomes1[0].moved_message().is_none(),
            "failed outcome must never provide a moved display message"
        );
        // Target must be rolled back completely (no partial savedata dir, no temp files).
        assert_eq!(
            std::fs::read_dir(&new_id).unwrap().count(),
            0,
            "target must be back to its empty pre-run state after rollback"
        );
        // Source 111 must remain untouched.
        assert_eq!(std::fs::read(old_saves.join("aaa_first.sav")).unwrap(), b"first-save");
        assert!(sync::migration_pending(), "marker must be kept after failure");

        let log1 = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert_eq!(
            log1.matches("[MIGRATE-FAIL]").count(),
            1,
            "first failure must be logged once with reason:\n{}",
            log1
        );

        // Second check while still locked (simulating 30s GUI timer): must NOT flood sync.log.
        let outcomes2 = sync::run_migration_check();
        assert_eq!(outcomes2.len(), 1);
        assert!(matches!(outcomes2[0], sync::MigrationOutcome::Failed { .. }));
        assert!(sync::migration_pending(), "marker must stay active on repeated failure");
        let log2 = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert_eq!(
            log2.matches("[MIGRATE-FAIL]").count(),
            1,
            "repeated identical failure must not flood sync.log:\n{}",
            log2
        );

        // Unlock and retry: next run must move all files and clear the marker.
        drop(lock);
        let outcomes3 = sync::run_migration_check();
        assert_eq!(outcomes3.len(), 1, "expected one moved outcome: {:?}", outcomes3);
        assert_eq!(outcomes3[0].moved_message(), Some("GameA: 111 → 222"));
        assert_eq!(
            std::fs::read(new_id.join("savedata").join("aaa_first.sav")).unwrap(),
            b"first-save"
        );
        assert_eq!(
            std::fs::read(new_id.join("savedata").join("zzz_locked.sav")).unwrap(),
            b"second-save"
        );
        // Source 111 still untouched.
        assert_eq!(std::fs::read(&locked_src).unwrap(), b"second-save");
        assert!(
            !sync::migration_pending(),
            "marker must be cleared once migration succeeds with zero failures"
        );
        let log3 = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(
            log3.contains("[MIGRATE] GameA: 111 → 222"),
            "successful retry must log [MIGRATE]:\n{}",
            log3
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_save_move_preserves_game_created_target_files_on_failure_and_success() {
        use std::os::windows::fs::OpenOptionsExt;

        let _mig_guard = MIGRATION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _pair_guard = sync::acquire_pair_lock(30_000).expect("test pair lock");
        let th = TempHome::new("save_move_preserve");
        let root = th.sources.join("Games");
        let game = root.join("GameB");
        let old_id = game.join("111");
        let new_id = game.join("222");
        std::fs::create_dir_all(old_id.join("savedata")).unwrap();
        std::fs::create_dir_all(old_id.join("extra")).unwrap();
        std::fs::write(old_id.join("screeninfo.cfg"), b"old-1080p").unwrap();
        std::fs::write(old_id.join("extra").join("bonus.dat"), b"bonus-bytes").unwrap();
        std::fs::write(old_id.join("savedata").join("aaa.sav"), b"save-a").unwrap();
        let locked_src = old_id.join("savedata").join("zzz.sav");
        std::fs::write(&locked_src, b"save-z").unwrap();

        // Game created screeninfo.cfg and an empty savedata folder in the new ID folder.
        std::fs::create_dir_all(new_id.join("savedata")).unwrap();
        std::fs::write(new_id.join("screeninfo.cfg"), b"fresh-1440p").unwrap();

        let _ = add_folder_config(&root.to_string_lossy(), true, true).unwrap();
        sync::set_migration_pending();

        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked_src)
            .expect("open source file exclusively");

        let failed = sync::run_migration_check();
        assert_eq!(failed.len(), 1);
        assert!(matches!(failed[0], sync::MigrationOutcome::Failed { .. }));
        // Pre-existing game file and pre-existing empty dir MUST be untouched after failure.
        assert_eq!(
            std::fs::read(new_id.join("screeninfo.cfg")).unwrap(),
            b"fresh-1440p",
            "game-created file in target must be untouched after failure"
        );
        assert!(
            new_id.join("savedata").is_dir(),
            "pre-existing savedata folder must not be removed by rollback"
        );
        assert_eq!(
            std::fs::read_dir(new_id.join("savedata")).unwrap().count(),
            0,
            "only files copied by this run must be removed from pre-existing savedata folder"
        );
        assert!(
            !new_id.join("extra").exists(),
            "folder created by this run must be removed by rollback"
        );
        assert!(sync::migration_pending(), "marker must remain after failure");

        // Unlock and verify success preserves the game's screeninfo.cfg too.
        drop(lock);
        let moved = sync::run_migration_check();
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].moved_message(), Some("GameB: 111 → 222"));
        assert_eq!(
            std::fs::read(new_id.join("screeninfo.cfg")).unwrap(),
            b"fresh-1440p",
            "game-created file in target must never be overwritten on success"
        );
        assert_eq!(std::fs::read(new_id.join("savedata").join("aaa.sav")).unwrap(), b"save-a");
        assert_eq!(std::fs::read(new_id.join("savedata").join("zzz.sav")).unwrap(), b"save-z");
        assert_eq!(std::fs::read(new_id.join("extra").join("bonus.dat")).unwrap(), b"bonus-bytes");
        assert!(!sync::migration_pending(), "marker must clear once all moves succeed");
    }

    #[test]
    #[cfg(windows)]
    fn test_save_move_one_game_fails_another_succeeds_keeps_marker_until_all_done() {
        use std::os::windows::fs::OpenOptionsExt;

        let _mig_guard = MIGRATION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _pair_guard = sync::acquire_pair_lock(30_000).expect("test pair lock");
        let th = TempHome::new("save_move_mixed");
        let root = th.sources.join("Games");

        let game_fail = root.join("GameFail");
        std::fs::create_dir_all(game_fail.join("111").join("savedata")).unwrap();
        std::fs::create_dir_all(game_fail.join("222")).unwrap();
        std::fs::write(game_fail.join("111").join("savedata").join("a.sav"), b"fail-a").unwrap();
        let locked_src = game_fail.join("111").join("savedata").join("b.sav");
        std::fs::write(&locked_src, b"fail-b").unwrap();

        let game_ok = root.join("GameOk");
        std::fs::create_dir_all(game_ok.join("333").join("savedata")).unwrap();
        std::fs::create_dir_all(game_ok.join("444")).unwrap();
        std::fs::write(game_ok.join("333").join("savedata").join("slot1.sav"), b"ok-save").unwrap();

        let _ = add_folder_config(&root.to_string_lossy(), true, true).unwrap();
        sync::set_migration_pending();

        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked_src)
            .expect("open source file exclusively");

        let outcomes1 = sync::run_migration_check();
        assert_eq!(outcomes1.len(), 2, "expected 1 Moved + 1 Failed: {:?}", outcomes1);
        assert!(
            outcomes1.iter().any(|o| matches!(o, sync::MigrationOutcome::Failed { parent_name, .. } if parent_name == "GameFail")),
            "GameFail must report Failed: {:?}",
            outcomes1
        );
        assert!(
            outcomes1.iter().any(|o| o.moved_message() == Some("GameOk: 333 → 444")),
            "GameOk must report Moved: {:?}",
            outcomes1
        );
        // GameOk was moved completely; GameFail was rolled back cleanly.
        assert_eq!(
            std::fs::read(game_ok.join("444").join("savedata").join("slot1.sav")).unwrap(),
            b"ok-save"
        );
        assert_eq!(std::fs::read_dir(game_fail.join("222")).unwrap().count(), 0);
        // Marker MUST stay because GameFail still needs a retry!
        assert!(
            sync::migration_pending(),
            "marker must be kept when one game fails even if another game moved fine"
        );

        // Unlock GameFail and retry: GameOk is already migrated, GameFail now succeeds and marker clears.
        drop(lock);
        let outcomes2 = sync::run_migration_check();
        assert_eq!(outcomes2.len(), 1, "only GameFail should remain to migrate: {:?}", outcomes2);
        assert_eq!(outcomes2[0].moved_message(), Some("GameFail: 111 → 222"));
        assert_eq!(
            std::fs::read(game_fail.join("222").join("savedata").join("a.sav")).unwrap(),
            b"fail-a"
        );
        assert_eq!(
            std::fs::read(game_fail.join("222").join("savedata").join("b.sav")).unwrap(),
            b"fail-b"
        );
        assert!(
            !sync::migration_pending(),
            "marker must be cleared after the remaining failed game succeeds"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_save_move_busy_pair_lock_does_nothing_and_keeps_marker() {
        let _mig_guard = MIGRATION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let th = TempHome::new("save_move_busy_lock");
        let root = th.sources.join("Games");
        let game = root.join("GameBusy");
        std::fs::create_dir_all(game.join("111").join("savedata")).unwrap();
        std::fs::create_dir_all(game.join("222")).unwrap();
        std::fs::write(game.join("111").join("savedata").join("slot.sav"), b"save-bytes").unwrap();

        let _ = add_folder_config(&root.to_string_lossy(), true, true).unwrap();
        sync::set_migration_pending();

        // Hold global pair lock on another thread -> both migrate_save_ids and run_migration_check
        // must do nothing, report nothing as moved, and keep the marker.
        let (release_tx, handle) = hold_pair_lock_on_other_thread();
        assert!(
            sync::migrate_save_ids(&root).is_empty(),
            "migrate_save_ids must do nothing when global pair lock is busy"
        );
        assert!(
            sync::run_migration_check().is_empty(),
            "run_migration_check must do nothing when global pair lock is busy"
        );
        assert_eq!(
            std::fs::read_dir(game.join("222")).unwrap().count(),
            0,
            "target must remain untouched while pair lock is held"
        );
        assert!(
            sync::migration_pending(),
            "marker must be kept when migration skipped due to busy pair lock"
        );

        drop(release_tx);
        handle.join().unwrap();

        // Once the lock is free, the next run moves all saves and clears the marker.
        let _pair_guard = sync::acquire_pair_lock(30_000).expect("test pair lock");
        let moved = sync::run_migration_check();
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].moved_message(), Some("GameBusy: 111 → 222"));
        assert_eq!(
            std::fs::read(game.join("222").join("savedata").join("slot.sav")).unwrap(),
            b"save-bytes"
        );
        assert!(!sync::migration_pending());
    }

    #[test]
    #[cfg(windows)]
    fn test_save_move_dead_stage_dir_is_excluded_and_cleaned_on_next_run() {
        let _mig_guard = MIGRATION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _pair_guard = sync::acquire_pair_lock(30_000).expect("test pair lock");
        let th = TempHome::new("save_move_dead_stage");
        let root = th.sources.join("Games");
        let game = root.join("GameStage");
        std::fs::create_dir_all(game.join("111").join("savedata")).unwrap();
        std::fs::create_dir_all(game.join("222")).unwrap();
        std::fs::write(game.join("111").join("savedata").join("slot.sav"), b"real-save").unwrap();

        // Simulate a leftover staging folder from a killed process (dead PID 99999999).
        let dead_stage = game.join(".lrgex_mig_99999999_0");
        std::fs::create_dir_all(dead_stage.join("savedata")).unwrap();
        std::fs::write(dead_stage.join("savedata").join("partial.sav"), b"partial").unwrap();

        // Folder containing ONLY a dead staging dir must NOT be detected as a game folder.
        let stage_only = th.sources.join("StageOnly");
        std::fs::create_dir_all(
            stage_only.join(".lrgex_mig_99999999_1").join("111").join("savedata"),
        )
        .unwrap();
        std::fs::write(
            stage_only
                .join(".lrgex_mig_99999999_1")
                .join("111")
                .join("savedata")
                .join("x.sav"),
            b"x",
        )
        .unwrap();
        assert!(
            !sync::is_game_folder(&stage_only.to_string_lossy()),
            "leftover staging folder must never be treated as a save folder"
        );
        assert!(
            sync::should_skip_pub(".lrgex_mig_99999999_0"),
            "gamescan must skip leftover staging folders"
        );

        // walk_tree (used by backups) must never back up leftover staging folders.
        let (files, _, _) = sync::walk_tree(&root, &[]).expect("walk_tree");
        assert!(
            !files
                .iter()
                .any(|f| f.rel.to_string_lossy().contains(".lrgex_mig_")),
            "backup walk must exclude leftover staging folders: {:?}",
            files.iter().map(|f| &f.rel).collect::<Vec<_>>()
        );

        // Next migration run removes the dead staging folder and completes the real move.
        let _ = add_folder_config(&root.to_string_lossy(), true, true).unwrap();
        sync::set_migration_pending();
        let outcomes = sync::run_migration_check();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].moved_message(), Some("GameStage: 111 → 222"));
        assert!(!dead_stage.exists(), "dead staging folder must be removed on next run");
        assert_eq!(
            std::fs::read(game.join("222").join("savedata").join("slot.sav")).unwrap(),
            b"real-save"
        );
        assert!(!sync::migration_pending());
    }

    #[test]
    #[cfg(windows)]
    fn test_save_move_copy_failure_reason_omits_temp_name_and_dedups_across_ticks() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{LockFile, UnlockFile};

        let _mig_guard = MIGRATION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _pair_guard = sync::acquire_pair_lock(30_000).expect("test pair lock");
        let th = TempHome::new("save_move_reason_dedup");
        let root = th.sources.join("Games");
        let game = root.join("GameDedup");
        std::fs::create_dir_all(game.join("111").join("savedata")).unwrap();
        std::fs::create_dir_all(game.join("222")).unwrap();
        let src_file = game.join("111").join("savedata").join("locked_bytes.sav");
        std::fs::write(&src_file, b"0123456789").unwrap();

        let _ = add_folder_config(&root.to_string_lossy(), true, true).unwrap();
        sync::set_migration_pending();
        let _ = std::fs::remove_file(synclog::log_path());

        // Lock a byte range (allowing open, failing read/copy with ERROR_LOCK_VIOLATION).
        // Previously, the copy error embedded the incrementing temp filename, so every tick
        // produced a different reason string and flooded sync.log.
        let fh = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE
            .open(&src_file)
            .expect("open for byte-range lock");
        let locked = unsafe { LockFile(fh.as_raw_handle() as _, 0, 0, 10, 0) };
        assert_ne!(locked, 0, "LockFile must succeed");

        let outcomes1 = sync::run_migration_check();
        let outcomes2 = sync::run_migration_check();
        assert_eq!(outcomes1.len(), 1);
        assert_eq!(outcomes2.len(), 1);
        assert_eq!(
            outcomes1[0], outcomes2[0],
            "identical failure across ticks must produce the exact same reason"
        );
        match &outcomes1[0] {
            sync::MigrationOutcome::Failed { reason, .. } => {
                assert!(
                    !reason.contains(".lrgex_mig_") && !reason.contains(".tmp"),
                    "failure reason must not contain temp names: {}",
                    reason
                );
            }
            other => panic!("expected Failed, got {:?}", other),
        }
        let log = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert_eq!(
            log.matches("[MIGRATE-FAIL]").count(),
            1,
            "same copy failure across ticks must be logged only once:\n{}",
            log
        );

        unsafe {
            let _ = UnlockFile(fh.as_raw_handle() as _, 0, 0, 10, 0);
        }
        drop(fh);

        let outcomes3 = sync::run_migration_check();
        assert_eq!(outcomes3.len(), 1);
        assert_eq!(outcomes3[0].moved_message(), Some("GameDedup: 111 → 222"));
        assert!(!sync::migration_pending());
    }

    #[test]
    fn test_window_config_state_changes_after_repair_auto_restore_and_import() {
        let _pair_guard = sync::acquire_pair_lock(30_000).expect("test pair lock");
        let th = TempHome::new("window_state_changes");
        let dir_a = th.sources.join("FolderA");
        let dir_b = th.sources.join("FolderB");
        let dir_c = th.sources.join("FolderC");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::create_dir_all(&dir_c).unwrap();
        std::fs::write(dir_a.join("save.dat"), b"data").unwrap();

        let _ = add_folder(&dir_a.to_string_lossy(), true, false, true).unwrap();
        let s0 = config::peek_config_state();
        assert!(!s0.0);

        // 1. Repair changes source_path while folder count stays 1 -> window state MUST change.
        let _ = repair_folder("FolderA", &dir_b.to_string_lossy()).unwrap();
        let s1 = config::peek_config_state();
        assert!(!s1.0);
        assert_ne!(s0, s1, "window config state must change after repair");

        // 2. Auto-restore toggle keeps folder count 1 -> window state MUST change.
        let _ = set_auto_restore("FolderB", false).unwrap();
        let s2 = config::peek_config_state();
        assert!(!s2.0);
        assert_ne!(s1, s2, "window config state must change after auto-restore toggle");

        // 3. Import replacing with another 1-folder config -> window state MUST change.
        let import_file = th.root.join("import.json");
        let import_json = serde_json::json!({
            "Junctions": [{
                "SourcePath": dir_c.to_string_lossy(),
                "AutoRestore": true,
                "Created": "2026-12-22 10:00:00 AM",
                "IsGame": false
            }],
            "SyncIntervalMinutes": 30,
            "MaxVersions": 4,
            "ExcludedNames": ["tmp"]
        });
        std::fs::write(&import_file, serde_json::to_string_pretty(&import_json).unwrap()).unwrap();
        assert_eq!(import_config(&import_file).unwrap(), 1);
        let s3 = config::peek_config_state();
        assert!(!s3.0);
        assert_ne!(s2, s3, "window config state must change after import even with same folder count");
    }

    #[test]
    #[cfg(windows)]
    fn test_delete_backup_reports_error_when_backup_file_is_locked() {
        use std::os::windows::fs::OpenOptionsExt;

        let th = TempHome::new("delete_backup_locked");
        let src = th.sources.join("LockedDel");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("save.dat"), b"bytes").unwrap();

        let added = add_folder(&src.to_string_lossy(), true, false, true).unwrap();
        assert!(added.sync_ok);
        let backup_file = config::backup_file_for(&added.path);
        assert!(backup_file.exists());

        // Hold an exclusive handle (no FILE_SHARE_DELETE, like a cloud drive or AV lock)
        // so Windows refuses remove_dir_all.
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&backup_file)
            .expect("lock backup archive");

        // Both GUI helper (delete_folder_backup) and CLI/ops helper (remove_folder) must fail honestly.
        let gui_err = delete_folder_backup(&added.path, 30_000)
            .expect_err("delete_folder_backup must report remove_dir_all failure");
        assert!(gui_err.contains("Could not delete backup files"), "err={}", gui_err);

        let cli_err = remove_folder_with_timeout("LockedDel", true, 30_000)
            .expect_err("remove_folder --delete-backup must fail when backup file is locked");
        assert!(cli_err.contains("Could not delete backup files"), "err={}", cli_err);
        assert_eq!(
            config::load_config().junctions.len(),
            1,
            "folder must stay in config when backup deletion fails so customer can retry"
        );

        drop(lock);

        let ok = remove_folder_with_timeout("LockedDel", true, 30_000)
            .expect("retry after unlock must succeed");
        assert!(ok.backup_deleted);
        assert!(!backup_file.exists());
        assert_eq!(config::load_config().junctions.len(), 0);
    }

    #[test]
    fn test_import_config_refuses_missing_junctions_and_registers_changed_interval() {
        let th = TempHome::new("import_validate_interval");
        let dir_a = th.sources.join("Existing");
        let dir_b = th.sources.join("Imported");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        let _ = add_folder_config(&dir_a.to_string_lossy(), true, false).unwrap();
        let _ = set_interval(60, false).unwrap();
        let cfg_before = std::fs::read_to_string(config::config_path()).unwrap();

        // 1. Empty object {} or object without Junctions array must be refused, leaving config untouched.
        for (name, body) in [
            ("empty.json", "{}"),
            ("unrelated.json", r#"{"SyncIntervalMinutes": 30}"#),
            ("bad_type.json", r#"{"Junctions": "not-an-array"}"#),
        ] {
            let p = th.root.join(name);
            std::fs::write(&p, body).unwrap();
            let err = import_config(&p).expect_err(name);
            assert!(err.contains("Invalid format"), "file={} err={}", name, err);
            assert_eq!(
                std::fs::read_to_string(config::config_path()).unwrap(),
                cfg_before,
                "invalid import '{}' must not alter existing config",
                name
            );
        }

        // 2. Real 1.7.5 export with SAME interval succeeds even if task registration would fail.
        let v175_same = th.root.join("v175_same.json");
        std::fs::write(
            &v175_same,
            serde_json::to_string_pretty(&serde_json::json!({
                "Junctions": [{
                    "SourcePath": dir_b.to_string_lossy(),
                    "AutoRestore": true,
                    "Created": "2026-12-20 10:00:00 AM",
                    "IsGame": false
                }],
                "SyncIntervalMinutes": 60,
                "ExcludedNames": ["tmp"],
                "MaxVersions": 2
            }))
            .unwrap(),
        )
        .unwrap();
        sync::set_test_task_register_result(Some(false));
        assert_eq!(import_config(&v175_same).unwrap(), 1);

        // 3. Import with CHANGED interval calls register_sync_task and reports error if it fails.
        let v175_changed = th.root.join("v175_changed.json");
        std::fs::write(
            &v175_changed,
            serde_json::to_string_pretty(&serde_json::json!({
                "Junctions": [{
                    "SourcePath": dir_b.to_string_lossy(),
                    "AutoRestore": true,
                    "Created": "2026-12-20 10:00:00 AM",
                    "IsGame": false
                }],
                "SyncIntervalMinutes": 120,
                "ExcludedNames": [],
                "MaxVersions": 3
            }))
            .unwrap(),
        )
        .unwrap();
        sync::set_test_task_register_result(Some(false));
        let err = import_config(&v175_changed)
            .expect_err("import with changed interval must fail when task registration fails");
        assert!(err.contains("scheduled task") && err.contains("NOT applied"), "err={}", err);

        // 4. When task registration succeeds, import succeeds cleanly.
        sync::set_test_task_register_result(Some(true));
        assert_eq!(import_config(&v175_changed).unwrap(), 1);
        assert_eq!(config::load_config().sync_interval_minutes, 120);
    }

    #[test]
    fn test_test_only_env_hooks_are_gated_behind_debug_assertions() {
        // Point (2): ensure none of the debug test hooks can leak into release builds.
        for (file, src, needle) in [
            ("src/sync.rs", include_str!("sync.rs"), "\"LRGEX_TEST_LOCK_TIMEOUT_MS\""),
            ("src/sync.rs", include_str!("sync.rs"), "\"LRGEX_TEST_TASK_REGISTER\""),
            ("src/gameplaces.rs", include_str!("gameplaces.rs"), "\"LRGEX_TEST_SCAN_PROFILE\""),
        ] {
            let matches: Vec<usize> = src.match_indices(needle).map(|(i, _)| i).collect();
            assert!(!matches.is_empty(), "{} missing {}", file, needle);
            for pos in matches {
                let window_start = pos.saturating_sub(260);
                let before = &src[window_start..pos];
                assert!(
                    before.contains("#[cfg(debug_assertions)]"),
                    "{} hook {} must be gated behind #[cfg(debug_assertions)]",
                    file,
                    needle
                );
            }
        }
    }

    #[test]
    #[cfg(windows)]
    fn test_set_interval_reports_error_when_rollback_save_fails() {
        use std::os::windows::fs::OpenOptionsExt;

        let _th = TempHome::new("interval_rollback_fail");
        let _ = set_interval(60, false).unwrap();

        let cfg_path = config::config_path();
        let mut lock_holder: Option<std::fs::File> = None;

        // Task registration fails, and while it runs junction-config.json becomes exclusively
        // locked so restoring the previous interval (60) fails too.
        let res = set_interval_with_register(120, |_| {
            lock_holder = Some(
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .share_mode(0)
                    .open(&cfg_path)
                    .expect("lock config exclusively"),
            );
            false
        });
        drop(lock_holder);

        let err = res.expect_err("failed rollback save must return Err, not Ok((120, false))");
        assert!(
            err.contains("could not restore the previous interval"),
            "must honestly report rollback save failure: {}",
            err
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_remove_delete_backup_reports_backup_already_deleted_if_config_save_fails() {
        use std::os::windows::fs::OpenOptionsExt;

        let th = TempHome::new("remove_save_fail_after_del");
        let src = th.sources.join("AlreadyDel");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("save.dat"), b"bytes").unwrap();

        let added = add_folder(&src.to_string_lossy(), true, false, true).unwrap();
        assert!(added.sync_ok);
        let backup_file = config::backup_file_for(&added.path);
        assert!(backup_file.exists());

        let cfg_path = config::config_path();
        let mut lock_holder: Option<std::fs::File> = None;

        let res = remove_folder_with_timeout_and_hook("AlreadyDel", true, 30_000, || {
            lock_holder = Some(
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .share_mode(0)
                    .open(&cfg_path)
                    .expect("lock config exclusively"),
            );
        });
        drop(lock_holder);

        assert!(!backup_file.exists(), "backup was deleted before save failure");
        let err = res.expect_err("must return Err when config save fails after backup delete");
        assert!(
            err.contains("already deleted"),
            "error must state backup was already deleted: {}",
            err
        );
    }

    #[test]
    fn test_import_config_refuses_lowercase_junctions_key() {
        let th = TempHome::new("import_lowercase_junctions");
        let existing = th.sources.join("RealSaves");
        std::fs::create_dir_all(&existing).unwrap();
        let _ = add_folder_config(&existing.to_string_lossy(), true, false).unwrap();
        let cfg_before = std::fs::read_to_string(config::config_path()).unwrap();

        let bad_lower = th.root.join("lower.json");
        std::fs::write(
            &bad_lower,
            serde_json::to_string_pretty(&serde_json::json!({
                "junctions": [{
                    "SourcePath": existing.to_string_lossy(),
                    "AutoRestore": true,
                    "Created": "t",
                    "IsGame": false
                }]
            }))
            .unwrap(),
        )
        .unwrap();

        let err = import_config(&bad_lower)
            .expect_err("lowercase 'junctions' key must be refused because Config only reads 'Junctions'");
        assert!(err.contains("Invalid format"), "err={}", err);
        assert_eq!(
            std::fs::read_to_string(config::config_path()).unwrap(),
            cfg_before,
            "real folder list must stay untouched"
        );
    }

    #[test]
    fn test_restore_version_reports_unread_list_and_requires_exact_id() {
        let th = TempHome::new("restore_version_unread_and_exact_id");
        let src = th.sources.join("VerFolder");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("f.txt"), b"v1").unwrap();
        let _ = add_folder(&src.to_string_lossy(), true, false, true).unwrap();
        std::fs::write(src.join("f.txt"), b"v2-longer").unwrap();
        let _ = sync(Some("VerFolder"), true).unwrap();

        let (_, versions) = list_versions("VerFolder").unwrap();
        assert_eq!(versions.len(), 1);
        let exact_id = versions[0].id.clone();
        let display_str = versions[0].display.clone();

        // Display format is NOT an exact ID and must be rejected, listing the exact ID.
        let err = restore_version("VerFolder", &display_str)
            .expect_err("display timestamp must not match exact ID requirement");
        assert!(err.contains(&exact_id), "error must list valid ID: {}", err);

        // Exact ID succeeds.
        assert!(restore_version("VerFolder", &exact_id).is_ok());
        assert_eq!(std::fs::read(src.join("f.txt")).unwrap(), b"v1");

        // Unreadable folder list must say the list cannot be read (NOT "not in your protected list").
        let cfg_path = config::config_path();
        let _ = std::fs::remove_file(cfg_path.with_file_name("junction-config.json.bak"));
        std::fs::write(&cfg_path, "{ corrupt json").unwrap();

        let unread_err = restore_version("VerFolder", &exact_id)
            .expect_err("restore_version must fail when list is unreadable");
        assert!(
            unread_err.contains(config::UNREAD_CONFIG_MSG),
            "expected unread-list error, got: {}",
            unread_err
        );
    }

    #[test]
    fn test_detect_existing_home_marker_bak_backups_and_versions() {
        let th = TempHome::new("detect_home_all_signals");

        // 1. Only `.lrgex\home` marker
        let p_marker = th.sources.join("MarkerOnly");
        let h_marker = p_marker.join("LRGEX-Restore");
        std::fs::create_dir_all(h_marker.join(".lrgex")).unwrap();
        std::fs::write(h_marker.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        assert_eq!(detect_existing_home(&p_marker), Some(h_marker.clone()));
        assert_eq!(detect_existing_home(&h_marker), Some(h_marker));

        // 2. Only `.lrgex\junction-config.json.bak`
        let p_bak = th.sources.join("BakOnly");
        let h_bak = p_bak.join("LRGEX-Restore");
        std::fs::create_dir_all(h_bak.join(".lrgex")).unwrap();
        std::fs::write(h_bak.join(".lrgex").join("junction-config.json.bak"), "{}").unwrap();
        assert_eq!(detect_existing_home(&p_bak), Some(h_bak));

        // 3. Only real LRGEX backup archive (`backup/<key>/<key>.tar.zst`)
        let p_bkp = th.sources.join("BackupOnly");
        let h_bkp = p_bkp.join("LRGEX-Restore");
        std::fs::create_dir_all(h_bkp.join("backup").join("Saves_12345678")).unwrap();
        std::fs::write(
            h_bkp.join("backup").join("Saves_12345678").join("Saves_12345678.tar.zst"),
            b"zst",
        )
        .unwrap();
        assert_eq!(detect_existing_home(&p_bkp), Some(h_bkp));

        // 4. Only real LRGEX version snapshot (`_versions/<key>/<YYYYMMDD_HHMMSS>/*.tar.zst`)
        let p_ver = th.sources.join("VersionsOnly");
        let h_ver = p_ver.join("LRGEX-Restore");
        std::fs::create_dir_all(
            h_ver.join("_versions").join("Saves_12345678").join("20261222_100000"),
        )
        .unwrap();
        std::fs::write(
            h_ver
                .join("_versions")
                .join("Saves_12345678")
                .join("20261222_100000")
                .join("snap.tar.zst"),
            b"zst",
        )
        .unwrap();
        assert_eq!(detect_existing_home(&p_ver), Some(h_ver));

        // 5. Non-LRGEX arbitrary `backup/desktop.ini` must NOT be treated as an existing home
        let p_fake = th.sources.join("UserOwnBackup");
        std::fs::create_dir_all(p_fake.join("backup")).unwrap();
        std::fs::write(p_fake.join("backup").join("desktop.ini"), b"ini").unwrap();
        assert_eq!(detect_existing_home(&p_fake), None);
    }

    #[test]
    fn test_init_home_seam_writes_registry_last_and_rolls_back() {
        let th = TempHome::new("init_seam_rollback");
        let seam_file = th.root.join("unit_os_state.json");
        config::test_os_seam::set_thread_state_path(Some(seam_file.clone()));

        struct SeamGuard;
        impl Drop for SeamGuard {
            fn drop(&mut self) {
                config::test_os_seam::set_thread_state_path(None);
            }
        }
        let _guard = SeamGuard;

        let old_home = th.sources.join("OldHome");
        std::fs::create_dir_all(old_home.join(".lrgex")).unwrap();
        std::fs::write(old_home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();

        let initial = config::test_os_seam::TestOsState {
            home_path: Some(old_home.to_string_lossy().to_string()),
            task_registered: true,
            task_exe: Some(old_home.join("LRGEXRestore.exe").to_string_lossy().to_string()),
            task_interval: Some(60),
            right_click_enabled: true,
            right_click_exe: Some(old_home.join("LRGEXRestore.exe").to_string_lossy().to_string()),
            fail_registry: true,
            fail_schedule: false,
            fail_right_click: false,
            ..Default::default()
        };
        config::test_os_seam::save(&initial).unwrap();

        let new_parent = th.sources.join("NewHomeRoot");
        std::fs::create_dir_all(&new_parent).unwrap();

        let opts = InitOptions {
            direct: false,
            detect_existing: true,
            register_schedule: true,
            enable_right_click: true,
            copy_exe: false,
            write_system_hooks: true,
        };
        let err = init_home(&new_parent, &opts).expect_err("registry failure must fail init");
        assert!(err.contains("HomePath"), "unexpected error: {}", err);

        // Schedule and right-click were rolled back, registry stayed at OldHome, and new subfolder was cleaned up
        assert_eq!(config::test_os_seam::load().unwrap(), initial);
        assert!(!new_parent.join("LRGEX-Restore").exists());
    }

    #[test]
    fn test_mark_is_game_flags_preserves_concurrent_changes_and_refuses_unread_or_newer() {
        let th = TempHome::new("mark_is_game");
        let game_dir = th.sources.join("SekiroMock");
        let other_dir = th.sources.join("Notes");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let game_str = game_dir.to_string_lossy().to_string();

        // Start with one grey folder.
        add_folder_config(&game_str, true, false).unwrap();
        assert!(!config::load_config().junctions[0].is_game);

        // Simulate concurrent user changes (different interval + second folder added)
        // before the background worker saves its `IsGame` flag.
        set_interval(60, false).unwrap();
        add_folder_config(&other_dir.to_string_lossy(), false, false).unwrap();

        assert!(mark_is_game_flags(&[game_str.clone()]));
        let after = config::load_config();
        assert_eq!(after.sync_interval_minutes, 60, "concurrent setting change must be kept");
        assert_eq!(after.junctions.len(), 2, "concurrently added folder must be kept");
        assert!(after.junctions[0].is_game, "matched folder must flip to is_game = true");
        assert!(!after.junctions[1].is_game, "unmatched folder must stay grey");

        // Second call is a no-op (already true).
        assert!(!mark_is_game_flags(&[game_str.clone()]));

        // Must refuse to write when config is unread (damaged without .bak).
        let cfg_path = config::config_path();
        let bak_path = cfg_path.with_file_name("junction-config.json.bak");
        let _ = std::fs::remove_file(&bak_path);
        std::fs::write(&cfg_path, "{broken").unwrap();
        assert!(!mark_is_game_flags(&[other_dir.to_string_lossy().to_string()]));
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), "{broken");

        // Must refuse to write when config is from a newer format.
        let newer = r#"{"Format": 99, "Junctions": []}"#;
        std::fs::write(&cfg_path, newer).unwrap();
        assert!(!mark_is_game_flags(&[other_dir.to_string_lossy().to_string()]));
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), newer);
    }

    #[test]
    fn test_find_existing_homes_below_depth_multiple_nested_and_links() {
        let th = TempHome::new("find_homes_below");
        let make_home = |dir: &Path| {
            std::fs::create_dir_all(dir.join(".lrgex")).unwrap();
            std::fs::write(dir.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        };

        // 1. None found in an ordinary folder tree.
        let none_root = th.sources.join("NoneRoot");
        std::fs::create_dir_all(none_root.join("Docs").join("Notes")).unwrap();
        assert!(find_existing_homes_below(&none_root).is_empty());

        // 2. Deeper home with a custom name (depth 2 and depth 3) -> found!
        let deep_root = th.sources.join("OneDriveRoot");
        let custom_home = deep_root.join("Backups").join("MySaveVault");
        make_home(&custom_home);
        let found = find_existing_homes_below(&deep_root);
        assert_eq!(found.len(), 1, "expected 1 deeper home, got {:?}", found);
        assert!(config::same_path(
            &found[0].to_string_lossy(),
            &custom_home.to_string_lossy()
        ));

        // 3. Two homes under the same parent -> both found.
        let two_root = th.sources.join("TwoHomesRoot");
        let h1 = two_root.join("Alpha").join("VaultOne");
        let h2 = two_root.join("Beta").join("Nested").join("VaultTwo"); // depth 3
        make_home(&h1);
        make_home(&h2);
        let found_two = find_existing_homes_below(&two_root);
        assert_eq!(found_two.len(), 2, "expected 2 homes, got {:?}", found_two);
        assert!(found_two
            .iter()
            .any(|p| config::same_path(&p.to_string_lossy(), &h1.to_string_lossy())));
        assert!(found_two
            .iter()
            .any(|p| config::same_path(&p.to_string_lossy(), &h2.to_string_lossy())));

        // 4. Level limit: depth 3 is found, depth 4 is NOT found.
        let depth_root = th.sources.join("DepthLimitRoot");
        let depth3 = depth_root.join("L1").join("L2").join("Depth3Home");
        let depth4 = depth_root.join("A1").join("A2").join("A3").join("Depth4Home");
        make_home(&depth3);
        make_home(&depth4);
        let found_depth = find_existing_homes_below(&depth_root);
        assert_eq!(found_depth.len(), 1, "only depth 3 must be found, got {:?}", found_depth);
        assert!(config::same_path(
            &found_depth[0].to_string_lossy(),
            &depth3.to_string_lossy()
        ));

        // 5. A home inside a home must NOT be reported as a second home.
        let nested_root = th.sources.join("NestedHomeRoot");
        let outer = nested_root.join("OldBackupFolder");
        let inner = outer.join("LRGEX-Restore");
        make_home(&outer);
        make_home(&inner);
        let found_nested = find_existing_homes_below(&nested_root);
        assert_eq!(
            found_nested.len(),
            1,
            "nested home inside a home must not count as a second hit: {:?}",
            found_nested
        );
        assert!(config::same_path(
            &found_nested[0].to_string_lossy(),
            &outer.to_string_lossy()
        ));
        // Calling directly on a home also never descends into it.
        assert!(find_existing_homes_below(&outer).is_empty());

        // 6. Symbolic link / directory junction is NOT followed.
        #[cfg(windows)]
        {
            let ext_home = th.sources.join("ExternalTargetHome");
            make_home(&ext_home);
            let link_root = th.sources.join("LinkRoot");
            std::fs::create_dir_all(&link_root).unwrap();
            let junction = link_root.join("LinkedVault");
            use std::os::windows::process::CommandExt;
            let status = std::process::Command::new("cmd.exe")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &junction.to_string_lossy(),
                    &ext_home.to_string_lossy(),
                ])
                .creation_flags(0x08000000u32)
                .status()
                .expect("mklink /J");
            assert!(status.success(), "mklink /J must succeed");
            assert!(
                find_existing_homes_below(&link_root).is_empty(),
                "directory junction must never be followed"
            );
            let _ = std::fs::remove_dir(&junction);
        }
    }

    #[test]
    fn test_random_restore_keeps_new_files_and_conflicts() {
        use std::collections::{BTreeMap, HashMap};
        use std::io::Read;

        const SEED: u64 = 0x5EED_2026_1224_1800;
        const ROUNDS: usize = 2_000;
        eprintln!(
            "test_random_restore_keeps_new_files_and_conflicts: seed=0x{:016x}, rounds={}",
            SEED, ROUNDS
        );

        struct Rng(u64);
        impl Rng {
            fn next_u64(&mut self) -> u64 {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                x
            }
            fn range(&mut self, n: usize) -> usize {
                (self.next_u64() as usize) % n
            }
            fn coin(&mut self, num: usize, den: usize) -> bool {
                self.range(den) < num
            }
            fn bytes(&mut self, min_len: usize, max_len: usize) -> Vec<u8> {
                let len = min_len + self.range(max_len - min_len + 1);
                let mut v = Vec::with_capacity(len);
                for _ in 0..len {
                    v.push((self.next_u64() & 0xFF) as u8);
                }
                v
            }
        }

        fn norm_key(rel: &str) -> String {
            rel.replace('\\', "/").to_lowercase()
        }

        fn path_conflicts_with(a_key: &str, b_key: &str) -> bool {
            let a_pref = format!("{}/", a_key);
            let b_pref = format!("{}/", b_key);
            b_key.starts_with(&a_pref) || a_key.starts_with(&b_pref)
        }

        fn clear_readonly_and_remove(path: &Path) {
            if !path.exists() {
                return;
            }
            fn walk_clear(p: &Path) {
                if let Ok(meta) = std::fs::symlink_metadata(p) {
                    if meta.permissions().readonly() {
                        let mut perm = meta.permissions();
                        perm.set_readonly(false);
                        let _ = std::fs::set_permissions(p, perm);
                    }
                    if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
                        if let Ok(rd) = std::fs::read_dir(p) {
                            for e in rd.flatten() {
                                walk_clear(&e.path());
                            }
                        }
                    }
                }
            }
            walk_clear(path);
            let _ = std::fs::remove_dir_all(path);
        }

        fn read_dir_files(root: &Path) -> HashMap<String, Vec<u8>> {
            fn walk(base: &Path, cur: &Path, out: &mut HashMap<String, Vec<u8>>) {
                let Ok(rd) = std::fs::read_dir(cur) else {
                    return;
                };
                for e in rd.flatten() {
                    let p = e.path();
                    let Ok(ft) = e.file_type() else { continue };
                    if ft.is_symlink() {
                        continue;
                    }
                    if ft.is_dir() {
                        walk(base, &p, out);
                    } else if ft.is_file() {
                        let rel = p.strip_prefix(base).unwrap().to_string_lossy().to_string();
                        let data = std::fs::read(&p).unwrap();
                        out.insert(norm_key(&rel), data);
                    }
                }
            }
            let mut out = HashMap::new();
            walk(root, root, &mut out);
            out
        }

        fn write_tar_zst_from_map(
            archive_path: &Path,
            files: &BTreeMap<String, (String, Vec<u8>, u32, u64)>,
            empty_dirs: &BTreeMap<String, (String, u32, u64)>,
        ) {
            std::fs::create_dir_all(archive_path.parent().unwrap()).unwrap();
            let f = std::fs::File::create(archive_path).unwrap();
            let enc = zstd::Encoder::new(f, 1).unwrap();
            let mut builder = tar::Builder::new(enc);
            for (_k, (orig_rel, attrs, ctime)) in empty_dirs {
                let ct = ctime.to_string();
                let at = attrs.to_string();
                builder
                    .append_pax_extensions([
                        ("SCHILY.creationtime", ct.as_bytes()),
                        ("LRGEX.fileattr", at.as_bytes()),
                    ])
                    .unwrap();
                let mut h = tar::Header::new_gnu();
                h.set_entry_type(tar::EntryType::Directory);
                h.set_size(0);
                h.set_mode(0o755);
                h.set_mtime(1_700_000_000);
                h.set_cksum();
                builder
                    .append_data(&mut h, orig_rel, std::io::empty())
                    .unwrap();
            }
            for (_k, (orig_rel, data, attrs, ctime)) in files {
                let ct = ctime.to_string();
                let at = attrs.to_string();
                builder
                    .append_pax_extensions([
                        ("SCHILY.creationtime", ct.as_bytes()),
                        ("LRGEX.fileattr", at.as_bytes()),
                    ])
                    .unwrap();
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                h.set_mtime(1_700_000_000);
                h.set_cksum();
                builder
                    .append_data(&mut h, orig_rel, &mut data.as_slice())
                    .unwrap();
            }
            builder.finish().unwrap();
            let mut enc = builder.into_inner().unwrap();
            std::io::Write::flush(&mut enc).unwrap();
            enc.finish().unwrap();
        }

        #[cfg(windows)]
        fn rand_set_meta(p: &Path, attrs: u32, ctime_secs: u64) {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
            use windows_sys::Win32::Storage::FileSystem::{
                CreateFileW, FileBasicInfo, GetFileAttributesW, SetFileInformationByHandle,
                FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
                FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM, FILE_BASIC_INFO,
                FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
                FILE_WRITE_ATTRIBUTES, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING,
            };
            const MASK: u32 = FILE_ATTRIBUTE_READONLY
                | FILE_ATTRIBUTE_HIDDEN
                | FILE_ATTRIBUTE_SYSTEM
                | FILE_ATTRIBUTE_ARCHIVE;
            let wide: Vec<u16> = p
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let cur = unsafe { GetFileAttributesW(wide.as_ptr()) };
            let desired = if cur == INVALID_FILE_ATTRIBUTES {
                attrs & MASK
            } else {
                (cur & !MASK) | (attrs & MASK)
            };
            let eff = if desired == 0 { FILE_ATTRIBUTE_NORMAL } else { desired };
            let h = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    FILE_WRITE_ATTRIBUTES,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS,
                    std::ptr::null_mut(),
                )
            };
            assert_ne!(h, INVALID_HANDLE_VALUE);
            let intervals = ctime_secs.saturating_add(11_644_473_600).saturating_mul(10_000_000) as i64;
            let info = FILE_BASIC_INFO {
                CreationTime: intervals,
                LastAccessTime: 0,
                LastWriteTime: 0,
                ChangeTime: 0,
                FileAttributes: eff,
            };
            let ok = unsafe {
                SetFileInformationByHandle(
                    h,
                    FileBasicInfo,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<FILE_BASIC_INFO>() as u32,
                )
            };
            unsafe { CloseHandle(h) };
            assert_ne!(ok, 0);
        }

        #[cfg(windows)]
        fn rand_get_meta(p: &Path) -> (u32, u64) {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY,
                FILE_ATTRIBUTE_SYSTEM,
            };
            const MASK: u32 = FILE_ATTRIBUTE_READONLY
                | FILE_ATTRIBUTE_HIDDEN
                | FILE_ATTRIBUTE_SYSTEM
                | FILE_ATTRIBUTE_ARCHIVE;
            let m = std::fs::symlink_metadata(p).unwrap();
            let ctime = m
                .created()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            (m.file_attributes() & MASK, ctime)
        }

        const EMPTY_DIR_POOL: &[&str] = &[
            "empty_top",
            "empty_hidden_box",
            "sub/empty_nested",
            "deep_empty/level2/leaf_empty",
            "مجلد_فارغ",
        ];

        const ATTR_CHOICES: &[u32] = &[
            0x20,                   // Archive (normal)
            0x00,                   // Archive cleared
            0x01 | 0x20,            // ReadOnly + Archive
            0x02 | 0x20,            // Hidden + Archive
            0x01 | 0x02,            // ReadOnly + Hidden
            0x02 | 0x04 | 0x20,     // Hidden + System + Archive
            0x01 | 0x02 | 0x04,     // ReadOnly + Hidden + System
        ];

        fn read_before_restore_files(versions_dir: &Path) -> (usize, HashMap<String, Vec<Vec<u8>>>) {
            let mut count_dirs = 0usize;
            let mut out: HashMap<String, Vec<Vec<u8>>> = HashMap::new();
            let Ok(rd) = std::fs::read_dir(versions_dir) else {
                return (0, out);
            };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if !name.starts_with("before_restore_") || !e.path().is_dir() {
                    continue;
                }
                assert!(
                    !sync::is_snapshot_name(&name),
                    "Before restore dir '{}' must not match normal snapshot name",
                    name
                );
                count_dirs += 1;
                if let Ok(inner) = std::fs::read_dir(e.path()) {
                    for f in inner.flatten() {
                        if f.path().extension().and_then(|x| x.to_str()) == Some("zst") {
                            let file = std::fs::File::open(f.path()).unwrap();
                            let dec = zstd::Decoder::new(file).unwrap();
                            let mut tar = tar::Archive::new(dec);
                            for entry in tar.entries().unwrap() {
                                let mut entry = entry.unwrap();
                                if entry.header().entry_type().is_file() {
                                    let rel = entry.path().unwrap().to_string_lossy().to_string();
                                    let mut buf = Vec::new();
                                    entry.read_to_end(&mut buf).unwrap();
                                    out.entry(norm_key(&rel)).or_default().push(buf);
                                }
                            }
                        }
                    }
                }
            }
            (count_dirs, out)
        }

        const POOL: &[&str] = &[
            "a.txt",
            "b.txt",
            "config.ini",
            "sub/x.txt",
            "sub/deep/y.bin",
            "app.db",
            "app.db-wal",
            "app.db-shm",
            "app.db-journal",
            "sub/store.sqlite",
            "sub/store.sqlite-wal",
            "sub/store.sqlite-shm",
            "clash",
            "clash/inner.txt",
            "clash/nested/deep.txt",
            "sub/item",
            "sub/item/child.dat",
            "CaseFile.txt",
            "casefile.txt",
            "Café.txt",
            "CAFÉ.txt",
            "ملف_العميل.txt",
            "حفظ الألعاب/بيانات.dat",
            "very_long_folder_segment_alpha_0123456789/very_long_subfolder_beta_0123456789/very_long_customer_file_gamma_0123456789.txt",
        ];

        let th = TempHome::new("random_restore_keeps_new");
        let src = th.sources.join("CustomerFolder");
        std::fs::create_dir_all(&src).unwrap();
        let src_str = src.to_string_lossy().to_string();
        add_folder_config(&src_str, true, false).unwrap();

        let backup_file = config::backup_file_for(&src_str);
        let versions_dir = config::trash_path_for(&src_str);
        let mut rng = Rng(SEED);

        let started = std::time::Instant::now();
        for round in 0..ROUNDS {
            clear_readonly_and_remove(&src);
            clear_readonly_and_remove(&versions_dir);
            if let Some(bp) = backup_file.parent() {
                clear_readonly_and_remove(bp);
            }

            // Build random backup tree (1..=7 valid non-conflicting files + 0..=2 empty dirs).
            let mut backup_map: BTreeMap<String, (String, Vec<u8>, u32, u64)> = BTreeMap::new();
            let b_target = 1 + rng.range(7);
            for _ in 0..(b_target * 3) {
                if backup_map.len() >= b_target {
                    break;
                }
                let rel = POOL[rng.range(POOL.len())];
                let k = norm_key(rel);
                if backup_map.contains_key(&k)
                    || backup_map.keys().any(|ek| path_conflicts_with(&k, ek))
                {
                    continue;
                }
                let data = rng.bytes(1, 64);
                let attrs = ATTR_CHOICES[rng.range(ATTR_CHOICES.len())];
                let ctime = 1_580_000_000u64 + (rng.next_u64() % 100_000_000);
                backup_map.insert(k, (rel.to_string(), data, attrs, ctime));
            }
            let mut backup_empty_dirs: BTreeMap<String, (String, u32, u64)> = BTreeMap::new();
            let be_target = rng.range(3);
            for _ in 0..(be_target * 2) {
                if backup_empty_dirs.len() >= be_target {
                    break;
                }
                let rel = EMPTY_DIR_POOL[rng.range(EMPTY_DIR_POOL.len())];
                let k = norm_key(rel);
                if backup_empty_dirs.contains_key(&k)
                    || backup_map.contains_key(&k)
                    || backup_map.keys().any(|ek| path_conflicts_with(&k, ek))
                    || backup_empty_dirs.keys().any(|ek| path_conflicts_with(&k, ek))
                {
                    continue;
                }
                let attrs = ATTR_CHOICES[rng.range(ATTR_CHOICES.len())];
                let ctime = 1_580_000_000u64 + (rng.next_u64() % 100_000_000);
                backup_empty_dirs.insert(k, (rel.to_string(), attrs, ctime));
            }

            // Build random PC tree (1..=8 valid non-conflicting files + 0..=2 empty dirs).
            let mut pc_map: BTreeMap<String, (String, Vec<u8>, u32, u64)> = BTreeMap::new();
            let p_target = 1 + rng.range(8);
            for _ in 0..(p_target * 3) {
                if pc_map.len() >= p_target {
                    break;
                }
                let rel = POOL[rng.range(POOL.len())];
                let k = norm_key(rel);
                if pc_map.contains_key(&k)
                    || pc_map.keys().any(|ek| path_conflicts_with(&k, ek))
                {
                    continue;
                }
                let data = if let Some((_, bdata, _, _)) = backup_map.get(&k) {
                    if rng.coin(1, 3) {
                        bdata.clone() // same content
                    } else {
                        let mut d = rng.bytes(1, 64);
                        if d == *bdata {
                            d.push(0xAA);
                        }
                        d
                    }
                } else {
                    rng.bytes(1, 64)
                };
                let attrs = ATTR_CHOICES[rng.range(ATTR_CHOICES.len())];
                let ctime = 1_580_000_000u64 + (rng.next_u64() % 100_000_000);
                pc_map.insert(k, (rel.to_string(), data, attrs, ctime));
            }
            let mut pc_empty_dirs: BTreeMap<String, (String, u32, u64)> = BTreeMap::new();
            let pe_target = rng.range(3);
            for _ in 0..(pe_target * 2) {
                if pc_empty_dirs.len() >= pe_target {
                    break;
                }
                let rel = EMPTY_DIR_POOL[rng.range(EMPTY_DIR_POOL.len())];
                let k = norm_key(rel);
                if pc_empty_dirs.contains_key(&k)
                    || pc_map.contains_key(&k)
                    || pc_map.keys().any(|ek| path_conflicts_with(&k, ek))
                    || pc_empty_dirs.keys().any(|ek| path_conflicts_with(&k, ek))
                {
                    continue;
                }
                let attrs = ATTR_CHOICES[rng.range(ATTR_CHOICES.len())];
                let ctime = 1_580_000_000u64 + (rng.next_u64() % 100_000_000);
                pc_empty_dirs.insert(k, (rel.to_string(), attrs, ctime));
            }

            // Write archive & PC files/empty dirs with their random marks & creation dates.
            write_tar_zst_from_map(&backup_file, &backup_map, &backup_empty_dirs);
            std::fs::create_dir_all(&src).unwrap();
            for (_k, (rel, data, attrs, ctime)) in &pc_map {
                let p = src.join(rel);
                if let Some(parent) = p.parent() {
                    std::fs::create_dir_all(parent).unwrap();
                }
                std::fs::write(&p, data).unwrap();
                #[cfg(windows)]
                rand_set_meta(&p, *attrs, *ctime);
            }
            for (_k, (rel, attrs, ctime)) in &pc_empty_dirs {
                let d = src.join(rel);
                std::fs::create_dir_all(&d).unwrap();
                #[cfg(windows)]
                rand_set_meta(&d, *attrs, *ctime);
            }

            // On ~5% of rounds, inject a simulated crash at a random step (and for mid-swap
            // kills, sometimes have another program recreate the folder with a brand-new file),
            // then recover through real `ops::restore` (with pre_check_restore) and prove
            // that ZERO files from before the kill OR from the recreated folder are lost!
            let mut recreated_extra: Option<(String, Vec<u8>)> = None;
            let did_crash = if rng.coin(1, 20) {
                let faults = [
                    sync::TestRestoreFault::FailKeepingBeforeRestore,
                    sync::TestRestoreFault::FailCopyingPcOnly,
                    sync::TestRestoreFault::FailBeforeSwapRenameDest,
                    sync::TestRestoreFault::FailAfterRenameDestBeforeRenameTemp,
                    sync::TestRestoreFault::FailAfterSwapBeforeCleanupBak,
                ];
                let chosen = faults[rng.range(faults.len())];
                sync::set_test_restore_fault(Some(chosen));
                let first = sync::restore_pair_from_cloud_detailed(&src_str);
                sync::set_test_restore_fault(None);
                if chosen == sync::TestRestoreFault::FailAfterRenameDestBeforeRenameTemp
                    && rng.coin(1, 2)
                {
                    // Simulate another program recreating `src` with a new file after the kill.
                    let extra_bytes = rng.bytes(1, 32);
                    std::fs::create_dir_all(&src).unwrap();
                    std::fs::write(src.join("recreated_after_kill.txt"), &extra_bytes).unwrap();
                    recreated_extra = Some(("recreated_after_kill.txt".to_string(), extra_bytes));
                }
                let _ = first;
                let rep = restore(Some(&src_str), false)
                    .expect("recovery ops::restore after simulated crash");
                assert!(
                    !rep.aborted && rep.ok_count == 1,
                    "round {} (seed 0x{:016x}, fault {:?}): recovery restore failed: {:?}",
                    round,
                    SEED,
                    chosen,
                    rep
                );
                true
            } else {
                let (ok, msg) = sync::restore_pair_from_cloud(&src_str);
                assert!(
                    ok,
                    "round {} (seed 0x{:016x}): restore failed: {}",
                    round, SEED, msg
                );
                false
            };

            let after_map = read_dir_files(&src);
            let (br_dirs, kept_map) = read_before_restore_files(&versions_dir);

            // 1. Every backup file must be in the restored folder with exact content, marks & creation date.
            for (k, (orig, bdata, battrs, bctime)) in &backup_map {
                assert_eq!(
                    after_map.get(k).map(|v| v.as_slice()),
                    Some(bdata.as_slice()),
                    "round {}: backup file '{}' missing or altered after restore",
                    round,
                    orig
                );
                #[cfg(windows)]
                {
                    let (got_attrs, got_ctime) = rand_get_meta(&src.join(orig));
                    assert_eq!(
                        got_attrs, *battrs,
                        "round {}: backup file '{}' attrs mismatch (got 0x{:x}, want 0x{:x})",
                        round, orig, got_attrs, battrs
                    );
                    assert!(
                        got_ctime.abs_diff(*bctime) <= 2,
                        "round {}: backup file '{}' ctime mismatch (got {}, want {})",
                        round, orig, got_ctime, bctime
                    );
                }
            }

            // 1b. Every backup empty dir must exist with exact marks & creation date.
            for (_k, (orig, battrs, bctime)) in &backup_empty_dirs {
                let d = src.join(orig);
                assert!(d.is_dir(), "round {}: backup empty dir '{}' missing", round, orig);
                #[cfg(windows)]
                {
                    let (got_attrs, got_ctime) = rand_get_meta(&d);
                    assert_eq!(
                        got_attrs, *battrs,
                        "round {}: backup empty dir '{}' attrs mismatch",
                        round, orig
                    );
                    assert!(
                        got_ctime.abs_diff(*bctime) <= 2,
                        "round {}: backup empty dir '{}' ctime mismatch",
                        round, orig
                    );
                }
            }

            let kept_has = |key: &str, bytes: &[u8]| -> bool {
                kept_map
                    .get(key)
                    .map(|vs| vs.iter().any(|v| v.as_slice() == bytes))
                    .unwrap_or(false)
            };

            if let Some((ref rk, ref rdata)) = recreated_extra {
                let in_dest = after_map.get(rk).map(|v| v.as_slice()) == Some(rdata.as_slice());
                let in_kept = kept_has(rk, rdata.as_slice());
                assert!(
                    in_dest || in_kept,
                    "round {}: file recreated by program after kill '{}' was lost!",
                    round,
                    rk
                );
            }

            // Compute DB companions of backup files present on this PC.
            let mut db_companions_on_pc: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut db_mains_with_pc_companions: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for bkey in backup_map.keys() {
                for suf in ["-wal", "-shm", "-journal"] {
                    let comp = format!("{}{}", bkey, suf);
                    if pc_map.contains_key(&comp) {
                        db_companions_on_pc.insert(comp);
                        db_mains_with_pc_companions.insert(bkey.clone());
                    }
                }
            }

            // 2. Every PC file must either stay in the folder OR be in "Before restore" with exact content.
            let mut expected_kept_count = 0usize;
            for (k, (orig, pdata, pattrs, pctime)) in &pc_map {
                let in_backup = backup_map.get(k);
                let clashes = backup_map.keys().any(|bk| path_conflicts_with(k, bk));
                let is_db_comp = db_companions_on_pc.contains(k);
                let is_db_main_with_comp = db_mains_with_pc_companions.contains(k);

                if did_crash {
                    // After a crash + possible recreated folder, every pre-kill PC file MUST still
                    // be preserved in either the restored folder OR Before restore with exact bytes!
                    let in_dest = after_map.get(k).map(|v| v.as_slice()) == Some(pdata.as_slice());
                    let in_kept = kept_has(k, pdata.as_slice());
                    assert!(
                        in_dest || in_kept,
                        "round {} (crash recovery): PC file '{}' was LOST!",
                        round,
                        orig
                    );
                    continue;
                }

                if let Some((_, bdata, _, _)) = in_backup {
                    if pdata != bdata || is_db_main_with_comp {
                        expected_kept_count += 1;
                        assert!(
                            kept_has(k, pdata.as_slice()),
                            "round {}: replaced PC file '{}' missing from Before restore",
                            round,
                            orig
                        );
                    }
                } else if clashes || is_db_comp {
                    expected_kept_count += 1;
                    assert!(
                        kept_has(k, pdata.as_slice()),
                        "round {}: conflicting/DB-companion PC file '{}' missing from Before restore",
                        round,
                        orig
                    );
                    if is_db_comp {
                        assert!(
                            !after_map.contains_key(k),
                            "round {}: stale PC DB companion '{}' leaked into restored folder",
                            round,
                            orig
                        );
                    }
                } else {
                    // PC-only file must stay in the restored folder with exact content, marks & ctime.
                    assert_eq!(
                        after_map.get(k).map(|v| v.as_slice()),
                        Some(pdata.as_slice()),
                        "round {}: PC-only customer file '{}' was lost by restore",
                        round,
                        orig
                    );
                    #[cfg(windows)]
                    {
                        let (got_attrs, got_ctime) = rand_get_meta(&src.join(orig));
                        assert_eq!(
                            got_attrs, *pattrs,
                            "round {}: PC-only file '{}' attrs mismatch",
                            round, orig
                        );
                        assert!(
                            got_ctime.abs_diff(*pctime) <= 2,
                            "round {}: PC-only file '{}' ctime mismatch",
                            round, orig
                        );
                    }
                }
            }

            // 2b. Every non-clashing PC-only empty dir must stay with its marks & creation date.
            if !did_crash {
                for (k, (orig, pattrs, pctime)) in &pc_empty_dirs {
                    let clashes_b = backup_map.contains_key(k)
                        || backup_map.keys().any(|bk| path_conflicts_with(k, bk))
                        || backup_empty_dirs.contains_key(k)
                        || backup_empty_dirs.keys().any(|bk| path_conflicts_with(k, bk));
                    if !clashes_b {
                        let d = src.join(orig);
                        assert!(d.is_dir(), "round {}: PC-only empty dir '{}' lost", round, orig);
                        #[cfg(windows)]
                        {
                            let (got_attrs, got_ctime) = rand_get_meta(&d);
                            assert_eq!(
                                got_attrs, *pattrs,
                                "round {}: PC-only empty dir '{}' attrs mismatch",
                                round, orig
                            );
                            assert!(
                                got_ctime.abs_diff(*pctime) <= 2,
                                "round {}: PC-only empty dir '{}' ctime mismatch",
                                round, orig
                            );
                        }
                    }
                }
            }

            if !did_crash {
                if expected_kept_count == 0 {
                    assert_eq!(
                        br_dirs, 0,
                        "round {}: no files needed keeping, but {} Before restore dir(s) created",
                        round, br_dirs
                    );
                } else {
                    assert_eq!(
                        br_dirs, 1,
                        "round {}: expected 1 Before restore dir for {} kept file(s), found {}",
                        round, expected_kept_count, br_dirs
                    );
                }
            }
        }

        eprintln!(
            "test_random_restore_keeps_new_files_and_conflicts: {} rounds passed in {:.2}s",
            ROUNDS,
            started.elapsed().as_secs_f64()
        );
        clear_readonly_and_remove(&src);
    }

    #[test]
    fn test_restore_faults_every_step_leaves_folder_intact_or_recovers() {
        use std::collections::BTreeMap;

        fn snap_dir(root: &Path) -> BTreeMap<String, Vec<u8>> {
            fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
                let Ok(rd) = std::fs::read_dir(cur) else { return };
                for e in rd.flatten() {
                    let p = e.path();
                    let Ok(ft) = e.file_type() else { continue };
                    if ft.is_symlink() { continue; }
                    if ft.is_dir() {
                        walk(base, &p, out);
                    } else if ft.is_file() {
                        let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                        out.insert(rel, std::fs::read(&p).unwrap());
                    }
                }
            }
            let mut m = BTreeMap::new();
            if root.exists() {
                walk(root, root, &mut m);
            }
            m
        }

        let th = TempHome::new("restore_faults");
        let src = th.sources.join("CustomerDocs");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("old.txt"), b"backup-old").unwrap();
        std::fs::write(src.join("shared.txt"), b"backup-shared").unwrap();
        let src_str = src.to_string_lossy().to_string();
        assert!(add_folder(&src_str, true, false, true).unwrap().sync_ok);

        // Customer adds a new file and edits shared.txt on the new PC.
        std::fs::write(src.join("new_pc.txt"), b"customer-new-file").unwrap();
        std::fs::write(src.join("shared.txt"), b"customer-edited-shared").unwrap();
        let before_pc = snap_dir(&src);
        let versions_dir = config::trash_path_for(&src_str);

        // 1. Real locked file in destination -> fails cleanly with new customer-clear message, folder & versions untouched.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Lock a replaced file (`shared.txt`) so `save_before_restore` hits the Windows lock
            // directly and returns the clear per-file error once (not wrapped twice).
            let _lock_shared = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(src.join("shared.txt"))
                .unwrap();
            let det = sync::restore_pair_from_cloud_detailed(&src_str);
            assert!(!det.ok, "locked replaced file must fail cleanly");
            assert!(
                det.message.starts_with("could not save 'shared.txt' before the restore: "),
                "unexpected locked-file restore message: {}",
                det.message
            );
            assert!(
                !det.message.contains("Before restore")
                    && !det.message.contains("could not keep existing files"),
                "message must not repeat or use old wording: {}",
                det.message
            );
            drop(_lock_shared);
            assert_eq!(snap_dir(&src), before_pc, "locked replaced file must leave folder unchanged");
            assert_eq!(sync::before_restore_summary(&versions_dir).0, 0, "no orphan Before restore on locked failure");

            // Also lock a PC-only file (`new_pc.txt`) -> fails cleanly, folder & versions untouched.
            let _lock = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(src.join("new_pc.txt"))
                .unwrap();
            let det = sync::restore_pair_from_cloud_detailed(&src_str);
            assert!(!det.ok, "locked destination must fail cleanly");
            drop(_lock);
            assert_eq!(snap_dir(&src), before_pc, "locked failure must leave folder unchanged");
            assert_eq!(sync::before_restore_summary(&versions_dir).0, 0, "no orphan Before restore on locked failure");
        }

        // 2. Failure while saving "Before restore" -> folder untouched, no partial Before restore.
        sync::set_test_restore_fault(Some(sync::TestRestoreFault::FailKeepingBeforeRestore));
        let det = sync::restore_pair_from_cloud_detailed(&src_str);
        assert!(!det.ok);
        assert_eq!(snap_dir(&src), before_pc);
        assert_eq!(sync::before_restore_summary(&versions_dir).0, 0);

        // 3. Real I/O error while saving "Before restore" (file blocking _versions/<key>) -> folder untouched.
        let _ = std::fs::remove_dir_all(&versions_dir);
        std::fs::create_dir_all(versions_dir.parent().unwrap()).unwrap();
        std::fs::write(&versions_dir, b"blocking-file").unwrap();
        let det = sync::restore_pair_from_cloud_detailed(&src_str);
        assert!(!det.ok, "blocked versions dir must fail before touching destination");
        assert_eq!(snap_dir(&src), before_pc);
        std::fs::remove_file(&versions_dir).unwrap();

        // 4. Failure while copying PC-only file into staging -> folder untouched, Before restore rolled back.
        sync::set_test_restore_fault(Some(sync::TestRestoreFault::FailCopyingPcOnly));
        let det = sync::restore_pair_from_cloud_detailed(&src_str);
        assert!(!det.ok);
        assert_eq!(snap_dir(&src), before_pc);
        assert_eq!(sync::before_restore_summary(&versions_dir).0, 0);

        // 5. Failure right before swap -> folder untouched, Before restore rolled back.
        sync::set_test_restore_fault(Some(sync::TestRestoreFault::FailBeforeSwapRenameDest));
        let det = sync::restore_pair_from_cloud_detailed(&src_str);
        assert!(!det.ok);
        assert_eq!(snap_dir(&src), before_pc);
        assert_eq!(sync::before_restore_summary(&versions_dir).0, 0);

        // 6. Simulated kill right after rename(dest, bak) BEFORE rename(temp, dest):
        //    dest is temporarily missing, bak holds 100% of original folder, Before restore is safe.
        //    Next restore automatically recovers bak -> dest first and completes with zero data loss!
        sync::set_test_restore_fault(Some(sync::TestRestoreFault::FailAfterRenameDestBeforeRenameTemp));
        let det = sync::restore_pair_from_cloud_detailed(&src_str);
        assert!(!det.ok);
        assert!(!src.exists(), "simulated kill left dest at bak");
        let det2 = sync::restore_pair_from_cloud_detailed(&src_str);
        assert!(det2.ok, "recovery restore must succeed: {}", det2.message);
        assert_eq!(std::fs::read(src.join("old.txt")).unwrap(), b"backup-old");
        assert_eq!(std::fs::read(src.join("shared.txt")).unwrap(), b"backup-shared");
        assert_eq!(std::fs::read(src.join("new_pc.txt")).unwrap(), b"customer-new-file");
        assert!(sync::before_restore_summary(&versions_dir).0 >= 1);

        // 7. Simulated kill right after rename(temp, dest) BEFORE deleting bak:
        //    dest already has all restored + PC-only files, and next sweep cleans bak!
        std::fs::write(src.join("shared.txt"), b"edited-again").unwrap();
        sync::set_test_restore_fault(Some(sync::TestRestoreFault::FailAfterSwapBeforeCleanupBak));
        let det3 = sync::restore_pair_from_cloud_detailed(&src_str);
        assert!(det3.ok);
        assert_eq!(std::fs::read(src.join("shared.txt")).unwrap(), b"backup-shared");
        assert_eq!(std::fs::read(src.join("new_pc.txt")).unwrap(), b"customer-new-file");

        // 8. sweep_orphaned_restore_dirs recovers a dead PID's bak when dest is missing!
        let dead_bak = th.sources.join("CustomerDocs.lrgex_bak.999999");
        std::fs::rename(&src, &dead_bak).unwrap();
        assert!(!src.exists());
        let cfg = config::load_config();
        sync::sweep_orphaned_restore_dirs(&cfg);
        assert!(src.exists(), "sweep must recover dead PID bak back to dest");
        assert_eq!(std::fs::read(src.join("new_pc.txt")).unwrap(), b"customer-new-file");
    }

    #[test]
    fn test_restore_game_versions_before_restore_links_legacy_raw_and_cleanup_immunity() {
        let th = TempHome::new("restore_rules_matrix");

        // --- A. Game folder: replaced completely (never mixed), whole save to Before restore ---
        let game_dir = th.sources.join("Saved Games").join("MyRpg");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::write(game_dir.join("slot1.sav"), b"old-game-save").unwrap();
        let game_str = game_dir.to_string_lossy().to_string();
        let added_game = add_folder(&game_str, true, true, true).unwrap();
        assert!(added_game.sync_ok);

        std::fs::write(game_dir.join("slot1.sav"), b"new-game-save").unwrap();
        std::fs::write(game_dir.join("slot2.sav"), b"new-extra-slot").unwrap();
        let det = sync::restore_pair_from_cloud_detailed(&game_str);
        assert!(det.ok);
        assert_eq!(det.kept_count, 2, "whole game save (2 files) must be kept");
        let game_br_id = det.before_restore_id.clone().expect("game Before restore id");
        assert_eq!(std::fs::read(game_dir.join("slot1.sav")).unwrap(), b"old-game-save");
        assert!(!game_dir.join("slot2.sav").exists(), "game folder must not mix saves");

        // Restoring game's Before restore returns the whole previous game save!
        let g_back = restore_version_detailed(&game_str, &game_br_id).unwrap();
        assert_eq!(std::fs::read(game_dir.join("slot1.sav")).unwrap(), b"new-game-save");
        assert_eq!(std::fs::read(game_dir.join("slot2.sav")).unwrap(), b"new-extra-slot");
        assert_eq!(g_back.kept_count, 1, "replaced backup save also kept in Before restore");

        // --- B. Normal version restore + Before restore overlay + Max Versions immunity + Delete ---
        let doc_dir = th.sources.join("NormalDocs");
        std::fs::create_dir_all(&doc_dir).unwrap();
        std::fs::write(doc_dir.join("file1.txt"), b"v1-content").unwrap();
        std::fs::write(doc_dir.join("stay.txt"), b"v1-stay").unwrap();
        let doc_str = doc_dir.to_string_lossy().to_string();
        assert!(add_folder(&doc_str, true, false, true).unwrap().sync_ok);

        // Sync v2 so v1 becomes a normal version snapshot
        std::fs::write(doc_dir.join("file1.txt"), b"v2-content").unwrap();
        assert_eq!(sync_one(&doc_str, true).unwrap().outcome, "ok");
        let normal_v1_id = list_versions_for_source(&doc_str)
            .into_iter()
            .find(|v| !v.is_before_restore)
            .expect("normal v1 snapshot")
            .id;

        // Add PC-only file + edit file1 -> restore normal v1 makes folder exact v1,
        // and puts BOTH pc_only.txt and edited file1.txt into Before restore!
        std::fs::write(doc_dir.join("pc_only.txt"), b"added-after-v2").unwrap();
        std::fs::write(doc_dir.join("file1.txt"), b"v2-edited").unwrap();
        let vr = restore_version_detailed(&doc_str, &normal_v1_id).unwrap();
        assert_eq!(vr.kept_count, 2);
        let br_id = vr.before_restore_id.expect("Before restore from version restore");
        assert_eq!(std::fs::read(doc_dir.join("file1.txt")).unwrap(), b"v1-content");
        assert_eq!(std::fs::read(doc_dir.join("stay.txt")).unwrap(), b"v1-stay");
        assert!(!doc_dir.join("pc_only.txt").exists(), "normal version restore matches that version");

        // Modify stay.txt, then restore Before restore: must return ONLY its files (file1 + pc_only)
        // and leave stay.txt untouched!
        std::fs::write(doc_dir.join("stay.txt"), b"touched-after-restore").unwrap();
        let _ = restore_version_detailed(&doc_str, &br_id).unwrap();
        assert_eq!(std::fs::read(doc_dir.join("file1.txt")).unwrap(), b"v2-edited");
        assert_eq!(std::fs::read(doc_dir.join("pc_only.txt")).unwrap(), b"added-after-v2");
        assert_eq!(
            std::fs::read(doc_dir.join("stay.txt")).unwrap(),
            b"touched-after-restore",
            "restoring Before restore must not touch the rest of the folder"
        );

        // Max Versions = 1 + multiple syncs must NEVER delete Before restore!
        set_max_versions(1).unwrap();
        for i in 0..3 {
            std::fs::write(doc_dir.join("file1.txt"), format!("sync-{}", i)).unwrap();
            let _ = sync_one(&doc_str, true).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let all_vers = list_versions_for_source(&doc_str);
        let normal_count = all_vers.iter().filter(|v| !v.is_before_restore).count();
        let br_entries: Vec<_> = all_vers.iter().filter(|v| v.is_before_restore).collect();
        assert!(normal_count <= 1, "max_versions=1 must prune normal versions");
        assert!(!br_entries.is_empty(), "Before restore must survive automatic cleanup");

        // Delete refuses normal version, succeeds on Before restore!
        if let Some(norm) = all_vers.iter().find(|v| !v.is_before_restore) {
            assert!(
                delete_before_restore(&doc_str, &norm.id).is_err(),
                "delete_before_restore must refuse normal versions"
            );
        }
        for br in br_entries {
            delete_before_restore(&doc_str, &br.id).unwrap();
        }
        assert_eq!(
            list_versions_for_source(&doc_str)
                .iter()
                .filter(|v| v.is_before_restore)
                .count(),
            0
        );

        // --- C. SQLite WAL companions: main DB same bytes + PC WAL -> both kept together, no WAL leak ---
        let db_dir = th.sources.join("DbFolder");
        std::fs::create_dir_all(&db_dir).unwrap();
        std::fs::write(db_dir.join("app.db"), b"sqlite-main-bytes-v1").unwrap();
        let db_str = db_dir.to_string_lossy().to_string();
        assert!(add_folder(&db_str, true, false, true).unwrap().sync_ok);

        // On PC: app.db has IDENTICAL bytes, but app.db-wal and app.db-shm hold uncheckpointed edits!
        std::fs::write(db_dir.join("app.db-wal"), b"wal-new-rows").unwrap();
        std::fs::write(db_dir.join("app.db-shm"), b"shm-index").unwrap();
        let db_det = sync::restore_pair_from_cloud_detailed(&db_str);
        assert!(db_det.ok);
        assert_eq!(db_det.kept_count, 3, "app.db + app.db-wal + app.db-shm must be kept together");
        assert!(!db_dir.join("app.db-wal").exists(), "PC WAL must not remain next to restored app.db");
        assert!(!db_dir.join("app.db-shm").exists(), "PC SHM must not remain next to restored app.db");
        assert_eq!(std::fs::read(db_dir.join("app.db")).unwrap(), b"sqlite-main-bytes-v1");

        // --- D. Directory junction inside folder stays as a junction, never followed ---
        #[cfg(windows)]
        {
            let link_folder = th.sources.join("FolderWithJunction");
            let ext_target = th.sources.join("ExternalJunctionTarget");
            std::fs::create_dir_all(&link_folder).unwrap();
            std::fs::create_dir_all(&ext_target).unwrap();
            std::fs::write(link_folder.join("doc.txt"), b"v1").unwrap();
            std::fs::write(ext_target.join("secret.txt"), b"external-data").unwrap();
            let lf_str = link_folder.to_string_lossy().to_string();
            assert!(add_folder(&lf_str, true, false, true).unwrap().sync_ok);

            let junc_path = link_folder.join("LinkedSub");
            use std::os::windows::process::CommandExt;
            let st = std::process::Command::new("cmd.exe")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &junc_path.to_string_lossy(),
                    &ext_target.to_string_lossy(),
                ])
                .creation_flags(0x08000000u32)
                .status()
                .unwrap();
            assert!(st.success());

            let ldet = sync::restore_pair_from_cloud_detailed(&lf_str);
            assert!(ldet.ok, "restore with junction failed: {}", ldet.message);
            let meta = std::fs::symlink_metadata(&junc_path).expect("junction must still exist");
            assert!(meta.file_type().is_symlink(), "junction must stay a link, not copied dir");
            assert_eq!(
                std::fs::read(ext_target.join("secret.txt")).unwrap(),
                b"external-data",
                "junction target must never be modified or deleted"
            );
            let _ = std::fs::remove_dir(&junc_path);
        }

        // --- E. Legacy raw-folder backup fallback uses the same safe restore engine ---
        let raw_dir = th.sources.join("LegacyRawDocs");
        std::fs::create_dir_all(&raw_dir).unwrap();
        let raw_str = raw_dir.to_string_lossy().to_string();
        add_folder_config(&raw_str, true, false).unwrap();
        let legacy_src = th.home.join("LegacyRawDocs");
        std::fs::create_dir_all(&legacy_src).unwrap();
        std::fs::write(legacy_src.join("old.txt"), b"legacy-old").unwrap();
        std::fs::write(legacy_src.join("shared.txt"), b"legacy-shared").unwrap();

        std::fs::write(raw_dir.join("new_pc.txt"), b"pc-only-legacy").unwrap();
        std::fs::write(raw_dir.join("shared.txt"), b"pc-edited-legacy").unwrap();

        let rdet = sync::restore_pair_from_cloud_detailed(&raw_str);
        assert!(rdet.ok, "legacy raw restore failed: {}", rdet.message);
        assert_eq!(rdet.kept_count, 1);
        assert_eq!(std::fs::read(raw_dir.join("old.txt")).unwrap(), b"legacy-old");
        assert_eq!(std::fs::read(raw_dir.join("shared.txt")).unwrap(), b"legacy-shared");
        assert_eq!(std::fs::read(raw_dir.join("new_pc.txt")).unwrap(), b"pc-only-legacy");
    }

    #[test]
    fn test_kill_mid_swap_then_precheck_or_recreated_folder_never_loses_bak_files() {
        use std::collections::HashMap;
        use std::io::Read;

        fn all_saved_in_before_restore(versions_dir: &Path) -> HashMap<String, Vec<u8>> {
            let mut out = HashMap::new();
            let Ok(rd) = std::fs::read_dir(versions_dir) else { return out };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if !sync::is_before_restore_name(&name) || !e.path().is_dir() { continue; }
                if let Ok(inner) = std::fs::read_dir(e.path()) {
                    for f in inner.flatten() {
                        if f.path().extension().and_then(|x| x.to_str()) == Some("zst") {
                            let file = std::fs::File::open(f.path()).unwrap();
                            let dec = zstd::Decoder::new(file).unwrap();
                            let mut tar = tar::Archive::new(dec);
                            for entry in tar.entries().unwrap() {
                                let mut entry = entry.unwrap();
                                if entry.header().entry_type().is_file() {
                                    let rel = entry.path().unwrap().to_string_lossy().replace('\\', "/").to_lowercase();
                                    let mut buf = Vec::new();
                                    entry.read_to_end(&mut buf).unwrap();
                                    out.insert(rel, buf);
                                }
                            }
                        }
                    }
                }
            }
            out
        }

        let th = TempHome::new("kill_mid_swap_bak_loss");
        let src = th.sources.join("CustomerApp");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("old.txt"), b"from-backup").unwrap();
        std::fs::write(src.join("shared.txt"), b"backup-shared").unwrap();
        let src_str = src.to_string_lossy().to_string();
        assert!(add_folder(&src_str, true, false, true).unwrap().sync_ok);
        let versions_dir = config::trash_path_for(&src_str);

        // --- Way A: kill mid-swap, then real `ops::restore` (runs pre_check_restore first!) ---
        std::fs::write(src.join("important_new.txt"), b"customer-work-A").unwrap();
        std::fs::write(src.join("shared.txt"), b"edited-A").unwrap();

        sync::set_test_restore_fault(Some(sync::TestRestoreFault::FailAfterRenameDestBeforeRenameTemp));
        let killed = sync::restore_pair_from_cloud_detailed(&src_str);
        assert!(!killed.ok);
        assert!(!src.exists(), "simulated kill moved dest to bak");

        let rep = restore(Some(&src_str), false).expect("ops::restore after kill");
        assert!(!rep.aborted && rep.ok_count == 1, "ops::restore must succeed: {:?}", rep);
        assert_eq!(std::fs::read(src.join("old.txt")).unwrap(), b"from-backup");
        let kept_a = all_saved_in_before_restore(&versions_dir);
        let in_dest_a = std::fs::read(src.join("important_new.txt")).ok();
        assert!(
            in_dest_a.as_deref() == Some(b"customer-work-A".as_slice())
                || kept_a.get("important_new.txt").map(|v| v.as_slice()) == Some(b"customer-work-A".as_slice()),
            "Way A (ops::restore + pre_check_restore): important_new.txt from bak was LOST! dest={:?}, kept_keys={:?}",
            in_dest_a,
            kept_a.keys().collect::<Vec<_>>()
        );

        // --- Way B: kill mid-swap, customer's program recreates dest with a new file, then ops::restore ---
        let _ = std::fs::remove_dir_all(&versions_dir);
        std::fs::write(src.join("from_before_kill.txt"), b"must-not-vanish-B").unwrap();
        sync::set_test_restore_fault(Some(sync::TestRestoreFault::FailAfterRenameDestBeforeRenameTemp));
        let killed_b = sync::restore_pair_from_cloud_detailed(&src_str);
        assert!(!killed_b.ok);
        assert!(!src.exists());

        // Customer's program recreates the folder with a brand-new file!
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("recreated_by_program.txt"), b"created-after-kill").unwrap();

        let rep_b = restore(Some(&src_str), false).expect("ops::restore after recreated folder");
        assert!(!rep_b.aborted && rep_b.ok_count == 1);
        assert_eq!(std::fs::read(src.join("old.txt")).unwrap(), b"from-backup");
        assert_eq!(std::fs::read(src.join("recreated_by_program.txt")).unwrap(), b"created-after-kill");
        let kept_b = all_saved_in_before_restore(&versions_dir);
        let in_dest_b = std::fs::read(src.join("from_before_kill.txt")).ok();
        assert!(
            in_dest_b.as_deref() == Some(b"must-not-vanish-B".as_slice())
                || kept_b.get("from_before_kill.txt").map(|v| v.as_slice()) == Some(b"must-not-vanish-B".as_slice()),
            "Way B (recreated dest + ops::restore): from_before_kill.txt from bak was LOST! dest={:?}, kept_keys={:?}",
            in_dest_b,
            kept_b.keys().collect::<Vec<_>>()
        );

        // --- Way C: dead PID's bak + recreated dest, then sweep_orphaned_restore_dirs ---
        let _ = std::fs::remove_dir_all(&versions_dir);
        let dead_bak = th.sources.join("CustomerApp.lrgex_bak.999999");
        std::fs::create_dir_all(&dead_bak).unwrap();
        std::fs::write(dead_bak.join("only_in_dead_bak.txt"), b"precious-bak-C").unwrap();
        let cfg = config::load_config();
        sync::sweep_orphaned_restore_dirs(&cfg);
        let kept_c = all_saved_in_before_restore(&versions_dir);
        assert_eq!(
            kept_c.get("only_in_dead_bak.txt").map(|v| v.as_slice()),
            Some(b"precious-bak-C".as_slice()),
            "Way C (sweep_orphaned_restore_dirs): dead bak file must be kept in Before restore before bak is deleted!"
        );
        assert!(!dead_bak.exists(), "dead bak should be cleaned after safely saving its files");
    }

    #[test]
    fn test_restore_mid_flight_writes_clash_scale_attrs_unicode_and_win32_junction() {
        use std::collections::HashMap;
        use std::io::Read;

        fn all_br_entries(versions_dir: &Path) -> HashMap<String, Vec<u8>> {
            let mut out = HashMap::new();
            let Ok(rd) = std::fs::read_dir(versions_dir) else { return out };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if !sync::is_before_restore_name(&name) || !e.path().is_dir() { continue; }
                if let Ok(inner) = std::fs::read_dir(e.path()) {
                    for f in inner.flatten() {
                        if f.path().extension().and_then(|x| x.to_str()) == Some("zst") {
                            let file = std::fs::File::open(f.path()).unwrap();
                            let dec = zstd::Decoder::new(file).unwrap();
                            let mut tar = tar::Archive::new(dec);
                            for entry in tar.entries().unwrap() {
                                let mut entry = entry.unwrap();
                                if entry.header().entry_type().is_file() {
                                    let rel = entry.path().unwrap().to_string_lossy().replace('\\', "/").to_lowercase();
                                    let mut buf = Vec::new();
                                    entry.read_to_end(&mut buf).unwrap();
                                    out.insert(rel, buf);
                                }
                            }
                        }
                    }
                }
            }
            out
        }

        // --- (2) File added AND file edited inside dest between listing and swap -> saved by retire_dest_bak! ---
        let th = TempHome::new("restore_review_fixes");
        let src = th.sources.join("MidFlightApp");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("base.txt"), b"backup-base").unwrap();
        std::fs::write(src.join("changed.txt"), b"backup-v1").unwrap();
        let src_str = src.to_string_lossy().to_string();
        assert!(add_folder(&src_str, true, false, true).unwrap().sync_ok);
        let versions_dir = config::trash_path_for(&src_str);

        sync::set_test_before_swap_hook(Some(Box::new(|dest: &Path| {
            std::fs::write(dest.join("added_during_restore.txt"), b"race-added").unwrap();
            std::fs::write(dest.join("changed.txt"), b"race-edited-mid-flight").unwrap();
        })));
        let det = sync::restore_pair_from_cloud_detailed(&src_str);
        assert!(det.ok, "mid-flight restore must succeed: {}", det.message);
        assert_eq!(std::fs::read(src.join("changed.txt")).unwrap(), b"backup-v1");
        let kept = all_br_entries(&versions_dir);
        assert_eq!(
            kept.get("added_during_restore.txt").map(|v| v.as_slice()),
            Some(b"race-added".as_slice()),
            "file added during restore must be saved to Before restore by retire_dest_bak"
        );
        assert_eq!(
            kept.get("changed.txt").map(|v| v.as_slice()),
            Some(b"race-edited-mid-flight".as_slice()),
            "file edited during restore must be saved to Before restore by retire_dest_bak"
        );

        // --- (3) O(N) clash check scales cleanly to 50,000 x 50,000 keys ---
        let backup_keys: Vec<String> = (0..50_000)
            .map(|i| format!("dir_{}/sub_{}/file_{}.dat", i / 1000, (i / 50) % 20, i))
            .collect();
        let pc_keys: Vec<String> = (0..50_000)
            .map(|i| format!("pc_{}/sub_{}/item_{}.dat", i / 1000, (i / 50) % 20, i))
            .collect();
        let t0 = std::time::Instant::now();
        let (non_empty, ancestors) = sync::build_clash_index(backup_keys.iter().map(|s| s.as_str()));
        let mut clash_count = 0usize;
        for k in &pc_keys {
            if sync::key_clashes_with_index(k, &non_empty, &ancestors) {
                clash_count += 1;
            }
        }
        // Verify positive clashes in both directions too.
        assert!(sync::key_clashes_with_index("dir_0/sub_0", &non_empty, &ancestors));
        assert!(sync::key_clashes_with_index("dir_0/sub_0/file_0.dat/child.txt", &non_empty, &ancestors));
        assert_eq!(clash_count, 0);
        assert!(
            t0.elapsed().as_secs_f64() < 5.0,
            "50,000 x 50,000 clash check took too long: {:.2}s",
            t0.elapsed().as_secs_f64()
        );

        // --- (4) & (9) Hidden/system/read-only file attrs + folder attrs preserved; restored folder NOT hidden ---
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{
                GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN,
                FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
            };
            let get_attrs = |p: &Path| -> u32 {
                let w: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
                unsafe { GetFileAttributesW(w.as_ptr()) }
            };
            let set_attrs = |p: &Path, a: u32| {
                let w: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
                unsafe { SetFileAttributesW(w.as_ptr(), a); }
            };

            let attr_dir = th.sources.join("AttrFolder");
            std::fs::create_dir_all(&attr_dir).unwrap();
            std::fs::write(attr_dir.join("old.txt"), b"v1").unwrap();
            let attr_str = attr_dir.to_string_lossy().to_string();
            assert!(add_folder(&attr_str, true, false, true).unwrap().sync_ok);

            let hs_file = attr_dir.join("hidden_sys.dat");
            let ro_file = attr_dir.join("readonly_keep.dat");
            std::fs::write(&hs_file, b"secret-hidden-sys").unwrap();
            std::fs::write(&ro_file, b"precious-ro").unwrap();
            set_attrs(&hs_file, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);
            set_attrs(&ro_file, FILE_ATTRIBUTE_READONLY);

            let r = sync::restore_pair_from_cloud_detailed(&attr_str);
            assert!(r.ok, "attr restore failed: {}", r.message);
            assert_eq!(
                get_attrs(&attr_dir) & FILE_ATTRIBUTE_HIDDEN,
                0,
                "restored normal folder must NEVER become hidden"
            );
            let hs_after = get_attrs(&hs_file);
            assert_ne!(hs_after & FILE_ATTRIBUTE_HIDDEN, 0, "hidden attr must be preserved");
            assert_ne!(hs_after & FILE_ATTRIBUTE_SYSTEM, 0, "system attr must be preserved");
            let ro_after = get_attrs(&ro_file);
            assert_ne!(
                ro_after & FILE_ATTRIBUTE_READONLY,
                0,
                "read-only attr on kept file must NOT be cleared when bak is removed"
            );
            set_attrs(&ro_file, 0);
        }

        // --- (6) Unicode accented case collision (Café.txt vs CAFÉ.txt) ---
        let uni_dir = th.sources.join("UnicodeCaseFolder");
        std::fs::create_dir_all(&uni_dir).unwrap();
        std::fs::write(uni_dir.join("Café.txt"), b"backup-cafe").unwrap();
        let uni_str = uni_dir.to_string_lossy().to_string();
        assert!(add_folder(&uni_str, true, false, true).unwrap().sync_ok);

        std::fs::remove_file(uni_dir.join("Café.txt")).unwrap();
        std::fs::write(uni_dir.join("CAFÉ.txt"), b"pc-edited-cafe").unwrap();
        let udet = sync::restore_pair_from_cloud_detailed(&uni_str);
        assert!(udet.ok);
        assert_eq!(udet.kept_count, 1, "CAFÉ.txt vs Café.txt must be detected as a conflict");
        assert_eq!(std::fs::read(uni_dir.join("Café.txt")).unwrap(), b"backup-cafe");
        let ukept = all_br_entries(&config::trash_path_for(&uni_str));
        assert_eq!(
            ukept.get("café.txt").map(|v| v.as_slice()),
            Some(b"pc-edited-cafe".as_slice()),
            "CAFÉ.txt must be saved in Before restore"
        );

        // --- (7) Direct Win32 junction with &, %, and Café in path (NO cmd.exe!) ---
        #[cfg(windows)]
        {
            let special_dir = th.sources.join("SpecialJunctionFolder");
            let target_dir = th.sources.join("Target R&D %TEMP% Café");
            std::fs::create_dir_all(&special_dir).unwrap();
            std::fs::create_dir_all(&target_dir).unwrap();
            std::fs::write(special_dir.join("doc.txt"), b"v1").unwrap();
            std::fs::write(target_dir.join("inside.txt"), b"safe-target").unwrap();
            let sp_str = special_dir.to_string_lossy().to_string();
            assert!(add_folder(&sp_str, true, false, true).unwrap().sync_ok);

            let link_path = special_dir.join("Link R&D %TEMP% Café");
            sync::create_directory_junction(&link_path, &target_dir)
                .expect("create_directory_junction with &, %, Café must work without cmd.exe");
            let sdet = sync::restore_pair_from_cloud_detailed(&sp_str);
            assert!(sdet.ok, "restore with special junction failed: {}", sdet.message);
            assert!(
                std::fs::symlink_metadata(&link_path)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "special junction must stay a link after restore"
            );
            assert_eq!(
                std::fs::read(link_path.join("inside.txt")).unwrap(),
                b"safe-target"
            );
            let _ = std::fs::remove_dir(&link_path);
        }
    }

    #[test]
    fn test_retire_dest_bak_streams_flat_memory_newest_first_and_early_stops() {
        let th = TempHome::new("retire_stream_flat");
        assert!(
            sync::RETIRE_STREAM_BUF_BYTES <= 64 * 1024,
            "streaming buffer must stay bounded at <= 64 KB, got {}",
            sync::RETIRE_STREAM_BUF_BYTES
        );

        let src = th.sources.join("StreamBigApp");
        std::fs::create_dir_all(&src).unwrap();
        let src_str = src.to_string_lossy().to_string();

        // Deterministic payloads far larger than the 64 KB streaming buffer (4 MB = 64x, 2 MB = 32x).
        let big_size = 4 * 1024 * 1024usize;
        let big_payload: Vec<u8> = (0..big_size)
            .map(|i| ((i.wrapping_mul(31).wrapping_add(i >> 8)) & 0xff) as u8)
            .collect();
        let dest_same_payload: Vec<u8> = (0..big_size)
            .map(|i| ((i.wrapping_mul(17).wrapping_add(7)) & 0xff) as u8)
            .collect();
        let mismatch_payload: Vec<u8> = (0..(2 * 1024 * 1024usize))
            .map(|i| ((i.wrapping_mul(13).wrapping_add(3)) & 0xff) as u8)
            .collect();

        std::fs::write(src.join("dest_same.bin"), &dest_same_payload).unwrap();
        assert!(add_folder(&src_str, true, false, true).unwrap().sync_ok);

        let pair_key = config::pair_key(&src_str);
        let versions_dir = config::trash_path_for(&src_str);

        // Build two Before-restore archives manually with known timestamps:
        //   OLDER: before_restore_20260101_000001 (older version of big.bin + unrelated 2 MB file)
        //   NEWER: before_restore_20260102_000001 (exact 4 MB big.bin + 1 KB size_mismatch.bin)
        let write_br_archive = |id: &str, files: &[(&str, &[u8])]| {
            let stage = th.sources.join(format!("stage_{}", id));
            let _ = std::fs::remove_dir_all(&stage);
            std::fs::create_dir_all(&stage).unwrap();
            for (name, data) in files {
                std::fs::write(stage.join(name), data).unwrap();
            }
            let dir = versions_dir.join(id);
            std::fs::create_dir_all(&dir).unwrap();
            let zst = dir.join(format!("{}.tar.zst", pair_key));
            let (ok, msg) = sync::compress_folder(&stage, &zst, &[], None);
            assert!(ok, "compress {} failed: {:?}", id, msg);
            std::fs::write(
                dir.join("meta.json"),
                format!(
                    "{{\"kind\":\"before_restore\",\"created\":\"2026-01-01 00:00:00\",\"file_count\":{},\"replace_whole\":false}}",
                    files.len()
                ),
            )
            .unwrap();
            let _ = std::fs::remove_dir_all(&stage);
        };

        write_br_archive(
            "before_restore_20260101_000001",
            &[
                ("big.bin", &vec![0xAAu8; 100 * 1024]),
                ("unrelated.bin", &mismatch_payload),
            ],
        );
        write_br_archive(
            "before_restore_20260102_000001",
            &[
                ("big.bin", &big_payload),
                ("size_mismatch.bin", &[0x55u8; 1024]),
            ],
        );

        // Case 1: bak has 4 MB big.bin (matches NEWER archive) + 4 MB dest_same.bin (matches dest).
        // Must prove via streaming 64 KB buffer, open ONLY the newest archive (1), hash ONLY 1 entry,
        // and delete bak with 0 newly kept files.
        let bak1 = th.sources.join("StreamBigApp.lrgex_bak.999901");
        std::fs::create_dir_all(&bak1).unwrap();
        std::fs::write(bak1.join("big.bin"), &big_payload).unwrap();
        std::fs::write(bak1.join("dest_same.bin"), &dest_same_payload).unwrap();

        let (kept1, stats1) = sync::test_retire_dest_bak(&src_str, &src, &bak1).expect("retire case 1");
        assert_eq!(kept1, 0, "all files in bak1 were already proven safe");
        assert!(!bak1.exists(), "bak1 must be deleted after proof");
        assert!(
            stats1.max_buf_bytes > 0 && stats1.max_buf_bytes <= sync::RETIRE_STREAM_BUF_BYTES,
            "streaming buffer must stay <= {} bytes (file was {} bytes), got {}",
            sync::RETIRE_STREAM_BUF_BYTES,
            big_size,
            stats1.max_buf_bytes
        );
        assert_eq!(
            stats1.archives_opened, 1,
            "newest-first + early-stop must NOT open the older archive once all entries are proven"
        );
        assert_eq!(
            stats1.entries_hashed, 1,
            "only the open matching entry (big.bin) should be hashed"
        );

        // Case 2: bak has 2 MB size_mismatch.bin vs 1 KB in archive -> size check must reject
        // WITHOUT hashing any entry, and the 2 MB file must be saved to a new Before restore!
        let bak2 = th.sources.join("StreamBigApp.lrgex_bak.999902");
        std::fs::create_dir_all(&bak2).unwrap();
        std::fs::write(bak2.join("size_mismatch.bin"), &mismatch_payload).unwrap();

        let (kept2, stats2) = sync::test_retire_dest_bak(&src_str, &src, &bak2).expect("retire case 2");
        assert_eq!(kept2, 1, "size-mismatched file must be saved to Before restore");
        assert!(!bak2.exists(), "bak2 deleted after saving unaccounted file");
        assert_eq!(
            stats2.entries_hashed, 0,
            "size-first filter must skip hashing when archive size differs from bak size"
        );

        // Case 3: bak has 4 MB big.bin with ONE single byte flipped at offset 3.5 MB (same size!).
        // Streaming SHA-256 must detect the 1-byte difference and save it to Before restore.
        let mut flipped_big = big_payload.clone();
        flipped_big[3_500_000] ^= 0xFF;
        let bak3 = th.sources.join("StreamBigApp.lrgex_bak.999903");
        std::fs::create_dir_all(&bak3).unwrap();
        std::fs::write(bak3.join("big.bin"), &flipped_big).unwrap();

        let (kept3, stats3) = sync::test_retire_dest_bak(&src_str, &src, &bak3).expect("retire case 3");
        assert_eq!(
            kept3, 1,
            "1-byte difference at offset 3.5 MB must NOT match and must be saved to Before restore"
        );
        assert!(!bak3.exists(), "bak3 deleted after saving modified 4 MB file");
        assert!(
            stats3.max_buf_bytes > 0 && stats3.max_buf_bytes <= sync::RETIRE_STREAM_BUF_BYTES,
            "streaming buffer must stay <= {} bytes, got {}",
            sync::RETIRE_STREAM_BUF_BYTES,
            stats3.max_buf_bytes
        );
        assert_eq!(stats3.entries_hashed, 1, "same-size candidate must be stream-hashed");

        // Verify the newly saved Before restore archive actually contains the exact flipped 4 MB file.
        let versions = list_versions_for_source(&src_str);
        assert!(
            versions.iter().filter(|v| v.is_before_restore).count() >= 4,
            "expected 2 seeded + 2 newly saved Before restore archives"
        );
        let mut found_flipped = false;
        let mut found_mismatch = false;
        for v in versions.iter().filter(|v| v.is_before_restore) {
            if let Ok(rd) = std::fs::read_dir(&v.path) {
                for f in rd.flatten() {
                    if f.path().extension().and_then(|x| x.to_str()) == Some("zst") {
                        let file = std::fs::File::open(f.path()).unwrap();
                        let dec = zstd::Decoder::new(file).unwrap();
                        let mut tar = tar::Archive::new(dec);
                        for entry in tar.entries().unwrap().flatten() {
                            let mut entry = entry;
                            if entry.header().entry_type().is_file() {
                                let name = entry.path().unwrap().to_string_lossy().to_lowercase();
                                if name == "big.bin" && entry.header().size().unwrap() == big_size as u64 {
                                    let mut data = Vec::new();
                                    std::io::Read::read_to_end(&mut entry, &mut data).unwrap();
                                    if data == flipped_big {
                                        found_flipped = true;
                                    }
                                } else if name == "size_mismatch.bin"
                                    && entry.header().size().unwrap() == mismatch_payload.len() as u64
                                {
                                    let mut data = Vec::new();
                                    std::io::Read::read_to_end(&mut entry, &mut data).unwrap();
                                    if data == mismatch_payload {
                                        found_mismatch = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(found_flipped, "flipped 4 MB file must be preserved byte-for-byte in Before restore");
        assert!(found_mismatch, "2 MB size-mismatched file must be preserved byte-for-byte in Before restore");
    }

    #[test]
    #[cfg(windows)]
    fn test_restore_preserves_empty_dirs_marks_and_creation_dates() {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, GENERIC_WRITE, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, GetFileAttributesW, SetFileAttributesW, SetFileTime,
            FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
            FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };

        const MASK: u32 = FILE_ATTRIBUTE_READONLY
            | FILE_ATTRIBUTE_HIDDEN
            | FILE_ATTRIBUTE_SYSTEM
            | FILE_ATTRIBUTE_ARCHIVE;

        let wide_path = |p: &Path| -> Vec<u16> {
            let s = p.as_os_str().to_string_lossy();
            let eff = if s.len() >= 248 && !s.starts_with(r"\\?\") {
                format!(r"\\?\{}", s.replace('/', "\\"))
            } else {
                s.to_string()
            };
            std::ffi::OsStr::new(&eff).encode_wide().chain(std::iter::once(0)).collect()
        };

        let get_marks = |p: &Path| -> u32 {
            let w = wide_path(p);
            let raw = unsafe { GetFileAttributesW(w.as_ptr()) };
            assert_ne!(raw, 0xFFFF_FFFF, "GetFileAttributesW failed for {}", p.display());
            raw & MASK
        };

        let set_marks = |p: &Path, marks: u32| {
            let w = wide_path(p);
            let cur = unsafe { GetFileAttributesW(w.as_ptr()) };
            assert_ne!(cur, 0xFFFF_FFFF);
            let desired = (cur & !MASK) | (marks & MASK);
            let eff = if desired == 0 { FILE_ATTRIBUTE_NORMAL } else { desired };
            let ok = unsafe { SetFileAttributesW(w.as_ptr(), eff) };
            assert_ne!(ok, 0, "SetFileAttributesW failed for {}", p.display());
        };

        let set_times = |p: &Path, ctime_secs: u64, mtime_secs: u64| {
            let to_ft = |secs: u64| -> FILETIME {
                let intervals = secs.saturating_add(11_644_473_600).saturating_mul(10_000_000);
                FILETIME {
                    dwLowDateTime: intervals as u32,
                    dwHighDateTime: (intervals >> 32) as u32,
                }
            };
            let w = wide_path(p);
            let h = unsafe {
                CreateFileW(
                    w.as_ptr(),
                    GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS,
                    std::ptr::null_mut(),
                )
            };
            assert_ne!(h, INVALID_HANDLE_VALUE, "CreateFileW failed for {}", p.display());
            let cft = to_ft(ctime_secs);
            let mft = to_ft(mtime_secs);
            let ok = unsafe { SetFileTime(h, &cft, std::ptr::null(), &mft) };
            unsafe { CloseHandle(h) };
            assert_ne!(ok, 0, "SetFileTime failed for {}", p.display());
        };

        let get_ctime = |p: &Path| -> u64 {
            std::fs::symlink_metadata(p)
                .unwrap()
                .created()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
        };

        let get_mtime = |p: &Path| -> u64 {
            std::fs::symlink_metadata(p)
                .unwrap()
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
        };

        let th = TempHome::new("restore_exact_meta");
        let src = th.sources.join("ExactFolder");
        std::fs::create_dir_all(&src).unwrap();

        // 1. Files with distinct marks (Hidden, ReadOnly, System, Archive, and cleared Archive) + creation dates
        //    including Arabic and a >350-char path exceeding MAX_PATH (260).
        let f_all = src.join("all_marks.txt");
        let f_no_arch = src.join("no_archive.txt");
        let f_arabic = src.join("مجلد عربي").join("ملف مخفي.txt");
        let mut long_dir = src.clone();
        for i in 1..=10 {
            long_dir = long_dir.join(format!("a folder with a long name number {}", i));
        }
        let f_long = long_dir.join("deep_marked.txt");
        let long_dir_fs = PathBuf::from(format!(r"\\?\{}", long_dir.display()));
        let f_long_fs = PathBuf::from(format!(r"\\?\{}", f_long.display()));
        std::fs::create_dir_all(f_arabic.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&long_dir_fs).unwrap();
        std::fs::write(&f_all, b"all-marks-v1").unwrap();
        std::fs::write(&f_no_arch, b"clean-attrs").unwrap();
        std::fs::write(&f_arabic, b"arabic-secret").unwrap();
        std::fs::write(&f_long_fs, b"deep-secret").unwrap();

        // 2. Empty folders (top-level + nested) with marks and creation dates
        let empty_hidden = src.join("empty_hidden");
        let empty_nested = src.join("parent_folder").join("empty_readonly");
        std::fs::create_dir_all(&empty_hidden).unwrap();
        std::fs::create_dir_all(&empty_nested).unwrap();

        // 3. Excluded folder (must NEVER come back as an empty folder!)
        let excluded_dir = src.join("node_modules");
        std::fs::create_dir_all(excluded_dir.join("pkg")).unwrap();
        std::fs::write(excluded_dir.join("pkg").join("index.js"), b"excluded").unwrap();

        // Set historical creation/modification dates and marks (dirs after children!)
        let ctime_1 = 1_623_752_430u64; // 2021-06-15 10:20:30 UTC
        let mtime_1 = 1_650_000_000u64;
        let ctime_2 = 1_583_827_200u64; // 2020-03-10 08:00:00 UTC
        let mtime_2 = 1_660_000_000u64;
        let ctime_dir = 1_600_000_000u64;
        let mtime_dir = 1_640_000_000u64;

        set_times(&f_all, ctime_1, mtime_1);
        set_marks(
            &f_all,
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_ARCHIVE,
        );

        set_times(&f_no_arch, ctime_2, mtime_2);
        set_marks(&f_no_arch, 0); // Archive explicitly cleared!

        set_times(&f_arabic, ctime_1, mtime_2);
        set_marks(&f_arabic, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE);

        set_times(&f_long, ctime_1, mtime_2);
        set_marks(&f_long, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_READONLY);

        set_times(f_arabic.parent().unwrap(), ctime_dir, mtime_dir);
        set_marks(f_arabic.parent().unwrap(), FILE_ATTRIBUTE_HIDDEN);

        set_times(&empty_hidden, ctime_dir, mtime_dir);
        set_marks(&empty_hidden, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);

        set_times(&empty_nested, ctime_2, mtime_1);
        set_marks(&empty_nested, FILE_ATTRIBUTE_READONLY);

        // Configure exclusion for node_modules and back up
        let mut cfg = config::load_config();
        cfg.excluded_names = vec!["node_modules".into()];
        assert!(config::save_config(&cfg));

        let src_str = src.to_string_lossy().to_string();
        let added = add_folder(&src_str, true, false, true).expect("add + backup");
        assert!(added.sync_ok, "backup failed: {}", added.message);

        // Wipe source completely and restore
        sync::remove_tree_readonly_safe(&src);
        assert!(!src.exists());

        let rep = restore(Some(&src_str), false).expect("restore");
        assert!(!rep.aborted && rep.ok_count == 1, "restore failed: {:?}", rep);

        // Verify empty folders restored AND excluded folder stayed excluded
        assert!(empty_hidden.is_dir(), "empty_hidden folder was lost on restore");
        assert!(empty_nested.is_dir(), "parent_folder/empty_readonly was lost on restore");
        assert!(
            !excluded_dir.exists(),
            "excluded folder node_modules must never come back as an empty folder"
        );

        // Verify file & folder marks
        assert_eq!(
            get_marks(&f_all),
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_ARCHIVE,
            "all_marks.txt lost its Hidden/ReadOnly/System/Archive marks"
        );
        assert_eq!(
            get_marks(&f_no_arch),
            0,
            "no_archive.txt should keep cleared Archive mark (0), got 0x{:x}",
            std::fs::metadata(&f_no_arch).unwrap().file_attributes()
        );
        assert_eq!(
            get_marks(&f_arabic),
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE,
            "Arabic file lost its marks"
        );
        assert_eq!(
            std::fs::read(&f_long_fs).unwrap(),
            b"deep-secret",
            ">350-char path file must restore with exact content"
        );
        assert_eq!(
            get_marks(&f_long),
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_READONLY,
            ">350-char path file lost its marks"
        );
        assert!(
            get_ctime(&f_long_fs).abs_diff(ctime_1) <= 2,
            ">350-char path file lost its creation date"
        );
        assert_eq!(
            get_marks(f_arabic.parent().unwrap()),
            FILE_ATTRIBUTE_HIDDEN,
            "Arabic parent folder lost its Hidden mark"
        );
        assert_eq!(
            get_marks(&empty_hidden),
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM,
            "empty_hidden lost its Hidden+System marks"
        );
        assert_eq!(
            get_marks(&empty_nested),
            FILE_ATTRIBUTE_READONLY,
            "empty_readonly lost its ReadOnly mark"
        );

        // Verify creation dates & modification dates
        assert!(
            get_ctime(&f_all).abs_diff(ctime_1) <= 2,
            "all_marks.txt creation date lost: got {} want {}",
            get_ctime(&f_all),
            ctime_1
        );
        assert!(get_mtime(&f_all).abs_diff(mtime_1) <= 2);
        assert!(
            get_ctime(&f_no_arch).abs_diff(ctime_2) <= 2,
            "no_archive.txt creation date lost: got {} want {}",
            get_ctime(&f_no_arch),
            ctime_2
        );
        assert!(
            get_ctime(&empty_hidden).abs_diff(ctime_dir) <= 2,
            "empty_hidden creation date lost: got {} want {}",
            get_ctime(&empty_hidden),
            ctime_dir
        );
        assert!(
            get_ctime(&empty_nested).abs_diff(ctime_2) <= 2,
            "empty_readonly creation date lost: got {} want {}",
            get_ctime(&empty_nested),
            ctime_2
        );

        // Verify Rule 6: "Before restore" preserves marks & creation date of kept files
        set_marks(&f_all, FILE_ATTRIBUTE_ARCHIVE);
        std::fs::write(&f_all, b"customer-edited-v2").unwrap();
        let ctime_pc = 1_611_111_111u64;
        let mtime_pc = 1_670_000_000u64;
        set_times(&f_all, ctime_pc, mtime_pc);
        set_marks(&f_all, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_READONLY);

        let rep2 = restore(Some(&src_str), false).expect("second restore with kept file");
        assert!(!rep2.aborted && rep2.ok_count == 1);
        assert_eq!(std::fs::read(&f_all).unwrap(), b"all-marks-v1");

        let br = list_versions_for_source(&src_str)
            .into_iter()
            .find(|v| v.is_before_restore)
            .expect("Before restore snapshot must exist");
        let _rep_br = restore_version(&src_str, &br.id).expect("restore Before restore");
        assert_eq!(std::fs::read(&f_all).unwrap(), b"customer-edited-v2");
        assert_eq!(
            get_marks(&f_all),
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_READONLY,
            "Before restore lost marks of kept file"
        );
        assert!(
            get_ctime(&f_all).abs_diff(ctime_pc) <= 2,
            "Before restore lost creation date of kept file: got {} want {}",
            get_ctime(&f_all),
            ctime_pc
        );

        // Verify Rule 5: folder containing ONLY empty folders inside backs up and restores cleanly
        let only_empty = th.sources.join("OnlyEmptyDirs");
        let only_sub = only_empty.join("sub_a").join("sub_b");
        std::fs::create_dir_all(&only_sub).unwrap();
        set_times(&only_sub, ctime_dir, mtime_dir);
        set_marks(&only_sub, FILE_ATTRIBUTE_HIDDEN);
        let only_str = only_empty.to_string_lossy().to_string();
        let added_empty = add_folder(&only_str, true, false, true).expect("add only-empty");
        assert!(added_empty.sync_ok);
        sync::remove_tree_readonly_safe(&only_empty);
        let rep_empty = restore(Some(&only_str), false).expect("restore only-empty");
        assert!(!rep_empty.aborted && rep_empty.ok_count == 1);
        assert!(only_sub.is_dir(), "folder with only empty folders must restore them");
        assert_eq!(get_marks(&only_sub), FILE_ATTRIBUTE_HIDDEN);
        assert!(get_ctime(&only_sub).abs_diff(ctime_dir) <= 2);

        // Verify Rule 7: read-only files never break subsequent backup, restore, or cleanup
        let (ok_s, msg_s) = sync::sync_pair_to_cloud(&src_str, &["node_modules".into()], 2, true);
        assert!(ok_s, "sync with read-only files failed: {}", msg_s);
        let rem = remove_folder(&src_str, true).expect("remove_folder with delete_backup");
        assert!(rem.backup_deleted);
        sync::remove_tree_readonly_safe(&src);
    }

    #[test]
    #[cfg(windows)]
    fn test_old_archive_without_pax_unchanged_no_rebackup_and_links_excluded() {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY,
            FILE_ATTRIBUTE_SYSTEM,
        };

        let th = TempHome::new("old_archive_rules_1_3_4");
        let src = th.sources.join("LegacyApp");
        std::fs::create_dir_all(&src).unwrap();
        let src_str = src.to_string_lossy().to_string();
        add_folder_config(&src_str, true, false).unwrap();

        // --- Rule (1): Old backup archive WITHOUT PAX fields restores cleanly with default NTFS attrs & current ctime ---
        let backup_file = config::backup_file_for(&src_str);
        std::fs::create_dir_all(backup_file.parent().unwrap()).unwrap();
        {
            let f = std::fs::File::create(&backup_file).unwrap();
            let enc = zstd::Encoder::new(f, 1).unwrap();
            let mut builder = tar::Builder::new(enc);
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Regular);
            h.set_size(10);
            h.set_mode(0o644);
            h.set_mtime(1_680_000_000);
            h.set_cksum();
            builder.append_data(&mut h, "legacy.sav", &b"legacydata"[..]).unwrap();
            builder.finish().unwrap();
            let mut enc = builder.into_inner().unwrap();
            std::io::Write::flush(&mut enc).unwrap();
            enc.finish().unwrap();
        }
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let rep = restore(Some(&src_str), false).expect("restore old archive");
        assert!(!rep.aborted && rep.ok_count == 1);
        let legacy_path = src.join("legacy.sav");
        assert_eq!(std::fs::read(&legacy_path).unwrap(), b"legacydata");
        let meta = std::fs::metadata(&legacy_path).unwrap();
        let got_ctime = meta.created().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert!(
            got_ctime + 5 >= now_secs,
            "old archive without SCHILY.creationtime must keep current creation time, got {}",
            got_ctime
        );
        let got_mtime = meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert!(got_mtime.abs_diff(1_680_000_000) <= 2);
        let attrs = meta.file_attributes();
        assert_ne!(attrs & FILE_ATTRIBUTE_ARCHIVE, 0, "default NTFS Archive bit untouched when LRGEX.fileattr absent");
        assert_eq!(attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_SYSTEM), 0);

        // --- Rule (4): Unchanged folder with existing manifest must NOT re-backup after update ---
        // Add an empty subfolder on disk that wasn't in the pre-update archive; manifest only tracks files,
        // so unchanged files must still report "No changes" (no automatic re-backup storm after update).
        let (ok_first, _) = sync::sync_pair_to_cloud(&src_str, &[], 2, false);
        assert!(ok_first);
        let arch_mtime_before = std::fs::metadata(&backup_file).unwrap().modified().unwrap();
        std::fs::create_dir_all(src.join("empty_after_update")).unwrap();
        let (ok_second, msg_second) = sync::sync_pair_to_cloud(&src_str, &[], 2, false);
        assert!(ok_second);
        assert!(
            msg_second.contains("No changes"),
            "unchanged files must not trigger a re-backup: {}",
            msg_second
        );
        assert_eq!(
            std::fs::metadata(&backup_file).unwrap().modified().unwrap(),
            arch_mtime_before
        );

        // --- Rule (3): Links and junctions stay OUT of normal backup archives ---
        let ext_target = th.sources.join("ExternalJunctionTargetRule3");
        std::fs::create_dir_all(&ext_target).unwrap();
        std::fs::write(ext_target.join("outside.txt"), b"outside").unwrap();
        let link_in_src = src.join("linked_dir");
        sync::create_directory_junction(&link_in_src, &ext_target).unwrap();

        let (ok_force, msg_force) = sync::sync_pair_to_cloud(&src_str, &[], 2, true);
        assert!(ok_force, "force sync with junction failed: {}", msg_force);
        let f = std::fs::File::open(&backup_file).unwrap();
        let dec = zstd::Decoder::new(f).unwrap();
        let mut tar = tar::Archive::new(dec);
        for entry in tar.entries().unwrap() {
            let e = entry.unwrap();
            assert!(
                !e.header().entry_type().is_symlink(),
                "normal backup archive must NEVER contain symlink/junction entries (Rule 3): {}",
                e.path().unwrap().display()
            );
            assert!(
                !e.path().unwrap().to_string_lossy().to_lowercase().contains("linked_dir"),
                "junction must not be archived into normal backup: {}",
                e.path().unwrap().display()
            );
        }
        let _ = std::fs::remove_dir(&link_in_src);
    }

    #[test]
    #[cfg(windows)]
    fn test_bug_a_locked_backup_rename_never_overwrites_old_versions() {
        use std::os::windows::fs::OpenOptionsExt;

        fn read_archive_file(arch: &Path, name: &str) -> Vec<u8> {
            let f = std::fs::File::open(arch).expect("open archive");
            let dec = zstd::Decoder::new(f).expect("zstd decoder");
            let mut tar = tar::Archive::new(dec);
            for entry in tar.entries().expect("tar entries") {
                let mut e = entry.expect("entry");
                if e.header().entry_type().is_file()
                    && e.path().unwrap().to_string_lossy().replace('\\', "/") == name
                {
                    let mut out = Vec::new();
                    std::io::Read::read_to_end(&mut e, &mut out).unwrap();
                    return out;
                }
            }
            panic!("file '{}' not found in {}", name, arch.display());
        }

        let th = TempHome::new("bug_a_locked_rename");
        let src = th.sources.join("VerTarget");
        std::fs::create_dir_all(&src).unwrap();
        let src_str = src.to_string_lossy().to_string();
        add_folder_config(&src_str, true, false).unwrap();

        let backup_file = config::backup_file_for(&src_str);

        // Backup v1
        std::fs::write(src.join("save.txt"), b"version-1-content").unwrap();
        let (ok1, msg1) = sync::sync_pair_to_cloud(&src_str, &[], 5, false);
        assert!(ok1, "v1 backup failed: {}", msg1);

        // Wait 1.1s so v1 and v2 have distinct snapshot timestamps on current code too.
        std::thread::sleep(std::time::Duration::from_millis(1100));

        // Backup v2 -> v1 becomes a snapshot in _versions
        std::fs::write(src.join("save.txt"), b"version-2-content-longer").unwrap();
        let (ok2, msg2) = sync::sync_pair_to_cloud(&src_str, &[], 5, false);
        assert!(ok2, "v2 backup failed: {}", msg2);

        let vers_before = list_versions_for_source(&src_str);
        assert_eq!(vers_before.len(), 1, "expected 1 version after v2 backup");
        let v1_arch = std::fs::read_dir(&vers_before[0].path)
            .unwrap()
            .flatten()
            .find(|e| e.path().extension().and_then(|x| x.to_str()) == Some("zst"))
            .unwrap()
            .path();
        assert_eq!(read_archive_file(&v1_arch, "save.txt"), b"version-1-content");
        assert_eq!(read_archive_file(&backup_file, "save.txt"), b"version-2-content-longer");

        std::thread::sleep(std::time::Duration::from_millis(1100));

        // Edit to v3, then lock backup_file against rename (FILE_SHARE_READ | FILE_SHARE_WRITE,
        // NO FILE_SHARE_DELETE — the exact lock shape where MoveFileExW fails and fs::copy would
        // write into the existing inode and overwrite every hard-linked version!).
        std::fs::write(src.join("save.txt"), b"version-3-content-newest-overwrite").unwrap();
        let lock_handle = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE (no FILE_SHARE_DELETE!)
            .open(&backup_file)
            .expect("open backup with no-delete lock");

        let (ok3, _msg3) = sync::sync_pair_to_cloud(&src_str, &[], 5, false);
        drop(lock_handle);

        assert!(
            !ok3,
            "sync must FAIL when backup file is locked against rename (must NEVER fs::copy into existing backup!)"
        );
        // Live backup must still be v2, NOT v3; v1 snapshot must still be v1; no extra snapshot left behind!
        assert_eq!(
            read_archive_file(&backup_file, "save.txt"),
            b"version-2-content-longer",
            "locked backup file must stay untouched as v2"
        );
        assert_eq!(
            read_archive_file(&v1_arch, "save.txt"),
            b"version-1-content",
            "v1 snapshot must NEVER be overwritten!"
        );
        let vers_after_fail = list_versions_for_source(&src_str);
        assert_eq!(
            vers_after_fail.len(),
            1,
            "failed swap must roll back any snapshot just created, found {}",
            vers_after_fail.len()
        );

        // Once unlocked, next sync succeeds cleanly and preserves all 3 distinct versions!
        let (ok4, msg4) = sync::sync_pair_to_cloud(&src_str, &[], 5, false);
        assert!(ok4, "sync after unlock must succeed: {}", msg4);
        assert_eq!(
            read_archive_file(&backup_file, "save.txt"),
            b"version-3-content-newest-overwrite"
        );
        let vers_final = list_versions_for_source(&src_str);
        assert_eq!(vers_final.len(), 2, "expected 2 versions (v2 and v1)");
        let mut contents: Vec<Vec<u8>> = vers_final
            .iter()
            .map(|v| {
                let arch = std::fs::read_dir(&v.path)
                    .unwrap()
                    .flatten()
                    .find(|e| e.path().extension().and_then(|x| x.to_str()) == Some("zst"))
                    .unwrap()
                    .path();
                read_archive_file(&arch, "save.txt")
            })
            .collect();
        contents.sort();
        assert_eq!(
            contents,
            vec![
                b"version-1-content".to_vec(),
                b"version-2-content-longer".to_vec()
            ],
            "each saved version must keep the exact content of its day"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_bug_b_changing_or_locked_big_file_never_breaks_backup() {
        use std::io::Write;
        use std::os::windows::io::AsRawHandle;

        #[link(name = "kernel32")]
        extern "system" {
            fn LockFileEx(
                hfile: windows_sys::Win32::Foundation::HANDLE,
                dwflags: u32,
                dwreserved: u32,
                nnumberofbytestolocklow: u32,
                nnumberofbytestolockhigh: u32,
                lpoverlapped: *mut Overlapped,
            ) -> i32;
            fn UnlockFileEx(
                hfile: windows_sys::Win32::Foundation::HANDLE,
                dwreserved: u32,
                nnumberofbytestounlocklow: u32,
                nnumberofbytestounlockhigh: u32,
                lpoverlapped: *mut Overlapped,
            ) -> i32;
        }
        #[repr(C)]
        struct Overlapped {
            internal: usize,
            internal_high: usize,
            offset: u32,
            offset_high: u32,
            h_event: windows_sys::Win32::Foundation::HANDLE,
        }

        const NINE_MB: usize = 9 * 1024 * 1024;
        let payload_9mb = vec![0x5Au8; NINE_MB];

        // --- Sub-case 1: File > BIG_FILE GROWS while streaming ---
        {
            let th = TempHome::new("bug_b_grow");
            let src = th.sources.join("GrowFolder");
            std::fs::create_dir_all(&src).unwrap();
            let big = src.join("a_big.bin");
            let after = src.join("z_after.txt");
            std::fs::write(&big, &payload_9mb).unwrap();
            std::fs::write(&after, b"after-grow-ok").unwrap();

            let big_clone = big.clone();
            sync::set_test_big_file_read_hook(Some(Box::new(move || {
                let mut f = std::fs::OpenOptions::new().append(true).open(&big_clone).unwrap();
                f.write_all(&vec![0xFFu8; 1024 * 1024]).unwrap();
            })));
            let arch = th.home.join("grow.tar.zst");
            let (ok, skipped) = sync::compress_folder(&src, &arch, &[], None);
            sync::set_test_big_file_read_hook(None);
            assert!(ok, "compress of growing big file must succeed");
            assert!(skipped.is_empty(), "growing big file must not be skipped: {:?}", skipped);

            let out = th.sources.join("grow_out");
            let (dok, dmsg) = sync::decompress_archive(&arch, &out);
            assert!(dok, "archive after growing big file must unpack cleanly: {}", dmsg);
            assert_eq!(
                std::fs::metadata(out.join("a_big.bin")).unwrap().len(),
                NINE_MB as u64,
                "growing big file must be saved with exact header size (9 MB)"
            );
            assert_eq!(
                std::fs::read(out.join("z_after.txt")).unwrap(),
                b"after-grow-ok",
                "file after growing big file must remain readable"
            );
        }

        // --- Sub-case 2: File > BIG_FILE SHRINKS while streaming ---
        {
            let th = TempHome::new("bug_b_shrink");
            let src = th.sources.join("ShrinkFolder");
            std::fs::create_dir_all(&src).unwrap();
            let big = src.join("a_big.bin");
            let after = src.join("z_after.txt");
            std::fs::write(&big, &payload_9mb).unwrap();
            std::fs::write(&after, b"after-shrink-ok").unwrap();

            let big_clone = big.clone();
            sync::set_test_big_file_read_hook(Some(Box::new(move || {
                let f = std::fs::OpenOptions::new().write(true).open(&big_clone).unwrap();
                f.set_len(4 * 1024 * 1024).unwrap();
            })));
            let arch = th.home.join("shrink.tar.zst");
            let (ok, skipped) = sync::compress_folder(&src, &arch, &[], None);
            sync::set_test_big_file_read_hook(None);
            assert!(ok, "compress with shrinking big file must still back up other files");
            assert!(
                skipped.iter().any(|s| s.ends_with("a_big.bin")),
                "shrinking big file must be reported in skipped list, got {:?}",
                skipped
            );

            let out = th.sources.join("shrink_out");
            let (dok, dmsg) = sync::decompress_archive(&arch, &out);
            assert!(dok, "archive after shrinking big file must unpack cleanly: {}", dmsg);
            assert!(
                !out.join("a_big.bin").exists(),
                "shrinking big file must be left out (never saved half/corrupt)"
            );
            assert_eq!(
                std::fs::read(out.join("z_after.txt")).unwrap(),
                b"after-shrink-ok",
                "file after shrinking big file must be preserved"
            );
        }

        // --- Sub-case 3: File > BIG_FILE has a LOCKED BYTE RANGE in the middle ---
        {
            let th = TempHome::new("bug_b_mid_lock");
            let src = th.sources.join("MidLockFolder");
            std::fs::create_dir_all(&src).unwrap();
            let big = src.join("a_big.bin");
            let after = src.join("z_after.txt");
            std::fs::write(&big, &payload_9mb).unwrap();
            std::fs::write(&after, b"after-mid-lock-ok").unwrap();

            let locker = std::fs::OpenOptions::new().read(true).write(true).open(&big).unwrap();
            let mut ov = Overlapped {
                internal: 0,
                internal_high: 0,
                offset: (4 * 1024 * 1024) as u32,
                offset_high: 0,
                h_event: std::ptr::null_mut(),
            };
            const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x1;
            const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x2;
            let locked = unsafe {
                LockFileEx(
                    locker.as_raw_handle() as _,
                    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                    0,
                    (1024 * 1024) as u32,
                    0,
                    &mut ov,
                )
            };
            assert_ne!(locked, 0, "LockFileEx failed");

            let arch = th.home.join("midlock.tar.zst");
            let (ok, skipped) = sync::compress_folder(&src, &arch, &[], None);

            unsafe {
                UnlockFileEx(locker.as_raw_handle() as _, 0, (1024 * 1024) as u32, 0, &mut ov);
            }
            drop(locker);

            assert!(
                ok,
                "one big file with a locked byte range must NOT fail the whole folder backup"
            );
            assert!(
                skipped.iter().any(|s| s.ends_with("a_big.bin")),
                "mid-locked big file must be reported in skipped list, got {:?}",
                skipped
            );

            let out = th.sources.join("midlock_out");
            let (dok, dmsg) = sync::decompress_archive(&arch, &out);
            assert!(dok, "archive after mid-locked big file must unpack cleanly: {}", dmsg);
            assert!(
                !out.join("a_big.bin").exists(),
                "mid-locked big file must be left out (never saved half/corrupt)"
            );
            assert_eq!(
                std::fs::read(out.join("z_after.txt")).unwrap(),
                b"after-mid-lock-ok",
                "file after mid-locked big file must be preserved"
            );
        }
    }

    #[test]
    #[cfg(windows)]
    fn test_backup_false_versions_cleanup_snapshot_copy_verify_and_unpack_truncation() {
        use std::os::windows::fs::OpenOptionsExt;

        fn read_arch_text(arch: &Path, name: &str) -> String {
            let f = std::fs::File::open(arch).unwrap();
            let dec = zstd::Decoder::new(f).unwrap();
            let mut tar = tar::Archive::new(dec);
            for e in tar.entries().unwrap() {
                let mut e = e.unwrap();
                if e.header().entry_type().is_file()
                    && e.path().unwrap().to_string_lossy().replace('\\', "/") == name
                {
                    let mut s = String::new();
                    std::io::Read::read_to_string(&mut e, &mut s).unwrap();
                    return s;
                }
            }
            panic!("missing '{}' in {}", name, arch.display());
        }

        let th = TempHome::new("backup_hardening_all");
        let src = th.sources.join("HardenedApp");
        std::fs::create_dir_all(&src).unwrap();
        let src_str = src.to_string_lossy().to_string();
        add_folder_config(&src_str, true, false).unwrap();

        let backup_file = config::backup_file_for(&src_str);
        let backup_dir = config::backup_dir_for(&src_str);
        let versions_dir = config::trash_path_for(&src_str);
        let key = config::pair_key(&src_str);

        // 1. Seed v1 -> v2, then simulate pre-fix Bug A damage: two false versions
        //    hard-linked directly to the current live backup (v2), PLUS one genuine older
        //    version (v1, distinct inode) and one Before restore snapshot (must never be touched!).
        std::fs::write(src.join("save.txt"), b"genuine-v1").unwrap();
        assert!(sync::sync_pair_to_cloud(&src_str, &[], 10, false).0);
        std::fs::write(src.join("save.txt"), b"live-v2").unwrap();
        assert!(sync::sync_pair_to_cloud(&src_str, &[], 10, false).0);

        let genuine_v1_dir = list_versions_for_source(&src_str)[0].path.clone();
        let false_dir_1 = versions_dir.join("20260101_100000");
        let false_dir_2 = versions_dir.join("20260102_100000");
        std::fs::create_dir_all(&false_dir_1).unwrap();
        std::fs::create_dir_all(&false_dir_2).unwrap();
        std::fs::hard_link(&backup_file, false_dir_1.join(format!("{}.tar.zst", key))).unwrap();
        std::fs::hard_link(&backup_file, false_dir_2.join(format!("{}.tar.zst", key))).unwrap();

        let br_dir = versions_dir.join("before_restore_20260101_090000");
        std::fs::create_dir_all(&br_dir).unwrap();
        std::fs::write(br_dir.join("meta.json"), "{\"kind\":\"before_restore\",\"created\":\"2026-01-01 09:00:00\",\"file_count\":1,\"replace_whole\":false}").unwrap();

        // Next backup (v3) must clean up BOTH false hard-linked versions while keeping genuine v1,
        // Before restore, and the newly created honest v2 snapshot!
        std::fs::write(src.join("save.txt"), b"live-v3").unwrap();
        let (ok, msg) = sync::sync_pair_to_cloud(&src_str, &[], 10, false);
        assert!(ok, "v3 backup failed: {}", msg);
        assert!(!false_dir_1.exists(), "false hard-linked version 1 must be removed");
        assert!(!false_dir_2.exists(), "false hard-linked version 2 must be removed");
        assert!(genuine_v1_dir.exists(), "genuine v1 version must stay untouched");
        assert!(br_dir.exists(), "Before restore snapshot must never be removed");
        assert_eq!(read_arch_text(&backup_file, "save.txt"), "live-v3");

        // 2. Snapshot failure must abort BEFORE swapping backup_file and leave no .tmp behind.
        std::fs::write(src.join("save.txt"), b"live-v4-blocked-snap").unwrap();
        sync::set_test_fail_snapshot(true);
        let (ok_sf, _) = sync::sync_pair_to_cloud(&src_str, &[], 10, false);
        sync::set_test_fail_snapshot(false);
        assert!(!ok_sf, "backup must fail when version snapshot cannot be created");
        assert_eq!(read_arch_text(&backup_file, "save.txt"), "live-v3");
        for e in std::fs::read_dir(&backup_dir).unwrap().flatten() {
            assert!(!e.file_name().to_string_lossy().ends_with(".tmp"), "no .tmp left after snap failure");
        }

        // 3. Verification failure before swap must keep old backup & versions untouched.
        sync::set_test_corrupt_temp_before_verify(true);
        let (ok_vf, msg_vf) = sync::sync_pair_to_cloud(&src_str, &[], 10, false);
        sync::set_test_corrupt_temp_before_verify(false);
        assert!(!ok_vf, "corrupt temp archive must fail verification");
        assert!(msg_vf.contains("verification"), "unexpected verify msg: {}", msg_vf);
        assert_eq!(read_arch_text(&backup_file, "save.txt"), "live-v3");

        // 4. Snapshot copy fallback (virtual drive without hard links) succeeds cleanly.
        sync::set_test_force_snapshot_copy(true);
        let (ok_cp, msg_cp) = sync::sync_pair_to_cloud(&src_str, &[], 10, false);
        sync::set_test_force_snapshot_copy(false);
        assert!(ok_cp, "snapshot copy fallback failed: {}", msg_cp);
        assert_eq!(read_arch_text(&backup_file, "save.txt"), "live-v4-blocked-snap");

        // 5. Temporary lock that releases within retry window succeeds on retry!
        std::fs::write(src.join("save.txt"), b"live-v5-after-retry").unwrap();
        let lock_path = backup_file.clone();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let _h = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0x1 | 0x2)
                .open(&lock_path)
                .unwrap();
            let _ = locked_tx.send(());
            std::thread::sleep(std::time::Duration::from_millis(300));
        });
        locked_rx.recv().unwrap();
        sync::set_test_rename_timeout_ms(Some(4_000));
        let (ok_rt, msg_rt) = sync::sync_pair_to_cloud(&src_str, &[], 10, false);
        sync::set_test_rename_timeout_ms(None);
        holder.join().unwrap();
        assert!(ok_rt, "rename retry should succeed once lock releases: {}", msg_rt);
        assert_eq!(read_arch_text(&backup_file, "save.txt"), "live-v5-after-retry");

        // 6. Dead-PID .tmp file inside backup_dir is cleaned by sweep_orphaned_temps().
        let dead_tmp = backup_dir.join("lrgex_999999_0_dead.tar.zst.tmp");
        std::fs::write(&dead_tmp, b"partial-dead-tmp").unwrap();
        sync::sweep_orphaned_temps();
        assert!(!dead_tmp.exists(), "dead-PID .tmp in backup_dir must be swept");

        // 7. unpack_fresh rejects a truncated tar entry (header claims 1000 bytes, stream ends at 200).
        let trunc_arch = th.home.join("truncated_entry.tar.zst");
        {
            let mut raw_tar = Vec::new();
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Regular);
            h.set_path("short.bin").unwrap();
            h.set_size(1000);
            h.set_mode(0o644);
            h.set_mtime(1_700_000_000);
            h.set_cksum();
            raw_tar.extend_from_slice(h.as_bytes());
            raw_tar.extend_from_slice(&[0x42u8; 200]); // truncated mid-entry!
            let compressed = zstd::stream::encode_all(raw_tar.as_slice(), 1).unwrap();
            std::fs::write(&trunc_arch, compressed).unwrap();
        }
        let trunc_out = th.sources.join("trunc_out");
        let (dok, dmsg) = sync::decompress_archive(&trunc_arch, &trunc_out);
        assert!(!dok, "unpack_fresh must reject a truncated tar entry, got ok");
        assert!(
            dmsg.contains("truncated") || dmsg.contains("extract failed"),
            "unexpected truncated error: {}",
            dmsg
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_random_backup_versions_with_locks_and_failures() {
        use std::collections::BTreeMap;
        use std::os::windows::fs::OpenOptionsExt;

        struct Rng(u64);
        impl Rng {
            fn next_u64(&mut self) -> u64 {
                self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                self.0
            }
            fn range(&mut self, n: usize) -> usize {
                (self.next_u64() as usize) % n
            }
        }

        fn read_archive_map(arch: &Path) -> BTreeMap<String, Vec<u8>> {
            let f = std::fs::File::open(arch).expect("open archive");
            let dec = zstd::Decoder::new(f).expect("zstd decoder");
            let mut tar = tar::Archive::new(dec);
            let mut map = BTreeMap::new();
            for e in tar.entries().expect("entries") {
                let mut e = e.expect("entry");
                if e.header().entry_type().is_file() {
                    let rel = e.path().unwrap().to_string_lossy().replace('\\', "/");
                    let mut buf = Vec::new();
                    std::io::Read::read_to_end(&mut e, &mut buf).unwrap();
                    map.insert(rel, buf);
                }
            }
            map
        }

        const SEED: u64 = 0x5eed202612241801;
        const ROUNDS: usize = 60;
        let th = TempHome::new("random_backup_versions");
        let src = th.sources.join("RandomVerFolder");
        std::fs::create_dir_all(&src).unwrap();
        let src_str = src.to_string_lossy().to_string();
        add_folder_config(&src_str, true, false).unwrap();

        let backup_file = config::backup_file_for(&src_str);
        let backup_dir = config::backup_dir_for(&src_str);
        let mut rng = Rng(SEED);
        let mut expected_history: Vec<BTreeMap<String, Vec<u8>>> = Vec::new();
        let mut current_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();

        sync::set_test_rename_timeout_ms(Some(80));

        for round in 0..ROUNDS {
            // Mutate source folder with deterministic content unique to this round.
            let names = ["slot1.sav", "sub/config.json", "notes.txt", "ملف.dat"];
            let pick = names[rng.range(names.len())];
            let data = format!("round-{}-seed-{:x}", round, rng.next_u64()).into_bytes();
            let p = src.join(pick);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&p, &data).unwrap();
            current_files.insert(pick.to_string(), data);

            // Inject random locks and failures once we have an initial backup.
            let mode = if expected_history.is_empty() { 0 } else { rng.range(10) };
            let (ok, msg) = match mode {
                // 0..=4: normal hard-link snapshot
                0..=4 => sync::sync_pair_to_cloud(&src_str, &[], 100, false),
                // 5: virtual drive real-copy snapshot fallback
                5 => {
                    sync::set_test_force_snapshot_copy(true);
                    let r = sync::sync_pair_to_cloud(&src_str, &[], 100, false);
                    sync::set_test_force_snapshot_copy(false);
                    r
                }
                // 6: backup locked against rename (FILE_SHARE_READ | FILE_SHARE_WRITE, no DELETE)
                6 => {
                    let _lock = std::fs::OpenOptions::new()
                        .read(true)
                        .share_mode(0x1 | 0x2)
                        .open(&backup_file)
                        .unwrap();
                    sync::sync_pair_to_cloud(&src_str, &[], 100, false)
                }
                // 7: backup locked read-only (FILE_SHARE_READ only)
                7 => {
                    let _lock = std::fs::OpenOptions::new()
                        .read(true)
                        .share_mode(0x1)
                        .open(&backup_file)
                        .unwrap();
                    sync::sync_pair_to_cloud(&src_str, &[], 100, false)
                }
                // 8: snapshot creation fails
                8 => {
                    sync::set_test_fail_snapshot(true);
                    let r = sync::sync_pair_to_cloud(&src_str, &[], 100, false);
                    sync::set_test_fail_snapshot(false);
                    r
                }
                // 9: temp archive corrupted before verify
                _ => {
                    sync::set_test_corrupt_temp_before_verify(true);
                    let r = sync::sync_pair_to_cloud(&src_str, &[], 100, false);
                    sync::set_test_corrupt_temp_before_verify(false);
                    r
                }
            };

            let should_succeed = mode <= 5;
            assert_eq!(
                ok, should_succeed,
                "round {} (mode {}): expected ok={}, got ok={} ({})",
                round, mode, should_succeed, ok, msg
            );
            if should_succeed {
                expected_history.push(current_files.clone());
            }

            // Invariants after EVERY round (success OR failure):
            // 1. Live backup matches the latest SUCCEEDED day exactly.
            assert_eq!(
                read_archive_map(&backup_file),
                *expected_history.last().unwrap(),
                "round {} (mode {}): live backup drifted from latest good snapshot",
                round, mode
            );
            // 2. Zero leftover .tmp files in backup_dir.
            for e in std::fs::read_dir(&backup_dir).unwrap().flatten() {
                assert!(
                    !e.file_name().to_string_lossy().ends_with(".tmp"),
                    "round {}: leftover temp file '{}'",
                    round,
                    e.file_name().to_string_lossy()
                );
            }
            // 3. Exact version count matches succeeded_count - 1.
            let vers = list_versions_for_source(&src_str);
            assert_eq!(
                vers.len(),
                expected_history.len() - 1,
                "round {} (mode {}): version count mismatch",
                round, mode
            );
        }

        sync::set_test_rename_timeout_ms(None);

        // Final proof: EVERY saved version from oldest to newest has the EXACT content of its day!
        let mut vers = list_versions_for_source(&src_str);
        vers.sort_by(|a, b| a.id.cmp(&b.id)); // oldest -> newest
        assert_eq!(vers.len(), expected_history.len() - 1);
        for (i, v) in vers.iter().enumerate() {
            let arch = std::fs::read_dir(&v.path)
                .unwrap()
                .flatten()
                .find(|e| e.path().extension().and_then(|x| x.to_str()) == Some("zst"))
                .unwrap()
                .path();
            assert_eq!(
                read_archive_map(&arch),
                expected_history[i],
                "version #{} ('{}') lost the exact content of its day!",
                i,
                v.id
            );
        }
    }

    // ==================== GREEN NEVER LIES & NOTIFICATIONS (Commit 1: red tests) ====================

    #[cfg(windows)]
    fn local_unix(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> u64 {
        use chrono::{Local, TimeZone};
        Local
            .with_ymd_and_hms(year, month, day, hour, min, sec)
            .earliest()
            .expect("valid local datetime")
            .timestamp() as u64
    }

    #[cfg(windows)]
    fn lock_file_exclusive(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(path)
            .expect("exclusive lock on test file")
    }

    /// Denies `FILE_LIST_DIRECTORY` (`RD`) on a real subfolder via `icacls` so
    /// the parent folder still lists it as a directory while `std::fs::read_dir(&sub)`
    /// fails with real OS `PermissionDenied`. Always restores the ACL on Drop.
    #[cfg(windows)]
    struct UnreadableSubdirGuard {
        sub: PathBuf,
    }

    #[cfg(windows)]
    impl UnreadableSubdirGuard {
        fn new(sub: &Path) -> Self {
            use std::os::windows::process::CommandExt;
            std::fs::create_dir_all(sub).expect("create subdir");
            let out = std::process::Command::new("icacls.exe")
                .args([sub.to_str().unwrap(), "/deny", "*S-1-1-0:(RD)"])
                .creation_flags(0x08000000u32)
                .output()
                .expect("run icacls /deny");
            assert!(
                out.status.success(),
                "icacls /deny failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let parent = sub.parent().unwrap();
            let leaf = sub.file_name().unwrap();
            let listed = std::fs::read_dir(parent)
                .expect("parent readable")
                .flatten()
                .any(|e| e.file_name() == leaf);
            assert!(listed, "subdir must remain visible in parent listing");
            assert!(
                std::fs::read_dir(sub).is_err(),
                "subdir must really be unreadable via read_dir"
            );
            Self {
                sub: sub.to_path_buf(),
            }
        }
    }

    #[cfg(windows)]
    impl Drop for UnreadableSubdirGuard {
        fn drop(&mut self) {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("icacls.exe")
                .args([self.sub.to_str().unwrap(), "/remove:d", "*S-1-1-0"])
                .creation_flags(0x08000000u32)
                .output();
        }
    }

    #[cfg(windows)]
    struct HealthTestEnv {
        _th: TempHome,
        pc_dir: PathBuf,
    }

    #[cfg(windows)]
    impl HealthTestEnv {
        fn new(name: &str, t0: u64) -> Self {
            let th = TempHome::new(name);
            let pc_dir = th.root.join("pc_local_a");
            std::fs::create_dir_all(&pc_dir).unwrap();
            health::set_test_pc_state_dir(Some(pc_dir.clone()));
            health::set_test_window_open(Some(false));
            let _ = health::take_test_notifications();
            config::set_test_now_secs(Some(t0));
            Self { _th: th, pc_dir }
        }

        fn sources(&self) -> &Path {
            &self._th.sources
        }
    }

    #[cfg(windows)]
    impl Drop for HealthTestEnv {
        fn drop(&mut self) {
            health::set_test_pc_state_dir(None);
            health::set_test_window_open(None);
            let _ = health::take_test_notifications();
        }
    }

    #[test]
    #[cfg(windows)]
    fn test_green_never_lies_day1_amber_and_quiet() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("gnl_day1_amber", t0);
        let folder = env.sources().join("ProjectA");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("doc.txt"), b"hello world").unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        // Day 0: clean backup -> GREEN, no notifications.
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "GREEN");
        assert!(health::take_test_notifications().is_empty());

        // Day 1: folder fails completely (source temporarily missing, auto-restore off).
        let _ = set_auto_restore(&folder.to_string_lossy(), false).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        config::set_test_now_secs(Some(t0 + 86_400));
        let _ = health::run_background_sync_for_test();

        let h = health::evaluate_health(true, false);
        assert_eq!(
            h.status, "AMBER",
            "Day 1 failure must be AMBER (will try again), not immediate RED or GREEN: {}",
            h.label
        );
        assert!(
            health::take_test_notifications().is_empty(),
            "Day 1 failure must stay quiet (no notification)"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_green_never_lies_day2_same_locked_file_red_and_one_notification() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("gnl_day2_locked", t0);
        let folder = env.sources().join("AppDataFolder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("ok.txt"), b"ok data").unwrap();
        let locked_path = folder.join("state.db");
        std::fs::write(&locked_path, vec![b'X'; 2048]).unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        let _lock = lock_file_exclusive(&locked_path);

        // Day 0: first skipped backup of non-empty state.db -> AMBER, quiet.
        let _ = health::run_background_sync_for_test();
        let h_day0 = health::evaluate_health(true, false);
        assert_eq!(
            h_day0.status, "AMBER",
            "Day 1 with non-empty locked file must be AMBER, not GREEN: {}",
            h_day0.label
        );
        assert!(health::take_test_notifications().is_empty());

        // Day 2 (+48h, meets 2-day limit and 2 distinct days): same locked file -> RED + 1 notification.
        config::set_test_now_secs(Some(t0 + 2 * 86_400));
        let _ = health::run_background_sync_for_test();

        let h_day2 = health::evaluate_health(true, false);
        assert_eq!(
            h_day2.status, "RED",
            "Same locked non-empty file after limit must turn RED: {}",
            h_day2.label
        );
        assert!(
            h_day2.label.contains("AppDataFolder"),
            "RED label must name the folder: {}",
            h_day2.label
        );
        assert!(
            h_day2.label.contains("state.db"),
            "RED label must name the skipped file: {}",
            h_day2.label
        );

        let notifs = health::take_test_notifications();
        assert_eq!(
            notifs.len(),
            1,
            "Expected exactly 1 Windows notification after limit, got: {:?}",
            notifs
        );
        let combined = format!("{} {}", notifs[0].0, notifs[0].1);
        assert!(
            combined.contains("AppDataFolder") && combined.contains("state.db"),
            "Notification must name folder and skipped file: {}",
            combined
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_green_never_lies_different_locked_file_each_day_stays_quiet() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("gnl_diff_locked", t0);
        let folder = env.sources().join("RotatingLocks");
        std::fs::create_dir_all(&folder).unwrap();
        let fa = folder.join("a.db");
        let fb = folder.join("b.db");
        let fc = folder.join("c.db");
        std::fs::write(&fa, vec![b'A'; 512]).unwrap();
        std::fs::write(&fb, vec![b'B'; 512]).unwrap();
        std::fs::write(&fc, vec![b'C'; 512]).unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        // Day 0: a.db locked
        let lock_a = lock_file_exclusive(&fa);
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "AMBER");
        assert!(health::take_test_notifications().is_empty());
        drop(lock_a);

        // Day 2 (+48h): a.db unlocked, b.db locked instead -> a.db cleared, b.db is on Day 1 -> AMBER & quiet!
        config::set_test_now_secs(Some(t0 + 2 * 86_400));
        let lock_b = lock_file_exclusive(&fb);
        let _ = health::run_background_sync_for_test();
        let h2 = health::evaluate_health(true, false);
        assert_eq!(
            h2.status, "AMBER",
            "Different locked file each day must stay AMBER (not RED): {}",
            h2.label
        );
        assert!(
            health::take_test_notifications().is_empty(),
            "Different locked file each day must stay quiet"
        );
        drop(lock_b);

        // Day 4 (+96h): b.db unlocked, c.db locked -> still AMBER & quiet!
        config::set_test_now_secs(Some(t0 + 4 * 86_400));
        let _lock_c = lock_file_exclusive(&fc);
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "AMBER");
        assert!(health::take_test_notifications().is_empty());
    }

    #[test]
    #[cfg(windows)]
    fn test_green_never_lies_zero_byte_locked_file_stays_quiet() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("gnl_zero_byte", t0);
        let folder = env.sources().join("LpmLike");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("settings.json"), b"{\"ok\":true}").unwrap();
        let lockfile = folder.join("daemon.lock");
        std::fs::write(&lockfile, b"").unwrap(); // 0 bytes!
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        let _lock = lock_file_exclusive(&lockfile);

        // Day 0 and Day 3 (+72h): 0-byte locked file is still tried, but NEVER turns amber/red or notifies!
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "GREEN");
        assert!(health::take_test_notifications().is_empty());

        config::set_test_now_secs(Some(t0 + 3 * 86_400));
        let _ = health::run_background_sync_for_test();
        let h = health::evaluate_health(true, false);
        assert_eq!(h.status, "GREEN", "0-byte locked file must stay GREEN: {}", h.label);
        assert!(health::take_test_notifications().is_empty());

        // Still tried on backup (appears in sync.log [SKIP])
        let log = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(log.contains("daemon.lock"), "0-byte file must still be tried during backup");

        // Contrast: adding a non-empty locked file in the SAME folder DOES trigger after limit.
        let real_locked = folder.join("real.db");
        std::fs::write(&real_locked, vec![b'R'; 1024]).unwrap();
        let _lock2 = lock_file_exclusive(&real_locked);
        config::set_test_now_secs(Some(t0 + 4 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "AMBER");
        config::set_test_now_secs(Some(t0 + 6 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "RED");
        assert_eq!(health::take_test_notifications().len(), 1);
    }

    #[test]
    #[cfg(windows)]
    fn test_green_never_lies_pc_off_three_weeks_no_notification_and_not_green() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("gnl_pc_off_3w", t0);
        let folder = env.sources().join("HolidaySaves");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("slot.sav"), b"save1").unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        // Day 0: clean backup -> GREEN, time only (no date for today).
        let _ = health::run_background_sync_for_test();
        let h_today = health::evaluate_health(true, false);
        assert_eq!(h_today.status, "GREEN");
        assert!(h_today.label.contains("10:00 AM"), "got: {}", h_today.label);
        assert!(!h_today.label.contains("Jun"), "today should show time only: {}", h_today.label);

        // Next day (+26h, within 2-day limit): GREEN, MUST show date as well as time.
        config::set_test_now_secs(Some(t0 + 26 * 3600));
        let h_yesterday = health::evaluate_health(true, false);
        assert_eq!(h_yesterday.status, "GREEN");
        assert!(
            h_yesterday.label.contains("Jun 1") && h_yesterday.label.contains("10:00 AM"),
            "previous day must show date and time: {}",
            h_yesterday.label
        );

        // 3 weeks later (+21d), NO failed tries (PC was off): NEVER green, AMBER with date, 0 notifications!
        config::set_test_now_secs(Some(t0 + 21 * 86_400));
        let h_old = health::evaluate_health(true, false);
        assert_eq!(
            h_old.status, "AMBER",
            "3-week-old backup with PC off must be AMBER, never GREEN: {}",
            h_old.label
        );
        assert!(
            h_old.label.contains("Jun 1"),
            "stale AMBER label must show the backup date: {}",
            h_old.label
        );
        assert!(
            health::take_test_notifications().is_empty(),
            "PC off for 3 weeks must send no notification"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_green_never_lies_weekly_reminder_once_and_not_daily() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("gnl_weekly", t0);
        let folder = env.sources().join("WeeklyFolder");
        std::fs::create_dir_all(&folder).unwrap();
        let locked_path = folder.join("busy.dat");
        std::fs::write(&locked_path, vec![b'W'; 1024]).unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        let _lock = lock_file_exclusive(&locked_path);

        // Day 0 -> AMBER, 0 notifs
        let _ = health::run_background_sync_for_test();
        assert!(health::take_test_notifications().is_empty());

        // Day 2 (+2d) -> RED, notification #1
        config::set_test_now_secs(Some(t0 + 2 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "RED");
        assert_eq!(health::take_test_notifications().len(), 1);

        // Days 3..8 (+3d to +8d, all < 7 days after Day 2) -> still RED, ZERO reminders!
        for d in 3..=8u64 {
            config::set_test_now_secs(Some(t0 + d * 86_400));
            let _ = health::run_background_sync_for_test();
            assert_eq!(health::evaluate_health(true, false).status, "RED");
            assert!(
                health::take_test_notifications().is_empty(),
                "Day {} must NOT re-notify before 7 days",
                d
            );
        }

        // Day 9 (+9d = 7 days after Day 2 notification) -> ONE weekly reminder!
        config::set_test_now_secs(Some(t0 + 9 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(
            health::take_test_notifications().len(),
            1,
            "Day 9 (7 days later) must send one weekly reminder"
        );

        // Day 10 -> quiet again
        config::set_test_now_secs(Some(t0 + 10 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert!(health::take_test_notifications().is_empty());
    }

    #[test]
    #[cfg(windows)]
    fn test_green_never_lies_solved_clears_state_and_new_problem_starts_from_day1() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("gnl_solved_reset", t0);
        let folder = env.sources().join("RecoverFolder");
        std::fs::create_dir_all(&folder).unwrap();
        let locked_path = folder.join("lockme.dat");
        std::fs::write(&locked_path, vec![b'S'; 1024]).unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        let lock1 = lock_file_exclusive(&locked_path);
        let _ = health::run_background_sync_for_test();
        config::set_test_now_secs(Some(t0 + 2 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "RED");
        assert_eq!(health::take_test_notifications().len(), 1);

        // Day 3: solved! Unlock and sync -> GREEN, zero notifications.
        drop(lock1);
        config::set_test_now_secs(Some(t0 + 3 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "GREEN");
        assert!(
            health::take_test_notifications().is_empty(),
            "Solved state must send no notification"
        );

        // Day 4: a NEW problem starts -> must start fresh at Day 1 (AMBER, quiet)!
        std::fs::write(&locked_path, vec![b'N'; 2048]).unwrap();
        let _lock2 = lock_file_exclusive(&locked_path);
        config::set_test_now_secs(Some(t0 + 4 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(
            health::evaluate_health(true, false).status,
            "AMBER",
            "New problem after solve must start from Day 1 (AMBER)"
        );
        assert!(health::take_test_notifications().is_empty());

        // Day 6 (+2d from new problem): reaches limit -> RED + 1 notification!
        config::set_test_now_secs(Some(t0 + 6 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "RED");
        assert_eq!(health::take_test_notifications().len(), 1);
    }

    #[test]
    #[cfg(windows)]
    fn test_green_never_lies_window_open_gives_no_notification() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("gnl_window_open", t0);
        let folder = env.sources().join("WindowOpenSaves");
        std::fs::create_dir_all(&folder).unwrap();
        let locked_path = folder.join("locked.bin");
        std::fs::write(&locked_path, vec![b'O'; 1024]).unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        let _lock = lock_file_exclusive(&locked_path);
        let _ = health::run_background_sync_for_test();

        // Day 2 with window OPEN: health is RED, but ZERO notifications sent!
        health::set_test_window_open(Some(true));
        config::set_test_now_secs(Some(t0 + 2 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "RED");
        assert!(
            health::take_test_notifications().is_empty(),
            "Must never send a Windows notification while the window is open"
        );

        // Next background run after window closes -> now sends 1 notification.
        health::set_test_window_open(Some(false));
        config::set_test_now_secs(Some(t0 + 2 * 86_400 + 3600));
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::take_test_notifications().len(), 1);
    }

    #[test]
    #[cfg(windows)]
    fn test_green_never_lies_two_folders_give_one_combined_notification() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("gnl_two_folders", t0);
        let f1 = env.sources().join("AlphaSaves");
        let f2 = env.sources().join("BetaSaves");
        std::fs::create_dir_all(&f1).unwrap();
        std::fs::create_dir_all(&f2).unwrap();
        let p1 = f1.join("a.db");
        let p2 = f2.join("b.db");
        std::fs::write(&p1, vec![b'1'; 1024]).unwrap();
        std::fs::write(&p2, vec![b'2'; 1024]).unwrap();
        let _ = add_folder_config(&f1.to_string_lossy(), true, false).unwrap();
        let _ = add_folder_config(&f2.to_string_lossy(), true, false).unwrap();

        let _l1 = lock_file_exclusive(&p1);
        let _l2 = lock_file_exclusive(&p2);

        let _ = health::run_background_sync_for_test();
        assert!(health::take_test_notifications().is_empty());

        config::set_test_now_secs(Some(t0 + 2 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "RED");
        let notifs = health::take_test_notifications();
        assert_eq!(
            notifs.len(),
            1,
            "Two problem folders must be combined into ONE notification, got: {:?}",
            notifs
        );
        let text = format!("{} {}", notifs[0].0, notifs[0].1);
        assert!(
            text.contains("AlphaSaves") && text.contains("BetaSaves"),
            "Combined notification must name both folders: {}",
            text
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_green_never_lies_unreadable_subfolder_counts_as_problem() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("gnl_unreadable_sub", t0);
        let folder = env.sources().join("SubdirCase");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("top.txt"), b"readable").unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        let guard = UnreadableSubdirGuard::new(&folder.join("SecretSub"));

        // Day 0: unreadable subfolder -> AMBER (NEVER GREEN!), 0 notifications.
        let _ = health::run_background_sync_for_test();
        let h0 = health::evaluate_health(true, false);
        assert_eq!(
            h0.status, "AMBER",
            "Unreadable subfolder must not show GREEN on Day 1: {}",
            h0.label
        );
        assert!(health::take_test_notifications().is_empty());

        // Day 2 (+48h): still unreadable -> RED + 1 notification naming folder and subfolder.
        config::set_test_now_secs(Some(t0 + 2 * 86_400));
        let _ = health::run_background_sync_for_test();
        let h2 = health::evaluate_health(true, false);
        assert_eq!(h2.status, "RED", "Unreadable subfolder after limit must be RED: {}", h2.label);
        assert!(
            h2.label.contains("SubdirCase") && h2.label.contains("SecretSub"),
            "RED label must name folder and unreadable subfolder: {}",
            h2.label
        );
        let notifs = health::take_test_notifications();
        assert_eq!(notifs.len(), 1);

        // Day 3: drop guard (subdir gone/readable) -> clean backup -> GREEN!
        drop(guard);
        config::set_test_now_secs(Some(t0 + 3 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "GREEN");
    }

    #[test]
    #[cfg(windows)]
    fn test_green_never_lies_limit_clamp_7days_and_weekly_interval_needs_two_days() {
        // Part A: Max Versions = 10, interval = 1 day -> raw 10d, clamped to 7 days.
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("gnl_limit_clamp", t0);
        let folder = env.sources().join("DeepHistory");
        std::fs::create_dir_all(&folder).unwrap();
        let locked = folder.join("locked.dat");
        std::fs::write(&locked, vec![b'L'; 1024]).unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();
        let _ = set_max_versions(10).unwrap();

        let _lock = lock_file_exclusive(&locked);
        let _ = health::run_background_sync_for_test(); // Day 0

        // Day 6 (+6d): still under 7-day cap -> AMBER, 0 notifications.
        config::set_test_now_secs(Some(t0 + 6 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(
            health::evaluate_health(true, false).status,
            "AMBER",
            "Day 6 must still be AMBER when Max Versions = 10 (clamped to 7d)"
        );
        assert!(health::take_test_notifications().is_empty());

        // Day 7 (+7d): hits 7-day cap -> RED + 1 notification (NOT waiting until Day 10!).
        config::set_test_now_secs(Some(t0 + 7 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(
            health::evaluate_health(true, false).status,
            "RED",
            "Day 7 must turn RED (Max Versions = 10 capped at 7 days)"
        );
        assert_eq!(health::take_test_notifications().len(), 1);
        drop(_lock);
        drop(env);

        // Part B: interval = 1 week (10080 min), Max Versions = 2 -> limit 7d, STILL needs 2 failed days!
        let env2 = HealthTestEnv::new("gnl_weekly_interval", t0);
        let folder2 = env2.sources().join("WeeklyFolder");
        std::fs::create_dir_all(&folder2).unwrap();
        let locked2 = folder2.join("locked.dat");
        std::fs::write(&locked2, vec![b'W'; 1024]).unwrap();
        let _ = add_folder_config(&folder2.to_string_lossy(), true, false).unwrap();
        // Set weekly interval directly in config (avoid touching real Task Scheduler).
        let mut cfg = config::load_config();
        cfg.sync_interval_minutes = 10080;
        cfg.max_versions = 2;
        assert!(config::save_config(&cfg));

        let _lock2 = lock_file_exclusive(&locked2);
        let _ = health::run_background_sync_for_test(); // 1st failed day (Day 0)
        assert_eq!(health::evaluate_health(true, false).status, "AMBER");
        assert!(health::take_test_notifications().is_empty());

        // 8 days pass with PC off (NO second failed try yet): still AMBER & 0 notifications!
        config::set_test_now_secs(Some(t0 + 8 * 86_400));
        assert_eq!(
            health::evaluate_health(true, false).status,
            "AMBER",
            "1 failed day + 8 days off must still be AMBER until a 2nd failed day"
        );
        assert!(health::take_test_notifications().is_empty());

        // 2nd failed try on Day 8 -> NOW 2 distinct days AND >= 7d -> RED + 1 notification!
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "RED");
        assert_eq!(health::take_test_notifications().len(), 1);
    }

    #[test]
    #[cfg(windows)]
    fn test_green_never_lies_two_pcs_do_not_mix() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("gnl_two_pcs", t0);
        let pc_a = env.pc_dir.clone();
        let pc_b = env._th.root.join("pc_local_b");
        std::fs::create_dir_all(&pc_b).unwrap();

        let folder = env.sources().join("SharedCloudSaves");
        std::fs::create_dir_all(&folder).unwrap();
        let locked = folder.join("only_locked_on_a.db");
        std::fs::write(&locked, vec![b'P'; 1024]).unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        // PC A fails on Day 0 and Day 2 while file is locked on PC A -> PC A is RED + 1 notification.
        health::set_test_pc_state_dir(Some(pc_a.clone()));
        let lock_a = lock_file_exclusive(&locked);
        let _ = health::run_background_sync_for_test();
        config::set_test_now_secs(Some(t0 + 2 * 86_400));
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "RED");
        assert_eq!(health::take_test_notifications().len(), 1);
        drop(lock_a);

        // PC B shares the SAME cloud home, runs a clean backup on Day 2 -> PC B is GREEN, 0 notifs!
        health::set_test_pc_state_dir(Some(pc_b.clone()));
        let _ = health::run_background_sync_for_test();
        assert_eq!(
            health::evaluate_health(true, false).status,
            "GREEN",
            "PC B must be GREEN and unaffected by PC A's problem record"
        );
        assert!(health::take_test_notifications().is_empty());

        // Switching back to PC A: PC A's problem record was NOT cleared by PC B's good backup!
        health::set_test_pc_state_dir(Some(pc_a));
        assert_eq!(
            health::evaluate_health(true, false).status,
            "RED",
            "PC A must still see its own RED state after PC B backed up cleanly"
        );
    }

    // ==================== PR #48 REVIEW FIXES (tests first, red on eae30e5) ====================

    #[test]
    #[cfg(windows)]
    fn test_review_b_overdue_counts_calendar_days_not_raw_seconds() {
        // Day 1 at 12:00:05; Day 3 at 12:00:03 (2 seconds earlier than 48h).
        // Must still trigger RED + 1 notification because 2 local calendar days elapsed.
        let t_day1 = local_unix(2026, 6, 1, 12, 0, 5);
        let t_day3 = local_unix(2026, 6, 3, 12, 0, 3);
        assert_eq!(t_day3 - t_day1, 2 * 86_400 - 2);

        let env = HealthTestEnv::new("rev_b_cal_days", t_day1);
        let folder = env.sources().join("DailyDrift");
        std::fs::create_dir_all(&folder).unwrap();
        let locked = folder.join("save.db");
        std::fs::write(&locked, vec![b'D'; 1024]).unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        let _lock = lock_file_exclusive(&locked);

        // Day 1 at 12:00:05 -> AMBER, quiet
        let _ = health::run_background_sync_for_test();
        assert_eq!(health::evaluate_health(true, false).status, "AMBER");
        assert!(health::take_test_notifications().is_empty());

        // Day 3 at 12:00:03 (2s before 48h) -> MUST be RED + 1 notification!
        config::set_test_now_secs(Some(t_day3));
        let _ = health::run_background_sync_for_test();
        let h = health::evaluate_health(true, false);
        assert_eq!(
            h.status, "RED",
            "Day 3 at 12:00:03 after Day 1 at 12:00:05 must be RED (calendar days, not raw seconds): {}",
            h.label
        );
        assert_eq!(
            health::take_test_notifications().len(),
            1,
            "Day 3 at 12:00:03 must send 1 notification"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_review_c_stale_age_uses_max_of_limit_and_twice_interval() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);

        // 1. 7-day interval: stale threshold = max(7d, 2 * 7d) = 14 days.
        {
            let env = HealthTestEnv::new("rev_c_7d", t0);
            let folder = env.sources().join("WeeklySaves");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("a.sav"), b"ok").unwrap();
            let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();
            let mut cfg = config::load_config();
            cfg.sync_interval_minutes = 7 * 1440;
            cfg.max_versions = 2;
            assert!(config::save_config(&cfg));

            let _ = health::run_background_sync_for_test();
            assert_eq!(health::evaluate_health(true, false).status, "GREEN");

            // 7d + 1h and 13d: still GREEN (with date), no flicker!
            config::set_test_now_secs(Some(t0 + 7 * 86_400 + 3600));
            let h7 = health::evaluate_health(true, false);
            assert_eq!(
                h7.status, "GREEN",
                "7-day interval at 7d+1h must stay GREEN (threshold is 14d): {}",
                h7.label
            );
            assert!(h7.label.contains("Jun 1"), "must show date: {}", h7.label);

            config::set_test_now_secs(Some(t0 + 13 * 86_400));
            assert_eq!(health::evaluate_health(true, false).status, "GREEN");

            // 15d (> 14d): AMBER with date, 0 notifications.
            config::set_test_now_secs(Some(t0 + 15 * 86_400));
            let h15 = health::evaluate_health(true, false);
            assert_eq!(h15.status, "AMBER", "15d with 7d interval must be AMBER: {}", h15.label);
            assert!(h15.label.contains("Jun 1"), "got: {}", h15.label);
            assert!(health::take_test_notifications().is_empty());
        }

        // 2. 30-day interval: stale threshold = max(7d, 2 * 30d) = 60 days; problem limit stays 7 days!
        {
            let env = HealthTestEnv::new("rev_c_30d", t0);
            let folder = env.sources().join("MonthlySaves");
            std::fs::create_dir_all(&folder).unwrap();
            let locked = folder.join("big.sav");
            std::fs::write(&locked, b"monthly-data").unwrap();
            let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();
            let mut cfg = config::load_config();
            cfg.sync_interval_minutes = 30 * 1440;
            cfg.max_versions = 2;
            assert!(config::save_config(&cfg));

            let _ = health::run_background_sync_for_test();
            assert_eq!(health::evaluate_health(true, false).status, "GREEN");

            // Day 25 and Day 45: still GREEN (with date)!
            config::set_test_now_secs(Some(t0 + 25 * 86_400));
            let h25 = health::evaluate_health(true, false);
            assert_eq!(
                h25.status, "GREEN",
                "30-day interval at Day 25 must stay GREEN: {}",
                h25.label
            );
            assert!(h25.label.contains("Jun 1"), "got: {}", h25.label);

            config::set_test_now_secs(Some(t0 + 45 * 86_400));
            assert_eq!(health::evaluate_health(true, false).status, "GREEN");

            // Day 61 (> 60d): AMBER with date, 0 notifications.
            config::set_test_now_secs(Some(t0 + 61 * 86_400));
            let h61 = health::evaluate_health(true, false);
            assert_eq!(h61.status, "AMBER", "Day 61 with 30d interval must be AMBER: {}", h61.label);
            assert!(health::take_test_notifications().is_empty());

            // Problem limit STILL stays capped at 7 days (not 60 days)!
            let _lock = lock_file_exclusive(&locked);
            std::fs::write(folder.join("trigger.txt"), b"changed").unwrap();
            config::set_test_now_secs(Some(t0 + 70 * 86_400));
            let _ = health::run_background_sync_for_test(); // 1st failed day
            assert_eq!(health::evaluate_health(true, false).status, "AMBER");
            config::set_test_now_secs(Some(t0 + 77 * 86_400));
            let _ = health::run_background_sync_for_test(); // 7 calendar days later, 2nd failed day -> RED!
            assert_eq!(health::evaluate_health(true, false).status, "RED");
            assert_eq!(health::take_test_notifications().len(), 1);
        }

        // 3. Default 1-day interval: PC off for 3 weeks is STILL AMBER with date.
        {
            let env = HealthTestEnv::new("rev_c_default_3w", t0);
            let folder = env.sources().join("DefaultSaves");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("s.sav"), b"ok").unwrap();
            let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();
            let _ = health::run_background_sync_for_test();

            config::set_test_now_secs(Some(t0 + 21 * 86_400));
            let h = health::evaluate_health(true, false);
            assert_eq!(h.status, "AMBER");
            assert!(h.label.contains("Jun 1"), "got: {}", h.label);
            assert!(health::take_test_notifications().is_empty());
        }
    }

    #[test]
    #[cfg(windows)]
    fn test_review_e_multi_folder_red_bar_names_tools_junction_health_check() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("rev_e_menu_name", t0);
        let f1 = env.sources().join("FolderOne");
        let f2 = env.sources().join("FolderTwo");
        std::fs::create_dir_all(&f1).unwrap();
        std::fs::create_dir_all(&f2).unwrap();
        let p1 = f1.join("a.db");
        let p2 = f2.join("b.db");
        std::fs::write(&p1, vec![b'1'; 512]).unwrap();
        std::fs::write(&p2, vec![b'2'; 512]).unwrap();
        let _ = add_folder_config(&f1.to_string_lossy(), true, false).unwrap();
        let _ = add_folder_config(&f2.to_string_lossy(), true, false).unwrap();

        let _l1 = lock_file_exclusive(&p1);
        let _l2 = lock_file_exclusive(&p2);
        let _ = health::run_background_sync_for_test();
        config::set_test_now_secs(Some(t0 + 2 * 86_400));
        let _ = health::run_background_sync_for_test();

        let h = health::evaluate_health(true, false);
        assert_eq!(h.status, "RED");
        assert!(
            h.label.contains("Tools") && h.label.contains("Junction Health Check"),
            "RED bar must name the real menu item Tools -> Junction Health Check, got: {}",
            h.label
        );
        assert!(
            !h.label.contains("Backup Health Check"),
            "RED bar must not say Backup Health Check: {}",
            h.label
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_review_f_record_folder_waiting_skips_disk_write_when_unchanged_and_no_last_seen_ts() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("rev_f_noop_write", t0);
        let folder = env.sources().join("WaitingNoChurn");
        std::fs::create_dir_all(&folder).unwrap();
        let src = folder.to_string_lossy().to_string();

        // First call writes the state file.
        health::record_folder_waiting(&src, Some(t0));
        let state_path = health::pc_state_path();
        assert!(state_path.exists());
        let raw = std::fs::read_to_string(&state_path).unwrap();
        assert!(
            !raw.contains("last_seen_ts"),
            "unused last_seen_ts field must be removed from ProblemClock: {}",
            raw
        );

        // Pin file mtime 60 seconds in the past so a redundant rewrite is immediately detectable.
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        {
            let f = std::fs::OpenOptions::new().write(true).open(&state_path).unwrap();
            f.set_modified(past).unwrap();
        }
        let mtime_before = std::fs::metadata(&state_path).unwrap().modified().unwrap();

        // Second call later the same day with nothing changed must NOT rewrite the file!
        config::set_test_now_secs(Some(t0 + 1800));
        health::record_folder_waiting(&src, Some(t0));
        let mtime_after = std::fs::metadata(&state_path).unwrap().modified().unwrap();
        assert_eq!(
            mtime_before, mtime_after,
            "record_folder_waiting must not rewrite pc_state_path when nothing changed"
        );
    }

    // ==================== DAILY BACKUP REALLY DAILY (Commit 1: red tests) ====================

    #[test]
    #[cfg(windows)]
    fn test_daily_sync_7_days_with_20min_backup_runs_all_7() {
        let t0 = local_unix(2026, 6, 1, 12, 0, 0);
        let env = HealthTestEnv::new("daily_7_days_20m", t0);
        let folder = env.sources().join("DailyFolder");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("data.txt");
        std::fs::write(&file, b"day0").unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        let mut ran = 0usize;
        for day in 0..7u64 {
            let start = t0 + day * 86_400;
            std::fs::write(&file, format!("day-{}", day)).unwrap();
            config::set_test_now_secs(Some(start));
            let res = run_scheduled_sync_with_hook(|_| {
                // Backup takes 20 minutes
                config::set_test_now_secs(Some(start + 20 * 60));
            });
            match res {
                ScheduledSyncOutcome::Ran(rep) => {
                    assert_eq!(rep.ok_count, 1, "day {} should succeed", day);
                    ran += 1;
                }
                other => panic!("day {} must run, got {:?}", day, other),
            }
        }
        assert_eq!(ran, 7, "7 daily starts with 20-min backups must give 7 backups");
    }

    #[test]
    #[cfg(windows)]
    fn test_daily_sync_hourly_for_6_hours_runs_all_6() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("daily_hourly_6h", t0);
        let folder = env.sources().join("HourlyFolder");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("data.txt");
        std::fs::write(&file, b"h0").unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();
        let mut cfg = config::load_config();
        cfg.sync_interval_minutes = 60;
        assert!(config::save_config(&cfg));

        let mut ran = 0usize;
        for hr in 0..6u64 {
            let start = t0 + hr * 3600;
            std::fs::write(&file, format!("hour-{}", hr)).unwrap();
            config::set_test_now_secs(Some(start));
            let res = run_scheduled_sync_with_hook(|_| {
                // Backup takes 20 minutes
                config::set_test_now_secs(Some(start + 20 * 60));
            });
            match res {
                ScheduledSyncOutcome::Ran(rep) => {
                    assert_eq!(rep.ok_count, 1, "hour {} should succeed", hr);
                    ran += 1;
                }
                other => panic!("hour {} must run, got {:?}", hr, other),
            }
        }
        assert_eq!(ran, 6, "6 hourly starts must give 6 backups");
    }

    #[test]
    #[cfg(windows)]
    fn test_daily_sync_1min_interval_with_4min_backup_does_not_pile_up() {
        let t0 = local_unix(2026, 6, 1, 10, 0, 0);
        let env = HealthTestEnv::new("daily_1m_4m", t0);
        let folder = env.sources().join("FastSchedule");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("data.txt");
        std::fs::write(&file, b"v0").unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();
        let mut cfg = config::load_config();
        cfg.sync_interval_minutes = 1;
        assert!(config::save_config(&cfg));

        // 1. Concurrent trigger while a 4-minute backup holds the pair lock must NOT pile up.
        {
            let _held_lock = sync::acquire_pair_lock(5_000).expect("hold pair lock");
            let other_got_lock = std::thread::spawn(|| sync::acquire_pair_lock(50).is_some())
                .join()
                .expect("join lock probe thread");
            assert!(
                !other_got_lock,
                "a second -sync thread must not acquire the pair lock while backup is running"
            );
        }

        // 2. Run 1 starts at t0 and takes 4 minutes (ends at t0 + 240s); marker records START time t0.
        config::set_test_now_secs(Some(t0));
        let r1 = run_scheduled_sync_with_hook(|_| {
            config::set_test_now_secs(Some(t0 + 4 * 60));
        });
        assert!(matches!(r1, ScheduledSyncOutcome::Ran(_)));
        let stored_ts: u64 = std::fs::read_to_string(config::last_sync_marker_path())
            .expect("per-PC marker must exist")
            .trim()
            .parse()
            .expect("numeric timestamp");
        assert_eq!(
            stored_ts, t0,
            "marker must store START time ({}) of the 4-minute cycle, not end time",
            t0
        );

        // 3. Next scheduled fire at t0 + 5 min runs cleanly (1 min after 4-min backup ended).
        let t_next = t0 + 5 * 60;
        config::set_test_now_secs(Some(t_next));
        let r2 = run_scheduled_sync_with_hook(|_| {
            config::set_test_now_secs(Some(t_next + 5));
        });
        assert!(matches!(r2, ScheduledSyncOutcome::Ran(_)));

        // 4. Rapid duplicate fire 15s later (< half of 1 min = 30s) is skipped & logged.
        config::set_test_now_secs(Some(t_next + 15));
        let r3 = run_scheduled_sync_with_hook(|_| {});
        assert!(
            matches!(r3, ScheduledSyncOutcome::SkippedRecent),
            "duplicate fire 15s after start on 1-min interval must be skipped, got {:?}",
            r3
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_daily_sync_second_start_1h_after_daily_is_skipped_and_logged() {
        let t0 = local_unix(2026, 6, 1, 12, 0, 0);
        let env = HealthTestEnv::new("daily_skip_1h", t0);
        let folder = env.sources().join("DailySkip");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), b"ok").unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        // Start 1 at 12:00 (20 min backup)
        config::set_test_now_secs(Some(t0));
        let r1 = run_scheduled_sync_with_hook(|_| {
            config::set_test_now_secs(Some(t0 + 20 * 60));
        });
        assert!(matches!(r1, ScheduledSyncOutcome::Ran(_)));

        // Start 2 at 13:00 (1h < 12h) -> skipped AND logged!
        config::set_test_now_secs(Some(t0 + 3600));
        let r2 = run_scheduled_sync_with_hook(|_| {});
        assert!(
            matches!(r2, ScheduledSyncOutcome::SkippedRecent),
            "second start 1h after daily backup must be skipped, got {:?}",
            r2
        );
        let log = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(
            log.contains("[SYNC-SKIP]"),
            "skipped scheduled sync must write one short log line, got:\n{}",
            log
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_daily_sync_late_catchup_2000_then_next_day_1156_runs() {
        let t_catchup = local_unix(2026, 6, 1, 20, 0, 0);
        let t_next = local_unix(2026, 6, 2, 11, 56, 0);
        let env = HealthTestEnv::new("daily_catchup_2000", t_catchup);
        let folder = env.sources().join("CatchupFolder");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("a.txt");
        std::fs::write(&file, b"v1").unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        // Late catch-up at 20:00 (takes 20 min -> finishes 20:20)
        let r1 = run_scheduled_sync_with_hook(|_| {
            config::set_test_now_secs(Some(t_catchup + 20 * 60));
        });
        assert!(matches!(r1, ScheduledSyncOutcome::Ran(_)));

        // Next day at 11:56 (15h 56m >= 12h half-interval) -> MUST run!
        std::fs::write(&file, b"v2").unwrap();
        config::set_test_now_secs(Some(t_next));
        let r2 = run_scheduled_sync_with_hook(|_| {
            config::set_test_now_secs(Some(t_next + 20 * 60));
        });
        assert!(
            matches!(r2, ScheduledSyncOutcome::Ran(ref rep) if rep.ok_count == 1),
            "11:56 next day after 20:00 catch-up must run, got {:?}",
            r2
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_daily_sync_aborted_cycle_does_not_count() {
        let t0 = local_unix(2026, 6, 1, 12, 0, 0);
        let env = HealthTestEnv::new("daily_aborted", t0);
        let f1 = env.sources().join("AbortA");
        let f2 = env.sources().join("AbortB");
        std::fs::create_dir_all(&f1).unwrap();
        std::fs::create_dir_all(&f2).unwrap();
        std::fs::write(f1.join("1.txt"), b"1").unwrap();
        std::fs::write(f2.join("2.txt"), b"2").unwrap();
        let _ = add_folder_config(&f1.to_string_lossy(), true, false).unwrap();
        let _ = add_folder_config(&f2.to_string_lossy(), true, false).unwrap();

        let cfg_path = config::config_path();
        let bak_path = cfg_path.with_file_name("junction-config.json.bak");
        let good_cfg = std::fs::read_to_string(&cfg_path).unwrap();
        let good_bak = std::fs::read_to_string(&bak_path).unwrap_or_else(|_| good_cfg.clone());

        // Mid-cycle abort at 12:00 must NOT write the marker.
        let r_abort = run_scheduled_sync_with_hook(|idx| {
            if idx == 0 {
                std::fs::write(&cfg_path, "{ unreadable").unwrap();
                std::fs::write(&bak_path, "{ unreadable").unwrap();
            }
        });
        assert!(matches!(r_abort, ScheduledSyncOutcome::Aborted));
        assert!(
            !config::last_sync_marker_path().exists(),
            "aborted cycle must not write last-sync marker"
        );

        // List recovers 5 minutes later -> next scheduled start MUST run (not skipped!).
        std::fs::write(&cfg_path, &good_cfg).unwrap();
        std::fs::write(&bak_path, &good_bak).unwrap();
        config::set_test_now_secs(Some(t0 + 5 * 60));
        let r_ok = run_scheduled_sync_with_hook(|_| {});
        assert!(
            matches!(r_ok, ScheduledSyncOutcome::Ran(ref rep) if rep.ok_count == 2),
            "cycle after aborted run must run immediately, got {:?}",
            r_ok
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_daily_sync_two_pcs_do_not_stop_each_other_and_old_shared_file_removed() {
        let t0 = local_unix(2026, 6, 1, 12, 0, 0);
        let env = HealthTestEnv::new("daily_two_pcs", t0);
        let pc_a = env.pc_dir.clone();
        let pc_b = env._th.root.join("pc_local_b");
        std::fs::create_dir_all(&pc_b).unwrap();

        let folder = env.sources().join("SharedFolder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("doc.txt"), b"v1").unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        // Seed legacy shared `.lrgex/last-sync-complete` from 1.7.5.
        let old_shared = config::data_dir().join("last-sync-complete");
        std::fs::write(&old_shared, t0.to_string()).unwrap();

        // PC A runs at 12:00 -> removes old shared file and writes PC A's own marker.
        health::set_test_pc_state_dir(Some(pc_a.clone()));
        config::set_test_now_secs(Some(t0));
        let ra = run_scheduled_sync_with_hook(|_| {});
        assert!(matches!(ra, ScheduledSyncOutcome::Ran(_)));
        assert!(
            !old_shared.exists(),
            "old shared .lrgex/last-sync-complete must be removed"
        );
        assert!(
            config::last_sync_marker_path().starts_with(&pc_a),
            "marker must live in per-PC dir, got {}",
            config::last_sync_marker_path().display()
        );

        // PC B starts 5 minutes later on the SAME shared cloud home -> MUST NOT be skipped!
        health::set_test_pc_state_dir(Some(pc_b.clone()));
        config::set_test_now_secs(Some(t0 + 5 * 60));
        let rb = run_scheduled_sync_with_hook(|_| {});
        assert!(
            matches!(rb, ScheduledSyncOutcome::Ran(_)),
            "PC B must not be stopped by PC A's backup, got {:?}",
            rb
        );
        assert!(config::last_sync_marker_path().starts_with(&pc_b));

        // PC A starts again at 12:10 -> PC A IS still skipped by its own marker.
        health::set_test_pc_state_dir(Some(pc_a));
        config::set_test_now_secs(Some(t0 + 10 * 60));
        let ra2 = run_scheduled_sync_with_hook(|_| {});
        assert!(matches!(ra2, ScheduledSyncOutcome::SkippedRecent));
    }

    #[test]
    #[cfg(windows)]
    fn test_daily_sync_clock_moved_back_never_skips() {
        let t0 = local_unix(2026, 6, 1, 12, 0, 0);
        let env = HealthTestEnv::new("daily_clock_back", t0);
        let folder = env.sources().join("ClockBack");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), b"v1").unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        config::set_test_now_secs(Some(t0));
        assert!(matches!(run_scheduled_sync_with_hook(|_| {}), ScheduledSyncOutcome::Ran(_)));

        // Clock moves backwards by 1 hour (marker is now in the future) -> NEVER skips!
        config::set_test_now_secs(Some(t0 - 3600));
        let r_back = run_scheduled_sync_with_hook(|_| {});
        assert!(
            matches!(r_back, ScheduledSyncOutcome::Ran(_)),
            "future marker (clock moved back) must NEVER skip, got {:?}",
            r_back
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_daily_sync_2_failed_tries_on_2_days_still_notifies_through_schedule_guard() {
        let t_d1 = local_unix(2026, 6, 1, 12, 0, 5);
        let t_d2 = local_unix(2026, 6, 2, 12, 0, 4);
        let t_d3 = local_unix(2026, 6, 3, 12, 0, 3);
        let env = HealthTestEnv::new("daily_notif_guard", t_d1);
        let folder = env.sources().join("GuardedLocked");
        std::fs::create_dir_all(&folder).unwrap();
        let locked = folder.join("locked.db");
        std::fs::write(&locked, vec![b'G'; 1024]).unwrap();
        let _ = add_folder_config(&folder.to_string_lossy(), true, false).unwrap();

        let _lock = lock_file_exclusive(&locked);

        // Day 1 (20 min backup) -> runs, AMBER, 0 notifs
        config::set_test_now_secs(Some(t_d1));
        assert!(matches!(
            run_scheduled_sync_with_hook(|_| config::set_test_now_secs(Some(t_d1 + 20 * 60))),
            ScheduledSyncOutcome::Ran(_)
        ));
        assert_eq!(health::evaluate_health(true, false).status, "AMBER");
        assert!(health::take_test_notifications().is_empty());

        // Day 2 (20 min backup) -> MUST run (not skipped!), still AMBER, 0 notifs
        config::set_test_now_secs(Some(t_d2));
        assert!(matches!(
            run_scheduled_sync_with_hook(|_| config::set_test_now_secs(Some(t_d2 + 20 * 60))),
            ScheduledSyncOutcome::Ran(_)
        ));
        assert_eq!(health::evaluate_health(true, false).status, "AMBER");
        assert!(health::take_test_notifications().is_empty());

        // Day 3 (2s early, 20 min backup) -> MUST run, RED + 1 notification!
        config::set_test_now_secs(Some(t_d3));
        assert!(matches!(
            run_scheduled_sync_with_hook(|_| config::set_test_now_secs(Some(t_d3 + 20 * 60))),
            ScheduledSyncOutcome::Ran(_)
        ));
        assert_eq!(health::evaluate_health(true, false).status, "RED");
        assert_eq!(health::take_test_notifications().len(), 1);
    }

    // ==================== OLD BACKUP NEVER OVERWRITTEN BY NEW WINDOWS ====================

    struct OldBackupTestEnv {
        _th: TempHome,
        pc_state: PathBuf,
        _seam_path: PathBuf,
    }

    impl OldBackupTestEnv {
        fn new(name: &str) -> Self {
            let th = TempHome::new(name);
            let pc_state = th.root.join("pc_state_1");
            let seam_path = th.root.join("os_seam.json");
            std::fs::create_dir_all(&pc_state).unwrap();
            health::set_test_pc_state_dir(Some(pc_state.clone()));
            config::test_os_seam::set_thread_state_path(Some(seam_path.clone()));
            // Start as an already-connected "old Windows" home so initial seeding is normal.
            let exe = th.home.join("LRGEXRestore.exe");
            std::fs::write(&exe, b"fake-exe").unwrap();
            config::test_os_seam::save(&config::test_os_seam::TestOsState {
                home_path: Some(th.home.to_string_lossy().to_string()),
                ..Default::default()
            })
            .unwrap();
            Self {
                _th: th,
                pc_state,
                _seam_path: seam_path,
            }
        }

        fn home(&self) -> &Path {
            &self._th.home
        }

        fn sources(&self) -> &Path {
            &self._th.sources
        }

        fn root(&self) -> &Path {
            &self._th.root
        }

        /// Simulate a fresh Windows format: brand-new empty per-PC state dir and empty registry.
        fn simulate_fresh_windows(&mut self, tag: &str) {
            self.pc_state = self._th.root.join(format!("pc_state_{}", tag));
            let _ = std::fs::remove_dir_all(&self.pc_state);
            std::fs::create_dir_all(&self.pc_state).unwrap();
            health::set_test_pc_state_dir(Some(self.pc_state.clone()));
            config::test_os_seam::save(&config::test_os_seam::TestOsState::default()).unwrap();
        }

        fn connect_opts() -> InitOptions {
            InitOptions {
                direct: true,
                detect_existing: true,
                register_schedule: false,
                enable_right_click: false,
                copy_exe: false,
                write_system_hooks: true,
            }
        }
    }

    impl Drop for OldBackupTestEnv {
        fn drop(&mut self) {
            config::test_os_seam::set_thread_state_path(None);
            health::set_test_pc_state_dir(None);
            sync::set_test_restore_fault(None);
            sync::set_test_rename_timeout_ms(None);
        }
    }

    fn from_before_windows_entries(source: &str) -> Vec<VersionInfo> {
        list_versions_for_source(source)
            .into_iter()
            .filter(|v| v.display.starts_with(OLD_WINDOWS_BACKUP_LABEL))
            .collect()
    }

    fn snapshot_dir_files(dir: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        fn walk(root: &Path, cur: &Path, out: &mut std::collections::BTreeMap<String, Vec<u8>>) {
            let Ok(rd) = std::fs::read_dir(cur) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(root, &p, out);
                } else if p.is_file() {
                    let rel = p
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.insert(rel, std::fs::read(&p).unwrap());
                }
            }
        }
        let mut out = std::collections::BTreeMap::new();
        walk(dir, dir, &mut out);
        out
    }

    fn list_files_in_archive(archive: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        let mut out = std::collections::BTreeMap::new();
        let Ok(f) = std::fs::File::open(archive) else { return out };
        let Ok(dec) = zstd::Decoder::new(f) else { return out };
        let mut tar = tar::Archive::new(dec);
        let Ok(entries) = tar.entries() else { return out };
        for e in entries.flatten() {
            if !e.header().entry_type().is_file() {
                continue;
            }
            let Ok(rel) = e.path().map(|p| p.to_string_lossy().replace('\\', "/")) else {
                continue;
            };
            let mut buf = Vec::new();
            let mut e = e;
            if std::io::Read::read_to_end(&mut e, &mut buf).is_ok() {
                out.insert(rel, buf);
            }
        }
        out
    }

    fn archive_in_dir(dir: &Path) -> Option<PathBuf> {
        std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().and_then(|x| x.to_str()) == Some("zst"))
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_new_windows_5_backups_must_not_lose_old_files() {
        let mut env = OldBackupTestEnv::new("old_bak_5_backups");
        let folder = env.sources().join("AppSaves");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        for i in 0..10 {
            std::fs::write(
                folder.join(format!("old_{}.dat", i)),
                format!("precious-old-data-{}", i),
            )
            .unwrap();
        }
        std::fs::write(folder.join("sub").join("deep.cfg"), b"deep-old-config").unwrap();
        let expected_old = snapshot_dir_files(&folder);
        let src = folder.to_string_lossy().to_string();

        add_folder_config(&src, false, false).unwrap();
        let rep0 = sync_all(false);
        assert_eq!(rep0.ok_count, 1);

        // Format Windows: local PC state + registry gone, folder now has 2 small new files
        // created by a freshly installed program (customer forgot to click Restore first).
        env.simulate_fresh_windows("after_format");
        std::fs::remove_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("fresh_1.ini"), b"new-1").unwrap();
        std::fs::write(folder.join("fresh_2.ini"), b"new-2").unwrap();

        // Connect existing backup folder on the new Windows.
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();

        // Make 5 changed backups (max_versions = 2 would push out the old backup after 3!).
        for n in 1..=5 {
            std::fs::write(folder.join("fresh_1.ini"), format!("new-change-{}", n)).unwrap();
            let rep = sync_all(false);
            assert_eq!(rep.fail_count, 0, "backup {} failed: {:?}", n, rep);
            // Wait 1.1s? No, next_snapshot_dir avoids collisions even within same second.
        }

        // The old backup MUST still be preserved in Versions as "From before this Windows".
        let kept = from_before_windows_entries(&src);
        assert_eq!(
            kept.len(),
            1,
            "expected exactly 1 'From before this Windows' entry after 5 backups, got {:?}",
            list_versions_for_source(&src)
        );

        // Restoring that entry MUST bring back every single old file with exact content.
        let res = restore_version_detailed(&src, &kept[0].id).expect("restore From before this Windows");
        assert!(res.message.contains("Restored"));
        let restored = snapshot_dir_files(&folder);
        assert_eq!(restored, expected_old, "every old file must come back identically");
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_restore_first_clears_protection_but_failed_or_partial_does_not() {
        let mut env = OldBackupTestEnv::new("old_bak_restore_first");
        let f_ok = env.sources().join("RestoreFirst");
        let f_fail = env.sources().join("FailedRestore");
        let f_partial = env.sources().join("PartialRestore");
        for (dir, tag) in [(&f_ok, "ok"), (&f_fail, "fail"), (&f_partial, "partial")] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("main.txt"), format!("old-{}", tag)).unwrap();
            add_folder_config(&dir.to_string_lossy(), false, false).unwrap();
        }
        assert_eq!(sync_all(false).ok_count, 3);

        // Create a real partial "Before restore" entry on f_partial BEFORE formatting so we can
        // test restoring a partial Before-restore entry after formatting.
        std::fs::write(f_partial.join("main.txt"), b"edited-before-format").unwrap();
        let pre_res = restore(Some(&f_partial.to_string_lossy()), false).unwrap();
        assert_eq!(pre_res.ok_count, 1);
        let partial_br_id = list_versions_for_source(&f_partial.to_string_lossy())
            .into_iter()
            .find(|v| v.is_before_restore)
            .expect("partial before_restore entry")
            .id;

        // Format Windows and connect.
        env.simulate_fresh_windows("new_win");
        for dir in [&f_ok, &f_fail, &f_partial] {
            std::fs::remove_dir_all(dir).unwrap();
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("new_small.txt"), b"fresh").unwrap();
        }
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();

        // 1. Complete restore on f_ok -> clears protection -> later edits make NO entry.
        let r_ok = restore(Some(&f_ok.to_string_lossy()), false).unwrap();
        assert_eq!(r_ok.ok_count, 1);
        std::fs::write(f_ok.join("main.txt"), b"after-complete-restore").unwrap();
        assert_eq!(sync(Some(&f_ok.to_string_lossy()), false).unwrap().ok_count, 1);
        assert!(
            from_before_windows_entries(&f_ok.to_string_lossy()).is_empty(),
            "complete restore must clear protection so no From before this Windows entry is created"
        );

        // 2. Failed restore on f_fail -> does NOT clear protection -> later backup KEEPS old backup.
        sync::set_test_restore_fault(Some(sync::TestRestoreFault::FailBeforeSwapRenameDest));
        let r_fail = restore(Some(&f_fail.to_string_lossy()), false).unwrap();
        assert_eq!(r_fail.fail_count, 1);
        sync::set_test_restore_fault(None);
        assert_eq!(sync(Some(&f_fail.to_string_lossy()), false).unwrap().ok_count, 1);
        assert_eq!(
            from_before_windows_entries(&f_fail.to_string_lossy()).len(),
            1,
            "failed restore must NOT clear protection"
        );

        // 3. Partial restore (Before restore entry) on f_partial -> does NOT clear protection!
        let _ = restore_version_detailed(&f_partial.to_string_lossy(), &partial_br_id).unwrap();
        assert_eq!(sync(Some(&f_partial.to_string_lossy()), false).unwrap().ok_count, 1);
        assert_eq!(
            from_before_windows_entries(&f_partial.to_string_lossy()).len(),
            1,
            "partial Before-restore restore must NOT clear protection"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_update_from_175_same_pc_makes_no_entry() {
        let env = OldBackupTestEnv::new("old_bak_update_175");
        let folder = env.sources().join("SamePcApp");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), b"v1").unwrap();
        let src = folder.to_string_lossy().to_string();
        add_folder_config(&src, false, false).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);

        // Same PC already has HomePath == env.home(): reconnecting / updating from 1.7.5
        // must NOT mark existing backups as "From before this Windows".
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();
        std::fs::write(folder.join("a.txt"), b"v2-after-update").unwrap();
        assert_eq!(sync_all(false).ok_count, 1);
        assert!(
            from_before_windows_entries(&src).is_empty(),
            "update from 1.7.5 on same PC must NOT create From before this Windows"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_moving_own_backup_folder_makes_no_entry() {
        let env = OldBackupTestEnv::new("old_bak_move_home");
        let folder = env.sources().join("MovedHomeApp");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), b"v1").unwrap();
        let src = folder.to_string_lossy().to_string();
        add_folder_config(&src, false, false).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);

        // Stamp home-id on this connected home first, then really move it.
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();

        // Move the backup folder from env.home() to a new path (old path is now GONE).
        let moved_home = env.root().join("MovedHome");
        std::fs::rename(env.home(), &moved_home).unwrap();
        config::set_test_home_override(Some(moved_home.clone()));

        // Reconnect at moved location (canonical_home still points to vanished old path).
        init_home(&moved_home, &OldBackupTestEnv::connect_opts()).unwrap();
        std::fs::write(folder.join("a.txt"), b"v2-after-move").unwrap();
        assert_eq!(sync_all(false).ok_count, 1);
        assert!(
            from_before_windows_entries(&src).is_empty(),
            "moving own backup folder must NOT create From before this Windows"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_connecting_to_another_existing_folder_protects_it() {
        let env = OldBackupTestEnv::new("old_bak_connect_other");
        // Seed Home B as a second existing backup folder with a backed-up folder.
        let home_b = env.root().join("OtherExistingHome");
        std::fs::create_dir_all(home_b.join(".lrgex")).unwrap();
        std::fs::write(home_b.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        std::fs::write(home_b.join("LRGEXRestore.exe"), b"fake-exe").unwrap();

        let folder_b = env.sources().join("OtherFolder");
        std::fs::create_dir_all(&folder_b).unwrap();
        std::fs::write(folder_b.join("keep.txt"), b"other-pc-data").unwrap();
        let src_b = folder_b.to_string_lossy().to_string();

        // Create real backup inside home_b while active home is home_b.
        config::set_test_home_override(Some(home_b.clone()));
        add_folder_config(&src_b, false, false).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);

        // Now this PC is currently connected to Home A (which STILL EXISTS on disk!).
        config::set_test_home_override(Some(env.home().to_path_buf()));
        config::test_os_seam::save(&config::test_os_seam::TestOsState {
            home_path: Some(env.home().to_string_lossy().to_string()),
            ..Default::default()
        })
        .unwrap();

        // Connect to ANOTHER existing folder (home_b) while Home A still exists.
        init_home(&home_b, &OldBackupTestEnv::connect_opts()).unwrap();
        std::fs::write(folder_b.join("keep.txt"), b"overwritten-by-this-pc").unwrap();
        assert_eq!(sync_all(false).ok_count, 1);

        let kept = from_before_windows_entries(&src_b);
        assert_eq!(
            kept.len(),
            1,
            "connecting to another existing backup folder must protect its old backups"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_add_folder_by_hand_with_force_protects_old_backup() {
        let mut env = OldBackupTestEnv::new("old_bak_add_by_hand");
        let hand_dir = env.sources().join("HandAdded");
        let force_dir = env.sources().join("ForceSynced");
        for (dir, tag) in [(&hand_dir, "hand"), (&force_dir, "force")] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("old.txt"), format!("old-{}", tag)).unwrap();
            add_folder_config(&dir.to_string_lossy(), false, false).unwrap();
        }
        assert_eq!(sync_all(false).ok_count, 2);

        // Remove HandAdded from config ONLY (backup stays in home/backup/<key>).
        remove_folder_from_config(&hand_dir.to_string_lossy()).unwrap();

        // Format Windows: both folders now have new small files.
        env.simulate_fresh_windows("new_win");
        for dir in [&hand_dir, &force_dir] {
            std::fs::remove_dir_all(dir).unwrap();
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("new.txt"), b"new-small").unwrap();
        }
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();

        // Add HandAdded by hand (runs sync with force=true!).
        let add_res = add_folder(&hand_dir.to_string_lossy(), true, false, true).unwrap();
        assert!(add_res.sync_ok);
        assert_eq!(
            from_before_windows_entries(&hand_dir.to_string_lossy()).len(),
            1,
            "adding a folder by hand whose backup already exists must preserve From before this Windows"
        );

        // Explicit `lr sync <target> --force` on ForceSynced must ALSO preserve it!
        let f_res = sync(Some(&force_dir.to_string_lossy()), true).unwrap();
        assert_eq!(f_res.ok_count, 1);
        assert_eq!(
            from_before_windows_entries(&force_dir.to_string_lossy()).len(),
            1,
            "forced sync on new PC must preserve From before this Windows"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_unlink_and_reconnect_same_pc_unchanged_no_copy_and_never_two_entries() {
        let mut env = OldBackupTestEnv::new("old_bak_unlink_reconnect");
        let folder = env.sources().join("UnlinkApp");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("save.bin"), b"original-save").unwrap();
        let src = folder.to_string_lossy().to_string();
        add_folder_config(&src, false, false).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);

        // Part A: Unlink and connect again on the same PC with NOTHING changed.
        config::clear_canonical_home();
        health::remove_pc_state_file();
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();

        // First sync sees nothing changed -> NO copy kept, and key comes OFF the list.
        assert_eq!(sync_all(false).ok_count, 1);
        assert!(
            from_before_windows_entries(&src).is_empty(),
            "unchanged folder after Unlink+reconnect must NOT create a copy"
        );
        // Subsequent edit + sync -> STILL no copy because unchanged sync took it off the list.
        std::fs::write(folder.join("save.bin"), b"edited-later-same-pc").unwrap();
        assert_eq!(sync_all(false).ok_count, 1);
        assert!(
            from_before_windows_entries(&src).is_empty(),
            "after unchanged sync cleared the list, later edit must NOT create From before this Windows"
        );

        // Part B: Two real formats without restoring -> MUST create TWO entries, and
        // EACH entry restores the exact files of its own Windows!
        // Windows 1 had "edited-later-same-pc" in live backup.
        let win1_files = snapshot_dir_files(&folder);
        env.simulate_fresh_windows("format_1");
        std::fs::write(folder.join("save.bin"), b"windows-2-files").unwrap();
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);
        let kept1 = from_before_windows_entries(&src);
        assert_eq!(kept1.len(), 1, "first real format must create 1 entry");
        let first_id = kept1[0].id.clone();

        // Windows 2 now has "windows-2-files" in live backup. Format a SECOND time!
        let win2_files = snapshot_dir_files(&folder);
        env.simulate_fresh_windows("format_2");
        std::fs::write(folder.join("save.bin"), b"windows-3-files").unwrap();
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);
        let kept2 = from_before_windows_entries(&src);
        assert_eq!(
            kept2.len(),
            2,
            "second format without restore must preserve BOTH Windows 1 and Windows 2 backups, got {:?}",
            kept2
        );
        let entry_win1 = kept2.iter().find(|v| v.id == first_id).expect("Windows 1 entry");
        let entry_win2 = kept2.iter().find(|v| v.id != first_id).expect("Windows 2 entry");

        restore_version_detailed(&src, &entry_win1.id).unwrap();
        assert_eq!(snapshot_dir_files(&folder), win1_files, "entry 1 must restore Windows 1 files");
        restore_version_detailed(&src, &entry_win2.id).unwrap();
        assert_eq!(snapshot_dir_files(&folder), win2_files, "entry 2 must restore Windows 2 files");
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_lock_and_power_cut_lose_nothing_and_no_double_entry() {
        let mut env = OldBackupTestEnv::new("old_bak_lock_crash");
        let folder = env.sources().join("LockApp");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("precious.txt"), b"before-format-precious").unwrap();
        let src = folder.to_string_lossy().to_string();
        add_folder_config(&src, false, false).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);

        env.simulate_fresh_windows("after_format");
        std::fs::write(folder.join("precious.txt"), b"new-windows-overwrite").unwrap();
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();

        // Part A: Lock backup_7z during swap -> sync MUST fail, old backup untouched,
        // NO premature From before this Windows entry left behind.
        sync::set_test_rename_timeout_ms(Some(150));
        let backup_7z = config::backup_file_for(&src);
        let lock = lock_file_exclusive(&backup_7z);
        let locked_rep = sync_all(false);
        drop(lock);
        sync::set_test_rename_timeout_ms(None);
        assert_eq!(locked_rep.fail_count, 1, "locked swap must fail");
        assert!(
            from_before_windows_entries(&src).is_empty(),
            "failed locked swap must roll back any premature entry"
        );
        let live_contents = list_files_in_archive(&backup_7z);
        assert_eq!(
            live_contents.get("precious.txt").map(|v| v.as_slice()),
            Some(b"before-format-precious".as_slice()),
            "old backup archive must stay untouched on locked swap"
        );

        // Unlock -> next sync succeeds and creates exactly ONE From before this Windows entry.
        let ok_rep = sync_all(false);
        assert_eq!(ok_rep.ok_count, 1);
        let kept = from_before_windows_entries(&src);
        assert_eq!(kept.len(), 1, "unlocked retry must create From before this Windows");
        let first_id = kept[0].id.clone();

        // Part B: Crash AFTER entry created AND AFTER swap, BEFORE clearing the list!
        // Re-inject the exact same reserved entry_id into the per-PC list (simulating crash
        // right before `remove_old_backup_key`). Next changed sync MUST NOT create a double
        // entry and MUST keep the original entry untouched.
        let key = config::pair_key(&src);
        let list_path = config::old_backups_list_path();
        std::fs::write(
            &list_path,
            serde_json::json!({ "entries": { &key: &first_id } }).to_string(),
        )
        .unwrap();
        std::fs::write(folder.join("precious.txt"), b"third-change").unwrap();
        assert_eq!(sync_all(false).ok_count, 1);
        let kept_after = from_before_windows_entries(&src);
        assert_eq!(
            kept_after.len(),
            1,
            "recovery after post-swap crash must NEVER create a double entry, got {:?}",
            kept_after
        );
        assert_eq!(kept_after[0].id, first_id);
        let kept_arch = archive_in_dir(&kept_after[0].path).expect("kept archive");
        let kept_files = list_files_in_archive(&kept_arch);
        assert_eq!(
            kept_files.get("precious.txt").map(|v| v.as_slice()),
            Some(b"before-format-precious".as_slice())
        );

        // Part C: Crash AFTER reserving an ID in the list, BEFORE creating the entry dir!
        // Next changed sync MUST create the entry with THAT EXACT reserved ID.
        let reserved_id = "before_this_windows_20261225_030000_reserved";
        std::fs::write(
            &list_path,
            serde_json::json!({ "entries": { &key: reserved_id } }).to_string(),
        )
        .unwrap();
        std::fs::write(folder.join("precious.txt"), b"fourth-change").unwrap();
        assert_eq!(sync_all(false).ok_count, 1);
        let kept_reserved = from_before_windows_entries(&src);
        assert!(
            kept_reserved.iter().any(|v| v.id == reserved_id),
            "crash after reserving ID must reuse exact reserved ID '{}', got {:?}",
            reserved_id,
            kept_reserved
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_b_unplugged_or_deleted_old_home_plus_another_folder_is_protected() {
        let env = OldBackupTestEnv::new("old_bak_b_unplugged_deleted");
        // Seed Home B (another existing backup folder) with real backups.
        let home_b = env.root().join("AnotherBackupB");
        std::fs::create_dir_all(home_b.join(".lrgex")).unwrap();
        std::fs::write(home_b.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        std::fs::write(home_b.join("LRGEXRestore.exe"), b"fake-exe").unwrap();
        let f_b = env.sources().join("FolderB");
        std::fs::create_dir_all(&f_b).unwrap();
        std::fs::write(f_b.join("data.txt"), b"original-from-home-b").unwrap();
        let src_b = f_b.to_string_lossy().to_string();
        config::set_test_home_override(Some(home_b.clone()));
        add_folder_config(&src_b, false, false).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);

        // Case 1: Old drive is NOT connected (vanished path like Z:\OfflineDrive\OldHome),
        // and customer connects another existing backup folder Home B.
        config::set_test_home_override(Some(env.home().to_path_buf()));
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();
        config::test_os_seam::save(&config::test_os_seam::TestOsState {
            home_path: Some(r"Z:\DisconnectedDrive\OldHome".into()),
            ..Default::default()
        })
        .unwrap();

        init_home(&home_b, &OldBackupTestEnv::connect_opts()).unwrap();
        std::fs::write(f_b.join("data.txt"), b"overwrite-attempt-b").unwrap();
        assert_eq!(sync_all(false).ok_count, 1);
        assert_eq!(
            from_before_windows_entries(&src_b).len(),
            1,
            "old drive disconnected + connecting another backup folder MUST protect its old backups"
        );

        // Case 2: Old home was DELETED on disk, and customer connects another existing folder Home C.
        let home_c = env.root().join("AnotherBackupC");
        std::fs::create_dir_all(home_c.join(".lrgex")).unwrap();
        std::fs::write(home_c.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        std::fs::write(home_c.join("LRGEXRestore.exe"), b"fake-exe").unwrap();
        let f_c = env.sources().join("FolderC");
        std::fs::create_dir_all(&f_c).unwrap();
        std::fs::write(f_c.join("data.txt"), b"original-from-home-c").unwrap();
        let src_c = f_c.to_string_lossy().to_string();
        config::set_test_home_override(Some(home_c.clone()));
        add_folder_config(&src_c, false, false).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);

        // Connect Home A, then DELETE Home A from disk, then connect Home C.
        let doomed_a = env.root().join("DoomedHomeA");
        std::fs::create_dir_all(doomed_a.join(".lrgex")).unwrap();
        std::fs::write(doomed_a.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        std::fs::write(doomed_a.join("LRGEXRestore.exe"), b"fake-exe").unwrap();
        init_home(&doomed_a, &OldBackupTestEnv::connect_opts()).unwrap();
        std::fs::remove_dir_all(&doomed_a).unwrap();

        init_home(&home_c, &OldBackupTestEnv::connect_opts()).unwrap();
        std::fs::write(f_c.join("data.txt"), b"overwrite-attempt-c").unwrap();
        assert_eq!(sync_all(false).ok_count, 1);
        assert_eq!(
            from_before_windows_entries(&src_c).len(),
            1,
            "deleted old home + connecting another backup folder MUST protect its old backups"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_b_update_from_175_then_really_moved_makes_no_entry() {
        let env = OldBackupTestEnv::new("old_bak_b_175_then_move");
        let folder = env.sources().join("UpgradedApp");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), b"v1").unwrap();
        let src = folder.to_string_lossy().to_string();
        add_folder_config(&src, false, false).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);

        // Simulate 1.7.5 state: HomePath already equals env.home(), NO `.lrgex/home-id`, NO `connected-home-id`.
        let home_id_file = env.home().join(".lrgex").join("home-id");
        let _ = std::fs::remove_file(&home_id_file);
        assert!(!home_id_file.exists());

        // First start of 1.8.0 on already-connected 1.7.5 home -> stamps `.lrgex/home-id` WITHOUT creating a list.
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();
        assert!(
            home_id_file.is_file(),
            "first start of 1.8.0 on already-connected 1.7.5 home must stamp .lrgex/home-id"
        );
        assert!(
            !config::old_backups_list_path().exists(),
            "update from 1.7.5 must NOT create an old-backups list"
        );

        // Now REALLY move the backup folder to a new location -> same home-id proves it's a move -> NO list, NO entry!
        let moved_home = env.root().join("ReallyMoved175Home");
        std::fs::rename(env.home(), &moved_home).unwrap();
        config::set_test_home_override(Some(moved_home.clone()));
        init_home(&moved_home, &OldBackupTestEnv::connect_opts()).unwrap();
        assert!(
            !config::old_backups_list_path().exists(),
            "moving an upgraded 1.7.5 home must NOT create an old-backups list"
        );
        std::fs::write(folder.join("a.txt"), b"v2-after-real-move").unwrap();
        assert_eq!(sync_all(false).ok_count, 1);
        assert!(
            from_before_windows_entries(&src).is_empty(),
            "moving own backup folder must NOT create From before this Windows"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_c_restoring_older_version_or_earlier_entry_keeps_live_backup_protected() {
        let mut env = OldBackupTestEnv::new("old_bak_c_older_version");
        let folder = env.sources().join("VersionedApp");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("state.txt"), b"version-1-older").unwrap();
        let src = folder.to_string_lossy().to_string();
        add_folder_config(&src, false, false).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);

        // Make v2 (now live backup has v2, and Versions has normal snapshot v1).
        std::fs::write(folder.join("state.txt"), b"version-2-live-newest").unwrap();
        assert_eq!(sync_all(false).ok_count, 1);
        let old_snap_id = list_versions_for_source(&src)
            .into_iter()
            .find(|v| !v.is_kept())
            .expect("normal v1 snapshot")
            .id;

        // Format Windows 1 -> connect -> restore OLDER normal version v1 (NOT the live backup!).
        env.simulate_fresh_windows("format_c1");
        std::fs::remove_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();

        restore_version_detailed(&src, &old_snap_id).unwrap();
        assert_eq!(std::fs::read(folder.join("state.txt")).unwrap(), b"version-1-older");

        // Now sync: live backup (version-2-live-newest) MUST STILL BE PROTECTED and preserved!
        assert_eq!(sync_all(false).ok_count, 1);
        let kept1 = from_before_windows_entries(&src);
        assert_eq!(
            kept1.len(),
            1,
            "restoring an older normal version must NOT take the key off the list"
        );
        let kept1_files = list_files_in_archive(&archive_in_dir(&kept1[0].path).unwrap());
        assert_eq!(
            kept1_files.get("state.txt").map(|v| v.as_slice()),
            Some(b"version-2-live-newest".as_slice())
        );

        // Format Windows 2 (live backup now has version-1-older; earlier entry has version-2-live-newest).
        // Let's write version-3-live before format 2 so live != earlier entry!
        std::fs::write(folder.join("state.txt"), b"version-3-live").unwrap();
        assert_eq!(sync_all(false).ok_count, 1);

        env.simulate_fresh_windows("format_c2");
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();

        // Restore the EARLIER 'From before this Windows' entry (kept1[0]) -> must NOT clear live v3!
        restore_version_detailed(&src, &kept1[0].id).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);
        let kept2 = from_before_windows_entries(&src);
        assert_eq!(
            kept2.len(),
            2,
            "restoring an earlier From before this Windows entry must NOT unprotect the newer live backup, got {:?}",
            kept2
        );
        let newer_entry = kept2.iter().find(|v| v.id != kept1[0].id).unwrap();
        let newer_files = list_files_in_archive(&archive_in_dir(&newer_entry.path).unwrap());
        assert_eq!(
            newer_files.get("state.txt").map(|v| v.as_slice()),
            Some(b"version-3-live".as_slice())
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_unwritable_or_corrupt_list_does_not_quietly_proceed() {
        let mut env = OldBackupTestEnv::new("old_bak_unwritable");
        let folder = env.sources().join("ProtectedApp");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("gold.txt"), b"golden-old-backup").unwrap();
        let src = folder.to_string_lossy().to_string();
        add_folder_config(&src, false, false).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);

        // Part A: Unwritable PC state path (a regular file occupying pc_state_dir so
        // creating any file inside it fails) -> init_home MUST fail and NOT set HomePath!
        let blocking_file = env.root().join("pc_state_is_a_file");
        std::fs::write(&blocking_file, b"not-a-directory").unwrap();
        health::set_test_pc_state_dir(Some(blocking_file));
        config::test_os_seam::save(&config::test_os_seam::TestOsState::default()).unwrap();

        let init_res = init_home(env.home(), &OldBackupTestEnv::connect_opts());
        assert!(
            init_res.is_err(),
            "init_home must NOT quietly succeed when old-backup list cannot be written"
        );
        assert!(
            config::canonical_home().is_none(),
            "HomePath must NOT be set when old-backup list could not be written"
        );

        // Part B: Corrupt existing list file during sync -> sync MUST fail and MUST NOT
        // overwrite the old backup!
        env.simulate_fresh_windows("corrupt_list");
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();
        let list_files: Vec<PathBuf> = std::fs::read_dir(&env.pc_state)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with("old-backups-"))
                    .unwrap_or(false)
            })
            .collect();
        assert_eq!(list_files.len(), 1, "connect must have written old-backups-*.json");
        std::fs::write(&list_files[0], b"{corrupt json").unwrap();

        std::fs::write(folder.join("gold.txt"), b"attempt-to-overwrite").unwrap();
        let rep = sync_all(false);
        assert_eq!(
            rep.fail_count, 1,
            "sync must refuse to overwrite backup when old-backups list is corrupt"
        );
        let live = list_files_in_archive(&config::backup_file_for(&src));
        assert_eq!(
            live.get("gold.txt").map(|v| v.as_slice()),
            Some(b"golden-old-backup".as_slice()),
            "corrupt list must never allow overwriting the old backup"
        );
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_delete_entry_and_unlink_cleans_list() {
        let mut env = OldBackupTestEnv::new("old_bak_delete_unlink");
        let folder = env.sources().join("DelApp");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("v1.txt"), b"old-v1").unwrap();
        let src = folder.to_string_lossy().to_string();
        add_folder_config(&src, false, false).unwrap();
        assert_eq!(sync_all(false).ok_count, 1);

        // Connect -> verify old-backups-*.json exists -> Unlink cleans it!
        env.simulate_fresh_windows("unlink_check");
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();
        let has_list = || {
            std::fs::read_dir(&env.pc_state)
                .unwrap()
                .flatten()
                .any(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with("old-backups-")
                })
        };
        assert!(has_list(), "connect must create old-backups-*.json");
        health::remove_pc_state_file();
        assert!(!has_list(), "Unlink (remove_pc_state_file) must delete old-backups-*.json");

        // Reconnect, edit, sync -> creates From before this Windows -> delete_before_restore deletes it.
        config::test_os_seam::save(&config::test_os_seam::TestOsState::default()).unwrap();
        init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();
        std::fs::write(folder.join("v1.txt"), b"new-v2").unwrap();
        assert_eq!(sync_all(false).ok_count, 1);
        let kept = from_before_windows_entries(&src);
        assert_eq!(kept.len(), 1);
        delete_before_restore(&src, &kept[0].id).expect("delete From before this Windows");
        assert!(from_before_windows_entries(&src).is_empty());
    }

    #[test]
    #[cfg(windows)]
    fn test_old_backup_random_fuzz_never_loses_old_backup() {
        // Deterministic PRNG — connects, adds/edits/removes files, backs up (normal & forced),
        // restores (live AND older versions), performs MULTIPLE formats per run, simulates
        // crashes at every step (reserved ID only, pre-swap, post-swap), locked swaps, and
        // disconnected old drives.
        // Invariant after EVERY step: every formatted Windows's backup that the customer has
        // neither restored (live) nor deleted is still recoverable identically from either
        // the live backup or a 'From before this Windows' entry, and no crash ever creates
        // a double entry (total entries <= number of formats performed).
        let mut seed: u64 = 0x5EED_2026_1225_0002;
        let mut next_u64 = || -> u64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed
        };

        let mut env = OldBackupTestEnv::new("old_bak_random");
        let folder = env.sources().join("FuzzApp");
        let src = folder.to_string_lossy().to_string();

        for round in 0..25usize {
            let _ = std::fs::remove_dir_all(&folder);
            let _ = std::fs::remove_dir_all(env.home().join("backup"));
            let _ = std::fs::remove_dir_all(env.home().join("_versions"));
            let _ = std::fs::remove_file(config::config_path());
            let _ = std::fs::remove_file(config::config_path().with_file_name("junction-config.json.bak"));
            let _ = std::fs::remove_file(env.home().join(".lrgex").join("home-id"));
            std::fs::create_dir_all(&folder).unwrap();

            // Seed 2..=4 random files as Windows 1 state.
            let n_files = 2 + (next_u64() as usize % 3);
            for i in 0..n_files {
                let name = if i == 0 {
                    format!("sub/w1_{}_{}.txt", round, i)
                } else {
                    format!("w1_{}_{}.dat", round, i)
                };
                let p = folder.join(&name);
                if let Some(par) = p.parent() {
                    std::fs::create_dir_all(par).unwrap();
                }
                std::fs::write(&p, format!("r{}-w1-f{}-{}", round, i, next_u64())).unwrap();
            }

            config::test_os_seam::save(&config::test_os_seam::TestOsState {
                home_path: Some(env.home().to_string_lossy().to_string()),
                ..Default::default()
            })
            .unwrap();
            add_folder_config(&src, false, false).unwrap();
            assert_eq!(sync_all(false).ok_count, 1);

            let mut expected_snapshots: Vec<std::collections::BTreeMap<String, Vec<u8>>> = Vec::new();
            let mut format_count: usize = 0;

            // Helper: simulate formatting to a new Windows (sometimes with old drive missing in registry!)
            let do_format = |env: &mut OldBackupTestEnv,
                             expected_snapshots: &mut Vec<std::collections::BTreeMap<String, Vec<u8>>>,
                             format_count: &mut usize,
                             tag: &str,
                             old_drive_missing: bool,
                             rnd: u64| {
                let live_snap = list_files_in_archive(&config::backup_file_for(&src));
                if !live_snap.is_empty() && !expected_snapshots.contains(&live_snap) {
                    expected_snapshots.push(live_snap);
                }
                *format_count += 1;
                env.simulate_fresh_windows(tag);
                if old_drive_missing {
                    // Simulate old drive disconnected (different vanished path in registry).
                    config::test_os_seam::save(&config::test_os_seam::TestOsState {
                        home_path: Some(r"Z:\MissingOldDrive\OldHome".into()),
                        ..Default::default()
                    })
                    .unwrap();
                }
                std::fs::remove_dir_all(&folder).unwrap();
                std::fs::create_dir_all(&folder).unwrap();
                std::fs::write(folder.join("new_app.ini"), format!("fresh-{}-{}", tag, rnd)).unwrap();
                init_home(env.home(), &OldBackupTestEnv::connect_opts()).unwrap();
            };

            // Format 1
            do_format(
                &mut env,
                &mut expected_snapshots,
                &mut format_count,
                &format!("r{}_f1", round),
                round % 3 == 0,
                next_u64(),
            );

            let steps = 10 + (next_u64() as usize % 6);
            for step in 0..steps {
                let op = next_u64() % 10;
                match op {
                    0 => {
                        let p = folder.join(format!("new_{}_{}.txt", step, next_u64() % 3));
                        std::fs::write(&p, format!("edit-{}-{}-{}", round, step, next_u64())).unwrap();
                    }
                    1 => {
                        let _ = sync_all(false);
                    }
                    2 => {
                        let _ = sync(Some(&src), true);
                    }
                    3 => {
                        // Locked swap failure
                        sync::set_test_rename_timeout_ms(Some(50));
                        let b7z = config::backup_file_for(&src);
                        if b7z.exists() {
                            let _l = lock_file_exclusive(&b7z);
                            let _ = sync_all(false);
                        }
                        sync::set_test_rename_timeout_ms(None);
                    }
                    4 => {
                        // Failed restore (must NOT clear protection)
                        sync::set_test_restore_fault(Some(
                            sync::TestRestoreFault::FailBeforeSwapRenameDest,
                        ));
                        let _ = restore(Some(&src), false);
                        sync::set_test_restore_fault(None);
                    }
                    5 => {
                        // Second (or third) format inside the same round!
                        if format_count < 3 {
                            // Make sure current Windows has at least one backup before formatting again.
                            std::fs::write(
                                folder.join("win_progress.txt"),
                                format!("r{}-f{}-s{}", round, format_count, step),
                            )
                            .unwrap();
                            let _ = sync_all(false);
                            let tag = format!("r{}_f{}", round, format_count + 1);
                            do_format(
                                &mut env,
                                &mut expected_snapshots,
                                &mut format_count,
                                &tag,
                                next_u64() % 2 == 0,
                                next_u64(),
                            );
                        }
                    }
                    6 => {
                        // Simulate realistic mid-step crashes:
                        // (a) If key is currently protected (pending), simulate crash right AFTER
                        //     reserving an entry ID in the list and BEFORE creating the dir.
                        // (b) If key was just cleared (not protected), simulate crash right AFTER
                        //     creating the newest entry + swap and BEFORE removing the key from list.
                        let key = config::pair_key(&src);
                        if config::is_old_backup_protected(&key).unwrap_or(false) {
                            let _ = config::reserve_before_this_windows_id(
                                &key,
                                &config::trash_path_for(&src),
                            );
                        } else if let Some(last) = from_before_windows_entries(&src).first() {
                            let _ = std::fs::write(
                                config::old_backups_list_path(),
                                serde_json::json!({ "entries": { key: last.id } }).to_string(),
                            );
                        }
                    }
                    7 => {
                        // Restore an OLDER normal version (must NOT clear live backup protection!)
                        if let Some(old_v) = list_versions_for_source(&src)
                            .into_iter()
                            .find(|v| !v.is_kept())
                        {
                            let _ = restore_version_detailed(&src, &old_v.id);
                        }
                    }
                    8 => {
                        // Complete live restore -> customer explicitly restored the current live backup.
                        if next_u64() % 4 == 0 {
                            let live_snap = list_files_in_archive(&config::backup_file_for(&src));
                            let r = restore(Some(&src), false).unwrap();
                            if r.ok_count == 1 {
                                expected_snapshots.retain(|s| s != &live_snap);
                            }
                        }
                    }
                    _ => {
                        // Customer explicitly deletes one From before this Windows entry.
                        if next_u64() % 5 == 0 {
                            let kept = from_before_windows_entries(&src);
                            if let Some(first) = kept.first() {
                                let del_snap = archive_in_dir(&first.path)
                                    .map(|a| list_files_in_archive(&a))
                                    .unwrap_or_default();
                                delete_before_restore(&src, &first.id).unwrap();
                                expected_snapshots.retain(|s| s != &del_snap);
                            }
                        }
                    }
                }

                // INVARIANT CHECK AFTER EVERY STEP:
                let kept = from_before_windows_entries(&src);
                assert!(
                    kept.len() <= format_count,
                    "round {} step {}: double entry created! kept={} > formats={}",
                    round,
                    step,
                    kept.len(),
                    format_count
                );

                let live_snap = list_files_in_archive(&config::backup_file_for(&src));
                let kept_snaps: Vec<_> = kept
                    .iter()
                    .filter_map(|k| archive_in_dir(&k.path).map(|a| list_files_in_archive(&a)))
                    .collect();

                for (idx, exp) in expected_snapshots.iter().enumerate() {
                    let found = live_snap == *exp || kept_snaps.iter().any(|ks| ks == exp);
                    assert!(
                        found,
                        "round {} step {}: expected snapshot #{} LOST! formats={} kept={:?}",
                        round,
                        step,
                        idx,
                        format_count,
                        kept
                    );
                }
            }
        }
    }

    #[test]
    #[cfg(windows)]
    fn test_hole_e_window_connect_already_connected_never_fails_on_locked_or_unwritable_id() {
        let env = OldBackupTestEnv::new("hole_e_window_start");
        // Stamp initial home-id once on this already-connected home.
        config::connect_home(env.home(), None).unwrap();

        // 1. `.lrgex\home-id` locked exclusively -> window start (`connect_home`) MUST still return Ok(())!
        {
            let _lock = lock_file_exclusive(&config::home_id_path(env.home()));
            assert!(
                config::connect_home(env.home(), None).is_ok(),
                "window start must not fail when .lrgex\\home-id is locked"
            );
        }

        // 2. `.lrgex\home-id` cannot be read/created (directory in its place) -> MUST still return Ok(())!
        let hid = config::home_id_path(env.home());
        std::fs::remove_file(&hid).unwrap();
        std::fs::create_dir(&hid).unwrap();
        assert!(
            config::connect_home(env.home(), None).is_ok(),
            "window start must not fail when .lrgex\\home-id cannot be created"
        );
        std::fs::remove_dir(&hid).unwrap();

        // 3. Local state folder unwritable + fail_registry (HomePath already right, must not rewrite) -> Ok(())!
        let blocked = env.root().join("blocked_pc_state");
        std::fs::write(&blocked, b"not-a-dir").unwrap();
        health::set_test_pc_state_dir(Some(blocked));
        config::test_os_seam::save(&config::test_os_seam::TestOsState {
            home_path: Some(env.home().to_string_lossy().to_string()),
            fail_registry: true,
            ..Default::default()
        })
        .unwrap();
        assert!(
            config::connect_home(env.home(), None).is_ok(),
            "window start must not fail when local state is unwritable or rewrite HomePath"
        );
    }

    #[test]
    fn test_saved_entry_wording_single_plural_and_both_kinds() {
        // 1. Short date formatting: omit current year, include year when different
        assert_eq!(format_short_date("2026-12-25 23:40:12", 2026), "25 Dec 23:40");
        assert_eq!(format_short_date("2026-01-05 08:05:00", 2026), "5 Jan 08:05");
        assert_eq!(format_short_date("2025-12-20 18:05:59", 2026), "20 Dec 2025 18:05");
        assert_eq!(format_short_date("unparseable", 2026), "unparseable");

        // 2. Versions button hint (also reused in `lr list`): none, 1 file, several files, old Windows, both kinds
        assert_eq!(format_kept_hint(sync::KeptSummary::default()), "");
        assert_eq!(
            format_kept_hint(sync::KeptSummary {
                before_restore_count: 1,
                before_restore_files: 1,
                from_before_windows_count: 0,
                from_before_windows_files: 0,
            }),
            "1 file that was here before the restore"
        );
        assert_eq!(
            format_kept_hint(sync::KeptSummary {
                before_restore_count: 2,
                before_restore_files: 4,
                from_before_windows_count: 0,
                from_before_windows_files: 0,
            }),
            "4 files that were here before the restore"
        );
        assert_eq!(
            format_kept_hint(sync::KeptSummary {
                before_restore_count: 0,
                before_restore_files: 0,
                from_before_windows_count: 1,
                from_before_windows_files: 25,
            }),
            "Backup from your old Windows"
        );
        assert_eq!(
            format_kept_hint(sync::KeptSummary {
                before_restore_count: 1,
                before_restore_files: 1,
                from_before_windows_count: 1,
                from_before_windows_files: 25,
            }),
            "Backup from your old Windows · 1 file from before the restore"
        );
        assert_eq!(
            format_kept_hint(sync::KeptSummary {
                before_restore_count: 2,
                before_restore_files: 4,
                from_before_windows_count: 1,
                from_before_windows_files: 25,
            }),
            "Backup from your old Windows · 4 files from before the restore"
        );

        // 3. Entry labels in Versions window & `lr versions`
        assert_eq!(
            format_kept_version_display(false, Some(1), "2026-12-25 23:40:00", 2026),
            "1 file from before the restore, 25 Dec 23:40"
        );
        assert_eq!(
            format_kept_version_display(false, Some(4), "2026-12-25 23:40:00", 2026),
            "4 files from before the restore, 25 Dec 23:40"
        );
        assert_eq!(
            format_kept_version_display(false, Some(4), "2025-12-25 23:40:00", 2026),
            "4 files from before the restore, 25 Dec 2025 23:40"
        );
        assert_eq!(
            format_kept_version_display(true, Some(25), "2026-12-20 18:05:00", 2026),
            "Backup from your old Windows, 20 Dec 18:05"
        );
        assert_eq!(
            format_kept_version_display(true, None, "2024-12-20 18:05:00", 2026),
            "Backup from your old Windows, 20 Dec 2024 18:05"
        );

        // 4. Message after a restore
        assert_eq!(
            format_kept_after_restore(1),
            "1 file that was here before the restore is saved in Versions."
        );
        assert_eq!(
            format_kept_after_restore(4),
            "4 files that were here before the restore are saved in Versions."
        );

        // 5. Question before deleting
        let br1 = VersionInfo {
            id: "before_restore_20261225_234000".into(),
            display: "1 file from before the restore, 25 Dec 23:40".into(),
            path: PathBuf::new(),
            size_bytes: 0,
            is_before_restore: true,
            kind: Some("before_restore".into()),
            file_count: Some(1),
        };
        let br4 = VersionInfo {
            file_count: Some(4),
            ..br1.clone()
        };
        let btw = VersionInfo {
            id: "before_this_windows_20261220_180500".into(),
            display: "Backup from your old Windows, 20 Dec 18:05".into(),
            path: PathBuf::new(),
            size_bytes: 0,
            is_before_restore: false,
            kind: Some("before_this_windows".into()),
            file_count: Some(25),
        };
        assert_eq!(
            format_delete_kept_question(&br1),
            "Delete this file from before the restore for good?"
        );
        assert_eq!(
            format_delete_kept_question(&br4),
            "Delete these 4 files from before the restore for good?"
        );
        assert_eq!(
            format_delete_kept_question(&btw),
            "Delete this backup from your old Windows for good?"
        );
    }

    #[cfg(windows)]
    #[test]
    fn test_restore_names_the_program_that_has_the_folder_open() {
        let th = TempHome::new("restore_open_folder");
        let src = th.sources.join("OpenApp");
        let inside = src.join("sub");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::write(inside.join("a.txt"), b"backup").unwrap();
        let src_str = src.to_string_lossy().to_string();
        assert!(add_folder(&src_str, true, false, true).unwrap().sync_ok);
        std::fs::write(inside.join("a.txt"), b"changed").unwrap();
        std::fs::write(src.join("new.txt"), b"new").unwrap();

        // A program that works in the folder keeps it open, like a terminal or a file manager.
        struct KillOnDrop(std::process::Child);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        use std::os::windows::process::CommandExt;
        let program = KillOnDrop(
            std::process::Command::new("ping")
                .args(["-n", "120", "127.0.0.1"])
                .current_dir(&inside)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(0x08000000u32)
                .spawn()
                .unwrap(),
        );
        let blocked = sync::restore_pair_from_cloud_detailed(&src_str);
        drop(program);

        assert!(!blocked.ok);
        assert_eq!(
            blocked.message.to_lowercase(),
            "this folder is open in ping. close it and restore again. nothing was changed."
        );
        assert_eq!(std::fs::read(inside.join("a.txt")).unwrap(), b"changed");
        assert_eq!(std::fs::read(src.join("new.txt")).unwrap(), b"new");
        let kept = sync::kept_summary(&config::trash_path_for(&src_str));
        assert_eq!(kept.before_restore_count, 0, "a refused restore must leave nothing in Versions");
        assert_eq!(std::fs::read_dir(&th.sources).unwrap().count(), 1, "no temporary folder may stay");

        // The program is closed: the same restore works.
        let done = sync::restore_pair_from_cloud_detailed(&src_str);
        assert!(done.ok, "{}", done.message);
        assert_eq!(std::fs::read(inside.join("a.txt")).unwrap(), b"backup");
        assert_eq!(std::fs::read(src.join("new.txt")).unwrap(), b"new");
    }

    fn make_pseudo_random_bytes(seed: u64, len: usize) -> Vec<u8> {
        let mut s = seed;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            out.push((s >> 33) as u8);
        }
        out
    }

    fn snapshot_tree_bytes(root: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        let mut map = std::collections::BTreeMap::new();
        if !root.exists() {
            return map;
        }
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.is_file() {
                    let rel = p
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    map.insert(rel, std::fs::read(&p).unwrap());
                }
            }
        }
        map
    }

    fn flip_bytes_in_file(path: &Path, offset: usize, count: usize) {
        let mut data = std::fs::read(path).unwrap();
        assert!(
            offset + count <= data.len(),
            "flip range {}..{} out of bounds for {} bytes",
            offset,
            offset + count,
            data.len()
        );
        for b in &mut data[offset..offset + count] {
            *b ^= 0xFF;
        }
        std::fs::write(path, data).unwrap();
    }

    fn count_temp_restore_dirs(parent: &Path) -> usize {
        std::fs::read_dir(parent)
            .ok()
            .map(|rd| {
                rd.flatten()
                    .filter(|e| {
                        e.file_name()
                            .to_string_lossy()
                            .starts_with(".lrgex_restore_")
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    #[test]
    fn test_damaged_backup_rejected_for_all_damage_positions_and_restore_kinds() {
        let th = TempHome::new("damaged_backup_all_kinds");

        // --- A. 300,000 random bytes, 40 bytes flipped in the middle (exact CLI repro) ---
        // Also tests: no older version -> omits "Try an older version.",
        // with older version -> includes "Try an older version.",
        // first file / last file / last 4 bytes (checksum), restore --all, no FAT32 retry,
        // and Preview (verify_archive_readable + extract_archive_for_preview).
        let src_a = th.sources.join("FolderA");
        std::fs::create_dir_all(&src_a).unwrap();
        let rand_first = make_pseudo_random_bytes(11, 120_000);
        let rand_mid = make_pseudo_random_bytes(22, 300_000);
        let rand_last = make_pseudo_random_bytes(33, 120_000);
        std::fs::write(src_a.join("01_first.bin"), &rand_first).unwrap();
        std::fs::write(src_a.join("02_middle.bin"), &rand_mid).unwrap();
        std::fs::write(src_a.join("03_last.bin"), &rand_last).unwrap();
        let src_a_str = src_a.to_string_lossy().to_string();
        assert!(add_folder(&src_a_str, true, false, true).unwrap().sync_ok);

        let arch_a = config::backup_file_for(&src_a_str);
        let orig_arch_a = std::fs::read(&arch_a).unwrap();
        let versions_a = config::trash_path_for(&src_a_str);

        // Local customer edit that must survive byte-for-byte on every refused restore.
        std::fs::write(src_a.join("01_first.bin"), b"pc-untouched-first").unwrap();
        std::fs::write(src_a.join("pc_only.txt"), b"pc-only-file").unwrap();
        let folder_before = snapshot_tree_bytes(&src_a);
        let versions_before = snapshot_tree_bytes(&versions_a);

        // Check all 4 damage positions without any older version:
        let arch_len = orig_arch_a.len();
        let positions: [(&str, usize, usize); 4] = [
            ("first_file", 1024, 40),
            ("middle_random", arch_len / 2, 40),
            ("last_file", arch_len.saturating_sub(20_000), 40),
            ("last_4_bytes_checksum", arch_len - 4, 4),
        ];

        for (label, off, cnt) in positions {
            std::fs::write(&arch_a, &orig_arch_a).unwrap();
            flip_bytes_in_file(&arch_a, off, cnt);
            let _ = std::fs::write(synclog::log_path(), "");

            let rep = restore(Some(&src_a_str), false).expect("restore call");
            assert_eq!(rep.ok_count, 0, "[{}] damaged archive must not succeed", label);
            assert_eq!(rep.fail_count, 1, "[{}] damaged archive must count as failure", label);
            assert_eq!(
                rep.results[0].message,
                "This backup is damaged. Nothing was changed.",
                "[{}] message without older version",
                label
            );
            assert_eq!(
                snapshot_tree_bytes(&src_a),
                folder_before,
                "[{}] customer folder must be byte-for-byte untouched",
                label
            );
            assert_eq!(
                snapshot_tree_bytes(&versions_a),
                versions_before,
                "[{}] nothing may be added to Versions",
                label
            );
            assert_eq!(
                count_temp_restore_dirs(&th.sources),
                0,
                "[{}] no temp restore folder may remain",
                label
            );
            let log = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
            assert!(
                log.contains("DAMAGED ARCHIVE"),
                "[{}] technical reason must be logged: {}",
                label,
                log
            );
            assert!(
                !log.contains("retry without metadata"),
                "[{}] FAT32 retry must NOT run on a damaged archive: {}",
                label,
                log
            );
        }

        // --- B. With an older version: message includes "Try an older version." + restore --all ---
        std::fs::write(&arch_a, &orig_arch_a).unwrap();
        let snap_v1 = versions_a.join("20260101_120000");
        std::fs::create_dir_all(&snap_v1).unwrap();
        let snap_v1_arch = snap_v1.join(arch_a.file_name().unwrap());
        std::fs::write(&snap_v1_arch, &orig_arch_a).unwrap();

        // Add a healthy second folder for restore --all
        let src_b = th.sources.join("FolderB");
        std::fs::create_dir_all(&src_b).unwrap();
        std::fs::write(src_b.join("ok.txt"), b"healthy-backup").unwrap();
        let src_b_str = src_b.to_string_lossy().to_string();
        assert!(add_folder(&src_b_str, true, false, true).unwrap().sync_ok);
        std::fs::write(src_b.join("ok.txt"), b"dirty-b").unwrap();

        flip_bytes_in_file(&arch_a, arch_len / 2, 40);
        let versions_with_v1 = snapshot_tree_bytes(&versions_a);

        let all_rep = restore(None, true).expect("restore --all");
        assert_eq!(all_rep.ok_count, 1, "healthy FolderB must still restore in --all");
        assert_eq!(all_rep.fail_count, 1, "damaged FolderA must fail in --all");
        let a_res = all_rep.results.iter().find(|r| r.name == "FolderA").unwrap();
        assert!(!a_res.ok);
        assert_eq!(
            a_res.message,
            "This backup is damaged. Nothing was changed. Try an older version."
        );
        assert_eq!(std::fs::read(src_b.join("ok.txt")).unwrap(), b"healthy-backup");
        assert_eq!(snapshot_tree_bytes(&src_a), folder_before);
        assert_eq!(snapshot_tree_bytes(&versions_a), versions_with_v1);
        assert_eq!(count_temp_restore_dirs(&th.sources), 0);

        // --- C. Damaged older version, Preview (both archiver verify & Explorer extract) ---
        flip_bytes_in_file(&snap_v1_arch, arch_len / 2, 40);
        let verr = restore_version(&src_a_str, "20260101_120000")
            .expect_err("damaged older version must be refused");
        // No OTHER version besides 20260101_120000 -> omits "Try an older version."
        assert_eq!(verr, "This backup is damaged. Nothing was changed.");
        assert_eq!(snapshot_tree_bytes(&src_a), folder_before);

        assert!(
            sync::verify_archive_readable(&snap_v1_arch).is_err(),
            "Preview archiver check must reject damaged version"
        );
        let preview_dir = th.sources.join("preview_tmp");
        let perr = sync::extract_archive_for_preview(&snap_v1_arch, &preview_dir, &src_a_str, &snap_v1)
            .expect_err("Preview Explorer extract must reject damaged version");
        assert_eq!(perr, "This backup is damaged. Nothing was changed.");
        assert!(!preview_dir.exists(), "Preview must not leave a temp folder behind");

        // --- D. Damaged "Before restore" saved entry (proves save_before_restore writes checksum!) ---
        std::fs::write(&arch_a, &orig_arch_a).unwrap();
        // Put 300 KB random file in src_a so restoring FolderA saves it to "Before restore"
        let br_rand = make_pseudo_random_bytes(99, 300_000);
        std::fs::write(src_a.join("02_middle.bin"), &br_rand).unwrap();
        let ok_rep = restore(Some(&src_a_str), false).expect("restore creates Before restore");
        assert_eq!(ok_rep.ok_count, 1);
        let br_id = ok_rep.results[0]
            .before_restore_id
            .clone()
            .expect("Before restore entry must be created");
        let br_dir = versions_a.join(&br_id);
        let br_arch = std::fs::read_dir(&br_dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().and_then(|x| x.to_str()) == Some("zst"))
            .expect("Before restore .tar.zst");
        let br_len = std::fs::metadata(&br_arch).unwrap().len() as usize;
        flip_bytes_in_file(&br_arch, br_len / 2, 40);

        let before_br_restore = snapshot_tree_bytes(&src_a);
        let br_err = restore_version(&src_a_str, &br_id)
            .expect_err("damaged Before restore archive must be caught by its zstd checksum");
        // Another version (20260101_120000) exists -> includes "Try an older version."
        assert_eq!(
            br_err,
            "This backup is damaged. Nothing was changed. Try an older version."
        );
        assert_eq!(snapshot_tree_bytes(&src_a), before_br_restore);

        // --- E. Damaged "From before this Windows" backup ---
        let btw_dir = versions_a.join("before_this_windows_20260102_120000");
        std::fs::create_dir_all(&btw_dir).unwrap();
        let btw_arch = btw_dir.join(arch_a.file_name().unwrap());
        std::fs::write(&btw_arch, &orig_arch_a).unwrap();
        flip_bytes_in_file(&btw_arch, arch_len / 2, 40);
        let btw_err = restore_version(&src_a_str, "before_this_windows_20260102_120000")
            .expect_err("damaged From before this Windows archive must be refused");
        assert_eq!(
            btw_err,
            "This backup is damaged. Nothing was changed. Try an older version."
        );
        assert_eq!(snapshot_tree_bytes(&src_a), before_br_restore);

        // --- F. Auto-restore with damaged backup: never creates folder & next sync keeps good version ---
        let src_c = th.sources.join("FolderAuto");
        std::fs::create_dir_all(&src_c).unwrap();
        std::fs::write(src_c.join("data.bin"), make_pseudo_random_bytes(77, 300_000)).unwrap();
        let src_c_str = src_c.to_string_lossy().to_string();
        assert!(add_folder(&src_c_str, true, false, true).unwrap().sync_ok);
        let arch_c = config::backup_file_for(&src_c_str);
        let good_c = std::fs::read(&arch_c).unwrap();
        // Save a real good older version in _versions for FolderAuto
        let good_vdir = config::trash_path_for(&src_c_str).join("20260103_120000");
        std::fs::create_dir_all(&good_vdir).unwrap();
        std::fs::write(good_vdir.join(arch_c.file_name().unwrap()), &good_c).unwrap();
        let good_versions_c = snapshot_tree_bytes(&config::trash_path_for(&src_c_str));

        // Corrupt live backup and delete source folder (simulating format / missing folder)
        flip_bytes_in_file(&arch_c, good_c.len() / 2, 40);
        std::fs::remove_dir_all(&src_c).unwrap();

        assert_eq!(try_run_auto_restore().unwrap(), 0, "auto-restore must refuse damaged backup");
        assert!(!src_c.exists(), "auto-restore must NOT create an empty or half folder");
        assert_eq!(count_temp_restore_dirs(&th.sources), 0);

        // Next sync cycle must also refuse and MUST NOT overwrite the good older version!
        let srep = sync_all(false);
        let c_res = srep.results.iter().find(|r| r.name == "FolderAuto").unwrap();
        assert_eq!(c_res.outcome, "failed");
        assert!(!src_c.exists(), "sync auto-restore must NOT create an empty or half folder");
        assert_eq!(
            snapshot_tree_bytes(&config::trash_path_for(&src_c_str)),
            good_versions_c,
            "next backup must never overwrite good older versions"
        );

        // --- G. Old archive written WITHOUT a zstd checksum still restores cleanly ---
        let src_legacy = th.sources.join("LegacyNoChecksum");
        std::fs::create_dir_all(&src_legacy).unwrap();
        std::fs::write(src_legacy.join("old.txt"), b"pre-checksum-content").unwrap();
        let src_legacy_str = src_legacy.to_string_lossy().to_string();
        assert!(add_folder(&src_legacy_str, true, false, false).unwrap().sync_ok);
        let legacy_arch = config::backup_file_for(&src_legacy_str);
        std::fs::create_dir_all(legacy_arch.parent().unwrap()).unwrap();
        {
            let f = std::fs::File::create(&legacy_arch).unwrap();
            let mut enc = zstd::Encoder::new(f, 1).unwrap();
            enc.include_checksum(false).unwrap();
            let mut b = tar::Builder::new(enc);
            let data = b"pre-checksum-content";
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Regular);
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_mtime(1_700_000_000);
            h.set_cksum();
            b.append_data(&mut h, "old.txt", &data[..]).unwrap();
            b.finish().unwrap();
            let enc = b.into_inner().unwrap();
            enc.finish().unwrap();
        }
        std::fs::remove_dir_all(&src_legacy).unwrap();
        let leg_rep = restore(Some(&src_legacy_str), false).expect("legacy restore");
        assert_eq!(leg_rep.ok_count, 1, "archive without checksum must still restore");
        assert_eq!(
            std::fs::read(src_legacy.join("old.txt")).unwrap(),
            b"pre-checksum-content"
        );
    }

    #[cfg(windows)]
    #[test]
    fn test_sqlite_shm_skip_is_not_a_problem_while_orphan_shm_and_wal_stay_problems() {
        use std::os::windows::fs::OpenOptionsExt;

        let th = TempHome::new("sqlite_shm_false_alarm");

        // 1. Locked `kanban.db-shm` beside `kanban.db`: NOT incomplete, bar stays GREEN,
        //    log still says skipped, and when unlocked it IS backed up.
        let src_ok = th.sources.join("Hermes");
        let sub = src_ok.join("hermes");
        std::fs::create_dir_all(&sub).unwrap();
        let db_path = sub.join("kanban.db");
        let shm_path = sub.join("kanban.db-shm");
        std::fs::write(&db_path, b"sqlite-main-db-data").unwrap();
        std::fs::write(&shm_path, vec![0xABu8; 32 * 1024]).unwrap();
        let src_ok_str = src_ok.to_string_lossy().to_string();
        assert!(add_folder(&src_ok_str, true, false, false).unwrap().sync_ok);

        // Lock kanban.db-shm exclusively (non-empty) and back up
        let lock_shm = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&shm_path)
            .unwrap();
        let _ = std::fs::write(synclog::log_path(), "");
        let res = sync_one(&src_ok_str, true).expect("sync_one with locked -shm");
        assert_eq!(res.outcome, "ok");
        assert!(!res.incomplete, "locked -shm beside its db must NOT mark backup incomplete");
        assert!(
            !res.message.contains("not completely"),
            "unexpected incomplete message: {}",
            res.message
        );
        let log = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(
            log.contains("[SKIP]") && log.contains("kanban.db-shm"),
            "sync.log must still record that kanban.db-shm was skipped: {}",
            log
        );
        let ev = health::get_health_detailed();
        assert!(
            ev.pending_problems.is_empty() && ev.overdue_problems.is_empty(),
            "locked -shm beside db must NOT trigger a health problem: {:?}",
            ev.pending_problems
        );

        // Unchanged second pass while still locked must also stay clean (no false alarm)
        let rep2 = sync_all(false);
        assert_eq!(rep2.fail_count, 0);
        assert!(!rep2.results[0].incomplete);
        let ev2 = health::get_health_detailed();
        assert!(ev2.pending_problems.is_empty() && ev2.overdue_problems.is_empty());

        // Unlock kanban.db-shm -> next sync backs it up cleanly
        drop(lock_shm);
        let rep3 = sync_all(false);
        assert_eq!(rep3.ok_count, 1);
        let arch_ok = config::backup_file_for(&src_ok_str);
        let f = std::fs::File::open(&arch_ok).unwrap();
        let dec = zstd::Decoder::new(f).unwrap();
        let mut tar = tar::Archive::new(dec);
        let names: Vec<String> = tar
            .entries()
            .unwrap()
            .flatten()
            .filter_map(|e| e.path().ok().map(|p| p.to_string_lossy().replace('\\', "/")))
            .collect();
        assert!(
            names.iter().any(|n| n.ends_with("kanban.db-shm")),
            "unlocked kanban.db-shm must be backed up, got {:?}",
            names
        );

        // 2. Orphan `orphan.db-shm` WITHOUT `orphan.db` beside it -> STILL a problem!
        let src_orphan = th.sources.join("OrphanShm");
        std::fs::create_dir_all(&src_orphan).unwrap();
        let orphan_shm = src_orphan.join("orphan.db-shm");
        std::fs::write(&orphan_shm, vec![0xCDu8; 4096]).unwrap();
        let src_orphan_str = src_orphan.to_string_lossy().to_string();
        assert!(add_folder(&src_orphan_str, true, false, false).unwrap().sync_ok);
        let lock_orphan = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&orphan_shm)
            .unwrap();
        let or_res = sync_one(&src_orphan_str, true).expect("sync_one orphan -shm");
        drop(lock_orphan);
        assert!(or_res.incomplete, "orphan -shm without companion file MUST still be a problem");
        assert!(or_res.message.contains("not completely"));

        // 3. Locked non-empty `kanban.db-wal` beside `kanban.db` -> STILL a problem!
        let src_wal = th.sources.join("LockedWal");
        std::fs::create_dir_all(&src_wal).unwrap();
        std::fs::write(src_wal.join("kanban.db"), b"sqlite-main-db").unwrap();
        let wal_path = src_wal.join("kanban.db-wal");
        std::fs::write(&wal_path, vec![0xEFu8; 8192]).unwrap();
        let src_wal_str = src_wal.to_string_lossy().to_string();
        assert!(add_folder(&src_wal_str, true, false, false).unwrap().sync_ok);
        let lock_wal = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&wal_path)
            .unwrap();
        let wal_res = sync_one(&src_wal_str, true).expect("sync_one locked -wal");
        drop(lock_wal);
        assert!(wal_res.incomplete, "locked non-empty -wal MUST still be a problem");
        assert!(wal_res.message.contains("not completely"));

        // 4. Real SQLite database in WAL mode held open by a live process:
        //    verify `is_sqlite_shm_with_db` + real backup sees no false alarm from `-shm`.
        let src_real = th.sources.join("RealSqlite");
        std::fs::create_dir_all(&src_real).unwrap();
        let real_db = src_real.join("live.db");
        let real_shm = src_real.join("live.db-shm");
        let ready_file = src_real.join("ready.flag");
        let py_script = format!(
            "import sqlite3, time; \
             c = sqlite3.connect(r'{}'); \
             c.execute('PRAGMA journal_mode=WAL'); \
             c.execute('CREATE TABLE IF NOT EXISTS items(x TEXT)'); \
             c.execute(\"INSERT INTO items VALUES ('hello')\"); \
             c.commit(); \
             cur = c.execute('SELECT * FROM items'); \
             cur.fetchone(); \
             open(r'{}', 'w').write('ok'); \
             time.sleep(30)",
            real_db.display(),
            ready_file.display()
        );
        struct KillOnDrop(std::process::Child);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        use std::os::windows::process::CommandExt;
        let child = KillOnDrop(
            std::process::Command::new("python")
                .args(["-c", &py_script])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(0x08000000u32)
                .spawn()
                .expect("python with sqlite3 must be available"),
        );
        let start = std::time::Instant::now();
        while !ready_file.exists() && start.elapsed().as_secs() < 15 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(ready_file.exists(), "python sqlite3 helper did not create WAL database");
        assert!(real_db.exists() && real_shm.exists(), "real SQLite WAL must create live.db and live.db-shm");
        assert!(
            sync::is_sqlite_shm_with_db(&real_shm),
            "real SQLite live.db-shm must be recognized beside live.db"
        );
        let src_real_str = src_real.to_string_lossy().to_string();
        assert!(add_folder(&src_real_str, true, false, false).unwrap().sync_ok);
        let real_res = sync_one(&src_real_str, true).expect("sync_one real live SQLite");
        drop(child);
        assert_eq!(real_res.outcome, "ok");
        assert!(
            !real_res.incomplete,
            "real live SQLite database with -shm must not report incomplete: {}",
            real_res.message
        );
    }

    #[cfg(windows)]
    #[test]
    fn test_unreadable_locked_archive_says_could_not_be_read_never_damaged() {
        use std::os::windows::fs::OpenOptionsExt;

        let expected = "This backup could not be read. Nothing was changed. Check your internet or the drive and try again.";
        let th = TempHome::new("unreadable_locked_archive");

        let src_a = th.sources.join("LockedArch");
        std::fs::create_dir_all(&src_a).unwrap();
        std::fs::write(src_a.join("payload.bin"), make_pseudo_random_bytes(501, 300_000)).unwrap();
        let src_a_str = src_a.to_string_lossy().to_string();
        assert!(add_folder(&src_a_str, true, false, true).unwrap().sync_ok);

        // Healthy second folder for restore --all
        let src_b = th.sources.join("HealthyArch");
        std::fs::create_dir_all(&src_b).unwrap();
        std::fs::write(src_b.join("ok.txt"), b"healthy-v1").unwrap();
        let src_b_str = src_b.to_string_lossy().to_string();
        assert!(add_folder(&src_b_str, true, false, true).unwrap().sync_ok);

        let arch_a = config::backup_file_for(&src_a_str);
        let versions_a = config::trash_path_for(&src_a_str);
        let snap_v1 = versions_a.join("20260110_120000");
        std::fs::create_dir_all(&snap_v1).unwrap();
        let snap_v1_arch = snap_v1.join(arch_a.file_name().unwrap());
        std::fs::copy(&arch_a, &snap_v1_arch).unwrap();

        std::fs::write(src_a.join("payload.bin"), b"customer-local-edit").unwrap();
        let folder_before = snapshot_tree_bytes(&src_a);
        let versions_before = snapshot_tree_bytes(&versions_a);

        // Lock live archive exclusively with share_mode(0)
        let lock_live = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&arch_a)
            .unwrap();

        // 1. Direct restore (window / lr restore)
        let _ = std::fs::write(synclog::log_path(), "");
        let rep = restore(Some(&src_a_str), false).expect("restore call");
        assert!(rep.aborted || rep.fail_count == 1);
        let msg = if rep.aborted {
            &rep.precheck_skipped[0].reason
        } else {
            &rep.results[0].message
        };
        assert_eq!(msg, expected, "locked live restore must say could not be read");
        assert_eq!(snapshot_tree_bytes(&src_a), folder_before);
        assert_eq!(snapshot_tree_bytes(&versions_a), versions_before);
        assert_eq!(count_temp_restore_dirs(&th.sources), 0);
        let log = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(log.contains("[DECOMPRESS] CANNOT READ"), "log must have CANNOT READ: {log}");
        assert!(!log.contains("DAMAGED ARCHIVE"), "log must NOT say DAMAGED ARCHIVE: {log}");
        assert!(!log.contains("retry without metadata"), "must not retry without metadata: {log}");

        // 2. restore --all
        std::fs::write(src_b.join("ok.txt"), b"dirty").unwrap();
        let _ = std::fs::write(synclog::log_path(), "");
        let all_rep = restore(None, true).expect("restore --all");
        assert_eq!(all_rep.ok_count, 1, "healthy folder still restores");
        let a_msg = all_rep
            .precheck_skipped
            .iter()
            .find(|s| s.name == "LockedArch")
            .map(|s| s.reason.as_str())
            .or_else(|| {
                all_rep
                    .results
                    .iter()
                    .find(|r| r.name == "LockedArch")
                    .map(|r| r.message.as_str())
            })
            .unwrap();
        assert_eq!(a_msg, expected, "restore --all must say could not be read");
        assert_eq!(snapshot_tree_bytes(&src_a), folder_before);
        assert_eq!(snapshot_tree_bytes(&versions_a), versions_before);
        assert_eq!(count_temp_restore_dirs(&th.sources), 0);

        // 3. Auto-restore (source missing while live archive locked)
        let src_c = th.sources.join("LockedAuto");
        std::fs::create_dir_all(&src_c).unwrap();
        std::fs::write(src_c.join("a.bin"), make_pseudo_random_bytes(502, 100_000)).unwrap();
        let src_c_str = src_c.to_string_lossy().to_string();
        assert!(add_folder(&src_c_str, true, false, true).unwrap().sync_ok);
        let arch_c = config::backup_file_for(&src_c_str);
        std::fs::remove_dir_all(&src_c).unwrap();
        let lock_c = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&arch_c)
            .unwrap();
        let _ = std::fs::write(synclog::log_path(), "");
        assert_eq!(try_run_auto_restore().unwrap(), 0);
        assert!(!src_c.exists(), "auto-restore must not create folder");
        let log_auto = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(log_auto.contains("[DECOMPRESS] CANNOT READ"), "auto log: {log_auto}");
        assert!(log_auto.contains(expected), "auto log must carry readable message: {log_auto}");
        assert!(!log_auto.contains("DAMAGED ARCHIVE"), "auto log must not say DAMAGED: {log_auto}");
        drop(lock_c);
        drop(lock_live);

        // 4. Older version restore + Preview (Explorer fallback) when version archive is locked
        let lock_ver = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&snap_v1_arch)
            .unwrap();
        let _ = std::fs::write(synclog::log_path(), "");
        let verr = restore_version(&src_a_str, "20260110_120000").expect_err("locked version must fail");
        assert_eq!(verr, expected, "older version restore must say could not be read");
        assert_eq!(snapshot_tree_bytes(&src_a), folder_before);
        assert_eq!(count_temp_restore_dirs(&th.sources), 0);
        let log_v = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(log_v.contains("[DECOMPRESS] CANNOT READ"), "ver log: {log_v}");
        assert!(!log_v.contains("DAMAGED ARCHIVE"), "ver log: {log_v}");

        let preview_dir = th.sources.join("preview_locked_tmp");
        let _ = std::fs::write(synclog::log_path(), "");
        let perr = sync::extract_archive_for_preview(&snap_v1_arch, &preview_dir, &src_a_str, &snap_v1)
            .expect_err("locked preview extract must fail");
        assert_eq!(perr, expected, "preview extract must say could not be read");
        assert!(!preview_dir.exists(), "preview must leave no temp folder");
        let log_p = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(log_p.contains("[DECOMPRESS] CANNOT READ"), "preview log: {log_p}");
        assert!(!log_p.contains("DAMAGED ARCHIVE"), "preview log: {log_p}");

        let _ = std::fs::write(synclog::log_path(), "");
        let verr_arch = sync::verify_archive_for_preview(&snap_v1_arch, &src_a_str, &snap_v1)
            .expect_err("locked archiver preview verify must fail");
        assert_eq!(verr_arch, expected, "archiver preview must say could not be read");
        let log_pa = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(log_pa.contains("[DECOMPRESS] CANNOT READ"), "archiver preview log: {log_pa}");
        assert!(!log_pa.contains("DAMAGED ARCHIVE"), "archiver preview log: {log_pa}");
        drop(lock_ver);
        assert_eq!(snapshot_tree_bytes(&versions_a), versions_before);
    }

    #[cfg(windows)]
    #[test]
    fn test_mid_archive_read_error_says_could_not_be_read_never_damaged() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{LockFile, UnlockFile};

        let expected = "This backup could not be read. Nothing was changed. Check your internet or the drive and try again.";
        let th = TempHome::new("mid_archive_read_error");

        let src = th.sources.join("MidLock");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("big.bin"), make_pseudo_random_bytes(601, 300_000)).unwrap();
        let src_str = src.to_string_lossy().to_string();
        assert!(add_folder(&src_str, true, false, true).unwrap().sync_ok);

        let arch = config::backup_file_for(&src_str);
        let versions = config::trash_path_for(&src_str);
        let snap_v1 = versions.join("20260111_120000");
        std::fs::create_dir_all(&snap_v1).unwrap();
        let snap_v1_arch = snap_v1.join(arch.file_name().unwrap());
        std::fs::copy(&arch, &snap_v1_arch).unwrap();

        std::fs::write(src.join("big.bin"), b"local-untouched-mid").unwrap();
        let folder_before = snapshot_tree_bytes(&src);
        let versions_before = snapshot_tree_bytes(&versions);

        // Lock a byte range right in the MIDDLE of the good live archive (header bytes 0..4 stay readable!)
        let arch_len = std::fs::metadata(&arch).unwrap().len();
        let lock_off = (arch_len / 2) as u32;
        let lock_len = 4096u32;
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE
            .open(&arch)
            .unwrap();
        let handle = holder.as_raw_handle();
        let locked = unsafe { LockFile(handle, lock_off, 0, lock_len, 0) };
        assert_ne!(locked, 0, "LockFile on middle byte range must succeed");

        // pre_check_restore reads bytes 0..4 cleanly, then unpack_fresh hits OS error 33 mid-stream!
        let _ = std::fs::write(synclog::log_path(), "");
        let rep = restore(Some(&src_str), false).expect("restore mid-lock");
        assert_eq!(rep.ok_count, 0);
        assert_eq!(rep.fail_count, 1);
        assert_eq!(rep.results[0].message, expected, "mid-archive OS read error must NOT say damaged");
        assert_eq!(snapshot_tree_bytes(&src), folder_before);
        assert_eq!(snapshot_tree_bytes(&versions), versions_before);
        assert_eq!(count_temp_restore_dirs(&th.sources), 0);
        let log = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(log.contains("[DECOMPRESS] CANNOT READ"), "mid-lock log must have CANNOT READ: {log}");
        assert!(!log.contains("DAMAGED ARCHIVE"), "mid-lock log must NOT say DAMAGED: {log}");
        assert!(!log.contains("retry without metadata"), "mid-lock must NOT retry without metadata: {log}");

        // Preview Explorer fallback on the same mid-locked archive
        let preview_dir = th.sources.join("preview_midlock_tmp");
        let _ = std::fs::write(synclog::log_path(), "");
        let perr = sync::extract_archive_for_preview(&arch, &preview_dir, &src_str, &snap_v1)
            .expect_err("mid-locked preview must fail");
        assert_eq!(perr, expected);
        assert!(!preview_dir.exists());
        let log_p = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(log_p.contains("[DECOMPRESS] CANNOT READ"), "preview mid-lock log: {log_p}");
        assert!(!log_p.contains("DAMAGED ARCHIVE"), "preview mid-lock log: {log_p}");

        let _ = std::fs::write(synclog::log_path(), "");
        let perr_arch = sync::verify_archive_for_preview(&arch, &src_str, &snap_v1)
            .expect_err("mid-locked archiver preview must fail");
        assert_eq!(perr_arch, expected);
        let log_pa = std::fs::read_to_string(synclog::log_path()).unwrap_or_default();
        assert!(log_pa.contains("[DECOMPRESS] CANNOT READ"), "archiver preview mid-lock log: {log_pa}");
        assert!(!log_pa.contains("DAMAGED ARCHIVE"), "archiver preview mid-lock log: {log_pa}");

        unsafe { UnlockFile(handle, lock_off, 0, lock_len, 0) };
        drop(holder);
    }

    #[test]
    fn test_cutoff_empty_and_flipped_archives_still_say_damaged() {
        let th = TempHome::new("cutoff_empty_flipped");
        let src = th.sources.join("DamagedCases");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("data.bin"), make_pseudo_random_bytes(701, 200_000)).unwrap();
        let src_str = src.to_string_lossy().to_string();
        assert!(add_folder(&src_str, true, false, true).unwrap().sync_ok);

        let arch = config::backup_file_for(&src_str);
        let good = std::fs::read(&arch).unwrap();
        let versions = config::trash_path_for(&src_str);
        let snap_v1 = versions.join("20260112_120000");
        std::fs::create_dir_all(&snap_v1).unwrap();
        let snap_v1_arch = snap_v1.join(arch.file_name().unwrap());

        std::fs::write(src.join("data.bin"), b"untouched-local").unwrap();
        let folder_before = snapshot_tree_bytes(&src);

        // 1. Empty (0-byte) archive: live backup AND older version AND preview MUST say damaged!
        std::fs::write(&arch, b"").unwrap();
        let rep_empty = restore(Some(&src_str), false).expect("empty live restore");
        assert!(rep_empty.aborted);
        assert_eq!(
            rep_empty.precheck_skipped[0].reason,
            "This backup is damaged. Nothing was changed. Try an older version."
        );
        std::fs::write(&snap_v1_arch, b"").unwrap();
        let verr_empty = restore_version(&src_str, "20260112_120000")
            .expect_err("0-byte older version MUST be rejected as damaged, not unpacked as empty!");
        assert_eq!(verr_empty, "This backup is damaged. Nothing was changed.");
        let perr_empty = sync::verify_archive_for_preview(&snap_v1_arch, &src_str, &snap_v1)
            .expect_err("0-byte archiver preview MUST be rejected as damaged");
        assert_eq!(perr_empty, "This backup is damaged. Nothing was changed.");
        assert_eq!(snapshot_tree_bytes(&src), folder_before);

        // 2. Cut-off archive (2 bytes and half-truncated) -> damaged
        std::fs::write(&arch, &good[..2]).unwrap();
        let rep_2b = restore(Some(&src_str), false).expect("2-byte restore");
        assert!(rep_2b.aborted);
        assert_eq!(
            rep_2b.precheck_skipped[0].reason,
            "This backup is damaged. Nothing was changed. Try an older version."
        );

        std::fs::write(&arch, &good[..good.len() / 2]).unwrap();
        let rep_half = restore(Some(&src_str), false).expect("half-truncated restore");
        assert_eq!(rep_half.fail_count, 1);
        assert_eq!(
            rep_half.results[0].message,
            "This backup is damaged. Nothing was changed. Try an older version."
        );

        // 3. Flipped bytes in the middle -> damaged
        std::fs::write(&arch, &good).unwrap();
        flip_bytes_in_file(&arch, good.len() / 2, 40);
        let rep_flip = restore(Some(&src_str), false).expect("flipped restore");
        assert_eq!(rep_flip.fail_count, 1);
        assert_eq!(
            rep_flip.results[0].message,
            "This backup is damaged. Nothing was changed. Try an older version."
        );
        assert_eq!(snapshot_tree_bytes(&src), folder_before);
    }
}
