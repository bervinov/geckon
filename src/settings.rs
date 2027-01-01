//! Settings: lines name=value in ~/.geckon/config or variables GECKON_NAME. docs/settings.md tells what each of them is.
//!
//! geckon skips a line that it does not understand. So geckon start and geckon status tell about such lines: otherwise a
//! user who got one letter wrong would think that the setting works.

use std::{fs, path::Path};

use crate::home::Home;

/// All names. A new setting has to be written here too, a check will remind you.
#[cfg(target_os = "macos")]
const NAMES: [&str; 18] = [
    "certificates", "cpus", "crun", "disk_gb", "https_port", "intel", "lan", "lazy_memory", "memory_mb", "names_port", "proxy",
    "quick_edits", "quick_neighbors", "quick_ps", "quick_stats", "quiet_redis", "sleep_after", "update",
];

/// The same for a server (src/server.rs).
#[cfg(target_os = "linux")]
const NAMES: [&str; 7] = ["https_authority", "https_email", "https_port", "https_redirect", "https_terms", "names_port", "sleep_after"];

/// A setting from the variable GECKON_NAME or a line name=value in the config file, a comment goes after #.
pub fn read(home: &Path, name: &str) -> Option<String> {
    std::env::var(format!("GECKON_{}", name.to_uppercase())).ok().or_else(|| {
        let config = fs::read_to_string(home.join("config")).ok()?;
        let mut pairs = config.lines().filter_map(|line| line.split('#').next()?.split_once('='));
        pairs.find(|(key, _)| key.trim() == name).map(|(_, value)| value.trim().to_string())
    })
}

/// Lines of the config file that change nothing, and what is wrong with them.
pub fn ignored(home: &Home) -> Vec<String> {
    let file = home.0.join("config");
    let config = fs::read_to_string(&file).unwrap_or_default();
    let (file, mut seen) = (file.display(), Vec::new());
    let wrong = |line: &str| {
        let line = line.split('#').next().unwrap_or_default().trim();
        let Some((name, _)) = line.split_once('=') else {
            return (!line.is_empty()).then(|| format!("{file}: the line \"{line}\" is ignored, it should look like name=value"));
        };
        let name = name.trim().to_string();
        if !NAMES.contains(&name.as_str()) {
            return Some(match similar(&name) {
                Some(right) => {
                    format!("{file}: there is no setting {name}, did you mean {right}?")
                }
                None => format!("{file}: there is no setting {name}"),
            });
        }
        if seen.contains(&name) {
            return Some(format!("{file}: {name} is there twice, only the first line counts"));
        }
        seen.push(name);
        None
    };
    config.lines().filter_map(wrong).collect()
}

/// A real name that looks like this one: no more than half of the letters differ.
fn similar(name: &str) -> Option<&'static str> {
    let name = name.to_lowercase().replace('-', "_");
    let (changes, right) = NAMES.map(|right| (changes(&name, right), right)).into_iter().min()?;
    (changes * 2 <= name.len().max(right.len()) + 1).then_some(right)
}

/// How many letters to insert, remove or replace to turn one word into the other (the Levenshtein distance).
fn changes(one: &str, other: &str) -> usize {
    let mut row: Vec<usize> = (0..=other.len()).collect();
    for (above, a) in one.bytes().enumerate() {
        let mut corner = std::mem::replace(&mut row[0], above + 1);
        for (left, b) in other.bytes().enumerate() {
            let best = (corner + usize::from(a != b)).min(row[left] + 1).min(row[left + 1] + 1);
            corner = std::mem::replace(&mut row[left + 1], best);
        }
    }
    row[other.len()]
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_changes_nothing_is_named() {
        let home = Home(std::env::temp_dir().join(format!("geckon-settings-{}", std::process::id())));
        home.create().unwrap();
        let ignored = |config: &str| {
            fs::write(home.0.join("config"), config).unwrap();
            ignored(&home)
        };
        assert!(ignored("# my settings\n\nsleep_after=1800 # half an hour\n  cpus = 4\nlan=on\n").is_empty());
        for (config, hint) in [
            ("slep_after=1800", "sleep_after"),
            ("Sleep-After=1800", "sleep_after"),
            ("memory=8192", "memory_mb"),
            ("memory_gb=8", "memory_mb"),
            ("cpu=4", "cpus"),
            ("disk=100", "disk_gb"),
            ("cpus 4", "cpus 4"),
            ("cpus=2\ncpus=4", "cpus"),
        ] {
            let found = ignored(config);
            assert!(found.len() == 1 && found[0].contains(hint) && found[0].contains("/config: "), "{config}: {found:?}");
        }
        assert!(ignored("kubernetes=on").iter().all(|text| NAMES.iter().all(|name| !text.contains(name))), "nothing similar");
        fs::remove_dir_all(&home.0).unwrap();
        assert!(super::ignored(&home).is_empty(), "without a file");
    }

    /// All names that the program reads are in the list, and there are no extra ones.
    #[test]
    fn the_list_is_complete() {
        let (mut folders, mut read) = (vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")], Vec::new());
        while let Some(folder) = folders.pop() {
            for path in fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path()) {
                if path.file_stem().is_some_and(|name| name == "server") {
                    continue; // it has a list of its own
                } else if path.is_dir() {
                    folders.push(path);
                } else {
                    let code = fs::read_to_string(path).unwrap();
                    read.extend(code.split(".setting(\"").skip(1).filter_map(|rest| Some(rest.split_once('"')?.0.to_string())));
                }
            }
        }
        read.sort();
        read.dedup();
        assert_eq!(read, NAMES);
    }
}
