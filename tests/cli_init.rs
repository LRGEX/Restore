//! Real-executable integration tests for Step 6 CLI `init` command.
//!
//! Spawns the real compiled `LRGEXRestore.exe` with `LRGEX_TEST_OS_STATE` pointing
//! to an isolated temporary JSON seam file so the host PC's real registry `HomePath`,
//! Windows Task Scheduler, and Explorer right-click menu are NEVER read or modified.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_LRGEXRestore");
static SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct OsState {
    #[serde(default)]
    home_path: Option<String>,
    #[serde(default)]
    task_registered: bool,
    #[serde(default)]
    task_exe: Option<String>,
    #[serde(default)]
    task_interval: Option<i32>,
    #[serde(default)]
    right_click_enabled: bool,
    #[serde(default)]
    right_click_exe: Option<String>,
    #[serde(default)]
    fail_registry: bool,
    #[serde(default)]
    fail_schedule: bool,
    #[serde(default)]
    fail_right_click: bool,
}

struct InitTestEnv {
    root: PathBuf,
    os_state_path: PathBuf,
}

fn win32_long_path(p: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
        let wide: Vec<u16> = p
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut buf = vec![0u16; 4096];
        let len = unsafe { GetLongPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if len > 0 && (len as usize) < buf.len() {
            return PathBuf::from(std::ffi::OsString::from_wide(&buf[..len as usize]));
        }
    }
    p.to_path_buf()
}

impl InitTestEnv {
    fn new(tag: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let unique = format!(
            "lrgex_cli_init_{}_{}_{}_{}",
            tag,
            std::process::id(),
            id,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let raw_root = std::env::temp_dir().join(unique);
        let _ = std::fs::remove_dir_all(&raw_root);
        std::fs::create_dir_all(&raw_root).expect("create temp root");
        // Expand any 8.3 short component (e.g. GitHub Actions `RUNNER~1` -> `runneradmin`)
        // to match `ops::normalize_user_path`.
        let root = win32_long_path(&raw_root);
        let os_state_path = root.join("os_state.json");
        let env = Self {
            root,
            os_state_path,
        };
        env.write_os_state(&OsState::default());
        env
    }

    fn write_os_state(&self, st: &OsState) {
        let data = serde_json::to_string_pretty(st).expect("serialize os state");
        std::fs::write(&self.os_state_path, data).expect("write os state");
    }

    fn read_os_state(&self) -> OsState {
        let raw = std::fs::read_to_string(&self.os_state_path).expect("read os state");
        serde_json::from_str(&raw).expect("parse os state")
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_in_dir(args, &self.root)
    }

    fn run_in_dir(&self, args: &[&str], cwd: &Path) -> Output {
        Command::new(BIN)
            .args(args)
            .current_dir(cwd)
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &self.os_state_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("spawn LRGEXRestore.exe")
    }
}

impl Drop for InitTestEnv {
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

fn parse_single_json(out: &Output) -> serde_json::Value {
    let s = stdout_utf8(out);
    let trimmed = s.trim();
    assert!(
        !trimmed.is_empty(),
        "expected JSON on stdout, got empty (stderr={})",
        stderr_utf8(out)
    );
    serde_json::from_str(trimmed).unwrap_or_else(|e| {
        panic!(
            "stdout was not a single valid JSON value: {}\nstdout:\n{}\nstderr:\n{}",
            e,
            s,
            stderr_utf8(out)
        )
    })
}

/// Snapshot an entire directory tree (files with exact byte contents + empty dirs).
/// Returns `None` if `root` does not exist.
fn snapshot_tree(root: &Path) -> Option<BTreeMap<String, Option<Vec<u8>>>> {
    if !root.exists() {
        return None;
    }
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
        let Ok(rd) = std::fs::read_dir(cur) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let rel = p
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .replace('/', "\\");
            if p.is_dir() {
                out.insert(format!("D:{}", rel), None);
                walk(base, &p, out);
            } else {
                let bytes = std::fs::read(&p).unwrap_or_default();
                out.insert(format!("F:{}", rel), Some(bytes));
            }
        }
    }
    let mut map = BTreeMap::new();
    walk(root, root, &mut map);
    Some(map)
}

/// Copy `LRGEXRestore.exe` to `dst` and patch its `VS_FIXEDFILEINFO`
/// `dwFileVersionMS` / `dwProductVersionMS` so Win32 `GetFileVersionInfoW`
/// reports `(major, minor, patch, 0)`.
fn write_version_patched_exe(dst: &Path, major: u16, minor: u16) {
    let mut bytes = std::fs::read(BIN).expect("read compiled exe");
    let sig: [u8; 8] = [0xBD, 0x04, 0xEF, 0xFE, 0x00, 0x00, 0x01, 0x00];
    let pos = bytes
        .windows(sig.len())
        .position(|w| w == sig)
        .expect("VS_FIXEDFILEINFO signature must exist in LRGEXRestore.exe");
    let packed_ms: u32 = ((major as u32) << 16) | (minor as u32);
    let ms_bytes = packed_ms.to_le_bytes();
    // dwFileVersionMS is at +8, dwProductVersionMS is at +16
    bytes[pos + 8..pos + 12].copy_from_slice(&ms_bytes);
    bytes[pos + 16..pos + 20].copy_from_slice(&ms_bytes);
    std::fs::write(dst, &bytes).expect("write patched exe");
}

fn same_path_ci(a: &str, b: &str) -> bool {
    a.trim_end_matches(['\\', '/']).to_lowercase()
        == b.trim_end_matches(['\\', '/']).to_lowercase()
}

fn has_stray_tmp(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .ok()
        .map(|rd| {
            rd.flatten().any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .to_lowercase()
                    .ends_with(".tmp")
            })
        })
        .unwrap_or(false)
}

#[test]
fn test_init_new_home_direct_relative_arabic_and_flags_text_and_json() {
    // 1. New home (text) — creates <picked>\LRGEX-Restore + all hooks
    {
        let env = InitTestEnv::new("new_text");
        let picked = env.root.join("CloudDrive");
        std::fs::create_dir_all(&picked).unwrap();

        let out = env.run(&["init", &picked.to_string_lossy(), "--yes"]);
        assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
        assert_eq!(stderr_utf8(&out), "");
        let txt = stdout_utf8(&out);
        let expected_home = picked.join("LRGEX-Restore");
        assert!(txt.contains("Initialized new home:"));
        assert!(txt.contains("Schedule: registered"));
        assert!(txt.contains("Right-click menu: enabled"));
        assert!(expected_home.join("LRGEXRestore.exe").is_file());
        assert!(expected_home.join(".lrgex").join("home").is_file());
        assert!(expected_home.join(".lrgex").join("junction-config.json").is_file());
        assert!(!has_stray_tmp(&expected_home));

        let st = env.read_os_state();
        assert!(same_path_ci(
            st.home_path.as_deref().unwrap(),
            &expected_home.to_string_lossy()
        ));
        assert!(st.task_registered);
        assert_eq!(st.task_interval, Some(1440));
        assert!(st.right_click_enabled);

        // `lr status --json` finds the newly initialized home via seam's HomePath!
        let st_out = env.run(&["status", "--json"]);
        assert_eq!(st_out.status.code(), Some(0));
        let sj = parse_single_json(&st_out);
        assert_eq!(sj["initialized"], true);
        assert_eq!(sj["folder_count"], 0);
    }

    // 2. Direct + --no-schedule + --no-rightclick (text & JSON)
    {
        let env = InitTestEnv::new("direct_json");
        let direct_dir = env.root.join("DirectHome");
        std::fs::create_dir_all(&direct_dir).unwrap();

        let out = env.run(&[
            "init",
            &direct_dir.to_string_lossy(),
            "--direct",
            "--no-schedule",
            "--no-rightclick",
            "--yes",
            "--json",
        ]);
        assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
        assert_eq!(stderr_utf8(&out), "");
        let j = parse_single_json(&out);
        assert_eq!(j["exit_code"], 0);
        assert_eq!(j["reconnected"], false);
        assert_eq!(j["existing_folders"], 0);
        assert_eq!(j["list_unreadable"], false);
        assert_eq!(j["exe_updated"], true);
        assert_eq!(j["schedule_registered"], false);
        assert!(
            j["schedule_note"]
                .as_str()
                .unwrap()
                .contains("opening the LRGEX Restore window turns the schedule on again")
                || j["schedule_note"]
                    .as_str()
                    .unwrap()
                    .contains("Opening the LRGEX Restore window turns the schedule on again"),
            "JSON --no-schedule must explain opening window turns schedule on again: {}",
            j
        );
        assert_eq!(j["right_click_enabled"], false);
        assert!(!direct_dir.join("LRGEX-Restore").exists());
        assert!(direct_dir.join("LRGEXRestore.exe").is_file());
        assert!(direct_dir.join(".lrgex").join("home").is_file());

        // Text mode --no-schedule note
        let out_txt = env.run(&[
            "init",
            &direct_dir.to_string_lossy(),
            "--direct",
            "--no-schedule",
            "--no-rightclick",
            "--yes",
        ]);
        assert_eq!(out_txt.status.code(), Some(0));
        assert!(
            stdout_utf8(&out_txt).contains("opening the LRGEX Restore window turns the schedule on again"),
            "text --no-schedule must explain opening window turns schedule on again:\n{}",
            stdout_utf8(&out_txt)
        );

        let st = env.read_os_state();
        assert!(same_path_ci(
            st.home_path.as_deref().unwrap(),
            &direct_dir.to_string_lossy()
        ));
        assert!(!st.task_registered);
        assert!(!st.right_click_enabled);
    }

    // 3. Relative path (resolved to absolute)
    {
        let env = InitTestEnv::new("rel_path");
        let work = env.root.join("subdir");
        std::fs::create_dir_all(&work).unwrap();

        let out = env.run_in_dir(&["init", r"..\RelCloud", "--yes", "--json"], &work);
        assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
        let j = parse_single_json(&out);
        let expected_home = env.root.join("RelCloud").join("LRGEX-Restore");
        assert!(same_path_ci(
            j["home"].as_str().unwrap(),
            &expected_home.to_string_lossy()
        ));
        assert!(Path::new(j["home"].as_str().unwrap()).is_absolute());
        assert!(expected_home.join(".lrgex").join("home").is_file());
    }

    // 4. Arabic and spaces in path (text & JSON)
    {
        let env = InitTestEnv::new("arabic_spaces");
        let arabic_parent = env.root.join("ملفات النسخ الاحتياطي").join("My Cloud Drive");
        std::fs::create_dir_all(&arabic_parent).unwrap();

        let out = env.run(&["init", &arabic_parent.to_string_lossy(), "--yes", "--json"]);
        assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
        let j = parse_single_json(&out);
        let expected_home = arabic_parent.join("LRGEX-Restore");
        assert!(same_path_ci(
            j["home"].as_str().unwrap(),
            &expected_home.to_string_lossy()
        ));
        assert!(j["home"].as_str().unwrap().contains("ملفات النسخ الاحتياطي"));
        assert!(expected_home.join(".lrgex").join("home").is_file());

        // Reconnect in text mode to verify Arabic UTF-8 output
        let out_txt = env.run(&["init", &arabic_parent.to_string_lossy()]);
        assert_eq!(out_txt.status.code(), Some(0));
        assert!(stdout_utf8(&out_txt).contains("ملفات النسخ الاحتياطي"));
    }
}

#[test]
fn test_init_reconnect_variants_full_list_marker_bak_backups_picked_self_and_case() {
    // 1. Reconnect with a full list (custom interval 120m, 2 folders) — text & JSON
    {
        let env = InitTestEnv::new("reconnect_full");
        let parent = env.root.join("Cloud");
        let home = parent.join("LRGEX-Restore");
        std::fs::create_dir_all(home.join(".lrgex")).unwrap();
        let cfg = serde_json::json!({
            "Junctions": [
                { "SourcePath": r"C:\Games\Alpha", "AutoRestore": true, "Created": "2026-12-20", "IsGame": true },
                { "SourcePath": r"C:\Games\Beta", "AutoRestore": false, "Created": "2026-12-20", "IsGame": false }
            ],
            "SyncIntervalMinutes": 120,
            "ExcludedNames": [],
            "MaxVersions": 2
        });
        std::fs::write(
            home.join(".lrgex").join("junction-config.json"),
            cfg.to_string(),
        )
        .unwrap();

        let out = env.run(&["init", &parent.to_string_lossy()]);
        assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
        let txt = stdout_utf8(&out);
        assert!(txt.contains("Reconnected to existing home:"));
        assert!(txt.contains("2 folder(s)"), "txt=\n{}", txt);

        let st = env.read_os_state();
        assert_eq!(st.task_interval, Some(120), "must use real interval from config");
        assert!(st.task_registered);
        assert!(st.right_click_enabled);

        // JSON mode reconnect (same home again -> normal reconnect, no switch error)
        let out_j = env.run(&["init", &parent.to_string_lossy(), "--json"]);
        assert_eq!(out_j.status.code(), Some(0));
        let j = parse_single_json(&out_j);
        assert_eq!(j["reconnected"], true);
        assert_eq!(j["existing_folders"], 2);
        assert!(j["switched_from"].is_null());
        assert_eq!(j["list_unreadable"], false);

        // Different letter case of the SAME home -> normal reconnect, NOT a switch!
        let alt_case = home.to_string_lossy().to_uppercase();
        let out_case = env.run(&["init", &alt_case, "--json"]);
        assert_eq!(
            out_case.status.code(),
            Some(0),
            "different letter case of same home must not ask to switch: {}",
            stdout_utf8(&out_case)
        );
        let jc = parse_single_json(&out_case);
        assert_eq!(jc["reconnected"], true);
        assert!(jc["switched_from"].is_null());
        assert_eq!(jc["existing_folders"], 2);
    }

    // 2. Home with ONLY the `.lrgex\home` marker (no config, no .bak, no backups)
    {
        let env = InitTestEnv::new("only_marker");
        let parent = env.root.join("Cloud");
        let home = parent.join("LRGEX-Restore");
        std::fs::create_dir_all(home.join(".lrgex")).unwrap();
        std::fs::write(home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();

        let out = env.run(&["init", &parent.to_string_lossy(), "--json"]);
        assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
        let j = parse_single_json(&out);
        assert_eq!(j["reconnected"], true);
        assert_eq!(j["existing_folders"], 0);
        assert_eq!(j["list_unreadable"], false);
        assert!(!home.join("LRGEX-Restore").exists());
    }

    // 3. Home with ONLY `.lrgex\junction-config.json.bak` (no main config, no marker)
    {
        let env = InitTestEnv::new("only_bak");
        let parent = env.root.join("Cloud");
        let home = parent.join("LRGEX-Restore");
        std::fs::create_dir_all(home.join(".lrgex")).unwrap();
        let bak_cfg = serde_json::json!({
            "Junctions": [
                { "SourcePath": r"C:\Docs\One", "AutoRestore": true, "Created": "2026-12-20", "IsGame": false }
            ],
            "SyncIntervalMinutes": 45,
            "ExcludedNames": [],
            "MaxVersions": 2
        });
        std::fs::write(
            home.join(".lrgex").join("junction-config.json.bak"),
            bak_cfg.to_string(),
        )
        .unwrap();

        let out = env.run(&["init", &parent.to_string_lossy(), "--json"]);
        assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
        let j = parse_single_json(&out);
        assert_eq!(j["reconnected"], true);
        assert_eq!(j["existing_folders"], 1);
        assert_eq!(j["list_unreadable"], false);
        assert_eq!(j["schedule_registered"], true);
        assert!(home.join(".lrgex").join("home").is_file());
        // Must NOT overwrite with an empty default junction-config.json
        assert!(!home.join(".lrgex").join("junction-config.json").exists());
        assert_eq!(env.read_os_state().task_interval, Some(45));
    }

    // 4. Home with ONLY real LRGEX backups (no marker, no config, no .bak) -> connected but unreadable, exit 1
    {
        let env = InitTestEnv::new("only_backups");
        let parent = env.root.join("Cloud");
        let home = parent.join("LRGEX-Restore");
        let bdir = home.join("backup").join("Saves_deadbeef");
        std::fs::create_dir_all(&bdir).unwrap();
        std::fs::write(bdir.join("Saves_deadbeef.tar.zst"), b"archive-data").unwrap();

        let out = env.run(&["init", &parent.to_string_lossy()]);
        assert_eq!(out.status.code(), Some(1), "stdout=\n{}\nstderr=\n{}", stdout_utf8(&out), stderr_utf8(&out));
        let txt = stdout_utf8(&out);
        let err = stderr_utf8(&out);
        assert!(txt.contains("Connected to existing home:"));
        assert!(!txt.contains("0 folder"), "must NEVER say '0 folders':\n{}", txt);
        assert!(err.contains("can't be read"), "stderr={}", err);
        assert!(
            !err.contains("Nothing was changed") && !txt.contains("Nothing was changed"),
            "must NOT say Connected and Nothing was changed together:\nstdout={}\nstderr={}",
            txt,
            err
        );
        assert!(home.join(".lrgex").join("home").is_file());
        assert!(
            !home.join(".lrgex").join("junction-config.json").exists(),
            "must NOT create an empty list when real backups exist"
        );
        let st = env.read_os_state();
        assert!(same_path_ci(
            st.home_path.as_deref().unwrap(),
            &home.to_string_lossy()
        ));
        assert!(
            !st.task_registered,
            "must NOT register schedule with a guessed interval when list is unreadable"
        );
        assert!(st.right_click_enabled);

        // JSON mode on backups-only home
        let out_j = env.run(&["init", &parent.to_string_lossy(), "--json"]);
        assert_eq!(out_j.status.code(), Some(1));
        assert_eq!(stderr_utf8(&out_j), "");
        let j = parse_single_json(&out_j);
        assert_eq!(j["exit_code"], 1);
        assert_eq!(j["reconnected"], true);
        assert_eq!(j["list_unreadable"], true);
        assert!(j["existing_folders"].is_null(), "existing_folders must be null");
        assert_eq!(j["schedule_registered"], false);
        assert!(j["error"].as_str().unwrap().contains("can't be read"));
        assert!(
            !j["error"].as_str().unwrap().contains("Nothing was changed"),
            "JSON error must NOT say Connected and Nothing was changed together: {}",
            j
        );
    }

    // 5. Picked folder is ITSELF a home (must NOT create nested LRGEX-Restore)
    {
        let env = InitTestEnv::new("picked_self");
        let home = env.root.join("CustomNamedHome");
        std::fs::create_dir_all(home.join(".lrgex")).unwrap();
        std::fs::write(home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        std::fs::write(
            home.join(".lrgex").join("junction-config.json"),
            r#"{"Junctions":[],"SyncIntervalMinutes":60,"ExcludedNames":[],"MaxVersions":2}"#,
        )
        .unwrap();

        let out = env.run(&["init", &home.to_string_lossy(), "--json"]);
        assert_eq!(out.status.code(), Some(0));
        let j = parse_single_json(&out);
        assert_eq!(j["reconnected"], true);
        assert!(same_path_ci(
            j["home"].as_str().unwrap(),
            &home.to_string_lossy()
        ));
        assert!(
            !home.join("LRGEX-Restore").exists(),
            "must NOT create a nested LRGEX-Restore inside an existing home"
        );
    }

    // 6. Unreadable (damaged) junction-config.json with no .bak -> connected, exit 1, file untouched
    {
        let env = InitTestEnv::new("unreadable_list");
        let home = env.root.join("DamagedHome");
        std::fs::create_dir_all(home.join(".lrgex")).unwrap();
        std::fs::write(home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        let damaged = b"{corrupt-not-json";
        std::fs::write(home.join(".lrgex").join("junction-config.json"), damaged).unwrap();

        let out = env.run(&["init", &home.to_string_lossy(), "--json"]);
        assert_eq!(out.status.code(), Some(1));
        let j = parse_single_json(&out);
        assert_eq!(j["exit_code"], 1);
        assert_eq!(j["list_unreadable"], true);
        assert!(j["existing_folders"].is_null());
        assert_eq!(j["schedule_registered"], false);
        assert_eq!(
            std::fs::read(home.join(".lrgex").join("junction-config.json")).unwrap(),
            damaged,
            "damaged config must not be overwritten or deleted"
        );
        assert!(!env.read_os_state().task_registered);
    }
}

#[test]
fn test_init_switch_home_and_no_tty_require_yes_without_touching_disk_or_pc() {
    let env = InitTestEnv::new("switch_and_notty");

    // 1. Fresh PC, new home, no terminal & no --yes -> exit 2, nothing created!
    let fresh_parent = env.root.join("FreshCloud");
    std::fs::create_dir_all(&fresh_parent).unwrap();
    let fresh_before = snapshot_tree(&fresh_parent);
    let os_before = env.read_os_state();

    for extra in [&[][..], &["--json"][..]] {
        let mut args = vec!["init", fresh_parent.to_str().unwrap()];
        args.extend_from_slice(extra);
        let out = env.run(&args);
        assert_eq!(out.status.code(), Some(2), "args={:?}", args);
        if extra.contains(&"--json") {
            let j = parse_single_json(&out);
            assert_eq!(j["exit_code"], 2);
            assert!(j["error"].as_str().unwrap().contains("--yes"));
        } else {
            assert_eq!(stdout_utf8(&out), "");
            assert!(stderr_utf8(&out).contains("--yes"));
        }
        assert_eq!(snapshot_tree(&fresh_parent), fresh_before);
        assert_eq!(env.read_os_state(), os_before);
    }

    // 2. Set up OldHome first
    let old_parent = env.root.join("OldCloud");
    std::fs::create_dir_all(&old_parent).unwrap();
    let out = env.run(&["init", old_parent.to_str().unwrap(), "--yes"]);
    assert_eq!(out.status.code(), Some(0));
    let old_home = old_parent.join("LRGEX-Restore");
    std::fs::write(old_home.join("keep_me.txt"), b"old-backup-sentinel").unwrap();
    let old_snap = snapshot_tree(&old_home);
    let os_after_old = env.read_os_state();

    // 3. Try switching to NewCloud WITHOUT --yes (text & JSON) -> exit 2, shows BOTH paths, nothing changed!
    let new_parent = env.root.join("NewCloud");
    std::fs::create_dir_all(&new_parent).unwrap();
    let new_snap_before = snapshot_tree(&new_parent);

    let out_txt = env.run(&["init", new_parent.to_str().unwrap()]);
    assert_eq!(out_txt.status.code(), Some(2));
    assert_eq!(stdout_utf8(&out_txt), "");
    let err_txt = stderr_utf8(&out_txt);
    assert!(
        err_txt.to_lowercase().contains(&old_home.to_string_lossy().to_lowercase()),
        "switch warning must show old home full path:\n{}",
        err_txt
    );
    assert!(
        err_txt
            .to_lowercase()
            .contains(&new_parent.join("LRGEX-Restore").to_string_lossy().to_lowercase()),
        "switch warning must show new home full path:\n{}",
        err_txt
    );
    assert!(err_txt.contains("no longer be updated"));
    assert_eq!(snapshot_tree(&old_home), old_snap);
    assert_eq!(snapshot_tree(&new_parent), new_snap_before);
    assert_eq!(env.read_os_state(), os_after_old);

    let out_json = env.run(&["init", new_parent.to_str().unwrap(), "--json"]);
    assert_eq!(out_json.status.code(), Some(2));
    let j = parse_single_json(&out_json);
    assert_eq!(j["exit_code"], 2);
    assert!(j["error"].as_str().unwrap().contains("no longer be updated"));
    assert_eq!(snapshot_tree(&old_home), old_snap);
    assert_eq!(snapshot_tree(&new_parent), new_snap_before);
    assert_eq!(env.read_os_state(), os_after_old);

    // 4. Switch WITH --yes -> exit 0, PC points to new home, old home untouched!
    let out_yes = env.run(&["init", new_parent.to_str().unwrap(), "--yes", "--json"]);
    assert_eq!(out_yes.status.code(), Some(0), "stderr={}", stderr_utf8(&out_yes));
    let jy = parse_single_json(&out_yes);
    assert_eq!(jy["exit_code"], 0);
    assert!(same_path_ci(
        jy["switched_from"].as_str().unwrap(),
        &old_home.to_string_lossy()
    ));
    let new_home = new_parent.join("LRGEX-Restore");
    assert!(same_path_ci(
        env.read_os_state().home_path.as_deref().unwrap(),
        &new_home.to_string_lossy()
    ));
    assert_eq!(
        snapshot_tree(&old_home),
        old_snap,
        "old home backups must remain untouched after switching"
    );
}

#[test]
fn test_init_exe_version_guard_exe_in_use_and_copy_failure() {
    // 1. Newer exe (9.9.x) in the home STAYS untouched byte-for-byte
    {
        let env = InitTestEnv::new("newer_exe");
        let home = env.root.join("NewerHome");
        std::fs::create_dir_all(home.join(".lrgex")).unwrap();
        std::fs::write(home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        let dest_exe = home.join("LRGEXRestore.exe");
        write_version_patched_exe(&dest_exe, 9, 9);
        let newer_bytes = std::fs::read(&dest_exe).unwrap();

        let out = env.run(&["init", home.to_str().unwrap(), "--json"]);
        assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
        let j = parse_single_json(&out);
        assert_eq!(j["exe_updated"], false);
        assert_eq!(
            std::fs::read(&dest_exe).unwrap(),
            newer_bytes,
            "newer exe in home must NOT be overwritten"
        );
    }

    // 2. Older exe (1.0.x) in the home IS updated via temp+rename
    {
        let env = InitTestEnv::new("older_exe");
        let home = env.root.join("OlderHome");
        std::fs::create_dir_all(home.join(".lrgex")).unwrap();
        std::fs::write(home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        let dest_exe = home.join("LRGEXRestore.exe");
        write_version_patched_exe(&dest_exe, 1, 0);
        let cur_bytes = std::fs::read(BIN).unwrap();

        let out = env.run(&["init", home.to_str().unwrap(), "--json"]);
        assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
        let j = parse_single_json(&out);
        assert_eq!(j["exe_updated"], true);
        assert_eq!(std::fs::read(&dest_exe).unwrap(), cur_bytes);
        assert!(!has_stray_tmp(&home));
    }

    // 3. Older exe in use (locked with FILE_SHARE_READ, like a running Windows exe) -> exit 1, nothing changed!
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let env = InitTestEnv::new("exe_in_use");
        let old_home = env.root.join("OldHome");
        std::fs::create_dir_all(old_home.join(".lrgex")).unwrap();
        std::fs::write(old_home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        env.write_os_state(&OsState {
            home_path: Some(old_home.to_string_lossy().to_string()),
            task_registered: true,
            task_exe: Some(old_home.join("LRGEXRestore.exe").to_string_lossy().to_string()),
            task_interval: Some(60),
            right_click_enabled: true,
            right_click_exe: Some(old_home.join("LRGEXRestore.exe").to_string_lossy().to_string()),
            ..OsState::default()
        });

        let target_home = env.root.join("InUseHome");
        std::fs::create_dir_all(target_home.join(".lrgex")).unwrap();
        std::fs::write(target_home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        let dest_exe = target_home.join("LRGEXRestore.exe");
        write_version_patched_exe(&dest_exe, 1, 0);
        let target_before = snapshot_tree(&target_home);
        let old_before = snapshot_tree(&old_home);
        let os_before = env.read_os_state();

        // Hold FILE_SHARE_READ (1) lock — lets GetFileVersionInfoW read 1.0 but blocks MoveFileExW replace!
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&dest_exe)
            .expect("lock older exe");

        let out = env.run(&["init", target_home.to_str().unwrap(), "--yes"]);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(stdout_utf8(&out), "");
        let err = stderr_utf8(&out);
        assert!(
            err.to_lowercase().contains("close lrgex restore"),
            "must tell customer to close the app: {}",
            err
        );

        let out_j = env.run(&["init", target_home.to_str().unwrap(), "--yes", "--json"]);
        assert_eq!(out_j.status.code(), Some(1));
        let j = parse_single_json(&out_j);
        assert_eq!(j["exit_code"], 1);
        assert!(j["error"].as_str().unwrap().to_lowercase().contains("close lrgex restore"));

        drop(_lock);
        assert!(!has_stray_tmp(&target_home));
        assert_eq!(snapshot_tree(&target_home), target_before);
        assert_eq!(snapshot_tree(&old_home), old_before);
        assert_eq!(env.read_os_state(), os_before);
    }

    // 4. Copy fails (directory named LRGEXRestore.exe blocks copy) -> exit 1, PC & both homes unchanged
    {
        let env = InitTestEnv::new("copy_fails");
        let old_home = env.root.join("OldHome");
        std::fs::create_dir_all(old_home.join(".lrgex")).unwrap();
        std::fs::write(old_home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        env.write_os_state(&OsState {
            home_path: Some(old_home.to_string_lossy().to_string()),
            task_registered: true,
            task_exe: Some(old_home.join("LRGEXRestore.exe").to_string_lossy().to_string()),
            task_interval: Some(30),
            right_click_enabled: true,
            right_click_exe: Some(old_home.join("LRGEXRestore.exe").to_string_lossy().to_string()),
            ..OsState::default()
        });

        let bad_target = env.root.join("BadTarget");
        std::fs::create_dir_all(bad_target.join("LRGEXRestore.exe")).unwrap();
        let bad_before = snapshot_tree(&bad_target);
        let old_before = snapshot_tree(&old_home);
        let os_before = env.read_os_state();

        let out = env.run(&["init", bad_target.to_str().unwrap(), "--direct", "--yes", "--json"]);
        assert_eq!(out.status.code(), Some(1));
        let j = parse_single_json(&out);
        assert_eq!(j["exit_code"], 1);
        assert!(j["error"].as_str().unwrap().contains("Could not copy executable"));
        assert!(!has_stray_tmp(&bad_target));
        assert_eq!(snapshot_tree(&bad_target), bad_before);
        assert_eq!(snapshot_tree(&old_home), old_before);
        assert_eq!(env.read_os_state(), os_before);
    }
}

#[test]
fn test_init_hook_failures_and_uncreatable_folder_leave_pc_and_both_homes_unchanged() {
    // Test each hook failure: schedule, right-click, registry — for BOTH a new home
    // AND an existing home with an older exe (proving full rollback!).
    for (tag, fail_sched, fail_rc, fail_reg, expected_word) in [
        ("fail_schedule", true, false, false, "scheduled"),
        ("fail_rightclick", false, true, false, "right-click"),
        ("fail_registry", false, false, true, "HomePath"),
    ] {
        // A. Switching from OldHome to a brand-new folder
        {
            let env = InitTestEnv::new(tag);
            let old_home = env.root.join("OldHome");
            std::fs::create_dir_all(old_home.join(".lrgex")).unwrap();
            std::fs::write(old_home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
            std::fs::write(old_home.join("keep.dat"), b"keep").unwrap();

            let initial_os = OsState {
                home_path: Some(old_home.to_string_lossy().to_string()),
                task_registered: true,
                task_exe: Some(old_home.join("LRGEXRestore.exe").to_string_lossy().to_string()),
                task_interval: Some(60),
                right_click_enabled: true,
                right_click_exe: Some(old_home.join("LRGEXRestore.exe").to_string_lossy().to_string()),
                fail_registry: fail_reg,
                fail_schedule: fail_sched,
                fail_right_click: fail_rc,
            };
            env.write_os_state(&initial_os);

            let new_parent = env.root.join("NewCloud");
            std::fs::create_dir_all(&new_parent).unwrap();
            let old_before = snapshot_tree(&old_home);
            let new_before = snapshot_tree(&new_parent);

            // Text mode
            let out_txt = env.run(&["init", new_parent.to_str().unwrap(), "--yes"]);
            assert_eq!(out_txt.status.code(), Some(1), "tag={}", tag);
            assert_eq!(stdout_utf8(&out_txt), "", "tag={}", tag);
            assert!(
                stderr_utf8(&out_txt)
                    .to_lowercase()
                    .contains(&expected_word.to_lowercase()),
                "tag={} stderr={}",
                tag,
                stderr_utf8(&out_txt)
            );
            assert_eq!(env.read_os_state(), initial_os, "tag={} OS state must roll back", tag);
            assert_eq!(snapshot_tree(&old_home), old_before, "tag={} old home unchanged", tag);
            assert_eq!(snapshot_tree(&new_parent), new_before, "tag={} new dir must have no leftovers", tag);

            // JSON mode
            let out_j = env.run(&["init", new_parent.to_str().unwrap(), "--yes", "--json"]);
            assert_eq!(out_j.status.code(), Some(1), "tag={}", tag);
            let j = parse_single_json(&out_j);
            assert_eq!(j["exit_code"], 1);
            assert!(
                j["error"]
                    .as_str()
                    .unwrap()
                    .to_lowercase()
                    .contains(&expected_word.to_lowercase()),
                "tag={} json={}",
                tag,
                j
            );
            assert_eq!(env.read_os_state(), initial_os);
            assert_eq!(snapshot_tree(&old_home), old_before);
            assert_eq!(snapshot_tree(&new_parent), new_before);
        }

        // B. Reconnecting to an existing home with an older exe — rollback must restore old exe too!
        {
            let env = InitTestEnv::new(&format!("{}_existing", tag));
            let old_home = env.root.join("OldHome");
            std::fs::create_dir_all(old_home.join(".lrgex")).unwrap();
            std::fs::write(old_home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();

            let existing = env.root.join("ExistingOther");
            std::fs::create_dir_all(existing.join(".lrgex")).unwrap();
            std::fs::write(
                existing.join(".lrgex").join("junction-config.json"),
                r#"{"Junctions":[],"SyncIntervalMinutes":60,"ExcludedNames":[],"MaxVersions":2}"#,
            )
            .unwrap();
            write_version_patched_exe(&existing.join("LRGEXRestore.exe"), 1, 0);

            let initial_os = OsState {
                home_path: Some(old_home.to_string_lossy().to_string()),
                task_registered: true,
                task_exe: Some(old_home.join("LRGEXRestore.exe").to_string_lossy().to_string()),
                task_interval: Some(60),
                right_click_enabled: true,
                right_click_exe: Some(old_home.join("LRGEXRestore.exe").to_string_lossy().to_string()),
                fail_registry: fail_reg,
                fail_schedule: fail_sched,
                fail_right_click: fail_rc,
            };
            env.write_os_state(&initial_os);

            let old_before = snapshot_tree(&old_home);
            let existing_before = snapshot_tree(&existing);

            let out = env.run(&["init", existing.to_str().unwrap(), "--yes", "--json"]);
            assert_eq!(out.status.code(), Some(1), "tag={}", tag);
            assert_eq!(env.read_os_state(), initial_os, "tag={} OS state restored", tag);
            assert_eq!(snapshot_tree(&old_home), old_before);
            assert_eq!(
                snapshot_tree(&existing),
                existing_before,
                "tag={} existing home (including old exe and missing marker) must be byte-for-byte restored",
                tag
            );
        }
    }

    // Folder that cannot be created (parent path is a regular file) -> exit 1, nothing changed
    {
        let env = InitTestEnv::new("cannot_create");
        let old_home = env.root.join("OldHome");
        std::fs::create_dir_all(old_home.join(".lrgex")).unwrap();
        std::fs::write(old_home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        let initial_os = OsState {
            home_path: Some(old_home.to_string_lossy().to_string()),
            task_registered: true,
            task_exe: Some(old_home.join("LRGEXRestore.exe").to_string_lossy().to_string()),
            task_interval: Some(60),
            right_click_enabled: true,
            right_click_exe: Some(old_home.join("LRGEXRestore.exe").to_string_lossy().to_string()),
            ..OsState::default()
        };
        env.write_os_state(&initial_os);

        let blocker = env.root.join("blocker_file");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let bad_path = blocker.join("sub");
        let old_before = snapshot_tree(&old_home);

        for target in [&bad_path, &blocker] {
            let out = env.run(&["init", target.to_str().unwrap(), "--direct", "--yes"]);
            assert_eq!(out.status.code(), Some(1));
            assert_eq!(stdout_utf8(&out), "");
            assert!(stderr_utf8(&out).contains("Could not create home directory"));

            let out_j = env.run(&["init", target.to_str().unwrap(), "--direct", "--yes", "--json"]);
            assert_eq!(out_j.status.code(), Some(1));
            let j = parse_single_json(&out_j);
            assert_eq!(j["exit_code"], 1);
            assert!(j["error"].as_str().unwrap().contains("Could not create home directory"));

            assert_eq!(env.read_os_state(), initial_os);
            assert_eq!(snapshot_tree(&old_home), old_before);
            assert_eq!(std::fs::read(&blocker).unwrap(), b"not a directory");
        }
    }
}

#[test]
fn test_init_switch_no_schedule_no_rightclick_unreadable_and_rollback() {
    // 1. Switching from OldHome with --no-schedule --no-rightclick removes old task AND old right-click
    {
        let env = InitTestEnv::new("switch_remove_old_hooks");
        let old_home = env.root.join("OldHome");
        std::fs::create_dir_all(old_home.join(".lrgex")).unwrap();
        std::fs::write(old_home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        let old_exe = old_home.join("LRGEXRestore.exe").to_string_lossy().to_string();
        env.write_os_state(&OsState {
            home_path: Some(old_home.to_string_lossy().to_string()),
            task_registered: true,
            task_exe: Some(old_exe.clone()),
            task_interval: Some(60),
            right_click_enabled: true,
            right_click_exe: Some(old_exe),
            ..OsState::default()
        });

        let new_parent = env.root.join("NewCloud");
        std::fs::create_dir_all(&new_parent).unwrap();
        let out = env.run(&[
            "init",
            new_parent.to_str().unwrap(),
            "--no-schedule",
            "--no-rightclick",
            "--yes",
        ]);
        assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
        let txt = stdout_utf8(&out);
        assert!(
            txt.contains("opening the LRGEX Restore window turns the schedule on again"),
            "txt=\n{}",
            txt
        );

        let st = env.read_os_state();
        let expected_new = new_parent.join("LRGEX-Restore");
        assert!(same_path_ci(
            st.home_path.as_deref().unwrap(),
            &expected_new.to_string_lossy()
        ));
        assert!(!st.task_registered, "old scheduled task must be removed when switching with --no-schedule");
        assert!(st.task_exe.is_none());
        assert!(!st.right_click_enabled, "old right-click pointing to old home must be removed");
        assert!(st.right_click_exe.is_none());
    }

    // 2. Switching with --no-rightclick preserves an unrelated right-click entry NOT pointing to old home
    {
        let env = InitTestEnv::new("switch_keep_unrelated_rc");
        let old_home = env.root.join("OldHome");
        std::fs::create_dir_all(old_home.join(".lrgex")).unwrap();
        std::fs::write(old_home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        let other_exe = env.root.join("Elsewhere").join("LRGEXRestore.exe").to_string_lossy().to_string();
        env.write_os_state(&OsState {
            home_path: Some(old_home.to_string_lossy().to_string()),
            task_registered: true,
            task_exe: Some(old_home.join("LRGEXRestore.exe").to_string_lossy().to_string()),
            task_interval: Some(60),
            right_click_enabled: true,
            right_click_exe: Some(other_exe.clone()),
            ..OsState::default()
        });

        let new_parent = env.root.join("NewCloud");
        std::fs::create_dir_all(&new_parent).unwrap();
        let out = env.run(&[
            "init",
            new_parent.to_str().unwrap(),
            "--no-schedule",
            "--no-rightclick",
            "--yes",
            "--json",
        ]);
        assert_eq!(out.status.code(), Some(0));
        let st = env.read_os_state();
        assert!(!st.task_registered);
        assert!(st.right_click_enabled, "unrelated right-click must not be removed");
        assert_eq!(st.right_click_exe.as_deref(), Some(other_exe.as_str()));
    }

    // 3. Switching with --no-schedule --no-rightclick when registry fails rolls back BOTH removals
    {
        let env = InitTestEnv::new("switch_remove_rollback");
        let old_home = env.root.join("OldHome");
        std::fs::create_dir_all(old_home.join(".lrgex")).unwrap();
        std::fs::write(old_home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        let old_exe = old_home.join("LRGEXRestore.exe").to_string_lossy().to_string();
        let initial_os = OsState {
            home_path: Some(old_home.to_string_lossy().to_string()),
            task_registered: true,
            task_exe: Some(old_exe.clone()),
            task_interval: Some(60),
            right_click_enabled: true,
            right_click_exe: Some(old_exe),
            fail_registry: true,
            fail_schedule: false,
            fail_right_click: false,
        };
        env.write_os_state(&initial_os);

        let new_parent = env.root.join("NewCloud");
        std::fs::create_dir_all(&new_parent).unwrap();
        let old_before = snapshot_tree(&old_home);
        let new_before = snapshot_tree(&new_parent);

        let out = env.run(&[
            "init",
            new_parent.to_str().unwrap(),
            "--no-schedule",
            "--no-rightclick",
            "--yes",
            "--json",
        ]);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(
            env.read_os_state(),
            initial_os,
            "removed task and right-click must be restored when registry write fails"
        );
        assert_eq!(snapshot_tree(&old_home), old_before);
        assert_eq!(snapshot_tree(&new_parent), new_before);
    }

    // 4. Switching to an unreadable new home (damaged config OR backups-only) is REFUSED — exit 1, nothing changed!
    for kind in ["damaged", "backups_only"] {
        let env = InitTestEnv::new(&format!("switch_unreadable_{}", kind));
        let old_home = env.root.join("OldHome");
        std::fs::create_dir_all(old_home.join(".lrgex")).unwrap();
        std::fs::write(old_home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        let old_exe = old_home.join("LRGEXRestore.exe").to_string_lossy().to_string();
        let initial_os = OsState {
            home_path: Some(old_home.to_string_lossy().to_string()),
            task_registered: true,
            task_exe: Some(old_exe.clone()),
            task_interval: Some(60),
            right_click_enabled: true,
            right_click_exe: Some(old_exe),
            ..OsState::default()
        };
        env.write_os_state(&initial_os);

        let new_home = env.root.join("UnreadableNew");
        if kind == "damaged" {
            std::fs::create_dir_all(new_home.join(".lrgex")).unwrap();
            std::fs::write(new_home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
            std::fs::write(
                new_home.join(".lrgex").join("junction-config.json"),
                b"{broken-json",
            )
            .unwrap();
        } else {
            let bdir = new_home.join("backup").join("Saves_cafebabe");
            std::fs::create_dir_all(&bdir).unwrap();
            std::fs::write(bdir.join("Saves_cafebabe.tar.zst"), b"archive").unwrap();
        }

        let old_before = snapshot_tree(&old_home);
        let new_before = snapshot_tree(&new_home);

        // Text mode
        let out_txt = env.run(&["init", new_home.to_str().unwrap(), "--yes"]);
        assert_eq!(out_txt.status.code(), Some(1), "kind={}", kind);
        assert_eq!(stdout_utf8(&out_txt), "", "kind={}", kind);
        assert!(
            stderr_utf8(&out_txt).contains("Cannot switch"),
            "kind={} stderr={}",
            kind,
            stderr_utf8(&out_txt)
        );
        assert_eq!(env.read_os_state(), initial_os, "kind={} PC unchanged", kind);
        assert_eq!(snapshot_tree(&old_home), old_before, "kind={} old home unchanged", kind);
        assert_eq!(snapshot_tree(&new_home), new_before, "kind={} new home unchanged", kind);

        // JSON mode
        let out_j = env.run(&["init", new_home.to_str().unwrap(), "--yes", "--json"]);
        assert_eq!(out_j.status.code(), Some(1), "kind={}", kind);
        let j = parse_single_json(&out_j);
        assert_eq!(j["exit_code"], 1);
        assert!(j["error"].as_str().unwrap().contains("Cannot switch"));
        assert_eq!(env.read_os_state(), initial_os);
        assert_eq!(snapshot_tree(&old_home), old_before);
        assert_eq!(snapshot_tree(&new_home), new_before);
    }
}

#[test]
fn test_init_fresh_pc_half_finished_hook_failure_is_completely_undone() {
    // On a fresh PC (no prior home/task/right-click), the test seam simulates a
    // half-finished write inside the failing step itself. Every failure must undo
    // the half-written state back to the exact clean initial OsState!
    for (tag, fail_sched, fail_rc, fail_reg) in [
        ("fresh_half_sched", true, false, false),
        ("fresh_half_rc", false, true, false),
        ("fresh_half_reg", false, false, true),
    ] {
        let env = InitTestEnv::new(tag);
        let initial_os = OsState {
            home_path: None,
            task_registered: false,
            task_exe: None,
            task_interval: None,
            right_click_enabled: false,
            right_click_exe: None,
            fail_registry: fail_reg,
            fail_schedule: fail_sched,
            fail_right_click: fail_rc,
        };
        env.write_os_state(&initial_os);

        let target_parent = env.root.join("FreshTarget");
        std::fs::create_dir_all(&target_parent).unwrap();
        let before_tree = snapshot_tree(&target_parent);

        let out = env.run(&["init", target_parent.to_str().unwrap(), "--yes", "--json"]);
        assert_eq!(out.status.code(), Some(1), "tag={}", tag);
        let after_os = env.read_os_state();
        assert_eq!(
            after_os, initial_os,
            "tag={}: half-finished failed step must be undone back to exact initial state",
            tag
        );
        assert_eq!(snapshot_tree(&target_parent), before_tree, "tag={}", tag);
    }

    // Also test failing while removing old hooks during switch (--no-schedule / --no-rightclick)
    for (tag, fail_sched, fail_rc) in [
        ("switch_rm_sched_fail", true, false),
        ("switch_rm_rc_fail", false, true),
    ] {
        let env = InitTestEnv::new(tag);
        let old_home = env.root.join("OldHome");
        std::fs::create_dir_all(old_home.join(".lrgex")).unwrap();
        std::fs::write(old_home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        let old_exe = old_home.join("LRGEXRestore.exe").to_string_lossy().to_string();
        let initial_os = OsState {
            home_path: Some(old_home.to_string_lossy().to_string()),
            task_registered: true,
            task_exe: Some(old_exe.clone()),
            task_interval: Some(60),
            right_click_enabled: true,
            right_click_exe: Some(old_exe),
            fail_registry: false,
            fail_schedule: fail_sched,
            fail_right_click: fail_rc,
        };
        env.write_os_state(&initial_os);

        let new_parent = env.root.join("NewCloud");
        std::fs::create_dir_all(&new_parent).unwrap();
        let new_before = snapshot_tree(&new_parent);

        let out = env.run(&[
            "init",
            new_parent.to_str().unwrap(),
            "--no-schedule",
            "--no-rightclick",
            "--yes",
            "--json",
        ]);
        assert_eq!(out.status.code(), Some(1), "tag={}", tag);
        assert_eq!(
            env.read_os_state(),
            initial_os,
            "tag={}: failed hook removal must be undone back to exact prior state",
            tag
        );
        assert_eq!(snapshot_tree(&new_parent), new_before, "tag={}", tag);
    }
}

#[test]
fn test_init_refuses_when_lrgex_restore_home_env_is_set() {
    let env = InitTestEnv::new("env_home_refuse");
    let override_dir = env.root.join("EnvOverrideHome");
    let target_parent = env.root.join("ShouldNotInit");
    std::fs::create_dir_all(&override_dir).unwrap();
    std::fs::create_dir_all(&target_parent).unwrap();

    let target_before = snapshot_tree(&target_parent);
    let os_before = env.read_os_state();

    // Text mode with LRGEX_RESTORE_HOME set -> exit 1, clear error, zero files created
    let out_txt = Command::new(BIN)
        .args(["init", target_parent.to_str().unwrap(), "--yes"])
        .env("LRGEX_RESTORE_HOME", &override_dir)
        .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(out_txt.status.code(), Some(1));
    assert_eq!(stdout_utf8(&out_txt), "");
    assert!(
        stderr_utf8(&out_txt).contains("LRGEX_RESTORE_HOME"),
        "stderr={}",
        stderr_utf8(&out_txt)
    );
    assert_eq!(snapshot_tree(&target_parent), target_before);
    assert_eq!(env.read_os_state(), os_before);

    // JSON mode with LRGEX_RESTORE_HOME set (and even without LRGEX_TEST_OS_STATE) -> exit 1
    let out_j = Command::new(BIN)
        .args(["init", target_parent.to_str().unwrap(), "--yes", "--json"])
        .env("LRGEX_RESTORE_HOME", &override_dir)
        .env_remove("LRGEX_TEST_OS_STATE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(out_j.status.code(), Some(1));
    assert_eq!(stderr_utf8(&out_j), "");
    let j = parse_single_json(&out_j);
    assert_eq!(j["exit_code"], 1);
    assert!(j["error"].as_str().unwrap().contains("LRGEX_RESTORE_HOME"));
    assert_eq!(snapshot_tree(&target_parent), target_before);
}

/// `lr init` makes `lr` work: one PATH entry for the current home, also after a switch.
#[test]
fn test_init_puts_lr_in_path_once_and_a_switch_replaces_it() {
    let env = InitTestEnv::new("lr_path");
    let mut st: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&env.os_state_path).unwrap()).unwrap();
    st["user_path"] = r"C:\Tools;%USERPROFILE%\bin".into();
    std::fs::write(&env.os_state_path, st.to_string()).unwrap();
    let path = || -> String {
        let raw = std::fs::read_to_string(&env.os_state_path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        v["user_path"].as_str().unwrap().to_string()
    };
    for name in ["one", "one", "two"] {
        let home = env.root.join(name);
        std::fs::create_dir_all(&home).unwrap();
        let home = home.to_string_lossy().to_string();
        let out = env.run(&["init", &home, "--direct", "--yes"]);
        assert_eq!(out.status.code(), Some(0), "{}{}", stdout_utf8(&out), stderr_utf8(&out));
        assert_eq!(path(), format!(r"C:\Tools;%USERPROFILE%\bin;{home}"));
        assert!(Path::new(&home).join("lr.cmd").is_file());
    }
}

/// When `lr init <parent>` is run with `--yes` or `--json` and an existing backup folder
/// with another name lives deeper inside `<parent>`, it behaves as today AND includes a
/// note pointing to the backup folder that was found.
#[test]
fn test_init_yes_and_json_note_deeper_existing_backup_folder() {
    // 1. Text mode with --yes
    {
        let env = InitTestEnv::new("deeper_note_text");
        let parent = env.root.join("CloudRoot");
        let existing = parent.join("Personal").join("MyBackups");
        std::fs::create_dir_all(existing.join(".lrgex")).unwrap();
        std::fs::write(existing.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();

        let out = env.run(&["init", parent.to_str().unwrap(), "--yes"]);
        assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
        let text = stdout_utf8(&out);
        assert!(
            text.contains("Initialized new home:"),
            "must still initialize new home with --yes: {}",
            text
        );
        assert!(
            text.contains("Note:") && text.contains("MyBackups"),
            "must include a note with the found backup folder path: {}",
            text
        );
    }

    // 2. JSON mode with --yes --json
    {
        let env = InitTestEnv::new("deeper_note_json");
        let parent = env.root.join("CloudRoot");
        let existing = parent.join("Personal").join("MyBackups");
        std::fs::create_dir_all(existing.join(".lrgex")).unwrap();
        std::fs::write(existing.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();

        let out = env.run(&["init", parent.to_str().unwrap(), "--yes", "--json"]);
        assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
        let j = parse_single_json(&out);
        assert_eq!(j["reconnected"], false);
        let found = j["found_backup_folders"]
            .as_array()
            .expect("found_backup_folders array in JSON");
        assert_eq!(found.len(), 1);
        assert!(found[0].as_str().unwrap().ends_with("MyBackups"));
        assert!(j["found_backup_note"]
            .as_str()
            .unwrap()
            .contains("MyBackups"));
    }
}

#[test]
fn test_direct_exe_commands_on_unconnected_windows_protect_old_backup() {
    // Helper: build an isolated existing backup home with a copied LRGEXRestore.exe
    // and one already-backed-up folder (old Windows files).
    let make_existing_home = |tag: &str| {
        let env = InitTestEnv::new(tag);
        let home = env.root.join("CloudHome");
        let src = env.root.join("AppSaves");
        std::fs::create_dir_all(home.join(".lrgex")).unwrap();
        std::fs::write(home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("old.txt"), b"precious-old-windows").unwrap();
        let home_exe = home.join("LRGEXRestore.exe");
        std::fs::copy(BIN, &home_exe).unwrap();

        // Seed initial backup as "old Windows" (connected).
        env.write_os_state(&OsState {
            home_path: Some(home.to_string_lossy().to_string()),
            ..OsState::default()
        });
        let add_out = Command::new(&home_exe)
            .args(["add", src.to_str().unwrap(), "--no-ar"])
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("seed add");
        assert_eq!(add_out.status.code(), Some(0), "seed failed: {}", stderr_utf8(&add_out));

        // Format Windows: clear OS state (home_path = None), clear local state dir,
        // and replace folder with a new small file (reinstalled app before restore).
        let _ = std::fs::remove_dir_all(env.root.join(".lrgex-test-pc-state"));
        env.write_os_state(&OsState::default());
        std::fs::remove_dir_all(&src).unwrap();
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("fresh.ini"), b"new-small").unwrap();
        (env, home, home_exe, src)
    };

    // 1. Direct `LRGEXRestore.exe sync` inside backup folder on an unconnected Windows
    //    must connect via connect_home first and preserve "From before this Windows"!
    {
        let (env, home, home_exe, src) = make_existing_home("direct_sync");
        let out = Command::new(&home_exe)
            .args(["sync", "--json"])
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run direct sync");
        assert_eq!(
            out.status.code(),
            Some(0),
            "direct sync must succeed: stdout={} stderr={}",
            stdout_utf8(&out),
            stderr_utf8(&out)
        );
        assert!(
            env.read_os_state()
                .home_path
                .as_deref()
                .map(|p| same_path_ci(p, &home.to_string_lossy()))
                .unwrap_or(false),
            "direct sync on unconnected Windows must connect HomePath"
        );
        let ver_out = Command::new(&home_exe)
            .args(["versions", src.to_str().unwrap(), "--json"])
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .output()
            .unwrap();
        let vj = parse_single_json(&ver_out);
        let btw = vj["versions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["kind"] == "before_this_windows")
            .count();
        assert_eq!(btw, 1, "direct sync must preserve From before this Windows: {}", vj);
    }

    // 2. Direct `LRGEXRestore.exe -sync` on unconnected Windows must connect first and preserve!
    {
        let (env, home, home_exe, src) = make_existing_home("direct_legacy_sync");
        let out = Command::new(&home_exe)
            .arg("-sync")
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run direct -sync");
        assert_eq!(out.status.code(), Some(0), "stderr={}", stderr_utf8(&out));
        assert!(
            env.read_os_state()
                .home_path
                .as_deref()
                .map(|p| same_path_ci(p, &home.to_string_lossy()))
                .unwrap_or(false),
            "direct -sync on unconnected Windows must connect HomePath"
        );
        let ver_out = Command::new(&home_exe)
            .args(["versions", src.to_str().unwrap(), "--json"])
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .output()
            .unwrap();
        let vj = parse_single_json(&ver_out);
        let btw = vj["versions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["kind"] == "before_this_windows")
            .count();
        assert_eq!(btw, 1, "direct -sync must preserve From before this Windows: {}", vj);
    }

    // 3. Direct `LRGEXRestore.exe add` (re-adding a folder removed from the list whose
    //    backup already exists) on unconnected Windows must connect first and preserve!
    {
        let (env, home, home_exe, src) = make_existing_home("direct_add");
        // Remove from junction-config.json only (keeping backup/<key> intact) so `add` actually backs up.
        let cfg_p = home.join(".lrgex").join("junction-config.json");
        let empty_cfg = r#"{"Format":1,"Junctions":[],"SyncIntervalMinutes":1440,"ExcludedNames":[],"MaxVersions":2}"#;
        std::fs::write(&cfg_p, empty_cfg).unwrap();
        let _ = std::fs::remove_file(cfg_p.with_file_name("junction-config.json.bak"));

        let out = Command::new(&home_exe)
            .args(["add", src.to_str().unwrap(), "--json"])
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
        let ver_out = Command::new(&home_exe)
            .args(["versions", src.to_str().unwrap(), "--json"])
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .output()
            .unwrap();
        let vj = parse_single_json(&ver_out);
        let btw = vj["versions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["kind"] == "before_this_windows")
            .count();
        assert_eq!(btw, 1, "direct add on unconnected Windows must preserve From before this Windows: {}", vj);
    }

    // 4. Direct `LRGEXRestore.exe restore` on unconnected Windows connects, restores old files,
    //    and clears the key so later sync creates NO entry.
    {
        let (env, home, home_exe, src) = make_existing_home("direct_restore");
        let out = Command::new(&home_exe)
            .args(["restore", src.to_str().unwrap(), "--yes", "--json"])
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
        assert!(
            env.read_os_state()
                .home_path
                .as_deref()
                .map(|p| same_path_ci(p, &home.to_string_lossy()))
                .unwrap_or(false),
            "direct restore on unconnected Windows must connect HomePath"
        );
        assert_eq!(std::fs::read(src.join("old.txt")).unwrap(), b"precious-old-windows");
    }

    // 5. Direct `LRGEXRestore.exe sync` and `-sync` when connect_home FAILS (unwritable PC state):
    //    must fail (exit 1), show the error, and change NOTHING!
    {
        let (env, home, home_exe, src) = make_existing_home("direct_connect_fail");
        let blocking_file = env.root.join("blocked_state_dir");
        std::fs::write(&blocking_file, b"not-a-dir").unwrap();
        let backup_before = snapshot_tree(&home.join("backup"));

        let out = Command::new(&home_exe)
            .args(["sync", "--json"])
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .env("LRGEX_TEST_LOCAL_STATE_DIR", &blocking_file)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "sync must exit 1 when connect fails: stdout={}", stdout_utf8(&out));
        let j = parse_single_json(&out);
        assert!(j["error"].as_str().unwrap_or("").contains("list of existing backups"), "json={}", j);
        assert!(env.read_os_state().home_path.is_none(), "HomePath must remain unset");
        assert_eq!(snapshot_tree(&home.join("backup")), backup_before, "backup must be untouched");

        let legacy_out = Command::new(&home_exe)
            .arg("-sync")
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .env("LRGEX_TEST_LOCAL_STATE_DIR", &blocking_file)
            .output()
            .unwrap();
        assert_eq!(legacy_out.status.code(), Some(1), "-sync must exit 1 when connect fails");
        assert!(env.read_os_state().home_path.is_none());
        assert_eq!(snapshot_tree(&home.join("backup")), backup_before);
        let _ = src;
    }
}

#[test]
fn test_hole_e_already_connected_locked_or_unwritable_ids_never_block_sync() {
    use std::os::windows::fs::OpenOptionsExt;

    let setup_connected = |tag: &str| {
        let env = InitTestEnv::new(tag);
        let home = env.root.join("ConnectedHome");
        let src = env.root.join("MyFolder");
        std::fs::create_dir_all(home.join(".lrgex")).unwrap();
        std::fs::write(home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("v1.txt"), b"initial").unwrap();
        let home_exe = home.join("LRGEXRestore.exe");
        std::fs::copy(BIN, &home_exe).unwrap();

        env.write_os_state(&OsState {
            home_path: Some(home.to_string_lossy().to_string()),
            ..OsState::default()
        });
        let seed = Command::new(&home_exe)
            .args(["add", src.to_str().unwrap(), "--no-ar"])
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .output()
            .unwrap();
        assert_eq!(seed.status.code(), Some(0), "seed failed: {}", stderr_utf8(&seed));
        (env, home, home_exe, src)
    };

    // 1. `.lrgex\home-id` locked exclusively -> `-sync` MUST still back up and exit 0.
    {
        let (env, home, home_exe, src) = setup_connected("hole_e_locked_home_id");
        let hid_path = home.join(".lrgex").join("home-id");
        assert!(hid_path.is_file());
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&hid_path)
            .expect("lock home-id exclusively");

        std::fs::write(src.join("new_day.txt"), b"must-be-backed-up").unwrap();
        let out = Command::new(&home_exe)
            .arg("-sync")
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "already-connected -sync must exit 0 even when home-id is locked: stderr={}",
            stderr_utf8(&out)
        );
    }

    // 2. `.lrgex\home-id` cannot be read or created (replaced by a directory) -> `-sync` MUST exit 0.
    {
        let (env, home, home_exe, src) = setup_connected("hole_e_dir_home_id");
        let hid_path = home.join(".lrgex").join("home-id");
        std::fs::remove_file(&hid_path).unwrap();
        std::fs::create_dir(&hid_path).unwrap();

        std::fs::write(src.join("new_day.txt"), b"must-be-backed-up-2").unwrap();
        let out = Command::new(&home_exe)
            .arg("-sync")
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "already-connected -sync must exit 0 even when home-id cannot be created: stderr={}",
            stderr_utf8(&out)
        );
    }

    // 3. Local state folder not writable (file blocking dir) + fail_registry (must NOT rewrite HomePath)
    //    -> `-sync` MUST still back up and exit 0.
    {
        let (env, home, home_exe, src) = setup_connected("hole_e_unwritable_local");
        let blocked = env.root.join("blocked_local_state");
        std::fs::write(&blocked, b"not-a-dir").unwrap();
        env.write_os_state(&OsState {
            home_path: Some(home.to_string_lossy().to_string()),
            fail_registry: true, // proves HomePath is NOT written again when already right!
            ..OsState::default()
        });

        std::fs::write(src.join("new_day.txt"), b"must-be-backed-up-3").unwrap();
        let out = Command::new(&home_exe)
            .arg("-sync")
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .env("LRGEX_TEST_LOCAL_STATE_DIR", &blocked)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "already-connected -sync must exit 0 when local state dir is unwritable and never rewrite HomePath: stderr={}",
            stderr_utf8(&out)
        );
    }
}

#[test]
fn test_hole_f_command_on_another_folder_never_switches_home() {
    let make_usb_copy = |tag: &str, connected_home: String| {
        let env = InitTestEnv::new(tag);
        let usb = env.root.join("UsbOldCopy");
        let src = env.root.join("UsbFolder");
        std::fs::create_dir_all(usb.join(".lrgex")).unwrap();
        std::fs::write(usb.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("usb.txt"), b"usb-v1").unwrap();
        let usb_exe = usb.join("LRGEXRestore.exe");
        std::fs::copy(BIN, &usb_exe).unwrap();

        // Seed UsbOldCopy while temporarily pointing seam at usb, then switch seam to connected_home.
        env.write_os_state(&OsState {
            home_path: Some(usb.to_string_lossy().to_string()),
            ..OsState::default()
        });
        let seed = Command::new(&usb_exe)
            .args(["add", src.to_str().unwrap(), "--no-ar"])
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .output()
            .unwrap();
        assert_eq!(seed.status.code(), Some(0));

        env.write_os_state(&OsState {
            home_path: Some(connected_home),
            ..OsState::default()
        });
        std::fs::write(src.join("usb.txt"), b"usb-v2").unwrap();
        (env, usb, usb_exe, src)
    };

    // Test BOTH when HomeA exists on disk AND when HomeA is unreachable (disconnected drive Z:).
    for (tag, unreachable) in [("hole_f_reachable", false), ("hole_f_unreachable", true)] {
        let home_a_holder = InitTestEnv::new(&format!("{}_a", tag));
        let home_a = if unreachable {
            r"Z:\OfflineDrive\RealBackupHome".to_string()
        } else {
            let p = home_a_holder.root.join("RealBackupHome");
            std::fs::create_dir_all(p.join(".lrgex")).unwrap();
            std::fs::write(p.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
            p.to_string_lossy().to_string()
        };

        let (env, usb, usb_exe, src) = make_usb_copy(tag, home_a.clone());
        let usb_backup_before = snapshot_tree(&usb.join("backup"));

        // 1. Mutating CLI commands (`sync`, `add`, `restore`) must STOP with exit 2,
        //    change NOTHING, name HomeA, and explain how to switch (`lr init` / window).
        for args in [
            vec!["sync"],
            vec!["add", src.to_str().unwrap()],
            vec!["restore", src.to_str().unwrap(), "--yes"],
        ] {
            let out = Command::new(&usb_exe)
                .args(&args)
                .env_remove("LRGEX_RESTORE_HOME")
                .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
                .output()
                .unwrap();
            assert_eq!(
                out.status.code(),
                Some(2),
                "{:?} on another backup folder must exit 2 (usage), got {:?}: stdout={} stderr={}",
                args,
                out.status.code(),
                stdout_utf8(&out),
                stderr_utf8(&out)
            );
            let err = stderr_utf8(&out);
            assert!(
                err.contains(&home_a) && err.contains("lr init"),
                "error must name connected home '{}' and mention lr init: {}",
                home_a,
                err
            );
            assert_eq!(
                env.read_os_state().home_path.as_deref(),
                Some(home_a.as_str()),
                "HomePath must NOT switch"
            );
            assert_eq!(
                snapshot_tree(&usb.join("backup")),
                usb_backup_before,
                "USB backup must NOT be modified"
            );
        }

        // 2. Read-only CLI commands (`status`, `list`) stay working as today and never switch HomePath.
        let st_out = Command::new(&usb_exe)
            .args(["status", "--json"])
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .output()
            .unwrap();
        assert_eq!(st_out.status.code(), Some(0));
        assert_eq!(env.read_os_state().home_path.as_deref(), Some(home_a.as_str()));

        // 3. Legacy `-sync` and `-autorestore` must NOT switch HomePath (same as on dev).
        for flag in ["-sync", "-autorestore"] {
            let out = Command::new(&usb_exe)
                .arg(flag)
                .env_remove("LRGEX_RESTORE_HOME")
                .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(0), "{} stderr={}", flag, stderr_utf8(&out));
            assert_eq!(
                env.read_os_state().home_path.as_deref(),
                Some(home_a.as_str()),
                "legacy {} must NOT switch HomePath",
                flag
            );
        }
    }

    // 4. Same folder written differently (different case + trailing slash + 8.3 short name)
    //    MUST be recognized as the SAME folder and succeed (exit 0).
    {
        let env = InitTestEnv::new("hole_f_same_variants");
        let home = env.root.join("Long Backup Folder Name");
        let src = env.root.join("FolderS");
        std::fs::create_dir_all(home.join(".lrgex")).unwrap();
        std::fs::write(home.join(".lrgex").join("home"), "LRGEX Restore Home").unwrap();
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), b"v1").unwrap();
        let home_exe = home.join("LRGEXRestore.exe");
        std::fs::copy(BIN, &home_exe).unwrap();

        // Store HomePath in DIFFERENT case + trailing slash!
        let alt_case_trailing = format!("{}\\", home.to_string_lossy().to_uppercase());
        env.write_os_state(&OsState {
            home_path: Some(alt_case_trailing),
            ..OsState::default()
        });
        let out = Command::new(&home_exe)
            .args(["add", src.to_str().unwrap(), "--no-ar"])
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "different case + trailing slash must count as same folder: stderr={}",
            stderr_utf8(&out)
        );

        // Also test 8.3 short name (when enabled on this volume) + forward slashes!
        #[cfg(windows)]
        {
            use std::os::windows::ffi::{OsStrExt, OsStringExt};
            use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
            let wide: Vec<u16> = home
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let mut sbuf = vec![0u16; 4096];
            let slen = unsafe {
                GetShortPathNameW(wide.as_ptr(), sbuf.as_mut_ptr(), sbuf.len() as u32)
            };
            let alt_path = if slen > 0 && (slen as usize) < sbuf.len() {
                std::ffi::OsString::from_wide(&sbuf[..slen as usize])
                    .to_string_lossy()
                    .replace('\\', "/")
            } else {
                home.to_string_lossy().replace('\\', "/")
            };
            env.write_os_state(&OsState {
                home_path: Some(alt_path.clone()),
                ..OsState::default()
            });
            let out2 = Command::new(&home_exe)
                .args(["sync"])
                .env_remove("LRGEX_RESTORE_HOME")
                .env("LRGEX_TEST_OS_STATE", &env.os_state_path)
                .output()
                .unwrap();
            assert_eq!(
                out2.status.code(),
                Some(0),
                "short/forward-slash HomePath '{}' must count as same folder: stderr={}",
                alt_path,
                stderr_utf8(&out2)
            );
        }
    }
}
