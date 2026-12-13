use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

pub fn manager() -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    return Some("Finder");
    #[cfg(target_os = "linux")]
    {
        let local = |key| std::env::var_os(key).is_some_and(|s| !s.is_empty());
        (local("DISPLAY") || local("WAYLAND_DISPLAY")).then_some("File Manager")
    }
}

pub fn reveal(path: &Path) -> io::Result<()> {
    let name = manager().ok_or_else(|| io::Error::other("No desktop here · y copies the path"))?;
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut cmd = Command::new("/usr/bin/open");
        cmd.args(["-g", "-R"]).arg(path);
        cmd
    };
    #[cfg(target_os = "linux")]
    let mut command = {
        use std::fmt::Write;
        use std::os::unix::ffi::OsStrExt;
        let mut uri = String::from("file://");
        for &b in path.as_os_str().as_bytes() {
            if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
                uri.push(char::from(b));
            } else {
                write!(uri, "%{b:02X}").unwrap();
            }
        }
        let mut cmd = Command::new("dbus-send");
        cmd.args([
            "--session",
            "--print-reply",
            "--reply-timeout=2000",
            "--dest=org.freedesktop.FileManager1",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
        ])
        .arg(format!("array:string:{uri}"))
        .arg("string:");
        cmd
    };
    if command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success()
    {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Could not reveal in {name} · y copies the path"
        )))
    }
}

pub fn copy(text: &[u8]) -> io::Result<&'static str> {
    if text.is_empty() {
        return Err(io::Error::other("No path to copy"));
    }
    let mut command = if cfg!(target_os = "macos") && std::env::var_os("SSH_CONNECTION").is_none() {
        Command::new("/usr/bin/pbcopy")
    } else if std::env::var_os("TMUX").is_some() {
        let mut cmd = Command::new("tmux");
        cmd.args(["load-buffer", "-w", "-"]);
        cmd
    } else {
        let mut out = io::stdout().lock();
        write!(out, "\x1b]52;c;{}\x07", STANDARD.encode(text))?;
        out.flush()?;
        return Ok("Copy requested via OSC 52");
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child.stdin.take().unwrap().write_all(text);
    let status = child.wait()?;
    written?;
    if !status.success() {
        return Err(io::Error::other("Could not copy the path"));
    }
    Ok(if command.get_program() == "tmux" {
        "Copied to tmux · prefix ] to paste"
    } else {
        "Copied to clipboard"
    })
}
