use crate::config;
use crate::restored_ids::{self, RestoredIds};
use rayon::prelude::*;
use std::io::{BufWriter, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicBool, Ordering};

// M6: UNREADABLE is NOT empty. Auto-restore only fires on a CONFIRMED empty
// folder; a transient ACL/read error must not "restore over" data we cannot see.
// M6: UNREADABLE is NOT empty. Auto-restore only fires on a CONFIRMED empty
// folder; a transient ACL/read error must not "restore over" data we cannot see.
pub fn is_dir_empty(path: &str) -> bool {
    match std::fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_none(),
        Err(_) => false, // unknown ≠ empty
    }
}

fn sweep_tmp_archives_in_dir(dir: &Path, current_pid: u32) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("lrgex_") && name.ends_with(".tar.zst.tmp") {
                // Parse PID from filename: lrgex_<PID>_<...>.tar.zst.tmp
                if let Some(pid_str) = name.strip_prefix("lrgex_") {
                    if let Some(pid_end) = pid_str.find('_') {
                        if let Ok(pid) = pid_str[..pid_end].parse::<u32>() {
                            if pid != current_pid && !crate::synclog::is_pid_alive(pid) {
                                let _ = std::fs::remove_file(entry.path());
                            }
                        }
                    }
                }
            }
        }
    }
}

/// L7: orphaned temp-file sweep — PID-suffixed `.tar.zst.tmp` files from killed
/// compressions, in both `backup/<key>/` (same-folder staging) and `%TEMP%` (legacy).
/// Runs from BOTH the GUI and -sync startup (headless machines never open the GUI,
/// and the task's 2h ExecutionTimeLimit can kill a mega-folder sync mid-compress).
pub fn sweep_orphaned_temps() {
    let current_pid = std::process::id();
    sweep_tmp_archives_in_dir(&std::env::temp_dir(), current_pid);
    let backup_root = config::script_dir().join("backup");
    if let Ok(pairs) = std::fs::read_dir(&backup_root) {
        for pair in pairs.flatten() {
            if pair.path().is_dir() {
                sweep_tmp_archives_in_dir(&pair.path(), current_pid);
            }
        }
    }
}

/// M-5: killed restores leak full-size `.lrgex_restore_<pid>` staging dirs NEXT
/// TO the user's source folders (not %TEMP%). Sweep them from every junction's
/// parent at GUI/-sync startup. Depends on L-3 (ACCESS_DENIED = alive).
pub fn sweep_orphaned_restore_dirs(cfg: &crate::config::Config) {
    if cfg.unread {
        return;
    }
    for j in &cfg.junctions {
        let dest = std::path::Path::new(&j.source_path);
        let parent = match dest.parent() {
            Some(p) => p.to_path_buf(),
            None => continue,
        };
        let leaf = dest
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let bak_prefix = format!("{}.lrgex_bak.", leaf);

        if let Ok(entries) = std::fs::read_dir(&parent) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if let Some(pid_part) = name.strip_prefix(".lrgex_restore_") {
                    if let Some(pid_str) = pid_part.split('_').next() {
                        if let Ok(pid) = pid_str.parse::<u32>() {
                            if pid != std::process::id() && !crate::synclog::is_pid_alive(pid) {
                                remove_tree_readonly_safe(&entry.path());
                            }
                        }
                    }
                } else if !leaf.is_empty() && name.starts_with(&bak_prefix) {
                    if let Some(pid_str) = name[bak_prefix.len()..].split('_').next() {
                        if let Ok(pid) = pid_str.parse::<u32>() {
                            if pid != std::process::id() && !crate::synclog::is_pid_alive(pid) {
                                if !dest.exists() {
                                    // Crash happened between rename(dest, bak) and rename(temp, dest):
                                    // recover the customer's original folder untouched.
                                    let _ = std::fs::rename(entry.path(), dest);
                                } else {
                                    // Never blindly delete bak: prove every file is in dest or
                                    // save unaccounted files to Before restore first.
                                    let _ = retire_dest_bak(&j.source_path, dest, &entry.path());
                                }
                            }
                        }
                    }
                }
            }
        }

        // Also sweep dead temp Before-restore / From-before-this-Windows staging dirs in _versions/<key>/.
        let vdir = config::trash_path_for(&j.source_path);
        if let Ok(entries) = std::fs::read_dir(&vdir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if let Some(pid_part) = name
                    .strip_prefix(".tmp_before_restore_")
                    .or_else(|| name.strip_prefix(".tmp_before_this_windows_"))
                {
                    if let Some(pid_str) = pid_part.split('_').next() {
                        if let Ok(pid) = pid_str.parse::<u32>() {
                            if pid != std::process::id() && !crate::synclog::is_pid_alive(pid) {
                                remove_tree_readonly_safe(&entry.path());
                            }
                        }
                    }
                }
            }
        }
    }

    // L-5: ALSO scan %TEMP% — killed decompress_archive staging
    // (.lrgex_restore_<pid>_<seq>) lives there when the archive destination
    // is %TEMP% itself (preview flow), not under a junction parent.
    if let Ok(temp_entries) = std::fs::read_dir(std::env::temp_dir()) {
        for entry in temp_entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(pid_part) = name.strip_prefix(".lrgex_restore_") {
                if let Some(pid_str) = pid_part.split('_').next() {
                    if let Ok(pid) = pid_str.parse::<u32>() {
                        if pid != std::process::id() && !crate::synclog::is_pid_alive(pid) {
                            remove_tree_readonly_safe(&entry.path());
                        }
                    }
                }
            }
        }
    }
}

// ==================== C3: GLOBAL MUTATION LOCK ====================
// Every mutating entry point (scheduled -sync, GUI threads, -link, -autorestore)
// must hold the same named mutex. The old design only locked -sync mode, so a
// GUI restore running during a scheduled sync (StartWhenAvailable fires on wake
// — exactly when users sit down to restore) could interleave the swap steps and
// destroy the user's pre-restore data. Kernel-owned: released on PID death.

pub struct PairLock {
    _handle: windows_sys::Win32::Foundation::HANDLE, // kept alive, released on drop/death
}

/// Returns `default_ms` in production. In debug builds (isolated CLI tests where
/// `LRGEX_RESTORE_HOME` is set), allows capping the lock wait via
/// `LRGEX_TEST_LOCK_TIMEOUT_MS` so real-exe lock contention tests stay fast.
pub fn effective_lock_timeout_ms(default_ms: u32) -> u32 {
    #[cfg(debug_assertions)]
    {
        if std::env::var_os("LRGEX_RESTORE_HOME").is_some() {
            if let Ok(v) = std::env::var("LRGEX_TEST_LOCK_TIMEOUT_MS") {
                if let Ok(ms) = v.trim().parse::<u32>() {
                    return ms.min(default_ms);
                }
            }
        }
    }
    default_ms
}

/// Acquire the global mutation lock. Waits up to `timeout_ms` for a concurrent
/// operation to finish. Returns None if still busy (caller reports/aborts —
/// NEVER proceeds without the lock).
pub fn acquire_pair_lock(timeout_ms: u32) -> Option<PairLock> {
    use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use std::os::windows::ffi::OsStrExt;
    let name: Vec<u16> = std::ffi::OsStr::new("LRGEXRestoreSyncLock")
        .encode_wide().chain(std::iter::once(0)).collect();
    let wait_ms = effective_lock_timeout_ms(timeout_ms);
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if h.is_null() { return None; }
        let r = WaitForSingleObject(h, wait_ms);
        if r == WAIT_OBJECT_0 || r == windows_sys::Win32::Foundation::WAIT_ABANDONED_0 {
            // WAIT_ABANDONED: previous holder died (the task's own PT2H kill) —
            // Windows grants US ownership on return. Abandonment cannot corrupt
            // data (every mutation is temp+rename staged); treating it as "busy"
            // poisoned exactly the next sync after every crash.
            Some(PairLock { _handle: h })
        } else {
            // Genuinely still busy after timeout — abort, do NOT proceed unlocked.
            CloseHandle(h);
            None
        }
    }
}

impl Drop for PairLock {
    fn drop(&mut self) {
        unsafe {
            // MUST release before closing — Windows mutexes stay owned by the
            // acquiring thread until ReleaseMutex or thread death. Without this,
            // a finished GUI operation would block every future -sync forever.
            windows_sys::Win32::System::Threading::ReleaseMutex(self._handle);
            windows_sys::Win32::Foundation::CloseHandle(self._handle);
        }
    }
}

// ==================== COMPRESSION (tar + zstd) ====================

const BIG_FILE: u64 = 8 * 1024 * 1024; // stream these instead of preloading
const BATCH: usize = 2048;             // max files per batch
const BATCH_BYTES: u64 = 64 * 1024 * 1024; // M1: cap resident bytes — 2048 x 1MB save
                                       // files would OOM at 2GB if capped by count alone

/// M1: batches capped by BOTH count and total bytes — preloaded files stay
/// bounded no matter how large the individual files are.
fn chunk_by_bytes(files: &[FileEnt], max_bytes: u64, max_count: usize) -> Vec<&[FileEnt]> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < files.len() {
        let start = i;
        let mut bytes = 0u64;
        while i < files.len() && (i - start) < max_count {
            if bytes + files[i].size.min(BIG_FILE) > max_bytes && i > start {
                break;
            }
            bytes += files[i].size.min(BIG_FILE); // only small files preload
            i += 1;
        }
        out.push(&files[start..i]);
    }
    out
}

pub struct FileEnt {
    pub path: PathBuf,
    pub rel: PathBuf,
    pub size: u64,
    /// True when `DirEntry::metadata()` succeeded so `size == 0` truly means an empty file.
    pub size_known: bool,
    /// Real modification time, clamped to FAT32's floor (1980-01-01) so
    /// restores onto FAT32/SD cards can set it. 0 = unknown (legacy walk).
    pub mtime: u64,
    /// Real creation time (unix secs, 0 = unknown). Stored in PAX `SCHILY.creationtime`.
    pub ctime: u64,
    /// Windows attributes masked to `PRESERVED_ATTRS` (`None` = unknown/unset).
    /// Stored in PAX `LRGEX.fileattr`.
    pub attrs: Option<u32>,
}

/// A file skipped during backup or change detection (locked, unreadable, or changing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedFile {
    pub rel_path: String,
    /// `Some(0)` = truly 0-byte empty file (e.g. lockfile/socket — never counts as a problem).
    /// `Some(n)` with `n > 0` or `None` (metadata unreadable) = counts as a problem.
    pub size: Option<u64>,
    /// True when this is a `NAME-shm` SQLite shared-memory helper file whose companion
    /// `NAME` file stands beside it. SQLite recreates `-shm` automatically, so skipping
    /// it when locked never makes a backup incomplete.
    pub is_db_shm: bool,
}

/// True iff `abs_path` is named `NAME-shm` (non-empty `NAME`, ASCII case-insensitive
/// `-shm` suffix) and a regular file `NAME` exists right beside it in the same folder.
pub fn is_sqlite_shm_with_db(abs_path: &Path) -> bool {
    let Some(file_name) = abs_path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if file_name.len() <= 4 || !file_name.to_ascii_lowercase().ends_with("-shm") {
        return false;
    }
    let base_name = &file_name[..file_name.len() - 4];
    let Some(parent) = abs_path.parent() else {
        return false;
    };
    let companion = parent.join(base_name);
    std::fs::metadata(&win32_fs_path(&companion))
        .map(|m| m.is_file())
        .unwrap_or(false)
}

impl SkippedFile {
    pub fn from_path(rel_path: String, abs_path: &Path, size: Option<u64>) -> Self {
        Self {
            rel_path,
            size,
            is_db_shm: is_sqlite_shm_with_db(abs_path),
        }
    }

    pub fn is_empty_file(&self) -> bool {
        self.size == Some(0)
    }

    /// ONE single place deciding whether a skipped file is harmless (does NOT make a
    /// backup incomplete or trigger warnings/amber/red/notifications):
    /// - 0-byte empty files (lockfiles, sockets)
    /// - `NAME-shm` when regular file `NAME` stands beside it
    pub fn is_harmless_skip(&self) -> bool {
        self.is_empty_file() || self.is_db_shm
    }
}

fn problem_skipped_names(skipped: &[SkippedFile]) -> Vec<String> {
    skipped
        .iter()
        .filter(|s| !s.is_harmless_skip())
        .map(|s| s.rel_path.clone())
        .collect()
}

pub struct WalkResult {
    pub files: Vec<FileEnt>,
    pub dirs: Vec<DirEnt>,
    pub total_bytes: u64,
    pub file_count: usize,
    /// Relative paths of unreadable subfolders or entries whose `file_type()` /
    /// directory read failed (excluded items are never included).
    pub unreadable_entries: Vec<String>,
}

/// Detailed result of backing up one folder to the cloud store.
#[derive(Debug, Clone)]
pub struct SyncPairOutcome {
    /// True when no fatal error prevented backup (or the folder was already up to date).
    /// Check `has_incomplete_items()` to know whether any non-empty file or subfolder was left out.
    pub ok: bool,
    pub message: String,
    /// Every file skipped during compression or change detection (including 0-byte files).
    pub skipped_files: Vec<SkippedFile>,
    /// Unreadable subfolders or directory entries encountered while walking the folder.
    pub unreadable_entries: Vec<String>,
    /// Number of files archived in this run, or `None` when nothing changed (or failed).
    pub files_backed_up: Option<usize>,
}

impl SyncPairOutcome {
    pub fn non_empty_skipped(&self) -> Vec<String> {
        problem_skipped_names(&self.skipped_files)
    }

    pub fn has_incomplete_items(&self) -> bool {
        !self.unreadable_entries.is_empty()
            || self.skipped_files.iter().any(|s| !s.is_harmless_skip())
    }
}

pub struct DirEnt {
    pub path: PathBuf,
    pub rel: PathBuf,
    pub mtime: u64,
    pub ctime: u64,
    pub attrs: Option<u32>,
}

/// Metadata snapshot shared by backup, restore, `"Before restore"`, and `copy_file_preserve`.
#[derive(Clone, Copy, Default, Debug)]
struct EntryMeta {
    mtime: u64,
    ctime: u64,
    attrs: Option<u32>,
}

struct DeferredDirMeta {
    rel: PathBuf,
    mtime: u64,
    ctime: u64,
    attrs: Option<u32>,
}

/// FAT32 cannot represent times before 1980-01-01 UTC.
const FAT32_EPOCH: u64 = 315532800;

fn dur_to_secs(t: Option<std::time::SystemTime>) -> u64 {
    t.and_then(|st| st.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn read_meta_from(m: &std::fs::Metadata) -> EntryMeta {
    let mtime = dur_to_secs(m.modified().ok());
    let ctime = dur_to_secs(m.created().ok());
    #[cfg(windows)]
    let attrs = {
        use std::os::windows::fs::MetadataExt;
        Some(m.file_attributes() & SETTABLE_FILE_ATTRS)
    };
    #[cfg(not(windows))]
    let attrs = None;
    EntryMeta { mtime, ctime, attrs }
}

fn read_meta(path: &Path) -> EntryMeta {
    match std::fs::symlink_metadata(&win32_fs_path(path)) {
        Ok(m) => read_meta_from(&m),
        Err(_) => EntryMeta::default(),
    }
}

/// Emit PAX local extensions `SCHILY.creationtime` and `LRGEX.fileattr` for the NEXT
/// tar entry. Call ONLY right before `builder.append_data`/`append_link` once the entry
/// is guaranteed to be written (never before an open/read that might skip the file).
fn emit_pax_extensions<W: Write>(
    builder: &mut tar::Builder<W>,
    meta: EntryMeta,
) -> std::io::Result<()> {
    let ct_str = if meta.ctime > 0 {
        Some(meta.ctime.to_string())
    } else {
        None
    };
    let attr_str = meta.attrs.map(|a| (a & SETTABLE_FILE_ATTRS).to_string());
    let mut fields: [(&str, &[u8]); 2] = [("", &[]), ("", &[])];
    let mut n = 0usize;
    if let Some(ref ct) = ct_str {
        fields[n] = ("SCHILY.creationtime", ct.as_bytes());
        n += 1;
    }
    if let Some(ref at) = attr_str {
        fields[n] = ("LRGEX.fileattr", at.as_bytes());
        n += 1;
    }
    if n == 0 {
        return Ok(());
    }
    builder.append_pax_extensions(fields[..n].iter().copied())
}

/// Read `SCHILY.creationtime` and `LRGEX.fileattr` PAX extensions from a tar entry.
/// Missing `LRGEX.fileattr` returns `None` so old backups leave default NTFS attrs untouched.
fn read_pax_meta<R: Read>(entry: &mut tar::Entry<'_, R>) -> (u64, Option<u32>) {
    let mut ctime = 0u64;
    let mut attrs: Option<u32> = None;
    if let Ok(Some(pax)) = entry.pax_extensions() {
        for f in pax.flatten() {
            if let Ok(k) = f.key() {
                match k {
                    "SCHILY.creationtime" => {
                        if let Ok(v) = f.value() {
                            ctime = v
                                .split('.')
                                .next()
                                .and_then(|s| s.parse::<u64>().ok())
                                .unwrap_or(0);
                        }
                    }
                    "LRGEX.fileattr" => {
                        if let Ok(v) = f.value() {
                            if let Ok(raw) = v.parse::<u32>() {
                                attrs = Some(raw & SETTABLE_FILE_ATTRS);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    (ctime, attrs)
}

/// SINGLE WALK — returns `(files, dirs, total_bytes, file_count)`.
/// Uses `DirEntry::metadata()` which on Windows is served from `WIN32_FIND_DATA`
/// (size, mtime, ctime, and attributes with zero extra per-file syscalls).
/// Iterative (explicit heap stack) so deep trees never overflow the stack.
/// Exclusions are skipped before recursing so excluded folders never enter `dirs`.
/// Links/junctions are skipped (Rule 3: 1.7.5 compatibility).
pub fn walk_tree_with_dirs(
    base: &Path,
    excluded: &[String],
) -> Option<WalkResult> {
    if std::fs::read_dir(&win32_fs_path(base)).is_err() {
        crate::synclog::write(&format!(
            "[WALK-FAIL] source unreadable — backup ABORTED: {}",
            base.display()
        ));
        return None;
    }
    let mut files: Vec<FileEnt> = Vec::with_capacity(4096);
    let mut dirs: Vec<DirEnt> = Vec::with_capacity(256);
    let mut total = 0u64;
    let mut failed_dirs: Vec<String> = Vec::new();
    let mut unreadable_entries: Vec<String> = Vec::new();
    // Track (clean_abs_dir, rel_dir) explicitly so `\\?\` prefixing for long paths
    // never breaks `strip_prefix` or leaks an absolute path into the tar stream.
    let mut stack: Vec<(PathBuf, PathBuf)> = vec![(base.to_path_buf(), PathBuf::new())];
    while let Some((current_abs, current_rel)) = stack.pop() {
        let entries = match std::fs::read_dir(&win32_fs_path(&current_abs)) {
            Ok(e) => e,
            Err(err) => {
                failed_dirs.push(format!("{} ({})", current_abs.display(), err));
                let rel_label = if current_rel.as_os_str().is_empty() {
                    current_abs.to_string_lossy().to_string()
                } else {
                    current_rel.to_string_lossy().to_string()
                };
                unreadable_entries.push(rel_label);
                continue;
            }
        };
        let mut subdirs: Vec<(PathBuf, PathBuf)> = Vec::new();
        for entry_res in entries {
            let entry = match entry_res {
                Ok(e) => e,
                Err(err) => {
                    let loc = if current_rel.as_os_str().is_empty() {
                        "(root)".to_string()
                    } else {
                        current_rel.to_string_lossy().to_string()
                    };
                    failed_dirs.push(format!("{} (unreadable entry: {})", current_abs.display(), err));
                    unreadable_entries.push(format!("{} (unreadable entry)", loc));
                    continue;
                }
            };
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            if is_migrate_stage_name(&name_s) {
                continue;
            }
            if excluded.iter().any(|e| e.as_str() == name_s.as_ref()) {
                continue;
            }

            let path = current_abs.join(&name);
            let rel = current_rel.join(&name);
            let ft = match entry.file_type() {
                Ok(t) => t,
                Err(err) => {
                    failed_dirs.push(format!("{} (file_type failed: {})", path.display(), err));
                    unreadable_entries.push(rel.to_string_lossy().to_string());
                    continue;
                }
            };
            if ft.is_symlink() {
                continue;
            }

            let meta_opt = entry.metadata().ok();
            let snap = meta_opt
                .as_ref()
                .map(read_meta_from)
                .unwrap_or_default();

            if ft.is_dir() {
                dirs.push(DirEnt {
                    path: path.clone(),
                    rel: rel.clone(),
                    mtime: snap.mtime,
                    ctime: snap.ctime,
                    attrs: snap.attrs,
                });
                subdirs.push((path, rel));
            } else {
                let size_known = meta_opt.is_some();
                let size = meta_opt.as_ref().map(|m| m.len()).unwrap_or(0);
                total += size;
                files.push(FileEnt {
                    path,
                    rel,
                    size,
                    size_known,
                    mtime: snap.mtime,
                    ctime: snap.ctime,
                    attrs: snap.attrs,
                });
            }
        }
        for d in subdirs.into_iter().rev() {
            stack.push(d);
        }
    }
    if !failed_dirs.is_empty() {
        let mut msg = String::from("[WALK-WARN] unreadable subfolders/entries EXCLUDED from backup:");
        for d in failed_dirs.iter().take(20) {
            msg.push_str(&format!("\n  {}", d));
        }
        if failed_dirs.len() > 20 {
            msg.push_str(&format!("\n  ... and {} more", failed_dirs.len() - 20));
        }
        crate::synclog::write(&msg);
    }
    let file_count = files.len();
    Some(WalkResult {
        files,
        dirs,
        total_bytes: total,
        file_count,
        unreadable_entries,
    })
}

/// File-only view over `walk_tree_with_dirs` for callers that only need file stats/entries.
pub fn walk_tree(base: &Path, excluded: &[String]) -> Option<(Vec<FileEnt>, u64, usize)> {
    walk_tree_with_dirs(base, excluded).map(|w| (w.files, w.total_bytes, w.file_count))
}

/// Exact header construction for tar 0.4 (deterministic: uid/gid zeroed, 0o644).
fn make_header(size: u64, mtime: u64) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Regular);
    h.set_size(size);
    h.set_mode(0o644);
    h.set_uid(0);
    h.set_gid(0);
    // REAL mtime (clamped >= FAT32 floor) — preserves the user's actual file
    // dates through backup->format->restore. Games/save-managers that sort by
    // date keep working. mtime=0 entries (legacy archives) are fine: restore
    // falls back to no-mtime on failure.
    h.set_mtime(mtime.max(FAT32_EPOCH));
    h.set_cksum();
    h
}

fn make_dir_header(mtime: u64) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Directory);
    h.set_size(0);
    h.set_mode(0o755);
    h.set_uid(0);
    h.set_gid(0);
    h.set_mtime(mtime.max(FAT32_EPOCH));
    h.set_cksum();
    h
}

fn read_whole(path: &Path, size: u64) -> std::io::Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    let mut buf = Vec::with_capacity(size as usize + 64);
    f.read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// M-T1: unique-per-invocation fixture tag — PID alone collides when tests
    /// run in parallel threads of one process. Atomic counter => every call
    /// unique => suite is deterministic under default `cargo test`.
    fn tmp_tag() -> String {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        format!("{}_{}", COUNTER.fetch_add(1, Ordering::SeqCst), std::process::id())
    }

    /// Helper: create a temp test folder with known files
    fn make_test_folder() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lrgex_test_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Create a subfolder
        let sub = dir.join("subfolder");
        std::fs::create_dir_all(&sub).unwrap();
        // Create files with known content
        std::fs::write(dir.join("file1.txt"), b"Hello World").unwrap();
        std::fs::write(dir.join("file2.log"), b"Log data here").unwrap();
        std::fs::write(sub.join("nested.txt"), b"Nested content").unwrap();
        // Create a file that should be excluded
        std::fs::write(dir.join("node_modules"), b"should be excluded").unwrap();
        dir
    }

    #[test]
    fn test_walk_tree_finds_all_files() {
        let dir = make_test_folder();
        let (files, total_bytes, count) = walk_tree(&dir, &[]).expect("walk must succeed");
        println!("\n=== WALK_TREE: {} ===", dir.display());
        println!("  files: {}, bytes: {}", count, total_bytes);
        for f in &files {
            println!("  {} ({} bytes)", f.rel.display(), f.size);
        }
        assert_eq!(count, 4, "Should find 4 files (including node_modules)");
        assert!(total_bytes > 0, "Should have non-zero bytes");
        // Verify each file has correct fields
        let rels: Vec<String> = files.iter().map(|f| f.rel.to_string_lossy().to_string()).collect();
        assert!(rels.contains(&"file1.txt".to_string()), "Missing file1.txt");
        assert!(rels.contains(&"file2.log".to_string()), "Missing file2.log");
        assert!(rels.contains(&"subfolder\\nested.txt".to_string()) ||
               rels.contains(&"subfolder/nested.txt".to_string()), "Missing nested.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_walk_tree_excludes_names() {
        let dir = make_test_folder();
        let excluded = vec!["node_modules".to_string()];
        let (_files, _, count) = walk_tree(&dir, &excluded).expect("walk must succeed");
        println!("\n=== WALK_TREE EXCLUDED ===");
        println!("  files after exclude: {}", count);
        assert_eq!(count, 3, "Should find 3 files (node_modules excluded)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_walk_tree_skips_symlinks() {
        let dir = make_test_folder();
        // Create a symlink (may fail on Windows without admin)
        #[cfg(windows)]
        {
            let link = dir.join("symlink.txt");
            let _ = std::os::windows::fs::symlink_file(dir.join("file1.txt"), &link);
        }
        let (_files, _, count) = walk_tree(&dir, &[]).expect("walk must succeed");
        println!("\n=== WALK_TREE SYMLINKS ===");
        println!("  files: {} (symlinks should be skipped)", count);
        assert_eq!(count, 4, "Symlink should be skipped, still 4 files");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_walk_tree_empty_folder() {
        let dir = std::env::temp_dir().join(format!("lrgex_empty_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (files, bytes, count) = walk_tree(&dir, &[]).expect("walk must succeed");
        assert_eq!(count, 0, "Empty folder should have 0 files");
        assert_eq!(bytes, 0, "Empty folder should have 0 bytes");
        assert!(files.is_empty(), "File list should be empty");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_walk_tree_byte_count_accurate() {
        let dir = std::env::temp_dir().join(format!("lrgex_bytes_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"12345").unwrap(); // 5 bytes
        std::fs::write(dir.join("b.txt"), b"1234567890").unwrap(); // 10 bytes
        let (_, total, count) = walk_tree(&dir, &[]).expect("walk must succeed");
        assert_eq!(count, 2);
        assert_eq!(total, 15, "Total bytes should be 15 (5+10)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_compress_decompress_roundtrip() {
        let src = make_test_folder();
        let dest = std::env::temp_dir().join(format!("lrgex_test_archive_{}.tar.zst", std::process::id()));

        println!("\n=== COMPRESS + DECOMPRESS ROUND-TRIP ===");
        println!("  Source: {}", src.display());
        println!("  Archive: {}", dest.display());

        // Compress
        let (ok, skipped) = compress_folder(&src, &dest, &[], None);
        assert!(ok, "Compression should succeed");
        assert!(dest.exists(), "Archive file should exist");
        assert!(dest.metadata().unwrap().len() > 0, "Archive should be non-empty");
        println!("  Compressed: {} bytes, {} skipped", dest.metadata().unwrap().len(), skipped.len());

        // Decompress to a temp folder
        let extract_dir = std::env::temp_dir().join(format!("lrgex_test_extract_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&extract_dir);
        std::fs::create_dir_all(&extract_dir).unwrap();
        let (decompressed_ok, msg) = decompress_archive(&dest, &extract_dir);
        assert!(decompressed_ok, "Decompression should succeed: {}", msg);
        println!("  Decompressed to: {}", extract_dir.display());

        // Verify files match
        let original_file1 = std::fs::read(src.join("file1.txt")).unwrap();
        let extracted_file1 = std::fs::read(extract_dir.join("file1.txt")).unwrap_or_default();
        assert_eq!(original_file1, extracted_file1, "file1.txt content should match");

        let original_nested = std::fs::read(src.join("subfolder").join("nested.txt")).unwrap();
        let extracted_nested_path = extract_dir.join("subfolder").join("nested.txt");
        let extracted_nested = std::fs::read(&extracted_nested_path).unwrap_or_default();
        assert_eq!(original_nested, extracted_nested, "nested.txt content should match");

        println!("  ✓ file1.txt matches");
        println!("  ✓ subfolder/nested.txt matches");
        println!("  ✓ Round-trip PASSED");

        // Cleanup
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&extract_dir);
        let _ = std::fs::remove_file(&dest);
    }

    #[test]
    fn test_compress_with_exclusions() {
        let src = make_test_folder();
        let dest = std::env::temp_dir().join(format!("lrgex_test_excl_{}.tar.zst", std::process::id()));
        let excluded = vec!["node_modules".to_string()];

        let (ok, _skipped) = compress_folder(&src, &dest, &excluded, None);
        assert!(ok, "Compression with exclusions should succeed");

        // Decompress + verify node_modules is NOT in the archive
        let extract_dir = std::env::temp_dir().join(format!("lrgex_test_excl_extract_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&extract_dir);
        std::fs::create_dir_all(&extract_dir).unwrap();
        let (dec_ok, _) = decompress_archive(&dest, &extract_dir);
        assert!(dec_ok, "Decompression should succeed");
        assert!(!extract_dir.join("node_modules").exists(), "node_modules should be excluded from archive");
        assert!(extract_dir.join("file1.txt").exists(), "file1.txt should be in archive");

        println!("\n=== EXCLUSIONS TEST ===");
        println!("  ✓ node_modules excluded");
        println!("  ✓ file1.txt present");

        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&extract_dir);
        let _ = std::fs::remove_file(&dest);
    }

    #[test]
    fn test_compress_large_file_streaming() {
        let dir = std::env::temp_dir().join(format!("lrgex_large_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Create a file larger than BIG_FILE (8MB)
        let large_path = dir.join("large.bin");
        let mut f = std::fs::File::create(&large_path).unwrap();
        let chunk = vec![0xABu8; 1024 * 1024]; // 1MB chunks
        for _ in 0..10 {
            f.write_all(&chunk).unwrap();
        } // 10MB file
        drop(f);

        let dest = std::env::temp_dir().join(format!("lrgex_large_{}.tar.zst", std::process::id()));
        let (ok, _) = compress_folder(&dir, &dest, &[], None);
        assert!(ok, "Large file compression should succeed");

        // Decompress + verify size
        let extract_dir = std::env::temp_dir().join(format!("lrgex_large_extract_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&extract_dir);
        std::fs::create_dir_all(&extract_dir).unwrap();
        let (dec_ok, _) = decompress_archive(&dest, &extract_dir);
        assert!(dec_ok, "Large file decompression should succeed");

        let orig_size = std::fs::metadata(&large_path).unwrap().len();
        let extracted_path = extract_dir.join("large.bin");
        assert!(extracted_path.exists(), "large.bin should exist in archive");
        let extracted_size = std::fs::metadata(&extracted_path).unwrap().len();
        assert_eq!(orig_size, extracted_size, "Large file size should match after round-trip: {} vs {}", orig_size, extracted_size);

        println!("\n=== LARGE FILE STREAMING TEST ===");
        println!("  Original: {} bytes", orig_size);
        println!("  Extracted: {} bytes", extracted_size);
        println!("  ✓ Size matches");

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&extract_dir);
        let _ = std::fs::remove_file(&dest);
    }

    #[test]
    fn test_decompress_nonexistent_archive() {
        let result = decompress_archive(std::path::Path::new("C:\\nonexistent\\fake.tar.zst"), std::path::Path::new("C:\\tmp\\fake_extract"));
        assert!(!result.0, "Should fail on nonexistent archive");
        println!("\n=== NONEXISTENT ARCHIVE ===");
        println!("  ✓ Correctly returned failure");
    }

    #[test]
    fn test_decompress_real_hermes_archive() {
        let archive = std::path::PathBuf::from(r"C:\Users\lrg4you\OneDrive\Documents\LRGEX-saves\backup\hermes\hermes.tar.zst");
        if !archive.exists() {
            println!("\n=== HERMES ARCHIVE: SKIPPED (not found) ===");
            return;
        }
        println!("\n=== HERMES ARCHIVE VERIFICATION ===");
        println!("  Archive: {} ({} MB)", archive.display(), archive.metadata().unwrap().len() / 1_048_576);

        let extract_dir = std::env::temp_dir().join(format!("lrgex_hermes_verify_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&extract_dir);
        std::fs::create_dir_all(&extract_dir).unwrap();

        let (ok, msg) = decompress_archive(&archive, &extract_dir);
        if ok {
            // Count extracted files
            let mut count = 0usize;
            for entry in walk_dir_count(&extract_dir) {
                count += 1;
                let _ = entry;
            }
            println!("  Decompressed: {} files", count);
            assert!(count > 100000, "Hermes should have 139k+ files, got {}", count);
            println!("  ✓ Archive is valid + complete");
        } else {
            panic!("Hermes archive decompression failed: {}", msg);
        }

        let _ = std::fs::remove_dir_all(&extract_dir);
    }

    fn walk_dir_count(dir: &Path) -> Vec<std::path::PathBuf> {
        let mut files = Vec::new();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    files.extend(walk_dir_count(&path));
                } else {
                    files.push(path);
                }
            }
        }
        files
    }

    #[test]
    fn test_interval_xml() {
        // H-1 regression: the T designator is MANDATORY — P30M = 30 months!
        assert_eq!(interval_xml(1),    "PT1M");
        assert_eq!(interval_xml(30),   "PT30M");
        assert_eq!(interval_xml(60),   "PT1H");
        assert_eq!(interval_xml(90),   "PT1H30M");
        assert_eq!(interval_xml(1440), "P1D");
        assert_eq!(interval_xml(1500), "P1DT1H");
        assert_eq!(interval_xml(2880), "P2D");
        assert_eq!(interval_xml(1441), "P1DT1M"); // d>0, h=0, min>0 — T still emitted
        assert_eq!(interval_xml(4321), "P3DT1M");
        assert_eq!(interval_xml(0),    "PT1M");  // clamped
        assert_eq!(interval_xml(-5),   "PT1M");  // clamped
    }

    // ============ CONTENT-HASH MANIFEST TESTS ============
    // Unit tests on the pure logic — no shared .lrgex state, parallel-safe.

    /// Build a FileEnt for a real file on disk.
    fn ent(path: &Path, base: &Path) -> FileEnt {
        let meta = std::fs::metadata(path).ok();
        let snap = meta.as_ref().map(read_meta_from).unwrap_or_default();
        FileEnt {
            path: path.to_path_buf(),
            rel: path.strip_prefix(base).unwrap().to_path_buf(),
            size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
            size_known: meta.is_some(),
            mtime: snap.mtime,
            ctime: snap.ctime,
            attrs: snap.attrs,
        }
    }

    #[test]
    fn test_mtime_preserved_roundtrip() {
        // v1.7: backup must capture the file's REAL mtime (≥ FAT32 floor) and
        // restore must preserve it. Guards the whole chain: walk capture →
        // header clamp → unpack preserve.
        let dir = std::env::temp_dir().join(format!("lrgex_mtime_{}_src", tmp_tag()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("game.sav");
        std::fs::write(&f, b"save bytes").unwrap();
        let arch = std::env::temp_dir().join(format!("lrgex_mtime_{}.tar.zst", tmp_tag()));
        let (ok, _) = compress_folder(&dir, &arch, &[], None);
        assert!(ok, "backup failed");
        // Read the archive header mtime of game.sav — must be >= FAT32 floor (1980)
        let raw = std::fs::read(&arch).unwrap();
        let dec = zstd::stream::decode_all(&raw[..]).unwrap();
        let mut tar = tar::Archive::new(&dec[..]);
        let mut found_mtime = None;
        for entry in tar.entries().unwrap() {
            let e = entry.unwrap();
            if e.path().unwrap().to_string_lossy() == "game.sav" {
                found_mtime = Some(e.header().mtime().unwrap());
            }
        }
        let mtime = found_mtime.expect("game.sav entry must exist in archive");
        assert!(mtime >= 315532800, "header mtime {} below FAT32 floor", mtime);
        assert!(mtime <= std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 5,
            "header mtime {} in the future", mtime);
        // Restore + verify preserved mtime (±2s tolerance)
        let out = std::env::temp_dir().join(format!("lrgex_mtime_{}_out", tmp_tag()));
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
        let (rok, rmsg) = decompress_archive(&arch, &out);
        assert!(rok, "restore failed: {}", rmsg);
        let restored = out.join("game.sav");
        assert!(restored.exists());
        let got = std::fs::metadata(&restored).unwrap().modified().unwrap()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let want = std::fs::metadata(&f).unwrap().modified().unwrap()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert!(got.abs_diff(want) <= 2, "mtime not preserved: restored {} vs source {}", got, want);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&out);
        let _ = std::fs::remove_file(&arch);
    }

    #[test]
    fn test_detect_change_same_size_different_content() {
        // THE bug this whole feature fixes: same size, different content.
        let dir = std::env::temp_dir()
            .join(format!("lrgex_manifest_1_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("config.json");

        // Backup state: "AAAAAA"
        std::fs::write(&f, b"AAAAAA").unwrap();
        let files = vec![ent(&f, &dir)];
        let stored = compute_manifest(&files, None);

        // User edits to "BBBBBB" — SAME SIZE, DIFFERENT CONTENT.
        // v1.7.1: force a distinct mtime — the mtime-shortcut legitimately skips
        // same-second same-size edits (standard rsync-style tradeoff). This test
        // verifies that a REAL edit (different mtime) IS caught even at same size.
        std::fs::write(&f, b"BBBBBB").unwrap();
        {
            use std::os::windows::fs::FileExt;
            let fh = std::fs::OpenOptions::new().write(true).open(&f).unwrap();
            let _ = fh.set_modified(
                std::time::SystemTime::now() + std::time::Duration::from_secs(5)
            );
        }
        let files2 = vec![ent(&f, &dir)];
        let (changed, _, _) = detect_change(&stored, &files2, None, None);
        assert!(changed, "Same-size content edit MUST be detected");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_detect_change_same_second_same_size_racy_clean_and_mtime_shortcut() {
        let dir = std::env::temp_dir().join(format!("lrgex_manifest_racy_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("slot.sav");

        std::fs::write(&f, b"AAAAAA").unwrap();
        let e1 = ent(&f, &dir);
        let mtime = e1.mtime;
        let stored = compute_manifest(&[e1], None);

        // Same-size edit within the SAME Unix second as the manifest (racy-clean):
        // must NOT take the mtime shortcut and MUST catch the content change.
        std::fs::write(&f, b"BBBBBB").unwrap();
        let mut e2 = ent(&f, &dir);
        e2.mtime = mtime; // force identical whole-second mtime
        let files2 = [e2];
        let (changed, _, _) = detect_change(&stored, &files2, Some(mtime), None);
        assert!(changed, "same-second same-size edit MUST be detected (racy-clean)");

        // Normal older file (modified >1s before manifest): mtime shortcut MUST skip hashing.
        let mut sentinel = stored.clone();
        sentinel[0].h = 0xDEAD_BEEF_CAFE_BABE;
        let (changed_old, manifest_old, _) =
            detect_change(&sentinel, &files2, Some(mtime + 10), None);
        assert!(!changed_old, "older unchanged file must use mtime shortcut");
        assert_eq!(manifest_old[0].h, 0xDEAD_BEEF_CAFE_BABE, "mtime shortcut must carry stored hash");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_detect_change_identical_content() {
        let dir = std::env::temp_dir().join(format!("lrgex_manifest_2_{}", tmp_tag()))
            .join("m2");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("save.dat");

        std::fs::write(&f, b"game save v1").unwrap();
        let files = vec![ent(&f, &dir)];
        let stored = compute_manifest(&files, None);

        // Nothing changed — same files re-hashed
        let files2 = vec![ent(&f, &dir)];
        let (changed, _, _) = detect_change(&stored, &files2, None, None);
        assert!(!changed, "Identical content must NOT trigger a backup");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_detect_change_file_added() {
        let dir = std::env::temp_dir().join(format!("lrgex_manifest_3_{}", tmp_tag()))
            .join("m3");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f1 = dir.join("a.txt");
        let f2 = dir.join("b.txt");

        std::fs::write(&f1, b"one").unwrap();
        let stored = compute_manifest(&[ent(&f1, &dir)], None);

        std::fs::write(&f2, b"two").unwrap();
        let (changed, _, _) = detect_change(&stored, &[ent(&f1, &dir), ent(&f2, &dir)], None, None);
        assert!(changed, "Added file must be detected");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_detect_change_locked_file_size_only() {
        // C1 heal semantics:
        // (a) stored h=0 (was locked at manifest build) + readable now => CHANGED
        //     (heal: re-backup once to learn the content — un-blinds permanently).
        // (b) stored real hash + currently locked => UNCHANGED (size-only compare;
        //     a permanently-locked file must not loop re-backups forever).
        let dir = std::env::temp_dir()
            .join(format!("lrgex_manifest_4_{}", tmp_tag()))
            .join("m4");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("locked.db");
        std::fs::write(&f, b"0123456789").unwrap();

        // (a) heal: stored h=0, readable now => changed
        let mut stored = compute_manifest(&[ent(&f, &dir)], None);
        stored[0].h = 0;
        let (changed, _, _) = detect_change(&stored, &[ent(&f, &dir)], None, None);
        assert!(changed, "stored-unknown + readable-now must HEAL (re-backup)");

        // (b) locked now: stored real hash (recorded BEFORE the lock), current
        // file unreadable (exclusive handle => hash_file None => c.h=0) => unchanged.
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let stored2 = compute_manifest(&[ent(&f, &dir)], None); // real hash, file still readable
            assert_ne!(stored2[0].h, 0, "precondition: stored hash must be real");
            let _guard = std::fs::OpenOptions::new()
                .read(true).share_mode(0) // exclusive — nobody else can open it
                .open(&f).expect("open exclusive");
            let current_files = vec![ent(&f, &dir)];
            let (changed2, _, _) = detect_change(&stored2, &current_files, None, None);
            assert!(!changed2, "currently-locked file (same size) must NOT loop re-backups");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_manifest_sidecar_roundtrip() {
        let dir = std::env::temp_dir().join(format!("lrgex_manifest_5_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sidecar = dir.join("sidecar.txt");

        let manifest = vec![
            FileMeta { p: "sub/file1.txt".into(), s: 100, h: 0xdeadbeef, m: 0 },
            FileMeta { p: "locked.db".into(), s: 9999, h: 0, m: 0 },
        ];
        write_stored_manifest(&sidecar, &manifest);

        let read = read_stored_manifest(&sidecar).expect("manifest must roundtrip");
        assert_eq!(read.len(), 2);
        assert_eq!(read[0].p, "sub/file1.txt");
        assert_eq!(read[0].s, 100);
        assert_eq!(read[0].h, 0xdeadbeef);
        assert_eq!(read[1].h, 0);

        // Totals path (fast-path stats) works too
        let raw = std::fs::read_to_string(&sidecar).unwrap();
        let json = raw.trim().strip_prefix("manifest:").unwrap();
        let (total, count) = parse_manifest_totals(json).unwrap();
        assert_eq!(total, 100 + 9999);
        assert_eq!(count, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_old_sidecar_migration() {
        // Old "size,count" format: read_stored_stats parses it, read_stored_manifest
        // returns None => detection treats it as changed => re-backup + write manifest.
        let dir = std::env::temp_dir().join(format!("lrgex_manifest_6_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sidecar = dir.join("old_sidecar.txt");
        std::fs::write(&sidecar, "12345,42").unwrap(); // old format

        let (size, count) = read_stored_stats(&sidecar);
        assert_eq!(size, 12345);
        assert_eq!(count, 42);

        assert!(read_stored_manifest(&sidecar).is_none(),
            "Old format must NOT parse as a manifest — it must trigger migration re-backup");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_hash_file_deterministic() {
        let dir = std::env::temp_dir().join(format!("lrgex_manifest_7_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("x.bin");

        std::fs::write(&f, vec![0xABu8; 300_000]).unwrap(); // > 64KB — exercises multi-chunk loop
        let h1 = hash_file(&f).unwrap();
        let h2 = hash_file(&f).unwrap();
        assert_eq!(h1, h2, "Hash must be deterministic");

        std::fs::write(&f, vec![0xCDu8; 300_000]).unwrap();
        let h3 = hash_file(&f).unwrap();
        assert_ne!(h1, h3, "Different content must hash differently");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// E2E: backup → delete source → restore → sync again => "No changes".
    /// This is THE test justifying content hashes over mtime: restored files have
    /// NEW mtimes but IDENTICAL content, so an mtime-based check would false-positive.
    /// Uses a unique leaf name to avoid colliding with other tests in shared .lrgex.
    #[test]
    fn test_restore_invariance_e2e() {
        // Leaf is derived from the source folder name — pid-unique already.
        let src = std::env::temp_dir().join(format!("lrgex_e2e_{}", tmp_tag()));
        let leaf = src.file_name().unwrap().to_string_lossy().to_string();
        let _ = std::fs::remove_dir_all(&src);
        std::fs::create_dir_all(src.join("nested")).unwrap();
        std::fs::write(src.join("config.json"), b"{\"theme\":\"dark\"}").unwrap();
        std::fs::write(src.join("nested") .join("save.dat"), b"SAVE-DATA-001").unwrap();

        let src_str = src.to_string_lossy().to_string();

        // 1) First backup (force first run semantics: no backup exists yet)
        let (ok, msg) = sync_pair_to_cloud(&src_str, &[], 2, false);
        assert!(ok, "first backup failed: {}", msg);
        assert!(config::backup_file_for(&src_str).exists(), "backup archive must exist");

        // 2) Wipe source (simulates format / restore scenario)
        std::fs::remove_dir_all(&src).unwrap();

        // 3) Restore from archive
        let archive = config::backup_file_for(&src_str);
        let (ok, msg) = decompress_archive(&archive, &src);
        assert!(ok, "restore failed: {}", msg);

        // 4) Sync again — restored content is IDENTICAL => must be "No changes".
        //    mtime-based detection would fail here (restore writes new mtimes).
        let (ok, msg) = sync_pair_to_cloud(&src_str, &[], 2, false);
        assert!(ok, "post-restore sync failed: {}", msg);
        assert!(msg.contains("No changes"),
            "Restored identical content must NOT trigger a re-backup — got: {}", msg);

        // 5) Same-size edit post-restore => MUST re-backup
        std::fs::write(src.join("config.json"), b"{\"theme\":\"red_\"}").unwrap(); // same length
        let (ok, msg) = sync_pair_to_cloud(&src_str, &[], 2, false);
        assert!(ok, "sync after same-size edit failed: {}", msg);
        assert!(!msg.contains("No changes"),
            "Same-size edit after restore MUST trigger a re-backup — got: {}", msg);

        // Cleanup: remove this test's artifacts from the shared .lrgex
        let _ = std::fs::remove_file(config::backup_file_for(&src_str));
        let _ = std::fs::remove_file(config::sidecar_for(&src_str));
        let _ = std::fs::remove_dir_all(config::trash_path_for(&src_str));
        let _ = std::fs::remove_dir_all(&src);
    }

    #[test]
    fn test_copy_dir_merge_collision_rolls_back_and_typed_outcomes_filter_moved() {
        let root = std::env::temp_dir().join(format!("lrgex_merge_unit_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&root);
        let src = root.join("src");
        let tgt = root.join("tgt");
        std::fs::create_dir_all(src.join("aaa_dir")).unwrap();
        std::fs::create_dir_all(src.join("zzz_dir")).unwrap();
        std::fs::write(src.join("aaa_dir").join("ok.sav"), b"ok-data").unwrap();
        std::fs::write(src.join("zzz_dir").join("need.sav"), b"need-data").unwrap();

        // In target, `zzz_dir` already exists as a FILE (collision on directory create).
        std::fs::create_dir_all(&tgt).unwrap();
        std::fs::write(tgt.join("zzz_dir"), b"existing-file").unwrap();

        let err = copy_dir_merge(&src, &tgt).expect_err("dir/file collision must fail");
        assert!(err.contains("already exists"), "unexpected error: {}", err);
        // Existing file untouched; newly created `aaa_dir` rolled back; zero temp files left.
        assert_eq!(std::fs::read(tgt.join("zzz_dir")).unwrap(), b"existing-file");
        assert!(!tgt.join("aaa_dir").exists(), "newly created subdir must be rolled back");
        for entry in std::fs::read_dir(&tgt).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            assert!(!name.starts_with(".lrgex_mig_"), "no temp file may remain: {}", name);
        }

        // Typed outcome helper only exposes completed moves for the GUI health bar.
        let moved = MigrationOutcome::Moved {
            target_path: tgt.clone(),
            message: "Game: 111 → 222".into(),
        };
        let refused = MigrationOutcome::Refused {
            message: "REFUSED — ambiguous folder(s): 333".into(),
        };
        let failed = MigrationOutcome::Failed {
            target_path: tgt.clone(),
            parent_name: "Game".into(),
            source_id: "111".into(),
            target_id: "222".into(),
            reason: "locked".into(),
        };
        assert_eq!(moved.moved_message(), Some("Game: 111 → 222"));
        assert_eq!(refused.moved_message(), None);
        assert_eq!(failed.moved_message(), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_copy_dir_merge_stages_outside_target_so_kill_leaves_target_unchanged() {
        let root = std::env::temp_dir().join(format!("lrgex_merge_stage_{}", tmp_tag()));
        let _ = std::fs::remove_dir_all(&root);
        let src = root.join("111");
        let tgt = root.join("222");
        std::fs::create_dir_all(src.join("savedata")).unwrap();
        std::fs::write(src.join("savedata").join("a.sav"), b"save-a").unwrap();
        std::fs::write(src.join("savedata").join("b.sav"), b"save-b").unwrap();

        std::fs::create_dir_all(&tgt).unwrap();
        std::fs::write(tgt.join("screeninfo.cfg"), b"fresh-game-cfg").unwrap();

        // Simulate a kill/abort right after Phase 1 finishes copying into the staging folder:
        // `222` must still be 100% unchanged while the staging folder holds the copied saves.
        let hook = |stage: &Path| -> Result<(), String> {
            assert!(
                stage
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(MIGRATE_STAGE_PREFIX),
                "staging folder must use .lrgex_mig_ prefix: {}",
                stage.display()
            );
            assert!(stage.join("savedata").join("a.sav").exists());
            assert!(stage.join("savedata").join("b.sav").exists());
            assert!(
                !tgt.join("savedata").exists(),
                "target 222 must remain untouched during staging copy"
            );
            assert_eq!(std::fs::read(tgt.join("screeninfo.cfg")).unwrap(), b"fresh-game-cfg");
            Err("simulated kill during copy".into())
        };

        let err = copy_dir_merge_impl(&src, &tgt, Some(&hook))
            .expect_err("simulated kill must return Err");
        assert!(err.contains("simulated kill"));
        assert!(!tgt.join("savedata").exists(), "target 222 must still be unchanged");
        assert_eq!(std::fs::read(tgt.join("screeninfo.cfg")).unwrap(), b"fresh-game-cfg");
        // No staging directory left behind in parent.
        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            assert!(!is_migrate_stage_name(&name), "staging dir leaked: {}", name);
        }

        let _ = remove_dir_all_writable(&root);
    }

    #[test]
    #[cfg(windows)]
    fn test_copy_dir_merge_copies_linked_folders_and_preserves_attributes() {
        let root = std::env::temp_dir().join(format!("lrgex_merge_link_{}", tmp_tag()));
        let _ = remove_dir_all_writable(&root);
        let src = root.join("111");
        let tgt = root.join("222");
        let external = root.join("external_saves");
        std::fs::create_dir_all(src.join("savedata")).unwrap();
        std::fs::create_dir_all(&tgt).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        std::fs::write(external.join("linked.sav"), b"from-linked-folder").unwrap();

        // Create an NTFS directory junction inside 111\savedata (no admin needed on Windows).
        let link_path = src.join("savedata").join("linked_slot");
        let status = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link_path.to_string_lossy(),
                &external.to_string_lossy(),
            ])
            .creation_flags(0x08000000u32)
            .status()
            .expect("run mklink /J");
        assert!(status.success(), "mklink /J must succeed");

        // Also create a read-only save file to verify std::fs::copy preserves file attributes.
        let ro_src = src.join("savedata").join("readonly.sav");
        std::fs::write(&ro_src, b"ro-bytes").unwrap();
        let mut perms = std::fs::metadata(&ro_src).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&ro_src, perms).unwrap();

        copy_dir_merge(&src, &tgt).expect("copy_dir_merge must copy linked folders and ro files");

        assert_eq!(
            std::fs::read(tgt.join("savedata").join("linked_slot").join("linked.sav")).unwrap(),
            b"from-linked-folder",
            "linked folder contents must be copied as in 1.7.5"
        );
        let ro_tgt = tgt.join("savedata").join("readonly.sav");
        assert_eq!(std::fs::read(&ro_tgt).unwrap(), b"ro-bytes");
        assert!(
            std::fs::metadata(&ro_tgt).unwrap().permissions().readonly(),
            "std::fs::copy must preserve read-only attribute as in 1.7.5"
        );

        let _ = std::fs::remove_dir(&link_path);
        let _ = remove_dir_all_writable(&root);
    }
}

#[cfg(test)]
thread_local! {
    static TEST_BIG_FILE_READ_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub fn set_test_big_file_read_hook(hook: Option<Box<dyn FnOnce()>>) {
    TEST_BIG_FILE_READ_HOOK.with(|c| *c.borrow_mut() = hook);
}

#[cfg(test)]
fn run_test_big_file_read_hook() {
    let hook = TEST_BIG_FILE_READ_HOOK.with(|c| c.borrow_mut().take());
    if let Some(f) = hook {
        f();
    }
}

/// Bounded reader for big files (`> BIG_FILE`):
/// - If the file GROWS while streaming: caps reads at exact `expected` header size.
/// - If the file SHRINKS (EOF before `expected`) or hits a mid-file read error
///   (e.g. locked byte range): flags `source_failed` and returns Err so the
///   compress pass aborts cleanly and retries without that single bad file.
struct ExactBigFileReader<R: std::io::Read> {
    inner: R,
    expected: u64,
    read_so_far: u64,
    progress: crate::synclog::Progress,
    source_failed: Arc<AtomicBool>,
}

impl<R: std::io::Read> std::io::Read for ExactBigFileReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        #[cfg(test)]
        run_test_big_file_read_hook();
        let remaining = self.expected.saturating_sub(self.read_so_far);
        if remaining == 0 {
            return Ok(0);
        }
        let cap = (remaining as usize).min(buf.len());
        match self.inner.read(&mut buf[..cap]) {
            Ok(0) => {
                // File shrank below its tar header size!
                self.source_failed.store(true, Ordering::SeqCst);
                Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    format!(
                        "file shrank while reading ({} < {} bytes)",
                        self.read_so_far, self.expected
                    ),
                ))
            }
            Ok(n) => {
                self.read_so_far += n as u64;
                self.progress.tick_bytes(n as u64);
                Ok(n)
            }
            Err(e) => {
                self.source_failed.store(true, Ordering::SeqCst);
                Err(e)
            }
        }
    }
}

/// Compress a source directory to a `.tar.zst`. Files are read in parallel batches
/// (rayon) and written to the tar stream in order. `prewalked` lets the caller
/// share the change-detection walk (one walk total).
#[cfg(test)]
pub fn compress_folder(
    source: &Path,
    dest: &Path,
    excluded: &[String],
    prewalked: Option<WalkResult>,
) -> (bool, Vec<String>) {
    let (ok, skipped, _written) = compress_folder_with_summary(source, dest, excluded, prewalked);
    (ok, skipped.into_iter().map(|s| s.rel_path).collect())
}

/// Same as `compress_folder`, also returning the exact ordered list of `(is_dir, byte_size)`
/// entries written so the caller can run `verify_archive_complete` before swapping.
fn compress_folder_with_summary(
    source: &Path,
    dest: &Path,
    excluded: &[String],
    prewalked: Option<WalkResult>,
) -> (bool, Vec<SkippedFile>, Vec<(bool, u64)>) {
    crate::synclog::clear_status(); // start clean — clear any stale status from a previous run
    let t_all = std::time::Instant::now();
    let label = source.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let progress = crate::synclog::Progress::new(&label);
    progress.set_phase(0); // walk

    let t_walk = std::time::Instant::now();
    let walked = match prewalked {
        Some(w) => w,
        None => match walk_tree_with_dirs(source, excluded) {
            Some(w) => w,
            None => { progress.finish(4); return (false, vec![], vec![]); } // M-1: stop set, no writer leaked
        },
    };
    let (files, dirs, total_bytes, count) =
        (walked.files, walked.dirs, walked.total_bytes, walked.file_count);
    let walk = t_walk.elapsed();
    progress.set_totals(count, total_bytes);
    progress.set_phase(1); // compress

    let threads = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(4);
    let heartbeat = progress.spawn_writer();

    let t_append = std::time::Instant::now();
    let mut skip_big_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut skipped_big: Vec<SkippedFile> = Vec::new();
    let final_ok;
    let mut final_skipped: Vec<SkippedFile> = Vec::new();
    let mut final_written: Vec<(bool, u64)> = Vec::new();
    let mut processed = 0usize;
    let mut flush = std::time::Duration::ZERO;

    // Optimistic streaming loop: in the normal case (including growing big files),
    // runs in a single pass with zero extra disk copy or RAM. Only if a big file
    // (> BIG_FILE) shrinks or hits a mid-file read error does it abort this pass,
    // add that one file to `skip_big_keys`, and rewrite the archive cleanly without it.
    loop {
        let file = match std::fs::File::create(dest) {
            Ok(f) => f,
            Err(_) => {
                final_ok = false;
                break;
            }
        };
        let writer = BufWriter::with_capacity(4 * 1024 * 1024, file);
        let mut encoder = match zstd::Encoder::new(writer, 1) {
            Ok(e) => e,
            Err(_) => {
                let _ = std::fs::remove_file(dest);
                final_ok = false;
                break;
            }
        };
        let _ = encoder.multithread(threads); // multi-threaded compression (zstd workers)
        let _ = encoder.include_checksum(true); // H3: frame checksum — bit rot fails LOUD, not silently
        let mut builder = tar::Builder::new(encoder.auto_finish());

        let mut pass_processed = 0usize;
        let mut pass_skipped: Vec<SkippedFile> = skipped_big.clone();
        let mut written_entries: Vec<(bool, u64)> = Vec::with_capacity(dirs.len() + files.len());
        let mut retry_bad_big: Option<(String, SkippedFile)> = None;
        let mut stream_corrupted = false;

        // Archive directory entries (preserves empty folders, folder marks, and folder dates).
        for d in &dirs {
            if d.rel.is_absolute()
                || d.rel
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::Prefix(_)))
            {
                crate::synclog::write(&format!(
                    "  [SKIP-DIR] {} (non-relative path)",
                    d.rel.display()
                ));
                continue;
            }
            let meta = EntryMeta {
                mtime: d.mtime,
                ctime: d.ctime,
                attrs: d.attrs,
            };
            let res = emit_pax_extensions(&mut builder, meta).and_then(|()| {
                let mut h = make_dir_header(d.mtime);
                builder.append_data(&mut h, &d.rel, std::io::empty())
            });
            if let Err(err) = res {
                crate::synclog::write(&format!(
                    "  [COMPRESS-ERR] failed writing dir '{}': {}",
                    d.rel.display(),
                    err
                ));
                stream_corrupted = true;
                break;
            }
            written_entries.push((true, 0));
        }

        'batches: for batch in chunk_by_bytes(&files, BATCH_BYTES, BATCH) {
            if stream_corrupted || retry_bad_big.is_some() {
                break;
            }
            let loaded: Vec<Option<std::io::Result<Vec<u8>>>> = batch
                .par_iter()
                .map(|e| {
                    if e.size > BIG_FILE {
                        None
                    } else {
                        let r = read_whole(&win32_fs_path(&e.path), e.size);
                        progress.tick_bytes(e.size);
                        Some(r)
                    }
                })
                .collect();

            for (e, data) in batch.iter().zip(loaded.into_iter()) {
                let rel_key = norm_rel_key(&e.rel);
                if skip_big_keys.contains(&rel_key) {
                    continue;
                }
                let size_opt = e.size_known.then_some(e.size);
                if e.rel.is_absolute()
                    || e.rel
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::Prefix(_)))
                {
                    let rel_s = e.rel.to_string_lossy().to_string();
                    crate::synclog::write(&format!("  [SKIP] {} (non-relative path)", rel_s));
                    pass_skipped.push(SkippedFile::from_path(rel_s, &e.path, size_opt));
                    continue;
                }
                let meta = EntryMeta {
                    mtime: e.mtime,
                    ctime: e.ctime,
                    attrs: e.attrs,
                };
                enum PreparedFile {
                    Buf(Vec<u8>),
                    Handle(std::fs::File, u64),
                }
                let prepared: std::io::Result<PreparedFile> = match data {
                    Some(Ok(buf)) => Ok(PreparedFile::Buf(buf)),
                    Some(Err(err)) => Err(err),
                    None => std::fs::File::open(&win32_fs_path(&e.path)).and_then(|f| {
                        let len = f.metadata()?.len();
                        Ok(PreparedFile::Handle(f, len))
                    }),
                };

                let prep = match prepared {
                    Ok(p) => p,
                    Err(_) => {
                        let rel_s = e.rel.to_string_lossy().to_string();
                        crate::synclog::write(&format!("  [SKIP] {} (locked/unreadable)", rel_s));
                        pass_skipped.push(SkippedFile::from_path(rel_s, &e.path, size_opt));
                        continue;
                    }
                };

                let source_failed = Arc::new(AtomicBool::new(false));
                let (entry_size, write_res): (u64, std::io::Result<()>) = match prep {
                    PreparedFile::Buf(buf) => {
                        let sz = buf.len() as u64;
                        let r = emit_pax_extensions(&mut builder, meta).and_then(|()| {
                            let mut h = make_header(sz, e.mtime);
                            let mut slice: &[u8] = buf.as_slice();
                            builder.append_data(&mut h, &e.rel, &mut slice)
                        });
                        (sz, r)
                    }
                    PreparedFile::Handle(f, len) => {
                        let r = emit_pax_extensions(&mut builder, meta).and_then(|()| {
                            let mut h = make_header(len, e.mtime);
                            let mut cr = ExactBigFileReader {
                                inner: f,
                                expected: len,
                                read_so_far: 0,
                                progress: progress.clone(),
                                source_failed: source_failed.clone(),
                            };
                            builder.append_data(&mut h, &e.rel, &mut cr)
                        });
                        (len, r)
                    }
                };

                match write_res {
                    Ok(()) => {
                        pass_processed += 1;
                        written_entries.push((false, entry_size));
                    }
                    Err(err) => {
                        if source_failed.load(Ordering::SeqCst) {
                            let rel_s = e.rel.to_string_lossy().to_string();
                            crate::synclog::write(&format!(
                                "  [SKIP] {} (changed/locked while reading: {}) — retrying archive without it",
                                rel_s, err
                            ));
                            retry_bad_big = Some((
                                rel_key,
                                SkippedFile::from_path(rel_s, &e.path, Some(entry_size)),
                            ));
                            break 'batches;
                        }
                        crate::synclog::write(&format!(
                            "  [COMPRESS-ERR] failed writing '{}': {}",
                            e.rel.display(),
                            err
                        ));
                        stream_corrupted = true;
                        break 'batches;
                    }
                }
            }
        }

        if let Some((bad_key, bad_skipped)) = retry_bad_big {
            drop(builder);
            let _ = std::fs::remove_file(dest);
            if skip_big_keys.insert(bad_key) {
                skipped_big.push(bad_skipped);
                continue;
            }
            // Should never happen (bad_key already skipped), guard against infinite loop.
            final_ok = false;
            final_skipped = pass_skipped;
            break;
        }

        progress.set_phase(2); // flush
        let t_flush = std::time::Instant::now();
        let mut ok = !stream_corrupted && builder.finish().is_ok();
        match builder.into_inner() {
            Ok(mut enc) => {
                if enc.flush().is_err() {
                    ok = false;
                }
            }
            Err(_) => ok = false,
        }
        flush = t_flush.elapsed();
        processed = pass_processed;
        final_ok = ok;
        final_skipped = pass_skipped;
        final_written = if ok { written_entries } else { Vec::new() };
        if !ok {
            let _ = std::fs::remove_file(dest);
        }
        break;
    }

    let append = t_append.elapsed();
    progress.finish(if final_ok { 3 } else { 4 });
    let _ = heartbeat.join();

    let mb = total_bytes as f64 / 1_048_576.0;
    let secs = append.as_secs_f64().max(0.001);
    crate::synclog::write(&format!(
        "  [PROFILE] {} files | {:.1} MB | walk={:.2}s | read+compress={:.2}s ({:.0} files/s, {:.1} MB/s) | flush={:.2}s | total={:.2}s | threads={}",
        count, mb, walk.as_secs_f64(), append.as_secs_f64(),
        processed as f64 / secs, mb / secs,
        flush.as_secs_f64(), t_all.elapsed().as_secs_f64(), threads
    ));
    (final_ok, final_skipped, final_written)
}

/// Classification of failures when reading/verifying an archive file.
#[derive(Debug)]
pub enum ArchiveReadError {
    /// Bytes were really read from the file and are wrong (bad magic, bad zstd stream/checksum,
    /// corrupt/truncated tar, unsafe path, or empty/cut-off file).
    Damaged(String),
    /// Windows returned an OS error opening or reading the archive file (cloud offline,
    /// drive disconnected, exclusive/byte-range lock, I/O error).
    CannotRead(String),
}

pub fn log_cannot_read(archive: &Path, err: &str) {
    let leaf_name = archive
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    crate::synclog::write(&format!("  [DECOMPRESS] CANNOT READ {} - {}", leaf_name, err));
}

fn log_damaged_archive(archive: &Path, err: &str) {
    let leaf_name = archive
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    crate::synclog::write(&format!("  [DECOMPRESS] DAMAGED ARCHIVE {} — {}", leaf_name, err));
}

fn take_source_read_error(read_err: &Arc<std::sync::Mutex<Option<String>>>) -> Option<String> {
    read_err.lock().ok().and_then(|g| g.clone())
}

/// Decide once whether a decoder/tar failure came from a real OS read error on the
/// archive `File` (`CannotRead`) or from corrupt/truncated bytes (`Damaged`).
fn classify_archive_error(
    read_err: &Arc<std::sync::Mutex<Option<String>>>,
    detail: String,
) -> ArchiveReadError {
    if let Some(os_err) = take_source_read_error(read_err) {
        ArchiveReadError::CannotRead(os_err)
    } else {
        ArchiveReadError::Damaged(detail)
    }
}

/// Drain a `zstd::Decoder` all the way to underlying EOF so zstd reads the frame
/// footer, verifies the 32-bit XXH64 content checksum (when present in the frame),
/// and catches any trailing corruption or truncation past the tar zero-blocks.
/// Old archives without a zstd checksum flag still drain cleanly and succeed.
fn drain_zstd_to_eof<R: std::io::Read>(dec: &mut R) -> Result<(), String> {
    std::io::copy(dec, &mut std::io::sink())
        .map(|_| ())
        .map_err(|e| format!("archive zstd checksum/EOF verification failed: {}", e))
}

/// Verify that a `.tar.zst` archive is readable end-to-end (every tar entry + zstd
/// frame checksum to EOF) without writing any files. Uses the same `CountingReader`
/// as `unpack_fresh` so OS read errors are classified as `CannotRead`, never `Damaged`.
pub fn verify_archive_readable(archive_path: &Path) -> Result<(), ArchiveReadError> {
    let f = std::fs::File::open(archive_path)
        .map_err(|e| ArchiveReadError::CannotRead(e.to_string()))?;
    let bytes_read = Arc::new(AtomicU64::new(0));
    let (counting, read_err) = CountingReader::new(f, bytes_read.clone());
    let buf_file = std::io::BufReader::with_capacity(1024 * 1024, counting);
    let dec = zstd::Decoder::new(buf_file)
        .map_err(|e| classify_archive_error(&read_err, format!("zstd decoder init: {}", e)))?;
    let mut tar = tar::Archive::new(dec);
    let mut buf = vec![0u8; RETIRE_STREAM_BUF_BYTES];

    {
        let entries = tar
            .entries()
            .map_err(|e| classify_archive_error(&read_err, format!("read tar entries: {}", e)))?;
        for (idx, entry_res) in entries.enumerate() {
            let mut entry = entry_res.map_err(|e| {
                classify_archive_error(&read_err, format!("corrupt tar entry #{}: {}", idx, e))
            })?;
            let header_size = entry.size();
            let mut actual_bytes = 0u64;
            loop {
                let n = entry.read(&mut buf).map_err(|e| {
                    classify_archive_error(&read_err, format!("read error in entry #{}: {}", idx, e))
                })?;
                if n == 0 {
                    break;
                }
                actual_bytes += n as u64;
            }
            if actual_bytes != header_size {
                return Err(classify_archive_error(
                    &read_err,
                    format!(
                        "truncated entry #{}: expected {} bytes, got {}",
                        idx, header_size, actual_bytes
                    ),
                ));
            }
        }
    }

    let mut dec = tar.into_inner();
    drain_zstd_to_eof(&mut dec).map_err(|e| classify_archive_error(&read_err, e))?;
    if let Some(os_err) = take_source_read_error(&read_err) {
        return Err(ArchiveReadError::CannotRead(os_err));
    }
    if bytes_read.load(Ordering::Relaxed) == 0 {
        return Err(ArchiveReadError::Damaged(
            "archive file is empty (0 bytes)".into(),
        ));
    }
    Ok(())
}

/// Verify a snapshot archive before Preview launches 7-Zip/WinRAR: logs the exact
/// technical reason and returns the customer-facing message on error.
pub fn verify_archive_for_preview(
    archive: &Path,
    source: &str,
    snapshot_dir: &Path,
) -> Result<(), String> {
    match verify_archive_readable(archive) {
        Ok(()) => Ok(()),
        Err(ArchiveReadError::CannotRead(tech)) => {
            log_cannot_read(archive, &tech);
            Err(unreadable_backup_message())
        }
        Err(ArchiveReadError::Damaged(tech)) => {
            log_damaged_archive(archive, &tech);
            Err(damaged_backup_message(source, Some(snapshot_dir)))
        }
    }
}

/// Read the entire archive back (zstd frame checksum + every tar entry to EOF)
/// and prove entry count, entry types, and every file's byte size match what
/// `compress_folder_with_summary` wrote. Must pass BEFORE any swap.
fn verify_archive_complete(archive_path: &Path, expected: &[(bool, u64)]) -> Result<(), String> {
    let f = std::fs::File::open(archive_path)
        .map_err(|e| format!("open archive for verification: {}", e))?;
    let buf_file = std::io::BufReader::with_capacity(1024 * 1024, f);
    let dec = zstd::Decoder::new(buf_file)
        .map_err(|e| format!("zstd decoder init during verification: {}", e))?;
    let mut tar = tar::Archive::new(dec);
    let mut buf = vec![0u8; RETIRE_STREAM_BUF_BYTES];
    let mut idx = 0usize;

    {
        let entries = tar
            .entries()
            .map_err(|e| format!("read tar entries during verification: {}", e))?;
        for entry_res in entries {
            let mut entry =
                entry_res.map_err(|e| format!("corrupt tar entry #{} during verification: {}", idx, e))?;
            if idx >= expected.len() {
                return Err(format!(
                    "archive has more entries than written (expected {}, saw extra entry #{})",
                    expected.len(),
                    idx + 1
                ));
            }
            let (exp_is_dir, exp_size) = expected[idx];
            let etype = entry.header().entry_type();
            if etype.is_dir() != exp_is_dir {
                return Err(format!(
                    "entry #{} type mismatch (expected dir={}, got dir={})",
                    idx,
                    exp_is_dir,
                    etype.is_dir()
                ));
            }
            let header_size = entry.size();
            let mut actual_bytes = 0u64;
            loop {
                let n = entry
                    .read(&mut buf)
                    .map_err(|e| format!("read error in archive entry #{}: {}", idx, e))?;
                if n == 0 {
                    break;
                }
                actual_bytes += n as u64;
            }
            if actual_bytes != header_size || actual_bytes != exp_size {
                return Err(format!(
                    "entry #{} size mismatch: expected {} bytes, header {}, actual {}",
                    idx, exp_size, header_size, actual_bytes
                ));
            }
            idx += 1;
        }
    }

    if idx != expected.len() {
        return Err(format!(
            "archive entry count mismatch: expected {}, got {}",
            expected.len(),
            idx
        ));
    }

    // Drain any trailing zero-blocks so zstd verifies the final frame checksum to EOF.
    let mut dec = tar.into_inner();
    drain_zstd_to_eof(&mut dec)?;
    Ok(())
}

/// Decompress a .tar.zst file to a destination directory
/// Atomic extraction: decompress to a TEMP dir first.
/// Only on FULL success: merge into destination (overwrite existing).
/// On ANY failure: discard temp, destination completely untouched.
/// This guarantees no partial restores — ever.

/// Wrapper around the raw archive `File` that counts bytes read for progress tracking
/// AND remembers the first real OS read error before `zstd`/`tar` can wrap or lose it.
struct CountingReader {
    inner: std::fs::File,
    counter: Arc<AtomicU64>,
    read_err: Arc<std::sync::Mutex<Option<String>>>,
}

impl CountingReader {
    fn new(inner: std::fs::File, counter: Arc<AtomicU64>) -> (Self, Arc<std::sync::Mutex<Option<String>>>) {
        let read_err = Arc::new(std::sync::Mutex::new(None));
        (
            Self {
                inner,
                counter,
                read_err: read_err.clone(),
            },
            read_err,
        )
    }
}

impl std::io::Read for CountingReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.inner.read(buf) {
            Ok(n) => {
                self.counter.fetch_add(n as u64, Ordering::Relaxed);
                Ok(n)
            }
            Err(e) => {
                if e.kind() != std::io::ErrorKind::Interrupted {
                    if let Ok(mut slot) = self.read_err.lock() {
                        if slot.is_none() {
                            *slot = Some(e.to_string());
                        }
                    }
                }
                Err(e)
            }
        }
    }
}

/// Prefix long absolute drive paths (>= 248 chars) with `\\?\` on Windows so
/// file creation and metadata APIs succeed even when LongPathsEnabled is off.
#[cfg(windows)]
fn win32_fs_path(path: &Path) -> PathBuf {
    let s = path.as_os_str().to_string_lossy();
    if s.len() >= 248
        && !s.starts_with(r"\\?\")
        && !s.starts_with(r"\\.\")
        && s.as_bytes().get(1) == Some(&b':')
        && !path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        PathBuf::from(format!(r"\\?\{}", s.replace('/', "\\")))
    } else {
        path.to_path_buf()
    }
}

#[cfg(not(windows))]
fn win32_fs_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

#[cfg(windows)]
fn path_to_wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    win32_fs_path(path)
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// The 4 user-meaningful Windows attribute marks preserved across backup/restore
/// (matching LRGEX Compress `PRESERVED_ATTRS`).
#[cfg(windows)]
const SETTABLE_FILE_ATTRS: u32 = {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY,
        FILE_ATTRIBUTE_SYSTEM,
    };
    FILE_ATTRIBUTE_READONLY
        | FILE_ATTRIBUTE_HIDDEN
        | FILE_ATTRIBUTE_SYSTEM
        | FILE_ATTRIBUTE_ARCHIVE
};

#[cfg(not(windows))]
const SETTABLE_FILE_ATTRS: u32 = 0;

/// Normalize the 4 preserved Windows attribute bits on `path` via read-modify-write,
/// preserving non-owned bits like `DIRECTORY` or `NOT_CONTENT_INDEXED`.
#[cfg(windows)]
fn set_file_attrs(path: &Path, attrs: u32) -> Result<(), String> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_NORMAL, INVALID_FILE_ATTRIBUTES,
    };
    let wide = path_to_wide(path);
    let cur = unsafe { GetFileAttributesW(wide.as_ptr()) };
    let desired = if cur == INVALID_FILE_ATTRIBUTES {
        attrs & SETTABLE_FILE_ATTRS
    } else {
        (cur & !SETTABLE_FILE_ATTRS) | (attrs & SETTABLE_FILE_ATTRS)
    };
    let eff = if desired == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        desired
    };
    let ok = unsafe { SetFileAttributesW(wide.as_ptr(), eff) };
    if ok == 0 {
        Err(format!(
            "SetFileAttributesW('{}'): {}",
            path.display(),
            std::io::Error::last_os_error()
        ))
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn set_file_attrs(_path: &Path, _attrs: u32) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
fn secs_to_100ns_i64(secs: u64) -> i64 {
    if secs == 0 {
        return 0;
    }
    const EPOCH_DIFF: u64 = 11_644_473_600;
    secs.saturating_add(EPOCH_DIFF)
        .saturating_mul(10_000_000) as i64
}

/// Apply mtime, ctime, and Windows attributes to an open file handle in ONE
/// `SetFileInformationByHandle(FileBasicInfo)` call (no second CreateFile open).
/// `mtime == 0` / `ctime == 0` / `attrs == None` leave that field untouched.
#[cfg(windows)]
fn apply_file_meta_handle(
    handle: windows_sys::Win32::Foundation::HANDLE,
    mtime: u64,
    ctime: u64,
    attrs: Option<u32>,
) -> Result<(), String> {
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, SetFileInformationByHandle, FILE_ATTRIBUTE_NORMAL, FILE_BASIC_INFO,
    };
    if mtime == 0 && ctime == 0 && attrs.is_none() {
        return Ok(());
    }
    let file_attributes = match attrs {
        None => 0, // 0 = leave unchanged in FILE_BASIC_INFO
        Some(a) => {
            let masked = a & SETTABLE_FILE_ATTRS;
            if masked == 0 {
                FILE_ATTRIBUTE_NORMAL
            } else {
                masked
            }
        }
    };
    let info = FILE_BASIC_INFO {
        CreationTime: secs_to_100ns_i64(ctime),
        LastAccessTime: 0,
        LastWriteTime: secs_to_100ns_i64(mtime),
        ChangeTime: 0,
        FileAttributes: file_attributes,
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            handle,
            FileBasicInfo,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        Err(format!(
            "SetFileInformationByHandle: {}",
            std::io::Error::last_os_error()
        ))
    } else {
        Ok(())
    }
}

/// Apply mtime, ctime, and normalized Windows attributes to a directory (or path
/// without an already-open handle). Uses `FILE_WRITE_ATTRIBUTES` +
/// `FILE_FLAG_BACKUP_SEMANTICS` so it succeeds on directories and read-only items.
#[cfg(windows)]
fn apply_dir_meta_path(
    path: &Path,
    mtime: u64,
    ctime: u64,
    attrs: Option<u32>,
) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FileBasicInfo, GetFileAttributesW, SetFileInformationByHandle,
        FILE_ATTRIBUTE_NORMAL, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, INVALID_FILE_ATTRIBUTES,
        OPEN_EXISTING,
    };
    if mtime == 0 && ctime == 0 && attrs.is_none() {
        return Ok(());
    }
    let wide = path_to_wide(path);
    let file_attributes = match attrs {
        None => 0,
        Some(a) => {
            let cur = unsafe { GetFileAttributesW(wide.as_ptr()) };
            let desired = if cur == INVALID_FILE_ATTRIBUTES {
                a & SETTABLE_FILE_ATTRS
            } else {
                (cur & !SETTABLE_FILE_ATTRS) | (a & SETTABLE_FILE_ATTRS)
            };
            if desired == 0 {
                FILE_ATTRIBUTE_NORMAL
            } else {
                desired
            }
        }
    };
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
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return Err(format!(
            "CreateFileW('{}'): {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    let info = FILE_BASIC_INFO {
        CreationTime: secs_to_100ns_i64(ctime),
        LastAccessTime: 0,
        LastWriteTime: secs_to_100ns_i64(mtime),
        ChangeTime: 0,
        FileAttributes: file_attributes,
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            h,
            FileBasicInfo,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    let err = std::io::Error::last_os_error();
    unsafe {
        CloseHandle(h);
    }
    if ok == 0 {
        Err(format!(
            "SetFileInformationByHandle('{}'): {}",
            path.display(),
            err
        ))
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn apply_dir_meta_path(
    _path: &Path,
    _mtime: u64,
    _ctime: u64,
    _attrs: Option<u32>,
) -> Result<(), String> {
    Ok(())
}

/// Apply deferred directory marks and dates deepest-first (children before parents).
/// Rule 8: any failure is logged (rate-limited) and never fails the restore.
fn apply_deferred_dir_meta(root: &Path, dirs: &[DeferredDirMeta]) {
    if dirs.is_empty() {
        return;
    }
    let mut order: Vec<usize> = (0..dirs.len()).collect();
    order.sort_by(|&a, &b| {
        dirs[b]
            .rel
            .components()
            .count()
            .cmp(&dirs[a].rel.components().count())
    });
    let mut warn_count = 0usize;
    for idx in order {
        let d = &dirs[idx];
        let full = root.join(&d.rel);
        if let Err(e) = apply_dir_meta_path(&full, d.mtime, d.ctime, d.attrs) {
            warn_count += 1;
            if warn_count <= 10 {
                crate::synclog::write(&format!(
                    "  [META-WARN] could not restore folder marks/dates for '{}': {}",
                    d.rel.display(),
                    e
                ));
            }
        }
    }
    if warn_count > 10 {
        crate::synclog::write(&format!(
            "  [META-WARN] {} additional folder metadata warning(s) suppressed",
            warn_count - 10
        ));
    }
}

/// Mark a staging directory HIDDEN (note: FILE_ATTRIBUTE_TEMPORARY is invalid on
/// directories and causes SetFileAttributesW to fail silently). Cleared/restored
/// to the original destination folder attributes right before the swap.
#[cfg(windows)]
fn mark_hidden(dir: &Path) {
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
    let _ = set_file_attrs(dir, FILE_ATTRIBUTE_HIDDEN);
}

#[cfg(not(windows))]
fn mark_hidden(_dir: &Path) {}

/// Fast O(1) check whether two paths point to the exact same NTFS file (hard link).
#[cfg(windows)]
fn same_ntfs_file(a: &Path, b: &Path) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let (Ok(fa), Ok(fb)) = (
        std::fs::File::open(&win32_fs_path(a)),
        std::fs::File::open(&win32_fs_path(b)),
    ) else {
        return false;
    };
    let mut ia: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let mut ib: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok_a = unsafe { GetFileInformationByHandle(fa.as_raw_handle() as _, &mut ia) };
    let ok_b = unsafe { GetFileInformationByHandle(fb.as_raw_handle() as _, &mut ib) };
    ok_a != 0
        && ok_b != 0
        && ia.dwVolumeSerialNumber == ib.dwVolumeSerialNumber
        && ia.nFileIndexHigh == ib.nFileIndexHigh
        && ia.nFileIndexLow == ib.nFileIndexLow
}

#[cfg(not(windows))]
fn same_ntfs_file(_a: &Path, _b: &Path) -> bool {
    false
}

/// Remove a directory tree safely even when it contains read-only files or
/// symlinks/junctions (never follows links into their targets).
pub(crate) fn remove_tree_readonly_safe(path: &Path) {
    let fs_root = win32_fs_path(path);
    if !fs_root.exists() && std::fs::symlink_metadata(&fs_root).is_err() {
        return;
    }
    fn clear_ro(p: &Path) {
        let fp = win32_fs_path(p);
        let Ok(meta) = std::fs::symlink_metadata(&fp) else {
            return;
        };
        if meta.file_type().is_symlink() {
            return;
        }
        if meta.permissions().readonly() {
            let mut perm = meta.permissions();
            perm.set_readonly(false);
            let _ = std::fs::set_permissions(&fp, perm);
        }
        if meta.file_type().is_dir() {
            if let Ok(rd) = std::fs::read_dir(&fp) {
                for entry in rd.flatten() {
                    clear_ro(&entry.path());
                }
            }
        }
    }
    clear_ro(&fs_root);
    let _ = std::fs::remove_dir_all(&fs_root);
}

/// Create a Windows NTFS directory junction directly via `DeviceIoControl(FSCTL_SET_REPARSE_POINT)`
/// without invoking `cmd.exe` (immune to `&`, `%`, `^`, command injection, and requires no admin).
#[cfg(windows)]
pub(crate) fn create_directory_junction(link_path: &Path, target: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            hdevice: windows_sys::Win32::Foundation::HANDLE,
            dwiocontrolcode: u32,
            lpinbuffer: *const std::ffi::c_void,
            ninbuffersize: u32,
            lpoutbuffer: *mut std::ffi::c_void,
            noutbuffersize: u32,
            lpbytesreturned: *mut u32,
            lpoverlapped: *mut std::ffi::c_void,
        ) -> i32;
    }

    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

    let target_str = target.to_string_lossy();
    let clean_target = target_str.strip_prefix(r"\\?\").unwrap_or(&target_str);
    let substitute_str = format!(r"\??\{}", clean_target);

    let sub_u16: Vec<u16> = std::ffi::OsStr::new(&substitute_str).encode_wide().collect();
    let print_u16: Vec<u16> = std::ffi::OsStr::new(clean_target).encode_wide().collect();

    let sub_bytes = (sub_u16.len() * 2) as u16;
    let print_bytes = (print_u16.len() * 2) as u16;
    let reparse_data_len: u16 = 8u16
        .checked_add(sub_bytes)
        .and_then(|v| v.checked_add(2))
        .and_then(|v| v.checked_add(print_bytes))
        .and_then(|v| v.checked_add(2))
        .ok_or_else(|| format!("junction target path too long: '{}'", clean_target))?;

    let mut buf: Vec<u8> = Vec::with_capacity(8 + reparse_data_len as usize);
    buf.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buf.extend_from_slice(&reparse_data_len.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // Reserved
    buf.extend_from_slice(&0u16.to_le_bytes()); // SubstituteNameOffset
    buf.extend_from_slice(&sub_bytes.to_le_bytes());
    buf.extend_from_slice(&(sub_bytes + 2).to_le_bytes()); // PrintNameOffset
    buf.extend_from_slice(&print_bytes.to_le_bytes());
    for w in &sub_u16 {
        buf.extend_from_slice(&w.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());
    for w in &print_u16 {
        buf.extend_from_slice(&w.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());

    std::fs::create_dir_all(link_path)
        .map_err(|e| format!("create junction dir '{}': {}", link_path.display(), e))?;

    let link_wide: Vec<u16> = link_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe {
        CreateFileW(
            link_wide.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        let err = std::io::Error::last_os_error();
        let _ = std::fs::remove_dir(link_path);
        return Err(format!("open junction dir '{}': {}", link_path.display(), err));
    }

    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_REPARSE_POINT,
            buf.as_ptr() as *const std::ffi::c_void,
            buf.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    let last_err = std::io::Error::last_os_error();
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 {
        let _ = std::fs::remove_dir(link_path);
        return Err(format!(
            "set junction reparse point on '{}': {}",
            link_path.display(),
            last_err
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn recreate_link(link_path: &Path, target: &Path, is_junction: bool, is_dir_link: bool) -> Result<(), String> {
    if let Some(parent) = link_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create parent for link '{}': {}", link_path.display(), e))?;
    }
    let target_str = target.to_string_lossy();
    let clean_target = target_str.strip_prefix(r"\\?\").unwrap_or(&target_str);

    if is_junction {
        return create_directory_junction(link_path, Path::new(clean_target));
    }
    if is_dir_link {
        if let Err(e) = std::os::windows::fs::symlink_dir(clean_target, link_path) {
            if e.raw_os_error() == Some(1314) {
                return create_directory_junction(link_path, Path::new(clean_target));
            }
            return Err(format!("symlink_dir failed for '{}': {}", link_path.display(), e));
        }
        return Ok(());
    }
    std::os::windows::fs::symlink_file(clean_target, link_path)
        .map_err(|e| format!("symlink_file failed for '{}': {}", link_path.display(), e))
}

#[cfg(not(windows))]
fn recreate_link(link_path: &Path, target: &Path, _is_junction: bool, _is_dir_link: bool) -> Result<(), String> {
    if let Some(parent) = link_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::os::unix::fs::symlink(target, link_path).map_err(|e| e.to_string())
}

#[derive(Debug)]
enum UnpackError {
    /// Archive itself is damaged (bad zstd frame/checksum, corrupt/truncated tar, unsafe path, empty).
    /// Never retry without metadata — retrying will fail identically.
    DamagedArchive(String),
    /// Windows returned an OS error opening or reading the archive file (locked, offline, drive gone).
    /// Never retry without metadata and never report as damaged.
    CannotRead(String),
    /// Destination filesystem error (e.g. FAT32 pre-1980 dates, disk full, permission).
    Destination(String),
}

impl UnpackError {
    fn from_archive_err(e: ArchiveReadError) -> Self {
        match e {
            ArchiveReadError::Damaged(s) => UnpackError::DamagedArchive(s),
            ArchiveReadError::CannotRead(s) => UnpackError::CannotRead(s),
        }
    }

    fn detail(&self) -> &str {
        match self {
            UnpackError::DamagedArchive(s)
            | UnpackError::CannotRead(s)
            | UnpackError::Destination(s) => s,
        }
    }
}

/// ONE customer-facing message when Windows cannot open or read the backup file.
pub fn unreadable_backup_message() -> String {
    "This backup could not be read. Nothing was changed. Check your internet or the drive and try again.".into()
}

/// True if `_versions/<key>/` contains at least one version directory other than `exclude_dir`.
fn has_other_version(source: &str, exclude_dir: Option<&Path>) -> bool {
    let versions_dir = config::trash_path_for(source);
    let Ok(rd) = std::fs::read_dir(&versions_dir) else {
        return false;
    };
    let exclude_lc = exclude_dir.map(|p| p.to_string_lossy().to_lowercase());
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if let Some(ref ex) = exclude_lc {
            if path.to_string_lossy().to_lowercase() == *ex {
                continue;
            }
        }
        return true;
    }
    false
}

/// ONE customer-facing message for any damaged backup across window, `lr`, auto-restore,
/// version restore, and Preview. Omits "Try an older version." when no other version exists.
pub fn damaged_backup_message(source: &str, exclude_dir: Option<&Path>) -> String {
    if has_other_version(source, exclude_dir) {
        "This backup is damaged. Nothing was changed. Try an older version.".into()
    } else {
        "This backup is damaged. Nothing was changed.".into()
    }
}

/// Unpack an archive into dest with a FRESH decoder (the zstd stream is
/// single-use). `preserve_mtime=false` for the legacy/FAT32 fallback.
/// Restores mtime, `SCHILY.creationtime`, and `LRGEX.fileattr` on files in a single
/// handle call, and returns deferred directory metadata to apply deepest-first after
/// all children (including PC-only kept files) are in place.
/// Handles symlinks/junctions safely without requiring admin privileges.
/// Drains the zstd decoder to EOF so frame checksums and trailing bytes are verified
/// before any caller swaps files into place.
fn unpack_fresh(
    archive: &Path,
    dest: &Path,
    preserve_mtime: bool,
    bytes_read: Arc<AtomicU64>,
) -> Result<Vec<DeferredDirMeta>, UnpackError> {
    use std::path::Component;

    bytes_read.store(0, Ordering::Relaxed);
    let f = std::fs::File::open(archive).map_err(|e| UnpackError::CannotRead(e.to_string()))?;
    let (counting_file, read_err) = CountingReader::new(f, bytes_read.clone());
    let decoder = zstd::Decoder::new(counting_file)
        .map_err(|e| UnpackError::from_archive_err(classify_archive_error(&read_err, e.to_string())))?;
    let mut tar = tar::Archive::new(decoder);

    let mut dir_cache: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    dir_cache.insert(dest.to_path_buf());
    let mut dir_meta_todo: Vec<DeferredDirMeta> = Vec::new();
    let mut copy_buf = vec![0u8; RETIRE_STREAM_BUF_BYTES];
    let mut meta_warn_count = 0usize;

    {
        let entries = tar.entries().map_err(|e| {
            UnpackError::from_archive_err(classify_archive_error(&read_err, e.to_string()))
        })?;

        for entry_res in entries {
            let mut entry = entry_res.map_err(|e| {
                UnpackError::from_archive_err(classify_archive_error(&read_err, e.to_string()))
            })?;
            let rel = entry
                .path()
                .map_err(|e| {
                    UnpackError::from_archive_err(classify_archive_error(&read_err, e.to_string()))
                })?
                .into_owned();
            if rel.is_absolute()
                || rel
                    .components()
                    .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_)))
            {
                return Err(UnpackError::DamagedArchive(format!(
                    "unsafe path in archive: {}",
                    rel.display()
                )));
            }

            let etype = entry.header().entry_type();
            let mtime = if preserve_mtime {
                entry.header().mtime().unwrap_or(0)
            } else {
                0
            };
            let (ctime_raw, attrs) = read_pax_meta(&mut entry);
            let ctime = if preserve_mtime { ctime_raw } else { 0 };

            if etype.is_symlink() {
                let target = entry
                    .link_name()
                    .map_err(|e| {
                        UnpackError::from_archive_err(classify_archive_error(
                            &read_err,
                            e.to_string(),
                        ))
                    })?
                    .ok_or_else(|| {
                        UnpackError::DamagedArchive(format!(
                            "missing link target for '{}'",
                            rel.display()
                        ))
                    })?
                    .into_owned();
                let dst_link = dest.join(&rel);
                let is_dir_target = target.is_dir() || entry.header().mode().ok() == Some(0o777);
                recreate_link(&dst_link, &target, is_dir_target, false)
                    .map_err(UnpackError::Destination)?;
            } else if etype.is_dir() {
                let dst_dir = dest.join(&rel);
                if dir_cache.insert(dst_dir.clone()) {
                    std::fs::create_dir_all(&win32_fs_path(&dst_dir)).map_err(|e| {
                        UnpackError::Destination(format!(
                            "create dir '{}': {}",
                            rel.display(),
                            e
                        ))
                    })?;
                }
                dir_meta_todo.push(DeferredDirMeta {
                    rel,
                    mtime,
                    ctime,
                    attrs,
                });
            } else if etype.is_file() {
                let dst = dest.join(&rel);
                if let Some(parent) = dst.parent() {
                    if dir_cache.insert(parent.to_path_buf()) {
                        std::fs::create_dir_all(&win32_fs_path(parent)).map_err(|e| {
                            UnpackError::Destination(format!(
                                "create parent for '{}': {}",
                                rel.display(),
                                e
                            ))
                        })?;
                    }
                }
                let dst_fs = win32_fs_path(&dst);
                let mut out_file = match std::fs::File::create(&dst_fs) {
                    Ok(f) => f,
                    Err(_) => {
                        // In case a duplicate archive entry overwrites an earlier read-only copy.
                        let _ = set_file_attrs(&dst, 0);
                        std::fs::File::create(&dst_fs).map_err(|e| {
                            UnpackError::Destination(format!("create '{}': {}", rel.display(), e))
                        })?
                    }
                };
                let expected_size = entry.size();
                let mut written = 0u64;
                loop {
                    let n = entry.read(&mut copy_buf).map_err(|e| {
                        UnpackError::from_archive_err(classify_archive_error(
                            &read_err,
                            format!("read '{}': {}", rel.display(), e),
                        ))
                    })?;
                    if n == 0 {
                        break;
                    }
                    out_file.write_all(&copy_buf[..n]).map_err(|e| {
                        UnpackError::Destination(format!("write '{}': {}", rel.display(), e))
                    })?;
                    written += n as u64;
                }
                if written != expected_size {
                    return Err(UnpackError::from_archive_err(classify_archive_error(
                        &read_err,
                        format!(
                            "truncated entry '{}': expected {} bytes, got {}",
                            rel.display(),
                            expected_size,
                            written
                        ),
                    )));
                }

                #[cfg(windows)]
                {
                    use std::os::windows::io::AsRawHandle;
                    let raw = out_file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
                    if let Err(e) = apply_file_meta_handle(raw, mtime, ctime, attrs) {
                        meta_warn_count += 1;
                        if meta_warn_count <= 10 {
                            crate::synclog::write(&format!(
                                "  [META-WARN] could not restore marks/dates for '{}': {}",
                                rel.display(),
                                e
                            ));
                        }
                    }
                }
            }
        }
    }

    // Read the zstd decoder all the way to underlying EOF so zstd verifies the frame
    // checksum (when present) and rejects any trailing corruption before any swap.
    let mut decoder = tar.into_inner();
    drain_zstd_to_eof(&mut decoder)
        .map_err(|e| UnpackError::from_archive_err(classify_archive_error(&read_err, e)))?;
    if let Some(os_err) = take_source_read_error(&read_err) {
        return Err(UnpackError::CannotRead(os_err));
    }
    if bytes_read.load(Ordering::Relaxed) == 0 {
        return Err(UnpackError::DamagedArchive(
            "archive file is empty (0 bytes)".into(),
        ));
    }

    if meta_warn_count > 10 {
        crate::synclog::write(&format!(
            "  [META-WARN] {} additional file metadata warning(s) suppressed",
            meta_warn_count - 10
        ));
    }

    Ok(dir_meta_todo)
}

fn new_staging_dir(dest: &Path) -> PathBuf {
    let temp_dir = dest
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join(format!(".lrgex_restore_{}_{}", std::process::id(), {
            use std::sync::atomic::{AtomicU64, Ordering};
            static SEQ: AtomicU64 = AtomicU64::new(0);
            SEQ.fetch_add(1, Ordering::SeqCst)
        }));
    remove_tree_readonly_safe(&temp_dir);
    let _ = std::fs::create_dir_all(&temp_dir);
    mark_hidden(&temp_dir);
    temp_dir
}

fn unpack_into_staging(archive: &Path, temp_dir: &Path) -> Result<Vec<DeferredDirMeta>, UnpackError> {
    let arch_size = std::fs::metadata(archive).map(|m| m.len()).unwrap_or(0);
    let leaf_name = archive
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    crate::synclog::write(&format!(
        "  [DECOMPRESS] {} size={} bytes",
        leaf_name, arch_size
    ));

    let bytes_read = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    if arch_size >= 1_048_576 {
        let stop_clone = stop.clone();
        let bytes_clone = bytes_read.clone();
        let total = arch_size;
        let leaf_clone = leaf_name.clone();
        std::thread::spawn(move || {
            while !stop_clone.load(Ordering::Relaxed) {
                let read = bytes_clone.load(Ordering::Relaxed);
                let pct = if total > 0 { (read * 100 / total).min(100) } else { 0 };
                let read_mb = read as f64 / 1048576.0;
                let total_mb = total as f64 / 1048576.0;
                crate::synclog::write_progress(&format!(
                    "Decompressing {} - {:.0}/{:.0} MB ({}%)",
                    leaf_clone, read_mb, total_mb, pct
                ));
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        });
    }

    // Unpack with a FRESH decoder per attempt — the zstd stream is consumed
    // by the first unpack and cannot be replayed.
    // Only retry without metadata on destination errors (e.g. FAT32 pre-1980 dates);
    // NEVER retry when the archive itself is damaged (bad checksum / corrupt stream).
    let mut unpack_result = unpack_fresh(archive, temp_dir, true, bytes_read.clone());
    if matches!(unpack_result, Err(UnpackError::Destination(_))) {
        // LEGACY-ARCHIVE FALLBACK: pre-v1.7 archives carry mtime=0 (1970)
        // which FAT32 rejects (pre-1980 impossible). Retry WITHOUT metadata —
        // content is what matters; a failed restore is worse than lost dates.
        crate::synclog::write(
            "  [DECOMPRESS] retry without metadata (legacy archive / FAT32 destination)",
        );
        remove_tree_readonly_safe(temp_dir);
        let _ = std::fs::create_dir_all(temp_dir);
        mark_hidden(temp_dir);
        unpack_result = unpack_fresh(archive, temp_dir, false, bytes_read.clone());
    }
    stop.store(true, Ordering::Relaxed);
    crate::synclog::write_progress("");

    let dir_meta = match unpack_result {
        Ok(dm) => dm,
        Err(UnpackError::CannotRead(tech)) => {
            log_cannot_read(archive, &tech);
            return Err(UnpackError::CannotRead(tech));
        }
        Err(UnpackError::DamagedArchive(tech)) => {
            log_damaged_archive(archive, &tech);
            return Err(UnpackError::DamagedArchive(tech));
        }
        Err(e) => return Err(e),
    };
    let ec = std::fs::read_dir(temp_dir).map(|d| d.count()).unwrap_or(0);
    crate::synclog::write(&format!(
        "  [DECOMPRESS] unpack OK - {} entries, {} bytes archive",
        ec, arch_size
    ));
    Ok(dir_meta)
}

/// Pure archive unpack into `dest` (used by unit unpack tests).
/// Every real customer restore goes through `restore_payload_safe` (one swap path only).
#[cfg(test)]
pub fn decompress_archive(archive: &Path, dest: &Path) -> (bool, String) {
    if let Err(e) = std::fs::create_dir_all(dest) {
        return (false, format!("cannot create destination: {}", e));
    }
    match unpack_into_staging(archive, dest) {
        Ok(dir_meta) => {
            apply_deferred_dir_meta(dest, &dir_meta);
            (true, String::new())
        }
        Err(e) => {
            remove_tree_readonly_safe(dest);
            (false, format!("extract failed: {}", e.detail()))
        }
    }
}

/// Extract a snapshot archive for Preview (Explorer fallback): removes `dest` on any
/// failure so no temporary folder stays, and returns the exact customer-facing message
/// when the archive is damaged.
pub fn extract_archive_for_preview(
    archive: &Path,
    dest: &Path,
    source: &str,
    snapshot_dir: &Path,
) -> Result<(), String> {
    remove_tree_readonly_safe(dest);
    std::fs::create_dir_all(dest).map_err(|e| format!("cannot create preview folder: {}", e))?;
    match unpack_into_staging(archive, dest) {
        Ok(dir_meta) => {
            apply_deferred_dir_meta(dest, &dir_meta);
            Ok(())
        }
        Err(UnpackError::CannotRead(_)) => {
            remove_tree_readonly_safe(dest);
            Err(unreadable_backup_message())
        }
        Err(UnpackError::DamagedArchive(_)) => {
            remove_tree_readonly_safe(dest);
            Err(damaged_backup_message(source, Some(snapshot_dir)))
        }
        Err(e) => {
            remove_tree_readonly_safe(dest);
            Err(format!("Preview failed: {}", e.detail()))
        }
    }
}

// compute_stats removed — merged into walk_tree (single shared walk for change-detection + compression)

/// Read stored source stats from sidecar file
fn read_stored_stats(sidecar: &Path) -> (u64, usize) {
    // NEW manifest format: "manifest:<json>". OLD format: "size,count".
    // For stats purposes we only need totals — hash path handled separately.
    std::fs::read_to_string(sidecar)
        .ok()
        .and_then(|s| {
            let s = s.trim();
            if let Some(json) = s.strip_prefix("manifest:") {
                // New format: parse totals from the manifest JSON
                parse_manifest_totals(json)
            } else {
                let parts: Vec<&str> = s.split(',').collect();
                if parts.len() == 2 {
                    Some((parts[0].parse().ok()?, parts[1].parse().ok()?))
                } else {
                    None
                }
            }
        })
        .unwrap_or((u64::MAX, usize::MAX))
}

// ==================== CONTENT-HASH MANIFEST ====================
// Per-file manifest for content-based change detection. Catches same-size
// modifications that (size, count) stats miss (e.g. "AAAAAA" -> "BBBBBB").
//
// Design rules:
// 1. FAST PATH: (size, count) mismatch => changed, skip hashing entirely.
// 2. MIGRATION: old "size,count" sidecar (no "manifest:" prefix) => treat as
//    changed on first manifest-capable run, write the new format.
// 3. CONSISTENCY: manifest reflects files successfully archived. Hash-read
//    failures on locked files fall back to size-only comparison so a
//    permanently locked file doesn't read as "changed" forever.

#[derive(Clone, serde::Serialize, serde::Deserialize, Default)]
struct FileMeta {
    /// Relative path, forward-slash separated (portable across the config).
    p: String,
    s: u64,
    /// xxHash64 content hash — 0 means "unknown" (locked at manifest build).
    h: u64,
    /// File modification time (unix secs) — the MTIME SHORTCUT: if size AND
    /// mtime match the manifest, the file is skipped without reading/hashing.
    #[serde(default)]
    m: u64,
}

fn manifest_key(rel: &Path) -> String {
    rel.to_string_lossy().replace('\\', "/")
}

/// Parallel content hash of all files. Reuses the rayon walker pool.
/// Returns None per-file on read failure (locked), keeping size for fallback.
/// `progress`: optional live ticker — the content-hash pass is the LONGEST
/// phase on big folders (2 GB ≈ 90 s) and must not be invisible.
/// SMART MANIFEST: mtime-shortcut — files whose stored size AND mtime match
/// carry their stored hash forward WITHOUT reading/hashing the content.
/// Only new files or files with changed size/mtime get hashed. Result: an
/// unchanged folder is a metadata-only instant check instead of a full 2 GB read.
fn compute_manifest(files: &[FileEnt], progress: Option<&crate::synclog::Progress>) -> Vec<FileMeta> {
    compute_manifest_smart(files, None, None, progress).0
}

fn compute_manifest_smart(
    files: &[FileEnt],
    stored: Option<&[FileMeta]>,
    sidecar_mtime: Option<u64>,
    progress: Option<&crate::synclog::Progress>,
) -> (Vec<FileMeta>, Vec<SkippedFile>) {
    use std::collections::HashMap;
    let stored_map: HashMap<&str, &FileMeta> = stored
        .map(|s| s.iter().map(|m| (m.p.as_str(), m)).collect())
        .unwrap_or_default();
    let results: Vec<(FileMeta, Option<SkippedFile>)> = files
        .par_iter()
        .map(|f| {
            let key = manifest_key(&f.rel);
            // Racy-clean guard: mtime is stored at whole-second granularity, so only trust
            // the mtime shortcut when the file is strictly older than the manifest's 1-second
            // timestamp window (files edited in the same second are hashed for real).
            let safe_for_mtime = sidecar_mtime.is_some_and(|sm| f.mtime.saturating_add(1) < sm);
            if safe_for_mtime {
                if let Some(s) = stored_map.get(key.as_str()) {
                    if s.s == f.size && s.m == f.mtime && s.h != 0 {
                        // MTIME SHORTCUT: size + mtime unchanged → carry the stored hash.
                        // No disk read, no hash computation — instant.
                        if let Some(p) = progress { p.tick(f.size.max(1)); }
                        return (FileMeta { p: key, s: f.size, h: s.h, m: f.mtime }, None);
                    }
                }
            }
            // New file, previously skipped (s.h == 0), or size/mtime changed → hash it for real.
            let hashed = hash_file(&f.path);
            if let Some(p) = progress { p.tick(f.size.max(1)); }
            match hashed {
                Some(h) => (FileMeta { p: key, s: f.size, h, m: f.mtime }, None),
                None => (
                    FileMeta { p: key, s: f.size, h: 0, m: f.mtime },
                    Some(SkippedFile::from_path(
                        f.rel.to_string_lossy().to_string(),
                        &f.path,
                        f.size_known.then_some(f.size),
                    )),
                ),
            }
        })
        .collect();
    let mut metas = Vec::with_capacity(results.len());
    let mut unreadable = Vec::new();
    for (m, sk) in results {
        metas.push(m);
        if let Some(s) = sk {
            unreadable.push(s);
        }
    }
    (metas, unreadable)
}

/// xxHash64 — SIMD-accelerated, non-cryptographic. ~10 GB/s per core vs
/// FNV-1a's ~50 MB/s. Detects accidental change (our threat model), not
/// adversarial tampering. Used by ZFS, LZ4, and countless backup tools.
fn hash_file(path: &Path) -> Option<u64> {
    use std::io::Read;
    use xxhash_rust::xxh64::Xxh64;
    let f = std::fs::File::open(&win32_fs_path(path)).ok()?;
    let mut reader = std::io::BufReader::with_capacity(1 << 20, f);
    let mut hasher = Xxh64::new(0);
    let mut buf = vec![0u8; 65536]; // heap — no giant stack frame
    loop {
        let n = reader.read(&mut buf).ok()?;
        if n == 0 { break; }
        hasher.update(&buf[..n]);
    }
    Some(hasher.digest())
}

fn parse_manifest_totals(json: &str) -> Option<(u64, usize)> {
    let files: Vec<FileMeta> = serde_json::from_str(json).ok()?;
    let total: u64 = files.iter().map(|m| m.s).sum();
    Some((total, files.len()))
}

fn read_stored_manifest(sidecar: &Path) -> Option<Vec<FileMeta>> {
    let s = std::fs::read_to_string(sidecar).ok()?;
    let json = s.trim().strip_prefix("manifest:")?;
    serde_json::from_str(json).ok()
}

/// Content-based change detection. Called only when size+count already match
/// (the "looks unchanged" path). One full parallel hash pass — the same pass
/// whose result is REUSED as the new manifest if a backup is triggered, so the
/// total cost is exactly one read pass per sync, never two.
fn detect_change(
    stored: &[FileMeta],
    current_files: &[FileEnt],
    sidecar_mtime: Option<u64>,
    progress: Option<&crate::synclog::Progress>,
) -> (bool, Vec<FileMeta>, Vec<SkippedFile>) {
    // SMART: pass the stored manifest — the mtime shortcut skips hashing for
    // files whose size+mtime are unchanged (99.9% of files on a typical sync).
    let (current, unreadable) =
        compute_manifest_smart(current_files, Some(stored), sidecar_mtime, progress);
    if stored.len() != current.len() { return (true, current, unreadable); }
    let map: std::collections::HashMap<&str, &FileMeta> =
        stored.iter().map(|m| (m.p.as_str(), m)).collect();
    for c in &current {
        match map.get(c.p.as_str()) {
            None => return (true, current, unreadable), // file added
            Some(s) => {
                if s.s != c.s { return (true, current, unreadable); } // size differs
                // C1 heal rule: stored hash unknown (file was locked at some past
                // backup) but readable NOW — we never learned its content, so
                // re-backup once. This is what un-blinds detection permanently:
                // the manifest self-heals instead of staying h=0 forever.
                if s.h == 0 && c.h != 0 {
                    crate::synclog::write("  [HEAL] previously-locked file now readable — re-backup");
                    return (true, current, unreadable);
                }
                // Currently locked (h=0 now) — size match is all we can verify.
                // Prevents a permanently-locked file from looping re-backups,
                // while `unreadable` still reports the locked file honestly.
                if s.h != 0 && c.h == 0 { continue; }
                if s.h != c.h {
                    return (true, current, unreadable); // content differs (same size!)
                }
            }
        }
    }
    (false, current, unreadable)
}

fn write_stored_manifest(sidecar: &Path, manifest: &[FileMeta]) {
    if let Ok(json) = serde_json::to_string(manifest) {
        let _ = crate::config::write_atomic(sidecar, &format!("manifest:{}", json), false);
    }
}

// ==================== TIMESTAMPS ====================

fn compact_timestamp() -> String {
    use chrono::Local;
    Local::now().format("%Y%m%d_%H%M%S").to_string()
}


// ==================== VERSIONING & ATOMIC BACKUP PUBLISH ====================

#[cfg(test)]
thread_local! {
    static TEST_RENAME_TIMEOUT_MS: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    static TEST_FAIL_SNAPSHOT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_FORCE_SNAPSHOT_COPY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_CORRUPT_TEMP_BEFORE_VERIFY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub fn set_test_rename_timeout_ms(ms: Option<u64>) {
    TEST_RENAME_TIMEOUT_MS.with(|c| c.set(ms));
}

#[cfg(test)]
pub fn set_test_fail_snapshot(fail: bool) {
    TEST_FAIL_SNAPSHOT.with(|c| c.set(fail));
}

#[cfg(test)]
pub fn set_test_force_snapshot_copy(force_copy: bool) {
    TEST_FORCE_SNAPSHOT_COPY.with(|c| c.set(force_copy));
}

#[cfg(test)]
pub fn set_test_corrupt_temp_before_verify(corrupt: bool) {
    TEST_CORRUPT_TEMP_BEFORE_VERIFY.with(|c| c.set(corrupt));
}

fn rename_retry_timeout_ms() -> u64 {
    #[cfg(test)]
    {
        if let Some(ms) = TEST_RENAME_TIMEOUT_MS.with(|c| c.get()) {
            return ms;
        }
        return 350; // keep unit lock tests fast while still exercising retries
    }
    #[cfg(not(test))]
    {
        #[cfg(debug_assertions)]
        if let Ok(v) = std::env::var("LRGEX_TEST_RENAME_TIMEOUT_MS") {
            if let Ok(ms) = v.parse::<u64>() {
                return ms;
            }
        }
        60_000
    }
}

/// Unique temp archive path IN THE SAME FOLDER as `backup_7z` (same volume = atomic rename).
fn backup_temp_path(backup_dir: &Path, tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    backup_dir.join(format!(
        "lrgex_{}_{}_{}.tar.zst.tmp",
        std::process::id(),
        seq,
        tag
    ))
}

/// Check if two paths refer to the exact same hard-linked file on the same volume
/// with a reliable non-zero volume serial, non-zero file ID, identical size, and
/// `nNumberOfLinks > 1`. Returns `false` if the drive gives no reliable ID.
#[cfg(windows)]
fn is_same_hardlinked_file(a: &Path, b: &Path) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let (Ok(fa), Ok(fb)) = (
        std::fs::File::open(&win32_fs_path(a)),
        std::fs::File::open(&win32_fs_path(b)),
    ) else {
        return false;
    };
    let mut ia: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let mut ib: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok_a = unsafe { GetFileInformationByHandle(fa.as_raw_handle() as _, &mut ia) };
    let ok_b = unsafe { GetFileInformationByHandle(fb.as_raw_handle() as _, &mut ib) };
    if ok_a == 0 || ok_b == 0 {
        return false;
    }
    // Require a reliable volume serial and file ID, plus link count > 1.
    if ia.dwVolumeSerialNumber == 0 || (ia.nFileIndexHigh == 0 && ia.nFileIndexLow == 0) {
        return false;
    }
    ia.dwVolumeSerialNumber == ib.dwVolumeSerialNumber
        && ia.nFileIndexHigh == ib.nFileIndexHigh
        && ia.nFileIndexLow == ib.nFileIndexLow
        && ia.nFileSizeHigh == ib.nFileSizeHigh
        && ia.nFileSizeLow == ib.nFileSizeLow
        && ia.nNumberOfLinks > 1
        && ib.nNumberOfLinks > 1
}

#[cfg(not(windows))]
fn is_same_hardlinked_file(_a: &Path, _b: &Path) -> bool {
    false
}

/// Find pre-existing normal version directories (never `"Before restore"`) whose
/// `.tar.zst` archive is proven to be a hard link to the exact same file as the
/// current `backup_7z` (false versions created by the pre-fix `fs::copy` bug).
fn find_false_hardlinked_versions(backup_7z: &Path, versions_folder: &Path) -> Vec<PathBuf> {
    let mut false_dirs = Vec::new();
    let Ok(entries) = std::fs::read_dir(versions_folder) else {
        return false_dirs;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !is_snapshot_name(&name) || !entry.path().is_dir() {
            continue;
        }
        let Ok(inner) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        let zst_files: Vec<PathBuf> = inner
            .flatten()
            .map(|f| f.path())
            .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("zst"))
            .collect();
        if zst_files.len() == 1 && is_same_hardlinked_file(&zst_files[0], backup_7z) {
            false_dirs.push(entry.path());
        }
    }
    false_dirs
}

/// Pick a non-colliding 15-char `YYYYMMDD_HHMMSS` snapshot directory path.
/// Advances by +1s only if a snapshot with the exact current second already exists.
fn next_snapshot_dir(versions_folder: &Path) -> PathBuf {
    use chrono::{Duration, Local};
    let mut ts = Local::now();
    for _ in 0..3600 {
        let candidate = versions_folder.join(ts.format("%Y%m%d_%H%M%S").to_string());
        if !candidate.exists() {
            return candidate;
        }
        ts += Duration::seconds(1);
    }
    versions_folder.join(compact_timestamp())
}

/// Shared hard-link (shares local NTFS extents; cloud sync uploads it as a separate
/// backup copy until deleted) with atomic copy-to-temp-then-rename fallback (for
/// virtual cloud drives without hard links). NEVER writes into an existing file.
/// Used by both `create_snapshot` and `create_before_this_windows_snapshot`.
fn link_or_copy_archive(backup_7z: &Path, dest_7z: &Path, staging_dir: &Path) -> Result<(), String> {
    #[cfg(test)]
    let force_copy = TEST_FORCE_SNAPSHOT_COPY.with(|c| c.get());
    #[cfg(not(test))]
    let force_copy = false;

    if !force_copy && std::fs::hard_link(backup_7z, dest_7z).is_ok() {
        return Ok(());
    }

    // Fallback (e.g. virtual cloud drive without hard links): real copy via a fresh
    // temp file in `staging_dir`, verify length, then atomic rename into place.
    let copy_tmp = staging_dir.join(format!("lrgex_{}_snap.tar.zst.tmp", std::process::id()));
    let copy_res: Result<(), String> = (|| {
        let src_len = std::fs::metadata(backup_7z)
            .map_err(|e| format!("stat current backup: {}", e))?
            .len();
        let copied = std::fs::copy(backup_7z, &copy_tmp)
            .map_err(|e| format!("copy previous version: {}", e))?;
        if copied != src_len {
            return Err(format!(
                "short version copy ({} != {} bytes)",
                copied, src_len
            ));
        }
        std::fs::rename(&copy_tmp, dest_7z)
            .map_err(|e| format!("finalize previous version: {}", e))?;
        Ok(())
    })();

    if let Err(e) = copy_res {
        let _ = std::fs::remove_file(&copy_tmp);
        return Err(e);
    }
    Ok(())
}

/// Count regular files inside a `.tar.zst` archive (fallback when sidecar count is unavailable).
fn count_archive_files(archive: &Path) -> usize {
    let Ok(f) = std::fs::File::open(archive) else { return 0 };
    let Ok(dec) = zstd::Decoder::new(f) else { return 0 };
    let mut tar = tar::Archive::new(dec);
    let Ok(entries) = tar.entries() else { return 0 };
    entries
        .flatten()
        .filter(|e| e.header().entry_type().is_file())
        .count()
}

/// Create a versioning snapshot of `backup_7z` inside `versions_folder`.
/// Uses a hard link when possible (instant, zero extra space), falling back to a
/// real copy-to-temp-then-rename on filesystems/virtual drives that do not support
/// hard links. NEVER writes into an existing file. Returns the created snapshot dir
/// so the caller can take it back if the subsequent archive swap fails.
fn create_snapshot(backup_7z: &Path, versions_folder: &Path) -> Result<PathBuf, String> {
    #[cfg(test)]
    if TEST_FAIL_SNAPSHOT.with(|c| c.get()) {
        return Err("simulated snapshot failure".into());
    }
    if !backup_7z.exists() {
        return Err("current backup missing".into());
    }
    std::fs::create_dir_all(versions_folder)
        .map_err(|e| format!("could not create versions folder: {}", e))?;
    let snapshot_dir = next_snapshot_dir(versions_folder);
    std::fs::create_dir_all(&snapshot_dir)
        .map_err(|e| format!("could not create version folder: {}", e))?;
    let file_name = backup_7z
        .file_name()
        .ok_or_else(|| "invalid backup filename".to_string())?;
    let snapshot_7z = snapshot_dir.join(file_name);

    if let Err(e) = link_or_copy_archive(backup_7z, &snapshot_7z, &snapshot_dir) {
        remove_tree_readonly_safe(&snapshot_dir);
        return Err(e);
    }
    Ok(snapshot_dir)
}

/// Preserve `backup_7z` as a permanent `"From before this Windows"` entry under
/// the exact pre-reserved `entry_id` (`_versions/<key>/<entry_id>/`), using the
/// same staging, `meta.json`, and hard-link-with-copy-fallback mechanism as
/// `Before restore` and `create_snapshot`. Never pruned by `clean_versions`.
fn create_before_this_windows_snapshot(
    backup_7z: &Path,
    versions_folder: &Path,
    stored_file_count: usize,
    entry_id: &str,
) -> Result<PathBuf, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    #[cfg(test)]
    if TEST_FAIL_SNAPSHOT.with(|c| c.get()) {
        return Err("simulated snapshot failure".into());
    }
    if !backup_7z.exists() {
        return Err("current backup missing".into());
    }
    std::fs::create_dir_all(versions_folder)
        .map_err(|e| format!("could not create versions folder: {}", e))?;
    let file_name = backup_7z
        .file_name()
        .ok_or_else(|| "invalid backup filename".to_string())?;

    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = versions_folder.join(format!(
        ".tmp_before_this_windows_{}_{}",
        std::process::id(),
        seq
    ));
    std::fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("could not create staging folder: {}", e))?;

    let dest_7z = tmp_dir.join(file_name);
    if let Err(e) = link_or_copy_archive(backup_7z, &dest_7z, &tmp_dir) {
        remove_tree_readonly_safe(&tmp_dir);
        return Err(e);
    }

    let file_count = if stored_file_count > 0 && stored_file_count < usize::MAX {
        stored_file_count
    } else {
        count_archive_files(&dest_7z)
    };
    let now = chrono::Local::now();
    let meta = BeforeRestoreMeta {
        kind: "before_this_windows".into(),
        created: now.format("%Y-%m-%d %H:%M:%S").to_string(),
        file_count,
        replace_whole: true,
    };
    let meta_json = serde_json::to_string_pretty(&meta)
        .map_err(|e| format!("could not serialize metadata: {}", e))?;
    if let Err(e) = std::fs::write(tmp_dir.join("meta.json"), meta_json) {
        remove_tree_readonly_safe(&tmp_dir);
        return Err(format!("could not write metadata: {}", e));
    }

    let final_dir = versions_folder.join(entry_id);
    if let Err(e) = std::fs::rename(&tmp_dir, &final_dir) {
        remove_tree_readonly_safe(&tmp_dir);
        return Err(format!("could not move into Versions: {}", e));
    }
    crate::synclog::write(&format!(
        "  [KEEP-OLD] saved existing backup in Versions as \"{}\" ({})",
        crate::ops::OLD_WINDOWS_BACKUP_LABEL,
        entry_id
    ));
    Ok(final_dir)
}

fn is_retryable_lock_error(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(5) | Some(32) | Some(33))
        || e.kind() == std::io::ErrorKind::PermissionDenied
}

/// Swap `temp_7z` into `backup_7z` using ONE atomic rename (never `fs::copy` into
/// an existing backup file!). Retries for ~60 seconds when a cloud drive or other
/// process temporarily holds `backup_7z` open without delete sharing.
fn rename_archive_with_retry(temp_7z: &Path, backup_7z: &Path) -> Result<(), String> {
    let deadline = std::time::Instant::now()
        + std::time::Duration::from_millis(rename_retry_timeout_ms());
    let mut delay_ms = 250u64;
    loop {
        match std::fs::rename(temp_7z, backup_7z) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let now = std::time::Instant::now();
                if !is_retryable_lock_error(&e) || now >= deadline {
                    return Err(format!("{}", e));
                }
                let remaining = deadline.saturating_duration_since(now);
                let sleep_dur = std::time::Duration::from_millis(delay_ms).min(remaining);
                std::thread::sleep(sleep_dur);
                delay_ms = (delay_ms * 2).min(1000);
            }
        }
    }
}

/// THE ONE shared publish path for any newly built `.tar.zst.tmp` archive:
/// 1. Verify the new archive completely (entry count, types, sizes, zstd checksum).
/// 2. Identify any pre-existing false hard-linked versions (from pre-fix `fs::copy`).
/// 3. Create the version snapshot of the current backup (if any and `versions_folder` given).
/// 4. Swap `temp_7z -> backup_7z` with one atomic rename (retrying ~60s on lock).
/// 5. On swap failure: take back the version just made, delete `temp_7z`, leave old
///    backup and existing versions completely untouched, and return `Err`.
/// 6. On swap success: remove proven false versions and return `Ok(snapshotted)`.
fn publish_verified_archive(
    temp_7z: &Path,
    backup_7z: &Path,
    versions_folder: Option<&Path>,
    written_entries: &[(bool, u64)],
    preserve_before_this_windows: Option<(&str, usize)>,
) -> Result<bool, String> {
    #[cfg(test)]
    if TEST_CORRUPT_TEMP_BEFORE_VERIFY.with(|c| c.get()) {
        // Flip bytes near the end of temp_7z to prove verification blocks bad archives.
        if let Ok(mut data) = std::fs::read(temp_7z) {
            if let Some(b) = data.last_mut() {
                *b ^= 0xFF;
            }
            let _ = std::fs::write(temp_7z, &data);
        }
    }

    if let Err(e) = verify_archive_complete(temp_7z, written_entries) {
        let _ = std::fs::remove_file(temp_7z);
        crate::synclog::write(&format!("  [VERIFY-FAIL] new archive failed check: {}", e));
        return Err(format!(
            "new backup failed verification ({}) — previous backup kept untouched",
            e
        ));
    }

    let false_versions = match versions_folder {
        Some(vf) if backup_7z.exists() => find_false_hardlinked_versions(backup_7z, vf),
        _ => Vec::new(),
    };

    let mut snapshotted_this_or_prev = false;
    let created_snapshot = match versions_folder {
        Some(vf) if backup_7z.exists() => {
            if let Some((entry_id, old_count)) = preserve_before_this_windows {
                let target_dir = vf.join(entry_id);
                if !target_dir.exists() {
                    match create_before_this_windows_snapshot(backup_7z, vf, old_count, entry_id) {
                        Ok(dir) => {
                            snapshotted_this_or_prev = true;
                            Some(dir)
                        }
                        Err(e) => {
                            let _ = std::fs::remove_file(temp_7z);
                            let msg = crate::ops::format_save_old_windows_err(&e);
                            crate::synclog::write(&format!("  [SNAP-FAIL] {} — backup NOT swapped", msg));
                            return Err(msg);
                        }
                    }
                } else {
                    // Crash recovery: `target_dir` for THIS reserved entry_id already exists.
                    // Never create a double entry and never delete `target_dir` on swap failure.
                    snapshotted_this_or_prev = true;
                    let already_holds_current = backup_7z
                        .file_name()
                        .map(|n| is_same_hardlinked_file(&target_dir.join(n), backup_7z))
                        .unwrap_or(false);
                    if already_holds_current {
                        // Crash happened after creating `target_dir` and BEFORE swapping `backup_7z`.
                        None
                    } else {
                        // Crash happened AFTER swapping `backup_7z` and BEFORE clearing the list:
                        // `target_dir` safely holds the pre-format backup; snapshot current `backup_7z` normally.
                        match create_snapshot(backup_7z, vf) {
                            Ok(dir) => Some(dir),
                            Err(e) => {
                                let _ = std::fs::remove_file(temp_7z);
                                crate::synclog::write(&format!(
                                    "  [SNAP-FAIL] could not save previous version ({}) — backup NOT swapped",
                                    e
                                ));
                                return Err(format!(
                                    "could not save previous version ({}) — previous backup kept untouched",
                                    e
                                ));
                            }
                        }
                    }
                }
            } else {
                match create_snapshot(backup_7z, vf) {
                    Ok(dir) => {
                        snapshotted_this_or_prev = true;
                        Some(dir)
                    }
                    Err(e) => {
                        let _ = std::fs::remove_file(temp_7z);
                        crate::synclog::write(&format!(
                            "  [SNAP-FAIL] could not save previous version ({}) — backup NOT swapped",
                            e
                        ));
                        return Err(format!(
                            "could not save previous version ({}) — previous backup kept untouched",
                            e
                        ));
                    }
                }
            }
        }
        _ => None,
    };

    if let Err(e) = rename_archive_with_retry(temp_7z, backup_7z) {
        if let Some(ref snap_dir) = created_snapshot {
            remove_tree_readonly_safe(snap_dir);
        }
        let _ = std::fs::remove_file(temp_7z);
        crate::synclog::write(&format!(
            "  [SWAP-LOCKED] could not replace '{}' ({}) — previous backup and versions kept untouched",
            backup_7z.display(),
            e
        ));
        return Err(format!(
            "backup file is locked by another program or cloud drive ({}) — previous backup and versions kept untouched",
            e
        ));
    }

    // Swap succeeded! Now safely remove any proven false versions whose hard-linked
    // archive pointed to the same inode as the superseded backup (lying timestamp).
    for false_dir in false_versions {
        let name = false_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        remove_tree_readonly_safe(&false_dir);
        crate::synclog::write(&format!(
            "  [FALSE-VERSION-CLEANUP] removed duplicate hard-linked version '{}' (same file ID as superseded backup)",
            name
        ));
    }

    Ok(snapshotted_this_or_prev)
}

/// Delete old versioning snapshots
/// Keep only the N newest snapshots, delete the rest
/// L-3: ONE snapshot-name validator, used by clean_versions AND the GUI
/// versions list — 15 ASCII digits + underscore (YYYYMMDD_HHMMSS). Byte-based:
/// a multibyte 15-CHAR name must never slice-panic or delete-sort into the set.
pub fn is_snapshot_name(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 15
        && b[..8].iter().all(|c| c.is_ascii_digit())
        && b[8] == b'_'
        && b[9..].iter().all(|c| c.is_ascii_digit())
}

fn clean_versions(versions_folder: &Path, max_versions: usize) {
    if let Ok(entries) = std::fs::read_dir(versions_folder) {
        let mut snapshots: Vec<_> = entries
            .flatten()
            .filter(|e| is_snapshot_name(&e.file_name().to_string_lossy()))
            .collect();
        snapshots.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
        for entry in snapshots.iter().skip(max_versions) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

// ==================== SYNC ENGINE ====================

fn format_incomplete_list(non_empty_skipped: &[String], unreadable_entries: &[String]) -> String {
    let mut names: Vec<String> = Vec::new();
    for s in non_empty_skipped {
        names.push(s.clone());
    }
    for d in unreadable_entries {
        names.push(format!("subfolder {}", d));
    }
    if names.len() <= 3 {
        names.join(", ")
    } else {
        format!("{}, and {} more", names[..3].join(", "), names.len() - 3)
    }
}

#[cfg(test)]
pub fn sync_pair_to_cloud(source: &str, excluded: &[String], max_versions: i32, force: bool) -> (bool, String) {
    let out = sync_pair_to_cloud_detailed(source, excluded, max_versions, force);
    (out.ok, out.message)
}

pub fn sync_pair_to_cloud_detailed(
    source: &str,
    excluded: &[String],
    max_versions: i32,
    force: bool,
) -> SyncPairOutcome {
    let fail = |msg: String| SyncPairOutcome {
        ok: false,
        message: msg,
        skipped_files: vec![],
        unreadable_entries: vec![],
        files_backed_up: None,
    };
    if source.is_empty() || !Path::new(source).exists() {
        return fail("source does not exist".into());
    }

    // C3: hold the global mutation lock for the whole operation.
    let _pair_lock = match acquire_pair_lock(effective_lock_timeout_ms(60_000)) {
        Some(l) => l,
        None => return fail("another LRGEX operation is running — try again in a moment".into()),
    };

    let leaf = Path::new(source).file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();

    // Never read from a stale path or create a new-key backup dir while a folder
    // is waiting for a locked backup move (short-path or drive-letter heal).
    if let Some(pm) = config::pending_move_for_source(source) {
        crate::synclog::write(&format!(
            "  [SKIP] {}  -  waiting for locked backup move ({} -> {}), skipping sync",
            leaf, pm.old_key, pm.new_key
        ));
        return fail("backup move is waiting on a file lock — will retry when unlocked".into());
    }

    // Backup paths
    let backup_7z = config::backup_file_for(source);
    let sidecar = config::sidecar_for(source);
    let backup_dir = config::backup_dir_for(source);
    let _ = std::fs::create_dir_all(&backup_dir);
    let versions_folder = config::trash_path_for(source);

    // C2: one-time migration — rename old leaf-only dirs to keyed dirs (no-op if already keyed)
    config::migrate_pair_key(source);
    // v1.6.1: remove superseded leaf twins left behind by failed migrations
    config::cleanup_pair_orphan(source);

    // Migration: old root-level backup → delete (will re-compress to backup/ on next sync)
    // L-4: only when the app's OWN sidecar marker also exists — a lone
    // <leaf>.tar.zst could be a user file that happens to share the name.
    let old_root_backup = config::script_dir().join(format!("{}.tar.zst", leaf));
    let old_root_sidecar = config::script_dir().join(format!("{}.tar.zst.size", leaf));
    if old_root_backup.exists() && old_root_sidecar.exists() {
        let _ = std::fs::remove_file(&old_root_backup);
        let _ = std::fs::remove_file(&old_root_sidecar);
    }

    // C4/C-1: legacy raw-folder migration — SAFE resolver refuses reserved names
    // (backup/_versions/.lrgex) and the home itself, so protecting a folder named
    // "backup" can never compress-and-delete the app's own backup store.
    // Uses the ONE shared same-folder temp + verify + atomic publish path.
    if let Some(old_backup_folder) = config::legacy_raw_folder(source) {
        if !backup_7z.exists() {
            let tmp = backup_temp_path(&backup_dir, &format!("migrate_{}", config::safe_filename(&leaf)));
            let (ok, _, written) = compress_folder_with_summary(&old_backup_folder, &tmp, excluded, None);
            if ok && publish_verified_archive(&tmp, &backup_7z, None, &written, None).is_ok() {
                let _ = std::fs::remove_dir_all(&old_backup_folder);
            } else {
                let _ = std::fs::remove_file(&tmp);
                crate::synclog::write(&format!(
                    "  [MIGRATE-FAIL] kept raw folder for {} (compress/verify/publish failed)", leaf));
            }
        }
    }

    // Change detection — two tiers:
    // 1. FAST PATH: (size, count) from stats/manifest totals. Mismatch => changed, no hashing.
    // 2. CONTENT: sizes match => one full parallel hash pass. Catches same-size edits.
    //    Old-format sidecar (no "manifest:" prefix) => migration: treat as changed once.
    //    The manifest computed here is REUSED at the write site — one hash pass total.
    // H-2: root-unreadable => ABORT. An empty archive would replace a good
    // backup, and the next auto-restore would wipe the user's folder.
    let walked = match walk_tree_with_dirs(Path::new(source), excluded) {
        Some(w) => w,
        None => return fail("source unreadable — refusing to overwrite the backup with an empty archive".into()),
    };
    // M-6: NEVER archive the app's own home (archive-of-archives = unbounded
    // growth + cloud re-upload storms). Filter walked entries under script_dir.
    // M-2: CASE-INSENSITIVE compare — Path::starts_with does no folding, so
    // "d:\cloud" vs home "D:\Cloud" silently re-enabled archive-of-archives.
    let home = config::script_dir();
    let home_lc = home.to_string_lossy().to_lowercase();
    let home_prefix = format!("{}{}", home_lc.trim_end_matches('\\'), "\\");
    let WalkResult {
        files,
        dirs,
        total_bytes: mut current_size,
        file_count: walked_raw_count,
        unreadable_entries,
    } = walked;
    let mut current_count = walked_raw_count;
    let filtered: Vec<crate::sync::FileEnt> = files.into_iter()
        .filter(|e| {
            let p_lc = e.path.to_string_lossy().to_lowercase();
            let under_home = p_lc.starts_with(&home_prefix);
            if under_home {
                crate::synclog::write(&format!("  [EXCLUDE] home folder member skipped: {}", e.path.display()));
            }
            !under_home
        })
        .collect();
    let filtered_dirs: Vec<crate::sync::DirEnt> = dirs.into_iter()
        .filter(|d| {
            let p_lc = d.path.to_string_lossy().to_lowercase();
            let is_home_or_under = p_lc == home_lc || p_lc.starts_with(&home_prefix);
            !is_home_or_under
        })
        .collect();
    let source_path_obj = Path::new(source);
    let unreadable_entries: Vec<String> = unreadable_entries
        .into_iter()
        .filter(|rel| {
            let full_lc = source_path_obj.join(rel).to_string_lossy().to_lowercase();
            full_lc != home_lc && !full_lc.starts_with(&home_prefix)
        })
        .collect();
    if filtered.len() != current_count {
        current_size = filtered.iter().map(|e| e.size).sum();
        current_count = filtered.len();
    }
    let walked = WalkResult {
        files: filtered,
        dirs: filtered_dirs,
        total_bytes: current_size,
        file_count: current_count,
        unreadable_entries: unreadable_entries.clone(),
    };
    // H-2/M-3: a source reading ZERO files while a non-empty backup exists is
    // suspicious — refuse to destroy the chain silently.
    if walked.file_count == 0 && backup_7z.exists() {
        let (_, stored_count) = read_stored_stats(&sidecar);
        if stored_count > 0 {
            if walked_raw_count > 0 {
                // (a) home members were the ONLY content — archiving is impossible
                crate::synclog::write(&format!(
                    "  [GUARD] {} contains only LRGEX home members — this pair cannot be backed up", leaf));
                return fail("this folder is inside the LRGEX home — remove it from the list (backing up the backup store is not supported)".into());
            }
            if force {
                // (b) explicit user action (re-add) — allow the empty backup
                crate::synclog::write(&format!(
                    "  [GUARD-BYPASS] {} archived EMPTY by explicit re-add (force)", leaf));
            } else {
                // (c) refuse — with an actionable message
                crate::synclog::write(&format!(
                    "  [GUARD] {} reads as EMPTY but backup holds {} files — refusing to archive an empty set", leaf, stored_count));
                return fail(format!("folder is empty but the backup holds {} files — if you emptied it on purpose, remove the folder from the list and add it back", stored_count));
            }
        }
    }
    let pair_key = config::pair_key(source);
    let old_backup_protected = match config::is_old_backup_protected(&pair_key) {
        Ok(v) => v,
        Err(e) => {
            crate::synclog::write(&format!(
                "  [OLD-BACKUP-LIST-FAIL] {} — {}: refusing to overwrite backup",
                leaf, e
            ));
            return fail(format!(
                "could not read the list of existing backups on this PC ({}) — refusing to overwrite the backup",
                e
            ));
        }
    };

    let current_size = walked.total_bytes;
    let current_count = walked.file_count;
    let (stored_size, stored_count) = read_stored_stats(&sidecar);
    let mut manifest: Option<Vec<FileMeta>> = None;
    let mut unchanged_unreadable: Vec<SkippedFile> = Vec::new();

    // When `old_backup_protected && backup_7z.exists()`, also determine whether
    // content actually changed even when `force` is true (so unchanged forced runs
    // don't keep unnecessary copies, while changed forced runs / hand-adds DO keep
    // the old backup as "From before this Windows").
    let (needs_backup, content_changed) = if !backup_7z.exists() {
        (true, false)
    } else if force && !old_backup_protected {
        (true, true)
    } else if current_size != stored_size || current_count != stored_count {
        (true, true) // fast path: stats differ, no hashing needed yet
    } else {
        // Stats match — content check (None => old-format migration => treat as changed)
        match read_stored_manifest(&sidecar) {
            None => (true, true),
            Some(stored) => {
                // HASH-PROGRESS: hashing a 2 GB folder takes ~90 s — show it live.
                let sidecar_mtime = std::fs::metadata(&sidecar)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs());
                let hp = crate::synclog::Progress::new(&format!("Checking {}", leaf));
                hp.set_phase(0);
                hp.set_totals(current_count.max(1), current_size.max(1));
                let hw = hp.spawn_writer();
                let (changed, m, unreadable) =
                    detect_change(&stored, &walked.files, sidecar_mtime, Some(&hp));
                hp.finish(4); // hashing done — compress_folder takes over the display
                let _ = hw.join();
                if changed || force {
                    manifest = Some(m);
                    if !changed && !unreadable.is_empty() {
                        unchanged_unreadable = unreadable;
                    }
                } else {
                    // Only persist enriched mtime manifest when every file hashed cleanly,
                    // so a currently-locked file never wipes a previously-known hash.
                    if unreadable.is_empty() {
                        write_stored_manifest(&sidecar, &m);
                    } else {
                        for u in &unreadable {
                            crate::synclog::write(&format!(
                                "  [SKIP] {} (still locked/unreadable)",
                                u.rel_path
                            ));
                        }
                        unchanged_unreadable = unreadable;
                    }
                }
                (force || changed, changed)
            }
        }
    };

    if needs_backup {
        // Rule 3 (consistency): manifest reflects files that WERE archived.
        // Computed ONCE (possibly reused from detection), before compress consumes `walked`.
        let mut m = manifest.unwrap_or_else(|| {
            let hp = crate::synclog::Progress::new(&format!("Checking {}", leaf));
            hp.set_phase(0);
            hp.set_totals(current_count.max(1), current_size.max(1));
            let hw = hp.spawn_writer();
            let m = compute_manifest(&walked.files, Some(&hp));
            hp.finish(4);
            let _ = hw.join();
            m
        });

        // Write the new archive as a separate .tmp file IN THE SAME FOLDER as backup_7z
        // (same volume -> atomic rename, never writes into an existing backup file!).
        let temp_7z = backup_temp_path(&backup_dir, &pair_key);
        let (compress_ok, skipped, written_entries) =
            compress_folder_with_summary(Path::new(source), &temp_7z, excluded, Some(walked));
        if !compress_ok {
            let _ = std::fs::remove_file(&temp_7z);
            return fail("compression failed — previous backup kept untouched".into());
        }

        // Files the archive actually skipped get hash=0 (locked/changing at archive time).
        // Locked files keep their size so a future size change retries the backup,
        // and heal on the next run when readable.
        let skipped_keys: std::collections::HashSet<String> =
            skipped.iter().map(|s| s.rel_path.replace('\\', "/")).collect();
        for meta in &mut m {
            if skipped_keys.contains(&meta.p) {
                meta.h = 0;
            }
        }

        // Choose and persist the exact `before_this_windows_*` entry ID in the per-PC
        // list FIRST (before creating the entry dir) so any lock or mid-step crash is
        // idempotent and never creates a double entry, while a second format gets a new ID.
        let reserved_btw_id = if old_backup_protected
            && backup_7z.exists()
            && (content_changed || !unchanged_unreadable.is_empty())
        {
            match config::reserve_before_this_windows_id(&pair_key, &versions_folder) {
                Ok(id) => Some(id),
                Err(e) => {
                    let _ = std::fs::remove_file(&temp_7z);
                    crate::synclog::write(&format!(
                        "  [OLD-BACKUP-LIST-FAIL] {} — could not reserve entry ID ({}): backup NOT swapped",
                        leaf, e
                    ));
                    return fail(format!(
                        "could not update this PC's old-backup list ({}) — previous backup kept untouched",
                        e
                    ));
                }
            }
        } else {
            None
        };
        let preserve_old = reserved_btw_id.as_deref().map(|id| (id, stored_count));

        // Verify completely -> snapshot previous backup (or From before this Windows)
        // -> atomic swap (retry ~60s on lock). Never copies into `backup_7z`; on any
        // failure, previous backup & versions stay intact.
        let snapshotted = match publish_verified_archive(
            &temp_7z,
            &backup_7z,
            Some(&versions_folder),
            &written_entries,
            preserve_old,
        ) {
            Ok(s) => s,
            Err(reason) => return fail(reason),
        };

        clean_versions(&versions_folder, max_versions as usize); // L1: after verified swap
        write_stored_manifest(&sidecar, &m);

        if old_backup_protected {
            if let Err(e) = config::remove_old_backup_key(&pair_key) {
                crate::synclog::write(&format!(
                    "  [OLD-BACKUP-LIST-FAIL] {} — backup saved, could not update old-backups list: {}",
                    leaf, e
                ));
                return fail(format!(
                    "backup saved, but could not update this PC's old-backup list ({})",
                    e
                ));
            }
        }

        let size_mb = current_size as f64 / 1_048_576.0;
        let non_empty_skipped = problem_skipped_names(&skipped);
        let msg = if !non_empty_skipped.is_empty() || !unreadable_entries.is_empty() {
            let what = format_incomplete_list(&non_empty_skipped, &unreadable_entries);
            if snapshotted {
                format!(
                    "Backed up {} files ({:.1} MB), but not completely — could not read: {}. Previous version archived.",
                    current_count, size_mb, what
                )
            } else {
                format!(
                    "Backed up {} files ({:.1} MB), but not completely — could not read: {}.",
                    current_count, size_mb, what
                )
            }
        } else if snapshotted {
            format!("Backed up {} files ({:.1} MB). Previous version archived.", current_count, size_mb)
        } else {
            format!("Backed up {} files ({:.1} MB).", current_count, size_mb)
        };
        return SyncPairOutcome {
            ok: true,
            message: msg,
            skipped_files: skipped,
            unreadable_entries,
            files_backed_up: Some(current_count),
        };
    }

    let non_empty_unchanged = problem_skipped_names(&unchanged_unreadable);
    if !non_empty_unchanged.is_empty() || !unreadable_entries.is_empty() {
        let what = format_incomplete_list(&non_empty_unchanged, &unreadable_entries);
        return SyncPairOutcome {
            ok: true,
            message: format!("Backed up, but not completely — could not read: {}.", what),
            skipped_files: unchanged_unreadable,
            unreadable_entries,
            files_backed_up: None,
        };
    }

    if old_backup_protected && unchanged_unreadable.is_empty() && unreadable_entries.is_empty() {
        if let Err(e) = config::remove_old_backup_key(&pair_key) {
            crate::synclog::write(&format!(
                "  [OLD-BACKUP-LIST-FAIL] {} — up to date, could not update old-backups list: {}",
                leaf, e
            ));
            return fail(format!(
                "backup is up to date, but could not update this PC's old-backup list ({})",
                e
            ));
        }
    }

    SyncPairOutcome {
        ok: true,
        message: "No changes \u{2014} up to date.".into(),
        skipped_files: unchanged_unreadable,
        unreadable_entries,
        files_backed_up: None,
    }
}

/// Pre-check ALL folders before restoring ANY. Returns list of failures (path, reason).
/// If ANY failure exists, the caller must abort the entire restore — no partial restores.
pub fn pre_check_restore(paths: &[String]) -> Vec<(String, String)> {
    let mut failures = Vec::new();
    use std::io::Read;

    for path in paths {
        let leaf = std::path::Path::new(path).file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if config::pending_move_for_source(path).is_some() {
            failures.push((
                path.clone(),
                "backup move is waiting on a file lock — retry when unlocked".into(),
            ));
            continue;
        }
        // L-1: do NOT migrate here — restore_pair_from_cloud migrates under the
        // lock; an unlocked rename from the pre-check violates C3 and converges
        // to a redundant re-backup at best, a lost race at worst.
        let backup = config::backup_file_for(path);

        // H-1: restorable-predicate PARITY with restore_pair_from_cloud — the
        // old check accepted only the keyed archive, so an unmigrated pre-C2
        // store (leaf-only, or v1.3 raw folder) aborted the GUI Restore flow
        // with a false "backup missing" BEFORE the code that would migrate it
        // could ever run. Read-only existence checks; migration still happens
        // under the lock in restore.
        let restorable = backup.exists()
            // pre-C2 leaf-only dir with archive inside (migration will handle it)
            || config::script_dir().join("backup").join(&leaf).join(format!("{}.tar.zst", leaf)).exists()
            // v1.3-era raw folder (restore_pair's own robocopy fallback)
            || config::legacy_raw_folder(path).is_some();

        // 1. Backup archive exists (in any supported form)?
        if !restorable {
            failures.push((path.clone(), "backup missing".into()));
            continue;
        }

        // 2. Archive is valid zstd? (check magic bytes: 28 b5 2f fd)
        //    Only when the KEYED archive exists — a legacy fallback (raw folder)
        //    is restored by robocopy, not by zstd decode, so magic check N/A.
        if backup.exists() {
            let mut header = [0u8; 4];
            match std::fs::File::open(&backup) {
                Err(e) => {
                    log_cannot_read(&backup, &e.to_string());
                    failures.push((path.clone(), unreadable_backup_message()));
                    continue;
                }
                Ok(mut f) => match f.read_exact(&mut header) {
                    Ok(()) if header == [0x28, 0xb5, 0x2f, 0xfd] => {}
                    Ok(()) => {
                        log_damaged_archive(&backup, "invalid zstd magic header");
                        failures.push((path.clone(), damaged_backup_message(path, None)));
                        continue;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                        log_damaged_archive(&backup, "archive file is empty or truncated (< 4 bytes)");
                        failures.push((path.clone(), damaged_backup_message(path, None)));
                        continue;
                    }
                    Err(e) => {
                        log_cannot_read(&backup, &e.to_string());
                        failures.push((path.clone(), unreadable_backup_message()));
                        continue;
                    }
                },
            }
        }
        // 3. Destination is writable? (NEVER create `dest` itself here — if an
        //    earlier restore was killed mid-swap, `dest` is missing and `*.lrgex_bak.*`
        //    must be recovered into `dest` first! Test the nearest existing ancestor.)
        let dest = std::path::Path::new(path);
        let probe_dir = if dest.exists() {
            Some(dest)
        } else {
            let mut cur = dest.parent();
            while let Some(p) = cur {
                if p.exists() {
                    break;
                }
                cur = p.parent();
            }
            cur
        };
        match probe_dir {
            Some(dir) => {
                let test = dir.join(format!(".lrgex_write_test_{}", std::process::id()));
                match std::fs::File::create(&test) {
                    Ok(_) => {
                        let _ = std::fs::remove_file(&test);
                    }
                    Err(e) => {
                        failures.push((path.clone(), format!("write test failed: {}", e)));
                        continue;
                    }
                }
            }
            None => {
                failures.push((
                    path.clone(),
                    "cannot create folder: drive or parent folder does not exist".into(),
                ));
                continue;
            }
        }
    }

    failures
}

// ==================== SAFE RESTORE & "BEFORE RESTORE" ====================

pub const BEFORE_RESTORE_PREFIX: &str = "before_restore_";
pub const BEFORE_THIS_WINDOWS_PREFIX: &str = "before_this_windows_";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BeforeRestoreMeta {
    pub kind: String,
    pub created: String,
    pub file_count: usize,
    pub replace_whole: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeptSummary {
    pub before_restore_count: usize,
    pub before_restore_files: usize,
    pub from_before_windows_count: usize,
    pub from_before_windows_files: usize,
}

impl KeptSummary {
    pub fn has_any(&self) -> bool {
        self.before_restore_count > 0 || self.from_before_windows_count > 0
    }
}

#[derive(Debug, Clone, Default)]
pub struct RestoreDetails {
    pub ok: bool,
    pub message: String,
    pub kept_count: usize,
    pub before_restore_id: Option<String>,
}

pub fn is_before_restore_name(name: &str) -> bool {
    name.starts_with(BEFORE_RESTORE_PREFIX)
}

pub fn is_before_this_windows_name(name: &str) -> bool {
    name.starts_with(BEFORE_THIS_WINDOWS_PREFIX)
}

pub fn is_kept_snapshot_name(name: &str) -> bool {
    is_before_restore_name(name) || is_before_this_windows_name(name)
}

pub fn read_before_restore_meta(dir: &Path) -> Option<BeforeRestoreMeta> {
    let raw = std::fs::read_to_string(dir.join("meta.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Summary of all permanent kept entries (`Before restore` and `From before this Windows`)
/// in a folder's `_versions/<key>` directory. Read-only, never touches normal snapshots.
pub fn kept_summary(versions_dir: &Path) -> KeptSummary {
    let Ok(entries) = std::fs::read_dir(versions_dir) else {
        return KeptSummary::default();
    };
    let mut sum = KeptSummary::default();
    for e in entries.flatten() {
        if !e.path().is_dir() {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        if is_before_restore_name(&name) {
            sum.before_restore_count += 1;
            sum.before_restore_files += read_before_restore_meta(&e.path())
                .map(|m| m.file_count)
                .unwrap_or(0);
        } else if is_before_this_windows_name(&name) {
            sum.from_before_windows_count += 1;
            sum.from_before_windows_files += read_before_restore_meta(&e.path())
                .map(|m| m.file_count)
                .unwrap_or(0);
        }
    }
    sum
}

#[cfg(test)]
pub fn before_restore_summary(versions_dir: &Path) -> (usize, usize) {
    let ks = kept_summary(versions_dir);
    (ks.before_restore_count, ks.before_restore_files)
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestRestoreFault {
    FailKeepingBeforeRestore,
    FailCopyingPcOnly,
    FailBeforeSwapRenameDest,
    FailAfterRenameDestBeforeRenameTemp,
    FailAfterSwapBeforeCleanupBak,
}

#[cfg(test)]
thread_local! {
    static TEST_RESTORE_FAULT: std::cell::Cell<Option<TestRestoreFault>> =
        const { std::cell::Cell::new(None) };
    static TEST_BEFORE_SWAP_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce(&Path)>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub fn set_test_restore_fault(fault: Option<TestRestoreFault>) {
    TEST_RESTORE_FAULT.with(|c| c.set(fault));
}

#[cfg(test)]
pub fn set_test_before_swap_hook(hook: Option<Box<dyn FnOnce(&Path)>>) {
    TEST_BEFORE_SWAP_HOOK.with(|c| *c.borrow_mut() = hook);
}

#[cfg(test)]
fn run_test_before_swap_hook(dest: &Path) {
    let hook = TEST_BEFORE_SWAP_HOOK.with(|c| c.borrow_mut().take());
    if let Some(f) = hook {
        f(dest);
    }
}

#[cfg(test)]
fn take_test_restore_fault(expected: TestRestoreFault) -> bool {
    TEST_RESTORE_FAULT.with(|c| {
        if c.get() == Some(expected) {
            c.set(None);
            true
        } else {
            false
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestorePolicy {
    MergeKeepNew,
    ReplaceWholeGame,
    ReplaceVersionKeepReplaced,
}

enum RestorePayload<'a> {
    Archive(&'a Path),
    RawDir(&'a Path),
}

#[derive(Debug, Clone)]
enum TreeEntryKind {
    File,
    Link {
        target: PathBuf,
        is_junction: bool,
        is_dir_link: bool,
    },
    EmptyDir,
}

#[derive(Debug, Clone)]
struct TreeEntry {
    key: String,
    rel: PathBuf,
    abs: PathBuf,
    kind: TreeEntryKind,
}

fn norm_rel_key(rel: &Path) -> String {
    rel.to_string_lossy().replace('\\', "/").to_lowercase()
}

/// Build an O(N) clash index for a set of normalized relative keys:
/// `(non_empty_keys, ancestor_dirs)` so checking whether any path clashes
/// (file vs directory in either direction) is O(depth) instead of O(N * M).
pub(crate) fn build_clash_index<'a>(
    keys: impl IntoIterator<Item = &'a str>,
) -> (
    std::collections::HashSet<String>,
    std::collections::HashSet<String>,
) {
    let mut non_empty: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut ancestors: std::collections::HashSet<String> = std::collections::HashSet::new();
    for k in keys {
        non_empty.insert(k.to_string());
        for (idx, ch) in k.char_indices() {
            if ch == '/' && idx > 0 {
                ancestors.insert(k[..idx].to_string());
            }
        }
    }
    (non_empty, ancestors)
}

pub(crate) fn key_clashes_with_index(
    key: &str,
    non_empty_keys: &std::collections::HashSet<String>,
    ancestor_dirs: &std::collections::HashSet<String>,
) -> bool {
    if ancestor_dirs.contains(key) {
        return true;
    }
    for (idx, ch) in key.char_indices() {
        if ch == '/' && idx > 0 && non_empty_keys.contains(&key[..idx]) {
            return true;
        }
    }
    false
}

fn walk_tree_exact(root: &Path) -> Result<Vec<TreeEntry>, String> {
    fn walk(cur_abs: &Path, cur_rel: &Path, out: &mut Vec<TreeEntry>) -> Result<bool, String> {
        let rd = std::fs::read_dir(&win32_fs_path(cur_abs))
            .map_err(|e| format!("could not read '{}': {}", cur_abs.display(), e))?;
        let mut has_children = false;
        let mut items: Vec<_> = Vec::new();
        for res in rd {
            let entry = res.map_err(|e| format!("could not read entry in '{}': {}", cur_abs.display(), e))?;
            items.push(entry);
        }
        items.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
        for entry in items {
            has_children = true;
            let name = entry.file_name();
            let p = cur_abs.join(&name);
            let rel = cur_rel.join(&name);
            let key = norm_rel_key(&rel);
            let meta = std::fs::symlink_metadata(&win32_fs_path(&p))
                .map_err(|e| format!("could not inspect '{}': {}", p.display(), e))?;
            let ft = meta.file_type();
            if ft.is_symlink() {
                let target = std::fs::read_link(&win32_fs_path(&p))
                    .map_err(|e| format!("could not read link '{}': {}", p.display(), e))?;
                #[cfg(windows)]
                let (is_junction, is_dir_link) = {
                    use std::os::windows::fs::FileTypeExt;
                    let dir_sym = ft.is_symlink_dir();
                    let file_sym = ft.is_symlink_file();
                    (!dir_sym && !file_sym, dir_sym)
                };
                #[cfg(not(windows))]
                let (is_junction, is_dir_link) = (false, false);
                out.push(TreeEntry {
                    key,
                    rel,
                    abs: p,
                    kind: TreeEntryKind::Link {
                        target,
                        is_junction,
                        is_dir_link,
                    },
                });
            } else if ft.is_dir() {
                let child_has_items = walk(&p, &rel, out)?;
                if !child_has_items {
                    out.push(TreeEntry {
                        key,
                        rel,
                        abs: p,
                        kind: TreeEntryKind::EmptyDir,
                    });
                }
            } else if ft.is_file() {
                out.push(TreeEntry {
                    key,
                    rel,
                    abs: p,
                    kind: TreeEntryKind::File,
                });
            }
        }
        Ok(has_children)
    }

    if !win32_fs_path(root).exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    walk(root, Path::new(""), &mut out)?;
    Ok(out)
}

fn files_identical(a: &Path, b: &Path) -> Result<bool, String> {
    let fa_path = win32_fs_path(a);
    let fb_path = win32_fs_path(b);
    let ma = std::fs::metadata(&fa_path).map_err(|e| format!("stat '{}': {}", a.display(), e))?;
    let mb = std::fs::metadata(&fb_path).map_err(|e| format!("stat '{}': {}", b.display(), e))?;
    if ma.len() != mb.len() {
        return Ok(false);
    }
    let mut fa = std::fs::File::open(&fa_path).map_err(|e| format!("open '{}': {}", a.display(), e))?;
    let mut fb = std::fs::File::open(&fb_path).map_err(|e| format!("open '{}': {}", b.display(), e))?;
    let mut ba = vec![0u8; RETIRE_STREAM_BUF_BYTES];
    let mut bb = vec![0u8; RETIRE_STREAM_BUF_BYTES];
    loop {
        let na = fa.read(&mut ba).map_err(|e| format!("read '{}': {}", a.display(), e))?;
        if na == 0 {
            return Ok(true);
        }
        fb.read_exact(&mut bb[..na])
            .map_err(|e| format!("read '{}': {}", b.display(), e))?;
        if ba[..na] != bb[..na] {
            return Ok(false);
        }
    }
}

fn copy_file_preserve(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(&win32_fs_path(parent))
            .map_err(|e| format!("create dir '{}': {}", parent.display(), e))?;
    }
    let src_fs = win32_fs_path(src);
    let dst_fs = win32_fs_path(dst);
    let src_meta = std::fs::metadata(&src_fs)
        .map_err(|e| format!("read metadata '{}': {}", src.display(), e))?;
    let snap = read_meta_from(&src_meta);

    let mut fin = std::fs::File::open(&src_fs)
        .map_err(|e| format!("open '{}': {}", src.display(), e))?;
    let mut fout = std::fs::File::create(&dst_fs)
        .map_err(|e| format!("create '{}': {}", dst.display(), e))?;
    std::io::copy(&mut fin, &mut fout)
        .map_err(|e| format!("copy '{}' -> '{}': {}", src.display(), dst.display(), e))?;
    fout.flush()
        .map_err(|e| format!("flush '{}': {}", dst.display(), e))?;

    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        let raw = fout.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
        if let Err(e) = apply_file_meta_handle(raw, snap.mtime, snap.ctime, snap.attrs) {
            crate::synclog::write(&format!(
                "  [META-WARN] could not preserve marks/dates on '{}': {}",
                dst.display(),
                e
            ));
        }
    }
    #[cfg(not(windows))]
    if let Ok(t) = src_meta.modified() {
        let _ = fout.set_modified(t);
    }
    Ok(())
}

/// Place a PC-only file into the same-volume staging folder:
/// - For non-read-only files: hard-link (0 extra disk space, preserves ALL NTFS
///   attributes/times/ACLs; unlinking `bak` afterwards never needs to clear any bit).
/// - For read-only files (where clearing read-only on `bak` would also alter `dest`
///   if hard-linked!) or when hard-link is unsupported (FAT32/exFAT/network/link limit):
///   fall back to a real copy that preserves all Windows attributes and mtime.
fn place_pc_only_file(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(&win32_fs_path(parent))
            .map_err(|e| format!("create dir '{}': {}", parent.display(), e))?;
    }
    let src_fs = win32_fs_path(src);
    let dst_fs = win32_fs_path(dst);
    let meta = std::fs::metadata(&src_fs).ok();
    let is_ro = meta
        .as_ref()
        .map(|m| m.permissions().readonly())
        .unwrap_or(true);
    let orig_attrs = meta.as_ref().and_then(|m| read_meta_from(m).attrs);
    if !is_ro && std::fs::hard_link(&src_fs, &dst_fs).is_ok() {
        // Creating a hard link on NTFS can set FILE_ATTRIBUTE_ARCHIVE on the shared
        // MFT record; restore the exact original marks if Archive was cleared.
        #[cfg(windows)]
        if let Some(a) = orig_attrs {
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_ARCHIVE;
            if (a & FILE_ATTRIBUTE_ARCHIVE) == 0 {
                let _ = set_file_attrs(dst, a);
            }
        }
        return Ok(());
    }
    copy_file_preserve(src, dst)
}

/// Fixed streaming buffer size used by `retire_dest_bak` and `files_identical`.
/// Whole files and `"Before restore"` archives are NEVER buffered in memory.
pub(crate) const RETIRE_STREAM_BUF_BYTES: usize = 64 * 1024;

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct RetireStats {
    pub max_buf_bytes: usize,
    pub archives_opened: usize,
    pub entries_hashed: usize,
}

#[cfg(test)]
pub(crate) fn test_retire_dest_bak(
    source: &str,
    dest: &Path,
    bak: &Path,
) -> Result<(usize, RetireStats), String> {
    retire_dest_bak_inner(source, dest, bak)
}

fn stream_size_and_sha256<R: Read>(
    reader: &mut R,
    buf: &mut [u8],
    stats: &mut RetireStats,
) -> Result<(u64, [u8; 32]), String> {
    use sha2::{Digest, Sha256};
    if buf.len() > stats.max_buf_bytes {
        stats.max_buf_bytes = buf.len();
    }

    let mut hasher = Sha256::new();
    let mut total = 0u64;
    loop {
        let n = reader
            .read(buf)
            .map_err(|e| format!("stream read: {}", e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hasher.finalize().into()))
}

/// Sort key for `before_restore_YYYYMMDD_HHMMSS[_N]` so newer folders sort higher.
fn before_restore_sort_key(name: &str) -> (&str, usize) {
    let rest = name.strip_prefix(BEFORE_RESTORE_PREFIX).unwrap_or(name);
    if let Some((head, tail)) = rest.rsplit_once('_') {
        if head.contains('_') {
            if let Ok(n) = tail.parse::<usize>() {
                return (head, n);
            }
        }
    }
    (rest, 0)
}

enum PendingBakKind {
    File {
        size: u64,
        sha256: Option<[u8; 32]>,
    },
    Link {
        target: PathBuf,
    },
}

struct PendingBakEntry {
    entry: TreeEntry,
    kind: PendingBakKind,
    proven: bool,
}

/// THE ONE shared function allowed to delete any `*.lrgex_bak.*` directory.
/// Proves that every file/link in `bak` is already present with identical content
/// in `dest` OR in an existing `"Before restore"` archive. Any entry not proven
/// safe (for example from a mid-swap crash where another program recreated `dest`,
/// or a file written/edited in `dest` between classification and swap) is saved
/// to `"Before restore"` FIRST. If saving fails, `bak` stays intact on disk.
///
/// Streams `"Before restore"` archives newest-first with a fixed 64 KB buffer
/// (checking key -> size -> SHA-256, stopping as soon as every entry is proven)
/// so memory stays flat even with tens of gigabytes of kept files.
fn retire_dest_bak(source: &str, dest: &Path, bak: &Path) -> Result<usize, String> {
    retire_dest_bak_inner(source, dest, bak).map(|(kept, _)| kept)
}

fn retire_dest_bak_inner(
    source: &str,
    dest: &Path,
    bak: &Path,
) -> Result<(usize, RetireStats), String> {
    let mut stats = RetireStats::default();
    if !bak.exists() {
        return Ok((0, stats));
    }
    let bak_entries = walk_tree_exact(bak)?;
    let dest_entries = walk_tree_exact(dest)?;
    let mut dest_by_key: std::collections::HashMap<String, &TreeEntry> =
        std::collections::HashMap::with_capacity(dest_entries.len());
    for de in &dest_entries {
        dest_by_key.insert(de.key.clone(), de);
    }

    let mut pending: Vec<PendingBakEntry> = Vec::new();

    for be in bak_entries {
        if matches!(be.kind, TreeEntryKind::EmptyDir) {
            continue;
        }
        // 1. Proven present in `dest` with exact same content/target?
        let in_dest_same = match (dest_by_key.get(&be.key).copied(), &be.kind) {
            (Some(de), TreeEntryKind::File) if matches!(de.kind, TreeEntryKind::File) => {
                if same_ntfs_file(&be.abs, &de.abs) {
                    true
                } else {
                    files_identical(&be.abs, &de.abs)?
                }
            }
            (
                Some(TreeEntry {
                    kind: TreeEntryKind::Link { target: dt, .. },
                    ..
                }),
                TreeEntryKind::Link { target: bt, .. },
            ) => dt == bt,
            _ => false,
        };
        if in_dest_same {
            continue;
        }

        // Not in `dest` -> needs proof from an existing `"Before restore"` archive.
        let kind = match &be.kind {
            TreeEntryKind::File => {
                let size = std::fs::symlink_metadata(&be.abs)
                    .map_err(|e| format!("stat bak file '{}': {}", be.rel.display(), e))?
                    .len();
                PendingBakKind::File { size, sha256: None }
            }
            TreeEntryKind::Link { target, .. } => PendingBakKind::Link {
                target: target.clone(),
            },
            TreeEntryKind::EmptyDir => continue,
        };
        pending.push(PendingBakEntry {
            entry: be,
            kind,
            proven: false,
        });
    }

    let versions_dir = config::trash_path_for(source);

    // 2. Stream existing `"Before restore"` archives newest-first, checking only
    //    unproven keys (size first, then streaming SHA-256 with a fixed 64 KB buffer).
    if !pending.is_empty() {
        let mut open_by_key: std::collections::HashMap<String, Vec<usize>> =
            std::collections::HashMap::with_capacity(pending.len());
        for (idx, p) in pending.iter().enumerate() {
            open_by_key
                .entry(p.entry.key.clone())
                .or_default()
                .push(idx);
        }
        let mut remaining_open = pending.len();

        let mut br_dirs: Vec<(String, PathBuf)> = std::fs::read_dir(&versions_dir)
            .ok()
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().to_string();
                        if is_before_restore_name(&name) && e.path().is_dir() {
                            Some((name, e.path()))
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        br_dirs.sort_by(|a, b| {
            before_restore_sort_key(&b.0).cmp(&before_restore_sort_key(&a.0))
        });

        let mut stream_buf = vec![0u8; RETIRE_STREAM_BUF_BYTES];

        'archives: for (_dir_name, br_dir) in br_dirs {
            if remaining_open == 0 {
                break;
            }
            let mut zst_files: Vec<PathBuf> = std::fs::read_dir(&br_dir)
                .ok()
                .map(|rd| {
                    rd.flatten()
                        .map(|f| f.path())
                        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("zst"))
                        .collect()
                })
                .unwrap_or_default();
            zst_files.sort_by(|a, b| b.cmp(a));

            for zst_path in zst_files {
                if remaining_open == 0 {
                    break 'archives;
                }
                let Ok(file) = std::fs::File::open(&zst_path) else {
                    continue;
                };
                let Ok(dec) = zstd::Decoder::new(file) else {
                    continue;
                };
                stats.archives_opened += 1;

                let mut tar = tar::Archive::new(dec);
                let mut matched_in_archive: Vec<usize> = Vec::new();
                let mut archive_ok = true;
                {
                    let Ok(entries) = tar.entries() else {
                        continue;
                    };

                    for entry_res in entries {
                        let Ok(mut entry) = entry_res else {
                            archive_ok = false;
                            break;
                        };
                        let Ok(rel) = entry.path().map(|p| p.into_owned()) else {
                            continue;
                        };
                        let key = norm_rel_key(&rel);
                        let Some(indices) = open_by_key.get(&key) else {
                            continue;
                        };
                        if !indices.iter().any(|&i| !pending[i].proven && !matched_in_archive.contains(&i)) {
                            continue;
                        }

                        let etype = entry.header().entry_type();
                        if etype.is_symlink() {
                            if let Ok(Some(tgt)) = entry.link_name() {
                                for &idx in indices {
                                    if pending[idx].proven || matched_in_archive.contains(&idx) {
                                        continue;
                                    }
                                    if let PendingBakKind::Link { ref target } = pending[idx].kind {
                                        if target.as_path() == tgt.as_ref() {
                                            matched_in_archive.push(idx);
                                        }
                                    }
                                }
                            }
                        } else if etype.is_file() {
                            let Ok(entry_size) = entry.header().size() else {
                                continue;
                            };
                            let any_size_match = indices.iter().any(|&idx| {
                                !pending[idx].proven
                                    && !matched_in_archive.contains(&idx)
                                    && matches!(
                                        pending[idx].kind,
                                        PendingBakKind::File { size, .. } if size == entry_size
                                    )
                            });
                            if !any_size_match {
                                continue;
                            }

                            stats.entries_hashed += 1;

                            let Ok((actual_size, archive_hash)) =
                                stream_size_and_sha256(&mut entry, &mut stream_buf, &mut stats)
                            else {
                                archive_ok = false;
                                break;
                            };
                            if actual_size != entry_size {
                                archive_ok = false;
                                break;
                            }

                            for &idx in indices {
                                let item = &mut pending[idx];
                                if item.proven || matched_in_archive.contains(&idx) {
                                    continue;
                                }
                                let bak_hash = match item.kind {
                                    PendingBakKind::File { size, ref mut sha256 }
                                        if size == actual_size =>
                                    {
                                        if let Some(h) = *sha256 {
                                            h
                                        } else {
                                            let mut f = std::fs::File::open(&item.entry.abs)
                                                .map_err(|e| {
                                                    format!(
                                                        "open bak file '{}': {}",
                                                        item.entry.rel.display(),
                                                        e
                                                    )
                                                })?;
                                            let (bak_len, h) =
                                                stream_size_and_sha256(&mut f, &mut stream_buf, &mut stats)
                                                    .map_err(|e| {
                                                        format!(
                                                            "read bak file '{}': {}",
                                                            item.entry.rel.display(),
                                                            e
                                                        )
                                                    })?;
                                            if bak_len != size {
                                                continue;
                                            }
                                            *sha256 = Some(h);
                                            h
                                        }
                                    }
                                    _ => continue,
                                };
                                if bak_hash == archive_hash {
                                    matched_in_archive.push(idx);
                                }
                            }
                        }
                    }
                }
                // Only trust matches from a Before-restore archive after its zstd checksum
                // verifies cleanly to EOF; a damaged archive must never cause `bak` deletion.
                if archive_ok && !matched_in_archive.is_empty() {
                    let mut dec = tar.into_inner();
                    if drain_zstd_to_eof(&mut dec).is_ok() {
                        for idx in matched_in_archive {
                            if !pending[idx].proven {
                                pending[idx].proven = true;
                                remaining_open -= 1;
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. Any entry still unproven in `dest` or `"Before restore"` MUST be saved first!
    let unaccounted: Vec<TreeEntry> = pending
        .into_iter()
        .filter(|p| !p.proven)
        .map(|p| p.entry)
        .collect();

    let newly_kept = if !unaccounted.is_empty() {
        let pair_key = config::pair_key(source);
        let (_, _, count) = save_before_restore(&versions_dir, &pair_key, &unaccounted, false)?;
        crate::synclog::write(&format!(
            "  [RECOVER-KEEP] {} from '{}' (before cleanup)",
            crate::ops::format_kept_after_restore(count),
            bak.display()
        ));
        count
    } else {
        0
    };

    // Every single file in `bak` is now proven safe in `dest` or `"Before restore"`.
    remove_tree_readonly_safe(bak);
    Ok((newly_kept, stats))
}

/// Recover or safely retire any pre-existing `<name>.lrgex_bak.*` directories
/// before reading `dest` (handles mid-swap crashes even if a program or pre-check
/// recreated `dest`). Never deletes a `bak` without `retire_dest_bak` proof.
fn recover_or_retire_dest_baks(source: &str, dest: &Path) -> Result<usize, String> {
    let Some(parent) = dest.parent() else {
        return Ok(0);
    };
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if name.is_empty() {
        return Ok(0);
    }
    let bak_prefix = format!("{}.lrgex_bak.", name);
    let mut baks: Vec<PathBuf> = std::fs::read_dir(parent)
        .ok()
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with(&bak_prefix)
                        && e.path().is_dir()
                })
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();
    baks.sort();

    let mut total_kept = 0usize;
    for bak in baks {
        if !dest.exists() {
            if let Err(e) = std::fs::rename(&bak, dest) {
                return Err(format!(
                    "could not recover interrupted restore backup '{}': {}",
                    bak.display(),
                    e
                ));
            }
        } else {
            total_kept += retire_dest_bak(source, dest, &bak)?;
        }
    }
    Ok(total_kept)
}

fn stage_raw_dir(src_raw: &Path, temp_dir: &Path) -> Result<Vec<DeferredDirMeta>, String> {
    let entries = walk_tree_exact(src_raw)?;
    let mut dir_meta = Vec::new();
    for entry in entries {
        let dst = temp_dir.join(&entry.rel);
        match entry.kind {
            TreeEntryKind::File => copy_file_preserve(&entry.abs, &dst)?,
            TreeEntryKind::Link {
                ref target,
                is_junction,
                is_dir_link,
            } => recreate_link(&dst, target, is_junction, is_dir_link)?,
            TreeEntryKind::EmptyDir => {
                std::fs::create_dir_all(&win32_fs_path(&dst))
                    .map_err(|e| format!("create dir '{}': {}", dst.display(), e))?;
                let m = read_meta(&entry.abs);
                dir_meta.push(DeferredDirMeta {
                    rel: entry.rel,
                    mtime: m.mtime,
                    ctime: m.ctime,
                    attrs: m.attrs,
                });
            }
        }
    }
    Ok(dir_meta)
}

fn save_before_restore(
    versions_dir: &Path,
    pair_key: &str,
    entries: &[TreeEntry],
    replace_whole: bool,
) -> Result<(String, PathBuf, usize), String> {
    #[cfg(test)]
    if take_test_restore_fault(TestRestoreFault::FailKeepingBeforeRestore) {
        return Err("simulated failure while saving files before the restore".into());
    }

    std::fs::create_dir_all(versions_dir)
        .map_err(|e| crate::ops::format_save_before_restore_err(&e))?;

    let seq = {
        use std::sync::atomic::{AtomicU64, Ordering};
        static BR_SEQ: AtomicU64 = AtomicU64::new(0);
        BR_SEQ.fetch_add(1, Ordering::SeqCst)
    };
    let tmp_dir = versions_dir.join(format!(".tmp_before_restore_{}_{}", std::process::id(), seq));
    remove_tree_readonly_safe(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir)
        .map_err(|e| crate::ops::format_save_before_restore_err(&e))?;

    let arch_path = tmp_dir.join(format!("{}.tar.zst", pair_key));
    let pack_res: Result<usize, String> = (|| {
        let f = std::fs::File::create(&arch_path)
            .map_err(|e| crate::ops::format_save_before_restore_err(&e))?;
        let mut enc = zstd::Encoder::new(f, 3)
            .map_err(|e| crate::ops::format_save_before_restore_err(&e))?;
        enc.include_checksum(true)
            .map_err(|e| crate::ops::format_save_before_restore_err(&e))?;
        let mut builder = tar::Builder::new(enc);
        let mut file_count = 0usize;

        for entry in entries {
            let rel_str = entry.rel.to_string_lossy().replace('\\', "/");
            match &entry.kind {
                TreeEntryKind::File => {
                    let mut src_f = std::fs::File::open(&win32_fs_path(&entry.abs))
                        .map_err(|e| crate::ops::format_save_file_before_restore_err(&entry.rel.display(), &e))?;
                    let meta = src_f
                        .metadata()
                        .map_err(|e| crate::ops::format_save_file_before_restore_err(&entry.rel.display(), &e))?;
                    let snap = read_meta_from(&meta);
                    emit_pax_extensions(&mut builder, snap)
                        .map_err(|e| crate::ops::format_save_file_before_restore_err(&entry.rel.display(), &e))?;
                    let mut h = make_header(meta.len(), snap.mtime);
                    builder
                        .append_data(&mut h, &rel_str, &mut src_f)
                        .map_err(|e| crate::ops::format_save_file_before_restore_err(&entry.rel.display(), &e))?;
                    file_count += 1;
                }
                TreeEntryKind::Link {
                    target,
                    is_junction,
                    is_dir_link,
                } => {
                    let snap = read_meta(&entry.abs);
                    let _ = emit_pax_extensions(&mut builder, snap);
                    let mut h = tar::Header::new_gnu();
                    h.set_entry_type(tar::EntryType::Symlink);
                    h.set_size(0);
                    h.set_mode(if *is_junction || *is_dir_link { 0o777 } else { 0o644 });
                    h.set_mtime(snap.mtime.max(FAT32_EPOCH));
                    h.set_cksum();
                    builder
                        .append_link(&mut h, &rel_str, target)
                        .map_err(|e| crate::ops::format_save_file_before_restore_err(&entry.rel.display(), &e))?;
                    file_count += 1;
                }
                TreeEntryKind::EmptyDir => {
                    let snap = read_meta(&entry.abs);
                    emit_pax_extensions(&mut builder, snap)
                        .map_err(|e| crate::ops::format_save_file_before_restore_err(&rel_str, &e))?;
                    let mut h = make_dir_header(snap.mtime);
                    let empty: &[u8] = &[];
                    builder
                        .append_data(&mut h, &rel_str, empty)
                        .map_err(|e| crate::ops::format_save_file_before_restore_err(&rel_str, &e))?;
                }
            }
        }
        builder
            .finish()
            .map_err(|e| crate::ops::format_save_before_restore_err(&e))?;
        let mut enc = builder
            .into_inner()
            .map_err(|e| crate::ops::format_save_before_restore_err(&e))?;
        enc.flush()
            .map_err(|e| crate::ops::format_save_before_restore_err(&e))?;
        let file = enc
            .finish()
            .map_err(|e| crate::ops::format_save_before_restore_err(&e))?;
        file.sync_all()
            .map_err(|e| crate::ops::format_save_before_restore_err(&e))?;
        Ok(file_count)
    })();

    let file_count = match pack_res {
        Ok(c) => c,
        Err(e) => {
            remove_tree_readonly_safe(&tmp_dir);
            return Err(e);
        }
    };

    let now = chrono::Local::now();
    let base_id = format!("{}{}", BEFORE_RESTORE_PREFIX, now.format("%Y%m%d_%H%M%S"));
    let meta = BeforeRestoreMeta {
        kind: "before_restore".into(),
        created: now.format("%Y-%m-%d %H:%M:%S").to_string(),
        file_count,
        replace_whole,
    };
    let meta_json = serde_json::to_string_pretty(&meta)
        .map_err(|e| crate::ops::format_save_before_restore_err(&e))?;
    if let Err(e) = std::fs::write(tmp_dir.join("meta.json"), meta_json) {
        remove_tree_readonly_safe(&tmp_dir);
        return Err(crate::ops::format_save_before_restore_err(&e));
    }

    // Atomically publish into _versions/<key>/before_restore_<timestamp>[_<n>].
    let mut final_id = base_id.clone();
    let mut final_dir = versions_dir.join(&final_id);
    let mut suffix = 1usize;
    while final_dir.exists() {
        final_id = format!("{}_{}", base_id, suffix);
        final_dir = versions_dir.join(&final_id);
        suffix += 1;
    }
    if let Err(e) = std::fs::rename(&tmp_dir, &final_dir) {
        remove_tree_readonly_safe(&tmp_dir);
        return Err(crate::ops::format_save_before_restore_err(&e));
    }
    Ok((final_id, final_dir, file_count))
}

fn is_source_known_game(source: &str) -> bool {
    if let Some((cfg, _)) = config::parse_config_file(&config::config_path()) {
        if let Some(j) = cfg
            .junctions
            .iter()
            .find(|j| config::same_path(&j.source_path, source))
        {
            return j.is_game;
        }
    }
    false
}

/// Unified, crash-safe restore engine used by EVERY restore entry point:
/// - `restore_pair_from_cloud` (Restore Now, Restore All, auto-restore, lr restore, legacy raw folder)
/// - `restore_snapshot` (normal versions AND "Before restore" snapshots, .tar.zst AND legacy raw)
///
/// Safety order:
///   1. Recover any prior crash `*.lrgex_bak.*` before touching anything.
///   2. Stage the backup/snapshot into hidden temp dir next to `dest`.
///   3. Classify `dest` against staging (read-only).
///   4. Save any replaced/conflicting/DB-companion files to `"Before restore"` FIRST.
///      If saving fails, abort and leave `dest` completely untouched.
///   5. Copy PC-only files/links (for MergeKeepNew) into staging BEFORE the swap.
///      If copying fails, roll back staging + new `"Before restore"`, leaving `dest` untouched.
///   6. Atomic rename swap `dest -> bak`, `staging -> dest`, then delete `bak`.
fn restore_payload_safe(
    source: &str,
    payload: RestorePayload<'_>,
    policy: RestorePolicy,
    exclude_version_dir: Option<&Path>,
) -> RestoreDetails {
    let dest = Path::new(source);
    let fail = |msg: String| RestoreDetails {
        ok: false,
        message: msg,
        kept_count: 0,
        before_restore_id: None,
    };

    // Step 1: recover or safely retire any prior crash `*.lrgex_bak.*` BEFORE reading `dest`.
    let pre_recovered_kept = match recover_or_retire_dest_baks(source, dest) {
        Ok(n) => n,
        Err(e) => return fail(e),
    };

    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                return fail(format!("cannot create parent folder: {}", e));
            }
        }
    }

    let orig_dest_meta = if dest.exists() {
        Some(read_meta(dest))
    } else {
        None
    };

    // Step 2: stage backup into hidden dir on the same volume as `dest`.
    let temp_dir = new_staging_dir(dest);
    let mut dir_meta = match match payload {
        RestorePayload::Archive(arch) => unpack_into_staging(arch, &temp_dir).map_err(|e| match e {
            UnpackError::CannotRead(_) => unreadable_backup_message(),
            UnpackError::DamagedArchive(_) => damaged_backup_message(source, exclude_version_dir),
            UnpackError::Destination(s) => format!("extract failed: {}", s),
        }),
        RestorePayload::RawDir(raw) => stage_raw_dir(raw, &temp_dir),
    } {
        Ok(dm) => dm,
        Err(e) => {
            remove_tree_readonly_safe(&temp_dir);
            return fail(e);
        }
    };

    // Step 3: classify `dest` against `temp_dir` (read-only).
    let pc_entries = match walk_tree_exact(dest) {
        Ok(v) => v,
        Err(e) => {
            remove_tree_readonly_safe(&temp_dir);
            return fail(e);
        }
    };
    let backup_entries = match walk_tree_exact(&temp_dir) {
        Ok(v) => v,
        Err(e) => {
            remove_tree_readonly_safe(&temp_dir);
            return fail(e);
        }
    };

    let mut backup_by_key: std::collections::HashMap<String, &TreeEntry> =
        std::collections::HashMap::with_capacity(backup_entries.len());
    for be in &backup_entries {
        backup_by_key.insert(be.key.clone(), be);
    }
    let (backup_non_empty_keys, backup_ancestor_dirs) = build_clash_index(
        backup_entries
            .iter()
            .filter(|be| !matches!(be.kind, TreeEntryKind::EmptyDir))
            .map(|be| be.key.as_str()),
    );

    // Database companions: whenever a file `P` is in the backup, any PC file
    // `P-wal`, `P-shm`, or `P-journal` belongs with it and goes to Before restore
    // (along with PC's `P` if present, even if `P`'s main bytes match).
    let mut db_comp_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut db_main_with_comp: std::collections::HashSet<String> = std::collections::HashSet::new();
    let pc_file_keys: std::collections::HashSet<&str> = pc_entries
        .iter()
        .filter(|e| matches!(e.kind, TreeEntryKind::File))
        .map(|e| e.key.as_str())
        .collect();
    for be in &backup_entries {
        if !matches!(be.kind, TreeEntryKind::File) {
            continue;
        }
        for suf in ["-wal", "-shm", "-journal"] {
            let comp = format!("{}{}", be.key, suf);
            if pc_file_keys.contains(comp.as_str()) {
                db_comp_keys.insert(comp);
                db_main_with_comp.insert(be.key.clone());
            }
        }
    }

    let mut to_keep: Vec<TreeEntry> = Vec::new();
    let mut pc_only_to_copy: Vec<TreeEntry> = Vec::new();
    let mut any_pc_diff_or_extra = false;

    for pe in &pc_entries {
        let is_empty_dir = matches!(pe.kind, TreeEntryKind::EmptyDir);
        let in_backup = backup_by_key.get(&pe.key).copied();
        let clashes = key_clashes_with_index(&pe.key, &backup_non_empty_keys, &backup_ancestor_dirs);
        let is_db_comp = db_comp_keys.contains(&pe.key);
        let is_db_main_forced = db_main_with_comp.contains(&pe.key);

        if is_empty_dir {
            if policy == RestorePolicy::MergeKeepNew && in_backup.is_none() && !clashes {
                pc_only_to_copy.push(pe.clone());
            }
            continue;
        }

        let same_as_backup = match (in_backup, &pe.kind) {
            (Some(be), TreeEntryKind::File) if matches!(be.kind, TreeEntryKind::File) => {
                match files_identical(&pe.abs, &be.abs) {
                    Ok(eq) => eq,
                    Err(e) => {
                        remove_tree_readonly_safe(&temp_dir);
                        return fail(e);
                    }
                }
            }
            (
                Some(TreeEntry {
                    kind: TreeEntryKind::Link { target: bt, .. },
                    ..
                }),
                TreeEntryKind::Link { target: pt, .. },
            ) => bt == pt,
            _ => false,
        };

        match policy {
            RestorePolicy::MergeKeepNew => {
                if in_backup.is_some() {
                    if !same_as_backup || is_db_main_forced {
                        to_keep.push(pe.clone());
                    }
                } else if clashes || is_db_comp {
                    to_keep.push(pe.clone());
                } else {
                    pc_only_to_copy.push(pe.clone());
                }
            }
            RestorePolicy::ReplaceVersionKeepReplaced => {
                if in_backup.is_some() {
                    if !same_as_backup || is_db_main_forced {
                        to_keep.push(pe.clone());
                    }
                } else {
                    to_keep.push(pe.clone());
                }
            }
            RestorePolicy::ReplaceWholeGame => {
                if !same_as_backup || is_db_comp || is_db_main_forced || clashes {
                    any_pc_diff_or_extra = true;
                }
            }
        }
    }

    if policy == RestorePolicy::ReplaceWholeGame && any_pc_diff_or_extra {
        to_keep = pc_entries
            .iter()
            .filter(|e| !matches!(e.kind, TreeEntryKind::EmptyDir))
            .cloned()
            .collect();
    }

    // Step 4: keep this PC's files in "Before restore" FIRST.
    let mut created_br: Option<(String, PathBuf, usize)> = None;
    if !to_keep.is_empty() {
        let versions_dir = config::trash_path_for(source);
        let pair_key = config::pair_key(source);
        let replace_whole = policy == RestorePolicy::ReplaceWholeGame;
        match save_before_restore(&versions_dir, &pair_key, &to_keep, replace_whole) {
            Ok(info) => created_br = Some(info),
            Err(e) => {
                remove_tree_readonly_safe(&temp_dir);
                return fail(e);
            }
        }
    }

    let rollback_new_br = |br: &Option<(String, PathBuf, usize)>| {
        if let Some((_, ref dir, _)) = br {
            remove_tree_readonly_safe(dir);
        }
    };

    // Step 5: place PC-only files/links/empty dirs into `temp_dir` BEFORE the swap
    // (hard links for non-read-only files on same disk, attribute-preserving copy fallback).
    if !pc_only_to_copy.is_empty() {
        #[cfg(test)]
        if take_test_restore_fault(TestRestoreFault::FailCopyingPcOnly) {
            remove_tree_readonly_safe(&temp_dir);
            rollback_new_br(&created_br);
            return fail("simulated failure while copying PC-only file".into());
        }
        let mut known_dir_keys: std::collections::HashSet<String> = dir_meta
            .iter()
            .map(|d| norm_rel_key(&d.rel))
            .collect();
        for pe in &pc_only_to_copy {
            let dst_in_stage = temp_dir.join(&pe.rel);
            let res = match &pe.kind {
                TreeEntryKind::File => place_pc_only_file(&pe.abs, &dst_in_stage),
                TreeEntryKind::Link {
                    target,
                    is_junction,
                    is_dir_link,
                } => recreate_link(&dst_in_stage, target, *is_junction, *is_dir_link),
                TreeEntryKind::EmptyDir => {
                    let r = std::fs::create_dir_all(&win32_fs_path(&dst_in_stage))
                        .map_err(|e| format!("create dir '{}': {}", dst_in_stage.display(), e));
                    if r.is_ok() && known_dir_keys.insert(pe.key.clone()) {
                        let m = read_meta(&pe.abs);
                        dir_meta.push(DeferredDirMeta {
                            rel: pe.rel.clone(),
                            mtime: m.mtime,
                            ctime: m.ctime,
                            attrs: m.attrs,
                        });
                    }
                    r
                }
            };
            if let Err(e) = res {
                remove_tree_readonly_safe(&temp_dir);
                rollback_new_br(&created_br);
                return fail(format!("could not keep PC file '{}': {}", pe.rel.display(), e));
            }
            // Preserve marks/dates on any PC-only ancestor folders created for this kept item.
            let mut cur_rel = pe.rel.parent();
            while let Some(d_rel) = cur_rel {
                if d_rel.as_os_str().is_empty() {
                    break;
                }
                let dk = norm_rel_key(d_rel);
                if known_dir_keys.insert(dk) {
                    let m = read_meta(&dest.join(d_rel));
                    dir_meta.push(DeferredDirMeta {
                        rel: d_rel.to_path_buf(),
                        mtime: m.mtime,
                        ctime: m.ctime,
                        attrs: m.attrs,
                    });
                }
                cur_rel = d_rel.parent();
            }
        }
    }

    // Apply all folder marks and dates LAST (deepest-first, after all files and PC-only
    // items are in place inside `temp_dir`). Rule 8: failures are logged, never fatal.
    apply_deferred_dir_meta(&temp_dir, &dir_meta);

    // Step 6: atomic swap `dest` <-> `temp_dir`.
    // Unique bak name per swap — NEVER overwrites or blindly deletes an existing bak.
    let bak_seq = {
        use std::sync::atomic::{AtomicU64, Ordering};
        static BAK_SEQ: AtomicU64 = AtomicU64::new(0);
        BAK_SEQ.fetch_add(1, Ordering::SeqCst)
    };
    let backup_name = dest
        .parent()
        .map(|p| {
            p.join(format!(
                "{}.lrgex_bak.{}_{}",
                dest.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default(),
                std::process::id(),
                bak_seq
            ))
        })
        .unwrap_or_else(|| dest.with_extension("lrgex_bak"));

    #[cfg(test)]
    if take_test_restore_fault(TestRestoreFault::FailBeforeSwapRenameDest) {
        remove_tree_readonly_safe(&temp_dir);
        rollback_new_br(&created_br);
        return fail("simulated failure before swap".into());
    }

    #[cfg(test)]
    run_test_before_swap_hook(dest);

    // Clear the staging HIDDEN bit and restore the original folder's non-readonly
    // attributes on `temp_dir` BEFORE the rename so `dest` is never hidden.
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_READONLY;
        let pre_attrs = orig_dest_meta
            .and_then(|m| m.attrs)
            .unwrap_or(0)
            & !FILE_ATTRIBUTE_READONLY;
        let _ = set_file_attrs(&temp_dir, pre_attrs);
    }

    if dest.exists() {
        if let Err(e) = std::fs::rename(dest, &backup_name) {
            // Query open-handle holders immediately before deleting temp_dir so a
            // short-lived lock holder does not close while cleanup runs.
            let msg = crate::open_by::cannot_replace_message(dest, &e);
            remove_tree_readonly_safe(&temp_dir);
            rollback_new_br(&created_br);
            return fail(msg);
        }
    }

    #[cfg(test)]
    if take_test_restore_fault(TestRestoreFault::FailAfterRenameDestBeforeRenameTemp) {
        return fail("simulated kill during swap window".into());
    }

    if let Err(e) = std::fs::rename(&temp_dir, dest) {
        if backup_name.exists() {
            let _ = std::fs::rename(&backup_name, dest);
        }
        remove_tree_readonly_safe(&temp_dir);
        rollback_new_br(&created_br);
        return fail(format!("swap failed: {}", e));
    }

    // Restore original destination folder's creation date and read-only bit if it existed before.
    #[cfg(windows)]
    if let Some(meta) = orig_dest_meta {
        if let Err(e) = apply_dir_meta_path(dest, 0, meta.ctime, meta.attrs) {
            crate::synclog::write(&format!(
                "  [META-WARN] could not restore root folder marks/dates for '{}': {}",
                dest.display(),
                e
            ));
        }
    }

    #[cfg(test)]
    if take_test_restore_fault(TestRestoreFault::FailAfterSwapBeforeCleanupBak) {
        let (br_id, kept_count) = match created_br {
            Some((id, _, count)) => (Some(id), count),
            None => (None, 0),
        };
        return RestoreDetails {
            ok: true,
            message: String::new(),
            kept_count: kept_count + pre_recovered_kept,
            before_restore_id: br_id,
        };
    }

    // Retire `backup_name` through the ONE proof-before-delete function:
    // any file added or edited in `dest` between Step 3 and Step 6 is saved to
    // Before restore before `backup_name` is removed! If saving fails, `backup_name` stays.
    let race_kept = match retire_dest_bak(source, dest, &backup_name) {
        Ok(n) => n,
        Err(e) => {
            crate::synclog::write(&format!(
                "  [WARN] kept backup dir '{}' because verifying/saving failed: {}",
                backup_name.display(),
                e
            ));
            0
        }
    };

    let (br_id, kept_count) = match created_br {
        Some((id, _, count)) => (Some(id), count),
        None => (None, 0),
    };
    let total_kept = kept_count + pre_recovered_kept + race_kept;
    if total_kept > 0 {
        crate::synclog::write(&crate::ops::format_kept_log_line(
            total_kept,
            br_id.as_deref().unwrap_or(""),
        ));
    }
    RestoreDetails {
        ok: true,
        message: String::new(),
        kept_count: total_kept,
        before_restore_id: br_id,
    }
}

pub fn restore_pair_from_cloud_detailed(source: &str) -> RestoreDetails {
    let fail = |msg: String| RestoreDetails {
        ok: false,
        message: msg,
        kept_count: 0,
        before_restore_id: None,
    };

    // C3: hold the global mutation lock for the whole operation.
    let _pair_lock = match acquire_pair_lock(120_000) {
        Some(l) => l,
        None => {
            return fail(
                "another LRGEX operation is running — try again in a moment".into(),
            )
        }
    };
    let leaf = Path::new(source)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();

    if let Some(pm) = config::pending_move_for_source(source) {
        crate::synclog::write(&format!(
            "  [SKIP] {}  -  waiting for locked backup move ({} -> {}), skipping restore",
            leaf, pm.old_key, pm.new_key
        ));
        return fail("backup move is waiting on a file lock — will retry when unlocked".into());
    }

    // C2: migrate BEFORE resolving keyed paths — a fresh reinstall may run
    // restore before any sync ever fires (OneDrive carried the old leaf dirs).
    config::migrate_pair_key(source);
    let policy = if is_source_known_game(source) {
        RestorePolicy::ReplaceWholeGame
    } else {
        RestorePolicy::MergeKeepNew
    };
    let backup_7z = config::backup_file_for(source);

    // Try .tar.zst first (new format), else fallback to old raw folder format.
    let det = if backup_7z.exists() {
        restore_payload_safe(source, RestorePayload::Archive(&backup_7z), policy, None)
    } else if let Some(old_backup) = config::legacy_raw_folder(source) {
        restore_payload_safe(source, RestorePayload::RawDir(&old_backup), policy, None)
    } else {
        return fail("backup missing".into());
    };

    if det.ok {
        let pair_key = config::pair_key(source);
        if let Err(e) = config::remove_old_backup_key(&pair_key) {
            crate::synclog::write(&format!(
                "  [OLD-BACKUP-LIST-FAIL] {} — restored, could not update old-backups list: {}",
                leaf, e
            ));
            return RestoreDetails {
                ok: false,
                message: format!(
                    "folder was restored, but could not update this PC's old-backup list ({})",
                    e
                ),
                ..det
            };
        }
    }
    det
}

pub fn restore_pair_from_cloud(source: &str) -> (bool, String) {
    let d = restore_pair_from_cloud_detailed(source);
    (d.ok, d.message)
}

pub fn sync_all_pairs() {
    let _ = crate::ops::sync_all(false);
}

// ==================== RESTORE FROM SNAPSHOT ====================

/// Restore a specific snapshot version (or "Before restore") to the source location.
pub fn restore_snapshot_detailed(snapshot_dir: &Path, source: &str) -> RestoreDetails {
    let fail = |msg: String| RestoreDetails {
        ok: false,
        message: msg,
        kept_count: 0,
        before_restore_id: None,
    };

    // C3: hold the global mutation lock for the whole operation.
    let _pair_lock = match acquire_pair_lock(120_000) {
        Some(l) => l,
        None => {
            return fail(
                "another LRGEX operation is running — try again in a moment".into(),
            )
        }
    };
    if let Some(pm) = config::pending_move_for_source(source) {
        let leaf = Path::new(source)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        crate::synclog::write(&format!(
            "  [SKIP] {}  -  waiting for locked backup move ({} -> {}), skipping version restore",
            leaf, pm.old_key, pm.new_key
        ));
        return fail("backup move is waiting on a file lock — will retry when unlocked".into());
    }

    let snap_name = snapshot_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let policy = if is_before_restore_name(&snap_name) {
        let replace_whole = read_before_restore_meta(snapshot_dir)
            .map(|m| m.replace_whole)
            .unwrap_or_else(|| is_source_known_game(source));
        if replace_whole {
            RestorePolicy::ReplaceWholeGame
        } else {
            RestorePolicy::MergeKeepNew
        }
    } else if is_before_this_windows_name(&snap_name) {
        if is_source_known_game(source) {
            RestorePolicy::ReplaceWholeGame
        } else {
            RestorePolicy::ReplaceVersionKeepReplaced
        }
    } else if is_source_known_game(source) {
        RestorePolicy::ReplaceWholeGame
    } else {
        RestorePolicy::ReplaceVersionKeepReplaced
    };

    // Restoring ANY snapshot (normal version, Before restore, or an earlier
    // From before this Windows) does NOT contain the newest live backup, so it
    // NEVER removes the folder from this PC's old-backups protection list.
    if let Ok(entries) = std::fs::read_dir(snapshot_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().map(|e| e == "zst").unwrap_or(false) {
                return restore_payload_safe(
                    source,
                    RestorePayload::Archive(&path),
                    policy,
                    Some(snapshot_dir),
                );
            }
        }
    }
    restore_payload_safe(
        source,
        RestorePayload::RawDir(snapshot_dir),
        policy,
        Some(snapshot_dir),
    )
}

#[cfg(test)]
pub fn restore_snapshot(snapshot_dir: &Path, source: &str) -> (bool, String) {
    let d = restore_snapshot_detailed(snapshot_dir, source);
    (d.ok, d.message)
}

/// List files inside a .tar.zst archive (without extracting)

// ==================== SCHEDULED TASK ====================

/// Register (or update) the Windows Scheduled Task.
/// Uses CANONICAL HOME from registry — never current_exe().
/// This prevents stray copies from retargeting the task.

/// Delete old VBS-based scheduled tasks from the PowerShell version.

/// Delete old VBS-based scheduled tasks from the PowerShell version.
/// Prevents "cannot find sync-runner.vbs" errors for users upgrading from old version.
/// Scans every launch on background thread. Catches old VBS tasks from any previous version.
/// H-1: exact ISO-8601 duration (pure — unit-tested). Time designator T is
/// REQUIRED before any H/M component; without it P30M means 30 MONTHS and
/// schtasks rejects the XML silently. Days precede T: P1DT2H30M.
pub fn interval_xml(minutes: i64) -> String {
    let m = minutes.max(1) as u64;
    let (d, h, min) = (m / 1440, (m % 1440) / 60, m % 60);
    let mut s = String::from("P");
    if d > 0 { s.push_str(&format!("{}D", d)); }
    let has_time = h > 0 || min > 0 || d == 0; // exact-days edge: P1D stays P1D
    if has_time {
        s.push('T');
        if h > 0 { s.push_str(&format!("{}H", h)); }
        if min > 0 { s.push_str(&format!("{}M", min)); }
        if h == 0 && min == 0 { s.push_str("0M"); } // d==0 && m<60 && h==0 && min==0 can't happen (m>=1), but P<1H alone is never emitted
    }
    s
}

#[cfg(test)]
thread_local! {
    static TEST_TASK_REGISTER_RESULT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub fn set_test_task_register_result(val: Option<bool>) {
    TEST_TASK_REGISTER_RESULT.with(|c| c.set(val));
}

/// Register the scheduled task pointing at `<home>\LRGEXRestore.exe`,
/// verifying afterwards that the task really exists.
pub fn register_sync_task_for_home(home: &Path, interval_minutes: i32) -> bool {
    #[cfg(debug_assertions)]
    if let Some(mut st) = config::test_os_seam::load() {
        if st.fail_schedule {
            // Simulate a half-finished task update so tests prove the failed step itself is undone.
            st.task_registered = true;
            st.task_exe = Some(home.join("LRGEXRestore.exe").to_string_lossy().to_string());
            st.task_interval = None;
            let _ = config::test_os_seam::save(&st);
            return false;
        }
        st.task_registered = true;
        st.task_exe = Some(home.join("LRGEXRestore.exe").to_string_lossy().to_string());
        st.task_interval = Some(interval_minutes);
        return config::test_os_seam::save(&st).is_ok() && crate::health::task_exists();
    }
    #[cfg(test)]
    {
        if let Some(res) = TEST_TASK_REGISTER_RESULT.with(|c| c.get()) {
            return res;
        }
        if config::has_test_home_override() {
            return true;
        }
    }
    // In debug builds (isolated CLI tests with `LRGEX_RESTORE_HOME` set), never
    // touch the host PC's real Windows Task Scheduler entry.
    #[cfg(debug_assertions)]
    {
        if std::env::var_os("LRGEX_RESTORE_HOME").is_some() {
            return !matches!(
                std::env::var("LRGEX_TEST_TASK_REGISTER").as_deref(),
                Ok("fail")
            );
        }
    }
    let exe = home.join("LRGEXRestore.exe");
    let exe_str = exe.to_string_lossy();

    // XML task definition — uses StartWhenAvailable=true so missed runs
    // (PC off/asleep) are caught up on wake. This is the ROOT FIX for
    // stale backups on machines that sleep at the scheduled time.
    let interval_xml = interval_xml(interval_minutes as i64);

    // Escape XML special chars in the exe path.
    let exe_escaped = exe_str
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");

    let xml = format!(
        r#"<?xml version="1.0"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>LRGEX Restore automatic backup sync</Description>
  </RegistrationInfo>
  <Triggers>
    <TimeTrigger>
      <Repetition>
        <Interval>{interval}</Interval>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
      <StartBoundary>2026-01-01T00:00:00</StartBoundary>
      <Enabled>true</Enabled>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT2H</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>-sync</Arguments>
    </Exec>
  </Actions>
</Task>"#,
        interval = interval_xml,
        exe = exe_escaped
    );

    let xml_path = std::env::temp_dir().join("lrgex-task.xml");
    if std::fs::write(&xml_path, &xml).is_err() {
        return false;
    }

    let result = match Command::new("schtasks.exe")
        .args([
            "/Create",
            "/XML", &xml_path.to_string_lossy(),
            "/TN", "LRGEX-Restore-Rust",
            "/F",
        ])
        .creation_flags(0x08000000u32)
        .output()
    {
        Ok(out) => out.status.success(),
        Err(_) => false,
    };
    let _ = std::fs::remove_file(&xml_path);
    result && crate::health::task_exists()
}

pub fn register_sync_task(interval_minutes: i32) -> bool {
    #[cfg(test)]
    if config::test_os_seam::active_path().is_none() {
        if let Some(res) = TEST_TASK_REGISTER_RESULT.with(|c| c.get()) {
            return res;
        }
        if config::has_test_home_override() {
            return true;
        }
    }
    #[cfg(debug_assertions)]
    if config::test_os_seam::active_path().is_none()
        && std::env::var_os("LRGEX_RESTORE_HOME").is_some()
    {
        return !matches!(
            std::env::var("LRGEX_TEST_TASK_REGISTER").as_deref(),
            Ok("fail")
        );
    }
    let home = match config::canonical_home() {
        Some(h) => h,
        None => return false,
    };
    register_sync_task_for_home(&home, interval_minutes)
}

/// Remove the scheduled task (used when switching homes with `--no-schedule`
/// or rolling back a partially completed `init`).
pub fn unregister_sync_task() -> bool {
    #[cfg(debug_assertions)]
    if let Some(mut st) = config::test_os_seam::load() {
        if st.fail_schedule {
            // Simulate a half-finished removal so tests prove the failed step itself is undone.
            st.task_interval = None;
            let _ = config::test_os_seam::save(&st);
            return false;
        }
        st.task_registered = false;
        st.task_exe = None;
        st.task_interval = None;
        return config::test_os_seam::save(&st).is_ok();
    }
    match Command::new("schtasks.exe")
        .args(["/Delete", "/TN", "LRGEX-Restore-Rust", "/F"])
        .creation_flags(0x08000000u32)
        .output()
    {
        Ok(out) => out.status.success(),
        Err(_) => false,
    }
}
// ==================== SAVE-ID MIGRATION ====================

/// Directories that never contain game saves. Skipped during scanning to avoid
/// false positives (e.g. node_modules/es-abstract/2015/) and wasted traversal.
const SKIP_DIRS: &[&str] = &[
    "node_modules", ".git", "target", "build", "__pycache__",
    ".venv", "venv", "dist", ".cache", ".npm", ".cargo",
    "dependencies", "packages", "system32", "winsxs",
];

/// Prefix for temporary save-ID migration staging folders created next to a
/// target numeric ID folder. Skipped by backups and game scanning, and cleaned
/// up automatically on the next run if a previous process was killed mid-copy.
const MIGRATE_STAGE_PREFIX: &str = ".lrgex_mig_";
const MAX_MIGRATE_DEPTH: usize = 64;

fn is_migrate_stage_name(name: &str) -> bool {
    name.to_lowercase().starts_with(MIGRATE_STAGE_PREFIX)
}

/// Remove a leftover `.lrgex_mig_<pid>_<seq>` folder left by a dead run.
fn cleanup_dead_stage_dir(path: &Path, name: &str) {
    let lower = name.to_lowercase();
    let Some(rest) = lower.strip_prefix(MIGRATE_STAGE_PREFIX) else {
        return;
    };
    let Some(pid_str) = rest.split('_').next() else {
        return;
    };
    let Ok(pid) = pid_str.parse::<u32>() else {
        return;
    };
    // We hold the global pair lock here, so no migration is active in our own PID
    // (before try_migrate creates a new stage dir) or in any dead PID.
    if pid == std::process::id() || !crate::synclog::is_pid_alive(pid) {
        if let Err(e) = remove_dir_all_writable(path) {
            crate::synclog::write(&format!(
                "  [MIGRATE-WARN] could not remove leftover staging folder '{}': {}",
                path.display(),
                e
            ));
        }
    }
}

/// Returns true if a directory name should be skipped during scanning.
fn should_skip(name: &str) -> bool {
    if is_migrate_stage_name(name) {
        return true;
    }
    let lower = name.to_lowercase();
    SKIP_DIRS.iter().any(|s| *s == lower)
}

/// Public wrapper for other modules (gamescan discovery).
pub fn should_skip_pub(name: &str) -> bool {
    should_skip(name)
}

/// The marker as 1.7.5 wrote it. Today `restored_ids::remember` writes it.
#[cfg(test)]
pub fn set_migration_pending() {
    let _ = std::fs::write(restored_ids::marker_file(), "");
}

pub fn clear_migration_pending() {
    let _ = std::fs::remove_file(restored_ids::marker_file());
}

/// Marker file: set after restore so syncs know to check for new game ID folders.
/// Auto-expires after 7 days. Cleared when every restored game is done.
pub fn migration_pending() -> bool {
    let marker = restored_ids::marker_file();
    if !marker.exists() { return false; }
    if let Ok(meta) = std::fs::metadata(&marker) {
        if let Ok(mtime) = meta.modified() {
            if mtime.elapsed().unwrap_or_default().as_secs() < 7 * 86400 {
                return true;
            }
        }
    }
    let _ = std::fs::remove_file(&marker); // Expired — clean up
    false
}

/// Cheap check (file existence only) for the health timer.
/// Avoids spawning a thread every 30s when no restore has happened.
pub fn migration_marker_exists() -> bool {
    restored_ids::marker_file().exists()
}

/// Shallow-ish check: does this folder contain game saves at any reasonable depth?
/// Recurses up to 4 levels into non-numeric subdirs, stops at first match.
/// Used for the UI lamp indicator. Diagnostic: if lamp is off but saves exist,
/// the detection patterns need updating.
pub fn is_game_folder(path: &str) -> bool {
    let mut visited = 0usize;
    check_game_at_depth(std::path::Path::new(path), 0, &mut visited)
}

fn check_game_at_depth(dir: &Path, depth: usize, visited: &mut usize) -> bool {
    if depth > 4 { return false; }
    // Cap: bail after 300 dirs visited. Real game saves are found within
    // the first few dozen dirs. This bounds the worst case for large trees.
    if *visited > 300 { return false; }
    *visited += 1;

    let save_dirs = ["savedata", "save", "saves", "SaveGames", "SaveData",
                     "remote", "profiles", "slot", "slots",
                     "saved games", "savegame", "saved"];

    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut numeric_dirs: Vec<std::path::PathBuf> = Vec::new();
        let mut other_dirs: Vec<std::path::PathBuf> = Vec::new();

        for entry in entries.flatten() {
            if !entry.path().is_dir() { continue; }
            let name = entry.file_name().to_string_lossy().to_string();
            // Skip known non-game directories (node_modules, .git, target, etc.)
            if should_skip(&name) { continue; }
            if name.chars().all(|c| c.is_ascii_digit()) {
                numeric_dirs.push(entry.path());
            } else {
                other_dirs.push(entry.path());
            }
        }

        // Check if any numeric dir has a recognized save subdir with files
        for nd in &numeric_dirs {
            for sd in &save_dirs {
                let p = nd.join(sd);
                if p.is_dir() {
                    if let Ok(files) = std::fs::read_dir(&p) {
                        if files.flatten().next().is_some() { return true; }
                    }
                }
            }
            // Also check depth 2: numeric/<appID>/remote (Steam pattern)
            if let Ok(sub) = std::fs::read_dir(nd) {
                for s in sub.flatten() {
                    if s.path().is_dir() {
                        let remote = s.path().join("remote");
                        if remote.is_dir() {
                            if let Ok(files) = std::fs::read_dir(&remote) {
                                if files.flatten().next().is_some() { return true; }
                            }
                        }
                    }
                }
            }
        }

        // Recurse into non-numeric subdirs (stop at first match)
        for od in &other_dirs {
            if check_game_at_depth(od, depth + 1, visited) { return true; }
        }
    }
    false
}

/// Result of one save-ID migration check or copy attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationOutcome {
    /// Complete copy from an old numeric ID folder to a fresh numeric ID folder.
    /// `message` keeps the exact 1.7.5 display format: `<parent>: <src> → <tgt>`.
    Moved {
        target_path: PathBuf,
        message: String,
    },
    /// Ambiguous numeric folders — migration refused conservatively.
    Refused {
        message: String,
    },
    /// Copying failed; anything created by this run in `target_path` was removed.
    Failed {
        target_path: PathBuf,
        parent_name: String,
        source_id: String,
        target_id: String,
        reason: String,
    },
}

impl MigrationOutcome {
    /// Display text for a completed migration (used by the GUI health bar).
    /// Returns `None` for refused or failed outcomes so a failure is never
    /// shown in the window as a finished move.
    pub fn moved_message(&self) -> Option<&str> {
        match self {
            MigrationOutcome::Moved { message, .. } => Some(message.as_str()),
            MigrationOutcome::Refused { .. } | MigrationOutcome::Failed { .. } => None,
        }
    }

    /// The folder with the ID folders, when the save was moved.
    fn moved_parent(&self) -> Option<&Path> {
        match self {
            MigrationOutcome::Moved { target_path, .. } => target_path.parent(),
            _ => None,
        }
    }

    fn failed_parent(&self) -> Option<&Path> {
        match self {
            MigrationOutcome::Failed { target_path, .. } => target_path.parent(),
            _ => None,
        }
    }
}

/// Deduplicates repeated identical migration failures across timer retries so
/// the 30-second GUI timer never floods `sync.log` while a file stays locked.
static LAST_MIGRATION_FAILURES: std::sync::Mutex<Option<std::collections::HashMap<String, String>>> =
    std::sync::Mutex::new(None);

fn migration_failure_key(target_path: &Path) -> String {
    target_path.to_string_lossy().to_lowercase()
}

fn log_migration_outcomes(outcomes: &[MigrationOutcome]) {
    let mut guard = LAST_MIGRATION_FAILURES
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(std::collections::HashMap::new);

    for outcome in outcomes {
        match outcome {
            MigrationOutcome::Moved { target_path, message } => {
                map.remove(&migration_failure_key(target_path));
                crate::synclog::write(&format!("  [MIGRATE] {}", message));
            }
            MigrationOutcome::Refused { message } => {
                // Once, not every 30 seconds
                if map.insert(message.clone(), message.clone()).is_none() {
                    crate::synclog::write(&format!("  [MIGRATE] {}", message));
                }
            }
            MigrationOutcome::Failed {
                target_path,
                parent_name,
                source_id,
                target_id,
                reason,
            } => {
                let key = migration_failure_key(target_path);
                if map.get(&key).map(|prev| prev.as_str()) == Some(reason.as_str()) {
                    continue;
                }
                map.insert(key, reason.clone());
                crate::synclog::write(&format!(
                    "  [MIGRATE-FAIL] {}: {} → {} - {}",
                    parent_name, source_id, target_id, reason
                ));
            }
        }
    }
}

pub fn migrate_save_ids(folder: &Path) -> Vec<MigrationOutcome> {
    // Hold the global cross-process pair lock across classify + copy so the GUI
    // and scheduled sync can never move into the same folder at once.
    let _pair_lock = match acquire_pair_lock(0) {
        Some(lock) => lock,
        None => return vec![],
    };
    let folder_str = folder.to_string_lossy();
    if let Some(pm) = config::pending_move_for_source(&folder_str) {
        let leaf = folder
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        crate::synclog::write(&format!(
            "  [SKIP] {}  -  waiting for locked backup move ({} -> {}), skipping save-ID merge",
            leaf, pm.old_key, pm.new_key
        ));
        return vec![];
    }
    let mut migrations = Vec::new();
    let restored = restored_ids::load();
    scan_for_id_folders(folder, restored.as_deref(), &mut migrations);
    log_migration_outcomes(&migrations);
    let failed: Vec<&Path> = migrations.iter().filter_map(MigrationOutcome::failed_parent).collect();
    for parent in migrations.iter().filter_map(MigrationOutcome::moved_parent) {
        if !failed.contains(&parent) {
            restored_ids::mark_moved(parent);
        }
    }
    migrations
}

/// Lightweight check for GUI startup: only runs if marker exists.
/// Returns typed migration outcomes (empty = nothing to do, busy, or no marker).
/// Holds the global pair lock for the whole check (re-entrant with `migrate_save_ids`
/// on the same thread) so GUI and scheduled sync never race.
pub fn run_migration_check() -> Vec<MigrationOutcome> {
    let _pair_lock = match acquire_pair_lock(0) {
        Some(lock) => lock,
        None => return vec![],
    };
    if !migration_pending() { return vec![]; }
    let cfg = config::load_config();
    if cfg.unread {
        return vec![];
    }
    let mut all = Vec::new();
    for j in &cfg.junctions {
        if let Some(pm) = config::pending_move_for_junction(&j.source_path, j.volume_id.as_deref()) {
            let leaf = Path::new(&j.source_path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            crate::synclog::write(&format!(
                "  [SKIP] {}  -  waiting for locked backup move ({} -> {}), skipping save-ID merge",
                leaf, pm.old_key, pm.new_key
            ));
            continue;
        }
        let mig = migrate_save_ids(Path::new(&j.source_path));
        all.extend(mig);
    }
    // Keep the marker while a restored game still waits for its new ID, or a move failed.
    // The customer starts his games one after the other, often on different days.
    let is_done = match restored_ids::load() {
        Some(restored) => restored.iter().all(|r| r.moved),
        // Marker of 1.7.5: it does not say which games were restored
        None => {
            all.iter().any(|m| m.moved_parent().is_some())
                && all.iter().all(|m| m.failed_parent().is_none())
        }
    };
    if is_done {
        clear_migration_pending();
    }
    all
}

/// Universal scan: walk the tree looking for ANY directory that has 2+ numeric
/// subdirectories. Works for users\<ID>, userdata\<ID>, <game-name>\<ID>, etc.
/// Does NOT recurse into numeric subdirs (they're leaf ID folders, not nesting levels).
/// Safety: source must have savedata\/remote\ with files, target must be empty (≤5 files).
/// `restored` is `None` for a marker of 1.7.5: then every such directory is checked.
fn scan_for_id_folders(
    dir: &Path,
    restored: Option<&[RestoredIds]>,
    migrations: &mut Vec<MigrationOutcome>,
) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut numeric_subdirs: Vec<(std::path::PathBuf, String)> = Vec::new();
        let mut other_subdirs: Vec<std::path::PathBuf> = Vec::new();

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() { continue; }
            let name = entry.file_name().to_string_lossy().to_string();

            if is_migrate_stage_name(&name) {
                cleanup_dead_stage_dir(&path, &name);
                continue;
            }

            // Skip known non-game directories (node_modules, .git, target, etc.)
            if should_skip(&name) { continue; }

            if name.chars().all(|c| c.is_ascii_digit()) {
                numeric_subdirs.push((path, name)); // Leaf ID folder — don't recurse
            } else {
                other_subdirs.push(path); // Non-numeric — safe to recurse
            }
        }

        // If this directory has 2+ numeric subdirs, check for migration
        if numeric_subdirs.len() >= 2 {
            match restored {
                None => try_migrate(dir, &numeric_subdirs, migrations),
                Some(all) => {
                    let here = all.iter().find(|r| !r.moved && restored_ids::is_same(&r.parent, dir));
                    if let Some(restored) = here {
                        move_restored(restored, &numeric_subdirs, migrations);
                    }
                }
            }
        }

        // Only recurse into non-numeric subdirs
        for path in &other_subdirs {
            scan_for_id_folders(path, restored, migrations);
        }
    }
}

/// Move the save of a restored ID into the new ID that the game created.
fn move_restored(
    restored: &RestoredIds,
    numeric: &[(PathBuf, String)],
    migrations: &mut Vec<MigrationOutcome>,
) {
    let is_new = |id: &String| !restored.ids.contains(id);
    if restored.ids.len() > 1 {
        // Whose save belongs to the new ID? Never guess between two players.
        if numeric.iter().any(|(_, id)| is_new(id)) {
            migrations.push(MigrationOutcome::Refused {
                message: format!(
                    "REFUSED — more than one ID was restored in {}: {}",
                    restored.parent.display(),
                    restored.ids.join(", ")
                ),
            });
        }
        return;
    }
    let before = migrations.len();
    try_migrate(&restored.parent, numeric, migrations);
    let is_finished = |m: &MigrationOutcome| m.moved_parent().or(m.failed_parent()).is_some();
    if migrations[before..].iter().any(is_finished) {
        return;
    }
    // `try_migrate` needs a save folder like `savedata` inside the ID. Many games save their
    // files directly in it, so here the list of known games must say that it is a player ID.
    let [a, b] = numeric else { return };
    let (old, new) = if is_new(&a.1) { (b, a) } else { (a, b) };
    if restored.is_player_id && is_new(&new.1) && !is_new(&old.1) && is_unused_id(&new.0, &old.0) {
        migrations.truncate(before);
        migrations.push(move_save(&restored.parent, old, new));
    }
}

/// The game has just created `new`: a few files at most, and none that the old ID has too.
fn is_unused_id(new: &Path, old: &Path) -> bool {
    let (new, old) = (relative_files(new), relative_files(old));
    !old.is_empty() && new.len() <= 5 && new.is_disjoint(&old)
}

/// Every file below `dir`, in small letters.
fn relative_files(dir: &Path) -> std::collections::HashSet<String> {
    fn walk(base: &Path, dir: &Path, files: &mut std::collections::HashSet<String>) {
        for path in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
            if path.is_dir() {
                walk(base, &path, files);
            } else if let Ok(relative) = path.strip_prefix(base) {
                files.insert(relative.to_string_lossy().to_lowercase());
            }
        }
    }
    let mut files = std::collections::HashSet::new();
    walk(dir, dir, &mut files);
    files
}

fn move_save(parent: &Path, old: &(PathBuf, String), new: &(PathBuf, String)) -> MigrationOutcome {
    let parent_name = parent.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    match copy_dir_merge(&old.0, &new.0) {
        Ok(()) => MigrationOutcome::Moved {
            target_path: new.0.clone(),
            message: format!("{}: {} → {}", parent_name, old.1, new.1),
        },
        Err(reason) => MigrationOutcome::Failed {
            target_path: new.0.clone(),
            parent_name,
            source_id: old.1.clone(),
            target_id: new.1.clone(),
            reason,
        },
    }
}

fn try_migrate(parent: &Path, numeric: &[(std::path::PathBuf, String)], migrations: &mut Vec<MigrationOutcome>) {
    // Classify each numeric folder
    let mut classified: Vec<(&std::path::PathBuf, &String, SaveState, usize, u64, std::time::SystemTime)> = Vec::new();

    for (id_path, id_name) in numeric {
        let (state, save_count, save_bytes, mtime) = classify_folder(id_path);
        classified.push((id_path, id_name, state, save_count, save_bytes, mtime));
    }

    // Three-state: if ANY folder is Unknown → refuse migration entirely
    let unknown_names: Vec<&str> = classified.iter()
        .filter(|(_, _, s, _, _, _)| *s == SaveState::Unknown)
        .map(|(_, name, _, _, _, _)| name.as_str())
        .collect();
    if !unknown_names.is_empty() {
        migrations.push(MigrationOutcome::Refused {
            message: format!("REFUSED — ambiguous folder(s): {}", unknown_names.join(", ")),
        });
        return;
    }

    let sources: Vec<_> = classified.iter().filter(|(_, _, s, _, _, _)| *s == SaveState::HasSaveData).collect();
    let targets: Vec<_> = classified.iter().filter(|(_, _, s, _, _, _)| *s == SaveState::FreshInstall).collect();

    if sources.is_empty() || targets.is_empty() { return; }

    // Rank sources: save_count DESC → save_bytes DESC → mtime DESC → name ASC
    let source = sources.iter().max_by(|a, b| {
        a.3.cmp(&b.3)              // save_count: more = better
            .then_with(|| a.4.cmp(&b.4))  // save_bytes: more = better
            .then_with(|| a.5.cmp(&b.5))  // mtime: newer = better
    }).unwrap();

    let old = (source.0.clone(), source.1.clone());
    for (target, id, _, _, _, _) in &targets {
        migrations.push(move_save(parent, &old, &((*target).clone(), (*id).clone())));
    }
}

/// Three-state classification: HasSaveData / FreshInstall / Unknown.
/// If ANY folder in a group is Unknown → refuse migration entirely (conservative).
#[derive(Clone, Copy, PartialEq)]
enum SaveState {
    HasSaveData,
    FreshInstall,
    Unknown,
}

/// Score a folder for save data presence. Returns (state, save_file_count, save_bytes, mtime).
/// Score >= 100 = HasSaveData, score == 0 = FreshInstall, 0 < score < 100 = Unknown.
fn classify_folder(dir: &Path) -> (SaveState, usize, u64, std::time::SystemTime) {
    let mut score = 0i32;

    // STRONG signal (+100): recognized save directory with files
    let save_dirs = ["savedata", "save", "saves", "SaveGames", "SaveData",
                     "remote", "profiles", "slot", "slots",
                     "saved games", "savegame", "saved"];
    for sd in &save_dirs {
        let p = dir.join(sd);
        if p.is_dir() && dir_has_files_recursive(&p) {
            score += 100;
            break;
        }
    }

    // STRONG signal (+100): userdata/<userID>/<appID>/remote pattern (depth 2)
    if score < 100 {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    let remote = entry.path().join("remote");
                    if remote.is_dir() && dir_has_files_recursive(&remote) {
                        score += 100;
                        break;
                    }
                }
            }
        }
    }

    // MEDIUM signal (+50): specific save filenames anywhere in tree
    // (SAVEFILE*, autosave*, checkpoint* — these are strong save names)
    if score < 100 && has_specific_save_names(dir) {
        score += 50;
    }

    // WEAK signal (+30): save extensions (*.sav, *.save, *.slot)
    if score < 100 && has_save_extensions(dir) {
        score += 30;
    }

    // WEAK signal (+20): 6+ files with no recognized patterns (might be unrecognized format)
    if score == 0 {
        let (total_files, _) = count_files_recursive(dir);
        if total_files >= 6 {
            score += 20;
        }
    }

    let state = if score >= 100 {
        SaveState::HasSaveData
    } else if score == 0 {
        SaveState::FreshInstall
    } else {
        SaveState::Unknown
    };

    let (save_count, save_bytes, mtime) = compute_save_stats(dir);
    (state, save_count, save_bytes, mtime)
}

/// Check for specific save filenames (SAVEFILE*, autosave*, checkpoint*).
fn has_specific_save_names(dir: &Path) -> bool {
    fn check(d: &Path) -> bool {
        if let Ok(entries) = std::fs::read_dir(d) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if check(&path) { return true; }
                } else {
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if name.starts_with("savefile")
                        || name.starts_with("autosave")
                        || name.starts_with("checkpoint") {
                        return true;
                    }
                }
            }
        }
        false
    }
    check(dir)
}

/// Check for save extensions (*.sav, *.save, *.slot).
fn has_save_extensions(dir: &Path) -> bool {
    fn check(d: &Path) -> bool {
        if let Ok(entries) = std::fs::read_dir(d) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if check(&path) { return true; }
                } else {
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if name.ends_with(".sav")
                        || name.ends_with(".save")
                        || name.ends_with(".slot") {
                        return true;
                    }
                }
            }
        }
        false
    }
    check(dir)
}

/// Compute total file count, total bytes, and newest mtime for ranking.
fn compute_save_stats(dir: &Path) -> (usize, u64, std::time::SystemTime) {
    let mut count = 0usize;
    let mut bytes = 0u64;
    let mut newest = std::time::UNIX_EPOCH;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let (c, b, m) = compute_save_stats(&path);
                count += c;
                bytes += b;
                if m > newest { newest = m; }
            } else {
                count += 1;
                if let Ok(meta) = entry.metadata() {
                    bytes += meta.len();
                    if let Ok(m) = meta.modified() {
                        if m > newest { newest = m; }
                    }
                }
            }
        }
    }
    (count, bytes, newest)
}

fn dir_has_files_recursive(dir: &Path) -> bool {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if dir_has_files_recursive(&path) { return true; }
            } else {
                return true; // Found at least one file
            }
        }
    }
    false
}

fn count_files_recursive(dir: &Path) -> (usize, std::time::SystemTime) {
    let mut count = 0usize;
    let mut newest = std::time::UNIX_EPOCH;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let (sub_count, sub_mtime) = count_files_recursive(&path);
                count += sub_count;
                if sub_mtime > newest { newest = sub_mtime; }
            } else {
                count += 1;
                if let Ok(m) = entry.metadata().and_then(|m| m.modified()) {
                    if m > newest { newest = m; }
                }
            }
        }
    }
    (count, newest)
}

enum RenameNoReplace {
    Renamed,
    AlreadyExists,
}

/// Atomically rename `from` to `to` without replacing an existing file.
fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<RenameNoReplace> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    let from_w: Vec<u16> = from.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let to_w: Vec<u16> = to.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let ok = unsafe { MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), 0) };
    if ok != 0 {
        return Ok(RenameNoReplace::Renamed);
    }
    let err = std::io::Error::last_os_error();
    if matches!(
        err.raw_os_error(),
        Some(code) if code == ERROR_ALREADY_EXISTS as i32 || code == ERROR_FILE_EXISTS as i32
    ) {
        return Ok(RenameNoReplace::AlreadyExists);
    }
    Err(err)
}

fn remove_file_writable(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            if let Ok(mut perms) = std::fs::metadata(path).map(|m| m.permissions()) {
                if perms.readonly() {
                    perms.set_readonly(false);
                    let _ = std::fs::set_permissions(path, perms);
                    return std::fs::remove_file(path);
                }
            }
            Err(e)
        }
        Err(e) => Err(e),
    }
}

fn clear_readonly_recursive(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if let Ok(meta) = std::fs::symlink_metadata(&p) {
                if meta.permissions().readonly() {
                    let mut perms = meta.permissions();
                    perms.set_readonly(false);
                    let _ = std::fs::set_permissions(&p, perms);
                }
                if meta.is_dir() && !meta.file_type().is_symlink() {
                    clear_readonly_recursive(&p);
                }
            }
        }
    }
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
        if meta.permissions().readonly() {
            let mut perms = meta.permissions();
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(dir, perms);
        }
    }
}

fn remove_dir_all_writable(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            clear_readonly_recursive(dir);
            std::fs::remove_dir_all(dir)
        }
        Err(e) => Err(e),
    }
}

/// Tracks only the files and directories placed into `target` by a single
/// `copy_dir_merge` run so any Phase 2 failure rolls back only our work and
/// logs any rollback error instead of ignoring it.
struct MergeRollback {
    created_files: Vec<PathBuf>,
    created_dirs: Vec<PathBuf>,
}

impl MergeRollback {
    fn new() -> Self {
        Self {
            created_files: Vec::new(),
            created_dirs: Vec::new(),
        }
    }

    fn record_subtree(&mut self, dir: &Path) {
        self.created_dirs.push(dir.to_path_buf());
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    self.record_subtree(&p);
                } else {
                    self.created_files.push(p);
                }
            }
        }
    }

    fn rollback(&self) {
        for f in self.created_files.iter().rev() {
            if let Err(e) = remove_file_writable(f) {
                crate::synclog::write(&format!(
                    "  [MIGRATE-WARN] rollback could not remove file '{}': {}",
                    f.display(),
                    e
                ));
            }
        }
        // Only remove empty directories we created (deepest-first); never remove_dir_all,
        // so any file created by the game or customer can never be deleted.
        for d in self.created_dirs.iter().rev() {
            if let Err(e) = std::fs::remove_dir(d) {
                crate::synclog::write(&format!(
                    "  [MIGRATE-WARN] rollback could not remove folder '{}': {}",
                    d.display(),
                    e
                ));
            }
        }
    }
}

fn copy_dir_merge(source: &Path, target: &Path) -> Result<(), String> {
    copy_dir_merge_impl(source, target, None)
}

fn copy_dir_merge_impl(
    source: &Path,
    target: &Path,
    after_stage_hook: Option<&dyn Fn(&Path) -> Result<(), String>>,
) -> Result<(), String> {
    let parent = target.parent().ok_or_else(|| {
        format!("target '{}' has no parent directory", target.display())
    })?;
    static MIGRATE_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = MIGRATE_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_dir = parent.join(format!(
        "{}{}_{}",
        MIGRATE_STAGE_PREFIX,
        std::process::id(),
        seq
    ));

    // Keep temp names out of failure reasons so repeated identical failures deduplicate cleanly.
    std::fs::create_dir(&stage_dir).map_err(|e| {
        format!(
            "could not create staging folder in '{}': {}",
            parent.display(),
            e
        )
    })?;

    // Phase 1: copy everything into the staging folder via std::fs::copy (keeps file
    // attributes as in 1.7.5). `target` is untouched while copying, so a kill during
    // copy leaves `target` unchanged.
    if let Err(err) = copy_tree_to_stage(source, target, &stage_dir, 0) {
        if let Err(re) = remove_dir_all_writable(&stage_dir) {
            crate::synclog::write(&format!(
                "  [MIGRATE-WARN] could not remove staging folder '{}': {}",
                stage_dir.display(),
                re
            ));
        }
        return Err(err);
    }

    if let Some(hook) = after_stage_hook {
        if let Err(err) = hook(&stage_dir) {
            if let Err(re) = remove_dir_all_writable(&stage_dir) {
                crate::synclog::write(&format!(
                    "  [MIGRATE-WARN] could not remove staging folder '{}': {}",
                    stage_dir.display(),
                    re
                ));
            }
            return Err(err);
        }
    }

    // Phase 2: rename staged folders/files into `target` without ever overwriting.
    let mut rollback = MergeRollback::new();
    let res = move_stage_into_target(&stage_dir, target, &mut rollback);
    if res.is_err() {
        rollback.rollback();
    }
    if let Err(re) = remove_dir_all_writable(&stage_dir) {
        crate::synclog::write(&format!(
            "  [MIGRATE-WARN] could not remove staging folder '{}': {}",
            stage_dir.display(),
            re
        ));
    }
    res
}

fn copy_tree_to_stage(
    source: &Path,
    target: &Path,
    stage: &Path,
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_MIGRATE_DEPTH {
        return Err(format!("folder nesting too deep at '{}'", source.display()));
    }
    let entries = std::fs::read_dir(source).map_err(|e| {
        format!("could not read source folder '{}': {}", source.display(), e)
    })?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| {
            format!("could not read entry in '{}': {}", source.display(), e)
        })?;
        let src_path = entry.path();
        let name = entry.file_name();
        let tgt_path = target.join(&name);
        let stage_path = stage.join(&name);

        // Follow symlinks/junctions via std::fs::metadata, matching 1.7.5's is_dir() behavior.
        let src_meta = std::fs::metadata(&src_path).map_err(|e| {
            format!("could not inspect '{}': {}", src_path.display(), e)
        })?;

        if src_meta.is_dir() {
            let exists = tgt_path.try_exists().map_err(|e| {
                format!("could not check target folder '{}': {}", tgt_path.display(), e)
            })?;
            if exists {
                let tgt_meta = std::fs::metadata(&tgt_path).map_err(|e| {
                    format!("could not inspect target '{}': {}", tgt_path.display(), e)
                })?;
                if !tgt_meta.is_dir() {
                    return Err(format!(
                        "cannot create folder '{}': a file with that name already exists",
                        tgt_path.display()
                    ));
                }
            }
            std::fs::create_dir(&stage_path).map_err(|e| {
                format!("could not create folder '{}': {}", tgt_path.display(), e)
            })?;
            copy_tree_to_stage(&src_path, &tgt_path, &stage_path, depth + 1)?;
        } else {
            // Never overwrite — preserves game's fresh screeninfo.cfg etc.
            let exists = tgt_path.try_exists().map_err(|e| {
                format!("could not check target '{}': {}", tgt_path.display(), e)
            })?;
            if exists {
                continue;
            }
            std::fs::copy(&src_path, &stage_path).map_err(|e| {
                format!("could not copy '{}': {}", src_path.display(), e)
            })?;
        }
    }
    Ok(())
}

fn move_stage_into_target(
    stage: &Path,
    target: &Path,
    rollback: &mut MergeRollback,
) -> Result<(), String> {
    let entries = std::fs::read_dir(stage).map_err(|e| {
        format!("could not read staged entries for '{}': {}", target.display(), e)
    })?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| {
            format!("could not read staged entry for '{}': {}", target.display(), e)
        })?;
        let stage_path = entry.path();
        let name = entry.file_name();
        let tgt_path = target.join(&name);

        let is_dir = entry
            .file_type()
            .map_err(|e| format!("could not inspect staged entry for '{}': {}", tgt_path.display(), e))?
            .is_dir();

        if is_dir {
            let exists = tgt_path.try_exists().map_err(|e| {
                format!("could not check target folder '{}': {}", tgt_path.display(), e)
            })?;
            if !exists {
                match rename_no_replace(&stage_path, &tgt_path) {
                    Ok(RenameNoReplace::Renamed) => {
                        rollback.record_subtree(&tgt_path);
                        continue;
                    }
                    Ok(RenameNoReplace::AlreadyExists) => {
                        // Created concurrently by the game — fall through and merge into it.
                    }
                    Err(e) => {
                        return Err(format!(
                            "could not place folder '{}': {}",
                            tgt_path.display(),
                            e
                        ));
                    }
                }
            }
            let tgt_meta = std::fs::metadata(&tgt_path).map_err(|e| {
                format!("could not inspect target '{}': {}", tgt_path.display(), e)
            })?;
            if !tgt_meta.is_dir() {
                return Err(format!(
                    "cannot create folder '{}': a file with that name already exists",
                    tgt_path.display()
                ));
            }
            move_stage_into_target(&stage_path, &tgt_path, rollback)?;
        } else {
            match rename_no_replace(&stage_path, &tgt_path) {
                Ok(RenameNoReplace::Renamed) => rollback.created_files.push(tgt_path),
                Ok(RenameNoReplace::AlreadyExists) => {
                    // Existing file in target — preserve it untouched.
                }
                Err(e) => {
                    return Err(format!(
                        "could not place '{}': {}",
                        tgt_path.display(),
                        e
                    ));
                }
            }
        }
    }
    Ok(())
}

