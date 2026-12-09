//! The editor works in char columns (ropey); LSP in UTF-16 code units within the line.
//! Every helper takes one line of text (without its line break) and clamps to its end.

/// UTF-16 column → char column. A column inside a surrogate pair rounds up to the next char.
pub fn utf16_to_char(line: &str, utf16: u32) -> usize {
    let mut units = 0u32;
    for (i, c) in line.chars().enumerate() {
        if units >= utf16 {
            return i;
        }
        units += c.len_utf16() as u32;
    }
    line.chars().count()
}

/// Char column → UTF-16 column.
pub fn char_to_utf16(line: &str, col: usize) -> u32 {
    line.chars().take(col).map(|c| c.len_utf16() as u32).sum()
}

/// UTF-16 column → byte offset in the line (always on a char boundary).
pub fn utf16_to_byte(line: &str, utf16: u32) -> usize {
    let mut units = 0u32;
    for (i, c) in line.char_indices() {
        if units >= utf16 {
            return i;
        }
        units += c.len_utf16() as u32;
    }
    line.len()
}

/// Byte offset in the line → UTF-16 column (a byte inside a char counts that char's start).
pub fn byte_to_utf16(line: &str, byte: usize) -> u32 {
    let mut units = 0u32;
    for (i, c) in line.char_indices() {
        if i >= byte {
            break;
        }
        if i + c.len_utf8() > byte {
            break;
        }
        units += c.len_utf16() as u32;
    }
    units
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// The identifier-ish word ending at char column `col` (completion filtering and replacement):
/// its start column and text.
pub fn word_before(line: &str, col: usize) -> (usize, String) {
    let chars: Vec<char> = line.chars().collect();
    let end = col.min(chars.len());
    let mut start = end;
    while start > 0 && is_word(chars[start - 1]) {
        start -= 1;
    }
    (start, chars[start..end].iter().collect())
}

/// The whole word around char column `col` (rename, references title): its start column and text.
pub fn word_at(line: &str, col: usize) -> (usize, String) {
    let chars: Vec<char> = line.chars().collect();
    let at = col.min(chars.len());
    let (mut start, mut end) = (at, at);
    while start > 0 && is_word(chars[start - 1]) {
        start -= 1;
    }
    while end < chars.len() && is_word(chars[end]) {
        end += 1;
    }
    (start, chars[start..end].iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = "a😀é b"; // 😀 is 2 UTF-16 units, 4 bytes; é is 1 unit, 2 bytes

    #[test]
    fn utf16_and_chars() {
        assert_eq!(char_to_utf16(LINE, 0), 0);
        assert_eq!(char_to_utf16(LINE, 1), 1);
        assert_eq!(char_to_utf16(LINE, 2), 3);
        assert_eq!(char_to_utf16(LINE, 3), 4);
        assert_eq!(char_to_utf16(LINE, 99), 6);
        assert_eq!(utf16_to_char(LINE, 3), 2);
        assert_eq!(utf16_to_char(LINE, 4), 3);
        assert_eq!(
            utf16_to_char(LINE, 2),
            2,
            "inside the surrogate pair rounds up"
        );
        assert_eq!(utf16_to_char(LINE, 99), 5);
        for col in 0..=5 {
            assert_eq!(utf16_to_char(LINE, char_to_utf16(LINE, col)), col);
        }
    }

    #[test]
    fn utf16_and_bytes() {
        assert_eq!(utf16_to_byte(LINE, 1), 1);
        assert_eq!(utf16_to_byte(LINE, 3), 5);
        assert_eq!(utf16_to_byte(LINE, 4), 7);
        assert_eq!(utf16_to_byte(LINE, 99), LINE.len());
        assert_eq!(byte_to_utf16(LINE, 5), 3);
        assert_eq!(byte_to_utf16(LINE, 7), 4);
        assert_eq!(byte_to_utf16(LINE, 6), 3, "inside é");
        assert_eq!(byte_to_utf16("", 3), 0);
    }

    #[test]
    fn words() {
        assert_eq!(word_before("let foo_bar", 11), (4, "foo_bar".into()));
        assert_eq!(word_before("x.$el", 5), (2, "$el".into()));
        assert_eq!(word_before("a(", 2), (2, String::new()));
        assert_eq!(word_at("call(fooBar)", 7), (5, "fooBar".into()));
        assert_eq!(word_at("ab cd", 2), (0, "ab".into()));
    }
}
