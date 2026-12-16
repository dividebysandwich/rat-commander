//! The one place a `git` process is built.
//!
//! A repository's own configuration can name programs for git to run — an
//! fsmonitor hook, clean/smudge/process filters, textconv drivers, external
//! diff commands, hooks (`post-index-change` fires whenever `git status`
//! refreshes the index), a GPG program for signature checks. Browsing into a
//! folder rc did not create (an unpacked archive, a copied directory) would
//! otherwise run whatever that folder's `.git/config` names, as the user, the
//! moment the panel shows its git status. So every command that only *reads*
//! ([`Trust::Inspect`]) runs with those settings switched off, and only an
//! action the user asked for ([`Trust::Act`] — commit, add, pull, …) runs with
//! the repository's configuration as-is, exactly as typing it in a shell would.
//!
//! Settings from the system and global (user) configuration are left alone:
//! they are the user's own, and a global git-lfs filter keeps working.

use std::path::Path;
use tokio::process::Command;

/// How far a git invocation may trust the repository it runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// Reading only (status, log, show, blame, …): nothing the repository's
    /// own configuration names is run.
    Inspect,
    /// An action the user asked for (commit, add, checkout, pull, push, …):
    /// the repository's hooks and filters apply as usual.
    Act,
}

impl Trust {
    /// The trust for a git argument list: read-only subcommands inspect,
    /// everything else acts.
    pub fn of(args: &[String]) -> Trust {
        let mut words = args.iter().map(String::as_str);
        // Skip global options (`-c name=value` takes the next word).
        let sub = loop {
            match words.next() {
                Some("-c") => {
                    words.next();
                }
                Some(w) if w.starts_with('-') => {}
                other => break other,
            }
        };
        match sub {
            Some(
                "status" | "log" | "show" | "diff" | "rev-parse" | "rev-list" | "for-each-ref"
                | "ls-tree" | "ls-files" | "cat-file" | "blame",
            ) => Trust::Inspect,
            // `git remote` / `git remote -v` list; `git remote add …` acts.
            Some("remote") if !words.any(|w| !w.starts_with('-')) => Trust::Inspect,
            Some("stash") => match words.find(|w| !w.starts_with('-')) {
                Some("list" | "show") => Trust::Inspect,
                _ => Trust::Act,
            },
            _ => Trust::Act,
        }
    }
}

/// Configuration overrides that keep a read-only command from running
/// anything the repository names. Passed with `-c`, which git treats as the
/// most trusted (command-line) scope, so the repository cannot override them.
const INSPECT_OVERRIDES: &[&str] = &[
    "core.fsmonitor=false",
    #[cfg(not(windows))]
    "core.hooksPath=/dev/null",
    #[cfg(windows)]
    "core.hooksPath=NUL",
    // A bare repository planted inside a folder would otherwise be picked up
    // as the folder's repository, with the planter's configuration.
    "safe.bareRepository=explicit",
    "log.showSignature=false",
];

/// The repository-scope settings that name a program, as reported by
/// `git config --show-scope --name-only -z --get-regexp`.
const PROGRAM_KEYS: &str = r"^(filter|diff)\..+\.(clean|smudge|process|textconv|command)$";

/// A `git` command for `dir` at the given trust. Every command runs with no
/// pager, stdin closed and `kill_on_drop`; an [`Trust::Inspect`] one also
/// takes no optional locks (so it never writes the index — and never fires
/// the hook that follows), cannot prompt on the terminal, and has every
/// program-naming setting from the repository's own configuration blanked.
pub async fn command(dir: &Path, trust: Trust) -> Command {
    let mut cmd = base(dir, trust);
    if trust == Trust::Inspect {
        for name in repo_program_keys(dir).await {
            neutralize(&mut cmd, &name);
        }
    }
    cmd
}

/// A read-only command for browsing a repository the user picked (the `git://`
/// history view, blame, the time machine). Like [`command`] at
/// [`Trust::Inspect`], but a bare repository is accepted: the user asked for
/// this one, and nothing its configuration names is run either way. (A later
/// `-c` wins over the earlier `safe.bareRepository=explicit`.)
pub async fn browse_command(dir: &Path) -> Command {
    let mut cmd = command(dir, Trust::Inspect).await;
    cmd.args(["-c", "safe.bareRepository=all"]);
    cmd
}

/// The command without the per-repository part (see [`command`]).
fn base(dir: &Path, trust: Trust) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).arg("--no-pager");
    if trust == Trust::Inspect {
        cmd.arg("--no-optional-locks");
        for o in INSPECT_OVERRIDES {
            cmd.arg("-c").arg(o);
        }
        cmd.env("GIT_TERMINAL_PROMPT", "0");
    }
    cmd.stdin(std::process::Stdio::null());
    cmd.kill_on_drop(true);
    cmd
}

/// The names of the program-naming settings that come from the repository
/// (local, worktree or an include of theirs) rather than from the system or the
/// user's global configuration. Reading configuration runs nothing.
async fn repo_program_keys(dir: &Path) -> Vec<String> {
    let mut cmd = base(dir, Trust::Inspect);
    cmd.args(["config", "--show-scope", "--name-only", "-z", "--get-regexp", PROGRAM_KEYS]);
    cmd.stderr(std::process::Stdio::null());
    match cmd.output().await {
        Ok(out) => repo_scoped_names(&out.stdout),
        Err(_) => Vec::new(),
    }
}

/// Parse `scope\0name\0` pairs, keeping the names not from the system or
/// global scope.
fn repo_scoped_names(out: &[u8]) -> Vec<String> {
    let fields: Vec<&[u8]> = out.split(|&b| b == 0).collect();
    fields
        .as_chunks::<2>()
        .0
        .iter()
        .filter(|[scope, _]| !matches!(*scope, b"system" | b"global"))
        .map(|[_, name]| String::from_utf8_lossy(name).into_owned())
        .collect()
}

/// Blank one program-naming setting (an empty command runs nothing), and for a
/// filter also mark it not required, so git does not refuse to work without it.
fn neutralize(cmd: &mut Command, name: &str) {
    let mut set = |key: &str| {
        // `-c` splits at the first `=`, which a subsection may contain; the
        // environment form takes the key whole (git 2.31+).
        if key.contains('=') {
            config_env(cmd, key, "");
        } else {
            cmd.arg("-c").arg(format!("{key}="));
        }
    };
    set(name);
    if let Some(driver) = name.strip_prefix("filter.").and_then(|r| r.rsplit_once('.')) {
        let required = format!("filter.{}.required", driver.0);
        if required.contains('=') {
            config_env(cmd, &required, "false");
        } else {
            cmd.arg("-c").arg(format!("{required}=false"));
        }
    }
}

/// Add one `GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n` pair.
fn config_env(cmd: &mut Command, key: &str, value: &str) {
    let n = cmd
        .as_std()
        .get_envs()
        .filter(|(k, _)| k.to_string_lossy().starts_with("GIT_CONFIG_KEY_"))
        .count();
    cmd.env(format!("GIT_CONFIG_KEY_{n}"), key);
    cmd.env(format!("GIT_CONFIG_VALUE_{n}"), value);
    cmd.env("GIT_CONFIG_COUNT", (n + 1).to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn reading_subcommands_inspect_and_the_rest_act() {
        for line in [
            &["status"][..],
            &["-c", "core.quotepath=false", "status", "--porcelain=v1"],
            &["log", "--oneline"],
            &["show", "HEAD:file"],
            &["diff", "--no-ext-diff"],
            &["rev-parse", "--show-toplevel"],
            &["for-each-ref", "refs/heads"],
            &["remote"],
            &["remote", "-v"],
            &["stash", "list"],
            &["stash", "show", "-p", "stash@{0}"],
            &["blame", "--porcelain", "--", "f"],
        ] {
            assert_eq!(Trust::of(&args(line)), Trust::Inspect, "{line:?}");
        }
        for line in [
            &["commit", "-m", "x"][..],
            &["add", "--", "f"],
            &["checkout", "main"],
            &["pull"],
            &["push"],
            &["stash", "push"],
            &["stash", "pop"],
            &["stash"],
            &["remote", "add", "o", "url"],
            &["apply", "-"],
            &["init"],
            &[],
        ] {
            assert_eq!(Trust::of(&args(line)), Trust::Act, "{line:?}");
        }
    }

    #[test]
    fn only_repository_scoped_names_are_kept() {
        let out = b"local\0filter.evil.clean\0global\0filter.lfs.process\0system\0diff.x.textconv\0worktree\0diff.y.command\0";
        assert_eq!(repo_scoped_names(out), vec!["filter.evil.clean", "diff.y.command"]);
        assert!(repo_scoped_names(b"").is_empty());
    }

    #[test]
    fn a_filter_is_blanked_and_made_optional() {
        let mut cmd = Command::new("git");
        neutralize(&mut cmd, "filter.my.driver.clean");
        neutralize(&mut cmd, "diff.x.textconv");
        neutralize(&mut cmd, "filter.a=b.smudge");
        let argv: Vec<String> =
            cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(
            argv,
            [
                "-c",
                "filter.my.driver.clean=",
                "-c",
                "filter.my.driver.required=false",
                "-c",
                "diff.x.textconv="
            ]
        );
        let env: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| {
                Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned()))
            })
            .collect();
        assert_eq!(env["GIT_CONFIG_COUNT"], "2");
        assert_eq!(env["GIT_CONFIG_KEY_0"], "filter.a=b.smudge");
        assert_eq!(env["GIT_CONFIG_VALUE_0"], "");
        assert_eq!(env["GIT_CONFIG_KEY_1"], "filter.a=b.required");
        assert_eq!(env["GIT_CONFIG_VALUE_1"], "false");
    }
}
