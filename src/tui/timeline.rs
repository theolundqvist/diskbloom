use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};

use super::{App, Cursor, Hit, Zones};

const PRESETS: [u32; 6] = [7, 30, 90, 180, 365, 730];

pub(super) struct Timeline {
    prior: Option<u32>,
    cursor: Cursor,
    offset: usize,
    limit: usize,
    arc: Option<u32>,
    days: u32,
    typed_from: Option<u32>,
    due: Option<Instant>,
    dragging: bool,
}

impl Timeline {
    pub(super) fn typing(&self) -> bool {
        self.typed_from.is_some()
    }

    fn change(&mut self, days: u32, loaded: Option<u32>, typing: bool) {
        if typing {
            self.typed_from.get_or_insert(self.days);
        } else {
            self.typed_from = None;
        }
        self.days = days;
        if loaded == Some(days) {
            self.due = None;
        } else if typing {
            self.due = Some(Instant::now() + Duration::from_millis(70));
        } else if self.due.is_none() {
            self.due = Some(Instant::now() + Duration::from_millis(32));
        }
    }
}

impl App<'_> {
    pub(super) fn open_timeline(&mut self) -> io::Result<()> {
        let q = &mut self.here.query;
        let days = q.older_than.unwrap_or(90);
        self.timeline = Some(Timeline {
            prior: q.older_than,
            cursor: self.here.cursor,
            offset: q.offset,
            limit: q.limit,
            arc: self.arc.map(|slot| self.chart.get(slot).id),
            days,
            typed_from: None,
            due: None,
            dragging: false,
        });
        q.timeline = true;
        q.older_than = Some(days);
        self.reset_filter()
    }

    pub(super) fn preview_at(&self) -> Option<Instant> {
        self.timeline.as_ref()?.due
    }

    pub(super) fn preview_days(&mut self) -> io::Result<()> {
        let timeline = self.timeline.as_mut().unwrap();
        timeline.due = None;
        self.here.query.older_than = Some(timeline.days);
        self.reset_filter()
    }

    fn close_timeline(&mut self, key: KeyCode) -> io::Result<()> {
        let timeline = self.timeline.take().unwrap();
        let q = &mut self.here.query;
        q.timeline = false;
        self.hover = None;
        if key == KeyCode::Esc {
            self.here.cursor = timeline.cursor;
            if q.older_than != timeline.prior
                || q.offset != timeline.offset
                || q.limit != timeline.limit
            {
                q.older_than = timeline.prior;
                q.offset = timeline.offset;
                q.limit = timeline.limit;
                self.load(None)?;
            }
            self.arc = timeline.arc.and_then(|id| self.chart.find(id));
        } else if key == KeyCode::Char('x') {
            q.older_than = None;
            self.reset_filter()?;
        } else if timeline.due.is_some() {
            q.older_than = Some(timeline.days);
            self.reset_filter()?;
        }
        Ok(())
    }

    pub(super) fn paste_days(&mut self, text: &str) {
        let text = text.trim();
        if text.bytes().all(|b| b.is_ascii_digit())
            && let Ok(days @ 1..) = text.parse::<u32>()
        {
            self.notice = None;
            self.timeline
                .as_mut()
                .unwrap()
                .change(days, self.here.query.older_than, true);
        } else {
            self.notify("Paste a positive number of days");
        }
    }

    pub(super) fn timeline_key(&mut self, key: KeyCode) -> io::Result<()> {
        use KeyCode::*;
        self.notice = None;
        self.hover = None;
        let timeline = self.timeline.as_mut().unwrap();
        let now = timeline.days;
        let mut typing = false;
        let days = match key {
            Esc | Enter | Char('f' | 'x') => return self.close_timeline(key),
            Char(digit @ '0'..='9') => {
                let base = if timeline.typing() { now } else { 0 };
                let Some(days) = base
                    .checked_mul(10)
                    .and_then(|n| n.checked_add(digit as u32 - '0' as u32))
                else {
                    self.notify("Too many days");
                    return Ok(());
                };
                if days == 0 {
                    return Ok(());
                }
                typing = true;
                days
            }
            Backspace => {
                let Some(before) = timeline.typed_from else {
                    return Ok(());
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
                return Ok(());
            }
            _ => return Ok(()),
        };
        timeline.change(days, self.here.query.older_than, typing);
        Ok(())
    }

    pub(super) fn timeline_mouse(
        &mut self,
        mouse: MouseEvent,
        hit: Option<Hit>,
        zones: &Zones,
    ) -> io::Result<bool> {
        use MouseEventKind::*;
        let timeline = self.timeline.as_mut().unwrap();
        let day = match mouse.kind {
            Down(MouseButton::Left) => {
                timeline.dragging = matches!(hit, Some(Hit::Day(_)));
                match hit {
                    Some(Hit::Day(day)) => day,
                    Some(Hit::Key(key)) => {
                        self.timeline_key(key)?;
                        return Ok(true);
                    }
                    _ => return Ok(false),
                }
            }
            Drag(MouseButton::Left) if timeline.dragging => {
                let Some(day) = zones.day(mouse.column as usize) else {
                    return Ok(false);
                };
                day
            }
            Up(MouseButton::Left) => {
                timeline.dragging = false;
                return Ok(false);
            }
            ScrollUp | ScrollDown => {
                self.timeline_key(if mouse.kind == ScrollUp {
                    KeyCode::Up
                } else {
                    KeyCode::Down
                })?;
                return Ok(true);
            }
            Moved => {
                timeline.dragging = false;
                let hover = hit.filter(|h| matches!(h, Hit::Key(_)));
                let changed = self.hover != hover;
                self.hover = hover;
                return Ok(changed);
            }
            _ => return Ok(false),
        };
        self.notice = None;
        self.hover = None;
        timeline.change(day, self.here.query.older_than, false);
        Ok(true)
    }
}
