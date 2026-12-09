//! Highlighting budget for a big file. Ignored by default; run with
//! `cargo test --release -p duet-syntax --test perf -- --ignored perf --nocapture`.

use std::time::{Duration, Instant};

const LINES: usize = 100_000;

/// 100,000 lines of Rust, kept under `duet_syntax::MAX_BYTES` (bigger files aren't highlighted).
fn big_rust() -> String {
    let mut s = String::new();
    for i in 0..LINES / 5 {
        s.push_str(&format!("fn f{i}(a: u32) -> u32 {{\n    let b = a + {i};\n    // c\n    b * 2\n}}\n"));
    }
    s
}

#[test]
#[ignore]
fn perf_highlight_100k_lines() {
    let text = big_rust();
    assert!(text.len() <= duet_syntax::MAX_BYTES, "{} bytes", text.len());
    let t = Instant::now();
    let lines = duet_syntax::highlight("rs", &text).expect("rust highlights");
    let d = t.elapsed();
    println!("perf: highlight 100k lines of Rust ({} KB): {:.1} ms", text.len() / 1024, d.as_secs_f64() * 1000.0);
    assert_eq!(lines.len(), LINES + 1);
    assert!(lines[0].iter().any(|s| s.capture.starts_with("keyword")), "{:?}", lines[0]);
    assert!(d < Duration::from_secs(3), "highlight took {d:?}");
}
