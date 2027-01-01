//! `geckon use --path`, the button of the window: the same as geckon use, and Terminal is sure to find the commands. For that
//! ~/.zshrc may get one line. Without --path geckon only says which line is missing.

use std::{
    env,
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use crate::{Result, client, home::Home};

/// The shell of the user. macOS gives everybody zsh.
fn shell() -> OsString {
    env::var_os("SHELL").unwrap_or("/bin/zsh".into())
}

/// PATH, DOCKER_HOST and DOCKER_CONTEXT of a new Terminal window. An app knows none of them, so we ask the shell. Its settings
/// may print something too, hence the zeros around the answers. And they may wait for something forever, we do not.
fn window() -> Option<Vec<Vec<u8>>> {
    let mut shell = Command::new(shell());
    shell.args(["-ilc", r#"printf '\0%s\0%s\0%s\0' "$PATH" "$DOCKER_HOST" "$DOCKER_CONTEXT""#]);
    let mut shell = shell.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let output = BufReader::new(shell.stdout.take()?);
    let (tell, told) = mpsc::channel();
    thread::spawn(move || tell.send(output.split(0).skip(1).take(3).collect::<io::Result<Vec<_>>>()));
    let answer = told.recv_timeout(Duration::from_secs(10));
    let _ = shell.kill();
    let _ = shell.wait();
    answer.ok()?.ok()
}

/// From now on geckon looks for commands where Terminal does.
pub fn follow() {
    for (name, value) in ["PATH", "DOCKER_HOST", "DOCKER_CONTEXT"].into_iter().zip(window().unwrap_or_default()) {
        if !value.is_empty() {
            // SAFETY: the only other thread has just told us this, and it reads no variables.
            unsafe { env::set_var(name, OsString::from_vec(value)) };
        }
    }
}

fn settings() -> Result<PathBuf> {
    Ok(env::home_dir().ok_or("no home folder")?.join(".zshrc"))
}

fn line(folder: &Path) -> String {
    format!("export PATH=\"{}:$PATH\" # geckon\n", folder.display())
}

/// Shows Terminal the folder of our commands, if it does not see them. `set` are the variables that lead docker away from us.
pub fn show(home: &Home, set: &[&str]) -> Result {
    if let Some(folder) = client::unseen(home).filter(|folder| !add(home, folder)) {
        let folder = folder.display();
        return Err(format!(
            "docker works now, but Terminal does not find it. Add this folder to PATH in the settings of your shell: {folder}"
        )
        .into());
    }
    set.first().map_or(Ok(()), |name| {
        Err(format!("docker works with geckon now, but Terminal has its own {name}, and docker follows it. Remove it from the settings of your shell").into())
    })
}

/// Did it help?
fn add(home: &Home, folder: &Path) -> bool {
    let (true, Ok(file)) = (shell().to_string_lossy().ends_with("/zsh"), settings()) else { return false };
    let whole = fs::read(&file).unwrap_or_default().last().is_none_or(|&last| last == b'\n');
    let line = if whole { "" } else { "\n" }.to_string() + &line(folder);
    let add = || OpenOptions::new().create(true).append(true).open(&file)?.write_all(line.as_bytes());
    if add().is_err() {
        return false;
    }
    follow();
    let seen = client::unseen(home).is_none();
    if seen {
        println!("Open a new Terminal window, docker is there. {} has one more line for it", file.display());
    } else {
        let _ = forget();
    }
    seen
}

/// Takes our line out of the settings again.
pub fn forget() -> Result {
    let (Ok(file), Some(folder)) = (fs::canonicalize(settings()?), client::beside()) else { return Ok(()) };
    let (text, line) = (fs::read(&file)?, line(&folder));
    let left: Vec<&[u8]> = text.split_inclusive(|&byte| byte == b'\n').filter(|other| *other != line.as_bytes()).collect();
    let left = left.concat();
    if left.len() < text.len() {
        // Into a file next to it and then in one step: these are the settings of the user.
        let fresh = file.with_extension("geckon");
        fs::write(&fresh, left)?;
        fs::set_permissions(&fresh, fs::metadata(&file)?.permissions())?;
        fs::rename(&fresh, &file)?;
    }
    Ok(())
}
