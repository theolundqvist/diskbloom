mod model;
mod scan;
mod tui;
mod web;

#[cfg(test)]
mod tests;

use scan::Scan;
use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "Diskbloom — explore disk usage without modifying files

Usage: diskbloom [OPTIONS] [DIRECTORY]

  (default)       Explore in the terminal, starting in the current directory
  --web           Serve the explorer on IPv4 loopback; press Ctrl-C to stop
  --port PORT     Choose the web port (default: an available port)
  -h, --help      Show this help
  -V, --version   Show the version

Examples:
  diskbloom ~/Downloads
  diskbloom --web --port 8080 .";

fn run() -> Result<(), String> {
    let mut args = env::args_os().skip(1);
    let mut directory = None::<OsString>;
    let mut web = false;
    let mut port = None;
    let mut options = true;
    while let Some(arg) = args.next() {
        match arg.to_str().filter(|_| options) {
            Some("-h" | "--help") => {
                println!("{HELP}");
                return Ok(());
            }
            Some("-V" | "--version") => {
                println!("diskbloom {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Some("--") => options = false,
            Some("--web") => web = true,
            Some("--port") => {
                port = Some(
                    args.next()
                        .and_then(|v| v.to_str()?.parse::<u16>().ok())
                        .ok_or("--port requires a number from 0 to 65535")?,
                );
            }
            Some(s) if s.starts_with('-') => {
                return Err(format!("unknown option {s:?}; see --help"));
            }
            _ if directory.is_some() => return Err("specify only one directory".into()),
            _ => directory = Some(arg),
        }
    }
    if !web && port.is_some() {
        return Err("use --port with --web".into());
    }
    let input = PathBuf::from(directory.unwrap_or_else(|| OsString::from(".")));
    let root = input
        .canonicalize()
        .map_err(|e| format!("{input:?}: {e}"))?;
    if !root.is_dir() {
        return Err(format!("{input:?} is not a directory"));
    }
    if !web && !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        return Err(
            "the interactive view needs a terminal; use --web for a browser instead".into(),
        );
    }
    let scan = Scan::start(root).map_err(|e| e.to_string())?;
    if web {
        web::serve(scan, port.unwrap_or(0))
    } else {
        tui::run(&scan)
    }
    .map_err(|e| e.to_string())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("diskbloom: {error}");
            ExitCode::FAILURE
        }
    }
}
