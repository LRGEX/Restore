//! Integration tests running the real `LRGEXRestore.exe` binary with piped
//! stdout/stderr against isolated temporary homes (never touching the host PC's
//! real LRGEX Restore home or registry).

#![cfg(windows)]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_LRGEXRestore");
const NOT_INIT_MSG: &str = "Run 'lr init <backup-folder>' or open LRGEX Restore.";

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempCliEnv {
    root: PathBuf,
    home: PathBuf,
    sources: PathBuf,
}

impl TempCliEnv {
    fn new(tag: &str, init_home: bool) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "lrgex_cli_it_{}_{}_{}",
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
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("spawn LRGEXRestore.exe")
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

/// Mirror `config::pair_key` for constructing test backup/version fixture directories
/// using the exact long-path FNV-1a key format (no `%USERPROFILE%` contraction needed
/// when paths live on a non-contracted path, or use `expand_long` + contraction matching
/// `pathutil::contract` on temp paths under `%USERPROFILE%`).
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

fn contract_for_key(long_path: &str) -> String {
    // Mirror `pathutil::contract` for paths under %LOCALAPPDATA% / %APPDATA% / %USERPROFILE%
    let norm = long_path.replace('/', "\\");
    let lower = norm.to_lowercase();
    let vars = [
        ("LOCALAPPDATA", "%LOCALAPPDATA%"),
        ("APPDATA", "%APPDATA%"),
        ("USERPROFILE", "%USERPROFILE%"),
    ];
    let mut candidates: Vec<(String, &str)> = vars
        .iter()
        .filter_map(|(k, tok)| {
            let v = std::env::var(k).ok()?;
            let v_long = win32_long_path(Path::new(&v))
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_string();
            if v_long.is_empty() {
                None
            } else {
                Some((v_long, *tok))
            }
        })
        .collect();
    candidates.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    for (prefix, token) in candidates {
        let pl = prefix.to_lowercase();
        if lower == pl {
            return token.to_string();
        }
        if lower.starts_with(&format!("{}\\", pl)) {
            return format!("{}{}", token, &norm[prefix.len()..]);
        }
    }
    norm
}

fn fixture_pair_key(source_path: &str) -> String {
    let long = win32_long_path(Path::new(source_path));
    let contracted = contract_for_key(&long);
    let leaf = Path::new(&long)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "root".into());
    format!("{}_{}", leaf, fnv1a_hex(&contracted))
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

#[test]
fn test_help_and_version_work_without_home_and_create_no_files() {
    let env = TempCliEnv::new("help_ver", false);

    // Main help (text)
    for flag in [&["help"][..], &["--help"][..], &["-h"][..]] {
        let out = env.run(flag);
        assert_eq!(out.status.code(), Some(0), "args={:?}", flag);
        assert_eq!(stderr_utf8(&out), "");
        let txt = stdout_utf8(&out);
        for cmd in [
            "status",
            "list",
            "add",
            "remove",
            "sync",
            "restore",
            "versions",
            "scan",
            "repair",
            "log",
            "config",
            "init",
            "help",
            "version",
        ] {
            assert!(txt.contains(cmd), "help missing '{}':\n{}", cmd, txt);
        }
    }

    // Topic help & --help / -h produce identical output for commands AND subcommands
    for topic_tokens in [
        &["init"][..],
        &["add"][..],
        &["sync"][..],
        &["scan"][..],
        &["remove"][..],
        &["restore"][..],
        &["versions"][..],
        &["versions", "restore"][..],
        &["repair"][..],
        &["config"][..],
        &["config", "show"][..],
        &["config", "set"][..],
        &["config", "set", "interval"][..],
        &["config", "set", "max-versions"][..],
        &["config", "set", "exclusions"][..],
        &["config", "set", "auto-restore"][..],
        &["config", "export"][..],
        &["config", "import"][..],
        &["status"][..],
        &["list"][..],
        &["log"][..],
        &["help"][..],
        &["version"][..],
    ] {
        let mut help_args = vec!["help"];
        help_args.extend_from_slice(topic_tokens);
        let mut long_args = topic_tokens.to_vec();
        long_args.push("--help");
        let mut short_args = topic_tokens.to_vec();
        short_args.push("-h");

        let out_help = env.run(&help_args);
        let out_long = env.run(&long_args);
        let out_short = env.run(&short_args);
        assert_eq!(out_help.status.code(), Some(0), "help {:?}", topic_tokens);
        assert_eq!(out_long.status.code(), Some(0), "--help {:?}", topic_tokens);
        assert_eq!(out_short.status.code(), Some(0), "-h {:?}", topic_tokens);
        assert_eq!(stdout_utf8(&out_help), stdout_utf8(&out_long), "mismatch for {:?}", topic_tokens);
        assert_eq!(stdout_utf8(&out_help), stdout_utf8(&out_short), "mismatch for {:?}", topic_tokens);
        assert!(stdout_utf8(&out_help).contains("Examples:"), "missing Examples for {:?}", topic_tokens);
    }

    // help --json keeps existing fields and includes options + examples
    let out = env.run(&["help", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["usage"], "lr <command> [options]");
    assert_eq!(j["commands"].as_array().unwrap().len(), 14);
    assert!(!j["options"].as_array().unwrap().is_empty());
    assert!(!j["examples"].as_array().unwrap().is_empty());
    assert_eq!(j["exit_codes"].as_array().unwrap().len(), 4);
    for cmd in j["commands"].as_array().unwrap() {
        assert!(cmd["name"].is_string());
        assert!(cmd["usage"].is_string());
        assert!(cmd["summary"].is_string());
        assert!(cmd["options"].is_array());
        assert!(cmd["examples"].as_array().unwrap().len() >= 2);
    }

    let out_cmd_j = env.run(&["help", "restore", "--json"]);
    assert_eq!(out_cmd_j.status.code(), Some(0));
    let jc = parse_single_json(&out_cmd_j);
    assert_eq!(jc["name"], "restore");
    assert!(jc["options"].as_array().unwrap().iter().any(|o| o["flag"] == "--all"));
    assert!(jc["examples"].as_array().unwrap().len() >= 2);

    // Version (text & JSON)
    let expected_ver = env!("CARGO_PKG_VERSION");
    for flag in [&["version"][..], &["--version"][..], &["-V"][..]] {
        let out = env.run(flag);
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(stderr_utf8(&out), "");
        assert_eq!(stdout_utf8(&out).trim(), format!("LRGEX Restore v{}", expected_ver));
    }

    let out = env.run(&["version", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stderr_utf8(&out), "");
    let j = parse_single_json(&out);
    assert_eq!(j["name"], "LRGEX Restore");
    assert_eq!(j["version"], expected_ver);

    // Must NOT create .lrgex or any file when uninitialized
    assert_eq!(
        std::fs::read_dir(&env.home).unwrap().count(),
        0,
        "help/version must not create any files in uninitialized home"
    );
}

#[test]
fn test_not_initialized_exits_3_and_creates_no_files() {
    let env = TempCliEnv::new("not_init", false);

    for args in [
        &["status"][..],
        &["list"][..],
        &["config", "show"][..],
        &["log"][..],
        &["versions", "Saves"][..],
        &["scan"][..],
    ] {
        let out = env.run(args);
        assert_eq!(out.status.code(), Some(3), "args={:?}", args);
        assert_eq!(stdout_utf8(&out), "", "text error must not write stdout");
        assert!(
            stderr_utf8(&out).contains(NOT_INIT_MSG),
            "stderr={}",
            stderr_utf8(&out)
        );
    }

    // JSON error when uninitialized
    let out = env.run(&["status", "--json"]);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(stderr_utf8(&out), "");
    let j = parse_single_json(&out);
    assert_eq!(j["error"], NOT_INIT_MSG);
    assert_eq!(j["exit_code"], 3);

    // Empty env var must also exit 3 (never fall back to PC's real registry home)
    let out = Command::new(BIN)
        .args(["status", "--json"])
        .env("LRGEX_RESTORE_HOME", "")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 3);

    // ZERO files or .lrgex created in uninitialized directory
    assert_eq!(
        std::fs::read_dir(&env.home).unwrap().count(),
        0,
        "uninitialized CLI run must create zero files"
    );
}

#[test]
fn test_unknown_commands_and_bad_args_exit_2() {
    let env = TempCliEnv::new("bad_args", true);

    let bad_cases: &[&[&str]] = &[
        &["bogus"],
        &["--unknown"],
        &["init"],
        &["init", "a", "b"],
        &["init", "--bogus", r"C:\Temp"],
        &["restore"],
        &["restore", "--all", "Saves"],
        &["versions", "restore", "Saves"],
        &["add"],
        &["remove"],
        &["repair", "OnlyOneArg"],
        &["config"],
        &["config", "set"],
        &["config", "set", "interval", "0"],
        &["config", "set", "interval", "99999"],
        &["config", "set", "max-versions", "0"],
        &["config", "set", "auto-restore", "Saves", "maybe"],
        &["config", "export"],
        &["config", "import"],
        &["versions"],
        &["help", "bogus"],
        &["log", "--tail", "0"],
        &["log", "--tail", "-5"],
        &["log", "--tail", "abc"],
        &["log", "--tail"],
        &["log", "--tail=0"],
        &["status", "extra"],
    ];

    for case in bad_cases {
        // Text mode
        let out = env.run(case);
        assert_eq!(out.status.code(), Some(2), "text case={:?}", case);
        assert_eq!(stdout_utf8(&out), "", "text case={:?}", case);
        assert!(!stderr_utf8(&out).trim().is_empty(), "text case={:?}", case);

        // JSON mode
        let mut json_args: Vec<&str> = case.to_vec();
        json_args.push("--json");
        let out = env.run(&json_args);
        assert_eq!(out.status.code(), Some(2), "json case={:?}", json_args);
        assert_eq!(stderr_utf8(&out), "", "json case={:?}", json_args);
        let j = parse_single_json(&out);
        assert_eq!(j["exit_code"], 2, "json case={:?}", json_args);
        assert!(
            j["error"].as_str().map(|s| !s.is_empty()).unwrap_or(false),
            "json case={:?}",
            json_args
        );
    }
}

#[test]
fn test_all_read_commands_text_and_json_arabic_and_list_does_not_write_is_game() {
    let env = TempCliEnv::new("read_all", true);

    let docs_dir = env.sources.join("Docs");
    let game_dir = env.sources.join("My Games").join("Skyrim");
    let arabic_dir = env.sources.join("ملفات الحفظ");
    std::fs::create_dir_all(&docs_dir).unwrap();
    std::fs::create_dir_all(&game_dir).unwrap();
    std::fs::create_dir_all(&arabic_dir).unwrap();
    std::fs::write(docs_dir.join("notes.txt"), b"hello").unwrap();
    std::fs::write(game_dir.join("save1.sav"), b"save").unwrap();
    std::fs::write(arabic_dir.join("ملف.txt"), "مرحبا".as_bytes()).unwrap();

    let docs_long = win32_long_path(&docs_dir);
    let game_long = win32_long_path(&game_dir);
    let arabic_long = win32_long_path(&arabic_dir);

    // Pre-populate backup archives & snapshot versions
    let docs_key = fixture_pair_key(&docs_long);
    let docs_bdir = env.home.join("backup").join(&docs_key);
    std::fs::create_dir_all(&docs_bdir).unwrap();
    std::fs::write(docs_bdir.join(format!("{}.tar.zst", docs_key)), vec![0u8; 2048]).unwrap();
    let v1 = env.home.join("_versions").join(&docs_key).join("20261221_120000");
    let v2 = env.home.join("_versions").join(&docs_key).join("20261222_050000");
    std::fs::create_dir_all(&v1).unwrap();
    std::fs::create_dir_all(&v2).unwrap();
    std::fs::write(v1.join("a.tar.zst"), vec![1u8; 1024]).unwrap();
    std::fs::write(v2.join("b.tar.zst"), vec![2u8; 4096]).unwrap();

    let arabic_key = fixture_pair_key(&arabic_long);
    let arabic_bdir = env.home.join("backup").join(&arabic_key);
    std::fs::create_dir_all(&arabic_bdir).unwrap();
    std::fs::write(
        arabic_bdir.join(format!("{}.tar.zst", arabic_key)),
        vec![0u8; 512],
    )
    .unwrap();
    let av1 = env
        .home
        .join("_versions")
        .join(&arabic_key)
        .join("20261222_060000");
    std::fs::create_dir_all(&av1).unwrap();
    std::fs::write(av1.join("ar.tar.zst"), vec![3u8; 256]).unwrap();

    // Config intentionally stores contracted paths and IsGame=false on the My Games folder
    // so load_config does not rewrite it AND we can verify `list` does NOT persist IsGame=true.
    let cfg = serde_json::json!({
        "Junctions": [
            {
                "SourcePath": contract_for_key(&docs_long),
                "AutoRestore": true,
                "Created": "2026-12-20 10:00:00 AM",
                "IsGame": false
            },
            {
                "SourcePath": contract_for_key(&game_long),
                "AutoRestore": true,
                "Created": "2026-12-20 10:05:00 AM",
                "IsGame": false
            },
            {
                "SourcePath": contract_for_key(&arabic_long),
                "AutoRestore": false,
                "Created": "2026-12-20 10:10:00 AM",
                "IsGame": false
            }
        ],
        "SyncIntervalMinutes": 60,
        "ExcludedNames": ["cache", "tmp"],
        "MaxVersions": 3
    });
    env.write_config(&cfg);
    let cfg_before = env.read_config_raw();

    // Write sync-status.json and sync.log
    let status_json = serde_json::json!({
        "last_sync": "2026-12-22 05:00:00 PM",
        "ok": 3,
        "fail": 0,
        "restored": 0,
        "restored_names": ""
    });
    std::fs::write(
        env.home.join(".lrgex").join("sync-status.json"),
        status_json.to_string(),
    )
    .unwrap();
    std::fs::write(
        env.home.join(".lrgex").join("sync.log"),
        "line 1\nline 2\nline 3\nline 4\nline 5 ملفات الحفظ\n",
    )
    .unwrap();

    // 1. status (text & JSON) — Docs + Arabic have backups, Skyrim has no backup yet
    let out = env.run(&["status"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stderr_utf8(&out), "");
    let txt = stdout_utf8(&out);
    assert!(txt.contains("Health:"));
    assert!(txt.contains("3 total (2 backed up, 1 no backup, 0 waiting)"), "txt=\n{}", txt);
    assert!(txt.contains("2026-12-22 05:00:00 PM (3 ok, 0 failed)"));

    let out = env.run(&["status", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["initialized"], true);
    assert_eq!(j["folder_count"], 3);
    assert_eq!(j["backed_up_count"], 2);
    assert_eq!(j["no_backup_count"], 1);
    assert_eq!(j["waiting_count"], 0);
    assert_eq!(j["missing_source_count"], 0);
    assert!(j.get("protected_count").is_none(), "protected_count must not exist in CLI JSON");
    assert_eq!(j["sync_interval_minutes"], 60);
    assert_eq!(j["max_versions"], 3);
    assert_eq!(j["last_ok"], 3);
    assert_eq!(j["last_fail"], 0);

    // 2. list (text, JSON, --quiet) — Arabic preserved, is_game detected in output, config NOT rewritten
    let out = env.run(&["list"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stderr_utf8(&out), "");
    let txt = stdout_utf8(&out);
    assert!(txt.contains("3 total (2 backed up, 1 no backup, 0 waiting)"), "txt=\n{}", txt);
    assert!(!txt.contains("protected"), "list must not print 'protected' as a count:\n{}", txt);
    assert!(txt.contains("Docs"));
    assert!(txt.contains("Skyrim"));
    assert!(txt.contains("ملفات الحفظ"));

    let out = env.run(&["list", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["folder_count"], 3);
    assert_eq!(j["backed_up_count"], 2);
    assert_eq!(j["no_backup_count"], 1);
    assert_eq!(j["waiting_count"], 0);
    assert_eq!(j["missing_source_count"], 0);
    assert!(j.get("protected_count").is_none(), "protected_count must not exist in CLI JSON");
    let folders = j["folders"].as_array().unwrap();
    let skyrim = folders.iter().find(|f| f["name"] == "Skyrim").unwrap();
    assert_eq!(skyrim["is_game"], true);
    assert_eq!(skyrim["has_backup"], false);
    assert_eq!(skyrim["source_exists"], true);
    let arabic = folders.iter().find(|f| f["name"] == "ملفات الحفظ").unwrap();
    assert_eq!(arabic["has_backup"], true);
    assert_eq!(arabic["version_count"], 1);
    assert_eq!(arabic["auto_restore"], false);

    // CRITICAL Rule (5): CLI `list` MUST NOT save `is_game = true` back to junction-config.json
    let cfg_after = env.read_config_raw();
    assert_eq!(
        cfg_before, cfg_after,
        "CLI list must not rewrite junction-config.json to persist is_game"
    );

    let out = env.run(&["list", "--quiet"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout_utf8(&out).contains("Docs"));

    // 3. versions (text & JSON, normal & Arabic)
    let out = env.run(&["versions", "Docs"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stderr_utf8(&out), "");
    let txt = stdout_utf8(&out);
    assert!(txt.contains("20261222_050000"));
    assert!(txt.contains("20261221_120000"));

    let out = env.run(&["versions", "Docs", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["name"], "Docs");
    assert_eq!(j["count"], 2);
    let vers = j["versions"].as_array().unwrap();
    assert_eq!(vers[0]["id"], "20261222_050000"); // newest first
    assert_eq!(vers[0]["size_bytes"], 4096);
    assert_eq!(vers[1]["id"], "20261221_120000");

    let out = env.run(&["versions", "ملفات الحفظ", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["name"], "ملفات الحفظ");
    assert_eq!(j["count"], 1);
    assert_eq!(j["versions"][0]["id"], "20261222_060000");

    // 4. log (default, --tail N, --tail=N, JSON)
    let out = env.run(&["log", "--tail", "2"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stderr_utf8(&out), "");
    assert_eq!(stdout_utf8(&out), "line 4\nline 5 ملفات الحفظ\n");

    let out = env.run(&["log", "--tail=2", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["tail"], 2);
    assert_eq!(j["count"], 2);
    assert_eq!(j["lines"][1], "line 5 ملفات الحفظ");

    // 5. config show (text & JSON)
    let out = env.run(&["config", "show"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stderr_utf8(&out), "");
    let txt = stdout_utf8(&out);
    assert!(txt.contains("Sync interval: 60 min"));
    assert!(txt.contains("Max versions:  3"));
    assert!(txt.contains("cache, tmp"));

    let out = env.run(&["config", "show", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["sync_interval_minutes"], 60);
    assert_eq!(j["max_versions"], 3);
    assert_eq!(j["folder_count"], 3);
    assert_eq!(j["excluded_names"][0], "cache");
    assert_eq!(j["excluded_names"][1], "tmp");

    // 6. scan (text & JSON, strictly read-only)
    let out = env.run(&["scan"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stderr_utf8(&out), "");

    let out = env.run(&["scan", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert!(j["found"].is_array());
    assert_eq!(j["count"], j["found"].as_array().unwrap().len());
    assert_eq!(env.read_config_raw(), cfg_before, "scan must never modify config");
}

#[test]
fn test_ambiguous_and_missing_target_exit_1() {
    let env = TempCliEnv::new("targets", true);

    let a = env.sources.join("GameA").join("Saves");
    let b = env.sources.join("GameB").join("Saves");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let a_long = win32_long_path(&a);
    let b_long = win32_long_path(&b);

    env.write_config(&serde_json::json!({
        "Junctions": [
            { "SourcePath": contract_for_key(&a_long), "AutoRestore": true, "Created": "", "IsGame": false },
            { "SourcePath": contract_for_key(&b_long), "AutoRestore": true, "Created": "", "IsGame": false }
        ],
        "SyncIntervalMinutes": 1440,
        "ExcludedNames": [],
        "MaxVersions": 2
    }));

    // Ambiguous leaf -> exit 1 with BOTH full paths listed (text & JSON)
    let out = env.run(&["versions", "Saves"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout_utf8(&out), "");
    let err = stderr_utf8(&out);
    assert!(err.contains(&a_long), "missing path A in: {}", err);
    assert!(err.contains(&b_long), "missing path B in: {}", err);

    let out = env.run(&["versions", "Saves", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stderr_utf8(&out), "");
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 1);
    let err_str = j["error"].as_str().unwrap();
    assert!(err_str.contains(&a_long));
    assert!(err_str.contains(&b_long));

    // Disambiguating with full path succeeds (exit 0)
    let out = env.run(&["versions", &a_long, "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["name"], "Saves");
    assert_eq!(j["count"], 0);

    // Missing target -> exit 1 with suggestion "Saves"
    let out = env.run(&["versions", "Sav"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout_utf8(&out), "");
    assert!(stderr_utf8(&out).contains("Saves"));

    let out = env.run(&["versions", "Sav", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 1);
    assert!(j["error"].as_str().unwrap().contains("Saves"));
}

#[test]
fn test_waiting_folder_and_failed_sync_in_status_and_list() {
    let env = TempCliEnv::new("wait_fail", true);

    // 1. Backed-up folder whose source exists
    let normal_dir = env.sources.join("Normal");
    std::fs::create_dir_all(&normal_dir).unwrap();
    let normal_long = win32_long_path(&normal_dir);
    let normal_key = fixture_pair_key(&normal_long);
    let normal_bdir = env.home.join("backup").join(&normal_key);
    std::fs::create_dir_all(&normal_bdir).unwrap();
    std::fs::write(
        normal_bdir.join(format!("{}.tar.zst", normal_key)),
        vec![0u8; 1024],
    )
    .unwrap();

    // 2. Folder with NO backup and MISSING source on disk
    let missing_dir = env.sources.join("MissingDocs");
    std::fs::create_dir_all(&missing_dir).unwrap();
    let missing_long = win32_long_path(&missing_dir);
    std::fs::remove_dir_all(&missing_dir).unwrap();

    // 3. Waiting folder via real drive GUID + old drive letter + locked backup dir + old-key version
    let locked_real = env.sources.join("LockedGame");
    std::fs::create_dir_all(&locked_real).unwrap();
    let locked_long = win32_long_path(&locked_real);

    let real_drive_root = format!("{}\\", &locked_long[..2]);
    let guid = win32_volume_guid(&real_drive_root).expect("real drive GUID");
    let alt_letter = if locked_long.starts_with("Q:") || locked_long.starts_with("q:") {
        "R:"
    } else {
        "Q:"
    };
    let fake_old_path = format!("{}{}", alt_letter, &locked_long[2..]);

    let old_key = format!(
        "LockedGame_{}",
        fnv1a_hex(&fake_old_path.replace('/', "\\"))
    );
    let old_bdir = env.home.join("backup").join(&old_key);
    std::fs::create_dir_all(&old_bdir).unwrap();
    let old_arch = old_bdir.join(format!("{}.tar.zst", old_key));
    std::fs::write(&old_arch, b"locked-backup-data").unwrap();

    // Seed an existing snapshot under the OLD key to prove `versions` refuses honestly
    // instead of saying "No saved versions"
    let old_vdir = env.home.join("_versions").join(&old_key).join("20261221_100000");
    std::fs::create_dir_all(&old_vdir).unwrap();
    std::fs::write(old_vdir.join("snap.tar.zst"), b"old-snap").unwrap();

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let overdue_since = now_secs.saturating_sub(49 * 3600);

    env.write_config(&serde_json::json!({
        "Junctions": [
            {
                "SourcePath": contract_for_key(&normal_long),
                "AutoRestore": true,
                "Created": "2026-12-20 10:00:00 AM",
                "IsGame": false
            },
            {
                "SourcePath": contract_for_key(&missing_long),
                "AutoRestore": true,
                "Created": "2026-12-20 10:05:00 AM",
                "IsGame": false
            },
            {
                "SourcePath": fake_old_path,
                "AutoRestore": true,
                "Created": "2026-12-20 10:10:00 AM",
                "IsGame": false,
                "VolumeId": guid,
                "WaitingSince": overdue_since
            }
        ],
        "SyncIntervalMinutes": 1440,
        "ExcludedNames": [],
        "MaxVersions": 2
    }));

    // Failed sync recorded in sync-status.json
    std::fs::write(
        env.home.join(".lrgex").join("sync-status.json"),
        serde_json::json!({
            "last_sync": "2026-12-22 04:00:00 PM",
            "ok": 1,
            "fail": 2,
            "restored": 0,
            "restored_names": ""
        })
        .to_string(),
    )
    .unwrap();

    // Hold an open handle inside old_bdir so Windows refuses the rename -> folder stays waiting
    let _lock = std::fs::File::open(&old_arch).expect("hold backup dir lock");

    // status (text & JSON): exit 0 even when RED; real counts add up; shows missing source & waiting folder & failed sync
    let out = env.run(&["status"]);
    assert_eq!(out.status.code(), Some(0));
    let txt = stdout_utf8(&out);
    assert!(txt.contains("Health:       RED"), "txt=\n{}", txt);
    assert!(
        txt.contains("3 total (1 backed up, 1 no backup, 1 waiting)"),
        "txt=\n{}",
        txt
    );
    assert!(txt.contains("1 ok, 2 failed"), "txt=\n{}", txt);
    assert!(txt.contains("Missing source folders (1):"), "txt=\n{}", txt);
    assert!(txt.contains("MissingDocs"), "txt=\n{}", txt);
    assert!(txt.contains("LockedGame"), "txt=\n{}", txt);
    assert!(txt.contains("overdue"), "txt=\n{}", txt);

    let out = env.run(&["status", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["health_status"], "RED");
    assert_eq!(j["folder_count"], 3);
    assert_eq!(j["backed_up_count"], 1);
    assert_eq!(j["no_backup_count"], 1);
    assert_eq!(j["waiting_count"], 1);
    assert!(j.get("protected_count").is_none());
    assert_eq!(j["overdue_waiting_count"], 1);
    assert_eq!(j["missing_source_count"], 1);
    assert_eq!(j["missing_source_folders"][0]["name"], "MissingDocs");
    assert_eq!(j["last_fail"], 2);
    let wf = j["waiting_folders"].as_array().unwrap();
    assert_eq!(wf.len(), 1);
    assert_eq!(wf[0]["name"], "LockedGame");
    assert_eq!(wf[0]["overdue"], true);
    assert!(wf[0]["waiting_secs"].as_u64().unwrap() >= 49 * 3600);

    // list (text & JSON): exact same counts + null for unchecked fields on waiting folder
    let out = env.run(&["list"]);
    assert_eq!(out.status.code(), Some(0));
    let txt = stdout_utf8(&out);
    assert!(
        txt.contains("3 total (1 backed up, 1 no backup, 1 waiting)"),
        "txt=\n{}",
        txt
    );
    assert!(txt.contains("WAITING"), "txt=\n{}", txt);
    assert!(txt.contains("LockedGame"), "txt=\n{}", txt);
    assert!(txt.contains("source MISSING"), "txt=\n{}", txt);

    let out = env.run(&["list", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["folder_count"], 3);
    assert_eq!(j["backed_up_count"], 1);
    assert_eq!(j["no_backup_count"], 1);
    assert_eq!(j["waiting_count"], 1);
    assert_eq!(j["missing_source_count"], 1);
    assert!(j.get("protected_count").is_none());
    let locked_entry = j["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "LockedGame")
        .unwrap();
    assert_eq!(locked_entry["waiting_for_move"], true);
    assert!(locked_entry["waiting_secs"].as_u64().unwrap() >= 25 * 3600);
    // Rule 6 Fix (2): unchecked fields on waiting folder MUST be JSON null
    assert!(locked_entry["has_backup"].is_null(), "locked={}", locked_entry);
    assert!(locked_entry["source_exists"].is_null(), "locked={}", locked_entry);
    assert!(locked_entry["backup_size_bytes"].is_null(), "locked={}", locked_entry);
    assert!(locked_entry["backup_age_secs"].is_null(), "locked={}", locked_entry);
    assert!(locked_entry["version_count"].is_null(), "locked={}", locked_entry);

    // Rule 6 Fix (2): `versions` on a waiting folder MUST exit 1 and explain why (never "No saved versions")
    let out = env.run(&["versions", "LockedGame"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout_utf8(&out), "");
    let err = stderr_utf8(&out);
    assert!(
        err.contains("waiting") && err.contains("locked backup"),
        "expected waiting error, got: {}",
        err
    );
    assert!(!err.contains("No saved versions"));

    let out = env.run(&["versions", "LockedGame", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stderr_utf8(&out), "");
    let j = parse_single_json(&out);
    assert_eq!(j["exit_code"], 1);
    let err_str = j["error"].as_str().unwrap();
    assert!(err_str.contains("waiting") && err_str.contains("locked backup"));
}

#[test]
fn test_corrupt_config_exits_1_without_touching_file_and_missing_config_is_empty() {
    // Part A: fresh initialized home with NO junction-config.json yet -> normal empty list (exit 0)
    let fresh = TempCliEnv::new("fresh_no_cfg", true);
    for args in [
        &["status", "--json"][..],
        &["list", "--json"][..],
        &["config", "show", "--json"][..],
        &["scan", "--json"][..],
    ] {
        let out = fresh.run(args);
        assert_eq!(out.status.code(), Some(0), "fresh args={:?}", args);
        assert_eq!(stderr_utf8(&out), "");
        let j = parse_single_json(&out);
        if args[0] == "status" || args[0] == "list" {
            assert_eq!(j["folder_count"], 0);
            assert_eq!(j["backed_up_count"], 0);
            assert_eq!(j["no_backup_count"], 0);
            assert_eq!(j["waiting_count"], 0);
        }
    }

    // Part B: damaged junction-config.json AND damaged .bak -> exit 1 on all config commands,
    // clear error in text & JSON, and damaged files NOT overwritten or deleted.
    let broken = TempCliEnv::new("corrupt_cfg", true);
    let cfg_path = broken.home.join(".lrgex").join("junction-config.json");
    let bak_path = broken.home.join(".lrgex").join("junction-config.json.bak");
    let corrupt_primary = "{ broken primary json !!!";
    let corrupt_bak = "{ broken bak json !!!";
    std::fs::write(&cfg_path, corrupt_primary).unwrap();
    std::fs::write(&bak_path, corrupt_bak).unwrap();

    let cmds: &[&[&str]] = &[
        &["status"],
        &["list"],
        &["versions", "Saves"],
        &["config", "show"],
        &["scan"],
    ];

    for cmd in cmds {
        // Text mode
        let out = broken.run(cmd);
        assert_eq!(out.status.code(), Some(1), "corrupt text cmd={:?}", cmd);
        assert_eq!(stdout_utf8(&out), "", "corrupt text cmd={:?}", cmd);
        let err = stderr_utf8(&out);
        assert!(
            err.contains("junction-config.json") && !err.trim().is_empty(),
            "corrupt text cmd={:?} stderr={}",
            cmd,
            err
        );

        // JSON mode
        let mut json_args: Vec<&str> = cmd.to_vec();
        json_args.push("--json");
        let out = broken.run(&json_args);
        assert_eq!(out.status.code(), Some(1), "corrupt json cmd={:?}", json_args);
        assert_eq!(stderr_utf8(&out), "", "corrupt json cmd={:?}", json_args);
        let j = parse_single_json(&out);
        assert_eq!(j["exit_code"], 1);
        assert!(j["error"].as_str().unwrap().contains("junction-config.json"));
    }

    // Damaged files must still exist with exact original contents
    assert_eq!(
        std::fs::read_to_string(&cfg_path).unwrap(),
        corrupt_primary,
        "corrupt junction-config.json must not be overwritten or deleted"
    );
    assert_eq!(
        std::fs::read_to_string(&bak_path).unwrap(),
        corrupt_bak,
        "corrupt junction-config.json.bak must not be overwritten or deleted"
    );

    // Part C: Home with real backup data in backup/ but NO junction-config.json and NO .bak
    // (e.g. after Windows format before cloud drive downloads the list) -> CLI exits 1
    let missing_with_backups = TempCliEnv::new("missing_cfg_with_backups", true);
    let bdir = missing_with_backups
        .home
        .join("backup")
        .join("SavedGame_12345678");
    std::fs::create_dir_all(&bdir).unwrap();
    std::fs::write(bdir.join("SavedGame_12345678.tar.zst"), b"real-backup").unwrap();

    for cmd in cmds {
        let out = missing_with_backups.run(cmd);
        assert_eq!(
            out.status.code(),
            Some(1),
            "missing-with-backups text cmd={:?}",
            cmd
        );
        assert_eq!(stdout_utf8(&out), "");
        assert!(!stderr_utf8(&out).trim().is_empty());

        let mut json_args: Vec<&str> = cmd.to_vec();
        json_args.push("--json");
        let out = missing_with_backups.run(&json_args);
        assert_eq!(
            out.status.code(),
            Some(1),
            "missing-with-backups json cmd={:?}",
            json_args
        );
        let j = parse_single_json(&out);
        assert_eq!(j["exit_code"], 1);
    }
    assert!(
        !missing_with_backups
            .home
            .join(".lrgex")
            .join("junction-config.json")
            .exists(),
        "CLI must not create an empty config when backups exist"
    );

    // Part D: Scheduled `-sync` and `-autorestore` on real exe in unread state exit 1,
    // delete nothing, and write neither sync-status.json nor last-sync-complete.
    let copied_exe = broken.home.join("LRGEXRestore.exe");
    std::fs::copy(BIN, &copied_exe).unwrap();
    let keep_backup = broken.home.join("backup").join("KeepMe");
    std::fs::create_dir_all(&keep_backup).unwrap();
    std::fs::write(keep_backup.join("KeepMe.tar.zst"), b"keep").unwrap();

    let os_state_broken = broken.root.join("os_state.json");
    std::fs::write(&os_state_broken, "{}").unwrap();
    for flag in ["-sync", "-autorestore"] {
        let out = Command::new(&copied_exe)
            .arg(flag)
            .env_remove("LRGEX_RESTORE_HOME")
            .env("LRGEX_TEST_OS_STATE", &os_state_broken)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run legacy flag in unread state");
        assert_eq!(
            out.status.code(),
            Some(1),
            "real exe {} must exit 1 when folder list cannot be read",
            flag
        );
    }
    assert!(keep_backup.join("KeepMe.tar.zst").exists());
    assert!(!broken.home.join(".lrgex").join("sync-status.json").exists());
    assert!(!broken.home.join(".lrgex").join("last-sync-complete").exists());
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), corrupt_primary);
}

#[test]
fn test_closed_pipe_does_not_panic() {
    let env = TempCliEnv::new("closed_pipe", true);

    let mut big_log = String::new();
    for i in 0..800 {
        big_log.push_str(&format!(
            "2026-12-22 05:00:00 PM [INFO] log line number {} with some padding payload to fill pipe buffer\n",
            i
        ));
    }
    std::fs::write(env.home.join(".lrgex").join("sync.log"), big_log).unwrap();

    let mut child = Command::new(BIN)
        .args(["log", "--tail", "800"])
        .env("LRGEX_RESTORE_HOME", &env.home)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn child");

    // Immediately close stdout pipe before reading anything
    drop(child.stdout.take());

    let out = child.wait_with_output().expect("wait child");
    let err = stderr_utf8(&out);
    assert!(
        !err.contains("panicked at") && !err.contains("CRASH:"),
        "closed pipe must not panic; stderr={}",
        err
    );
}

#[test]
fn test_legacy_autorestore_flag_stays_on_legacy_path() {
    let env = TempCliEnv::new("legacy_ar", true);
    env.write_config(&serde_json::json!({
        "Junctions": [],
        "SyncIntervalMinutes": 1440,
        "ExcludedNames": [],
        "MaxVersions": 2
    }));

    // Copy the real exe into the isolated temp home so `-autorestore` uses the temp home's
    // own directory (never touching target/debug or the host PC's real home).
    let copied_exe = env.home.join("LRGEXRestore.exe");
    std::fs::copy(BIN, &copied_exe).unwrap();

    let os_state_ar = env.root.join("os_state.json");
    std::fs::write(&os_state_ar, "{}").unwrap();
    let out = Command::new(&copied_exe)
        .arg("-autorestore")
        .env_remove("LRGEX_RESTORE_HOME")
        .env("LRGEX_TEST_OS_STATE", &os_state_ar)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run -autorestore");

    // Must exit 0 on legacy path (if misrouted to CLI, it would exit 2 as unknown option)
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout_utf8(&out), "");

    // Also verify Rule (4): with no LRGEX_RESTORE_HOME env var, CLI uses exe_dir when it is a real home
    let out = Command::new(&copied_exe)
        .args(["status", "--json"])
        .env_remove("LRGEX_RESTORE_HOME")
        .env("LRGEX_TEST_OS_STATE", &os_state_ar)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run status from exe_dir home");
    assert_eq!(out.status.code(), Some(0));
    let j = parse_single_json(&out);
    assert_eq!(j["initialized"], true);
    assert_eq!(
        win32_long_path(Path::new(j["home"].as_str().unwrap())).to_lowercase(),
        win32_long_path(&env.home).to_lowercase()
    );
}
