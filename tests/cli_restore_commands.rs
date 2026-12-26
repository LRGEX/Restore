//! Integration tests for Step 5b CLI restore commands (`restore` and
//! `versions restore`) running the real `LRGEXRestore.exe` binary with piped
//! stdio against isolated temporary homes. Every test verifies file trees
//! byte-for-byte before and after restore/failure.

#![cfg(windows)]

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_LRGEXRestore");
const NOT_INIT_MSG: &str = "Run 'lr init <backup-folder>' or open LRGEX Restore.";

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
static GLOBAL_LOCK_COORD: std::sync::RwLock<()> = std::sync::RwLock::new(());

struct TempCliEnv {
    root: PathBuf,
    home: PathBuf,
    sources: PathBuf,
}

impl TempCliEnv {
    fn new(tag: &str, init_home: bool) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "lrgex_cli5b_{}_{}_{}",
            tag,
            std::process::id(),
            seq
        ));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let sources = root.join("sources");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&sources).unwrap();
        if init_home {
            let lrgex = home.join(".lrgex");
            std::fs::create_dir_all(&lrgex).unwrap();
            std::fs::write(lrgex.join("home"), "").unwrap();
        }
        Self {
            root,
            home,
            sources,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(args)
            .env("LRGEX_RESTORE_HOME", &self.home)
            .env("LRGEX_TEST_SCAN_PROFILE", self.root.join("scan_profile"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("spawn LRGEXRestore.exe")
    }

    fn run_with_env(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut c = Command::new(BIN);
        c.args(args)
            .env("LRGEX_RESTORE_HOME", &self.home)
            .env("LRGEX_TEST_SCAN_PROFILE", self.root.join("scan_profile"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in extra {
            c.env(k, v);
        }
        c.output().expect("spawn LRGEXRestore.exe")
    }

    fn write_config(&self, value: &Value) {
        let path = self.home.join(".lrgex").join("junction-config.json");
        std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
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

/// Capture every file under `dir` as `relative_path -> exact bytes`.
fn snapshot_tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        if let Ok(entries) = std::fs::read_dir(cur) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    walk(base, &p, out);
                } else if p.is_file() {
                    let rel = p
                        .strip_prefix(base)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    let bytes = std::fs::read(&p).expect("read file for tree snapshot");
                    out.insert(rel, bytes);
                }
            }
        }
    }
    let mut map = BTreeMap::new();
    if dir.exists() {
        walk(dir, dir, &mut map);
    }
    map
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
            assert!(r == WAIT_OBJECT_0 || r == WAIT_ABANDONED_0);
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
fn test_restore_missing_empty_changed_extra_and_arabic_with_spaces_text_and_json() {
    let _shared = GLOBAL_LOCK_COORD.read().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("restore_happy", true);

    let folder = env.sources.join("ملفات الحفظ 2026");
    std::fs::create_dir_all(folder.join("sub dir")).unwrap();
    std::fs::write(folder.join("slot1.sav"), b"original-save-v1").unwrap();
    std::fs::write(folder.join("sub dir").join("ملف.dat"), "محتوى أصلي".as_bytes()).unwrap();
    let expected_v1 = snapshot_tree(&folder);
    let folder_s = folder.to_string_lossy().to_string();

    assert_eq!(env.run(&["add", &folder_s, "--quiet"]).status.code(), Some(0));

    // 1. Missing folder -> restores WITHOUT --yes (text)
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(!folder.exists());
    let out = env.run(&["restore", "ملفات الحفظ 2026", "--quiet"]);
    assert_eq!(out.status.code(), Some(0), "out={}\nerr={}", stdout_utf8(&out), stderr_utf8(&out));
    assert!(stdout_utf8(&out).contains("ملفات الحفظ 2026"));
    assert_eq!(snapshot_tree(&folder), expected_v1);

    // 2. Empty folder -> restores WITHOUT --yes (JSON)
    std::fs::remove_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    let out = env.run(&["restore", "ملفات الحفظ 2026", "--json"]);
    assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
    assert_eq!(stderr_utf8(&out), "");
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 0);
    assert_eq!(j["ok_count"], 1);
    assert_eq!(j["skipped_count"], 0);
    assert_eq!(j["fail_count"], 0);
    assert_eq!(j["results"][0]["name"], "ملفات الحفظ 2026");
    assert_eq!(snapshot_tree(&folder), expected_v1);

    // 3. Non-empty folder with changed AND extra files:
    //    - Without --yes in non-TTY -> exit 2, lists full path, warns files will be lost, touches NOTHING!
    std::fs::write(folder.join("slot1.sav"), b"modified-local-data").unwrap();
    std::fs::write(folder.join("extra_unbacked.txt"), b"extra-file").unwrap();
    let dirty_before = snapshot_tree(&folder);
    let folder_long = win32_long_path(&folder);

    let out = env.run(&["restore", "ملفات الحفظ 2026"]);
    assert_eq!(out.status.code(), Some(2));
    let err = stderr_utf8(&out);
    assert!(err.contains(&folder_long), "prompt must include full path:\n{}", err);
    assert!(err.contains("Before restore") || err.contains("overwrite"));
    assert!(err.contains("--yes"));
    assert_eq!(snapshot_tree(&folder), dirty_before, "exit 2 must touch nothing");

    let out = env.run(&["restore", "ملفات الحفظ 2026", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 2);
    assert!(j["error"].as_str().unwrap().contains(&folder_long));
    assert_eq!(snapshot_tree(&folder), dirty_before, "JSON exit 2 must touch nothing");

    //    - With --yes -> normal folder: backup v1 restored, PC-only extra_unbacked.txt STAYS,
    //      and the replaced slot1.sav is kept in "Before restore"!
    let out = env.run(&["restore", "ملفات الحفظ 2026", "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
    let rj = parse_single_json(&out);
    assert_eq!(rj["ok_count"], 1);
    assert_eq!(rj["total_kept_files"], 1);
    let mut expected_merged = expected_v1.clone();
    expected_merged.insert("extra_unbacked.txt".into(), b"extra-file".to_vec());
    assert_eq!(snapshot_tree(&folder), expected_merged);
    assert_eq!(std::fs::read(folder.join("extra_unbacked.txt")).unwrap(), b"extra-file");
    // Remove extra_unbacked.txt before step 4 so v2 snapshot compares cleanly against expected_v1.
    std::fs::remove_file(folder.join("extra_unbacked.txt")).unwrap();

    // 4. Older version by exact ID (v2 sync creates snapshot of v1, then restore v1 by ID)
    std::fs::write(folder.join("slot1.sav"), b"newer-save-v2-longer").unwrap();
    std::fs::write(folder.join("v2_only.sav"), b"only-in-v2").unwrap();
    let expected_v2 = snapshot_tree(&folder);
    assert_eq!(env.run(&["sync", "ملفات الحفظ 2026", "--force", "--quiet"]).status.code(), Some(0));

    let vers_j = parse_single_json(&env.run(&["versions", "ملفات الحفظ 2026", "--json"]));
    let normal_v1 = vers_j["versions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| !v["is_before_restore"].as_bool().unwrap_or(false))
        .expect("normal v1 snapshot");
    let v1_id = normal_v1["id"].as_str().unwrap().to_string();
    let v1_display = normal_v1["display"].as_str().unwrap().to_string();

    // Wrong version ID AND display-only timestamp exit 1 BEFORE asking and touch nothing
    for bad_id in ["99999999_999999", v1_display.as_str()] {
        let out = env.run(&["versions", "restore", "ملفات الحفظ 2026", bad_id]);
        assert_eq!(out.status.code(), Some(1), "bad_id={}", bad_id);
        assert!(stderr_utf8(&out).contains(&v1_id), "must list valid IDs: {}", stderr_utf8(&out));
        assert_eq!(snapshot_tree(&folder), expected_v2);

        let out = env.run(&["versions", "restore", "ملفات الحفظ 2026", bad_id, "--json"]);
        assert_eq!(out.status.code(), Some(1), "bad_id json={}", bad_id);
        let j = parse_single_json(&out);
        assert_eq!(j["exit_code"], 1);
        assert!(j["error"].as_str().unwrap().contains(&v1_id));
        assert_eq!(snapshot_tree(&folder), expected_v2);
    }

    // No --yes on non-empty destination -> exit 2 (text & JSON), touches nothing
    let out = env.run(&["versions", "restore", "ملفات الحفظ 2026", &v1_id]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr_utf8(&out).contains(&folder_long));
    assert!(stderr_utf8(&out).contains("--yes"));
    assert_eq!(snapshot_tree(&folder), expected_v2);

    let out = env.run(&["versions", "restore", "ملفات الحفظ 2026", &v1_id, "--json"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(parse_single_json(&out)["exit_code"], 2);
    assert_eq!(snapshot_tree(&folder), expected_v2);

    // With --yes -> restores exact v1 bytes (text & JSON)
    let out = env.run(&["versions", "restore", "ملفات الحفظ 2026", &v1_id, "--yes"]);
    assert_eq!(out.status.code(), Some(0), "err={}", stderr_utf8(&out));
    assert!(stdout_utf8(&out).contains(&v1_id));
    assert_eq!(snapshot_tree(&folder), expected_v1);

    // Missing destination on versions restore -> works WITHOUT --yes (JSON)
    std::fs::remove_dir_all(&folder).unwrap();
    let out = env.run(&["versions", "restore", "ملفات الحفظ 2026", &v1_id, "--json"]);
    assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 0);
    assert_eq!(j["version_id"], v1_id);
    assert_eq!(snapshot_tree(&folder), expected_v1);
}

#[test]
fn test_restore_all_partial_failure_and_usage_errors() {
    let _shared = GLOBAL_LOCK_COORD.read().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("restore_all_partial", true);

    let good = env.sources.join("GoodOne");
    let nobak = env.sources.join("NoBackupOne");
    std::fs::create_dir_all(&good).unwrap();
    std::fs::create_dir_all(&nobak).unwrap();
    std::fs::write(good.join("a.sav"), b"good-v1").unwrap();
    std::fs::write(nobak.join("local.sav"), b"keep-me-intact").unwrap();
    let expected_good = snapshot_tree(&good);
    let expected_nobak = snapshot_tree(&nobak);

    assert_eq!(env.run(&["add", &good.to_string_lossy(), "--quiet"]).status.code(), Some(0));
    assert_eq!(env.run(&["add", &nobak.to_string_lossy(), "--no-sync"]).status.code(), Some(0));

    // --all + target together, or neither -> exit 2 (text & JSON)
    for bad in [
        &["restore"][..],
        &["restore", "--all", "GoodOne"][..],
        &["restore", "GoodOne", "--all"][..],
    ] {
        let out = env.run(bad);
        assert_eq!(out.status.code(), Some(2), "text bad={:?}", bad);
        let mut ja = bad.to_vec();
        ja.push("--json");
        let out = env.run(&ja);
        assert_eq!(out.status.code(), Some(2), "json bad={:?}", ja);
        assert_eq!(parse_single_json(&out)["exit_code"], 2);
    }

    // Mutate GoodOne, run `restore --all --yes`: GoodOne restored, NoBackupOne skipped -> exit 1!
    std::fs::write(good.join("a.sav"), b"corrupted").unwrap();
    let good_long = win32_long_path(&good);
    let nobak_long = win32_long_path(&nobak);

    let out = env.run(&["restore", "--all", "--yes", "--quiet"]);
    assert_eq!(out.status.code(), Some(1), "partial --all must exit 1");
    let txt = stdout_utf8(&out);
    assert!(txt.contains(&good_long), "text must name full path of GoodOne:\n{}", txt);
    assert!(txt.contains(&nobak_long), "text must name full path of NoBackupOne:\n{}", txt);
    assert!(txt.contains("backup missing"), "text must give skip reason:\n{}", txt);
    assert_eq!(snapshot_tree(&good), expected_good, "GoodOne must be restored cleanly");
    assert_eq!(snapshot_tree(&nobak), expected_nobak, "NoBackupOne must be untouched");

    // Same in JSON
    std::fs::write(good.join("a.sav"), b"corrupted-again").unwrap();
    let out = env.run(&["restore", "--all", "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 1);
    assert_eq!(j["ok_count"], 1);
    assert_eq!(j["skipped_count"], 1);
    assert_eq!(j["precheck_skipped"][0]["path"], nobak_long);
    assert_eq!(j["precheck_skipped"][0]["reason"], "backup missing");
    assert_eq!(j["results"][0]["path"], good_long);
    assert_eq!(j["results"][0]["ok"], true);
    assert_eq!(snapshot_tree(&good), expected_good);
    assert_eq!(snapshot_tree(&nobak), expected_nobak);
}

#[test]
fn test_restore_same_folder_name_twice_and_folder_literally_named_restore() {
    let _shared = GLOBAL_LOCK_COORD.read().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("same_and_named_restore", true);

    // 1. Two folders with the same name (`Saves`)
    let a = env.sources.join("GameA").join("Saves");
    let b = env.sources.join("GameB").join("Saves");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("a.sav"), b"game-a-v1").unwrap();
    std::fs::write(b.join("b.sav"), b"game-b-v1").unwrap();
    let exp_a = snapshot_tree(&a);
    assert_eq!(env.run(&["add", &a.to_string_lossy(), "--quiet"]).status.code(), Some(0));
    assert_eq!(env.run(&["add", &b.to_string_lossy(), "--quiet"]).status.code(), Some(0));

    std::fs::write(a.join("a.sav"), b"game-a-dirty").unwrap();
    std::fs::write(b.join("b.sav"), b"game-b-dirty").unwrap();
    let dirty_a = snapshot_tree(&a);
    let dirty_b = snapshot_tree(&b);
    let a_long = win32_long_path(&a);
    let b_long = win32_long_path(&b);

    // Ambiguous name exits 1 listing BOTH full paths, touching NEITHER
    for case in [
        &["restore", "Saves", "--yes"][..],
        &["versions", "restore", "Saves", "20260101_000000", "--yes"][..],
    ] {
        let out = env.run(case);
        assert_eq!(out.status.code(), Some(1), "text case={:?}", case);
        let err = stderr_utf8(&out);
        assert!(err.contains(&a_long) && err.contains(&b_long), "err={}", err);

        let mut ja = case.to_vec();
        ja.push("--json");
        let out = env.run(&ja);
        assert_eq!(out.status.code(), Some(1), "json case={:?}", ja);
        let je = parse_single_json(&out)["error"].as_str().unwrap().to_string();
        assert!(je.contains(&a_long) && je.contains(&b_long), "je={}", je);
    }
    assert_eq!(snapshot_tree(&a), dirty_a);
    assert_eq!(snapshot_tree(&b), dirty_b);

    // Full path disambiguates and restores ONLY GameA\Saves
    let out = env.run(&["restore", &a_long, "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(snapshot_tree(&a), exp_a);
    assert_eq!(snapshot_tree(&b), dirty_b, "GameB\\Saves must remain untouched");

    // 2. Folder literally named `restore`!
    let named_restore = env.sources.join("restore");
    std::fs::create_dir_all(&named_restore).unwrap();
    std::fs::write(named_restore.join("slot.sav"), b"restore-folder-v1").unwrap();
    let exp_r1 = snapshot_tree(&named_restore);
    assert_eq!(
        env.run(&["add", &named_restore.to_string_lossy(), "--quiet"]).status.code(),
        Some(0)
    );
    std::fs::write(named_restore.join("slot.sav"), b"restore-folder-v2-longer").unwrap();
    let exp_r2 = snapshot_tree(&named_restore);
    assert_eq!(
        env.run(&["sync", "restore", "--force", "--quiet"]).status.code(),
        Some(0)
    );

    // `lr versions restore` lists versions of the folder named `restore` (NOT a usage error!)
    let out = env.run(&["versions", "restore", "--json"]);
    assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
    let j = parse_single_json(&out);
    assert_eq!(j["name"], "restore");
    assert_eq!(j["count"], 1);
    let r_v1_id = j["versions"][0]["id"].as_str().unwrap().to_string();

    // `lr versions -- restore` also works
    let out = env.run(&["versions", "--", "restore"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout_utf8(&out).contains(&r_v1_id));

    // `lr versions restore restore <v1_id> --yes` restores v1 of folder `restore`
    let out = env.run(&["versions", "restore", "restore", &r_v1_id, "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
    assert_eq!(snapshot_tree(&named_restore), exp_r1);

    // `lr restore restore --yes` restores latest (v2) of folder `restore`
    let out = env.run(&["restore", "restore", "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(0), "stdout={}", stdout_utf8(&out));
    assert_eq!(snapshot_tree(&named_restore), exp_r2);
}

#[test]
fn test_restore_failures_leave_customer_folder_byte_for_byte_identical() {
    let _exclusive = GLOBAL_LOCK_COORD.write().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("restore_failures_safe", true);

    // 1. Folder with backup + v1 snapshot
    let src = env.sources.join("PreciousSaves");
    std::fs::create_dir_all(src.join("nested")).unwrap();
    std::fs::write(src.join("main.sav"), b"v1-bytes").unwrap();
    std::fs::write(src.join("nested").join("sub.sav"), b"v1-sub").unwrap();
    assert_eq!(env.run(&["add", &src.to_string_lossy(), "--quiet"]).status.code(), Some(0));

    std::fs::write(src.join("main.sav"), b"v2-bytes-longer").unwrap();
    assert_eq!(env.run(&["sync", "PreciousSaves", "--force", "--quiet"]).status.code(), Some(0));
    let v1_id = parse_single_json(&env.run(&["versions", "PreciousSaves", "--json"]))["versions"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Modify local files to represent current customer data that MUST survive every failed restore!
    std::fs::write(src.join("main.sav"), b"CUSTOMER-CURRENT-DATA").unwrap();
    std::fs::write(src.join("nested").join("sub.sav"), b"CUSTOMER-SUB-DATA").unwrap();
    std::fs::write(src.join("customer_only.txt"), b"DO-NOT-LOSE-ME").unwrap();
    let before = snapshot_tree(&src);

    // 1a. Lock held by another operation -> exit 1 (text & JSON), customer folder identical
    {
        let (release_tx, handle) = hold_global_pair_lock();
        for case in [
            &["restore", "PreciousSaves", "--yes", "--quiet"][..],
            &["restore", "PreciousSaves", "--yes", "--json"][..],
            &["versions", "restore", "PreciousSaves", &v1_id, "--yes"][..],
            &["versions", "restore", "PreciousSaves", &v1_id, "--yes", "--json"][..],
        ] {
            let out = env.run_with_env(case, &[("LRGEX_TEST_LOCK_TIMEOUT_MS", "250")]);
            assert_eq!(out.status.code(), Some(1), "lock case={:?}", case);
        }
        drop(release_tx);
        handle.join().unwrap();
        assert_eq!(snapshot_tree(&src), before, "lock failure must leave folder identical");
    }

    // 1b. Locked file inside destination -> exit 1 (text & JSON), customer folder identical!
    {
        use std::os::windows::fs::OpenOptionsExt;
        let locked_file = src.join("main.sav");
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked_file)
            .expect("lock destination file exclusively");

        let out = env.run(&["restore", "PreciousSaves", "--yes", "--quiet"]);
        assert_eq!(out.status.code(), Some(1));
        let out = env.run(&["restore", "PreciousSaves", "--yes", "--json"]);
        assert_eq!(out.status.code(), Some(1));
        let rj = parse_single_json(&out);
        assert_eq!(rj["fail_count"], 1);
        let msg = rj["results"][0]["message"].as_str().unwrap_or("");
        assert!(
            msg.starts_with("could not save 'main.sav' before the restore: "),
            "unexpected locked-file restore message: {}",
            msg
        );
        assert!(
            !msg.contains("Before restore") && !msg.contains("could not keep existing files"),
            "locked-file message must not use old or repeated wording: {}",
            msg
        );

        let out = env.run(&["versions", "restore", "PreciousSaves", &v1_id, "--yes"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(
            stderr_utf8(&out).contains("could not save 'main.sav' before the restore: "),
            "stderr={}",
            stderr_utf8(&out)
        );
        let out = env.run(&["versions", "restore", "PreciousSaves", &v1_id, "--yes", "--json"]);
        assert_eq!(out.status.code(), Some(1));
        let vrj = parse_single_json(&out);
        assert_eq!(vrj["exit_code"], 1);
        assert!(
            vrj["error"]
                .as_str()
                .unwrap_or("")
                .starts_with("could not save 'main.sav' before the restore: "),
            "vrj={}",
            vrj
        );

        drop(lock);
        assert_eq!(snapshot_tree(&src), before, "locked dest failure must leave EVERY file identical");
    }

    // 1c. Damaged backup archive (corrupt magic bytes AND valid zstd header + corrupt body)
    let backup_dir = std::fs::read_dir(env.home.join("backup"))
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("PreciousSaves_"))
        .unwrap()
        .path();
    let archive = std::fs::read_dir(&backup_dir)
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().ends_with(".tar.zst"))
        .unwrap()
        .path();

    // Corrupt magic bytes -> pre-check aborts, exit 1, customer folder identical
    std::fs::write(&archive, b"not-a-zstd-file").unwrap();
    let out = env.run(&["restore", "PreciousSaves", "--yes", "--quiet"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout_utf8(&out).contains("This backup is damaged. Nothing was changed. Try an older version."));
    let out = env.run(&["restore", "PreciousSaves", "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(parse_single_json(&out)["aborted"], true);
    assert_eq!(snapshot_tree(&src), before, "corrupt header failure must leave folder identical");

    // Valid zstd magic bytes + corrupt body -> unpack fails, exit 1, customer folder identical
    std::fs::write(&archive, [0x28u8, 0xb5, 0x2f, 0xfd, 0xde, 0xad, 0xbe, 0xef]).unwrap();
    let out = env.run(&["restore", "PreciousSaves", "--yes", "--quiet"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout_utf8(&out).contains("This backup is damaged. Nothing was changed. Try an older version."));
    let out = env.run(&["restore", "PreciousSaves", "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(parse_single_json(&out)["fail_count"], 1);
    assert_eq!(snapshot_tree(&src), before, "corrupt payload failure must leave folder identical");

    // 1d. Damaged snapshot archive on `versions restore` -> exit 1, customer folder identical
    let ver_root = std::fs::read_dir(env.home.join("_versions"))
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("PreciousSaves_"))
        .unwrap()
        .path()
        .join(&v1_id);
    let snap_arch = std::fs::read_dir(&ver_root)
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().ends_with(".tar.zst"))
        .unwrap()
        .path();
    std::fs::write(&snap_arch, [0x28u8, 0xb5, 0x2f, 0xfd, 0x00, 0x01, 0x02]).unwrap();
    let out = env.run(&["versions", "restore", "PreciousSaves", &v1_id, "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(parse_single_json(&out)["exit_code"], 1);
    assert_eq!(snapshot_tree(&src), before, "damaged snapshot failure must leave folder identical");

    // 1e. No backup folder -> exit 1, customer folder identical
    let nobak = env.sources.join("NoBackupSaves");
    std::fs::create_dir_all(&nobak).unwrap();
    std::fs::write(nobak.join("keep.sav"), b"keep-local").unwrap();
    let nobak_before = snapshot_tree(&nobak);
    assert_eq!(env.run(&["add", &nobak.to_string_lossy(), "--no-sync"]).status.code(), Some(0));
    let out = env.run(&["restore", "NoBackupSaves", "--yes", "--quiet"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout_utf8(&out).contains("backup missing"));
    let out = env.run(&["restore", "NoBackupSaves", "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(parse_single_json(&out)["aborted"], true);
    assert_eq!(snapshot_tree(&nobak), nobak_before);

    // 2. Waiting folder (locked old-key backup during drive heal) -> exit 1, untouched
    let wait_env = TempCliEnv::new("restore_waiting", true);
    let real_dir = wait_env.sources.join("LockedGame");
    std::fs::create_dir_all(&real_dir).unwrap();
    std::fs::write(real_dir.join("stay.sav"), b"stay-intact").unwrap();
    let wait_before = snapshot_tree(&real_dir);
    let real_long = win32_long_path(&real_dir);
    let drive_root = format!("{}\\", &real_long[..2]);
    let guid = win32_volume_guid(&drive_root).expect("volume guid");
    let alt = if real_long.starts_with("Q:") || real_long.starts_with("q:") { "R:" } else { "Q:" };
    let old_path = format!("{}{}", alt, &real_long[2..]);
    let old_key = format!("LockedGame_{}", fnv1a_hex(&old_path.replace('/', "\\")));
    let old_bdir = wait_env.home.join("backup").join(&old_key);
    std::fs::create_dir_all(&old_bdir).unwrap();
    let old_arch = old_bdir.join(format!("{}.tar.zst", old_key));
    std::fs::write(&old_arch, b"locked").unwrap();
    let old_vdir = wait_env.home.join("_versions").join(&old_key).join("20261221_100000");
    std::fs::create_dir_all(&old_vdir).unwrap();
    std::fs::write(old_vdir.join("snap.tar.zst"), b"old-snap").unwrap();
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
    let _lock = std::fs::File::open(&old_arch).expect("hold old backup dir lock");

    for case in [
        &["restore", "LockedGame", "--yes", "--quiet"][..],
        &["restore", "LockedGame", "--yes", "--json"][..],
        &["versions", "restore", "LockedGame", "20261221_100000", "--yes"][..],
        &["versions", "restore", "LockedGame", "20261221_100000", "--yes", "--json"][..],
    ] {
        let out = wait_env.run(case);
        assert_eq!(out.status.code(), Some(1), "waiting case={:?}", case);
    }
    assert_eq!(snapshot_tree(&real_dir), wait_before);
}

#[test]
fn test_restore_unread_list_not_initialized_and_closed_pipe() {
    let _shared = GLOBAL_LOCK_COORD.read().unwrap_or_else(|e| e.into_inner());

    // 1. Not initialized -> exit 3, zero files created
    let uninit = TempCliEnv::new("restore_uninit", false);
    for case in [
        &["restore", "Saves"][..],
        &["restore", "--all"][..],
        &["versions", "restore", "Saves", "20260101_000000"][..],
    ] {
        let out = uninit.run(case);
        assert_eq!(out.status.code(), Some(3), "text case={:?}", case);
        assert!(stderr_utf8(&out).contains(NOT_INIT_MSG));

        let mut ja = case.to_vec();
        ja.push("--json");
        let out = uninit.run(&ja);
        assert_eq!(out.status.code(), Some(3), "json case={:?}", ja);
        assert_eq!(parse_single_json(&out)["exit_code"], 3);
    }
    assert_eq!(std::fs::read_dir(&uninit.home).unwrap().count(), 0);

    // 2. Unreadable list -> exit 1 with unread message, damaged file untouched
    let env = TempCliEnv::new("restore_unread", true);
    let cfg_path = env.home.join(".lrgex").join("junction-config.json");
    std::fs::write(&cfg_path, "{ corrupt !!!").unwrap();
    for case in [
        &["restore", "Saves", "--yes"][..],
        &["restore", "--all", "--yes"][..],
        &["versions", "restore", "Saves", "20260101_000000", "--yes"][..],
    ] {
        let out = env.run(case);
        assert_eq!(out.status.code(), Some(1), "text case={:?}", case);
        assert!(
            stderr_utf8(&out).contains("can't be read right now"),
            "must report unread list, got: {}",
            stderr_utf8(&out)
        );

        let mut ja = case.to_vec();
        ja.push("--json");
        let out = env.run(&ja);
        assert_eq!(out.status.code(), Some(1), "json case={:?}", ja);
        let j = parse_single_json(&out);
        assert_eq!(j["exit_code"], 1);
        assert!(j["error"].as_str().unwrap().contains("can't be read right now"));
    }
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), "{ corrupt !!!");

    // 3. Closed pipe -> no panic, no CRASH in sync.log
    let pipe_env = TempCliEnv::new("restore_closed_pipe", true);
    let src = pipe_env.sources.join("PipeRestore");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.sav"), b"pipe-restore-data").unwrap();
    assert_eq!(
        pipe_env.run(&["add", &src.to_string_lossy(), "--quiet"]).status.code(),
        Some(0)
    );
    std::fs::remove_dir_all(&src).unwrap();

    let mut child = Command::new(BIN)
        .args(["restore", "PipeRestore", "--json"])
        .env("LRGEX_RESTORE_HOME", &pipe_env.home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn restore");
    drop(child.stdout.take());
    let status = child.wait().expect("wait restore");
    assert_eq!(status.code(), Some(0));
    assert_eq!(std::fs::read(src.join("a.sav")).unwrap(), b"pipe-restore-data");
    let log = std::fs::read_to_string(pipe_env.home.join(".lrgex").join("sync.log"))
        .unwrap_or_default();
    assert!(!log.contains("CRASH:"), "closed pipe panicked:\n{}", log);
}

/// The whole way, with the real app and the real list of games: Sekiro keeps its files
/// directly in the folder of the player ID.
#[test]
fn test_restored_save_moves_to_the_new_player_id() {
    let env = TempCliEnv::new("new_id", true);
    let profile = env.root.join("profile");
    let game = profile.join("AppData").join("Roaming").join("Sekiro");
    let old = game.join("76561190000000001");
    let new = game.join("76561190000000002");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("S0000.sl2"), b"my save").unwrap();
    let profile = profile.to_string_lossy().to_string();
    let run = |args: &[&str]| {
        let out = env.run_with_env(args, &[("LRGEX_TEST_SCAN_PROFILE", &profile)]);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}{}", stdout_utf8(&out), stderr_utf8(&out));
    };
    let game_path = game.to_string_lossy().to_string();
    run(&["add", &game_path]);

    // A new PC: the folder is gone, comes back, and the game creates a new ID
    std::fs::remove_dir_all(&game).unwrap();
    run(&["restore", "--all", "--yes"]);
    assert_eq!(std::fs::read(old.join("S0000.sl2")).unwrap(), b"my save");
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(new.join("GraphicsConfig.xml"), b"new").unwrap();
    // While another test holds the sync lock of this PC, the save waits for the next sync
    for _ in 0..30 {
        run(&["sync"]);
        if new.join("S0000.sl2").exists() {
            break;
        }
    }

    assert_eq!(std::fs::read(new.join("S0000.sl2")).unwrap(), b"my save");
    assert_eq!(std::fs::read(new.join("GraphicsConfig.xml")).unwrap(), b"new");
    assert_eq!(std::fs::read(old.join("S0000.sl2")).unwrap(), b"my save");
}

#[test]
fn test_cli_restore_keeps_new_files_before_restore_list_and_delete() {
    let _shared = GLOBAL_LOCK_COORD.read().unwrap_or_else(|e| e.into_inner());
    let env = TempCliEnv::new("cli_keep_new", true);

    let folder = env.sources.join("MyProgramData");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("old.txt"), b"from-backup").unwrap();
    std::fs::write(folder.join("shared.txt"), b"backup-v1").unwrap();
    let folder_s = folder.to_string_lossy().to_string();

    assert_eq!(env.run(&["add", &folder_s, "--quiet"]).status.code(), Some(0));

    // Create a normal version too so we can verify `versions delete` refuses it.
    std::fs::write(folder.join("shared.txt"), b"backup-v2").unwrap();
    assert_eq!(env.run(&["sync", "MyProgramData", "--force", "--quiet"]).status.code(), Some(0));

    // Customer adds a brand-new file and edits shared.txt on the new PC.
    std::fs::write(folder.join("new_customer.txt"), b"keep-me-forever").unwrap();
    std::fs::write(folder.join("shared.txt"), b"edited-on-new-pc").unwrap();

    // Restore via CLI: new_customer.txt stays, shared.txt goes to "Before restore".
    let out = env.run(&["restore", "MyProgramData", "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(0), "err={}", stderr_utf8(&out));
    let rj = parse_single_json(&out);
    assert_eq!(rj["ok_count"], 1);
    assert_eq!(rj["total_kept_files"], 1);
    let br_id = rj["results"][0]["before_restore_id"]
        .as_str()
        .expect("before_restore_id in restore JSON")
        .to_string();
    assert!(br_id.starts_with("before_restore_"));

    assert_eq!(std::fs::read(folder.join("old.txt")).unwrap(), b"from-backup");
    assert_eq!(std::fs::read(folder.join("shared.txt")).unwrap(), b"backup-v2");
    assert_eq!(
        std::fs::read(folder.join("new_customer.txt")).unwrap(),
        b"keep-me-forever",
        "PC-only file must stay after lr restore"
    );

    // `lr list` shows kept files in both text and JSON.
    let list_text = stdout_utf8(&env.run(&["list"]));
    assert!(
        list_text.contains("1 file that was here before the restore"),
        "list={}",
        list_text
    );
    let list_j = parse_single_json(&env.run(&["list", "--json"]));
    assert_eq!(list_j["folders"][0]["before_restore_count"], 1);
    assert_eq!(list_j["folders"][0]["before_restore_files"], 1);

    // `lr versions` lists "Before restore" first alongside the normal version.
    let vers_j = parse_single_json(&env.run(&["versions", "MyProgramData", "--json"]));
    let versions = vers_j["versions"].as_array().unwrap();
    assert_eq!(versions[0]["id"], br_id);
    assert_eq!(versions[0]["is_before_restore"], true);
    assert_eq!(versions[0]["file_count"], 1);
    let normal_id = versions
        .iter()
        .find(|v| v["is_before_restore"] == false)
        .expect("normal version")
        ["id"]
        .as_str()
        .unwrap()
        .to_string();

    // `lr versions restore <target> <before_restore_id>` returns ONLY its files without touching others.
    let vr_out = env.run(&["versions", "restore", "MyProgramData", &br_id, "--yes", "--json"]);
    assert_eq!(vr_out.status.code(), Some(0), "err={}", stderr_utf8(&vr_out));
    let vrj = parse_single_json(&vr_out);
    assert_eq!(vrj["kept_count"], 1);
    let br_id_2 = vrj["before_restore_id"].as_str().unwrap().to_string();
    assert_eq!(std::fs::read(folder.join("shared.txt")).unwrap(), b"edited-on-new-pc");
    assert_eq!(std::fs::read(folder.join("old.txt")).unwrap(), b"from-backup");
    assert_eq!(std::fs::read(folder.join("new_customer.txt")).unwrap(), b"keep-me-forever");

    // `lr versions delete` refuses a normal version (exit 1).
    let bad_del = env.run(&["versions", "delete", "MyProgramData", &normal_id, "--yes"]);
    assert_eq!(bad_del.status.code(), Some(1));
    assert!(stderr_utf8(&bad_del).contains("Normal older versions cannot be deleted here."));

    // `lr versions delete` without --yes in non-TTY exits 2 and deletes nothing.
    let no_yes = env.run(&["versions", "delete", "MyProgramData", &br_id]);
    assert_eq!(no_yes.status.code(), Some(2));
    assert!(
        stderr_utf8(&no_yes).contains("Delete this file from before the restore for good?"),
        "stderr={}",
        stderr_utf8(&no_yes)
    );

    // `lr versions delete` with --yes deletes both "Before restore" entries cleanly.
    let del1 = env.run(&["versions", "delete", "MyProgramData", &br_id, "--yes", "--json"]);
    assert_eq!(del1.status.code(), Some(0), "err={}", stderr_utf8(&del1));
    assert_eq!(parse_single_json(&del1)["exit_code"], 0);
    let del2 = env.run(&["versions", "delete", "MyProgramData", &br_id_2, "--yes"]);
    assert_eq!(del2.status.code(), Some(0), "err={}", stderr_utf8(&del2));

    let list_after = parse_single_json(&env.run(&["list", "--json"]));
    assert_eq!(list_after["folders"][0]["before_restore_count"], 0);
    assert_eq!(list_after["folders"][0]["before_restore_files"], 0);
}
