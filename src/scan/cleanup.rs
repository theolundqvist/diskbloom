use super::os::{self, Directory, Mount};
use crate::{model::Entry, session::Session};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Serialize;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

pub(crate) const COUNTDOWN: Duration = Duration::from_secs(3);

pub(crate) fn nonce() -> io::Result<String> {
    let mut bytes = [0; 24];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

#[derive(Serialize)]
pub(crate) struct Outcome {
    pub success: bool,
    pub remaining: Vec<Entry>,
    pub message: String,
}

pub(crate) struct Plan {
    ids: Vec<u32>,
    targets: Vec<Target>,
    mount: Mount,
    pub expires: Instant,
    pub deadline: Option<Instant>,
}

struct Target {
    parent: u64,
    entry: Entry,
    tree: Member,
}

struct Member {
    name: Box<CStr>,
    stamp: Stamp,
    children: Vec<Member>,
}

#[derive(PartialEq, Eq)]
struct Stamp {
    inode: u64,
    size: u64,
    time: (u64, i64),
    kind: libc::mode_t,
}

fn changed() -> io::Error {
    io::Error::other("Selection changed. Refresh and review it again.")
}

fn protected(path: &Path) -> bool {
    let home = std::env::var_os("HOME");
    let homes = ["/home", "/Users"];
    let system = [
        "/bin",
        "/boot",
        "/dev",
        "/etc",
        "/lib",
        "/lib64",
        "/proc",
        "/run",
        "/sbin",
        "/sys",
        "/usr",
        "/var/lib",
        "/var/db",
        "/System",
        "/Library",
        "/private/etc",
        "/private/var/db",
    ];
    path.parent()
        .is_none_or(|p| p == Path::new("/") || homes.iter().any(|h| p == Path::new(h)))
        || system.iter().any(|dir| path.starts_with(dir))
        || home.as_deref().is_some_and(|h| {
            let home = Path::new(h);
            home.starts_with(path)
                || [".ssh", ".gnupg", ".aws"]
                    .iter()
                    .any(|p| path.starts_with(home.join(p)))
                || [".config", "Library", ".local"]
                    .iter()
                    .any(|p| path == home.join(p))
        })
        || std::env::current_dir().is_ok_and(|cwd| cwd.starts_with(path))
}

fn stamp(fd: &OwnedFd, name: &CStr, mount: Mount) -> io::Result<Stamp> {
    let s = os::inspect::<false>(fd.as_raw_fd(), name)?;
    if s.meta.mount != mount {
        return Err(io::Error::other("Selection crosses a mount point"));
    }
    let kind = s.stamp.kind;
    if s.owner != unsafe { libc::geteuid() }
        || !matches!(kind, libc::S_IFDIR | libc::S_IFREG | libc::S_IFLNK)
    {
        return Err(io::Error::other(
            "Protected: another owner or a special file",
        ));
    }
    Ok(Stamp {
        inode: s.meta.inode,
        size: s.size,
        time: (s.meta.modified, s.nanos),
        kind,
    })
}

#[derive(Default)]
struct Totals {
    files: u64,
    dirs: u64,
    modified: u64,
}

impl Member {
    fn snapshot(
        parent: &OwnedFd,
        name: &CStr,
        mount: Mount,
        totals: &mut Totals,
        depth: usize,
    ) -> io::Result<Self> {
        if depth > 256 {
            return Err(io::Error::other("Folder too deep to remove safely"));
        }
        let stamp = stamp(parent, name, mount)?;
        let mut children = Vec::new();
        totals.modified = totals.modified.max(stamp.time.0);
        if stamp.kind == libc::S_IFDIR {
            totals.dirs += 1;
            let fd = os::child(parent, name, mount, stamp.inode)?;
            let mut reader = Directory::from_fd(fd.try_clone()?)?;
            while let Some(child) = reader.next()? {
                if child != c"." && child != c".." {
                    children.push(Self::snapshot(&fd, child, mount, totals, depth + 1)?);
                }
            }
        } else {
            totals.files += 1;
        }
        Ok(Self {
            stamp,
            children,
            name: name.into(),
        })
    }

    fn visit(&self, parent: &OwnedFd, mount: Mount, remove: bool) -> io::Result<()> {
        if stamp(parent, &self.name, mount)? != self.stamp {
            return Err(changed());
        }
        let dir = self.stamp.kind == libc::S_IFDIR;
        if dir {
            let fd = os::child(parent, &self.name, mount, self.stamp.inode)?;
            for child in &self.children {
                child.visit(&fd, mount, remove)?;
            }
            if remove && stamp(parent, &self.name, mount)?.inode != self.stamp.inode {
                return Err(changed());
            }
        }
        if remove {
            let flags = if dir { libc::AT_REMOVEDIR } else { 0 };
            if unsafe { libc::unlinkat(parent.as_raw_fd(), self.name.as_ptr(), flags) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

impl Target {
    fn prepare(entry: Entry, root: &Path, mount: Mount) -> io::Result<Self> {
        let path = Path::new(&entry.path);
        if entry.id == 0 || !path.starts_with(root) || protected(path) {
            return Err(io::Error::other(format!("Protected: {}", entry.path)));
        }
        if entry.errors != 0 {
            return Err(io::Error::other(format!(
                "Unreadable contents: {}",
                entry.path
            )));
        }
        let parent = os::open_root(path.parent().ok_or_else(changed)?)?;
        let name = CString::new(path.file_name().ok_or_else(changed)?.as_bytes())?;
        let mut totals = Totals::default();
        let tree = Member::snapshot(&parent, &name, mount, &mut totals, 0)?;
        if totals.files != entry.files + u64::from(!entry.dir)
            || totals.dirs != entry.dirs + u64::from(entry.dir)
            || totals.modified != entry.modified
        {
            return Err(changed());
        }
        Ok(Self {
            parent: os::metadata(&parent)?.inode,
            entry,
            tree,
        })
    }

    fn visit(&self, mount: Mount, remove: bool) -> io::Result<()> {
        let path = Path::new(&self.entry.path);
        let parent = os::open_root(path.parent().ok_or_else(changed)?)?;
        let meta = os::metadata(&parent)?;
        if meta.inode != self.parent || meta.mount != mount {
            return Err(changed());
        }
        self.tree.visit(&parent, mount, remove)
    }
}

impl Plan {
    pub(crate) fn prepare(scan: &mut Session, ids: &[u32]) -> io::Result<Self> {
        let entries = scan.check_saved(ids)?;
        let mount = os::metadata(&os::open_root(scan.root())?)?.mount;
        let targets = entries
            .into_iter()
            .map(|e| Target::prepare(e, scan.root(), mount))
            .collect::<io::Result<Vec<_>>>()?;
        Ok(Self {
            ids: ids.to_vec(),
            targets,
            mount,
            expires: Instant::now() + Duration::from_secs(600),
            deadline: None,
        })
    }

    pub(crate) fn confirm(&mut self, now: Instant) {
        self.deadline = Some(now + COUNTDOWN);
    }

    pub(crate) fn execute(self, scan: &mut Session) -> io::Result<Outcome> {
        let now = Instant::now();
        if self.deadline.is_none_or(|deadline| now < deadline) || now >= self.expires {
            return Err(io::Error::other("Review expired or countdown incomplete"));
        }
        let entries = scan.check_saved(&self.ids)?;
        if entries.len() != self.targets.len()
            || !self.targets.iter().all(|t| {
                entries
                    .iter()
                    .any(|e| e.id == t.entry.id && e.path == t.entry.path)
            })
        {
            return Err(changed());
        }
        for target in &self.targets {
            target.visit(self.mount, false)?;
        }
        let root = os::open_root(scan.root())?;
        let before = os::space(&root)?.1;
        let mut removed = 0;
        let mut failed = None;
        for target in &self.targets {
            if let Err(err) = target.visit(self.mount, true) {
                failed = Some(format!("Stopped at {}: {err}", target.entry.path));
                break;
            }
            removed += 1;
        }
        let mut success = failed.is_none();
        let mut message = format!("Deleted {removed} of {}", self.targets.len());
        if let Some(reason) = failed {
            message.push_str(&format!(" · {reason}"));
        } else if let Ok((_, after)) = os::space(&root) {
            let sign = if after >= before { '+' } else { '-' };
            message.push_str(&format!(
                " · Free space {sign}{}",
                crate::tui::bytes(after.abs_diff(before))
            ));
        }
        let mut remaining: Vec<_> = self
            .targets
            .into_iter()
            .skip(removed)
            .map(|t| t.entry)
            .collect();
        match scan.save(remaining.iter().map(|e| e.id).collect()) {
            Ok(saved) => remaining = saved,
            Err(e) => {
                success = false;
                message.push_str(&format!(" · Could not save list: {e}"));
            }
        }
        if let Err(e) = scan.refresh_after_delete() {
            success = false;
            message.push_str(&format!(" · Refresh failed: {e}"));
        }
        Ok(Outcome {
            success,
            remaining,
            message,
        })
    }
}
