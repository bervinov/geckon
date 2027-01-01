//! What the user sees while the transfer goes on.

use super::*;

/// We do not touch this much space on the Mac: if the disk runs out, working databases suffer too.
pub(super) const RESERVE: u64 = 3 << 30;

/// A line about what is being moved now.
pub(super) struct Progress<'a> {
    home: &'a Home,
    title: String,
    pub(super) total: u64,
    done: u64,
    began: Instant,
    shown: Instant,
    terminal: bool,
    pub(super) result: String,
}

impl<'a> Progress<'a> {
    pub(super) fn new(home: &'a Home, title: String) -> Self {
        let (began, terminal) = (Instant::now(), io::stdout().is_terminal());
        let line = Progress { home, title, total: 0, done: 0, began, shown: began, terminal, result: String::new() };
        line.note("");
        line
    }

    pub(super) fn add(&mut self, size: usize) -> Result {
        self.done += size as u64;
        if self.shown.elapsed() < Duration::from_millis(200) {
            return Ok(());
        }
        self.shown = Instant::now();
        if free_space(self.home)? < RESERVE {
            return Err(format!("less than {} left on this Mac, stopping", human(RESERVE)).into());
        }
        let done = human(self.done);
        let done = if self.total > self.done { format!("{done} of {}", human(self.total)) } else { done };
        let speed = human((self.done as f64 / self.began.elapsed().as_secs_f64()) as u64);
        self.note(&format!("{done}, {speed}/s"));
        Ok(())
    }

    pub(super) fn note(&self, note: &str) {
        if self.terminal {
            // A long list of names would wrap to a second line, and that one could not be erased.
            let title: String = self.title.chars().take(48).collect();
            let more = if title.len() < self.title.len() { "…" } else { "" };
            let mut output = io::stdout();
            let _ = write!(output, "\r\x1b[K{title}{more}  {note}").and_then(|()| output.flush());
        }
    }

    pub(super) fn clear(&self) {
        if self.terminal {
            let _ = write!(io::stdout(), "\r\x1b[K");
        }
    }

    pub(super) fn finish(self, result: Result) -> bool {
        self.clear();
        let title = &self.title;
        if let Err(error) = result.map_err(in_words) {
            say!("{title}  NOT COPIED: {error}");
            return false;
        }
        let (size, time) = (human(self.done), self.began.elapsed().as_secs_f32());
        let more = if self.result.is_empty() { "" } else { ", " };
        say!("{title}  {size} in {time:.1} s{more}{}", self.result);
        true
    }
}

/// How much space is left on the Mac: the disk of the VM takes it as it is written.
pub(super) fn free_space(home: &Home) -> Result<u64> {
    let folder = CString::new(home.0.as_os_str().as_bytes())?;
    // SAFETY: a structure of numbers, zeros are fine for it.
    let mut mac: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: the path ends with a zero, macOS writes into `mac`.
    if unsafe { libc::statfs(folder.as_ptr(), &mut mac) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(mac.f_bavail * u64::from(mac.f_bsize))
}

pub(super) fn human(size: u64) -> String {
    match size as f64 {
        size if size >= 1e9 => format!("{:.1} GB", size / 1e9),
        size if size >= 1e6 => format!("{:.0} MB", size / 1e6),
        size => format!("{:.0} KB", (size / 1e3).ceil()),
    }
}

/// "1 image", "2 images".
pub(super) fn plural(count: usize, one: &str) -> String {
    format!("{count} {one}{}", if count == 1 { "" } else { "s" })
}

/// A path to paste into a terminal.
pub(super) fn quote(path: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "/._-+@".contains(c);
    if path.chars().all(plain) { path.into() } else { format!("'{}'", path.replace('\'', r"'\''")) }
}
