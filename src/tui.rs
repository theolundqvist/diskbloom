mod chart;
mod layout;
mod motion;
mod paint;

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use crossterm::{
    cursor::{Hide, Show},
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    },
    execute,
    terminal::{self, DisableLineWrap, EnableLineWrap, EnterAlternateScreen, LeaveAlternateScreen},
};

use crate::cleanup::{COUNTDOWN, Plan};
use crate::model::{Entry, Query, View};
use crate::session::{Session, State, stale};
use chart::{Chart, Slot};
pub(crate) use layout::bytes;
use layout::{Layout, Zones};
use motion::{Motion, Phase};
use paint::Canvas;

const SORTS: [&str; 4] = ["size", "name", "modified", "files"];
const REFRESH: Duration = Duration::from_millis(180);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Split,
    List,
    Chart,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Row(usize),
    Mark(usize),
    Arc(Slot),
    Up,
    Go(u32),
    Key(KeyCode),
    Seek(usize),
}

enum Popup {
    Help,
    Info(Entry),
    Delete { plan: Plan, drawn: bool },
    Report(String),
}

#[derive(Default, Clone, Copy)]
struct Cursor {
    index: usize,
    top: usize,
}

impl Cursor {
    fn fit(&mut self, count: usize, page: usize) {
        self.index = self.index.min(count.saturating_sub(1));
        self.top = self.top.min(count.saturating_sub(page)).min(self.index);
        self.top = self.top.max((self.index + 1).saturating_sub(page));
    }
}

#[derive(Default)]
struct Place {
    query: Query,
    cursor: Cursor,
}

struct App<'a> {
    scan: &'a mut Session,
    state: State,
    view: View,
    here: Place,
    back: Vec<Place>,
    future: Vec<Place>,
    chart: Chart,
    arc: Option<Slot>,
    hover: Option<Hit>,
    mode: Mode,
    editing: Option<usize>,
    marks: Vec<Entry>,
    marks_loaded: bool,
    review: bool,
    review_cursor: Cursor,
    popup: Option<Popup>,
    scroll: usize,
    notice: Option<(String, Instant)>,
    page: usize,
    wide: bool,
    pixels: bool,
    motion: Motion,
    quit: bool,
}

impl<'a> App<'a> {
    fn new(scan: &'a mut Session) -> io::Result<Self> {
        let here = Place::default();
        let view = scan
            .view(&here.query)?
            .ok_or_else(|| io::Error::other("Missing scan root"))?;
        let state = if stale(&view) {
            scan.refresh()?
        } else {
            scan.status()?
        };
        let mut chart = Chart::default();
        chart.update(&view, here.query.depth);
        let mut app = Self {
            scan,
            state,
            view,
            here,
            back: Vec::new(),
            future: Vec::new(),
            chart,
            arc: None,
            hover: None,
            mode: Mode::Split,
            editing: None,
            marks: Vec::new(),
            marks_loaded: false,
            review: false,
            review_cursor: Cursor::default(),
            popup: None,
            scroll: 0,
            notice: None,
            page: 1,
            wide: true,
            pixels: supports_graphics(),
            motion: Motion::new(),
            quit: false,
        };
        app.restore_marks();
        Ok(app)
    }

    fn notify(&mut self, msg: impl Into<String>) {
        self.notice = Some((msg.into(), Instant::now() + Duration::from_secs(2)));
    }

    fn cursor(&self) -> Cursor {
        if self.review {
            self.review_cursor
        } else {
            self.here.cursor
        }
    }

    fn cursor_mut(&mut self) -> &mut Cursor {
        if self.review {
            &mut self.review_cursor
        } else {
            &mut self.here.cursor
        }
    }

    fn count(&self) -> usize {
        if self.review {
            self.marks.len()
        } else {
            self.view.total
        }
    }

    fn row(&self, index: usize) -> Option<&Entry> {
        if self.review {
            self.marks.get(index)
        } else {
            self.view
                .items
                .get(index.checked_sub(self.here.query.offset)?)
        }
    }

    fn selected(&self) -> Option<&Entry> {
        if let Some(Popup::Info(entry)) = &self.popup {
            Some(entry)
        } else if let Some(slot) = self.arc {
            Some(self.chart.entry(&self.view, slot))
        } else if self.hover == Some(Hit::Up) {
            Some(&self.view.current)
        } else {
            self.row(self.cursor().index)
        }
    }

    fn visible_arc(&self) -> Option<Slot> {
        self.arc.or_else(|| self.chart.find(self.selected()?.id))
    }

    fn load(&mut self, track: Option<u32>) -> io::Result<()> {
        let arc = self.arc.map(|s| self.chart.get(s).id);
        let q = &self.here.query;
        let scanning = self.view.scanning;
        let rebuild = scanning || self.view.current.id != q.id || self.chart.depth() != q.depth;
        self.view = self
            .scan
            .view(q)?
            .ok_or_else(|| io::Error::other("unknown directory"))?;
        if let Some(index) = track.and_then(|id| self.view.items.iter().position(|e| e.id == id)) {
            self.here.cursor.index = q.offset + index;
        }
        if rebuild {
            self.chart.update(&self.view, q.depth);
            self.arc = arc.and_then(|id| self.chart.find(id));
        }
        if scanning && !self.view.scanning {
            self.restore_marks();
            self.state = self.scan.status()?;
        }
        self.hover = None;
        Ok(())
    }

    fn update(&mut self, requested: bool) -> io::Result<()> {
        self.state = if requested {
            self.scan.refresh()?
        } else {
            self.scan.status()?
        };
        if self.state != State::Updated {
            return Ok(());
        }
        if !requested
            && (self.here.query.id != 0
                || !self.here.query.search.is_empty()
                || self.review
                || !matches!(self.popup, None | Some(Popup::Report(_)))
                || self.editing.is_some()
                || self.arc.is_some())
        {
            return Ok(());
        }
        self.state = self.scan.latest()?;
        self.marks.clear();
        self.restore_marks();
        self.reset_root()
    }

    fn reset_root(&mut self) -> io::Result<()> {
        self.review = false;
        self.review_cursor = Cursor::default();
        self.editing = None;
        self.back.clear();
        self.future.clear();
        self.here.query.id = 0;
        self.here.query.search.clear();
        self.reset_filter()?;
        self.chart.update(&self.view, self.here.query.depth);
        Ok(())
    }

    fn refresh(&mut self) -> io::Result<()> {
        let cur = self.here.cursor;
        let track = (cur.index != 0 || self.hover.is_some())
            .then(|| {
                self.view
                    .items
                    .get(cur.index.checked_sub(self.here.query.offset)?)
                    .map(|e| e.id)
            })
            .flatten();
        self.load(track)?;
        if self.view.scanning && !self.marks.is_empty() {
            self.marks = self.scan.collect(self.mark_ids())?;
        }
        if let Some(Popup::Info(entry)) = &mut self.popup
            && let Some(live) = self.scan.collect(vec![entry.id])?.pop()
        {
            *entry = live;
        }
        Ok(())
    }

    fn fit(&mut self, page: usize) -> io::Result<()> {
        self.page = page.max(1);
        if matches!(self.popup, Some(Popup::Delete { .. })) {
            return Ok(());
        }
        if self.review {
            self.review_cursor.fit(self.marks.len(), self.page);
            return Ok(());
        }
        self.here.cursor.fit(self.view.total, self.page);
        let top = self.here.cursor.top;
        let end = (top + self.page).min(self.view.total);
        let q = &mut self.here.query;
        if top < q.offset || end > q.offset + self.view.items.len() {
            q.limit = 150.max(self.page + 80);
            q.offset = top.saturating_sub(40);
            self.load(None)?;
        }
        Ok(())
    }

    fn reset_filter(&mut self) -> io::Result<()> {
        self.here.query.offset = 0;
        self.here.cursor = Cursor::default();
        self.arc = None;
        self.load(None)
    }

    fn close_layers(&mut self) {
        self.review = false;
        self.popup = None;
        self.editing = None;
        self.arc = None;
        self.hover = None;
    }

    fn visit(&mut self, id: u32) -> io::Result<()> {
        self.close_layers();
        if id == self.here.query.id {
            return Ok(());
        }
        let mut next = Place::default();
        next.query.id = id;
        next.query.depth = self.here.query.depth;
        next.query.sort.clone_from(&self.here.query.sort);
        let old = std::mem::replace(&mut self.here, next);
        let track = old.query.id;
        self.back.push(old);
        self.future.clear();
        self.load(Some(track))
    }

    fn history(&mut self, forward: bool) -> io::Result<()> {
        let (from, to) = if forward {
            (&mut self.future, &mut self.back)
        } else {
            (&mut self.back, &mut self.future)
        };
        if let Some(place) = from.pop() {
            to.push(std::mem::replace(&mut self.here, place));
            self.close_layers();
            self.load(None)?;
        }
        Ok(())
    }

    fn parent(&mut self) -> io::Result<()> {
        if let Some(parent) = self.view.ancestors.last() {
            if self.back.last().is_some_and(|p| p.query.id == parent.id) {
                self.history(false)?;
            } else {
                self.visit(parent.id)?;
            }
        }
        Ok(())
    }

    fn open(&mut self) -> io::Result<()> {
        if self.hover == Some(Hit::Up) {
            self.parent()?;
        } else if let Some(entry) = self.selected() {
            if entry.dir {
                self.visit(entry.id)?;
            } else {
                self.info(entry.id)?;
            }
        }
        Ok(())
    }

    fn info(&mut self, id: u32) -> io::Result<()> {
        if let Some(entry) = self.scan.collect(vec![id])?.pop() {
            self.popup = Some(Popup::Info(entry));
            self.scroll = 0;
        }
        Ok(())
    }

    fn reveal(&mut self) -> io::Result<()> {
        let Some(id) = self.selected().map(|e| e.id) else {
            return Ok(());
        };
        let q = Query {
            id,
            limit: 1,
            depth: 1,
            ..Query::default()
        };
        if let Some(view) = self.scan.view(&q)?
            && let Some(parent) = view.ancestors.last()
        {
            self.visit(parent.id)?;
            if !self.here.query.search.is_empty() {
                self.here.query.search.clear();
                self.reset_filter()?;
            }
            if let Some(i) = self.view.items.iter().position(|e| e.id == id) {
                self.here.cursor.index = self.here.query.offset + i;
            }
        }
        Ok(())
    }

    fn mark_ids(&self) -> Vec<u32> {
        self.marks.iter().map(|e| e.id).collect()
    }

    fn restore_marks(&mut self) {
        match self.scan.saved() {
            Ok(marks) => {
                self.marks = marks;
                self.marks_loaded = true;
            }
            Err(error) => {
                self.marks_loaded = false;
                self.notify(format!("Cannot load collector: {error}"));
            }
        }
    }

    fn save_marks(&mut self, ids: Option<Vec<u32>>) -> bool {
        let result = match ids {
            Some(ids) => self.scan.save_visible(ids),
            None => self.scan.save(Vec::new()),
        };
        match result {
            Ok(marks) => {
                self.marks = marks;
                true
            }
            Err(error) => {
                self.notify(format!("Collector not saved: {error}"));
                false
            }
        }
    }

    fn collect(&mut self, toggle: bool) -> io::Result<()> {
        if !self.marks_loaded {
            self.restore_marks();
            if !self.marks_loaded || self.review {
                return Ok(());
            }
        }
        let Some(id) = self.selected().map(|e| e.id) else {
            return Ok(());
        };
        if let Some(pos) = self.marks.iter().position(|e| e.id == id) {
            if !toggle && !self.review {
                return Ok(());
            }
            let mut ids = self.mark_ids();
            ids.remove(pos);
            let amount = self.marks[pos].bytes;
            if self.save_marks(Some(ids)) {
                self.chart.highlight(&[id]);
                self.motion.play(Phase::Undo, amount);
            }
        } else {
            let before: u64 = self.marks.iter().map(|e| e.bytes).sum();
            let mut ids = self.mark_ids();
            ids.push(id);
            if ids.len() > 500 {
                let marks = self.scan.collect(ids)?;
                if marks.len() > 500 {
                    self.notify("Collector full");
                    return Ok(());
                }
                ids = marks.iter().map(|e| e.id).collect();
            }
            if !self.save_marks(Some(ids)) {
                return Ok(());
            }
            if self.marks.iter().any(|e| e.id == id) {
                let after: u64 = self.marks.iter().map(|e| e.bytes).sum();
                self.chart.highlight(&[id]);
                self.motion.play(Phase::Pick, after.saturating_sub(before));
            } else {
                self.notify("Already included");
            }
        }
        Ok(())
    }

    fn begin_delete(&mut self) {
        if !self.marks_loaded {
            self.restore_marks();
            return;
        }
        if self.marks.is_empty() {
            return;
        }
        let ids = self.mark_ids();
        self.scroll = 0;
        self.popup = Some(match Plan::prepare(self.scan, &ids) {
            Ok(plan) => {
                if self
                    .view
                    .ancestors
                    .iter()
                    .chain([&self.view.current])
                    .any(|p| ids.contains(&p.id))
                {
                    self.chart.highlight(&[self.view.current.id]);
                } else {
                    self.chart.highlight(&ids);
                }
                self.motion
                    .play(Phase::Review, self.marks.iter().map(|m| m.bytes).sum());
                self.review = false;
                self.mode = Mode::Split;
                Popup::Delete { plan, drawn: false }
            }
            Err(error) => Popup::Report(format!("Cannot delete: {error}")),
        });
    }

    fn deadline(&self) -> Option<Instant> {
        match &self.popup {
            Some(Popup::Delete { plan, .. }) => plan.deadline,
            _ => None,
        }
    }

    fn execute_delete(&mut self) -> io::Result<()> {
        let Some(Popup::Delete { plan, .. }) = self.popup.take() else {
            return Ok(());
        };
        self.scroll = 0;
        match plan.execute(self.scan) {
            Ok(outcome) => {
                self.marks = outcome.remaining;
                if outcome.success {
                    self.chart.prepare_reflow(&self.view);
                    self.motion.receipt = outcome.message;
                    self.motion.play(Phase::Done, self.motion.amount);
                } else {
                    self.motion.phase = Phase::Still;
                    self.popup = Some(Popup::Report(outcome.message));
                    self.reset_root()?;
                    self.update(false)?;
                }
            }
            Err(error) => {
                self.motion.phase = Phase::Still;
                self.popup = Some(Popup::Report(format!("Delete failed: {error}")));
            }
        }
        Ok(())
    }

    fn copy(&mut self, all: bool) -> io::Result<()> {
        let payload = if all {
            if self.marks.is_empty() {
                self.notify("Collector is empty");
                return Ok(());
            }
            let paths = self
                .marks
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>();
            STANDARD.encode(paths.join("\n"))
        } else {
            STANDARD.encode(&self.selected().unwrap_or(&self.view.current).path)
        };
        let mut out = io::stdout().lock();
        write!(out, "\x1b]52;c;{payload}\x07")?;
        out.flush()?;
        self.notify("Copy requested via OSC 52");
        Ok(())
    }

    fn move_by(&mut self, delta: isize) {
        if self.popup.is_some() {
            self.scroll = self.scroll.saturating_add_signed(delta);
        } else if let Some(slot) = self.arc {
            self.arc = Some(self.chart.next(slot, delta));
        } else {
            let cur = self.cursor_mut();
            cur.index = cur.index.saturating_add_signed(delta);
        }
    }

    fn wheel(&mut self, delta: isize) {
        if self.popup.is_some() || self.arc.is_some() {
            self.move_by(delta);
        } else {
            let page = self.page;
            let count = self.count();
            let cur = self.cursor_mut();
            cur.top = cur
                .top
                .saturating_add_signed(delta)
                .min(count.saturating_sub(page));
            cur.index = cur.index.clamp(cur.top, cur.top + page - 1);
        }
    }

    fn change_sort(&mut self, reverse: bool) -> io::Result<()> {
        let sort = &mut self.here.query.sort;
        if reverse {
            if sort.starts_with('-') {
                sort.remove(0);
            } else {
                sort.insert(0, '-');
            }
        } else {
            let pos = SORTS
                .iter()
                .position(|s| *s == sort.trim_start_matches('-'))
                .unwrap_or(0);
            *sort = SORTS[(pos + 1) % SORTS.len()].into();
        }
        self.reset_filter()
    }

    fn edit(&mut self, key: KeyEvent) -> io::Result<()> {
        use KeyCode::*;
        let pos = self.editing.as_mut().unwrap();
        let s = &mut self.here.query.search;
        let prev = s[..*pos].char_indices().next_back().map_or(0, |(i, _)| i);
        let next = *pos + s[*pos..].chars().next().map_or(0, char::len_utf8);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            Char('u') if ctrl => {
                s.clear();
                *pos = 0;
            }
            Char(c) if !ctrl && !c.is_control() => {
                s.insert(*pos, c);
                *pos += c.len_utf8();
            }
            Backspace => {
                s.replace_range(prev..*pos, "");
                *pos = prev;
            }
            Delete => {
                s.replace_range(*pos..next, "");
            }
            Esc => {
                s.clear();
                self.editing = None;
            }
            Left | Right | Home | End => {
                *pos = match key.code {
                    Left => prev,
                    Right => next,
                    Home => 0,
                    _ => s.len(),
                };
                return Ok(());
            }
            Enter | Tab => {
                self.editing = None;
                return Ok(());
            }
            Up | Down | PageUp | PageDown => {
                let step = if matches!(key.code, PageUp | PageDown) {
                    self.page as isize
                } else {
                    1
                };
                self.move_by(if matches!(key.code, PageUp | Up) {
                    -step
                } else {
                    step
                });
                return Ok(());
            }
            _ => return Ok(()),
        }
        self.reset_filter()
    }

    fn key(&mut self, key: KeyEvent) -> io::Result<()> {
        use KeyCode::*;
        if key.kind == KeyEventKind::Release
            || (key.kind == KeyEventKind::Repeat
                && (matches!(self.popup, Some(Popup::Delete { .. }))
                    || matches!(
                        key.code,
                        Backspace | Char('d' | 'D' | 'x' | 'X' | 'c' | 'C')
                    )))
        {
            return Ok(());
        }
        self.notice = None;
        if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, Char('c' | 'd')) {
            self.quit = true;
        } else if self.editing.is_some() {
            self.edit(key)?;
        } else if key.modifiers.contains(KeyModifiers::ALT)
            && matches!(key.code, Left | Right)
            && self.popup.is_none()
        {
            self.history(key.code == Right)?;
        } else if (key.modifiers - KeyModifiers::SHIFT).is_empty() {
            self.command(key.code)?;
        }
        self.hover = None;
        Ok(())
    }

    fn command(&mut self, key: KeyCode) -> io::Result<()> {
        use KeyCode::*;
        if self.motion.phase == Phase::Done {
            if key == Char('q') {
                self.quit = true;
            }
            return Ok(());
        }
        if let Some(Popup::Delete { drawn, plan }) = &mut self.popup {
            match key {
                Esc => {
                    self.popup = None;
                    self.motion.play(Phase::Cancel, self.motion.amount);
                }
                Up => self.move_by(-1),
                Down => self.move_by(1),
                PageUp => self.move_by(-(self.page as isize)),
                PageDown => self.move_by(self.page as isize),
                Home => self.scroll = 0,
                End => self.scroll = usize::MAX,
                Char('q') => self.quit = true,
                Enter if *drawn && plan.deadline.is_none() => {
                    self.motion.play(Phase::Drain, self.motion.amount);
                    plan.confirm(self.motion.start);
                }
                _ => {}
            }
            return Ok(());
        }
        match key {
            Char('q') => self.quit = true,
            Up | Char('k') => self.move_by(-1),
            Down | Char('j') => self.move_by(1),
            PageUp => self.move_by(-(self.page as isize)),
            PageDown => self.move_by(self.page as isize),
            Home | Char('g') | End | Char('G') => {
                let last = matches!(key, End | Char('G'));
                if self.popup.is_some() {
                    self.scroll = if last { usize::MAX } else { 0 };
                } else {
                    self.arc = None;
                    self.cursor_mut().index = if last {
                        self.count().saturating_sub(1)
                    } else {
                        0
                    };
                }
            }
            Esc | Char('?') if self.popup.is_some() => self.popup = None,
            Enter if matches!(self.popup, Some(Popup::Report(_))) => self.popup = None,
            _ if matches!(self.popup, Some(Popup::Help | Popup::Report(_))) => {}
            Char('y' | 'Y') => self.copy(key == Char('Y'))?,
            Backspace => self.collect(false)?,
            Char('p') => self.reveal()?,
            Enter | Right | Char('l') if self.popup.is_some() => {
                if self.selected().is_some_and(|e| e.dir) {
                    self.open()?;
                } else {
                    self.popup = None;
                }
            }
            Left | Char('i') if self.popup.is_some() => self.popup = None,
            _ if self.popup.is_some() => {}
            Char('?') | F(1) => {
                self.popup = Some(Popup::Help);
                self.scroll = 0;
            }
            Char('i') => self.info(self.selected().unwrap_or(&self.view.current).id)?,
            Char('I') => self.info(self.view.current.id)?,
            Char('c' | 'C') => {
                if !self.marks_loaded {
                    self.restore_marks();
                }
                self.arc = None;
                self.review = !self.review;
            }
            Char('d' | 'D') => self.begin_delete(),
            Enter => self.open()?,
            Left | Esc | Char('h') if self.review => self.review = false,
            Char('x' | 'X') if self.review && self.marks_loaded && !self.marks.is_empty() => {
                if self.save_marks(None) {
                    self.motion.phase = Phase::Still;
                    self.notify("List cleared · files stay on disk");
                }
            }
            _ if self.review => {}
            Char('[') => self.history(false)?,
            Char(']') => self.history(true)?,
            Char('R') => self.update(true)?,
            Char('/') => {
                if self.mode == Mode::Chart {
                    self.mode = Mode::Split;
                }
                self.arc = None;
                self.editing = Some(self.here.query.search.len());
            }
            Esc if !self.here.query.search.is_empty() => {
                self.here.query.search.clear();
                self.reset_filter()?;
            }
            Left | Char('h') if self.arc.is_some() => {
                self.arc = self.chart.inner(self.arc.unwrap())
            }
            Right | Char('l') if self.arc.is_some() => {
                if let Some(outer) = self.chart.outer(self.arc.unwrap()) {
                    self.arc = Some(outer);
                } else {
                    self.open()?;
                }
            }
            Right | Char('l') => self.open()?,
            Left | Esc | Char('h') => self.parent()?,
            Char('~') => self.visit(0)?,
            Tab | BackTab => {
                if self.arc.is_some() {
                    self.arc = None;
                    if self.mode == Mode::Chart {
                        self.mode = if self.wide { Mode::Split } else { Mode::List };
                    }
                } else {
                    self.arc = self.visible_arc().or_else(|| self.chart.first());
                    if !self.wide {
                        self.mode = Mode::Chart;
                    } else if self.mode == Mode::List {
                        self.mode = Mode::Split;
                    }
                }
            }
            Char('s') => self.change_sort(false)?,
            Char('r') => self.change_sort(true)?,
            Char('-' | '+' | '=') => {
                let delta = if key == Char('-') { -1 } else { 1 };
                let depth = &mut self.here.query.depth;
                let next = depth.saturating_add_signed(delta).clamp(1, 6);
                if *depth != next {
                    *depth = next;
                    self.load(None)?;
                }
            }
            Char('v') => {
                self.arc = None;
                self.mode = match self.mode {
                    Mode::Split if self.wide => Mode::List,
                    Mode::Chart => Mode::Split,
                    _ => Mode::Chart,
                };
            }
            Char('t') if supports_graphics() => self.pixels = !self.pixels,
            _ => {}
        }
        Ok(())
    }

    fn mouse(&mut self, mouse: MouseEvent, zones: &Zones) -> io::Result<bool> {
        use MouseEventKind::*;
        let hit = zones.pick(mouse.column as usize, mouse.row as usize, &self.chart);
        if self.motion.phase == Phase::Done {
            return Ok(false);
        }
        if matches!(self.popup, Some(Popup::Delete { .. })) {
            match mouse.kind {
                ScrollUp => self.move_by(-1),
                ScrollDown => self.move_by(1),
                Down(MouseButton::Left) => {
                    if let Some(Hit::Key(key)) = hit {
                        self.command(key)?;
                    }
                }
                _ => return Ok(false),
            }
            return Ok(true);
        }
        if matches!(mouse.kind, Up(_)) || (mouse.kind == Moved && self.hover == hit) {
            return Ok(false);
        }
        if matches!(mouse.kind, ScrollUp | ScrollDown) {
            if !matches!(hit, Some(Hit::Arc(_))) {
                self.arc = None;
            }
            let step = if self.arc.is_some() { 1 } else { 3 };
            self.wheel(if mouse.kind == ScrollUp { -step } else { step });
            self.hover = None;
            return Ok(true);
        }
        if matches!(self.hover, Some(Hit::Arc(_))) {
            self.arc = None;
        }
        self.hover = hit;
        match hit {
            Some(Hit::Row(i) | Hit::Mark(i)) => {
                self.cursor_mut().index = i;
                self.arc = None;
            }
            Some(Hit::Arc(slot)) => self.arc = Some(slot),
            _ => {}
        }
        if mouse.kind == Down(MouseButton::Right) {
            if matches!(hit, Some(Hit::Row(_) | Hit::Mark(_) | Hit::Arc(_))) {
                self.collect(true)?;
            }
        } else if matches!(
            mouse.kind,
            Down(MouseButton::Left) | Drag(MouseButton::Left)
        ) {
            if self.editing.is_some()
                && let Some(Hit::Key(
                    key @ (KeyCode::Enter | KeyCode::Esc | KeyCode::Up | KeyCode::Down),
                )) = hit
            {
                self.edit(KeyEvent::new(key, KeyModifiers::NONE))?;
                self.hover = None;
                return Ok(true);
            }
            self.editing = None;
            self.notice = None;
            match hit {
                Some(Hit::Seek(i)) => self.cursor_mut().index = i,
                _ if matches!(mouse.kind, Drag(_)) => {}
                Some(Hit::Mark(_)) => self.collect(true)?,
                Some(Hit::Row(_) | Hit::Arc(_)) => self.open()?,
                Some(Hit::Go(id)) => self.visit(id)?,
                Some(Hit::Up) => self.parent()?,
                Some(Hit::Key(key)) => self.command(key)?,
                None => {}
            }
            self.hover = None;
        }
        Ok(true)
    }
}

fn supports_graphics() -> bool {
    let term = std::env::var("TERM").unwrap_or_default();
    !term.starts_with("screen")
        && !term.starts_with("tmux")
        && term != "dumb"
        && (matches!(term.as_str(), "xterm-kitty" | "xterm-ghostty")
            || (std::env::var_os("TMUX").is_none()
                && (std::env::var_os("KITTY_WINDOW_ID").is_some()
                    || std::env::var("TERM_PROGRAM")
                        .is_ok_and(|s| s.eq_ignore_ascii_case("ghostty")))))
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

struct Terminal {
    renderer: chart::Renderer,
    handlers: [(libc::c_int, libc::sighandler_t); 3],
}

impl Terminal {
    fn enter() -> io::Result<Self> {
        STOP.store(false, Ordering::Relaxed);
        terminal::enable_raw_mode()?;
        let handlers = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP].map(|signal| {
            // The handler only sets an atomic. Restore termios from the event loop, not a signal.
            (signal, unsafe {
                libc::signal(signal, stop as *const () as libc::sighandler_t)
            })
        });
        let terminal = Self {
            renderer: chart::Renderer::default(),
            handlers,
        };
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            Hide,
            DisableLineWrap,
            EnableMouseCapture,
            EnableBracketedPaste
        )?;
        Ok(terminal)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let mut out = io::stdout().lock();
        let _ = self.renderer.clear(&mut out);
        let _ = out.write_all(b"\x1b[?2026l\x1b[0m");
        let _ = execute!(
            out,
            DisableBracketedPaste,
            DisableMouseCapture,
            EnableLineWrap,
            Show,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
        for (signal, handler) in self.handlers {
            if handler != libc::SIG_ERR {
                unsafe { libc::signal(signal, handler) };
            }
        }
    }
}

pub fn run(scan: &mut Session) -> io::Result<()> {
    let mut app = App::new(scan)?;
    let mut term = Terminal::enter()?;
    let mut metrics = layout::Metrics::read()?;
    let mut frame = Canvas::default();
    let mut last = Canvas::default();
    let mut zones = Zones::default();
    let mut out = Vec::new();
    let mut refresh = Instant::now() + REFRESH;
    let mut dirty = true;
    while !app.quit && !STOP.load(Ordering::Relaxed) {
        let now = Instant::now();
        if app.deadline().is_some_and(|deadline| now >= deadline) && !event::poll(Duration::ZERO)? {
            app.execute_delete()?;
            dirty = true;
        }
        let drawing = app.motion.active();
        if !drawing && matches!(app.motion.phase, Phase::Pick | Phase::Undo | Phase::Cancel) {
            app.motion.phase = Phase::Still;
            dirty = true;
        }
        if app.motion.phase == Phase::Done && !drawing {
            app.motion.phase = Phase::Receipt;
            app.motion.start = Instant::now();
            app.reset_root()?;
            app.update(false)?;
            dirty = true;
        }
        if app.motion.phase == Phase::Receipt && app.motion.time() > 3.8 {
            app.motion.phase = Phase::Still;
            dirty = true;
        }
        if drawing && now >= app.motion.next {
            dirty = true;
        }
        if now >= refresh {
            if app.motion.phase == Phase::Done || matches!(app.popup, Some(Popup::Delete { .. })) {
                dirty |= app.deadline().is_some();
            } else if app.view.scanning {
                app.refresh()?;
                dirty = true;
            } else if app.state == State::Refreshing {
                let previous = app.state;
                app.update(false)?;
                dirty |= app.state != previous;
            }
            refresh = Instant::now() + REFRESH;
        }
        if app.notice.as_ref().is_some_and(|(_, until)| now >= *until) {
            app.notice = None;
            dirty = true;
        }
        if dirty {
            app.wide = metrics.w >= 72 && metrics.h >= 17;
            app.motion.next =
                Instant::now() + Duration::from_millis(if app.pixels { 42 } else { 30 });
            app.chart.animate(&app.motion);
            let layout = Layout::new(&app, metrics);
            app.fit(layout.page())?;
            frame.reset(metrics.w, metrics.h);
            zones.reset();
            out.clear();
            out.extend_from_slice(b"\x1b[?2026h");
            layout.draw(
                &mut app,
                &mut frame,
                &mut zones,
                &mut term.renderer,
                &mut out,
            )?;
            frame.draw(&mut out, &last)?;
            if let Some(Popup::Delete { drawn, .. }) = &mut app.popup
                && !*drawn
            {
                // A buffered Enter from before the review frame cannot confirm it.
                *drawn = metrics.w >= 22 && metrics.h >= 8 && !event::poll(Duration::ZERO)?;
            }
            out.extend_from_slice(b"\x1b[?2026l");
            let mut stdout = io::stdout().lock();
            stdout.write_all(&out)?;
            stdout.flush()?;
            std::mem::swap(&mut last, &mut frame);
            dirty = false;
        }
        let wait = if let Some(deadline) = app.deadline() {
            deadline
                .min(refresh)
                .saturating_duration_since(Instant::now())
        } else if app.view.scanning {
            refresh.saturating_duration_since(Instant::now())
        } else {
            Duration::from_millis(250)
        };
        let wait = if drawing {
            wait.min(app.motion.next.saturating_duration_since(Instant::now()))
        } else {
            wait
        };
        if !event::poll(wait)? {
            continue;
        }
        dirty = true;
        match event::read()? {
            Event::Key(key) => app.key(key)?,
            Event::Mouse(mouse) => dirty = app.mouse(mouse, &zones)?,
            Event::Paste(text) if app.editing.is_some() => {
                let pos = app.editing.as_mut().unwrap();
                let insert: String = text.chars().filter(|c| !c.is_control()).collect();
                app.here.query.search.insert_str(*pos, &insert);
                *pos += insert.len();
                app.reset_filter()?;
            }
            Event::Resize(_, _) => {
                metrics = layout::Metrics::read()?;
                if let Some(Popup::Delete { drawn, .. }) = &mut app.popup {
                    *drawn = false;
                    if (metrics.w < 22 || metrics.h < 8) && app.deadline().is_some() {
                        app.command(KeyCode::Esc)?;
                    }
                }
                app.hover = None;
                last = Canvas::default();
                term.renderer.clear(&mut io::stdout())?;
            }
            _ => dirty = matches!(app.popup, Some(Popup::Delete { drawn: false, .. })),
        }
    }
    Ok(())
}
