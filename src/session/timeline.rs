use super::{Query, Request, Scan, Session, View};
use crate::scan::{Progress, Viewer};
use serde::{Deserialize, Serialize};
use std::io;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};

#[derive(Serialize, Deserialize)]
pub(crate) enum TimelinePreview {
    Pending(u32),
    Ready(Option<Box<View>>),
}

impl Session {
    pub fn timeline(&mut self, q: &Query) -> io::Result<TimelinePreview> {
        let mut result = self.call(Request::Timeline(q.clone()))?;
        if let TimelinePreview::Ready(Some(view)) = &mut result {
            (view.capacity, view.available) = self.space()?;
        }
        Ok(result)
    }

    pub fn cancel_timeline(&mut self) -> io::Result<()> {
        self.call(Request::CancelTimeline)
    }
}

pub(super) struct Job {
    source: Arc<Scan>,
    viewer: Arc<Mutex<Viewer>>,
    progress: Arc<Progress>,
    requests: Sender<Query>,
    results: Receiver<Option<View>>,
    running: Option<Query>,
    ready: Option<Query>,
}

impl Job {
    fn start(source: Arc<Scan>, scope: u32) -> io::Result<Self> {
        let (requests, input) = mpsc::channel();
        let (output, results) = mpsc::channel();
        let viewer = Viewer::default();
        let progress = viewer.progress.clone();
        let viewer = Arc::new(Mutex::new(viewer));
        let worker = viewer.clone();
        let scan = source.clone();
        std::thread::Builder::new()
            .name("dubetter-age".into())
            .spawn(move || {
                while let Ok(mut q) = input.recv() {
                    let view =
                        scan.scoped_view_with(scope, &mut q, Some(&mut worker.lock().unwrap()));
                    if output.send(view).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            source,
            viewer,
            progress,
            requests,
            results,
            running: None,
            ready: None,
        })
    }

    fn poll(&mut self, q: Query) -> io::Result<TimelinePreview> {
        let stopped = || io::Error::other("Timeline worker disconnected");
        if let Some(running) = &self.running {
            match self.results.try_recv() {
                Ok(view) if running == &q => {
                    self.ready = self.running.take();
                    return Ok(TimelinePreview::Ready(view.map(Box::new)));
                }
                Ok(_) => (),
                Err(TryRecvError::Empty) => {
                    return Ok(TimelinePreview::Pending(
                        self.progress.examined.load(Ordering::Relaxed),
                    ));
                }
                Err(TryRecvError::Disconnected) => return Err(stopped()),
            }
        }
        // One in flight: a changed cutoff reuses the traversal without queuing intermediate dates.
        self.progress.examined.store(0, Ordering::Relaxed);
        self.requests.send(q.clone()).map_err(|_| stopped())?;
        self.ready = None;
        self.running = Some(q);
        Ok(TimelinePreview::Pending(0))
    }
}

pub(super) fn browse(
    job: Option<&Job>,
    source: Arc<Scan>,
    scope: u32,
    q: &mut Query,
) -> Option<View> {
    if let Some(job) = job
        && let Some(ready) = &job.ready
        && Arc::ptr_eq(&job.source, &source)
        && ready.timeline
        && ready.id == q.id
        && ready.as_of == q.as_of
        && ready.older_than == q.older_than
        && ready.search == q.search
    {
        return source.scoped_view_with(scope, q, Some(&mut job.viewer.lock().unwrap()));
    }
    source.scoped_view(scope, q)
}

impl Drop for Job {
    fn drop(&mut self) {
        self.progress.cancelled.store(true, Ordering::Relaxed);
    }
}

pub(super) fn poll(
    job: &mut Option<Job>,
    source: Arc<Scan>,
    scope: u32,
    q: Query,
) -> io::Result<TimelinePreview> {
    if job.as_ref().is_none_or(|j| {
        !Arc::ptr_eq(&j.source, &source)
            || j.running.as_ref().is_some_and(|active| {
                active.id != q.id
                    || active.search != q.search
                    || active.timeline != q.timeline
                    || active.sort != q.sort
            })
    }) {
        *job = Some(Job::start(source, scope)?);
    }
    job.as_mut().unwrap().poll(q)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant, UNIX_EPOCH};

    #[test]
    fn a_superseded_preview_cannot_bring_back_a_different_cutoff_or_removed_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let folder = root.join("projects");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("render");
        fs::write(&file, [1; 8192]).unwrap();
        let as_of = 1_800_000_000;
        fs::File::open(&file)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(as_of - 45 * 86_400))
            .unwrap();
        let scan = Arc::new(Scan::start(root).unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !scan.complete() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut job = None;
        let mut q = Query {
            as_of,
            timeline: true,
            older_than: Some(90),
            search: "render".into(),
            ..Query::default()
        };
        let ready = |job: &mut Option<Job>, source: &Arc<Scan>, q: &Query| loop {
            match poll(job, source.clone(), 0, q.clone()).unwrap() {
                TimelinePreview::Ready(view) => break view.unwrap(),
                TimelinePreview::Pending(_) => {
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        };
        assert!(matches!(
            poll(&mut job, scan.clone(), 0, q.clone()).unwrap(),
            TimelinePreview::Pending(_)
        ));
        q.older_than = Some(30);
        let visible = ready(&mut job, &scan, &q);
        assert_eq!(visible.items[0].path, file.to_str().unwrap());
        assert_eq!(visible.timeline[44], visible.items[0].bytes);
        let projected = Arc::new(scan.without([b"projects".as_slice()].into_iter()));
        assert!(matches!(
            poll(&mut job, scan.clone(), 0, q.clone()).unwrap(),
            TimelinePreview::Pending(_)
        ));
        let hidden = ready(&mut job, &projected, &q);
        assert_eq!(hidden.total, 0);
        assert_eq!(hidden.timeline[44], 0);
        assert!(hidden.chart.is_empty());
    }
}
