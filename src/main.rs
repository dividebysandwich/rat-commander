//! rat-commander — a self-contained Norton/Midnight-Commander-style file
//! manager built on Ratatui.

mod activity;
mod app;
mod audio;
mod bt;
mod certs;
mod config;
mod console;
mod details;
mod diff;
mod disk;
mod doc;
mod drive;
mod editor;
mod ext;
mod flash;
mod geo;
mod git;
mod json;
mod l10n;
mod lint;
mod mesh;
mod mount;
mod net;
mod ops;
mod panel;
mod priv_ops;
mod proc;
mod receive;
mod rename;
mod saver;
mod schema;
mod send;
mod sheet;
mod shell;
mod sizes;
mod space3d;
mod syntax;
mod tags;
mod thumbs;
mod trash;
mod ui;
mod usermenu;
mod util;
mod vfs;
mod viewer;

fn main() {
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();

    // Privileged flash helper: `rc --flash-write <device> <image>` writes the
    // image to the device (re-invoked through `sudo` by the flasher), reporting
    // committed-byte counts on stdout. It does no TUI / async work.
    match argv.get(1).and_then(|s| s.to_str()) {
        Some(flash::FLASH_WRITE_FLAG) => {
            let code = match (argv.get(2), argv.get(3)) {
                (Some(dev), Some(img)) => {
                    flash::helper_main(&dev.to_string_lossy(), &img.to_string_lossy())
                }
                _ => {
                    eprintln!("{} requires <device> <image>", flash::FLASH_WRITE_FLAG);
                    2
                }
            };
            std::process::exit(code);
        }
        Some(flash::IMAGE_READ_FLAG) => {
            let code = match argv.get(2) {
                Some(dev) => flash::image_helper_main(&dev.to_string_lossy()),
                None => {
                    eprintln!("{} requires <device>", flash::IMAGE_READ_FLAG);
                    2
                }
            };
            std::process::exit(code);
        }
        Some(crate::priv_ops::PRIV_OP_FLAG) => {
            // One privileged file primitive, then exit. Deliberately handled
            // before the runtime and before any TUI setup.
            std::process::exit(priv_ops::helper_main(&argv[2..]));
        }
        _ => {}
    }

    // Start directly in the editor when invoked as `rc /edit <file>` (or
    // `--edit`), or through the `rcedit` shim — a symlink (Unix) or `.cmd`
    // (Windows) that points back at this binary. With no file, the editor
    // opens on a fresh, unnamed buffer whose first save prompts for a name.
    let Args { startup, last_dir_file, mut overrides } = match parse_args(&argv) {
        Ok(Command::Run(args)) => args,
        Ok(Command::Help) => {
            print!("{}", help_text());
            return;
        }
        Ok(Command::Version) => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Err(msg) => {
            eprintln!("rc: {msg}\nTry 'rc --help' for more information.");
            std::process::exit(2);
        }
    };
    // `--language` takes a name or a code; settle it on the display name the
    // config stores, and refuse an unknown one before the screen is taken over.
    if let Some(query) = overrides.language.take() {
        match l10n::resolve_language(&query) {
            Ok(name) => overrides.language = Some(name),
            Err(available) => {
                eprintln!("rc: unknown language '{query}'. Available languages:");
                for line in available {
                    eprintln!("  {line}");
                }
                std::process::exit(2);
            }
        }
    }
    // Applied by `Config::load`, for this run only (never saved).
    config::set_cli_overrides(overrides);

    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("Rat Commander error: {e}");
            std::process::exit(1);
        }
    };
    rt.block_on(async {
        if let Err(e) = app::run(startup, last_dir_file).await {
            // Terminal is already restored by `app::run` on its way out.
            eprintln!("Rat Commander error: {e}");
            std::process::exit(1);
        }
    });
}

/// How the program should start, decided from the command line.
#[derive(Debug, PartialEq, Eq)]
pub enum Startup {
    /// Normal file-manager start (the two panels), in the directories named on
    /// the command line (`rc DIR [DIR]`): the first for the left/top panel, the
    /// second for the right/bottom one. Empty = the restored directories.
    Panels(Vec<StartDir>),
    /// Open the editor straight on this file, then exit when it closes.
    Edit(std::path::PathBuf),
    /// Open the editor on a fresh, unnamed buffer (no file was given); its
    /// first save is routed through "Save as" so the user picks a filename.
    EditNew,
}

/// A directory a panel opens in at startup, from the command line. A file
/// argument opens its directory with the cursor on the file (`focus`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartDir {
    pub dir: std::path::PathBuf,
    pub focus: Option<String>,
}

/// How many panels a command-line path can be given for; further ones are
/// ignored.
const PANEL_COUNT: usize = 2;

/// Resolve a path from the command line into the directory a panel opens in.
/// A directory opens as itself, a file opens its parent with the cursor on it,
/// and a path that does not exist is an error (the message to print). The path
/// is made absolute but not canonicalized, so a symlinked directory shows under
/// the name it was given.
fn start_dir(arg: &std::ffi::OsStr) -> Result<StartDir, String> {
    let given = std::path::Path::new(arg);
    let path = std::path::absolute(given)
        .map_err(|e| format!("cannot resolve '{}': {e}", given.display()))?;
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_dir() => Ok(StartDir { dir: path, focus: None }),
        Ok(_) => {
            let focus = path.file_name().map(|n| n.to_string_lossy().into_owned());
            match (path.parent(), focus) {
                (Some(parent), Some(focus)) => {
                    Ok(StartDir { dir: parent.to_path_buf(), focus: Some(focus) })
                }
                _ => Err(format!("'{}' is not a directory", given.display())),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(format!("no such file or directory: {}", given.display()))
        }
        Err(e) => Err(format!("cannot open '{}': {e}", given.display())),
    }
}

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    /// Start the program.
    Run(Args),
    /// `--help`: print the options and exit.
    Help,
    /// `--version`: print the version and exit.
    Version,
}

/// The settings for a normal start, from the command line.
#[derive(Debug, PartialEq, Eq)]
struct Args {
    startup: Startup,
    /// Where to write the directory rc quits in (`--print-last-dir`, `-P`).
    last_dir_file: Option<std::path::PathBuf>,
    /// Settings forced for this run only. `language` still holds the name or
    /// code as typed; `main` resolves it.
    overrides: config::CliOverrides,
}

/// The `--help` text.
fn help_text() -> String {
    format!(
        "\
rat-commander {version} — {description}

Usage:
  rc [OPTIONS] [DIR [DIR]]      start the file manager, with the panels in the
                                given directories (a file opens its directory
                                with the cursor on it)
  rc [OPTIONS] /edit [FILE]     open FILE in the editor (a blank buffer without
                                FILE); --edit works too, as does the rcedit shim

Options:
  -h, --help                    print this help and exit
  -V, --version                 print the version and exit
  -P, --print-last-dir FILE     on exit, write the current directory to FILE
                                (for a shell wrapper that cds there)

Settings for this run only (the config file is not changed):
      --graphics MODE           terminal pixel graphics: auto, off, kitty,
                                sixel or iterm
      --truecolor               use 24-bit color
      --no-truecolor            use the terminal's indexed colors
      --animations              enable animations
      --no-animations           disable animations
  -l, --language LANG           UI language, by code (de, ja, zh-Hans, ...) or
                                name (Deutsch, ...)
      --reshape-rtl             reshape right-to-left text (Arabic, Persian)
                                for terminals without bidi support
      --no-reshape-rtl          leave right-to-left text to the terminal

Options taking a value also accept --option=VALUE. Use -- to end the options,
e.g. rc /edit -- -file-starting-with-dash
",
        version = env!("CARGO_PKG_VERSION"),
        description = env!("CARGO_PKG_DESCRIPTION"),
    )
}

/// Parse the command line: options may sit anywhere, and what is left decides
/// the start mode (see [`editor_startup`]), so `rc -P /tmp/x /edit notes.txt`
/// and `rc /edit notes.txt --language de` both work. A bare `-P` with nothing
/// after it is ignored rather than fatal. Unknown options, missing values and
/// unknown graphics modes are errors (the message to print).
fn parse_args(argv: &[std::ffi::OsString]) -> Result<Command, String> {
    let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
    let mut last_dir_file = None;
    let mut overrides = config::CliOverrides::default();
    let mut args = argv.iter().skip(1);
    while let Some(arg) = args.next() {
        let Some(text) = arg.to_str() else {
            rest.push(arg);
            continue;
        };
        // `--name=value` carries its value inline; otherwise a value-taking
        // option takes the next argument.
        let (name, inline) = match text.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (text, None),
        };
        let takes_value = matches!(name, "--print-last-dir" | "--graphics" | "--language");
        if inline.is_some() && !takes_value {
            return Err(format!("option '{name}' takes no value"));
        }
        let mut value = |opt: &str| -> Result<String, String> {
            match inline.clone() {
                Some(v) => Ok(v),
                None => args
                    .next()
                    .map(|v| v.to_string_lossy().into_owned())
                    .ok_or_else(|| format!("option '{opt}' needs a value")),
            }
        };
        match name {
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            "--print-last-dir" | "-P" => {
                if let Ok(file) = value(name) {
                    last_dir_file = Some(std::path::PathBuf::from(file));
                }
            }
            "--graphics" => {
                let mode = value(name)?;
                let canonical = config::graphics_mode(&mode).ok_or_else(|| {
                    format!("unknown graphics mode '{mode}' (use auto, off, kitty, sixel or iterm)")
                })?;
                overrides.graphics = Some(canonical.to_string());
            }
            "--truecolor" => overrides.truecolor = Some(true),
            "--no-truecolor" => overrides.truecolor = Some(false),
            "--animations" => overrides.animation = Some(true),
            "--no-animations" => overrides.animation = Some(false),
            "-l" | "--language" => overrides.language = Some(value(name)?),
            "--reshape-rtl" => overrides.reshape_rtl = Some(true),
            "--no-reshape-rtl" => overrides.reshape_rtl = Some(false),
            "--" => {
                rest.extend(args.by_ref().map(|a| a.as_os_str()));
                break;
            }
            "--edit" => rest.push(arg),
            _ if text.starts_with('-') && text != "-" => {
                return Err(format!("unknown option '{text}'"));
            }
            _ => rest.push(arg),
        }
    }
    let startup = match editor_startup(
        argv.first().map(|s| s.as_os_str()),
        rest.first().copied(),
        rest.get(1).copied(),
    ) {
        Startup::Panels(_) => Startup::Panels(
            rest.iter().take(PANEL_COUNT).map(|a| start_dir(a)).collect::<Result<_, _>>()?,
        ),
        editor => editor,
    };
    Ok(Command::Run(Args { startup, last_dir_file, overrides }))
}

/// Decide how to start from the program name (`argv0`) and the first two
/// arguments. Editor mode triggers when invoked as `rcedit` (any extension) or
/// when the first argument is `/edit` / `--edit`; a following file name selects
/// [`Startup::Edit`], and its absence selects [`Startup::EditNew`] (a blank
/// buffer). Anything else is the normal [`Startup::Panels`] start (whose
/// directories [`parse_args`] fills in).
fn editor_startup(
    argv0: Option<&std::ffi::OsStr>,
    arg1: Option<&std::ffi::OsStr>,
    arg2: Option<&std::ffi::OsStr>,
) -> Startup {
    let edit_or_new = |file: Option<&std::ffi::OsStr>| match file {
        Some(f) => Startup::Edit(std::path::PathBuf::from(f)),
        None => Startup::EditNew,
    };
    let invoked_as_edit = argv0
        .map(std::path::Path::new)
        .and_then(|p| p.file_stem())
        .map(|s| s.eq_ignore_ascii_case("rcedit"))
        .unwrap_or(false);
    if invoked_as_edit {
        return edit_or_new(arg1);
    }
    match arg1.and_then(|s| s.to_str()) {
        Some("/edit" | "--edit") => edit_or_new(arg2),
        _ => Startup::Panels(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::{Args, Command, StartDir, Startup, editor_startup};
    use crate::config::CliOverrides;
    use std::ffi::{OsStr, OsString};
    use std::path::PathBuf;

    /// The start mode and `--print-last-dir` file for a command line that must
    /// parse into a normal start.
    fn parse_args(argv: &[OsString]) -> (Startup, Option<PathBuf>) {
        let args = run_args(argv);
        (args.startup, args.last_dir_file)
    }

    fn run_args(argv: &[OsString]) -> Args {
        match super::parse_args(argv) {
            Ok(Command::Run(args)) => args,
            other => panic!("expected a normal start, got {other:?}"),
        }
    }

    fn os(s: &str) -> &OsStr {
        OsStr::new(s)
    }

    fn argv(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn rc_without_edit_starts_normally() {
        assert_eq!(editor_startup(Some(os("rc")), None, None), Startup::Panels(vec![]));
        assert_eq!(
            editor_startup(Some(os("/usr/bin/rc")), Some(os("somedir")), None),
            Startup::Panels(vec![])
        );
    }

    #[test]
    fn edit_flag_takes_the_following_file() {
        assert_eq!(
            editor_startup(Some(os("rc")), Some(os("/edit")), Some(os("notes.txt"))),
            Startup::Edit(PathBuf::from("notes.txt"))
        );
        assert_eq!(
            editor_startup(Some(os("rc")), Some(os("--edit")), Some(os("a.rs"))),
            Startup::Edit(PathBuf::from("a.rs"))
        );
    }

    #[test]
    fn edit_flag_without_a_file_opens_a_blank_buffer() {
        assert_eq!(editor_startup(Some(os("rc")), Some(os("/edit")), None), Startup::EditNew);
        assert_eq!(editor_startup(Some(os("rc")), Some(os("--edit")), None), Startup::EditNew);
    }

    #[test]
    fn rcedit_shim_treats_first_arg_as_the_file() {
        // Plain name, an absolute path, and `.exe`/`.cmd` extensions all count.
        // (Backslash paths only parse as paths on Windows, so they're not tested
        // here — the basename stem is what matters.)
        for argv0 in ["rcedit", "/usr/bin/rcedit", "rcedit.exe", "rcedit.cmd"] {
            assert_eq!(
                editor_startup(Some(os(argv0)), Some(os("file.txt")), None),
                Startup::Edit(PathBuf::from("file.txt")),
                "argv0={argv0}"
            );
        }
        // `rcedit` with no file opens a blank buffer (like `rc /edit`).
        assert_eq!(editor_startup(Some(os("rcedit")), None, None), Startup::EditNew);
    }

    #[test]
    fn print_last_dir_is_extracted_and_leaves_the_start_mode_intact() {
        // Plain panels start, flag consumed with its argument.
        let (startup, file) = parse_args(&argv(&["rc", "--print-last-dir", "/tmp/x"]));
        assert_eq!(startup, Startup::Panels(vec![]));
        assert_eq!(file, Some(PathBuf::from("/tmp/x")));

        // Short form, and the remaining args still select editor mode — so the
        // flag can sit in front of `/edit` without breaking it.
        let (startup, file) = parse_args(&argv(&["rc", "-P", "/tmp/x", "/edit", "notes.txt"]));
        assert_eq!(startup, Startup::Edit(PathBuf::from("notes.txt")));
        assert_eq!(file, Some(PathBuf::from("/tmp/x")));

        // ...and behind it.
        let (startup, file) = parse_args(&argv(&["rc", "/edit", "notes.txt", "-P", "/tmp/x"]));
        assert_eq!(startup, Startup::Edit(PathBuf::from("notes.txt")));
        assert_eq!(file, Some(PathBuf::from("/tmp/x")));
    }

    #[test]
    fn without_the_flag_nothing_changes() {
        let (startup, file) = parse_args(&argv(&["rc"]));
        assert_eq!(startup, Startup::Panels(vec![]));
        assert_eq!(file, None);

        // The `rcedit` shim keeps working through parse_args.
        let (startup, file) = parse_args(&argv(&["rcedit", "file.txt"]));
        assert_eq!(startup, Startup::Edit(PathBuf::from("file.txt")));
        assert_eq!(file, None);
    }

    #[test]
    fn a_bare_print_last_dir_is_ignored_not_fatal() {
        // Trailing flag with nothing after it: no panic, no file, still starts.
        let (startup, file) = parse_args(&argv(&["rc", "--print-last-dir"]));
        assert_eq!(startup, Startup::Panels(vec![]));
        assert_eq!(file, None);

        let (startup, file) = parse_args(&argv(&["rc", "-P"]));
        assert_eq!(startup, Startup::Panels(vec![]));
        assert_eq!(file, None);
    }

    #[test]
    fn help_and_version_win_wherever_they_sit() {
        for flag in ["--help", "-h"] {
            assert_eq!(super::parse_args(&argv(&["rc", flag])), Ok(Command::Help));
            assert_eq!(super::parse_args(&argv(&["rc", "/edit", "x", flag])), Ok(Command::Help));
        }
        for flag in ["--version", "-V"] {
            assert_eq!(super::parse_args(&argv(&["rc", flag])), Ok(Command::Version));
        }
    }

    #[test]
    fn display_overrides_are_collected() {
        let args = run_args(&argv(&[
            "rc",
            "--graphics",
            "Kitty",
            "--no-truecolor",
            "--animations",
            "--language=de",
            "--no-reshape-rtl",
        ]));
        assert_eq!(args.startup, Startup::Panels(vec![]));
        assert_eq!(
            args.overrides,
            CliOverrides {
                graphics: Some("kitty".into()),
                truecolor: Some(false),
                animation: Some(true),
                language: Some("de".into()),
                reshape_rtl: Some(false),
            }
        );
        // The last of a pair wins, and the editor start is unaffected.
        let args = run_args(&argv(&[
            "rc",
            "--truecolor",
            "/edit",
            "notes.txt",
            "--no-animations",
            "-l",
            "ja",
            "--graphics=iterm2",
            "--reshape-rtl",
            "--no-truecolor",
            "--truecolor",
        ]));
        assert_eq!(args.startup, Startup::Edit(PathBuf::from("notes.txt")));
        assert_eq!(args.overrides.truecolor, Some(true));
        assert_eq!(args.overrides.animation, Some(false));
        assert_eq!(args.overrides.language.as_deref(), Some("ja"));
        assert_eq!(args.overrides.graphics.as_deref(), Some("iterm"));
        assert_eq!(args.overrides.reshape_rtl, Some(true));
        // No options, no overrides.
        assert!(run_args(&argv(&["rc"])).overrides.is_empty());
    }

    #[test]
    fn bad_options_are_errors() {
        for line in [
            &["rc", "--frobnicate"][..],
            &["rc", "-x"],
            &["rc", "--graphics"],
            &["rc", "--graphics", "vga"],
            &["rc", "--language"],
            &["rc", "--truecolor=yes"],
        ] {
            assert!(super::parse_args(&argv(line)).is_err(), "{line:?}");
        }
    }

    #[test]
    fn double_dash_ends_the_options() {
        let (startup, _) = parse_args(&argv(&["rc", "/edit", "--", "-notes.txt"]));
        assert_eq!(startup, Startup::Edit(PathBuf::from("-notes.txt")));
        let (startup, _) = parse_args(&argv(&["rc", "--", "/edit", "--help"]));
        assert_eq!(startup, Startup::Edit(PathBuf::from("--help")));
    }

    /// A scratch directory holding `a/`, `b/` and `a/file.txt`.
    fn scratch() -> PathBuf {
        let root = crate::util::temp::rc_temp_path("startdirs");
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        std::fs::write(root.join("a/file.txt"), b"x").unwrap();
        root
    }

    fn path_str(p: &std::path::Path) -> &str {
        p.to_str().unwrap()
    }

    #[test]
    fn directories_on_the_command_line_open_in_the_panels() {
        let root = scratch();
        let (a, b) = (root.join("a"), root.join("b"));
        let (startup, _) = parse_args(&argv(&["rc", path_str(&a), path_str(&b)]));
        assert_eq!(
            startup,
            Startup::Panels(vec![
                StartDir { dir: a.clone(), focus: None },
                StartDir { dir: b.clone(), focus: None },
            ])
        );
        // One directory fills only the first panel; options may sit around it.
        let (startup, file) =
            parse_args(&argv(&["rc", "-P", "/tmp/x", path_str(&b), "--truecolor"]));
        assert_eq!(startup, Startup::Panels(vec![StartDir { dir: b.clone(), focus: None }]));
        assert_eq!(file, Some(PathBuf::from("/tmp/x")));
        // More paths than panels: the extra ones are ignored (not even checked).
        let (startup, _) =
            parse_args(&argv(&["rc", path_str(&a), path_str(&b), "/no/such/dir/at/all"]));
        assert_eq!(
            startup,
            Startup::Panels(vec![
                StartDir { dir: a, focus: None },
                StartDir { dir: b, focus: None }
            ])
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_on_the_command_line_opens_its_directory_on_the_file() {
        let root = scratch();
        let (startup, _) = parse_args(&argv(&["rc", path_str(&root.join("a/file.txt"))]));
        assert_eq!(
            startup,
            Startup::Panels(vec![StartDir {
                dir: root.join("a"),
                focus: Some("file.txt".to_string())
            }])
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_relative_directory_is_made_absolute() {
        let (startup, _) = parse_args(&argv(&["rc", "."]));
        let Startup::Panels(dirs) = startup else { panic!("expected a panels start") };
        assert_eq!(dirs.len(), 1);
        assert!(dirs[0].dir.is_absolute(), "{:?}", dirs[0].dir);
        assert!(dirs[0].dir.is_dir());
    }

    #[test]
    fn a_missing_path_on_the_command_line_is_an_error() {
        let err = super::parse_args(&argv(&["rc", "/no/such/dir/at/all"])).unwrap_err();
        assert!(err.contains("/no/such/dir/at/all"), "{err}");
    }
}
