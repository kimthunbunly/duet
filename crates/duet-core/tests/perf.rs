//! Timing budgets for big files. Ignored by default; run with
//! `cargo test --release -p duet-core --test perf -- --ignored perf --nocapture`.
//! Budgets are generous (CI machines are slow); a failure means something went quadratic.

use duet_core::search::find_all;
use duet_core::text::{EditKind, TextBuffer};
use std::time::{Duration, Instant};

const LINES: usize = 100_000;

/// A 100,000-line source-like file (about 4 MB), with "needle" on every 100th line.
fn big_file() -> String {
    let mut s = String::with_capacity(LINES * 40);
    for i in 0..LINES {
        if i % 100 == 0 {
            s.push_str(&format!("    // needle {i}: find me\n"));
        } else {
            s.push_str(&format!("    let value_{i} = compute(value_{}, {i});\n", i.saturating_sub(1)));
        }
    }
    s
}

/// A small deterministic generator (xorshift), so runs are comparable.
struct Rng(u64);
impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

fn time<T>(what: &str, f: impl FnOnce() -> T) -> (T, Duration) {
    let t = Instant::now();
    let out = f();
    let d = t.elapsed();
    println!("perf: {what}: {:.2} ms", d.as_secs_f64() * 1000.0);
    (out, d)
}

#[test]
#[ignore]
fn perf_open_100k_lines() {
    let text = big_file();
    let (buf, d) = time("open 100k lines into TextBuffer", || TextBuffer::new(&text));
    assert_eq!(buf.len_lines(), LINES + 1);
    assert!(d < Duration::from_millis(300), "open took {d:?}");
}

#[test]
#[ignore]
fn perf_1000_inserts_with_undo() {
    let text = big_file();
    let mut buf = TextBuffer::new(&text);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (_, d) = time("1000 single-char inserts at random lines", || {
        for _ in 0..1000 {
            let line = rng.next(LINES);
            let pos = buf.line_col_to_pos(line, 4);
            buf.set_caret(pos);
            buf.edit_selections(EditKind::Insert, |_, _| "x".to_string());
        }
    });
    let avg = d / 1000;
    println!("perf:   average insert: {:.1} µs", avg.as_secs_f64() * 1e6);
    assert!(avg < Duration::from_millis(1), "average insert {avg:?}");
    assert_eq!(buf.len_chars(), text.chars().count() + 1000);

    // Typing runs merge into few undo steps; undoing them all restores the file.
    let (steps, d) = time("undo all inserts", || {
        let mut n = 0;
        while buf.undo() {
            n += 1;
        }
        n
    });
    println!("perf:   {steps} undo steps for 1000 inserts");
    assert!((1..=1000).contains(&steps));
    assert!(d < Duration::from_millis(200), "undo took {d:?}");
    assert!(buf.text() == text, "undo did not restore the text");
}

#[test]
#[ignore]
fn perf_search_100k_lines() {
    let text = big_file();
    let buf = TextBuffer::new(&text);
    let (full, d_text) = time("buffer text for search", || buf.text());
    let (matches, d) = time("find_all \"needle\" in 100k lines", || find_all(&full, "needle", false, usize::MAX));
    assert_eq!(matches.len(), LINES / 100);
    assert!(d < Duration::from_millis(200), "search took {d:?}");
    assert!(d_text < Duration::from_millis(100), "text() took {d_text:?}");
    let (few, d) = time("find_all \"Value\" (case-sensitive, whole word, no match)", || find_all(&full, "Value", true, usize::MAX));
    assert!(few.is_empty());
    assert!(d < Duration::from_millis(200), "search took {d:?}");
}
