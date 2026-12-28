//! Backend-independent input events.

/// A logical key press.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Enter,
    Escape,
    /// A printable character, if a widget wants to implement type-ahead.
    Character(char),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PointerButton {
    Left,
    Right,
}

/// An input event delivered to a widget.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UiEvent {
    Key(Key),
    PointerMove {
        x: i32,
        y: i32,
    },
    PointerButton {
        button: PointerButton,
        pressed: bool,
        x: i32,
        y: i32,
    },
    PointerLeave,
}
