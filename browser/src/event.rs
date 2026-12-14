use bitflags::bitflags;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeyCode {
    Char(char),
    Up,
    Down,
    Left,
    Right,
    Esc,
    Enter,
    Backspace,
    Tab,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    Insert,
    F(u8),
    BackTab,
}

impl KeyCode {
    pub fn from_code(code: u32) -> Option<Self> {
        use KeyCode::*;
        if let Some(ch) = char::from_u32(code) {
            return Some(Char(ch));
        }
        [
            Up,
            Down,
            Left,
            Right,
            Esc,
            Enter,
            Backspace,
            Tab,
            Home,
            End,
            PageUp,
            PageDown,
            Delete,
            Insert,
            F(1),
            BackTab,
        ]
        .get(code.checked_sub(0x110000)? as usize)
        .copied()
    }
}

bitflags! {
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub struct KeyModifiers: u8 {
        const NONE = 0;
        const SHIFT = 1;
        const CONTROL = 2;
        const ALT = 4;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeyEventKind {
    Press,
    Repeat,
}

#[derive(Clone, Copy)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
    pub kind: KeyEventKind,
}

impl KeyEvent {
    pub fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self {
            code,
            modifiers,
            kind: KeyEventKind::Press,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MouseEventKind {
    Moved,
    Down(MouseButton),
    Up(MouseButton),
    Drag(MouseButton),
    ScrollUp,
    ScrollDown,
}

#[derive(Clone, Copy)]
pub struct MouseEvent {
    pub kind: MouseEventKind,
    pub column: u16,
    pub row: u16,
}

impl MouseEvent {
    pub fn from_code(code: usize, column: u16, row: u16) -> Option<Self> {
        use MouseButton::*;
        use MouseEventKind::*;
        let kind = *[
            Moved,
            Down(Left),
            Down(Right),
            Drag(Left),
            Up(Left),
            ScrollUp,
            ScrollDown,
        ]
        .get(code)?;
        Some(Self { kind, column, row })
    }
}
