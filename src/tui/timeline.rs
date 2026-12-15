use std::io;
use std::time::Duration;

use super::{
    App, Cursor, Hit, Instant, KeyCode, MouseButton, MouseEvent, MouseEventKind, State, Status,
    Zones,
};
use crate::model::{Query, View};
use crate::session::TimelinePreview;

const PRESETS: [u32; 6] = [7, 30, 90, 180, 365, 730];

pub(super) struct Timeline {
    query: Query,
    original: Option<View>,
    cursor: Cursor,
    arc: Option<u32>,
    pub(super) days: u32,
    typed_from: Option<u32>,
    due: Option<Instant>,
    probes: u8,
    pub(super) pending: Option<u32>,
    applying: bool,
    watching_cleanup: bool,
    dragging: bool,
}

impl Timeline {
    pub(super) fn typing(&self) -> bool {
        self.typed_from.is_some()
    }

    pub(super) fn activity(&self) -> &'static str {
        if !self.query.timeline {
            "Clearing age"
        } else if self.applying {
            "Applying"
        } else {
            "Filtering"
        }
    }

    fn change(&mut self, days: u32, typing: bool) {
        if typing {
            self.typed_from.get_or_insert(self.days);
        } else {
            self.typed_from = None;
        }
        if self.query.older_than == Some(days) {
            return;
        }
        self.days = days;
        self.query.older_than = Some(days);
        self.query.timeline = true;
        self.applying = false;
        self.probes = 0;
        self.pending = Some(0);
        if typing {
            self.due = Some(Instant::now() + Duration::from_millis(70));
        } else {
            self.due
                .get_or_insert(Instant::now() + Duration::from_millis(32));
        }
    }
}

impl App {
    pub(super) fn open_timeline(&mut self) {
        self.finish_reflow();
        let q = &self.here.query;
        let days = q.older_than.unwrap_or(90);
        self.timeline = Some(Timeline {
            query: Query {
                offset: 0,
                limit: q.limit.max(super::layout::MAX_HEIGHT),
                older_than: Some(days),
                timeline: true,
                ..q.clone()
            },
            original: None,
            cursor: self.here.cursor,
            arc: self.arc.map(|slot| self.chart.get(slot).id),
            days,
            typed_from: None,
            due: Some(Instant::now()),
            probes: 0,
            pending: Some(0),
            applying: false,
            watching_cleanup: self.deleting,
            dragging: false,
        });
    }

    pub(super) fn preview_pending(&self) -> bool {
        self.timeline.as_ref().is_some_and(|t| t.pending.is_some())
    }

    pub(super) fn preview_at(&self) -> Option<Instant> {
        self.timeline.as_ref()?.due
    }

    pub(super) fn refresh_timeline(&mut self, now: Instant) {
        let timeline = self.timeline.as_mut().unwrap();
        if self.view.scanning {
            timeline.due.get_or_insert(now);
        }
        if timeline.watching_cleanup
            && matches!(
                self.scan.cleanup_status(),
                Ok(Status::Finished(_) | Status::Idle)
            )
        {
            timeline.watching_cleanup = false;
            timeline.due = Some(now);
        }
    }

    pub(super) fn preview_days(&mut self) -> bool {
        let timeline = self.timeline.as_mut().unwrap();
        let result = self.scan.timeline(&timeline.query);
        let view = match result {
            Ok(TimelinePreview::Pending(checked)) => {
                let quick = timeline.probes < 8;
                timeline.probes = timeline.probes.saturating_add(1);
                timeline.due =
                    Some(Instant::now() + Duration::from_millis(if quick { 1 } else { 16 }));
                if let Some(last) = &mut timeline.pending
                    && !quick
                    && *last != checked
                {
                    *last = checked;
                    return true;
                }
                return false;
            }
            Ok(TimelinePreview::Ready(Some(view))) => view,
            other => {
                let error = other
                    .err()
                    .unwrap_or_else(|| io::Error::other("Unknown directory"));
                self.cancel_timeline();
                self.notify(format!("Cannot preview age: {error}"));
                return true;
            }
        };
        let original = self.set_view(*view, false);
        let timeline = self.timeline.as_mut().unwrap();
        timeline.original.get_or_insert(original);
        timeline.due = None;
        timeline.probes = 0;
        timeline.pending = None;
        self.here.cursor = Cursor::default();
        self.arc = None;
        if timeline.applying {
            self.apply_timeline();
        }
        true
    }

    fn apply_timeline(&mut self) {
        let mut timeline = self.timeline.take().unwrap();
        timeline.query.timeline = false;
        timeline.query.id = self.view.current.id;
        self.here.query = timeline.query;
        self.hover = None;
        if self.state == State::Scanning && !self.view.scanning {
            self.marks_loaded = false;
        }
    }

    fn cancel_timeline(&mut self) {
        let timeline = self.timeline.take().unwrap();
        if let Some(view) = timeline.original {
            self.set_view(view, false);
        }
        self.here.cursor = timeline.cursor;
        self.arc = timeline.arc.and_then(|id| self.chart.find(id));
        self.hover = None;
        if let Err(error) = self.scan.cancel_timeline() {
            self.notify(format!("Cannot cancel preview: {error}"));
        }
    }

    pub(super) fn paste_days(&mut self, text: &str) {
        let text = text.trim();
        if text.bytes().all(|b| b.is_ascii_digit())
            && let Ok(days @ 1..) = text.parse::<u32>()
        {
            self.notice = None;
            self.timeline.as_mut().unwrap().change(days, true);
        } else {
            self.notify("Paste a positive number of days");
        }
    }

    pub(super) fn timeline_key(&mut self, key: KeyCode) {
        use KeyCode::*;
        self.notice = None;
        self.hover = None;
        let timeline = self.timeline.as_mut().unwrap();
        let now = timeline.days;
        let mut typing = false;
        let days = match key {
            Esc => return self.cancel_timeline(),
            Enter | Char('f' | 'x') => {
                if key == Char('x') {
                    if self.here.query.older_than.is_none() {
                        return self.cancel_timeline();
                    }
                    timeline.query.older_than = None;
                    timeline.query.timeline = false;
                    timeline.pending = Some(0);
                } else if timeline.due.is_none() {
                    return self.apply_timeline();
                }
                timeline.applying = true;
                timeline.probes = 0;
                timeline.pending.get_or_insert(0);
                timeline.due = Some(Instant::now());
                return;
            }
            Char(digit @ '0'..='9') => {
                let base = if timeline.typing() { now } else { 0 };
                let Some(days) = base
                    .checked_mul(10)
                    .and_then(|n| n.checked_add(digit as u32 - '0' as u32))
                else {
                    self.notify("Too many days");
                    return;
                };
                if days == 0 {
                    return;
                }
                typing = true;
                days
            }
            Backspace => {
                let Some(before) = timeline.typed_from else {
                    return;
                };
                typing = now >= 10;
                if typing { now / 10 } else { before }
            }
            Left | Char('h') => now.saturating_sub(1).max(1),
            Right | Char('l') => now.saturating_add(1),
            Down | Char('j') => PRESETS.into_iter().find(|&d| d > now).unwrap_or(now),
            Up | Char('k') => PRESETS.into_iter().rev().find(|&d| d < now).unwrap_or(now),
            Insert => {
                timeline.typed_from = None;
                self.notify("Type or paste a number of days");
                return;
            }
            _ => return,
        };
        timeline.change(days, typing);
    }

    pub(super) fn timeline_mouse(
        &mut self,
        mouse: MouseEvent,
        hit: Option<Hit>,
        zones: &Zones,
    ) -> bool {
        use MouseEventKind::*;
        let timeline = self.timeline.as_mut().unwrap();
        let day = match mouse.kind {
            Down(MouseButton::Left) => {
                timeline.dragging = matches!(hit, Some(Hit::Day(_)));
                match hit {
                    Some(Hit::Day(day)) => day,
                    Some(Hit::Key(key)) => {
                        self.timeline_key(key);
                        return true;
                    }
                    _ => return false,
                }
            }
            Drag(MouseButton::Left) if timeline.dragging => {
                let Some(day) = zones.day(mouse.column as usize) else {
                    return false;
                };
                day
            }
            Up(MouseButton::Left) => {
                timeline.dragging = false;
                return false;
            }
            ScrollUp | ScrollDown => {
                self.timeline_key(if mouse.kind == ScrollUp {
                    KeyCode::Up
                } else {
                    KeyCode::Down
                });
                return true;
            }
            Moved => {
                timeline.dragging = false;
                let hover = hit.filter(|h| matches!(h, Hit::Key(_)));
                let changed = self.hover != hover;
                self.hover = hover;
                return changed;
            }
            _ => return false,
        };
        self.notice = None;
        self.hover = None;
        timeline.change(day, false);
        true
    }
}
