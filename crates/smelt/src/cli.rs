//! Argv parsing for the plan's seven commands.
//!
//! §1.1 gives the CLI its command list ("commands: build run test watch why
//! du gc") and §1.4 fixes the two signatures this parser must honor today
//! and tomorrow: `smelt du [dir]` and `smelt why [crate]`. The parser is
//! hand-rolled because the workspace carries no argument-parsing dependency
//! and the surface is seven commands; every deviation from that surface is
//! a [`ParseError`], never a guess. Non-UTF-8 arguments parse through
//! `to_string_lossy`, matching the CLI's display surface.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

/// One parsed `smelt` invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// `smelt build` — build the crate graph through the driver pool (M2).
    Build {
        /// `--release` was given: the §1.4 lifecycle runs at the release
        /// profile and the emitted ingots are exported as the §2.5.6
        /// release image (M4, real since W22).
        release: bool,
        /// `--json` was given: the answer is one schema'd JSON object
        /// instead of the text report (§2.1's CLI contract).
        json: bool,
        /// `--no-plugin` was given (W37): the build's default plugin
        /// attempt is disabled and the stock path compiles every unit.
        /// The report records the escape honestly either way.
        no_plugin: bool,
        /// `--timings [FILE]` was given (W92): write the self-contained
        /// HTML timing report to `FILE`, or `smelt-timings.html` when no
        /// file follows the flag. The text/JSON answer is unchanged.
        timings: Option<TimingsTarget>,
    },
    /// `smelt run` — the §1.4 run lifecycle: cold path + hot-reload loop
    /// over the in-memory image (M3, real since W20; W37 adds the bin
    /// workspace's real-binary cold execution).
    Run,
    /// `smelt test` — select and run tests from `CodeId` postings through
    /// the fork-server (M5, real since W27). `--json` renders the answer
    /// as one schema'd object (W96).
    Test {
        /// `--json` was given: the answer is one schema'd JSON object
        /// instead of the text report (§2.1's CLI contract).
        json: bool,
    },
    /// `smelt --version` / `-V` — one line naming the binary and its
    /// version (W96).
    Version,
    /// `smelt watch` — the §1.4 watch lifecycle: the watcher delivers the
    /// save, the edited crate's front-end speculates on an idle worker, an
    /// arriving command serves it warm or computes its own, a newer save
    /// cancels in-flight (M6, real since W30).
    Watch,
    /// `smelt why [crate]` — explain a rerun from recorded reads (M2).
    Why {
        /// The optional package scope; omitted means the whole workspace.
        package: Option<String>,
        /// `--json` was given: the answer is one schema'd JSON object
        /// instead of the text report (§2.1's CLI contract).
        json: bool,
    },
    /// `smelt replay` — re-run a recorded build from the recorded reads and
    /// print a replay receipt (W63).
    Replay {
        /// `--json` was given: the answer is one schema'd JSON object
        /// instead of the text receipt (§2.1's CLI contract).
        json: bool,
    },
    /// `smelt du [dir]` — §1.4 filesystem private-byte accounting (M1).
    Du {
        /// The directory to walk; omitted means the working directory.
        dir: PathBuf,
        /// `--json` was given: the answer is one schema'd JSON object
        /// instead of the text report (§2.1's CLI contract).
        json: bool,
    },
    /// `smelt stats` — report cumulative usage over the checkout's smelt
    /// artifacts (W69).
    Stats {
        /// `--json` was given: the answer is one schema'd JSON object
        /// instead of the text report (§2.1's CLI contract).
        json: bool,
    },
    /// `smelt gc [--dry-run] [--json]` — collect the records store from
    /// live roots (M4, real since W24; W86 adds the dry-run report).
    Gc {
        /// `--dry-run` was given: report what gc would reap, reap nothing.
        dry_run: bool,
        /// `--json` was given: the answer is one schema'd JSON object
        /// instead of the text report (§2.1's CLI contract).
        json: bool,
    },
    /// `smelt clean [--dry-run] [--json]` — remove this checkout's own
    /// smelt artifacts under `target/` (W86).
    Clean {
        /// `--dry-run` was given: report what would be removed, remove
        /// nothing.
        dry_run: bool,
        /// `--json` was given: the answer is one schema'd JSON object
        /// instead of the text report (§2.1's CLI contract).
        json: bool,
    },
    /// `smelt verify [--json]` — walk the records store arena read-only and
    /// report integrity findings (W75).
    Verify {
        /// `--json` was given: the answer is one schema'd JSON object
        /// instead of the text report (§2.1's CLI contract).
        json: bool,
    },
    /// `smelt repair [--json]` — repair the records store arena: trim a
    /// torn tail and reset corrupt head slots, then report what remains
    /// (W80).
    Repair {
        /// `--json` was given: the answer is one schema'd JSON object
        /// instead of the text report (§2.1's CLI contract).
        json: bool,
    },
    /// `smelt doctor [--json]` — a read-only environment readiness report
    /// (W75).
    Doctor {
        /// `--json` was given: the answer is one schema'd JSON object
        /// instead of the text report (§2.1's CLI contract).
        json: bool,
    },
    /// `smelt wrap <rustc> <rustc-args...>` — the `RUSTC_WRAPPER` cache
    /// mode (W61): Cargo calls a wrapper with the rustc path followed by
    /// the compile arguments, so `wrap` captures the rest of argv verbatim
    /// instead of parsing it as smelt flags.
    Wrap {
        /// The rustc executable Cargo asked the wrapper to run; empty when
        /// `smelt wrap` was invoked with no rustc path (a usage mistake).
        rustc: OsString,
        /// The rustc arguments, passed through and folded into the key.
        args: Vec<OsString>,
    },
    /// `smelt --help` — the command list, on stdout, exit success.
    Help,
}

/// Where `smelt build --timings [FILE]` writes its HTML report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimingsTarget {
    /// `--timings` with no file argument: `smelt-timings.html` in the
    /// current directory.
    Default,
    /// `--timings FILE`: the named file.
    Path(PathBuf),
}

/// The default timing report file name (`--timings` with no FILE).
pub const DEFAULT_TIMINGS_FILE: &str = "smelt-timings.html";

impl TimingsTarget {
    /// The path the report is written to, resolving the default name.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        match self {
            Self::Default => PathBuf::from(DEFAULT_TIMINGS_FILE),
            Self::Path(path) => path.clone(),
        }
    }
}

impl Command {
    /// The name this command is spelled with on the command line.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Build { .. } => "build",
            Self::Run => "run",
            Self::Test { .. } => "test",
            Self::Version => "version",
            Self::Watch => "watch",
            Self::Why { .. } => "why",
            Self::Replay { .. } => "replay",
            Self::Du { .. } => "du",
            Self::Stats { .. } => "stats",
            Self::Gc { .. } => "gc",
            Self::Clean { .. } => "clean",
            Self::Verify { .. } => "verify",
            Self::Repair { .. } => "repair",
            Self::Doctor { .. } => "doctor",
            Self::Wrap { .. } => "wrap",
            Self::Help => "help",
        }
    }

    /// The roadmap row (`docs/ARCHITECTURE.md` §4.2) that owns this command,
    /// or `None` when the command is already real. A refused command quotes
    /// its row so `smelt` never pretends to work before that row lands.
    #[must_use]
    pub fn roadmap_row(&self) -> Option<&'static str> {
        match self {
            Self::Build { .. }
            | Self::Run
            | Self::Test { .. }
            | Self::Version
            | Self::Watch
            | Self::Why { .. }
            | Self::Replay { .. }
            | Self::Du { .. }
            | Self::Stats { .. }
            | Self::Gc { .. }
            | Self::Clean { .. }
            | Self::Verify { .. }
            | Self::Repair { .. }
            | Self::Doctor { .. }
            | Self::Wrap { .. }
            | Self::Help => None,
        }
    }
}

/// Every way argv can disagree with the command surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// The first argument was not one of the seven commands.
    UnknownCommand(String),
    /// A command received an argument it does not take.
    TooManyArguments {
        /// The command that was invoked.
        command: &'static str,
        /// The argument it cannot accept.
        unexpected: String,
    },
    /// The user invoked `smelt` with no command at all.
    NoCommand,
}

impl fmt::Display for ParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownCommand(input) => {
                write!(formatter, "unknown command `{input}`")
            }
            Self::TooManyArguments {
                command,
                unexpected,
            } => write!(formatter, "`smelt {command}` does not take `{unexpected}`"),
            Self::NoCommand => formatter.write_str("no command given"),
        }
    }
}

/// Parse `argv` (including the program name at `[0]`) into a [`Command`].
///
/// `--help`/`-h` win wherever they appear: help is detected in a first pass,
/// so `smelt du --help` prints help rather than walking a directory `-h`
/// would otherwise name.
///
/// # Errors
///
/// Returns [`ParseError`] for anything that is not a command invocation the
/// plan's surface admits: an unknown command, a surplus argument, or no
/// command at all.
pub fn parse(argv: &[OsString]) -> Result<Command, ParseError> {
    let raw: Vec<OsString> = argv.iter().skip(1).cloned().collect();
    if raw.first().is_some_and(|arg| arg == "wrap") {
        if raw.len() == 2
            && raw[1]
                .to_str()
                .is_some_and(|arg| arg == "--help" || arg == "-h")
        {
            return Ok(Command::Help);
        }
        return Ok(Command::Wrap {
            rustc: raw.get(1).cloned().unwrap_or_default(),
            args: raw.into_iter().skip(2).collect(),
        });
    }
    let positional: Vec<String> = argv
        .iter()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    if positional.iter().any(|arg| arg == "--help" || arg == "-h") {
        return Ok(Command::Help);
    }
    let mut rest = positional.into_iter();
    let first = rest.next().ok_or(ParseError::NoCommand)?;
    let mut command = head_command(&first)?;
    for arg in rest {
        command = attach(command, arg)?;
    }
    Ok(command)
}

/// The first positional is the command name; anything else is unknown.
fn head_command(arg: &str) -> Result<Command, ParseError> {
    match arg {
        "build" => Ok(Command::Build {
            release: false,
            json: false,
            no_plugin: false,
            timings: None,
        }),
        "run" => Ok(Command::Run),
        "test" => Ok(Command::Test { json: false }),
        "--version" | "-V" => Ok(Command::Version),
        "watch" => Ok(Command::Watch),
        "why" => Ok(Command::Why {
            package: None,
            json: false,
        }),
        "replay" => Ok(Command::Replay { json: false }),
        "du" => Ok(Command::Du {
            dir: PathBuf::from("."),
            json: false,
        }),
        "stats" => Ok(Command::Stats { json: false }),
        "gc" => Ok(Command::Gc {
            dry_run: false,
            json: false,
        }),
        "clean" => Ok(Command::Clean {
            dry_run: false,
            json: false,
        }),
        "verify" => Ok(Command::Verify { json: false }),
        "repair" => Ok(Command::Repair { json: false }),
        "doctor" => Ok(Command::Doctor { json: false }),
        other => Err(ParseError::UnknownCommand(other.to_owned())),
    }
}

/// W92's `--timings [FILE]` flag: `--timings` selects the default report
/// file, and an immediately following non-flag argument names the file.
fn attach_timings(command: Command, arg: &str) -> Result<Command, Command> {
    match command {
        Command::Build {
            release: false,
            json,
            no_plugin,
            timings: None,
        } if arg == "--timings" => Ok(Command::Build {
            release: false,
            json,
            no_plugin,
            timings: Some(TimingsTarget::Default),
        }),
        Command::Build {
            release: false,
            json,
            no_plugin,
            timings: Some(TimingsTarget::Default),
        } if !arg.starts_with('-') => Ok(Command::Build {
            release: false,
            json,
            no_plugin,
            timings: Some(TimingsTarget::Path(PathBuf::from(arg))),
        }),
        other => Err(other),
    }
}

/// Fold a trailing argument into the parsed command. Only the commands whose
/// §1.4 signature ends in an optional positional accept one (`du [dir]`,
/// `why [crate]`), and a dash-prefixed argument is never one of them — it is
/// an unknown flag, a usage mistake (§2.1's exit-2 class), not a directory
/// named `--something`. `build` takes exactly the flags the §2.1 contract
/// admits (`--release`, §5 W22's lifecycle owns the export; `--json`; and
/// W37's `--no-plugin`, the plugin-default escape — a dev-build flag
/// only: the release lifecycle's §2.5.6 image export requires the
/// plugin's ingot emit, so `--release --no-plugin` is a usage mistake,
/// not a silent override). The contract's `--json` belongs to exactly
/// three commands — `du`, `why`, `build` — and is a usage mistake
/// everywhere else; a repeat is a mistake too, never a guess.
fn attach(command: Command, arg: String) -> Result<Command, ParseError> {
    let command = match attach_timings(command, &arg) {
        Ok(command) => return Ok(command),
        Err(command) => command,
    };
    match command {
        Command::Build {
            release,
            json: false,
            no_plugin,
            timings,
        } if arg == "--json" => Ok(Command::Build {
            release,
            json: true,
            no_plugin,
            timings,
        }),
        Command::Build {
            release: false,
            json,
            no_plugin,
            timings: None,
        } if arg == "--release" => Ok(Command::Build {
            release: true,
            json,
            no_plugin,
            timings: None,
        }),
        Command::Build {
            release: false,
            json,
            no_plugin: false,
            timings,
        } if arg == "--no-plugin" => Ok(Command::Build {
            release: false,
            json,
            no_plugin: true,
            timings,
        }),
        Command::Du { dir, json: false } if arg == "--json" => Ok(Command::Du { dir, json: true }),
        Command::Why {
            package,
            json: false,
        } if arg == "--json" => Ok(Command::Why {
            package,
            json: true,
        }),
        Command::Replay { json: false } if arg == "--json" => Ok(Command::Replay { json: true }),
        Command::Stats { json: false } if arg == "--json" => Ok(Command::Stats { json: true }),
        Command::Test { json: false } if arg == "--json" => Ok(Command::Test { json: true }),
        Command::Gc {
            dry_run: false,
            json,
        } if arg == "--dry-run" => Ok(Command::Gc {
            dry_run: true,
            json,
        }),
        Command::Gc {
            dry_run: true,
            json: false,
        } if arg == "--json" => Ok(Command::Gc {
            dry_run: true,
            json: true,
        }),
        Command::Clean {
            dry_run: false,
            json,
        } if arg == "--dry-run" => Ok(Command::Clean {
            dry_run: true,
            json,
        }),
        Command::Clean {
            dry_run,
            json: false,
        } if arg == "--json" => Ok(Command::Clean {
            dry_run,
            json: true,
        }),
        Command::Verify { json: false } if arg == "--json" => Ok(Command::Verify { json: true }),
        Command::Repair { json: false } if arg == "--json" => Ok(Command::Repair { json: true }),
        Command::Doctor { json: false } if arg == "--json" => Ok(Command::Doctor { json: true }),
        Command::Du { dir, json } if dir.as_os_str() == "." && !arg.starts_with('-') => {
            Ok(Command::Du {
                dir: PathBuf::from(arg),
                json,
            })
        }
        Command::Why {
            package: None,
            json,
        } if !arg.starts_with('-') => Ok(Command::Why {
            package: Some(arg),
            json,
        }),
        other => Err(ParseError::TooManyArguments {
            command: other.name(),
            unexpected: arg,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, ParseError, parse};
    use std::ffi::OsString;
    use std::path::PathBuf;

    fn argv(args: &[&str]) -> Vec<OsString> {
        std::iter::once("smelt")
            .chain(args.iter().copied())
            .map(OsString::from)
            .collect()
    }

    #[test]
    fn du_takes_the_optional_dir() {
        assert_eq!(
            parse(&argv(&["du"])),
            Ok(Command::Du {
                dir: PathBuf::from("."),
                json: false
            })
        );
        assert_eq!(
            parse(&argv(&["du", "target/debug"])),
            Ok(Command::Du {
                dir: PathBuf::from("target/debug"),
                json: false
            })
        );
    }

    #[test]
    fn du_refuses_a_second_positional() {
        assert_eq!(
            parse(&argv(&["du", "a", "b"])),
            Err(ParseError::TooManyArguments {
                command: "du",
                unexpected: "b".to_owned()
            })
        );
    }

    #[test]
    fn why_takes_the_optional_package() {
        assert_eq!(
            parse(&argv(&["why", "smelt-cas"])),
            Ok(Command::Why {
                package: Some("smelt-cas".to_owned()),
                json: false
            })
        );
    }

    #[test]
    fn commands_without_positionals_refuse_arguments() {
        assert_eq!(
            parse(&argv(&["build", "extra"])),
            Err(ParseError::TooManyArguments {
                command: "build",
                unexpected: "extra".to_owned()
            })
        );
    }

    #[test]
    fn build_takes_exactly_the_release_flag() {
        assert_eq!(
            parse(&argv(&["build"])),
            Ok(Command::Build {
                release: false,
                json: false,
                no_plugin: false,
                timings: None
            })
        );
        assert_eq!(
            parse(&argv(&["build", "--release"])),
            Ok(Command::Build {
                release: true,
                json: false,
                no_plugin: false,
                timings: None
            })
        );
        assert_eq!(
            parse(&argv(&["build", "--release", "--release"])),
            Err(ParseError::TooManyArguments {
                command: "build",
                unexpected: "--release".to_owned()
            })
        );
        assert_eq!(
            parse(&argv(&["build", "--debug"])),
            Err(ParseError::TooManyArguments {
                command: "build",
                unexpected: "--debug".to_owned()
            })
        );
    }

    #[test]
    fn build_takes_the_no_plugin_escape() {
        assert_eq!(
            parse(&argv(&["build", "--no-plugin"])),
            Ok(Command::Build {
                release: false,
                json: false,
                no_plugin: true,
                timings: None
            })
        );
        assert_eq!(
            parse(&argv(&["build", "--no-plugin", "--no-plugin"])),
            Err(ParseError::TooManyArguments {
                command: "build",
                unexpected: "--no-plugin".to_owned()
            })
        );
    }

    #[test]
    fn help_wins_wherever_it_appears() {
        assert_eq!(parse(&argv(&["--help"])), Ok(Command::Help));
        assert_eq!(parse(&argv(&["du", "-h"])), Ok(Command::Help));
    }

    #[test]
    fn empty_and_unknown_are_errors() {
        assert_eq!(parse(&argv(&[])), Err(ParseError::NoCommand));
        assert_eq!(
            parse(&argv(&["bogus"])),
            Err(ParseError::UnknownCommand("bogus".to_owned()))
        );
    }

    #[test]
    fn json_parses_on_the_contract_s_three_commands() {
        // §2.1: "`--json` on `du`/`why`/`build`". Flag and positional order
        // are independent.
        assert_eq!(
            parse(&argv(&["du", "--json", "a"])),
            Ok(Command::Du {
                dir: PathBuf::from("a"),
                json: true,
            })
        );
        assert_eq!(
            parse(&argv(&["du", "a", "--json"])),
            Ok(Command::Du {
                dir: PathBuf::from("a"),
                json: true,
            })
        );
        assert_eq!(
            parse(&argv(&["build", "--release", "--json"])),
            Ok(Command::Build {
                release: true,
                json: true,
                no_plugin: false,
                timings: None,
            })
        );
        assert_eq!(
            parse(&argv(&["why", "--json", "smelt-cas"])),
            Ok(Command::Why {
                package: Some("smelt-cas".to_owned()),
                json: true,
            })
        );
    }

    #[test]
    fn json_refuses_off_the_contract_surface_and_on_a_repeat() {
        // §2.1 names exactly three commands; everywhere else the flag is a
        // usage mistake (exit 2 at the edge), and a repeat is one too.
        assert_eq!(
            parse(&argv(&["run", "--json"])),
            Err(ParseError::TooManyArguments {
                command: "run",
                unexpected: "--json".to_owned()
            })
        );
        assert_eq!(
            parse(&argv(&["du", "--json", "--json"])),
            Err(ParseError::TooManyArguments {
                command: "du",
                unexpected: "--json".to_owned()
            })
        );
        assert_eq!(
            parse(&argv(&["build", "--json", "--release", "--release"])),
            Err(ParseError::TooManyArguments {
                command: "build",
                unexpected: "--release".to_owned()
            })
        );
    }

    #[test]
    fn replay_takes_the_optional_json_flag() {
        assert_eq!(
            parse(&argv(&["replay"])),
            Ok(Command::Replay { json: false })
        );
        assert_eq!(
            parse(&argv(&["replay", "--json"])),
            Ok(Command::Replay { json: true })
        );
        assert_eq!(
            parse(&argv(&["replay", "--json", "--json"])),
            Err(ParseError::TooManyArguments {
                command: "replay",
                unexpected: "--json".to_owned()
            })
        );
        assert_eq!(
            parse(&argv(&["replay", "extra"])),
            Err(ParseError::TooManyArguments {
                command: "replay",
                unexpected: "extra".to_owned()
            })
        );
    }

    #[test]
    fn stats_takes_the_optional_json_flag() {
        assert_eq!(parse(&argv(&["stats"])), Ok(Command::Stats { json: false }));
        assert_eq!(
            parse(&argv(&["stats", "--json"])),
            Ok(Command::Stats { json: true })
        );
        assert_eq!(
            parse(&argv(&["stats", "--json", "--json"])),
            Err(ParseError::TooManyArguments {
                command: "stats",
                unexpected: "--json".to_owned()
            })
        );
        assert_eq!(
            parse(&argv(&["stats", "extra"])),
            Err(ParseError::TooManyArguments {
                command: "stats",
                unexpected: "extra".to_owned()
            })
        );
    }

    #[test]
    fn verify_and_doctor_take_the_optional_json_flag() {
        assert_eq!(
            parse(&argv(&["verify"])),
            Ok(Command::Verify { json: false })
        );
        assert_eq!(
            parse(&argv(&["verify", "--json"])),
            Ok(Command::Verify { json: true })
        );
        assert_eq!(
            parse(&argv(&["verify", "--json", "--json"])),
            Err(ParseError::TooManyArguments {
                command: "verify",
                unexpected: "--json".to_owned()
            })
        );
        assert_eq!(
            parse(&argv(&["verify", "extra"])),
            Err(ParseError::TooManyArguments {
                command: "verify",
                unexpected: "extra".to_owned()
            })
        );
        assert_eq!(
            parse(&argv(&["doctor"])),
            Ok(Command::Doctor { json: false })
        );
        assert_eq!(
            parse(&argv(&["doctor", "--json"])),
            Ok(Command::Doctor { json: true })
        );
        assert_eq!(
            parse(&argv(&["doctor", "extra"])),
            Err(ParseError::TooManyArguments {
                command: "doctor",
                unexpected: "extra".to_owned()
            })
        );
    }

    #[test]
    fn gc_and_clean_take_dry_run_and_json() {
        assert_eq!(
            parse(&argv(&["gc"])),
            Ok(Command::Gc {
                dry_run: false,
                json: false,
            })
        );
        assert_eq!(
            parse(&argv(&["gc", "--dry-run"])),
            Ok(Command::Gc {
                dry_run: true,
                json: false,
            })
        );
        assert_eq!(
            parse(&argv(&["gc", "--dry-run", "--json"])),
            Ok(Command::Gc {
                dry_run: true,
                json: true,
            })
        );
        assert_eq!(
            parse(&argv(&["gc", "--json"])),
            Err(ParseError::TooManyArguments {
                command: "gc",
                unexpected: "--json".to_owned()
            })
        );
        assert_eq!(
            parse(&argv(&["gc", "--dry-run", "--dry-run"])),
            Err(ParseError::TooManyArguments {
                command: "gc",
                unexpected: "--dry-run".to_owned()
            })
        );
        assert_eq!(
            parse(&argv(&["clean"])),
            Ok(Command::Clean {
                dry_run: false,
                json: false,
            })
        );
        assert_eq!(
            parse(&argv(&["clean", "--dry-run", "--json"])),
            Ok(Command::Clean {
                dry_run: true,
                json: true,
            })
        );
        assert_eq!(
            parse(&argv(&["clean", "extra"])),
            Err(ParseError::TooManyArguments {
                command: "clean",
                unexpected: "extra".to_owned()
            })
        );
    }

    #[test]
    fn roadmap_rows_match_the_4_2_table() {
        // §4.2: the M2 driver slice landed (`build`/`why` are real, like
        // `du` on M1), W20 landed the M3 run lifecycle (`run` is real
        // too), W22 landed the M4 release export (`build --release` is
        // real — same command, release lifecycle), W24 landed the gc
        // command, W27 landed the test lifecycle, and W30 landed the
        // watch lifecycle — every §1.1 command is real now, none names a
        // pending row.
        assert_eq!(
            Command::Du {
                dir: PathBuf::new(),
                json: false,
            }
            .roadmap_row(),
            None
        );
        assert_eq!(
            Command::Build {
                release: false,
                json: false,
                no_plugin: false,
                timings: None
            }
            .roadmap_row(),
            None
        );
        assert_eq!(Command::Run.roadmap_row(), None);
        assert_eq!(
            Command::Gc {
                dry_run: false,
                json: false,
            }
            .roadmap_row(),
            None
        );
        assert_eq!(
            Command::Clean {
                dry_run: false,
                json: false,
            }
            .roadmap_row(),
            None
        );
        assert_eq!(Command::Test { json: false }.roadmap_row(), None);
        assert_eq!(Command::Watch.roadmap_row(), None);
    }
}
