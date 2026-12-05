use super::*;

#[cfg(feature = "extras")]
fn emitted(seq: &[u8]) -> Option<InputEvent> {
    let mut parser = VtParser::new(128);
    parser.feed(seq, Instant::now());
    let event = parser.next_event();
    assert_eq!(parser.next_event(), None);
    event
}

#[cfg(feature = "extras")]
fn mouse(kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers) -> Option<InputEvent> {
    Some(InputEvent::Mouse(MouseEvent { kind, column, row, modifiers }))
}

#[cfg(feature = "extras")]
#[test]
fn x10_mouse_decodes_and_legacy_rxvt_1015_is_dropped() {
    let none = KeyModifiers::NONE;
    // X10 byte coordinates are supported.
    assert_eq!(emitted(b"\x1b[M #!"), mouse(MouseEventKind::Down(MouseButton::Left), 2, 0, none));
    assert_eq!(emitted(b"\x1b[M`\xff\xff"), mouse(MouseEventKind::ScrollUp, 222, 222, none));
    // Legacy RXVT 1015 sequences are no longer decoded.
    assert_eq!(emitted(b"\x1b[32;300;2M"), None);
    assert_eq!(emitted(b"\x1b[35;1;1M"), None);
}

#[test]
fn malformed_utf8_prefix_retries_interrupting_byte_once() {
    let input: &[u8] =
        &[0xC3, b'a', 0xE2, 0x82, 0x1b, b'[', b'A', 0xF5, 0xC1, b'z', 0x1b, 0xC3, b'b', 0xC3, 0xE2, 0x82, 0xAC];
    let mut parser = VtParser::new(128);
    for chunk in input.chunks(2) {
        parser.feed(chunk, Instant::now());
    }
    let events: Vec<_> = std::iter::from_fn(|| parser.next_event()).collect();
    let key = |code| InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE));
    assert_eq!(
        events,
        [
            key(KeyCode::Char('a')),
            key(KeyCode::Up),
            key(KeyCode::Char('z')),
            key(KeyCode::Char('b')),
            key(KeyCode::Char('\u{20ac}')),
        ]
    );
}
