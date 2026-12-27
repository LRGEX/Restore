//! Step 7.1: the real `assets/lr.cmd` with the real `LRGEXRestore.exe`, typed in CMD,
//! PowerShell and batch files, against temporary homes only.
//!
//! The rule under test: `R&D` never leads to `R`. `lr` works on the exact folder that
//! was typed, or it stops with exit 2 and touches nothing.

#![cfg(windows)]

use serde_json::{json, Value};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

const BIN: &str = env!("CARGO_BIN_EXE_LRGEXRestore");
static SEQ: AtomicU64 = AtomicU64::new(0);
/// Backups share one machine-wide lock, so these tests run one at a time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

struct Env {
    root: PathBuf,
    app: PathBuf,
    home: PathBuf,
    /// The folder with the customer's folders. Terminals start here.
    work: PathBuf,
}

impl Env {
    /// `app_name`: name of the folder that holds the app and `lr.cmd`.
    fn new(app_name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "lrgex_lrcmd_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        let env = Self {
            app: root.join(app_name),
            home: root.join("home"),
            work: root.join("work"),
            root,
        };
        for d in [&env.app, &env.home.join(".lrgex"), &env.work] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(env.home.join(".lrgex").join("home"), "").unwrap();
        std::fs::copy(BIN, env.app.join("LRGEXRestore.exe")).unwrap();
        std::fs::write(env.app.join("lr.cmd"), include_str!("../assets/lr.cmd")).unwrap();
        env
    }

    /// Create `work\<name>\save.txt` holding `text`.
    fn folder(&self, name: &str, text: &str) -> String {
        let dir = self.work.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("save.txt"), text).unwrap();
        dir.to_string_lossy().to_string()
    }

    fn text(&self, name: &str) -> String {
        std::fs::read_to_string(self.work.join(name).join("save.txt")).unwrap()
    }

    fn list(&self) -> Vec<String> {
        let path = self.home.join(".lrgex").join("junction-config.json");
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Vec::new();
        };
        let v: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).unwrap();
        v["Junctions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|j| j["SourcePath"].as_str().unwrap().to_string())
            .collect()
    }

    /// Is a folder with exactly this name in the protected list?
    fn has(&self, name: &str) -> bool {
        self.list().iter().any(|p| p.ends_with(&format!("\\{name}")))
    }

    fn backups(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.home.join("backup"))
            .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
            .unwrap_or_default();
        names.sort();
        names
    }

    fn command(&self, program: &str) -> Command {
        let mut c = Command::new(program);
        let path = std::env::var("PATH").unwrap_or_default();
        c.env("PATH", format!("{};{}", self.app.display(), path))
            .env("LRGEX_RESTORE_HOME", &self.home)
            .env("LRGEX_TEST_SCAN_PROFILE", self.root.join("scan_profile"))
            .current_dir(&self.work)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(0x08000000u32);
        c
    }

    /// Type lines in an open CMD window. Returns everything it showed.
    fn cmd(&self, lines: &[&str]) -> String {
        let mut child = self
            .command("cmd.exe")
            .args(["/d", "/q", "/k"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        // UTF-8, so the test can type Arabic.
        let text = format!("chcp 65001 >nul\r\n{}\r\necho WINDOW-OPEN\r\n", lines.join("\r\n"));
        child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
        let shown = show(&child.wait_with_output().unwrap());
        assert!(shown.contains("WINDOW-OPEN"), "lr closed the CMD window:\n{shown}");
        shown
    }

    /// Run a PowerShell script file with `lr` in PATH.
    fn powershell(&self, program: &str, script: &str) -> String {
        let file = self.root.join("test.ps1");
        // With BOM, so Windows PowerShell 5.1 reads it as UTF-8.
        std::fs::write(&file, format!("\u{feff}{script}")).unwrap();
        let out = self
            .command(program)
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&file)
            .output()
            .unwrap();
        show(&out)
    }

    /// `cmd /c <line>` exactly as written.
    fn cmd_c(&self, line: &str) -> Output {
        self.command("cmd.exe").raw_arg(format!("/d /c {line}")).output().unwrap()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn show(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Windows PowerShell 5.1 is part of Windows. PowerShell 7 is used when installed.
fn powershells() -> Vec<&'static str> {
    let mut all = vec!["powershell.exe"];
    if Command::new("pwsh.exe")
        .args(["-NoProfile", "-Command", "exit 0"])
        .creation_flags(0x08000000u32)
        .output()
        .is_ok_and(|o| o.status.success())
    {
        all.push("pwsh.exe");
    }
    all
}

/// Protect and back up `names`, then change every file, so a restore can be seen.
fn protected(env: &Env, names: &[&str]) {
    for name in names {
        env.folder(name, "backup");
        let path = env.work.join(name);
        let out = env
            .command(BIN)
            .raw_arg(format!("add \"{}\"", path.display()))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "add {name}: {}", show(&out));
        env.folder(name, "newer");
    }
}

#[test]
fn test_cmd_without_quotes_stops_and_touches_nothing() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let env = Env::new("app");
    protected(&env, &["R", "R&D", "S", "S & T", "AB", "A^B", r"Sub", r"Sub&More\Saves"]);
    env.folder("OnlyDisk", "x");
    env.folder("OnlyDisk&Here", "x");
    env.folder("&Zz", "x");
    protected(&env, &["OnlyDisk"]);
    let (list, backups) = (env.list(), env.backups());
    let w = env.work.to_string_lossy().to_string();

    for typed in [
        format!(r"lr restore --yes {w}\R&D"),
        format!(r"lr restore --yes {w}\S & T"),
        r"lr restore --yes R&D".into(),
        r"lr restore --yes .\R&D".into(),
        r"lr restore --yes Sub&More\Saves".into(),
        format!(r"lr restore --yes {w}\A^B"),
        r"lr restore --yes A^B".into(),
        format!(r"lr remove --delete-backup --yes {w}\R&D"),
        r"lr remove --delete-backup --yes S & T".into(),
        // Not in the list, only on the disk
        format!(r"lr remove --delete-backup --yes {w}\OnlyDisk&Here"),
        format!(r"lr sync {w}\R&D"),
        format!(r"lr versions {w}\R&D"),
        format!(r"lr versions restore --yes {w}\R 20260101_000000&D"),
        format!(r"lr repair {w}\R&D"),
        format!(r#"lr repair "{w}\R" {w}\S&T"#),
        format!(r"lr config set auto-restore {w}\R off&D"),
        format!(r"lr add {w}\R&D"),
        format!(r"lr add {w}\&Zz"),
        format!(r"lr init --yes --no-schedule --no-rightclick {w}\R&D"),
    ] {
        let shown = env.cmd(&[&typed, "echo CODE=%ERRORLEVEL%"]);
        println!("CMD  {}\n     {}", typed.replace(&w, "."), stop_line(&shown).replace(&w, "."));
        if typed.starts_with("lr repair ") && !typed.contains('"') {
            // Only one path arrives, so it is a usage error. Nothing happens either way.
            assert!(shown.contains("Usage: lr repair"), "{typed}\n{shown}");
        } else {
            assert!(shown.contains("Did you mean \""), "{typed}\n{shown}");
        }
        assert_eq!(env.list(), list, "list changed by: {typed}");
        assert_eq!(env.backups(), backups, "backups changed by: {typed}");
        for name in ["R", "R&D", "S", "S & T", "AB", "A^B", "Sub", r"Sub&More\Saves", "OnlyDisk"] {
            assert_eq!(env.text(name), "newer", "{name} was touched by: {typed}");
        }
        assert!(!env.work.join("R").join(".lrgex").exists());
    }

    // The exit code is 2, and a file that exists next to it counts for export.
    let shown = env.cmd(&[&format!(r"lr restore --yes {w}\R || echo STOPPED")]);
    assert!(shown.contains("STOPPED"), "{shown}");
    let out = env.cmd_c(&format!(r"lr restore --yes {w}\R"));
    assert_eq!(out.status.code(), Some(2));
    let out = env.cmd_c(&format!(r"lr restore --yes --json {w}\R"));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["exit_code"], json!(2));
    std::fs::write(env.work.join("a&b.json"), "{}").unwrap();
    let shown = env.cmd(&[&format!(r"lr config export {w}\a&b.json")]);
    assert!(shown.contains("Did you mean"), "{shown}");
    assert!(!env.work.join("a").exists());
}

/// `R&D` was deleted and is not in the list, so nothing shows that the path was cut.
#[test]
fn test_cmd_needs_quotes_even_when_nothing_shows_the_cut() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let env = Env::new("app");
    protected(&env, &["R"]);
    let (list, backups) = (env.list(), env.backups());
    let w = env.work.to_string_lossy().to_string();
    let before = r#"{"Junctions":[]}"#;
    std::fs::write(env.work.join("a"), before).unwrap();
    env.folder("New", "x");

    for typed in [
        format!(r"lr restore --yes {w}\R&D"),
        r"lr restore -y R&D".into(),
        format!(r"lr remove --delete-backup --yes {w}\R&D"),
        r"lr remove --yes R&D".into(),
        format!(r"lr remove {w}\R&D"),
        r"lr remove R&D".into(),
        format!(r#"lr repair {w}\R "{w}\New""#),
        format!(r#"lr repair "{w}\R" {w}\New&More"#),
        format!(r"lr config export {w}\a&x.json"),
        format!(r"lr config export {w}\list&x.json"),
        format!(r"lr versions restore --yes {w}\R 20260101_000000&D"),
        format!(r"lr config import --yes {w}\a&b.json"),
        format!(r"lr init --yes --no-schedule --no-rightclick {w}\R&D"),
        // Without --yes there is a question with the full path. Nobody is there to answer it.
        format!(r"lr restore {w}\R&D"),
    ] {
        let shown = env.cmd(&[&typed]);
        let want = if typed.starts_with("lr restore ") && !typed.contains(" --yes ") && !typed.contains(" -y ") {
            "Re-run with --yes to confirm."
        } else {
            "Put it in quotes: \""
        };
        assert!(shown.contains(want), "{typed}\n{shown}");
        println!("CMD  {}  -> stopped", typed.replace(&w, "."));
        assert_eq!((env.list(), env.backups()), (list.clone(), backups.clone()), "{typed}");
        assert_eq!(env.text("R"), "newer", "{typed}");
        assert_eq!(std::fs::read_to_string(env.work.join("a")).unwrap(), before, "{typed}");
        assert!(!env.work.join("list").exists(), "{typed}");
    }
    assert_eq!(env.cmd_c(&format!(r"lr restore --yes {w}\R")).status.code(), Some(2));

    // In quotes it works, also with --yes.
    env.cmd(&[&format!(r#"lr config export "{w}\a&x.json""#)]);
    assert!(env.work.join("a&x.json").exists());
    env.cmd(&[&format!(r#"lr restore --yes "{w}\R""#)]);
    assert_eq!(env.text("R"), "backup");
    env.cmd(&[r#"lr remove --delete-backup --yes "R""#]);
    assert!(env.list().is_empty() && env.backups().is_empty());
}

/// Set the file version of a copied exe (`VS_FIXEDFILEINFO`).
fn set_version(exe: &std::path::Path, major: u16, minor: u16, patch: u16) {
    let mut bytes = std::fs::read(exe).unwrap();
    let at = bytes
        .windows(4)
        .position(|w| w == 0xFEEF_04BDu32.to_le_bytes())
        .expect("version block");
    bytes[at + 8..at + 12].copy_from_slice(&((major as u32) << 16 | minor as u32).to_le_bytes());
    bytes[at + 12..at + 16].copy_from_slice(&((patch as u32) << 16).to_le_bytes());
    std::fs::write(exe, bytes).unwrap();
}

/// The installed app hands the command to a newer app in the home folder, and never
/// starts an older one.
#[test]
fn test_newer_app_in_the_home_folder_runs_the_command() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let env = Env::new("app");
    let home_exe = env.home.join("LRGEXRestore.exe");

    // A copy of cmd.exe shows which app ran: only it understands "/c exit 7".
    let cmd_exe = PathBuf::from(std::env::var("ComSpec").unwrap());
    std::fs::copy(&cmd_exe, &home_exe).unwrap();
    set_version(&home_exe, 99, 0, 0);
    let shown = env.cmd(&["lr /c exit 7", "echo CODE=%ERRORLEVEL%="]);
    assert!(shown.contains("CODE=7="), "{shown}");

    let own: Vec<u16> = env!("CARGO_PKG_VERSION").split('.').map(|n| n.parse().unwrap()).collect();
    for (a, b, c) in [(1, 7, 5), (own[0], own[1], own[2])] {
        set_version(&home_exe, a, b, c);
        let shown = env.cmd(&["lr /c exit 7", "echo CODE=%ERRORLEVEL%="]);
        assert!(shown.contains("CODE=2="), "v{a}.{b}.{c}\n{shown}");
    }
    std::fs::write(&home_exe, "not an app").unwrap();
    assert_eq!(env.cmd_c("lr status").status.code(), Some(0));

    // The exact path also arrives through two apps.
    std::fs::copy(BIN, &home_exe).unwrap();
    set_version(&home_exe, 99, 0, 0);
    for name in ["R", "R&D", "R & D"] {
        env.folder(name, "x");
    }
    let w = env.work.to_string_lossy().to_string();
    let shown = env.cmd(&[&format!(r"lr add --no-sync {w}\R&D")]);
    assert!(shown.contains("Did you mean") && env.list().is_empty(), "{shown}");
    env.cmd(&[&format!(r#"lr add --no-sync "{w}\R""#)]);
    assert!(env.has("R") && env.list().len() == 1);
    for ps in powershells() {
        env.powershell(ps, &format!("lr add '{w}\\R&D' --no-sync\r\nlr add '{w}\\R & D' --no-sync"));
        assert!(env.has("R&D") && env.has("R & D") && env.list().len() == 3, "{ps} {:?}", env.list());
        assert!(env.powershell(ps, "lr").contains("First steps:"), "{ps}");
    }
}

fn stop_line(shown: &str) -> String {
    shown
        .lines()
        .filter_map(|l| l.find("Did you mean").or(l.find("Usage: lr")).map(|i| l[i..].to_string()))
        .next()
        .unwrap_or_else(|| shown.to_string())
}

#[test]
fn test_cmd_with_quotes_works_on_the_exact_folder() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let env = Env::new("app");
    protected(&env, &["R", "R&D", "R & D", "A^B", "AB"]);
    let w = env.work.to_string_lossy().to_string();
    let all = ["R", "R&D", "R & D", "A^B", "AB"];
    for name in all {
        for n in all {
            env.folder(n, "newer");
        }
        let shown = env.cmd(&[&format!(r#"lr restore --yes "{w}\{name}""#)]);
        for n in all {
            let want = if n == name { "backup" } else { "newer" };
            assert_eq!(env.text(n), want, "restore {name} -> {n}\n{shown}");
        }
        println!("CMD  lr restore --yes \".\\{name}\"  -> only {name} restored");
    }
    // A name in quotes is exact too, and a normal folder needs no quotes.
    env.cmd(&[r#"lr remove "R""#]);
    assert!(!env.has("R") && env.has("R&D") && env.has("R & D"), "{:?}", env.list());
    env.folder("Plain", "x");
    env.cmd(&[&format!(r"lr add {w}\Plain")]);
    assert!(env.has("Plain"));
}

#[test]
fn test_powershell_works_on_the_exact_folder() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let names = [
        "R", "R&D", "R & D", "a&&b", "a^b", "ab", "100%TEMP%x", "Wow!", "A=B,C;D",
        "My Games (2)", "ملف&حفظ",
    ];
    for ps in powershells() {
        for app in ["app", "My R&D Cloud", "Wow! 100% (x)"] {
            let env = Env::new(app);
            // Every name once. For the other app folders the difficult one is enough.
            let names = if app == "app" { &names[..] } else { &names[1..2] };
            for name in names {
                env.folder(name, "x");
            }
            let w = env.work.to_string_lossy().to_string();
            for name in names {
                let shown = env.powershell(
                    ps,
                    &format!("lr add '{w}\\{name}' --no-sync\r\n\"CODE=$LASTEXITCODE\""),
                );
                assert!(shown.contains("CODE=0"), "{ps} {app} {name}\n{shown}");
                let want = format!("\\{}", name);
                let last = env.list().pop().unwrap();
                assert!(last.ends_with(&want), "{ps}: typed {name}, got {last}");
                if app == "app" {
                    println!("{ps}  lr add '.\\{name}'  -> {}", last.rsplit('\\').next().unwrap());
                }
            }
            assert_eq!(env.list().len(), names.len());
        }

        // Destructive commands hit only the typed folder.
        let env = Env::new("app");
        protected(&env, &["R", "R&D"]);
        let w = env.work.to_string_lossy().to_string();
        env.powershell(ps, &format!("lr restore --yes '{w}\\R&D'"));
        assert_eq!((env.text("R"), env.text("R&D")), ("newer".into(), "backup".into()));
        env.powershell(ps, "lr remove 'R&D' --delete-backup --yes");
        assert!(env.has("R") && !env.has("R&D"));
        assert_eq!(env.backups().len(), 1);
        println!("{ps}  restore and remove 'R&D'  -> R untouched");

        // Special characters never run anything or create a file.
        let shown = env.powershell(
            ps,
            "lr add 'C:\\A^>pwn.txt'\r\n\"CODE=$LASTEXITCODE\"\r\nlr add 'C:\\A^&echo_INJECTED'\r\nlr add 'C:\\A&echo INJECTED'",
        );
        assert!(shown.contains("CODE=2"), "{shown}");
        assert!(!env.work.join("pwn.txt").exists());
        assert!(!shown.contains("is not recognized"), "{shown}");

        // The help example that clears the exclusions
        let shown = env.powershell(
            ps,
            "lr config set exclusions 'cache,temp'\r\nlr config set exclusions \" \"\r\nlr config show",
        );
        assert!(shown.contains("Exclusions:    (none)"), "{shown}");
    }
}

#[test]
fn test_exit_codes_pipes_and_batch_files() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for app in ["app", "My R&D Cloud", "Wow! A=B 100%"] {
        let env = Env::new(app);
        protected(&env, &["R", "R&D"]);
        let w = env.work.to_string_lossy().to_string();

        // Open CMD window: && and || see the real result.
        let shown = env.cmd(&[
            "lr status >nul && echo GOOD-AND",
            "lr status >nul || echo WRONG-OR",
            "lr nonsense 2>nul && echo WRONG-AND",
            "lr nonsense 2>nul || echo GOOD-OR",
            "lr list --json > list.json",
            "lr list | find \"R\" >nul && echo GOOD-PIPE",
        ]);
        for good in ["GOOD-AND", "GOOD-OR", "GOOD-PIPE"] {
            assert!(shown.lines().any(|l| l.ends_with(good)), "{app}: {good}\n{shown}");
        }
        for wrong in ["WRONG-AND", "WRONG-OR"] {
            assert!(!shown.lines().any(|l| l.ends_with(wrong)), "{app}: {wrong}\n{shown}");
        }
        let raw = std::fs::read(env.work.join("list.json")).unwrap();
        serde_json::from_slice::<Value>(&raw).expect("clean JSON through lr.cmd");

        // Batch file: lr.cmd must not end it.
        let bat = env.root.join("job.cmd");
        std::fs::write(
            &bat,
            format!(
                "@echo off\r\ncall lr nonsense 2>nul\r\necho CODE=%ERRORLEVEL%\r\ncall lr restore --yes \"{w}\\R&D\"\r\necho AFTER=%ERRORLEVEL%\r\n"
            ),
        )
        .unwrap();
        let shown = show(&env.cmd_c(&format!("\"{}\"", bat.display())));
        assert!(shown.contains("CODE=2") && shown.contains("AFTER=0"), "{app}\n{shown}");
        assert_eq!((env.text("R"), env.text("R&D")), ("newer".into(), "backup".into()));

        // Started by its full path with something behind it: refused, nothing done.
        let lr = env.app.join("lr.cmd");
        for tail in ["sync && echo NEXT", "sync & echo NEXT", "status > out.txt"] {
            let out = env.cmd_c(&format!("\"\"{}\" {tail}\"", lr.display()));
            assert_eq!(out.status.code(), Some(2), "{app} {tail}: {}", show(&out));
            assert!(show(&out).contains("nothing was done"), "{}", show(&out));
        }
        // The same without anything behind it works.
        let out = env.cmd_c(&format!("\"\"{}\" status\"", lr.display()));
        assert_eq!(out.status.code(), Some(0), "{app}: {}", show(&out));
    }

    let env = Env::new("app");
    for ps in powershells() {
        let shown = env.powershell(ps, "lr nonsense 2>$null\r\n\"BAD=$LASTEXITCODE\"\r\n$j = lr list --json | ConvertFrom-Json\r\n\"JSON=$($LASTEXITCODE)\"");
        assert!(shown.contains("BAD=2") && shown.contains("JSON=0"), "{ps}\n{shown}");
    }
}

#[test]
fn test_lr_alone_shows_the_help_page() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let env = Env::new("app");
    let help = show(&env.cmd_c("lr help"));
    assert!(help.contains("First steps:"));
    assert_eq!(show(&env.cmd_c("lr")), help);
    assert!(env.cmd(&["lr"]).contains("First steps:"));
    for ps in powershells() {
        assert!(env.powershell(ps, "lr").contains("First steps:"), "{ps}");
    }
}
