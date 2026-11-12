//! Text helpers for the dedicated server's 8-bit world.

/// Windows-1252 characters for bytes `0x80..=0x9F`. Bytes the code page leaves undefined map to the C1
/// control character of the same value (as the WHATWG encoding standard does), so decoding never fails.
const CP1252_80_TO_9F: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

/// Decodes Windows-1252 text: game files, player names read from the server's memory, ServerManager's
/// `config.txt`.
pub fn decode_cp1252(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| match b {
            0x80..=0x9F => CP1252_80_TO_9F[usize::from(b - 0x80)],
            _ => char::from(b),
        })
        .collect()
}

/// Encodes text as Windows-1252; characters the code page has no byte for become `?`. The inverse of
/// [`decode_cp1252`] for everything that decoding produces.
pub fn encode_cp1252(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| match u32::from(c) {
            code @ (0..=0x7F | 0xA0..=0xFF) => u8::try_from(code).unwrap_or(b'?'),
            _ => CP1252_80_TO_9F
                .iter()
                .position(|&special| special == c)
                .and_then(|index| u8::try_from(0x80 + index).ok())
                .unwrap_or(b'?'),
        })
        .collect()
}

/// Printable ASCII (space to `~`): the only characters hd2sm types into the server console until
/// spike S6 shows what else survives `WM_CHAR`.
pub fn is_console_char(c: char) -> bool {
    matches!(c, ' '..='~')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_ascii_latin1_and_cp1252_specials() {
        assert_eq!(decode_cp1252(b"Alps3"), "Alps3");
        assert_eq!(
            decode_cp1252(&[0x8A, b'v', b'e', b'j', b'k']),
            "\u{0160}vejk"
        );
        assert_eq!(decode_cp1252(&[0x80, 0xE9]), "\u{20AC}\u{00E9}");
        assert_eq!(decode_cp1252(&[0x81]), "\u{0081}");
    }

    #[test]
    fn encoding_round_trips_every_byte() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(encode_cp1252(&decode_cp1252(&all)), all);
        assert_eq!(encode_cp1252("\u{0160}vejk \u{20AC}5"), b"\x8Avejk \x805");
        assert_eq!(encode_cp1252("\u{4E2D}\u{1F600}"), b"??");
    }

    #[test]
    fn console_chars_are_printable_ascii() {
        assert!(is_console_char(' '));
        assert!(is_console_char('~'));
        assert!(!is_console_char('\t'));
        assert!(!is_console_char('\u{00E9}'));
        assert!(!is_console_char('\u{7F}'));
    }
}
