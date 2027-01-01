//! geckon debug: a shell with tools in any container, even if it has none of its own. All the work is done
//! in Linux, see guest/modules/geckon-debug.c, and here is the terminal: keys go there, output comes back.

use std::{
    io::{BufReader, IsTerminal, Read, Write, stderr, stdin, stdout},
    mem::zeroed,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use crate::{
    Result,
    helper::Helper,
    home::Home,
    http::{self, Socket},
    import::frame,
    threads::lock,
};

// Frames are the same both ways, they begin like the output of docker attach.
const INPUT: u8 = 0;
const OUTPUT: u8 = 1;
const ERRORS: u8 = 2;
const RESULT: u8 = 3;
const WINDOW: u8 = 4;
const END: u8 = 5;

/// Returns the code that the command ended with.
pub fn run(home: &Home, name: &str, command: &[&str]) -> Result<i32> {
    let missing = || format!("no container {name}, the running ones: docker ps");
    if !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte)) {
        return Err(missing().into());
    }
    let about = http::json(&home.docker(), &format!("/containers/{name}/json"))
        .map_err(|error| if error.to_string().contains(" 404 ") { missing().into() } else { error })?;
    if about["State"]["Running"] != true {
        return Err(format!("container {name} is not running, start it: docker start {name}").into());
    }
    let id = about["Id"].as_str().unwrap_or_default();
    // Wakes the project if it is asleep. While this connection is open, it does not fall asleep.
    let _awake = http::wait(&home.docker(), "POST", &format!("/geckon/debug/{id}"), "", Duration::from_secs(60))?;
    let linux = Helper::new(home).open(&format!("debug {id}\n"), Duration::from_secs(10))?;
    let mut linux = linux.ok_or("this needs a restart: geckon stop, then geckon start")?;

    let terminal = stdin().is_terminal() && stdout().is_terminal();
    let title = about["Name"].as_str().unwrap_or(name).trim_start_matches('/');
    if terminal && command.is_empty() {
        eprintln!(
            "{title}: a shell with tools, the container itself does not change. curl, vim, strace, htop and others come when first called, any package of Alpine: add NAME. To leave: exit"
        );
    }
    let own = |key: &str| about["Config"][key].as_array().into_iter().flatten().filter_map(|value| value.as_str());
    let mut variables: Vec<&str> = own("Env").collect();
    let term = format!("TERM={}", std::env::var("TERM").unwrap_or_else(|_| "xterm".into()));
    variables.push(&term);
    let [rows, columns] = window();
    let head = [
        u16::from(terminal).to_string(),
        rows.to_string(),
        columns.to_string(),
        title.into(),
        about["Config"]["WorkingDir"].as_str().unwrap_or_default().into(),
    ];
    let mut order = head.join("\0") + "\0";
    for list in [&variables[..], command] {
        order += &format!("{}\0", list.len());
        list.iter().for_each(|text| order += &format!("{text}\0"));
    }
    let keys = Arc::new(Mutex::new(Socket(linux.get_ref().try_clone()?)));
    send(&keys, INPUT, order.as_bytes())?;

    let _raw = terminal.then(Raw::on);
    if terminal {
        let keys = keys.clone();
        watch_window(move |size| _ = send(&keys, WINDOW, &size));
    }
    thread::spawn(move || {
        let mut buffer = [0; 16 << 10];
        while let Ok(size @ 1..) = stdin().read(&mut buffer) {
            if send(&keys, INPUT, &buffer[..size]).is_err() {
                return;
            }
        }
        let _ = send(&keys, END, b"");
    });
    let [code, stopped] = show(&mut linux, terminal)?;
    if stopped == 1 {
        let end = if terminal { "\r\n" } else { "\n" };
        eprint!("{}", format!("geckon: container {title} has stopped") + end);
    }
    Ok(code.into())
}

/// Prints everything that comes, up to the exit code.
fn show(linux: &mut BufReader<Socket>, terminal: bool) -> Result<[u8; 2]> {
    while let Some((kind, size)) = frame(linux)? {
        let mut data = vec![0; size];
        linux.read_exact(&mut data)?;
        match kind {
            OUTPUT => stdout().write_all(&data).and_then(|()| stdout().flush())?,
            // The programs have a terminal, so only complaints of geckon-debug itself come here: it does not know of it.
            ERRORS if terminal => stderr().write_all(String::from_utf8_lossy(&data).replace('\n', "\r\n").as_bytes())?,
            ERRORS => stderr().write_all(&data)?,
            RESULT => return Ok([data.first().copied().unwrap_or(1), data.get(1).copied().unwrap_or(0)]),
            _ => {}
        }
    }
    Err("the connection with Linux was lost".into())
}

fn send(linux: &Mutex<Socket>, kind: u8, data: &[u8]) -> std::io::Result<()> {
    let head = [&[kind, 0, 0, 0], &(data.len() as u32).to_be_bytes()[..]].concat();
    lock(linux).write_all(&[&head, data].concat())
}

/// Rows and columns in the terminal window.
fn window() -> [u16; 2] {
    // SAFETY: winsize is four numbers, zeros are fine for them.
    let mut size: libc::winsize = unsafe { zeroed() };
    // SAFETY: writes exactly one winsize. If this is not a terminal, it returns an error, and the zeros stay.
    unsafe { libc::ioctl(0, libc::TIOCGWINSZ, &mut size) };
    [size.ws_row, size.ws_col]
}

/// Calls at every change of the window size and once right away: the size could have changed while we were connecting.
fn watch_window(told: impl Fn([u8; 4]) + Send + 'static) {
    extern "C" fn nothing(_: i32) {}
    // SAFETY: the handler is empty, so it is fine at any moment. The set of
    // signals lives until the end of the calls, the thread gets a copy of it.
    unsafe {
        // Without a handler macOS would drop this signal and not let us wait for it.
        libc::signal(libc::SIGWINCH, nothing as *const () as usize);
        let mut signals: libc::sigset_t = zeroed();
        libc::sigaddset(&mut signals, libc::SIGWINCH);
        libc::pthread_sigmask(libc::SIG_BLOCK, &signals, std::ptr::null_mut());
        thread::spawn(move || {
            let mut signal = 0;
            loop {
                let [rows, columns] = window().map(u16::to_be_bytes);
                told([rows[0], rows[1], columns[0], columns[1]]);
                if libc::sigwait(&signals, &mut signal) != 0 {
                    return;
                }
            }
        });
    }
}

/// The terminal gives out each key at once and prints nothing itself: the terminal in Linux does that.
struct Raw(libc::termios);

impl Raw {
    fn on() -> Raw {
        // SAFETY: termios is numbers, zeros are fine for them. Both structures live longer than the calls.
        unsafe {
            let mut before: libc::termios = zeroed();
            libc::tcgetattr(0, &mut before);
            let mut raw = before;
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(0, libc::TCSADRAIN, &raw);
            Raw(before)
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        // SAFETY: only reads the settings as they were.
        unsafe { libc::tcsetattr(0, libc::TCSADRAIN, &self.0) };
    }
}
