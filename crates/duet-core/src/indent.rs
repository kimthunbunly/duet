//! A file's indentation: tabs or spaces, and how many spaces make a level. Ported from copane's
//! `indentUnit` (editor/decorations.ts) and `indentString` (editor/lineOps.ts).

/// How many lines from the top are looked at.
const SCAN_LINES: usize = 2000;

/// One level of indentation for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndentUnit {
    /// The file's lines are tab-indented.
    pub tabs: bool,
    /// Spaces per level (2–8, default 2); also the indent-guide spacing, even in a tab file.
    pub width: usize,
}

impl Default for IndentUnit {
    fn default() -> Self {
        Self { tabs: false, width: 2 }
    }
}

impl IndentUnit {
    /// Detect from a file's text (lines split on `\n`).
    pub fn detect(text: &str) -> Self {
        let lines: Vec<&str> = text.split('\n').collect();
        Self::from_lines(&lines)
    }

    pub fn from_lines<S: AsRef<str>>(lines: &[S]) -> Self {
        Self { tabs: uses_tabs(lines), width: space_width(lines) }
    }

    /// One level: a tab, or `width` spaces.
    pub fn text(&self) -> String {
        if self.tabs { "\t".to_string() } else { " ".repeat(self.width) }
    }
}

/// copane `indentUnit`: the smallest non-zero leading-whitespace count among lines that start
/// with a space, when it is 2–8; else 2.
pub fn space_width<S: AsRef<str>>(lines: &[S]) -> usize {
    let mut unit = 0;
    for l in lines.iter().take(SCAN_LINES) {
        let l = l.as_ref();
        let n = l.chars().count() - l.trim_start().chars().count();
        if n > 0 && l.starts_with(' ') && (unit == 0 || n < unit) {
            unit = n;
        }
    }
    if (2..=8).contains(&unit) { unit } else { 2 }
}

/// copane `indentString`'s choice: tabs when more lines start with a tab than with a space
/// (a space-led line counts only when it isn't blank).
pub fn uses_tabs<S: AsRef<str>>(lines: &[S]) -> bool {
    let (mut tabs, mut spaces) = (0, 0);
    for l in lines.iter().take(SCAN_LINES) {
        let l = l.as_ref();
        if l.starts_with('\t') {
            tabs += 1;
        } else if l.starts_with(' ') && !l.trim().is_empty() {
            spaces += 1;
        }
    }
    tabs > spaces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indent_unit_from_spaces() {
        let lines = ["a {", "  b {", "    c", "", "    d", "  }", "}"];
        assert_eq!(space_width(&lines), 2);
        assert_eq!(space_width(&["x", "    y"]), 4);
        assert_eq!(IndentUnit::detect("x\n    y").text(), "    ");
    }

    #[test]
    fn indent_unit_out_of_range_defaults_to_2() {
        assert_eq!(space_width(&["x", " y"]), 2);
        assert_eq!(space_width(&["x", &" ".repeat(9)]), 2);
        assert_eq!(space_width::<&str>(&[]), 2);
        // Tab-led lines don't set the width.
        assert_eq!(space_width(&["\t\t\tx", "   y"]), 3);
    }

    #[test]
    fn indent_string_follows_the_file() {
        assert_eq!(IndentUnit::from_lines(&["\tx", "\ty", "  z"]).text(), "\t");
        assert!(uses_tabs(&["\tx", "\ty", "  z"]));
        assert_eq!(IndentUnit::from_lines(&["    x"]).text(), "    ");
        // A tie, and blank space-led lines, go to spaces / don't count.
        assert!(!uses_tabs(&["\tx", "  y"]));
        assert!(uses_tabs(&["\tx", "   ", "  "]));
        assert_eq!(IndentUnit::default().text(), "  ");
    }
}
