mod desktop;
mod model;
mod scan;
mod session;
mod tui;
mod web;

#[cfg(test)]
mod tests;

use model::Query;
use scan::cleanup;
use serde_json::Value;
use session::{Session, State};
use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

const HELP: &str = "Diskbloom — explore disk usage and reclaim space

Usage: diskbloom [--older-than DAYS] [--fresh] [DIRECTORY]
       diskbloom --web [--port PORT] [--older-than DAYS] [--fresh] [DIRECTORY]
       diskbloom inspect [DIRECTORY] [OPTIONS]
       diskbloom search TEXT [DIRECTORY] [OPTIONS]
       diskbloom status [DIRECTORY]
       diskbloom index [DIRECTORY]

  inspect         JSON: direct children, largest first
  search          JSON: recursive name matches in this directory
  status          JSON: index freshness and coverage; never starts a scan
  index           Keep the index in memory until Ctrl-C
  --older-than N  Find items last modified more than N days ago, recursively
  --limit N       Page size, 1–500 (default 50)
  --offset N      Skip N sorted results
  --sort FIELD    size, name, modified or files; prefix with - to reverse
  --fresh         Request a complete new scan instead of a cached result
  --web           Serve the explorer on IPv4 loopback; press Ctrl-C to stop
  --port PORT     Choose the web port (default: an available port)
  -h, --help      Show this help
  -V, --version   Show the version

f previews a modification-age filter. Type days or use the arrow keys.
Enter applies it, Esc cancels the preview, and x clears the filter.
Esc goes up, even above the terminal launch folder. Web and JSON stay scoped.
gg / G go to the first / last item. Ctrl-U / Ctrl-D move half a page.
y copies the path. o reveals the item in Finder or a local file manager.
Select a range with v then move, or Shift+Up/Down. Esc cancels selection.
Backspace collects, C reviews, X clears the list in review. D opens permanent
deletion for the collector. Review paths and press Enter to confirm; Esc
cancels the three-second countdown. At zero the map closes the gap. Cleanup
finishes in the background even if you quit. JSON commands never delete files.
The default directory is the current folder. Use -- before a literal directory name.
Inspect and search wait for a complete index. Times are Unix seconds unless marked ms.";

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Terminal,
    Web,
    Inspect,
    Search,
    Status,
    Index,
}

fn json(value: Value) -> io::Result<()> {
    match writeln!(io::stdout().lock(), "{value}") {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

fn agent(root: &Path, mode: Mode, q: Query, fresh: bool) -> io::Result<()> {
    let Some(mut session) = Session::open(root, mode != Mode::Status, fresh)? else {
        return json(serde_json::json!({"state":"not_indexed", "complete":false}));
    };
    let mut state = session.status()?;
    if mode == Mode::Index {
        println!(
            "Diskbloom  {}  ·  Press Ctrl-C to release the index",
            root.display()
        );
        loop {
            std::thread::sleep(Duration::from_secs(60));
            session.latest()?;
        }
    }
    if mode != Mode::Status {
        while state == State::Scanning || (fresh && state == State::Refreshing) {
            std::thread::sleep(Duration::from_millis(40));
            state = session.status()?;
        }
        if state == State::Updated {
            state = session.latest()?;
        }
    }
    let view = session
        .indexed_view(&q)?
        .ok_or_else(|| io::Error::other("missing root"))?;
    let mut data = serde_json::json!({
        "state": state, "complete": !view.scanning, "started_at": view.started_at,
        "elapsed_ms": view.elapsed_ms, "scanned": view.scanned, "errors": view.current.errors,
        "indexed_from": view.indexed_from, "current": view.current,
        "capacity": view.capacity, "available": view.available,
    });
    if mode != Mode::Status {
        data["total"] = view.total.into();
        data["offset"] = q.offset.into();
        data["items"] = serde_json::to_value(view.items)?;
        if let Some(before) = view.modified_before {
            data["modified_before"] = before.into();
            data["matched_bytes"] = view.matched_bytes.into();
        }
    }
    json(data)
}

fn run(args: Vec<OsString>) -> Result<(), String> {
    let mut args = args.into_iter().peekable();
    let mode = match args.peek().and_then(|s| s.to_str()) {
        Some("inspect") => Mode::Inspect,
        Some("search") => Mode::Search,
        Some("status") => Mode::Status,
        Some("index") => Mode::Index,
        Some("--cleanup-worker") => {
            args.next();
            let root = args.next().ok_or("missing cleanup root")?;
            let worker = args.next().ok_or("missing index root")?;
            let control = io::stdin()
                .as_fd()
                .try_clone_to_owned()
                .map_err(|e| e.to_string())?;
            let index = io::stdout()
                .as_fd()
                .try_clone_to_owned()
                .map_err(|e| e.to_string())?;
            return session::cleanup::worker(
                root.into(),
                worker.into(),
                control.into(),
                index.into(),
            )
            .map_err(|e| e.to_string());
        }
        Some("--worker") => {
            args.next();
            let root = args.next().ok_or("missing worker root")?;
            let fd = io::stdin()
                .as_fd()
                .try_clone_to_owned()
                .map_err(|e| e.to_string())?;
            return session::worker(root.into(), fd.into()).map_err(|e| e.to_string());
        }
        _ => Mode::Terminal,
    };
    if mode != Mode::Terminal {
        args.next();
    }
    let mut q = Query {
        depth: 1,
        limit: 50,
        ..Query::default()
    };
    let mut mode = mode;
    let mut directory = None;
    let mut fresh = false;
    let mut port = None;
    let mut options = true;
    let listing = matches!(mode, Mode::Inspect | Mode::Search);
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .and_then(|v| v.into_string().ok())
                .ok_or_else(|| format!("{} requires a value", arg.to_string_lossy()))
        };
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
            Some("--web") if mode == Mode::Terminal => mode = Mode::Web,
            Some("--port") => {
                port = Some(
                    value()?
                        .parse::<u16>()
                        .map_err(|_| "--port requires a number from 0 to 65535")?,
                )
            }
            Some("--fresh") if mode != Mode::Status => fresh = true,
            Some("--older-than") if !matches!(mode, Mode::Status | Mode::Index) => {
                let input = value()?;
                let days = input.strip_suffix('d').unwrap_or(&input);
                q.older_than = Some(
                    days.parse::<u32>()
                        .ok()
                        .filter(|&n| n > 0)
                        .ok_or("--older-than requires a positive whole number of days")?,
                );
            }
            Some("--limit") if listing => {
                q.limit = value()?.parse().map_err(|_| "invalid limit")?
            }
            Some("--offset") if listing => {
                q.offset = value()?.parse().map_err(|_| "invalid offset")?
            }
            Some("--sort") if listing => q.sort = value()?,
            Some(s) if s.starts_with('-') => {
                return Err(format!("unknown option {s:?}; see --help"));
            }
            _ if mode == Mode::Search && q.search.is_empty() => {
                q.search = arg.into_string().map_err(|_| "search needs UTF-8 text")?;
                if q.search.is_empty() {
                    return Err("search needs text".into());
                }
            }
            _ if directory.is_some() => return Err("specify only one directory".into()),
            _ => directory = Some(arg),
        }
    }
    if mode == Mode::Search && q.search.is_empty() {
        return Err("search needs text".into());
    }
    if !q.valid() {
        return Err("invalid page size, offset or sort; see --help".into());
    }
    if mode != Mode::Web && port.is_some() {
        return Err("use --port with --web".into());
    }
    let input = PathBuf::from(directory.unwrap_or_else(|| OsString::from(".")));
    let root = input
        .canonicalize()
        .map_err(|e| format!("{input:?}: {e}"))?;
    if !root.is_dir() {
        return Err(format!("{input:?} is not a directory"));
    }
    if mode == Mode::Terminal && !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        return Err(
            "the interactive view needs a terminal; use inspect for JSON or --web for a browser"
                .into(),
        );
    }
    if !matches!(mode, Mode::Terminal | Mode::Web) {
        return agent(&root, mode, q, fresh).map_err(|e| e.to_string());
    }
    let mut scan = Session::open(&root, true, fresh)
        .map_err(|e| e.to_string())?
        .unwrap();
    if mode == Mode::Web {
        if fresh {
            while scan.status().map_err(|e| e.to_string())? == State::Refreshing {
                std::thread::sleep(Duration::from_millis(100));
            }
            scan.latest().map_err(|e| e.to_string())?;
        }
        web::serve(scan, port.unwrap_or(0), q.older_than)
    } else {
        tui::run(&mut scan, q.older_than)
    }
    .map_err(|e| e.to_string())
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let machine = args
        .first()
        .and_then(|s| s.to_str())
        .is_some_and(|s| matches!(s, "inspect" | "search" | "status"));
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if machine {
                eprintln!("{}", serde_json::json!({"error": error}));
            } else {
                eprintln!("diskbloom: {error}");
            }
            ExitCode::FAILURE
        }
    }
}
