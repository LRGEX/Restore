//! Integration tests for Step 5a CLI change commands running the real
//! `LRGEXRestore.exe` binary with piped stdio against isolated temporary homes
//! (never touching the host PC's real home, registry, or Windows Task Scheduler).

#![cfg(windows)]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_LRGEXRestore");
const NOT_INIT_MSG: &str = "Run 'lr init <backup-folder>' or open LRGEX Restore.";

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
/// Coordinates tests that intentionally hold the global Windows `LRGEXRestoreSyncLock`
/// mutex (`write()`) against normal tests in this binary (`read()`), preventing
/// cross-test lock timeouts under parallel test execution.
static GLOBAL_LOCK_COORD: std::sync::RwLock<()> = std::sync::RwLock::new(());

struct TempCliEnv {
    root: PathBuf,
    home: PathBuf,
    sources: PathBuf,
    fake_profile: PathBuf,
}

impl TempCliEnv {
    fn new(tag: &str, init_home: bool) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "lrgex_cli5a_{}_{}_{}",
            tag,
            std::process::id(),
            seq
        ));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let sources = root.join("sources");
        let fake_profile = root.join("profile");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&sources).unwrap();
        std::fs::create_dir_all(&fake_profile).unwrap();
        if init_home {
            let lrgex = home.join(".lrgex");
            std::fs::create_dir_all(&lrgex).unwrap();
            std::fs::write(lrgex.join("home"), "").unwrap();
        }
        Self {
            root,
            home,
            sources,
            fake_profile,
        }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        c.args(args)
            .env("LRGEX_RESTORE_HOME", &self.home)
            .env("LRGEX_TEST_SCAN_PROFILE", &self.fake_profile)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().expect("spawn LRGEXRestore.exe")
    }

    fn run_with_env(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let mut c = self.cmd(args);
        for (k, v) in extra_env {
            c.env(k, v);
        }
        c.output().expect("spawn LRGEXRestore.exe")
    }

    fn write_config(&self, value: &Value) {
        let path = self.home.join(".lrgex").join("junction-config.json");
        std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
    }

    fn read_config_raw(&self) -> String {
        let path = self.home.join(".lrgex").join("junction-config.json");
        std::fs::read_to_string(path).unwrap()
    }
}

impl Drop for TempCliEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn stdout_utf8(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).expect("stdout must be valid UTF-8")
}

fn stderr_utf8(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).expect("stderr must be valid UTF-8")
}

fn parse_single_json(out: &Output) -> Value {
    let text = stdout_utf8(out);
    serde_json::from_str::<Value>(&text)
        .unwrap_or_else(|e| panic!("stdout was not one valid JSON value ({}):\n{}", e, text))
}

fn fnv1a_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.to_lowercase().bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:08x}", (h & 0xFFFF_FFFF) as u32)
}

fn win32_long_path(p: &Path) -> String {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 4096];
    let len = unsafe { GetLongPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if len > 0 && (len as usize) < buf.len() {
        std::ffi::OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .to_string()
    } else {
        p.to_string_lossy().to_string()
    }
}

fn win32_volume_guid(drive_root: &str) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
    let wide: Vec<u16> = std::ffi::OsStr::new(drive_root)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut buf = [0u16; 128];
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32)
    };
    if ok == 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    let start = s.find('{')?;
    let end = s.find('}')?;
    Some(s[start..=end].to_string())
}

/// Hold the cross-process Windows mutex `LRGEXRestoreSyncLock` on a background
/// thread until the returned sender is dropped.
fn hold_global_pair_lock() -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_ABANDONED_0, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        CreateMutexW, ReleaseMutex, WaitForSingleObject,
    };

    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let name: Vec<u16> = std::ffi::OsStr::new("LRGEXRestoreSyncLock")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            assert!(!h.is_null(), "CreateMutexW failed");
            let r = WaitForSingleObject(h, 30_000);
            assert!(
                r == WAIT_OBJECT_0 || r == WAIT_ABANDONED_0,
                "WaitForSingleObject failed: {}",
                r
            );
            let _ = locked_tx.send(());
            let _ = release_rx.recv();
            ReleaseMutex(h);
            CloseHandle(h);
        }
    });
    locked_rx.recv().expect("wait for pair lock");
    (release_tx, handle)
}

#[test]
fn test_every_change_command_ok_text_and_json_plus_arabic_and_spaces() {
    let _shared = GLOBAL_LOCK_COORD.read().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("all_ok", true);

    let folder_a = env.sources.join("My Saves Folder");
    let folder_b = env.sources.join("ملفات الحفظ 2026");
    let folder_b_moved = env.sources.join("ملفات منقولة 2026");
    std::fs::create_dir_all(&folder_a).unwrap();
    std::fs::create_dir_all(&folder_b).unwrap();
    std::fs::create_dir_all(&folder_b_moved).unwrap();
    std::fs::write(folder_a.join("slot1.sav"), b"save-data-a").unwrap();
    std::fs::write(folder_b.join("ملف.sav"), "بيانات الحفظ".as_bytes()).unwrap();

    let a_str = folder_a.to_string_lossy().to_string();
    let b_str = folder_b.to_string_lossy().to_string();
    let b_moved_str = folder_b_moved.to_string_lossy().to_string();

    // 1. add (text, with initial sync)
    let out = env.run(&["add", &a_str, "--quiet"]);
    assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
    assert!(stdout_utf8(&out).contains("Added and backed up"));
    assert!(stdout_utf8(&out).contains("My Saves Folder"));

    // 2. add (JSON, Arabic + spaces, --no-sync --no-ar)
    let out = env.run(&["add", &b_str, "--no-sync", "--no-ar", "--json"]);
    assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
    assert_eq!(stderr_utf8(&out), "");
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 0);
    assert_eq!(j["name"], "ملفات الحفظ 2026");
    assert_eq!(j["auto_restore"], false);
    assert_eq!(j["synced"], false);
    assert!(j["sync_ok"].is_null(), "add --no-sync JSON must set sync_ok to null: {}", j);
    assert_eq!(j["already_tracked"], false);

    // 3. sync all (text) — also backs up folder_b, and runs even if last-sync marker is fresh
    let out = env.run(&["sync", "--quiet"]);
    assert_eq!(out.status.code(), Some(0), "out={}\nerr={}", stdout_utf8(&out), stderr_utf8(&out));
    assert!(stdout_utf8(&out).contains("My Saves Folder"));
    assert!(stdout_utf8(&out).contains("ملفات الحفظ 2026"));

    // 4. sync single target --force (JSON) immediately after recent sync (Point 4: always runs!)
    let out = env.run(&["sync", "ملفات الحفظ 2026", "--force", "--json"]);
    assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
    assert_eq!(stderr_utf8(&out), "");
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 0);
    assert_eq!(j["ok_count"], 1);
    assert_eq!(j["fail_count"], 0);
    assert_eq!(j["skipped_count"], 0);
    assert_eq!(j["results"][0]["name"], "ملفات الحفظ 2026");

    // 5. config set interval (text & JSON) + failed registration exits 1 and rolls back
    let out = env.run(&["config", "set", "interval", "45"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout_utf8(&out).contains("45 minute(s)"));

    let out = env.run(&["config", "set", "interval", "90", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["sync_interval_minutes"], 90);
    assert_eq!(j["task_registered"], true);
    assert_eq!(j["exit_code"], 0);

    // Point 6: failed task registration -> says not applied, exits 1, keeps 90 in config
    let out = env.run_with_env(
        &["config", "set", "interval", "120"],
        &[("LRGEX_TEST_TASK_REGISTER", "fail")],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr_utf8(&out).contains("NOT applied"));
    let out = env.run_with_env(
        &["config", "set", "interval", "120", "--json"],
        &[("LRGEX_TEST_TASK_REGISTER", "fail")],
    );
    assert_eq!(out.status.code(), Some(1));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 1);
    assert!(j["error"].as_str().unwrap().contains("NOT applied"));
    let cfg_show = parse_single_json(&env.run(&["config", "show", "--json"]));
    assert_eq!(cfg_show["sync_interval_minutes"], 90);

    // 6. config set max-versions (text & JSON)
    let out = env.run(&["config", "set", "max-versions", "4"]);
    assert_eq!(out.status.code(), Some(0));
    let out = env.run(&["config", "set", "max-versions", "5", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(parse_single_json(&out)["max_versions"], 5);

    // 7. config set exclusions (text & JSON)
    let out = env.run(&["config", "set", "exclusions", "node_modules,tmp"]);
    assert_eq!(out.status.code(), Some(0));
    let out = env.run(&["config", "set", "exclusions", "cache, logs", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["excluded_names"][0], "cache");
    assert_eq!(j["excluded_names"][1], "logs");

    // 8. config set auto-restore (text & JSON)
    let out = env.run(&["config", "set", "auto-restore", "ملفات الحفظ 2026", "on"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout_utf8(&out).contains("on"));
    let out = env.run(&["config", "set", "My Saves Folder", "off", "--json"]);
    assert_eq!(out.status.code(), Some(2)); // wrong subcommand check sanity
    let out = env.run(&["config", "set", "auto-restore", "My Saves Folder", "off", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["auto_restore"], false);
    assert_eq!(j["name"], "My Saves Folder");

    // 9. repair (text & JSON) with Arabic + spaces
    let out = env.run(&["repair", "ملفات الحفظ 2026", &b_moved_str, "--json"]);
    assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 0);
    assert_eq!(j["name"], "ملفات منقولة 2026");

    // 10. config export & import (text & JSON)
    let export_path = env.root.join("exported config.json");
    let exp_str = export_path.to_string_lossy().to_string();
    let out = env.run(&["config", "export", &exp_str]);
    assert_eq!(out.status.code(), Some(0));
    assert!(export_path.exists());

    let out = env.run(&["config", "export", &exp_str, "--json"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(parse_single_json(&out)["folder_count"], 2);

    let out = env.run(&["config", "import", &exp_str, "--yes"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout_utf8(&out).contains("Imported 2 folder(s)"));

    let out = env.run(&["config", "import", &exp_str, "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(parse_single_json(&out)["folder_count"], 2);

    // 11. scan --add --yes (text & JSON) using isolated synthetic scan profile
    let fake_game1 = env
        .fake_profile
        .join("Documents")
        .join("My Games")
        .join("ScanTestGameOne");
    std::fs::create_dir_all(&fake_game1).unwrap();
    std::fs::write(fake_game1.join("save.sav"), b"scan-save-1").unwrap();

    let out = env.run(&["scan", "--add", "--yes", "--quiet"]);
    assert_eq!(out.status.code(), Some(0), "out={}\nerr={}", stdout_utf8(&out), stderr_utf8(&out));
    assert!(stdout_utf8(&out).contains("ScanTestGameOne"));

    let fake_game2 = env
        .fake_profile
        .join("Documents")
        .join("My Games")
        .join("ScanTestGameTwo");
    std::fs::create_dir_all(&fake_game2).unwrap();
    std::fs::write(fake_game2.join("save.sav"), b"scan-save-2").unwrap();
    let out = env.run(&["scan", "--add", "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 0);
    assert_eq!(j["added_count"], 1);
    assert_eq!(j["fail_count"], 0);

    // 12. remove (keep backup) and remove --delete-backup --yes (text & JSON)
    let out = env.run(&["remove", "My Saves Folder"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout_utf8(&out).contains("backup files kept"));
    // Verify backup files really stayed on disk
    let backups_remaining: Vec<_> = std::fs::read_dir(env.home.join("backup"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        backups_remaining.iter().any(|n| n.starts_with("My Saves Folder_")),
        "remove without --delete-backup must keep backup: {:?}",
        backups_remaining
    );

    let out = env.run(&["remove", "ملفات منقولة 2026", "--delete-backup", "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 0);
    assert_eq!(j["backup_deleted"], true);
}

#[test]
fn test_scan_shows_size_and_add_leaves_out_what_is_not_sure() {
    let _shared = GLOBAL_LOCK_COORD.read().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("scan_unsure", true);
    let save = |folder: &[&str], file: &str| {
        let dir = folder.iter().fold(env.fake_profile.clone(), |p, name| p.join(name));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file), vec![b'x'; 2048]).unwrap();
        dir.to_string_lossy().to_string()
    };
    let game = save(&["AppData", "Local", "RealGame", "Saved", "SaveGames"], "slot.sav");
    let maybe = save(&["Documents", "Statistics"], "answers.sav");

    let j = parse_single_json(&env.run(&["scan", "--json"]));
    assert_eq!(j["count"], 2, "{j}");
    assert_eq!(j["found"][0]["protect_path"], game);
    assert_eq!(j["found"][0]["name"], "RealGame");
    assert_eq!(j["found"][0]["sure"], true);
    assert_eq!(j["found"][0]["size_bytes"], 2048);
    assert_eq!(j["found"][1]["protect_path"], maybe);
    assert_eq!(j["found"][1]["sure"], false);
    assert!(stdout_utf8(&env.run(&["scan"])).contains("2.0 KB"));

    let out = env.run(&["scan", "--add", "--yes"]);
    assert_eq!(out.status.code(), Some(0), "err={}", stderr_utf8(&out));
    assert!(stdout_utf8(&out).contains("will not be added"));
    let config = env.read_config_raw();
    assert!(config.contains("RealGame"));
    assert!(!config.contains("Statistics"));

    // Only the unsure one is left: nothing to add, nothing to ask
    let out = env.run(&["scan", "--add", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!((&j["count"], &j["added_count"], &j["not_added_count"]), (&1.into(), &0.into(), &1.into()));
    assert_eq!(env.read_config_raw(), config);
}

#[test]
fn test_scan_marks_other_drive_saves_at_bottom_and_add_skips_them() {
    let _shared = GLOBAL_LOCK_COORD.read().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("scan_other_drive", false);
    // Put the backup folder inside fake_profile\Documents\LRGEX-Restore and tell the child
    // process that Windows lives on Z:, so fake_profile\Documents (on C:/temp drive) is
    // beside the backup folder on a non-Windows drive, while AppData is outside that parent.
    let home = env.fake_profile.join("Documents").join("LRGEX-Restore");
    std::fs::create_dir_all(home.join(".lrgex")).unwrap();
    std::fs::write(home.join(".lrgex").join("home"), "").unwrap();

    let save = |folder: &[&str], file: &str| {
        let dir = folder.iter().fold(env.fake_profile.clone(), |p, name| p.join(name));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file), vec![b'x'; 1024]).unwrap();
        dir.to_string_lossy().to_string()
    };
    let local_game = save(&["AppData", "Local", "LocalHero", "Saved", "SaveGames"], "slot.sav");
    let maybe_local = save(&["AppData", "Roaming", "Tool", "MyToolSaves"], "a.x");
    let other_drive_game = save(&["Documents", "My Games", "AlphaOtherDrive"], "slot.sav");

    let run = |args: &[&str]| {
        Command::new(BIN)
            .args(args)
            .env("LRGEX_RESTORE_HOME", &home)
            .env("LRGEX_TEST_SCAN_PROFILE", &env.fake_profile)
            .env("SystemDrive", "Z:")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("spawn LRGEXRestore.exe")
    };

    // JSON: sure stays true, skip_reason is added, and other-drive save sits at the bottom
    let out = run(&["scan", "--json"]);
    assert_eq!(out.status.code(), Some(0), "err={}", stderr_utf8(&out));
    let j = parse_single_json(&out);
    assert_eq!(j["count"], 3, "{j}");
    assert_eq!(j["found"][0]["protect_path"], local_game);
    assert_eq!(j["found"][0]["sure"], true);
    assert!(j["found"][0]["skip_reason"].is_null());
    assert_eq!(j["found"][1]["protect_path"], maybe_local);
    assert_eq!(j["found"][1]["sure"], false);
    assert!(j["found"][1]["skip_reason"].is_null());
    assert_eq!(j["found"][2]["protect_path"], other_drive_game);
    assert_eq!(j["found"][2]["sure"], true);
    assert_eq!(j["found"][2]["skip_reason"], "Not on your Windows drive");

    // Plain text: note appears at the end of the item line
    let text = stdout_utf8(&run(&["scan"]));
    let other_line = text
        .lines()
        .find(|l| l.contains("AlphaOtherDrive"))
        .expect("AlphaOtherDrive line missing");
    assert!(
        other_line.ends_with("Not on your Windows drive"),
        "expected note at end of line, got: {other_line:?}"
    );

    // lr scan --add --yes adds ONLY LocalHero and skips both MyToolSaves and AlphaOtherDrive
    let out = run(&["scan", "--add", "--yes"]);
    assert_eq!(out.status.code(), Some(0), "err={}", stderr_utf8(&out));
    let add_out = stdout_utf8(&out);
    assert!(add_out.contains("2 not selected by default will not be added"), "out={add_out}");
    let cfg = std::fs::read_to_string(home.join(".lrgex").join("junction-config.json")).unwrap();
    assert!(cfg.contains("LocalHero"), "LocalHero must be added");
    assert!(!cfg.contains("MyToolSaves"), "MyToolSaves must not be added");
    assert!(!cfg.contains("AlphaOtherDrive"), "AlphaOtherDrive must not be added");
}

#[test]
fn test_not_initialized_exits_3_for_all_change_commands_and_creates_no_files() {
    let env = TempCliEnv::new("not_init_5a", false);
    let src = env.sources.join("SomeFolder");
    std::fs::create_dir_all(&src).unwrap();
    let src_s = src.to_string_lossy().to_string();
    let exp_s = env.root.join("exp.json").to_string_lossy().to_string();

    let cases: &[&[&str]] = &[
        &["add", &src_s],
        &["sync"],
        &["remove", "SomeFolder"],
        &["repair", "SomeFolder", &src_s],
        &["scan", "--add", "--yes"],
        &["config", "set", "interval", "60"],
        &["config", "set", "max-versions", "3"],
        &["config", "set", "exclusions", "tmp"],
        &["config", "set", "auto-restore", "SomeFolder", "off"],
        &["config", "export", &exp_s],
        &["config", "import", &exp_s, "--yes"],
    ];

    for case in cases {
        let out = env.run(case);
        assert_eq!(out.status.code(), Some(3), "text case={:?}", case);
        assert!(stderr_utf8(&out).contains(NOT_INIT_MSG));

        let mut j_args = case.to_vec();
        j_args.push("--json");
        let out = env.run(&j_args);
        assert_eq!(out.status.code(), Some(3), "json case={:?}", j_args);
        let j = parse_single_json(&out);
        assert_eq!(j["exit_code"], 3);
        assert_eq!(j["error"], NOT_INIT_MSG);
    }

    assert_eq!(
        std::fs::read_dir(&env.home).unwrap().count(),
        0,
        "uninitialized change commands must create zero files"
    );
}

#[test]
fn test_unread_list_exits_1_changes_nothing_and_only_config_import_recovers() {
    let env = TempCliEnv::new("unread_5a", true);
    let src = env.sources.join("Docs");
    std::fs::create_dir_all(&src).unwrap();
    let src_s = src.to_string_lossy().to_string();
    let exp_s = env.root.join("exp.json").to_string_lossy().to_string();

    let cfg_path = env.home.join(".lrgex").join("junction-config.json");
    let corrupt = "{ broken json !!!";
    std::fs::write(&cfg_path, corrupt).unwrap();

    let cases: &[&[&str]] = &[
        &["add", &src_s],
        &["sync"],
        &["sync", "Docs"],
        &["remove", "Docs"],
        &["remove", "Docs", "--delete-backup", "--yes"],
        &["repair", "Docs", &src_s],
        &["scan", "--add", "--yes"],
        &["config", "set", "interval", "60"],
        &["config", "set", "max-versions", "3"],
        &["config", "set", "exclusions", "tmp"],
        &["config", "set", "auto-restore", "Docs", "off"],
        &["config", "export", &exp_s],
    ];

    for case in cases {
        let out = env.run(case);
        assert_eq!(out.status.code(), Some(1), "text case={:?}\nout={}\nerr={}", case, stdout_utf8(&out), stderr_utf8(&out));

        let mut j_args = case.to_vec();
        j_args.push("--json");
        let out = env.run(&j_args);
        assert_eq!(out.status.code(), Some(1), "json case={:?}\nout={}", j_args, stdout_utf8(&out));
        let j = parse_single_json(&out);
        assert_eq!(j["exit_code"], 1);
    }

    // Damaged file MUST still be intact
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), corrupt);

    // Only config import --yes can replace an unreadable list, and it archives the old file first
    let valid_import = env.root.join("good.json");
    std::fs::write(
        &valid_import,
        serde_json::to_string_pretty(&serde_json::json!({
            "Junctions": [{
                "SourcePath": src_s,
                "AutoRestore": true,
                "Created": "2026-12-22 10:00:00 AM",
                "IsGame": false
            }],
            "SyncIntervalMinutes": 60,
            "MaxVersions": 2,
            "ExcludedNames": []
        }))
        .unwrap(),
    )
    .unwrap();
    let imp_s = valid_import.to_string_lossy().to_string();
    let out = env.run(&["config", "import", &imp_s, "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
    assert_eq!(parse_single_json(&out)["folder_count"], 1);

    // Archived damaged file exists under a dated name
    let archived = std::fs::read_dir(env.home.join(".lrgex"))
        .unwrap()
        .flatten()
        .any(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.starts_with("junction-config.unreadable-")
        });
    assert!(archived, "old unreadable config must be archived before import replaces it");
}

#[test]
fn test_add_twice_and_add_first_backup_fails() {
    let _exclusive = GLOBAL_LOCK_COORD.write().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("add_edge", true);
    let src1 = env.sources.join("Alpha");
    let src2 = env.sources.join("Beta");
    std::fs::create_dir_all(&src1).unwrap();
    std::fs::create_dir_all(&src2).unwrap();
    std::fs::write(src1.join("a.txt"), b"alpha").unwrap();
    std::fs::write(src2.join("b.txt"), b"beta").unwrap();
    let s1 = src1.to_string_lossy().to_string();
    let s2 = src2.to_string_lossy().to_string();

    // First add succeeds
    let out = env.run(&["add", &s1, "--quiet"]);
    assert_eq!(out.status.code(), Some(0));
    let cfg_before = env.read_config_raw();

    // Second add of same folder (text & JSON): changes nothing, says so, exits 0
    let out = env.run(&["add", &s1]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout_utf8(&out).contains("already"));
    assert_eq!(env.read_config_raw(), cfg_before);

    let out = env.run(&["add", &s1, "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 0);
    assert_eq!(j["already_tracked"], true);
    assert_eq!(j["synced"], false);
    assert!(j["sync_ok"].is_null(), "already-tracked add JSON must set sync_ok to null: {}", j);

    // Add where first backup fails (another op holds the global lock):
    // folder stays in list, output says NOT backed up yet, exit code is 1 (text & JSON)
    let (release_tx, handle) = hold_global_pair_lock();

    let out = env.run_with_env(
        &["add", &s2, "--quiet"],
        &[("LRGEX_TEST_LOCK_TIMEOUT_MS", "250")],
    );
    assert_eq!(out.status.code(), Some(1), "out={}\nerr={}", stdout_utf8(&out), stderr_utf8(&out));
    assert!(
        stderr_utf8(&out).contains("NOT backed up yet"),
        "stderr={}",
        stderr_utf8(&out)
    );
    // Folder stays in list
    let list_j = parse_single_json(&env.run(&["list", "--json"]));
    assert_eq!(list_j["folder_count"], 2);
    assert_eq!(list_j["no_backup_count"], 1);

    // Same for JSON on a third folder
    let src3 = env.sources.join("Gamma");
    std::fs::create_dir_all(&src3).unwrap();
    std::fs::write(src3.join("c.txt"), b"gamma").unwrap();
    let s3 = src3.to_string_lossy().to_string();
    let out = env.run_with_env(
        &["add", &s3, "--json"],
        &[("LRGEX_TEST_LOCK_TIMEOUT_MS", "250")],
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stderr_utf8(&out), "");
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 1);
    assert_eq!(j["sync_ok"], false);
    assert_eq!(j["synced"], false);
    assert!(j["error"].as_str().unwrap().contains("NOT backed up yet"));

    drop(release_tx);
    handle.join().unwrap();
}

#[test]
fn test_sync_partial_failure_waiting_folder_and_busy_lock() {
    let _exclusive = GLOBAL_LOCK_COORD.write().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("sync_failures", true);

    // 1. One good folder + one missing folder (auto_restore = false -> fails)
    let good = env.sources.join("GoodFolder");
    let gone = env.sources.join("GoneFolder");
    std::fs::create_dir_all(&good).unwrap();
    std::fs::create_dir_all(&gone).unwrap();
    std::fs::write(good.join("f.txt"), b"ok").unwrap();
    assert_eq!(
        env.run(&["add", &good.to_string_lossy(), "--no-sync"]).status.code(),
        Some(0)
    );
    assert_eq!(
        env.run(&["add", &gone.to_string_lossy(), "--no-sync", "--no-ar"]).status.code(),
        Some(0)
    );
    std::fs::remove_dir_all(&gone).unwrap();

    // Text mode: exits 1, names both GoodFolder and GoneFolder + reason
    let out = env.run(&["sync", "--quiet"]);
    assert_eq!(out.status.code(), Some(1));
    let txt = stdout_utf8(&out);
    assert!(txt.contains("GoodFolder"), "txt=\n{}", txt);
    assert!(txt.contains("GoneFolder"), "txt=\n{}", txt);
    assert!(txt.contains("FAILED"), "txt=\n{}", txt);

    // JSON mode: exits 1, both folders present with reasons
    let out = env.run(&["sync", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 1);
    assert_eq!(j["ok_count"], 1);
    assert_eq!(j["fail_count"], 1);
    assert_eq!(j["results"].as_array().unwrap().len(), 2);

    // 2. Remove GoneFolder, then hold global pair lock -> sync, remove --delete-backup, repair all exit 1
    assert_eq!(env.run(&["remove", "GoneFolder"]).status.code(), Some(0));
    let repair_dst = env.sources.join("RepairTarget");
    std::fs::create_dir_all(&repair_dst).unwrap();

    let (release_tx, handle) = hold_global_pair_lock();

    let out = env.run_with_env(
        &["sync", "--quiet"],
        &[("LRGEX_TEST_LOCK_TIMEOUT_MS", "250")],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout_utf8(&out).contains("SKIPPED"));
    assert!(stdout_utf8(&out).contains("GoodFolder"));

    let out = env.run_with_env(
        &["sync", "--json"],
        &[("LRGEX_TEST_LOCK_TIMEOUT_MS", "250")],
    );
    assert_eq!(out.status.code(), Some(1));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 1);
    assert_eq!(j["skipped_count"], 1);
    assert_eq!(j["results"][0]["outcome"], "skipped");

    let out = env.run_with_env(
        &["remove", "GoodFolder", "--delete-backup", "--yes", "--json"],
        &[("LRGEX_TEST_LOCK_TIMEOUT_MS", "250")],
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(parse_single_json(&out)["exit_code"], 1);

    let out = env.run_with_env(
        &["repair", "GoodFolder", &repair_dst.to_string_lossy(), "--json"],
        &[("LRGEX_TEST_LOCK_TIMEOUT_MS", "250")],
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(parse_single_json(&out)["exit_code"], 1);

    drop(release_tx);
    handle.join().unwrap();

    // 3. Waiting folder (drive-letter heal blocked by locked old-key archive) -> sync exits 1
    let wait_env = TempCliEnv::new("sync_waiting", true);
    let real_dir = wait_env.sources.join("LockedGame");
    std::fs::create_dir_all(&real_dir).unwrap();
    let real_long = win32_long_path(&real_dir);
    let drive_root = format!("{}\\", &real_long[..2]);
    let guid = win32_volume_guid(&drive_root).expect("volume guid");
    let alt = if real_long.starts_with("Q:") || real_long.starts_with("q:") {
        "R:"
    } else {
        "Q:"
    };
    let old_path = format!("{}{}", alt, &real_long[2..]);
    let old_key = format!("LockedGame_{}", fnv1a_hex(&old_path.replace('/', "\\")));
    let old_bdir = wait_env.home.join("backup").join(&old_key);
    std::fs::create_dir_all(&old_bdir).unwrap();
    let old_arch = old_bdir.join(format!("{}.tar.zst", old_key));
    std::fs::write(&old_arch, b"locked-backup").unwrap();

    wait_env.write_config(&serde_json::json!({
        "Junctions": [{
            "SourcePath": old_path,
            "AutoRestore": true,
            "Created": "2026-12-20 10:00:00 AM",
            "IsGame": false,
            "VolumeId": guid
        }],
        "SyncIntervalMinutes": 1440,
        "MaxVersions": 2,
        "ExcludedNames": []
    }));

    let _lock = std::fs::File::open(&old_arch).expect("lock old backup");

    let out = wait_env.run(&["sync", "--quiet"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout_utf8(&out).contains("LockedGame"));
    assert!(stdout_utf8(&out).contains("backup move is waiting on a file lock"));
    assert!(
        !stdout_utf8(&out).contains(&old_key),
        "CLI output must not expose internal backup keys:\n{}",
        stdout_utf8(&out)
    );

    let out = wait_env.run(&["sync", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 1);
    assert_eq!(j["skipped_count"], 1);
    assert_eq!(j["results"][0]["name"], "LockedGame");
    assert!(j["results"][0]["message"].as_str().unwrap().contains("backup move is waiting on a file lock"));
    assert!(!j["results"][0]["message"].as_str().unwrap().contains(&old_key));

    let out = wait_env.run(&["sync", "LockedGame", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let j = parse_single_json(&out);
    assert_eq!(j["skipped_count"], 1);
    assert!(j["results"][0]["message"].as_str().unwrap().contains("backup move is waiting on a file lock"));
    assert!(!j["results"][0]["message"].as_str().unwrap().contains(&old_key));
}

#[test]
fn test_same_folder_name_twice_ambiguous_target_exits_1_and_changes_nothing() {
    let env = TempCliEnv::new("same_name", true);
    let a = env.sources.join("GameA").join("Saves");
    let b = env.sources.join("GameB").join("Saves");
    let dst = env.sources.join("MovedSaves");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(a.join("a.sav"), b"a").unwrap();
    std::fs::write(b.join("b.sav"), b"b").unwrap();

    assert_eq!(env.run(&["add", &a.to_string_lossy(), "--no-sync"]).status.code(), Some(0));
    assert_eq!(env.run(&["add", &b.to_string_lossy(), "--no-sync"]).status.code(), Some(0));
    let cfg_before = env.read_config_raw();

    let a_long = win32_long_path(&a);
    let b_long = win32_long_path(&b);
    let dst_s = dst.to_string_lossy().to_string();

    for case in [
        &["sync", "Saves"][..],
        &["remove", "Saves"][..],
        &["remove", "Saves", "--delete-backup"][..],
        &["repair", "Saves", &dst_s][..],
        &["config", "set", "auto-restore", "Saves", "off"][..],
    ] {
        let out = env.run(case);
        assert_eq!(out.status.code(), Some(1), "text case={:?}", case);
        let err = stderr_utf8(&out);
        assert!(err.contains(&a_long) && err.contains(&b_long), "err={}", err);

        let mut j_args = case.to_vec();
        j_args.push("--json");
        let out = env.run(&j_args);
        assert_eq!(out.status.code(), Some(1), "json case={:?}", j_args);
        let j = parse_single_json(&out);
        assert_eq!(j["exit_code"], 1);
        let je = j["error"].as_str().unwrap();
        assert!(je.contains(&a_long) && je.contains(&b_long), "je={}", je);
    }

    assert_eq!(env.read_config_raw(), cfg_before, "ambiguous commands must change nothing");

    // Full path disambiguates and succeeds
    let out = env.run(&["config", "set", "auto-restore", &a_long, "off", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(parse_single_json(&out)["auto_restore"], false);
}

#[test]
fn test_no_terminal_without_yes_exits_2_and_changes_nothing() {
    let _shared = GLOBAL_LOCK_COORD.read().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("confirm_no_tty", true);
    let src = env.sources.join("ConfirmMe");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("data.sav"), b"important").unwrap();
    assert_eq!(env.run(&["add", &src.to_string_lossy(), "--quiet"]).status.code(), Some(0));

    let imp_file = env.root.join("import.json");
    std::fs::write(&imp_file, r#"{"Junctions":[],"SyncIntervalMinutes":60,"MaxVersions":2,"ExcludedNames":[]}"#).unwrap();
    let imp_s = imp_file.to_string_lossy().to_string();

    let fake_game = env
        .fake_profile
        .join("Documents")
        .join("My Games")
        .join("ConfirmScanGame");
    std::fs::create_dir_all(&fake_game).unwrap();
    std::fs::write(fake_game.join("slot.sav"), b"scan").unwrap();

    let cfg_before = env.read_config_raw();

    // 1. remove --delete-backup without --yes -> exit 2 (text & JSON), folder + backup untouched
    let out = env.run(&["remove", "ConfirmMe", "--delete-backup"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr_utf8(&out).contains("--yes"));

    let out = env.run(&["remove", "ConfirmMe", "--delete-backup", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(parse_single_json(&out)["exit_code"], 2);

    // Point (5): unknown target on remove --delete-backup exits 1 BEFORE asking (never exit 2)
    let out = env.run(&["remove", "NoSuchFolder", "--delete-backup"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr_utf8(&out).contains("not in your protected list"));

    let out = env.run(&["remove", "NoSuchFolder", "--delete-backup", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(parse_single_json(&out)["exit_code"], 1);

    // 2. config import without --yes -> exit 2 (text & JSON), config untouched
    let out = env.run(&["config", "import", &imp_s]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr_utf8(&out).contains("--yes"));

    let out = env.run(&["config", "import", &imp_s, "--json"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(parse_single_json(&out)["exit_code"], 2);

    // 3. scan --add without --yes -> shows list, exits 2 (text & JSON), nothing added
    let out = env.run(&["scan", "--add"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stdout_utf8(&out).contains("ConfirmScanGame"), "must show list before asking");
    assert!(stderr_utf8(&out).contains("--yes"));

    let out = env.run(&["scan", "--add", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(parse_single_json(&out)["exit_code"], 2);

    assert_eq!(env.read_config_raw(), cfg_before, "no confirmation must change nothing");
}

#[test]
fn test_delete_backup_locked_file_and_import_bad_file() {
    let _shared = GLOBAL_LOCK_COORD.read().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("locked_del_bad_imp", true);
    let src = env.sources.join("LockBackup");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("save.bin"), b"payload").unwrap();
    assert_eq!(env.run(&["add", &src.to_string_lossy(), "--quiet"]).status.code(), Some(0));

    // Find the created backup archive and lock it open
    let backup_dir = std::fs::read_dir(env.home.join("backup"))
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("LockBackup_"))
        .expect("backup dir")
        .path();
    let archive = std::fs::read_dir(&backup_dir)
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().ends_with(".tar.zst"))
        .expect("archive file")
        .path();
    let lock = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&archive)
            .expect("lock backup archive exclusively")
    };

    // remove --delete-backup --yes must fail with exit 1 (text & JSON) and keep folder in config
    let out = env.run(&["remove", "LockBackup", "--delete-backup", "--yes"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr_utf8(&out).contains("Could not delete backup files"));

    let out = env.run(&["remove", "LockBackup", "--delete-backup", "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 1);
    assert!(j["error"].as_str().unwrap().contains("Could not delete backup files"));

    let list_j = parse_single_json(&env.run(&["list", "--json"]));
    assert_eq!(list_j["folder_count"], 1);

    drop(lock);

    // Import of corrupt JSON, missing file, or object without Junctions list -> exit 1 (text & JSON)
    let cfg_before = env.read_config_raw();
    let bad_file = env.root.join("corrupt.json");
    std::fs::write(&bad_file, "not valid json {{{{").unwrap();
    let empty_obj = env.root.join("empty_obj.json");
    std::fs::write(&empty_obj, "{}").unwrap();
    let no_junctions = env.root.join("no_junctions.json");
    std::fs::write(&no_junctions, r#"{"SyncIntervalMinutes": 60}"#).unwrap();
    let bad_s = bad_file.to_string_lossy().to_string();
    let empty_s = empty_obj.to_string_lossy().to_string();
    let no_j_s = no_junctions.to_string_lossy().to_string();
    let missing_s = env.root.join("does_not_exist.json").to_string_lossy().to_string();

    for f in [&bad_s, &empty_s, &no_j_s, &missing_s] {
        let out = env.run(&["config", "import", f, "--yes"]);
        assert_eq!(out.status.code(), Some(1), "text import={}", f);
        assert!(!stderr_utf8(&out).trim().is_empty());

        let out = env.run(&["config", "import", f, "--yes", "--json"]);
        assert_eq!(out.status.code(), Some(1), "json import={}", f);
        assert_eq!(parse_single_json(&out)["exit_code"], 1);
    }

    assert_eq!(env.read_config_raw(), cfg_before, "bad import must leave existing config intact");

    // Point (3): import with changed interval registers scheduled task; if that fails -> exit 1
    let changed_interval_file = env.root.join("changed_interval.json");
    std::fs::write(
        &changed_interval_file,
        serde_json::to_string_pretty(&serde_json::json!({
            "Junctions": [{
                "SourcePath": src.to_string_lossy(),
                "AutoRestore": true,
                "Created": "2026-12-22 10:00:00 AM",
                "IsGame": false
            }],
            "SyncIntervalMinutes": 120,
            "MaxVersions": 2,
            "ExcludedNames": []
        }))
        .unwrap(),
    )
    .unwrap();
    let ci_s = changed_interval_file.to_string_lossy().to_string();
    let out = env.run_with_env(
        &["config", "import", &ci_s, "--yes"],
        &[("LRGEX_TEST_TASK_REGISTER", "fail")],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr_utf8(&out).contains("scheduled task"));

    let changed_interval_file2 = env.root.join("changed_interval_2.json");
    std::fs::write(
        &changed_interval_file2,
        serde_json::to_string_pretty(&serde_json::json!({
            "Junctions": [{
                "SourcePath": src.to_string_lossy(),
                "AutoRestore": true,
                "Created": "2026-12-22 10:00:00 AM",
                "IsGame": false
            }],
            "SyncIntervalMinutes": 180,
            "MaxVersions": 2,
            "ExcludedNames": []
        }))
        .unwrap(),
    )
    .unwrap();
    let ci2_s = changed_interval_file2.to_string_lossy().to_string();
    let out = env.run_with_env(
        &["config", "import", &ci2_s, "--yes", "--json"],
        &[("LRGEX_TEST_TASK_REGISTER", "fail")],
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(parse_single_json(&out)["exit_code"], 1);
}

#[test]
fn test_closed_pipe_on_change_commands_does_not_panic() {
    let _shared = GLOBAL_LOCK_COORD.read().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("closed_pipe_5a", true);
    let src = env.sources.join("PipeSaves");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("save.dat"), b"pipe-bytes").unwrap();
    let src_s = src.to_string_lossy().to_string();

    let mut child = Command::new(BIN)
        .args(["add", &src_s, "--json"])
        .env("LRGEX_RESTORE_HOME", &env.home)
        .env("LRGEX_TEST_SCAN_PROFILE", &env.fake_profile)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn add");

    // Close read end of stdout immediately before the child writes its output.
    drop(child.stdout.take());
    let status = child.wait().expect("wait child");
    assert_eq!(status.code(), Some(0), "closed pipe must not cause panic/crash");

    let log = std::fs::read_to_string(env.home.join(".lrgex").join("sync.log"))
        .unwrap_or_default();
    assert!(!log.contains("CRASH:"), "closed pipe panicked:\n{}", log);
}

#[test]
fn test_add_known_game_by_hand_sets_is_game_true_from_games_list() {
    let _shared = GLOBAL_LOCK_COORD.read().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("add_known_game_circle", true);
    let profile = env.root.join("profile");
    let sekiro = profile.join("AppData").join("Roaming").join("Sekiro");
    let sekiro_save_dir = sekiro.join("76561190000000001");
    let program = profile.join("AppData").join("Roaming").join("RobotProgram");
    let unknown = profile.join("Documents").join("UnknownFolder");
    std::fs::create_dir_all(&sekiro_save_dir).unwrap();
    std::fs::write(sekiro_save_dir.join("S0000.sl2"), b"save").unwrap();
    std::fs::create_dir_all(&program).unwrap();
    std::fs::write(program.join("settings.json"), b"{}").unwrap();
    std::fs::create_dir_all(&unknown).unwrap();
    std::fs::write(unknown.join("notes.txt"), b"hi").unwrap();

    let profile_s = profile.to_string_lossy().to_string();
    let scan_env = [("LRGEX_TEST_SCAN_PROFILE", profile_s.as_str())];

    for dir in [&sekiro, &program, &unknown] {
        let dir_s = dir.to_string_lossy().to_string();
        let out = env.run_with_env(&["add", &dir_s, "--no-sync", "--json"], &scan_env);
        assert_eq!(out.status.code(), Some(0), "add {} failed: {}", dir_s, stderr_utf8(&out));
    }

    let list_out = env.run_with_env(&["list", "--json"], &scan_env);
    assert_eq!(list_out.status.code(), Some(0));
    let j = parse_single_json(&list_out);
    let folders = j["folders"].as_array().expect("folders array");
    let flag_for = |target: &std::path::Path| -> bool {
        // By name: the path in the list is the long form, a temp folder can have a short one
        let name = target.file_name().unwrap().to_str();
        folders
            .iter()
            .find(|f| f["name"].as_str() == name)
            .and_then(|f| f["is_game"].as_bool())
            .unwrap_or_else(|| panic!("missing folder {} in {:?}", target.display(), folders))
    };

    assert!(flag_for(&sekiro), "Sekiro added by hand must have is_game = true");
    assert!(!flag_for(&program), "Program added by hand must stay is_game = false");
    assert!(!flag_for(&unknown), "Unknown folder added by hand must stay is_game = false");
}
