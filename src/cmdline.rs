//! What the customer really typed (plan step 7.1).
//!
//! Windows cuts an unquoted path at `&` and drops `^` BEFORE this app starts, so
//! `C:\R&D` can arrive as `C:\R`. The rule here: `lr` works on the exact folder that
//! was typed, or it stops and touches nothing. It never guesses.
//!
//! - Started by `lr.cmd` directly (PowerShell, scripts, tools): Windows still knows the
//!   full line, and `lr.cmd` passes it on. `Typed::read` takes the arguments from it.
//! - Typed in an open CMD window: the full line is gone. `find_cut_path` looks for
//!   another folder that could be what was meant.

use std::path::{Path, PathBuf};

const LINE_VAR: &str = "LR_CMDLINE";
const FULL_VAR: &str = "LR_FULL";
const LAUNCHER: &str = "\\lr.cmd";

/// The arguments of this process, as the customer typed them.
pub struct Typed {
    /// Includes `argv[0]`, like `std::env::args()`.
    pub args: Vec<String>,
    /// Started through `lr.cmd` (not `LRGEXRestore.exe` itself).
    pub via_lr: bool,
    /// Arguments that CMD may have cut or changed, because they were not fully inside
    /// quotes. Always empty when the full line is known.
    pub unsure: Vec<String>,
    /// What `lr.cmd` passed on, for `hand_to`.
    line: Option<std::ffi::OsString>,
    full: bool,
}

impl Typed {
    /// Read the arguments and remove the `lr.cmd` variables, so no program started by
    /// the app inherits them. Must run first in `main`, before any thread starts.
    pub fn read() -> Result<Self, String> {
        let line = std::env::var_os(LINE_VAR);
        let full = std::env::var_os(FULL_VAR).is_some();
        std::env::remove_var(LINE_VAR);
        std::env::remove_var(FULL_VAR);

        let via_lr = line.is_some();
        let kept = line.clone();
        let own: Vec<String> = std::env::args().collect();
        if full {
            let line = line
                .and_then(|l| l.into_string().ok())
                .ok_or_else(|| UNCLEAR_MSG.to_string())?;
            let mut args: Vec<String> = own.into_iter().take(1).collect();
            args.extend(args_from_full_line(&line)?);
            return Ok(Self { args, via_lr, unsure: Vec::new(), line: kept, full });
        }

        let words = split_words(&own_command_line());
        let unsure = if words.len() == own.len() {
            own.iter()
                .zip(&words)
                .skip(1)
                .filter(|(_, w)| !w.quoted)
                .map(|(a, _)| a.clone())
                .collect()
        } else {
            // Cannot tell which one had quotes: check all of them.
            own.iter().skip(1).cloned().collect()
        };
        Ok(Self { args: own, via_lr, unsure, line: kept, full })
    }

    /// Let another `LRGEXRestore.exe` run this command, exactly as it was typed, and
    /// return its exit code. `None`: it could not be started.
    #[cfg(windows)]
    pub fn hand_to(&self, exe: &Path) -> Option<i32> {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new(exe);
        cmd.raw_arg(after_program(&own_command_line()));
        if let Some(line) = &self.line {
            cmd.env(LINE_VAR, line);
        }
        if self.full {
            cmd.env(FULL_VAR, "1");
        }
        cmd.status().ok()?.code()
    }

    #[cfg(not(windows))]
    pub fn hand_to(&self, _exe: &Path) -> Option<i32> {
        None
    }
}

const UNCLEAR_MSG: &str = "Could not read the command for sure, so nothing was done. Put paths in quotes, and do not use < > | & outside quotes when you start lr.cmd by its full path.";

#[cfg(windows)]
fn own_command_line() -> String {
    use windows_sys::Win32::System::Environment::GetCommandLineW;
    unsafe {
        let p = GetCommandLineW();
        if p.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }
}

#[cfg(not(windows))]
fn own_command_line() -> String {
    String::new()
}

/// The command line without the program itself, untouched.
fn after_program(line: &str) -> &str {
    let end = match line.strip_prefix('"') {
        Some(rest) => rest.find('"').map(|i| i + 2),
        None => line.find([' ', '\t']),
    };
    end.map_or("", |i| line[i..].trim_start())
}

#[derive(Debug, PartialEq, Eq)]
struct Word {
    text: String,
    /// The whole word was inside quotes, so CMD did not touch it.
    quoted: bool,
}

/// Split a command line by the normal Windows rules (the same ones Rust uses for
/// `std::env::args`), and remember which words were fully inside quotes.
fn split_words(line: &str) -> Vec<Word> {
    let chars: Vec<char> = line.chars().collect();
    let mut words = Vec::new();
    let mut i = 0;
    loop {
        while i < chars.len() && matches!(chars[i], ' ' | '\t') {
            i += 1;
        }
        if i >= chars.len() {
            return words;
        }
        let mut text = String::new();
        let mut in_quotes = false;
        let mut quoted = true;
        while i < chars.len() {
            let c = chars[i];
            match c {
                ' ' | '\t' if !in_quotes => break,
                '\\' => {
                    let start = i;
                    while i < chars.len() && chars[i] == '\\' {
                        i += 1;
                    }
                    let slashes = i - start;
                    quoted &= in_quotes;
                    if chars.get(i) == Some(&'"') {
                        text.extend(std::iter::repeat_n('\\', slashes / 2));
                        if slashes % 2 == 1 {
                            text.push('"');
                            i += 1;
                        }
                    } else {
                        text.extend(std::iter::repeat_n('\\', slashes));
                    }
                }
                '"' => {
                    if in_quotes && chars.get(i + 1) == Some(&'"') {
                        text.push('"');
                        i += 2;
                    } else {
                        in_quotes = !in_quotes;
                        i += 1;
                    }
                }
                _ => {
                    quoted &= in_quotes;
                    text.push(c);
                    i += 1;
                }
            }
        }
        words.push(Word { text, quoted });
    }
}

/// Arguments from the full line of the `cmd.exe` that Windows started for `lr.cmd`,
/// for example `cmd.exe /c ""C:\Cloud\lr.cmd" add C:\R&D"`.
fn args_from_full_line(line: &str) -> Result<Vec<String>, String> {
    let unclear = || UNCLEAR_MSG.to_string();
    // ASCII lowercase keeps every byte position.
    let at = line.to_ascii_lowercase().find(LAUNCHER).ok_or_else(unclear)?;
    let (before, after) = (&line[..at], &line[at + LAUNCHER.len()..]);

    // An odd number of quotes before the path means one is still open here.
    let one_open = before.matches('"').count() % 2 == 1;
    let (rest, wrapped) = match after.chars().next() {
        Some('"') => (&after[1..], !one_open),
        None | Some(' ' | '\t') => (after, one_open),
        Some(_) => return Err(unclear()),
    };
    let rest = if wrapped {
        rest.trim_end().strip_suffix('"').ok_or_else(unclear)?
    } else {
        rest
    };

    // Node.js tools write every special character as ^ plus the character.
    let rest = if rest.trim_start().starts_with("^\"") {
        let mut out = String::with_capacity(rest.len());
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            out.extend(if c == '^' { chars.next() } else { Some(c) });
        }
        out
    } else {
        rest.to_string()
    };

    // Outside quotes these belong to the shell (`> file`, `&& next`), not to lr.
    let mut in_quotes = false;
    let mut prev = ' ';
    for c in rest.chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            '<' | '>' | '|' if !in_quotes => return Err(unclear()),
            '&' if !in_quotes && matches!(prev, ' ' | '\t') => return Err(unclear()),
            _ => {}
        }
        prev = c;
    }
    Ok(split_words(&rest).into_iter().map(|w| w.text).collect())
}

/// `true` when CMD could have turned `real` into `typed`: it cuts at `&` (also with
/// spaces before it) and drops `^`.
fn could_be_cut_from(typed: &str, real: &str) -> bool {
    let norm = |s: &str| s.replace('/', "\\").to_lowercase();
    let typed = norm(typed);
    let real = norm(real);
    let without_caret = real.replace('^', "");
    match without_caret.strip_prefix(&typed) {
        Some("") => real != without_caret,
        Some(rest) => rest.trim_start().starts_with('&'),
        None => false,
    }
}

/// Another folder that `typed` could have been before CMD cut it, from the protected
/// `list` or from the disk next to it. `None` means the typed path is safe to use.
/// `files_too`: the path is a file (export, import), so files count as well.
pub fn find_cut_path(typed: &str, list: &[String], files_too: bool) -> Option<PathBuf> {
    let typed = typed.trim();
    let mut full = crate::ops::normalize_user_path(typed).to_string_lossy().to_string();
    // `C:\Work\` can be the start of `C:\Work\&More`.
    let ends_open = typed.ends_with(['\\', '/']);
    if ends_open && !full.ends_with('\\') {
        full.push('\\');
    }
    let bare_name = !typed.contains(['\\', '/']);

    for entry in list {
        let entry = crate::pathutil::expand_short_path(&crate::pathutil::expand(entry));
        let named_like_it = bare_name
            && entry.split(['\\', '/']).any(|part| could_be_cut_from(typed, part));
        if named_like_it || could_be_cut_from(&full, &entry) {
            return Some(PathBuf::from(entry));
        }
    }

    let dir = if ends_open {
        Path::new(&full)
    } else {
        Path::new(&full).parent()?
    };
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| could_be_cut_from(&full, &p.to_string_lossy()) && (files_too || p.is_dir()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\WINDOWS\system32\cmd.exe";

    fn full(rest: &str) -> Result<Vec<String>, String> {
        args_from_full_line(rest)
    }

    #[test]
    fn test_split_words_follows_windows_rules_and_knows_quotes() {
        let w = |t: &str, q: bool| Word { text: t.into(), quoted: q };
        assert_eq!(
            split_words(r#"add "C:\R & D" C:\R --yes"#),
            vec![w("add", false), w(r"C:\R & D", true), w(r"C:\R", false), w("--yes", false)]
        );
        // Only partly inside quotes: CMD could still cut the rest.
        assert_eq!(split_words(r#""C:\Work"\R"#), vec![w(r"C:\Work\R", false)]);
        assert_eq!(split_words(r#"a "" b"#), vec![w("a", false), w("", true), w("b", false)]);
        // Backslashes count only in front of a quote.
        assert_eq!(split_words(r#""C:\R\\" x"#), vec![w(r"C:\R\", true), w("x", false)]);
        assert_eq!(split_words(r#"a\"b "c""d""#), vec![w(r#"a"b"#, false), w(r#"c"d"#, true)]);
        assert!(split_words("  ").is_empty());
    }

    #[test]
    fn test_after_program() {
        assert_eq!(after_program(r#""C:\My App\x.exe"  add "C:\R" C:\S"#), r#"add "C:\R" C:\S"#);
        assert_eq!(after_program(r"C:\x.exe status"), "status");
        assert_eq!(after_program(r#""C:\x.exe""#), "");
        assert_eq!(after_program(r"C:\x.exe"), "");
    }

    #[test]
    fn test_full_line_gives_the_exact_path_from_every_kind_of_caller() {
        let want = vec!["add".to_string(), r"C:\R&D".to_string(), "--no-sync".to_string()];
        for line in [
            // PowerShell and Python
            format!(r#"{EXE} /c ""C:\My Cloud\lr.cmd" add C:\R&D --no-sync""#),
            format!(r#""{EXE}" /c ""C:\R&D Cloud\LR.CMD" add C:\R&D --no-sync""#),
            // Quotes only around the path of lr.cmd, or around the whole command, or none
            format!(r#"{EXE} /c "C:\My Cloud\lr.cmd" add C:\R&D --no-sync"#),
            format!(r#"{EXE} /s /c "C:\Cloud\lr.cmd add C:\R&D --no-sync""#),
            format!(r"{EXE} /c C:\Cloud\lr.cmd add C:\R&D --no-sync"),
            // Node.js tools
            format!(r#"{EXE} /d /s /c "C:\Cloud\lr.cmd ^"add^" ^"C:\R^&D^" ^"--no-sync^"""#),
        ] {
            assert_eq!(full(&line).as_ref(), Ok(&want), "{line}");
        }
        for name in [r"C:\100%TEMP%x", r"C:\a^b", r"C:\Wow!", r"C:\A=B,C;D", r"C:\a&&b", "C:\\ملف&حفظ"] {
            let line = format!(r#"{EXE} /c ""C:\Cloud\lr.cmd" add {name}""#);
            assert_eq!(full(&line).unwrap(), vec!["add", name]);
        }
        let line = format!(r#"{EXE} /c ""C:\Cloud\lr.cmd" add "C:\R & D <x> | y"""#);
        assert_eq!(full(&line).unwrap(), vec!["add", r"C:\R & D <x> | y"]);
        // No arguments (also a double-click on lr.cmd)
        assert!(full(&format!(r#"{EXE} /c ""C:\Cloud\lr.cmd" ""#)).unwrap().is_empty());
    }

    #[test]
    fn test_full_line_that_is_not_clear_is_refused() {
        for line in [
            r#"cmd /c ""C:\Cloud\lr.cmd" sync && echo done""#,
            r#"cmd /c ""C:\Cloud\lr.cmd" sync & echo done""#,
            r#"cmd /c ""C:\Cloud\lr.cmd" sync || echo failed""#,
            r#"cmd /c ""C:\Cloud\lr.cmd" status > out.txt""#,
            r#"cmd /c ""C:\Cloud\lr.cmd" status < in.txt""#,
            r#"cmd /c ""C:\Cloud\lr.cmd" status | more""#,
            r#"cmd /c ""C:\Cloud\lr.cmd" add C:\A^>x.txt""#,
            r#"cmd /c ""C:\Cloud\lr.cmd" status"#,
            r#"cmd /c ""C:\Cloud\lr.cmd.old\x.cmd" status""#,
            r"cmd /c something else",
        ] {
            assert!(full(line).is_err(), "must be refused: {line}");
        }
    }

    #[test]
    fn test_could_be_cut_from() {
        for (typed, real) in [
            (r"C:\R", r"C:\R&D"),
            (r"c:/r", r"C:\R&D\Saves"),
            (r"C:\R", r"C:\R & D"),
            (r"C:\AB", r"C:\A^B"),
            (r"C:\AB", r"C:\A^B&C"),
            (r"C:\Work\", r"C:\Work\&More"),
        ] {
            assert!(could_be_cut_from(typed, real), "{typed} <- {real}");
        }
        for (typed, real) in [
            (r"C:\R", r"C:\R"),
            (r"C:\R", r"C:\R D"),
            (r"C:\R", r"C:\Rx&D"),
            (r"C:\R", r"C:\R\A&B"),
            (r"C:\A^B", r"C:\A^B"),
            (r"C:\Work\", r"C:\Work\A&B"),
        ] {
            assert!(!could_be_cut_from(typed, real), "{typed} <- {real}");
        }
    }

    #[test]
    fn test_find_cut_path_looks_in_the_list_and_on_the_disk() {
        let root = std::env::temp_dir().join(format!("lrgex_cut_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["R", "R&D", "Plain", "Files"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("Files").join("a&b.json"), "{}").unwrap();
        let p = |s: &str| root.join(s).to_string_lossy().to_string();

        // On the disk, not in the list
        assert!(find_cut_path(&p("R"), &[], false).unwrap().ends_with("R&D"));
        assert!(find_cut_path(&p("Plain"), &[], false).is_none());
        // In the list, not on the disk (deleted folder that must be restored)
        assert!(find_cut_path(&p("Gone"), &[p("Gone&Lost")], false).is_some());
        // Name only: any part of a protected path counts
        let list = [r"C:\Work\R&D\Saves".to_string()];
        assert!(find_cut_path("R", &list, false).is_some());
        assert!(find_cut_path("Saves", &list, false).is_none());
        // Files count only where a file is expected
        assert!(find_cut_path(&p(r"Files\a"), &[], false).is_none());
        assert!(find_cut_path(&p(r"Files\a"), &[], true).is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_lr_cmd_file_is_the_tested_one() {
        let text = include_str!("../assets/lr.cmd");
        assert_eq!(
            text.matches('\n').count(),
            text.matches("\r\n").count(),
            "lr.cmd needs Windows line ends, or CMD can miss the :run label"
        );
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.last(), Some(&r#""%~dp0LRGEXRestore.exe" %*"#));
        // No %* on the first call: CMD would run the cut-off part.
        assert_eq!(lines.iter().filter(|l| l.contains("%*")).count(), 1);
    }
}
