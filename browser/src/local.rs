#[path = "local/cleanup.rs"]
pub(crate) mod cleanup;
#[path = "local/rpc.rs"]
mod rpc;

use crate::model::{Entry, Query, View};
pub(crate) use crate::{State, TimelinePreview};
use serde::Deserialize;
use std::collections::HashSet;
use std::fmt::Write;
use std::io;
use std::path::Path;

const MAX_IDS: usize = 500;
const MAX_URL: usize = 8192;

#[derive(Deserialize)]
struct Index {
    epoch: String,
    state: State,
    as_of: u64,
    manager: Option<String>,
    busy: bool,
}

pub struct Session {
    epoch: String,
    as_of: u64,
    manager: Option<&'static str>,
    startup: Option<(State, bool)>,
    preview: Option<(Option<Query>, rpc::Job)>,
}

fn ids_path(route: &str, ids: &[u32]) -> String {
    let mut path = format!("{route}?ids=");
    for (i, id) in ids.iter().enumerate() {
        if i != 0 {
            path.push(',');
        }
        let _ = write!(path, "{id}");
    }
    path
}

fn view_path(query: &Query) -> io::Result<String> {
    let mut page;
    let query = if query.depth == 0 {
        // Focus and range lookups omit the chart natively; HTTP requires depth 1–6.
        page = query.clone();
        page.depth = 1;
        &page
    } else {
        query
    };
    if !query.valid() {
        return Err(io::Error::other("Invalid page, depth, sort or age in days"));
    }
    let params = serde_urlencoded::to_string(query).map_err(io::Error::other)?;
    Ok(format!("view?{params}"))
}

impl Session {
    pub fn new() -> Self {
        Self {
            epoch: String::new(),
            as_of: unix_time(),
            manager: None,
            startup: None,
            preview: None,
        }
    }

    fn bind(&mut self) -> io::Result<(State, bool)> {
        let index: Index = rpc::get("", "status")?;
        self.epoch = index.epoch;
        self.as_of = index.as_of;
        self.manager = match index.manager.as_deref() {
            Some("Finder") => Some("Finder"),
            Some("File Manager") => Some("File Manager"),
            _ => None,
        };
        Ok((index.state, index.busy))
    }

    pub fn manager(&self) -> Option<&'static str> {
        self.manager
    }

    pub fn as_of(&self) -> u64 {
        self.as_of
    }

    pub fn view(&mut self, query: &Query) -> io::Result<Option<View>> {
        if self.epoch.is_empty() {
            self.startup = Some(self.bind()?);
        }
        rpc::get(&self.epoch, &view_path(query)?)
    }

    pub fn status(&mut self) -> io::Result<State> {
        if let Some((state, _)) = self.startup.take() {
            return Ok(state);
        }
        let index: Index = rpc::get(&self.epoch, "status")?;
        Ok(if index.epoch == self.epoch {
            index.state
        } else {
            State::Updated
        })
    }

    pub fn refresh(&mut self) -> io::Result<State> {
        if let Some((state, busy)) = self.startup.take()
            && (state != State::Ready || busy || !rpc::writable())
        {
            return Ok(state);
        }
        rpc::post(&self.epoch, "refresh")
    }

    pub fn latest(&mut self) -> io::Result<State> {
        self.preview = None;
        self.bind().map(|(state, _)| state)
    }

    pub fn resolve(&mut self, paths: Vec<Vec<u8>>) -> io::Result<Vec<Option<u32>>> {
        let mut ids = Vec::with_capacity(paths.len());
        let mut batch = String::new();
        let mut count = 0;
        let flush = |batch: &mut String, ids: &mut Vec<Option<u32>>| -> io::Result<()> {
            if !batch.is_empty() {
                ids.extend(rpc::get::<Vec<Option<u32>>>(&self.epoch, batch)?);
                batch.clear();
            }
            Ok(())
        };
        for path in paths {
            let path = String::from_utf8(path).map_err(io::Error::other)?;
            let param = serde_urlencoded::to_string([("path", path)]).map_err(io::Error::other)?;
            if count == MAX_IDS || batch.len() + param.len() + "/api/&".len() > MAX_URL {
                flush(&mut batch, &mut ids)?;
                count = 0;
            }
            if param.len() + "/api/lookup?".len() > MAX_URL {
                ids.push(None);
                continue;
            }
            batch.push_str(if count == 0 { "lookup?" } else { "&" });
            batch.push_str(&param);
            count += 1;
        }
        flush(&mut batch, &mut ids)?;
        Ok(ids)
    }

    pub fn collect(&mut self, ids: Vec<u32>) -> io::Result<Vec<Entry>> {
        if ids.len() <= MAX_IDS {
            return rpc::get(&self.epoch, &ids_path("collect", &ids));
        }
        // Extending a full collector can span two batches with overlapping folders.
        let mut entries = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(MAX_IDS) {
            entries.extend(rpc::get::<Vec<Entry>>(
                &self.epoch,
                &ids_path("collect", chunk),
            )?);
        }
        let folders: HashSet<_> = entries
            .iter()
            .filter(|entry| entry.dir)
            .map(|entry| Path::new(&entry.path))
            .collect();
        let mut keep = HashSet::new();
        for entry in &entries {
            if !Path::new(&entry.path)
                .ancestors()
                .skip(1)
                .any(|p| folders.contains(p))
            {
                keep.insert(entry.id);
            }
        }
        entries.retain(|entry| keep.remove(&entry.id));
        Ok(entries)
    }

    pub fn saved(&mut self) -> io::Result<Vec<Entry>> {
        rpc::get(&self.epoch, "saved")
    }

    pub fn save_visible(&mut self, ids: Vec<u32>) -> io::Result<Vec<Entry>> {
        rpc::save_visible(&self.epoch, &ids_path("saved", &ids))
    }

    pub fn save(&mut self, ids: Vec<u32>) -> io::Result<Vec<Entry>> {
        rpc::post(&self.epoch, &ids_path("saved", &ids))
    }

    pub fn reveal(&mut self, id: u32) -> io::Result<()> {
        rpc::post::<serde::de::IgnoredAny>(&self.epoch, &format!("reveal?id={id}")).map(drop)
    }

    pub fn copy_paths(&mut self, ids: Vec<u32>) -> io::Result<&'static str> {
        let count = ids.len();
        let entries = self.collect(ids)?;
        if count == 0 || count != entries.len() {
            return Err(io::Error::other("Item no longer in this map"));
        }
        let mut text = String::new();
        for entry in entries {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&entry.path);
        }
        crate::copy_text(&text);
        Ok("Copy requested")
    }

    pub fn timeline(&mut self, query: &Query) -> io::Result<TimelinePreview> {
        if let Some((pending, job)) = &mut self.preview
            && pending.as_ref() == Some(query)
        {
            let Some(view) = job.poll::<Option<Box<View>>>()? else {
                return Ok(TimelinePreview::Pending(0));
            };
            // Keep the handle so Escape also releases a completed traversal's cache.
            *pending = None;
            return Ok(TimelinePreview::Ready(view));
        }
        let job = rpc::Job::start(&self.epoch, &view_path(query)?, false);
        self.preview = Some((Some(query.clone()), job));
        Ok(TimelinePreview::Pending(0))
    }

    pub fn cancel_timeline(&mut self) -> io::Result<()> {
        self.preview = None;
        Ok(())
    }
}

pub fn stale(view: &View) -> bool {
    !view.scanning && unix_time().saturating_sub(view.started_at) >= 900
}

pub fn unix_time() -> u64 {
    crate::unix_seconds()
}
