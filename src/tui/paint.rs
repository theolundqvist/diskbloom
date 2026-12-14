use std::borrow::Cow;
#[cfg(not(target_arch = "wasm32"))]
use std::io::{self, Write};
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Color(pub u8, pub u8, pub u8);

pub(super) const BG: Color = Color(13, 16, 25);
pub(super) const INK: Color = Color(239, 242, 250);
pub(super) const SUB: Color = Color(167, 174, 193);
pub(super) const FAINT: Color = Color(121, 131, 157);
pub(super) const LINE: Color = Color(43, 49, 65);
pub(super) const MINT: Color = Color(103, 230, 202);
pub(super) const GOLD: Color = Color(248, 212, 123);
pub(super) const COLORS: [Color; 12] = [
    MINT,
    Color(139, 155, 251),
    Color(194, 146, 243),
    Color(249, 142, 175),
    Color(253, 181, 108),
    GOLD,
    Color(103, 187, 252),
    Color(136, 150, 178),
    Color(162, 217, 134),
    Color(233, 151, 221),
    Color(110, 211, 227),
    Color(247, 151, 130),
];

impl Color {
    pub fn mix(self, other: Self, t: f32) -> Self {
        let blend = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t + 0.5) as u8;
        Self(
            blend(self.0, other.0),
            blend(self.1, other.1),
            blend(self.2, other.2),
        )
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Rect {
    pub fn contains(self, x: usize, y: usize) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

// A filename can contain arbitrary control sequences, including OSC and bidi overrides.
fn safe(c: char) -> char {
    match c {
        '\u{061c}'
        | '\u{200e}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}' => '�',
        _ if c.is_control() => '�',
        _ => c,
    }
}

fn columns(c: char) -> usize {
    safe(c).width().unwrap_or(1)
}

pub(super) fn width(s: &str) -> usize {
    s.chars().map(columns).sum()
}

pub(super) fn split_at_width(s: &str, max: usize) -> (&str, &str) {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        n += columns(c);
        if n > max {
            return s.split_at(i);
        }
    }
    (s, "")
}

pub(super) fn tail(s: &str, max: usize) -> Cow<'_, str> {
    if max == 0 {
        return Cow::Borrowed("");
    }
    if width(s) <= max {
        return Cow::Borrowed(s);
    }
    let mut n = 1;
    for (i, c) in s.char_indices().rev() {
        n += columns(c);
        if n > max {
            return Cow::Owned(format!("…{}", &s[i + c.len_utf8()..]));
        }
    }
    Cow::Borrowed(s)
}

#[derive(Clone, PartialEq, Eq)]
struct Cell {
    ch: char,
    suffix: Option<Box<str>>,
    fg: Color,
    bg: Color,
    bold: bool,
}

impl Cell {
    const EMPTY: Self = Self {
        ch: ' ',
        suffix: None,
        fg: INK,
        bg: BG,
        bold: false,
    };
}

#[derive(Default)]
pub(super) struct Canvas {
    pub w: usize,
    pub h: usize,
    cells: Vec<Cell>,
}

impl Canvas {
    pub fn reset(&mut self, w: usize, h: usize) {
        self.w = w;
        self.h = h;
        self.cells.clear();
        self.cells.resize(w * h, Cell::EMPTY);
    }

    pub(super) fn erase(&mut self, x: usize, y: usize, w: usize, h: usize, bg: Color) {
        for row in y..(y + h).min(self.h) {
            let pos = row * self.w + x;
            self.cells[pos..pos + w.min(self.w - x)].fill(Cell { bg, ..Cell::EMPTY });
        }
    }
    pub fn shade(&mut self, x: usize, y: usize, len: usize, color: Color) {
        if y < self.h && x < self.w {
            let start = y * self.w + x;
            for cell in &mut self.cells[start..start + len.min(self.w - x)] {
                cell.bg = color;
            }
        }
    }

    pub fn line(&mut self, x: usize, y: usize, len: usize) {
        for col in x..(x + len).min(self.w) {
            self.put(col, y, '─', LINE);
        }
    }

    pub fn put(&mut self, x: usize, y: usize, ch: char, fg: Color) {
        if x < self.w && y < self.h {
            let cell = &mut self.cells[y * self.w + x];
            cell.ch = ch;
            cell.fg = fg;
        }
    }

    pub fn block(&mut self, x: usize, y: usize, ch: char, fg: Color, bg: Color) {
        let cell = &mut self.cells[y * self.w + x];
        cell.ch = ch;
        cell.fg = fg;
        cell.bg = bg;
    }

    pub fn text(&mut self, x: usize, y: usize, len: usize, s: &str, color: Color) -> usize {
        if x >= self.w || y >= self.h || len == 0 {
            return x;
        }
        let len = len.min(self.w - x);
        let clipped = width(s) > len;
        let limit = x + len - usize::from(clipped);
        let mut col = x;
        let mut prev = x;
        for ch in s.chars().map(safe) {
            let n = ch.width().unwrap_or(1);
            if n == 0 {
                if col > x && !matches!(ch, '\u{200b}'..='\u{200d}' | '\u{fe0f}') {
                    let cell = &mut self.cells[y * self.w + prev];
                    cell.suffix =
                        Some(format!("{}{ch}", cell.suffix.as_deref().unwrap_or("")).into());
                }
                continue;
            }
            if col + n > limit {
                break;
            }
            self.put(col, y, ch, color);
            if n == 2 {
                self.put(col + 1, y, '\0', color);
            }
            prev = col;
            col += n;
        }
        if clipped {
            self.put(col, y, '…', color);
            col += 1;
        }
        col
    }

    pub fn title(&mut self, x: usize, y: usize, len: usize, s: &str, color: Color) -> usize {
        let end = self.text(x, y, len, s, color);
        for col in x..end {
            self.cells[y * self.w + col].bold = true;
        }
        end
    }

    pub fn right(&mut self, end: usize, y: usize, len: usize, s: &str, color: Color) -> usize {
        let x = end.saturating_sub(width(s).min(len));
        self.text(x, y, len, s, color);
        x
    }

    pub fn center(&mut self, x: usize, y: usize, len: usize, s: &str, color: Color, bold: bool) {
        let start = x + len.saturating_sub(width(s)) / 2;
        if bold {
            self.title(start, y, len, s, color);
        } else {
            self.text(start, y, len, s, color);
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn send(&self, words: &mut Vec<u32>) {
        fn rgb(Color(r, g, b): Color) -> u32 {
            u32::from_be_bytes([0, r, g, b])
        }

        words.clear();
        words.reserve(self.cells.len() * 3);
        let mut first_suffix = None;
        for (i, cell) in self.cells.iter().enumerate() {
            words.extend_from_slice(&[
                cell.ch as u32,
                rgb(cell.fg) | ((cell.bold as u32) << 24),
                rgb(cell.bg),
            ]);
            if cell.suffix.is_some() {
                first_suffix.get_or_insert(i);
            }
        }
        // Sparse combining marks follow the fixed-width cell triples in reading order.
        if let Some(start) = first_suffix {
            for (i, cell) in self.cells.iter().enumerate().skip(start) {
                if let Some(suffix) = &cell.suffix {
                    for ch in suffix.chars() {
                        words.extend_from_slice(&[i as u32, ch as u32]);
                    }
                }
            }
        }
        unsafe { crate::host::cells(words.as_ptr(), words.len() * 4) };
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn draw(&self, out: &mut Vec<u8>, last: &Self) -> io::Result<()> {
        let full = self.w != last.w || self.h != last.h;
        let mut next = None;
        let mut fg = None;
        let mut bg = None;
        let mut bold = None;
        for (i, cell) in self.cells.iter().enumerate() {
            if cell.ch == '\0' || (!full && cell == &last.cells[i]) {
                continue;
            }
            if next != Some(i) || i % self.w == 0 {
                write!(out, "\x1b[{};{}H", i / self.w + 1, i % self.w + 1)?;
            }
            if bg != Some(cell.bg) {
                let Color(r, g, b) = cell.bg;
                write!(out, "\x1b[48;2;{r};{g};{b}m")?;
                bg = Some(cell.bg);
            }
            if cell.ch != ' ' {
                if bold != Some(cell.bold) {
                    out.extend_from_slice(if cell.bold { b"\x1b[1m" } else { b"\x1b[22m" });
                    bold = Some(cell.bold);
                }
                if fg != Some(cell.fg) {
                    let Color(r, g, b) = cell.fg;
                    write!(out, "\x1b[38;2;{r};{g};{b}m")?;
                    fg = Some(cell.fg);
                }
            }
            write!(out, "{}", cell.ch)?;
            if let Some(s) = &cell.suffix {
                out.extend_from_slice(s.as_bytes());
            }
            next = Some(i + columns(cell.ch));
        }
        Ok(())
    }
}
