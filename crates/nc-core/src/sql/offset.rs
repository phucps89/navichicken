//! Conversion between UTF-16 code-unit offsets (what CodeMirror / JavaScript
//! send over IPC) and UTF-8 byte offsets (what Rust string slicing uses).

/// Byte offset in `s` of the UTF-16 offset `utf16`.
///
/// An offset past the end clamps to `s.len()`. An offset that falls between
/// the two halves of a surrogate pair (a character outside the BMP, such as an
/// emoji) rounds down to the start of that character, so the result is always
/// a char boundary of `s`.
pub fn utf16_to_byte(s: &str, utf16: u32) -> usize {
    let target = utf16 as usize;
    let mut units = 0;
    for (byte, ch) in s.char_indices() {
        let next = units + ch.len_utf16();
        if next > target {
            return byte;
        }
        units = next;
    }
    s.len()
}

/// UTF-16 offset of the byte offset `byte` in `s`.
///
/// A byte offset past the end clamps to `s.len()`; one inside a multi-byte
/// character rounds down to the start of that character.
pub fn byte_to_utf16(s: &str, byte: usize) -> u32 {
    let mut end = byte.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    let units: usize = s[..end].chars().map(char::len_utf16).sum();
    u32::try_from(units).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn ascii_offsets_are_identical() {
        let s = "SELECT 1;";
        for i in 0..=s.len() {
            assert_eq!(utf16_to_byte(s, i as u32), i);
            assert_eq!(byte_to_utf16(s, i), i as u32);
        }
    }

    #[test]
    fn vietnamese_two_and_three_byte_chars() {
        // 'ấ' is U+1EA5: 3 bytes, 1 UTF-16 unit. 'đ' is U+0111: 2 bytes, 1 unit.
        let s = "vấn đơn";
        let byte_of_space = s.find(' ').unwrap();
        assert_eq!(byte_of_space, 5);
        assert_eq!(byte_to_utf16(s, byte_of_space), 3);
        assert_eq!(utf16_to_byte(s, 3), byte_of_space);
        assert_eq!(byte_to_utf16(s, s.len()), 7);
        assert_eq!(utf16_to_byte(s, 7), s.len());
    }

    #[test]
    fn emoji_is_a_surrogate_pair() {
        // '🐔' is U+1F414: 4 bytes, 2 UTF-16 units.
        let s = "a🐔b";
        assert_eq!(byte_to_utf16(s, 1), 1);
        assert_eq!(byte_to_utf16(s, 5), 3);
        assert_eq!(utf16_to_byte(s, 1), 1);
        assert_eq!(utf16_to_byte(s, 3), 5);
        // Between the two surrogates: round down to the emoji's start.
        assert_eq!(utf16_to_byte(s, 2), 1);
        // Inside the emoji's UTF-8 bytes: round down too.
        assert_eq!(byte_to_utf16(s, 3), 1);
    }

    #[test]
    fn out_of_range_offsets_clamp_to_end() {
        let s = "đơn🐔";
        assert_eq!(utf16_to_byte(s, 1_000), s.len());
        assert_eq!(byte_to_utf16(s, 1_000), 5);
        assert_eq!(utf16_to_byte("", 5), 0);
        assert_eq!(byte_to_utf16("", 5), 0);
    }

    proptest! {
        #[test]
        fn proptest_offsets_roundtrip_on_char_boundaries(s in any::<String>()) {
            for (byte, _) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
                let u = byte_to_utf16(&s, byte);
                prop_assert_eq!(u as usize, s[..byte].encode_utf16().count());
                prop_assert_eq!(utf16_to_byte(&s, u), byte);
            }
        }

        #[test]
        fn proptest_utf16_to_byte_is_always_a_char_boundary(s in any::<String>(), u in 0u32..200) {
            let b = utf16_to_byte(&s, u);
            prop_assert!(b <= s.len());
            prop_assert!(s.is_char_boundary(b));
        }
    }
}
