use super::os::{self, Directory, Mount};
use crate::{
    model::{Entry, Kept},
    session::Session,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) const COUNTDOWN: Duration = Duration::from_secs(3);
pub(crate) const VALIDITY: Duration = Duration::from_secs(600);

pub(crate) fn nonce() -> io::Result<String> {
    let mut bytes = [0; 24];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub(crate) struct Outcome {
    pub retired: usize,
    pub success: bool,
    pub message: String,
    pub detail: String,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Review {
    pub bytes: u64,
    pub changes: HashMap<u32, String>,
    pub removing: u64,
    pub protected: usize,
    pub kept: std::collections::BTreeMap<u32, Kept>,
}

pub(crate) struct Plan {
    ids: Vec<u32>,
    targets: Vec<Target>,
    mount: Mount,
    pub review: Review,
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
    remove: bool,
}

#[derive(PartialEq, Eq)]
struct Stamp {
    inode: u64,
    size: u64,
    time: (u64, i64),
    kind: libc::mode_t,
}

fn changed() -> io::Error {
    io::Error::other("Files changed during review. Stop any writers and press D to review again.")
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

struct Walk {
    mount: Mount,
    directory: PathBuf,
    removed: usize,
    retired: usize,
}

impl Walk {
    fn open(path: &Path, mount: Mount) -> io::Result<(Self, OwnedFd)> {
        let directory = path.parent().ok_or_else(changed)?;
        let fd = os::open_root(directory)?;
        Ok((
            Self {
                mount,
                directory: directory.to_owned(),
                removed: 0,
                retired: 0,
            },
            fd,
        ))
    }

    fn protection(&self, s: &os::Inspection) -> Option<String> {
        let reason = if s.meta.mount != self.mount {
            "The selection crosses a mount point.".to_owned()
        } else if s.owner != unsafe { libc::geteuid() } {
            format!("This item belongs to another user (UID {}).", s.owner)
        } else {
            let kind = match s.stamp.kind {
                libc::S_IFDIR | libc::S_IFREG | libc::S_IFLNK => return None,
                libc::S_IFSOCK => "Unix socket",
                libc::S_IFIFO => "named pipe",
                libc::S_IFCHR => "character device",
                libc::S_IFBLK => "block device",
                _ => "special file",
            };
            format!("This {kind} is protected.")
        };
        Some(reason)
    }

    fn check(&self, fd: &OwnedFd, name: &CStr) -> io::Result<Stamp> {
        let item = os::inspect::<false>(fd.as_raw_fd(), name)?;
        if let Some(reason) = self.protection(&item) {
            let path = self.directory.join(OsStr::from_bytes(name.to_bytes()));
            return Err(io::Error::other(format!(
                "{reason}\n{}",
                super::display(path.as_os_str().as_bytes())
            )));
        }
        Ok(stamp(&item))
    }
}

fn stamp(s: &os::Inspection) -> Stamp {
    Stamp {
        inode: s.meta.inode,
        size: s.size,
        time: (s.meta.modified, s.nanos),
        kind: s.stamp.kind,
    }
}

#[derive(Default)]
struct Totals {
    bytes: u64,
    files: u64,
    dirs: u64,
    modified: u64,
    protected: usize,
    first: String,
}

impl Totals {
    fn keep(&mut self, path: &Path, reason: &str) {
        self.protected += 1;
        if self.protected == 1 {
            self.first = format!("{}\n{reason}", super::display(path.as_os_str().as_bytes()));
        }
    }
}

impl Review {
    fn include(&mut self, entry: &Entry, totals: Totals) {
        self.bytes = self.bytes.saturating_add(totals.bytes);
        let count = totals.files + totals.dirs;
        self.removing += count;
        if totals.protected > 0 {
            self.protected += totals.protected;
            let partial = (count > 0).then(|| {
                let noun = if count == 1 { "entry" } else { "entries" };
                format!(
                    "Delete {count} {noun} inside · {}",
                    crate::tui::bytes(totals.bytes)
                )
            });
            let mut detail = totals.first;
            if totals.protected > 1 {
                detail.push_str(&format!("\n+ {} more protected", totals.protected - 1));
            }
            self.kept.insert(entry.id, Kept { partial, detail });
            return;
        }
        let files = totals.files - u64::from(!entry.dir);
        let dirs = totals.dirs - u64::from(entry.dir);
        let mut changes = Vec::new();
        for (old, now, noun) in [(entry.files, files, "file"), (entry.dirs, dirs, "folder")] {
            if old != now {
                let plural = if now == 1 { "" } else { "s" };
                changes.push(format!("{old} → {now} {noun}{plural}"));
            }
        }
        if totals.bytes != entry.bytes {
            changes.push(format!("{} allocated", crate::tui::bytes(totals.bytes)));
        }
        let note = if !changes.is_empty() {
            format!("Updated since scan · {}", changes.join(" · "))
        } else if totals.modified != entry.modified {
            "Edited since scan".to_owned()
        } else {
            return;
        };
        self.changes.insert(entry.id, note);
    }
}

impl Member {
    fn snapshot(
        parent: &OwnedFd,
        name: &CStr,
        walk: &mut Walk,
        totals: &mut Totals,
        links: &mut HashSet<u64>,
        depth: usize,
    ) -> io::Result<Option<Self>> {
        if depth > 256 {
            return Err(io::Error::other("Folder too deep to remove safely"));
        }
        let item = os::inspect::<false>(parent.as_raw_fd(), name)?;
        if let Some(reason) = walk.protection(&item) {
            totals.keep(
                &walk.directory.join(OsStr::from_bytes(name.to_bytes())),
                &reason,
            );
            return Ok(None);
        }
        let stamp = stamp(&item);
        let mut children = Vec::new();
        let before = totals.protected;
        if item.meta.dir {
            let fd = os::child(parent, name, walk.mount, stamp.inode)?;
            let mut reader = Directory::from_fd(fd.try_clone()?)?;
            walk.directory.push(OsStr::from_bytes(name.to_bytes()));
            while let Some(child) = reader.next()? {
                if child != c"."
                    && child != c".."
                    && let Some(member) =
                        Self::snapshot(&fd, child, walk, totals, links, depth + 1)?
                {
                    children.push(member);
                }
            }
            walk.directory.pop();
        }
        let remove = before == totals.protected;
        if remove {
            if item.meta.dir || !item.meta.linked || links.insert(stamp.inode) {
                totals.bytes = totals.bytes.saturating_add(item.meta.bytes);
            }
            totals.modified = totals.modified.max(stamp.time.0);
            totals.dirs += u64::from(item.meta.dir);
            totals.files += u64::from(!item.meta.dir);
        } else if children.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            stamp,
            children,
            name: name.into(),
            remove,
        }))
    }

    fn project(&self, path: &mut PathBuf, paths: &mut Vec<Vec<u8>>) {
        if self.remove {
            paths.push(path.as_os_str().as_bytes().to_vec());
        } else {
            for child in &self.children {
                path.push(OsStr::from_bytes(child.name.to_bytes()));
                child.project(path, paths);
                path.pop();
            }
        }
    }

    fn visit(
        &self,
        parent: &OwnedFd,
        walk: &mut Walk,
        remove: bool,
        projected: bool,
    ) -> io::Result<()> {
        if walk.check(parent, &self.name)? != self.stamp {
            return Err(changed());
        }
        let dir = self.stamp.kind == libc::S_IFDIR;
        if dir {
            let fd = os::child(parent, &self.name, walk.mount, self.stamp.inode)?;
            walk.directory.push(OsStr::from_bytes(self.name.to_bytes()));
            for child in &self.children {
                child.visit(&fd, walk, remove, !self.remove)?;
            }
            walk.directory.pop();
            if remove && self.remove && walk.check(parent, &self.name)?.inode != self.stamp.inode {
                return Err(changed());
            }
        }
        if remove && self.remove {
            let flags = if dir { libc::AT_REMOVEDIR } else { 0 };
            if unsafe { libc::unlinkat(parent.as_raw_fd(), self.name.as_ptr(), flags) } != 0 {
                let error = io::Error::last_os_error();
                if projected && error.kind() == io::ErrorKind::DirectoryNotEmpty {
                    walk.retired += 1;
                }
                walk.directory.push(OsStr::from_bytes(self.name.to_bytes()));
                return Err(error);
            }
            walk.removed += 1;
            walk.retired += usize::from(projected);
        }
        Ok(())
    }
}

impl Target {
    fn prepare(
        entry: Entry,
        indexed: &Entry,
        root: &Path,
        mount: Mount,
        review: &mut Review,
        links: &mut HashSet<u64>,
    ) -> io::Result<Option<Self>> {
        let path = Path::new(&entry.path);
        if entry.id == 0 || !path.starts_with(root) {
            return Err(changed());
        }
        let mut totals = Totals::default();
        if protected(path) {
            totals.keep(path, "This location is protected.");
        } else if entry.errors != 0 || indexed.errors != 0 {
            totals.keep(
                path,
                "Unreadable contents. Refresh the scan before reviewing again.",
            );
        }
        if totals.protected != 0 {
            review.include(indexed, totals);
            return Ok(None);
        }
        let (mut walk, parent) = Walk::open(path, mount)?;
        let name = CString::new(path.file_name().ok_or_else(changed)?.as_bytes())?;
        let tree = Member::snapshot(&parent, &name, &mut walk, &mut totals, links, 0)?;
        review.include(indexed, totals);
        let Some(tree) = tree else { return Ok(None) };
        if (tree.stamp.kind == libc::S_IFDIR) != entry.dir {
            return Err(changed());
        }
        Ok(Some(Self {
            parent: os::metadata(&parent)?.inode,
            entry,
            tree,
        }))
    }

    fn open(&self, mount: Mount) -> io::Result<(Walk, OwnedFd)> {
        let (walk, parent) = Walk::open(Path::new(&self.entry.path), mount)?;
        let meta = os::metadata(&parent)?;
        if meta.inode != self.parent || meta.mount != mount {
            return Err(changed());
        }
        Ok((walk, parent))
    }
}

pub(crate) fn reason(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::DirectoryNotEmpty => {
            "New items appeared during cleanup. They were left untouched.".into()
        }
        io::ErrorKind::PermissionDenied => {
            "Permission denied. Check access before reviewing again.".into()
        }
        io::ErrorKind::ReadOnlyFilesystem => "This disk is read-only.".into(),
        io::ErrorKind::NotFound => "An item moved or was already removed.".into(),
        io::ErrorKind::ResourceBusy => {
            "An item is in use. Close the app using it before reviewing again.".into()
        }
        _ => error.to_string(),
    }
}

impl Plan {
    pub(crate) fn prepare(root: &Path, entries: Vec<(Entry, &Entry)>) -> io::Result<Self> {
        let mount = os::metadata(&os::open_root(root)?)?.mount;
        let mut review = Review::default();
        let mut links = HashSet::new();
        let mut ids = Vec::with_capacity(entries.len());
        let mut targets = Vec::with_capacity(entries.len());
        for (entry, indexed) in entries {
            ids.push(entry.id);
            if let Some(target) =
                Target::prepare(entry, indexed, root, mount, &mut review, &mut links)?
            {
                targets.push(target);
            }
        }
        if targets.is_empty() {
            let reasons = review
                .kept
                .values()
                .map(|kept| kept.detail.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            return Err(io::Error::other(format!(
                "Nothing can be deleted.\n{reasons}"
            )));
        }
        Ok(Self {
            ids,
            targets,
            mount,
            review,
            expires: Instant::now() + VALIDITY,
            deadline: None,
        })
    }

    pub(crate) fn projection(&self, root: &Path) -> Vec<Vec<u8>> {
        let mut paths = Vec::with_capacity(self.targets.len());
        for target in &self.targets {
            let mut path = Path::new(&target.entry.path)
                .strip_prefix(root)
                .unwrap()
                .to_owned();
            target.tree.project(&mut path, &mut paths);
        }
        paths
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
        if entries.len() != self.ids.len()
            || !self.targets.iter().all(|t| {
                entries
                    .iter()
                    .any(|e| e.id == t.entry.id && e.path == t.entry.path)
            })
        {
            return Err(changed());
        }
        for target in &self.targets {
            let (mut walk, parent) = target.open(self.mount)?;
            target.tree.visit(&parent, &mut walk, false, false)?;
        }
        let root = os::open_root(scan.root())?;
        let before = os::space(&root)?.1;
        let mut removed = 0;
        let mut retired = 0;
        let mut deleted = HashSet::with_capacity(self.targets.len());
        let mut detail = String::new();
        let mut message = String::new();
        for target in &self.targets {
            let mut inside = 0;
            let mut path = None;
            let result = target.open(self.mount).and_then(|(mut walk, parent)| {
                let result = target.tree.visit(&parent, &mut walk, true, true);
                retired += walk.retired;
                inside = walk.removed;
                if result.is_err() && walk.directory.starts_with(&target.entry.path) {
                    path = Some(super::display(walk.directory.as_os_str().as_bytes()));
                }
                result
            });
            if let Err(error) = result {
                let location = path.as_deref().unwrap_or(&target.entry.path);
                let name = Path::new(location)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                message = if error.kind() == io::ErrorKind::DirectoryNotEmpty {
                    format!("New items kept in {name}")
                } else if inside != 0 {
                    format!("Partial cleanup · check {name}")
                } else if removed > 0 {
                    format!(
                        "Deleted {} of {} · check {name}",
                        deleted.len(),
                        self.ids.len()
                    )
                } else {
                    format!("Couldn’t remove {name}")
                };
                detail = format!("{location}\n{}", reason(&error));
                if inside > 0 {
                    let noun = if inside == 1 { "entry" } else { "entries" };
                    detail.push_str(&format!(
                        "\nRemoved {inside} reviewed {noun} inside {}.",
                        target.entry.name
                    ));
                }
                if self.ids.len() > 1 {
                    detail.push_str(&format!(
                        "\n{} of {} selections removed. Cleanup stopped here.",
                        deleted.len(),
                        self.ids.len()
                    ));
                }
                break;
            }
            if target.tree.remove {
                deleted.insert(target.entry.id);
            }
            removed += 1;
        }
        let mut success = removed == self.targets.len();
        if success {
            message = if self.review.protected == 0 {
                format!("Deleted {removed} of {}", self.targets.len())
            } else {
                let count = self.review.removing;
                let noun = if count == 1 { "entry" } else { "entries" };
                format!(
                    "Deleted {count} {noun} · kept {} protected",
                    self.review.protected
                )
            };
            if let Ok((_, after)) = os::space(&root) {
                let sign = if after >= before { '+' } else { '-' };
                message.push_str(&format!(
                    " · Free space {sign}{}",
                    crate::tui::bytes(after.abs_diff(before))
                ));
            }
        }
        if self.review.protected > 0 {
            if !detail.is_empty() {
                detail.push('\n');
            }
            detail.push_str("Kept protected items and their containing folders.");
            for kept in self.review.kept.values() {
                detail.push('\n');
                detail.push_str(&kept.detail);
            }
        }
        let remaining = self
            .ids
            .into_iter()
            .filter(|id| !deleted.contains(id))
            .collect();
        if let Err(e) = scan.save_remaining(remaining) {
            success = false;
            message.push_str(" · List not saved");
            detail.push_str(&format!("\nCould not save the remaining selection: {e}"));
        }
        Ok(Outcome {
            retired,
            success,
            message,
            detail,
        })
    }
}
