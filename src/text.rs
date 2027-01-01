//! What geckon says about itself while it works.

use std::io::Write;

/// Words from outside for the log or a terminal: only one line of them and not a long one.
pub fn tame(text: &str) -> String {
    text.chars().filter(|letter| !letter.is_control()).take(500).collect()
}

/// A line for the log. println! would bring the thread down if the Mac's disk had run out of space.
pub fn note(text: &str) {
    let _ = writeln!(std::io::stdout(), "geckon: {text}");
}
