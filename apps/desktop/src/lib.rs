//! DbClient desktop (Slint). A library so `tests/ui_*.rs` can build the real window; the binary
//! is `src/main.rs`, one call into [`main_entry`].
//! Run with `--smoke` to open the window, close it
//! after 1.5 s and exit; `--appearance light|dark` overrides the system theme;
//! `--screenshot out.png [--size 1280x800]` renders off-screen to a PNG and exits.

pub mod app;
mod bench;
mod bridge;
mod broker_ui;
mod connect_ui;
mod content;
mod ddl;
mod ddl_ui;
mod diff;
mod editing;
mod editor;
mod editor_ui;
mod fknav;
mod grid;
mod health;
mod live_ui;
mod mcp;
mod navigator;
mod page;
mod privileges;
mod processes;
mod query;
mod query_target;
mod quickopen;
mod scenarios;
mod screenshot;
mod session_ui;
mod settings_ui;
mod sidebar;
mod state;
pub mod store;
mod structure;
mod transfer_ui;
mod valuepane;
mod variables;

use std::path::PathBuf;
use std::process::ExitCode;

/// Parsed command line.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub smoke: bool,
    /// `--fresh`: do not reopen the last session's tabs (tests and smoke).
    pub fresh: bool,
    /// `Some(true)` for dark, `Some(false)` for light, `None` to follow the system.
    pub dark: Option<bool>,
    /// `--screenshot <path>`: render off-screen to this PNG instead of opening a window.
    pub screenshot: Option<PathBuf>,
    /// `--size WxH`, only meaningful with `--screenshot`.
    pub size: Option<(u32, u32)>,
    /// `--screenshot-scenario <name>`: put the window into a named state before rendering.
    pub scenario: Option<String>,
    /// `--probe-navigator <url>`: load the tree headless, print the counts and exit.
    pub probe_navigator: Option<String>,
    /// `--bench-scroll <sqlite-file>`: scroll the Content grid to the end, headless, and print timings.
    pub bench_scroll: Option<PathBuf>,
    /// `--mcp-probe <port>`: serve MCP headless on that port (MCP forced on) until killed.
    pub mcp_probe: Option<u16>,
}

fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<Args, String> {
    let mut out = Args::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--smoke" => out.smoke = true,
            "--fresh" => out.fresh = true,
            "--screenshot" => {
                let path = args.next().ok_or("--screenshot needs an output path")?;
                out.screenshot = Some(PathBuf::from(path));
            }
            "--screenshot-scenario" => {
                out.scenario = Some(args.next().ok_or("--screenshot-scenario needs a name")?);
            }
            "--probe-navigator" => {
                out.probe_navigator = Some(args.next().ok_or("--probe-navigator needs a URL")?);
            }
            "--bench-scroll" => {
                let path = args
                    .next()
                    .ok_or("--bench-scroll needs a SQLite file path")?;
                out.bench_scroll = Some(PathBuf::from(path));
            }
            "--mcp-probe" => {
                let value = args.next().ok_or("--mcp-probe needs a port")?;
                out.mcp_probe = Some(
                    value
                        .parse()
                        .map_err(|_| format!("--mcp-probe needs a port number, not {value:?}"))?,
                );
            }
            "--size" => {
                let value = args.next().ok_or("--size needs a value like 1280x800")?;
                out.size = Some(screenshot::parse_size(&value)?);
            }
            "--appearance" => {
                let value = args
                    .next()
                    .ok_or("--appearance needs a value: light or dark")?;
                out.dark = Some(parse_appearance(&value)?);
            }
            other => {
                if let Some(value) = other.strip_prefix("--appearance=") {
                    out.dark = Some(parse_appearance(value)?);
                } else if let Some(value) = other.strip_prefix("--screenshot=") {
                    out.screenshot = Some(PathBuf::from(value));
                } else if let Some(value) = other.strip_prefix("--screenshot-scenario=") {
                    out.scenario = Some(value.to_owned());
                } else if let Some(value) = other.strip_prefix("--size=") {
                    out.size = Some(screenshot::parse_size(value)?);
                } else {
                    return Err(format!("unknown argument: {other}"));
                }
            }
        }
    }
    if out.screenshot.is_none() && out.size.is_some() {
        return Err("--size only applies with --screenshot".into());
    }
    if let Some(name) = &out.scenario {
        if out.screenshot.is_none() {
            return Err("--screenshot-scenario only applies with --screenshot".into());
        }
        if !scenarios::NAMES.contains(&name.as_str()) {
            return Err(format!(
                "unknown scenario {name:?}; one of: {}",
                scenarios::NAMES.join(", ")
            ));
        }
    }
    if out.probe_navigator.is_some() && (out.smoke || out.screenshot.is_some()) {
        return Err("--probe-navigator cannot be combined with --smoke or --screenshot".into());
    }
    if out.bench_scroll.is_some()
        && (out.smoke || out.screenshot.is_some() || out.probe_navigator.is_some())
    {
        return Err(
            "--bench-scroll cannot be combined with --smoke, --screenshot or --probe-navigator"
                .into(),
        );
    }
    if out.mcp_probe.is_some()
        && (out.smoke
            || out.screenshot.is_some()
            || out.probe_navigator.is_some()
            || out.bench_scroll.is_some())
    {
        return Err("--mcp-probe cannot be combined with another headless mode or --smoke".into());
    }
    if out.screenshot.is_some() && out.smoke {
        return Err("--screenshot and --smoke cannot be combined".into());
    }
    Ok(out)
}

fn parse_appearance(value: &str) -> Result<bool, String> {
    match value {
        "dark" => Ok(true),
        "light" => Ok(false),
        other => Err(format!("--appearance must be light or dark, not {other:?}")),
    }
}

/// The command line entry: `src/main.rs` calls this, so the integration tests under `tests/`
/// can link everything else as a library.
pub fn main_entry() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("dbclient: {message}");
            eprintln!(
                "usage: dbclient [--smoke] [--fresh] [--appearance light|dark]\n       dbclient --screenshot <out.png> [--screenshot-scenario <name>] [--size 1280x800] [--appearance light|dark]\n       dbclient --probe-navigator <url>\n       dbclient --bench-scroll <sqlite-file>\n       dbclient --mcp-probe <port>"
            );
            return ExitCode::from(2);
        }
    };
    if let Some(url) = &args.probe_navigator {
        // Headless: no window, no event loop. The URL is never echoed (it holds a password).
        return match navigator::probe(url) {
            Ok(line) => {
                println!("{line}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("dbclient: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if let Some(port) = args.mcp_probe {
        return match mcp::probe(port) {
            Ok(never) => match never {},
            Err(error) => {
                eprintln!("dbclient: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if let Some(file) = &args.bench_scroll {
        return match bench::run(&args, file) {
            Ok(report) => {
                println!("{report}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("dbclient: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let result = match &args.screenshot {
        Some(out) => screenshot::run(&args, out, args.size.unwrap_or(screenshot::DEFAULT_SIZE)),
        None => app::run(&args),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dbclient: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn no_arguments_follow_the_system() {
        assert_eq!(parse(&[]), Ok(Args::default()));
    }

    #[test]
    fn smoke_and_appearance() {
        assert_eq!(
            parse(&["--smoke", "--appearance", "light"]),
            Ok(Args {
                smoke: true,
                dark: Some(false),
                ..Args::default()
            })
        );
        assert_eq!(parse(&["--appearance=dark"]).unwrap().dark, Some(true));
    }

    #[test]
    fn fresh_skips_the_session_and_combines_with_smoke() {
        let args = parse(&["--smoke", "--fresh"]).unwrap();
        assert!(args.smoke && args.fresh);
        assert!(!parse(&[]).unwrap().fresh);
    }

    #[test]
    fn screenshot_with_size_and_appearance() {
        let args = parse(&[
            "--screenshot",
            "a.png",
            "--size",
            "640x400",
            "--appearance",
            "dark",
        ])
        .unwrap();
        assert_eq!(args.screenshot, Some(PathBuf::from("a.png")));
        assert_eq!(args.size, Some((640, 400)));
        assert_eq!(args.dark, Some(true));
    }

    #[test]
    fn screenshot_flags_are_checked() {
        assert!(parse(&["--screenshot"]).is_err());
        assert!(parse(&["--size", "640x400"]).is_err());
        assert!(parse(&["--screenshot", "a.png", "--size", "big"]).is_err());
        assert!(parse(&["--screenshot", "a.png", "--smoke"]).is_err());
    }

    #[test]
    fn scenario_needs_screenshot_and_a_known_name() {
        let ok = parse(&["--screenshot", "a.png", "--screenshot-scenario", "query"]).unwrap();
        assert_eq!(ok.scenario.as_deref(), Some("query"));
        assert!(parse(&["--screenshot-scenario", "query"]).is_err());
        assert!(parse(&["--screenshot", "a.png", "--screenshot-scenario", "nope"]).is_err());
        assert!(parse(&["--screenshot", "a.png", "--screenshot-scenario"]).is_err());
    }

    #[test]
    fn probe_navigator_takes_a_url_and_stands_alone() {
        assert_eq!(
            parse(&["--probe-navigator", "postgres://h/db"])
                .unwrap()
                .probe_navigator
                .as_deref(),
            Some("postgres://h/db")
        );
        assert!(parse(&["--probe-navigator"]).is_err());
        assert!(parse(&["--probe-navigator", "x://", "--smoke"]).is_err());
    }

    #[test]
    fn bench_scroll_takes_a_path_and_stands_alone() {
        assert_eq!(
            parse(&["--bench-scroll", "/tmp/x.db"])
                .unwrap()
                .bench_scroll,
            Some(PathBuf::from("/tmp/x.db"))
        );
        assert!(parse(&["--bench-scroll"]).is_err());
        assert!(parse(&["--bench-scroll", "x.db", "--smoke"]).is_err());
        assert!(parse(&["--bench-scroll", "x.db", "--screenshot", "a.png"]).is_err());
    }

    #[test]
    fn bad_input_is_an_error() {
        assert!(parse(&["--appearance"]).is_err());
        assert!(parse(&["--appearance", "sepia"]).is_err());
        assert!(parse(&["--nope"]).is_err());
    }
}
