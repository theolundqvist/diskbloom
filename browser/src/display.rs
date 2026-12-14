use super::*;
use crate::{COPY, PASTE, host};
use std::cell::RefCell;

struct Display {
    screen: Screen,
    renderer: chart::Renderer,
    words: Vec<u32>,
    manual_layout: bool,
}

thread_local! {
    static DISPLAY: RefCell<Option<Display>> = const { RefCell::new(None) };
}

impl Display {
    fn awaiting_paint(&self) -> bool {
        !self.screen.dirty
            && self.screen.metrics.visible()
            && matches!(
                &self.screen.app.popup,
                Some(Popup::Delete { drawn: false, plan }) if plan.deadline.is_none()
            )
    }

    fn flags(&self) -> u32 {
        let app = &self.screen.app;
        if app.quit {
            return 1;
        }
        ((app.editing.is_some() as u32) << 1)
            | ((app.timeline.is_some() as u32) << 2)
            | ((app.reviewing_delete() as u32) << 3)
            | (((app.mode == Mode::Chart) as u32) << 4)
            | (((crate::copy_len() != 0) as u32) << 5)
            | (((!app.pixels) as u32) << 6)
            | (((app.popup.is_some() || app.review) as u32) << 7)
            | (((app.popup.is_none() && app.review) as u32) << 8)
            | ((self.awaiting_paint() as u32) << 9)
            | ((app.deadline().is_some() as u32) << 10)
    }

    fn tick(&mut self) -> io::Result<i32> {
        let screen = &mut self.screen;
        if screen.app.quit || screen.metrics.w == 0 || screen.metrics.h == 0 {
            return Ok(-1);
        }
        screen.draw(&mut self.renderer)?;
        if screen.dirty {
            screen.frame.send(&mut self.words);
            screen.sent();
        }
        Ok(screen.wake().map_or(-1, |at| {
            let wait = at.saturating_duration_since(Instant::now());
            wait.as_millis().min(i32::MAX as u128) as i32
        }))
    }
}

fn fatal(error: io::Error) {
    let text = error.to_string();
    unsafe { host::error(text.as_ptr(), text.len()) };
}

fn update<T>(idle: T, f: impl FnOnce(&mut Display) -> io::Result<T>) -> T {
    DISPLAY.with_borrow_mut(|slot| {
        let Some(display) = slot else { return idle };
        match f(display) {
            Ok(value) => value,
            Err(error) => {
                *slot = None;
                fatal(error);
                idle
            }
        }
    })
}

fn input(f: impl FnOnce(&mut App, &Zones) -> io::Result<bool>) {
    COPY.with_borrow_mut(String::clear);
    update((), |display| {
        let screen = &mut display.screen;
        let app = &mut screen.app;
        if app.quit {
            return Ok(());
        }
        let mode = app.mode;
        let reviewing = app.reviewing_delete();
        screen.dirty |= f(app, &screen.zones)?;
        display.manual_layout |= app.mode != mode;
        if app.quit {
            app.popup = None;
            if app.timeline.take().is_some() {
                app.scan.cancel_timeline()?;
            }
        } else if reviewing != app.reviewing_delete() {
            screen.zones.reset();
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub fn init(pixels: u32, older_than_days: u32) {
    COPY.with_borrow_mut(String::clear);
    DISPLAY.with_borrow_mut(|slot| {
        *slot = None;
        let age = (older_than_days != 0).then_some(older_than_days);
        match App::new(Session::new(), age) {
            Ok(mut app) => {
                app.pixels = pixels != 0;
                *slot = Some(Display {
                    screen: Screen::new(app, layout::Metrics::default()),
                    renderer: chart::Renderer::default(),
                    words: Vec::new(),
                    manual_layout: false,
                });
            }
            Err(error) => fatal(error),
        }
    });
}

#[unsafe(no_mangle)]
pub fn resize(cols: usize, rows: usize, aspect: f32, cell: f32) {
    update((), |display| {
        let metrics = layout::Metrics::browser(cols, rows, aspect, cell);
        display.screen.resize(metrics)?;
        let app = &mut display.screen.app;
        if !display.manual_layout && !app.reviewing_delete() && !app.review && app.editing.is_none()
        {
            app.mode = if app.wide { Mode::Split } else { Mode::Chart };
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub fn presented() {
    update((), |display| {
        if display.awaiting_paint()
            && let Some(Popup::Delete { drawn, .. }) = &mut display.screen.app.popup
        {
            *drawn = true;
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub fn key(code: u32, modifiers: u8, repeat: u32) {
    let Some(code) = KeyCode::from_code(code) else {
        return;
    };
    let mut event = KeyEvent::new(code, KeyModifiers::from_bits_truncate(modifiers));
    if repeat != 0 {
        event.kind = KeyEventKind::Repeat;
    }
    input(|app, _| {
        app.key(event)?;
        Ok(true)
    });
}

#[unsafe(no_mangle)]
pub fn mouse(kind: usize, column: u16, row: u16) -> bool {
    let Some(event) = MouseEvent::from_code(kind, column, row) else {
        return false;
    };
    let mut numeric = false;
    input(|app, zones| {
        numeric = event.kind == MouseEventKind::Down(MouseButton::Left)
            && app.timeline.is_some()
            && zones.pick(column as usize, row as usize, app) == Some(Hit::Key(KeyCode::Insert));
        app.pending_g = None;
        app.mouse(event, zones)
    });
    numeric
}

#[unsafe(no_mangle)]
pub fn paste() {
    PASTE.with_borrow(|buffer| {
        input(|app, _| {
            app.paste(&String::from_utf8_lossy(buffer))?;
            Ok(app.timeline.is_some() || app.editing.is_some())
        });
    });
}

#[unsafe(no_mangle)]
pub fn blur() {
    input(|app, _| {
        app.pending_g = None;
        if !app.reviewing_delete() {
            return Ok(false);
        }
        app.command(KeyCode::Esc)?;
        Ok(true)
    });
}

#[unsafe(no_mangle)]
pub fn tick() -> i32 {
    update(-1, Display::tick)
}

#[unsafe(no_mangle)]
pub fn flags() -> u32 {
    DISPLAY.with_borrow(|slot| slot.as_ref().map_or(0, Display::flags))
}

#[unsafe(no_mangle)]
pub fn back_len() -> u32 {
    update(0, |display| Ok(display.screen.app.back.len() as u32))
}

#[unsafe(no_mangle)]
pub fn future_len() -> u32 {
    update(0, |display| Ok(display.screen.app.future.len() as u32))
}

#[unsafe(no_mangle)]
pub fn older_than() -> u32 {
    update(0, |display| {
        Ok(display.screen.app.here.query.older_than.unwrap_or(0))
    })
}
