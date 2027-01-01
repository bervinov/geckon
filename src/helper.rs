//! The helper in Linux (guest/modules/geckon-helper.c): it gets what somebody is waiting for right now. The script
//! geckon-ctl would do the same, but on a busy Mac it takes up to seconds to start, and the helper is already listening.

use std::{
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    sync::Mutex,
    time::Duration,
};

use crate::{
    Result,
    home::Home,
    http::{Socket, connect},
    threads::lock,
};

/// This many connections are kept in reserve.
const SPARE: usize = 8;

pub struct Helper {
    socket: PathBuf,
    /// Free connections. Each has its own process in Linux, so commands from different threads do not delay each other.
    free: Mutex<Vec<BufReader<Socket>>>,
}

impl Helper {
    pub fn new(home: &Home) -> Self {
        Helper { socket: home.helper(), free: Mutex::default() }
    }

    /// Returns the helper's answer, yes or no. The old connection may have broken, then the same command goes over a new
    /// one, so only commands that can be repeated will do.
    pub fn ask(&self, command: &str, limit: Duration) -> Result<bool> {
        let (yes, helper) = self.send(command, limit)?;
        self.keep(helper);
        Ok(yes)
    }

    /// The same, but after "yes" come lines, and after them an empty one.
    pub fn lines(&self, command: &str, limit: Duration) -> Result<Option<String>> {
        let (yes, mut helper) = self.send(command, limit)?;
        let mut text = String::new();
        while yes && !text.ends_with("\n\n") {
            if helper.read_line(&mut text)? == 0 {
                return Err("geckon-helper".into());
            }
        }
        self.keep(helper);
        Ok(yes.then_some(text))
    }

    /// The same, but after a yes data comes over this connection until it ends.
    pub fn open(&self, command: &str, limit: Duration) -> Result<Option<BufReader<Socket>>> {
        let (yes, helper) = self.send(command, limit)?;
        if !yes {
            self.keep(helper);
            return Ok(None);
        }
        // The helper may have sent everything and left. macOS answers EINVAL then, but there is nothing to wait for.
        let _ = helper.get_ref().set_read_timeout(None);
        Ok(Some(helper))
    }

    fn send(&self, command: &str, limit: Duration) -> Result<(bool, BufReader<Socket>)> {
        let old = lock(&self.free).pop();
        if let Some(Ok(answer)) = old.map(|old| Self::pass(old, command, limit)) {
            return Ok(answer);
        }
        Self::pass(BufReader::new(Socket(connect(&self.socket)?)), command, limit)
    }

    /// The connection comes back only with an answer: a late one would be taken for the answer to the next command.
    fn pass(mut helper: BufReader<Socket>, command: &str, limit: Duration) -> Result<(bool, BufReader<Socket>)> {
        helper.get_ref().set_read_timeout(Some(limit))?;
        helper.get_mut().write_all(command.as_bytes())?;
        let mut answer = String::new();
        helper.read_line(&mut answer)?;
        match answer.as_str() {
            "ok\n" => Ok((true, helper)),
            "no\n" => Ok((false, helper)),
            _ => Err("geckon-helper".into()),
        }
    }

    fn keep(&self, helper: BufReader<Socket>) {
        let mut free = lock(&self.free);
        if free.len() < SPARE {
            free.push(helper);
        }
    }
}

/// A command for the script guest/initrd/rootfs/geckon-ctl inside Linux.
pub fn control(home: &Home, command: &str) -> Result<String> {
    control_within(home, command, Duration::from_secs(60))
}

/// The same for those who cannot wait for so long.
pub fn control_within(home: &Home, command: &str, limit: Duration) -> Result<String> {
    let mut stream = connect(&home.control())?;
    stream.set_read_timeout(Some(limit))?;
    writeln!(stream, "{command}")?;
    let mut answer = String::new();
    Socket(stream).read_to_string(&mut answer)?;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::net::{UnixListener, UnixStream},
        sync::Arc,
        thread::{self, sleep},
    };

    use super::*;

    const LIMIT: Duration = Duration::from_millis(500);

    /// The helper: `serve` answers the connection with this number.
    fn helper(name: &str, serve: impl Fn(usize, UnixStream) + Send + Sync + 'static) -> (Helper, Home) {
        let home = Home(std::env::temp_dir().join(format!("geckon-helper-{name}-{}", std::process::id())));
        home.create().unwrap();
        let _ = fs::remove_file(home.helper());
        let (listener, serve) = (UnixListener::bind(home.helper()).unwrap(), Arc::new(serve));
        thread::spawn(move || {
            for (number, mac) in listener.incoming().flatten().enumerate() {
                let serve = serve.clone();
                thread::spawn(move || serve(number, mac));
            }
        });
        (Helper::new(&home), home)
    }

    fn commands(mac: &UnixStream) -> impl Iterator<Item = String> + use<> {
        BufReader::new(mac.try_clone().unwrap()).lines().map_while(std::result::Result::ok)
    }

    #[test]
    fn commands_share_a_connection_and_survive_its_loss() {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let log = heard.clone();
        // The first connection answers three times, and on the fourth command it breaks off without an answer.
        let (helper, home) = helper("loss", move |number, mut mac| {
            for (count, command) in commands(&mac).enumerate() {
                lock(&log).push(format!("{number} {command}"));
                if number == 0 && count == 3 {
                    return;
                }
                mac.write_all(if command == "b" { b"no\n" } else { b"ok\n" }).unwrap();
            }
        });
        let answers = ["a\n", "b\n", "c\n", "d\n", "e\n"].map(|command| helper.ask(command, LIMIT).unwrap());
        assert_eq!(answers, [true, false, true, true, true]);
        assert_eq!(*lock(&heard), ["0 a", "0 b", "0 c", "0 d", "1 d", "1 e"]);
        fs::remove_dir_all(home.0).unwrap();
    }

    #[test]
    fn a_late_answer_is_not_taken_for_the_next_one() {
        let (helper, home) = helper("late", |number, mut mac| {
            for command in commands(&mac) {
                sleep(if number < 2 && command == "slow" { LIMIT * 2 } else { Duration::ZERO });
                let _ = mac.write_all(if command == "slow" { b"no\n" } else { b"ok\n" });
            }
        });
        assert!(helper.ask("fast\n", LIMIT).unwrap());
        assert!(helper.ask("slow\n", LIMIT).is_err(), "both the old connection and the new one are silent");
        sleep(LIMIT * 2);
        assert!((0..5).all(|_| helper.ask("fast\n", LIMIT).unwrap()));
        fs::remove_dir_all(home.0).unwrap();
    }

    #[test]
    fn lines_end_with_an_empty_one() {
        let (helper, home) = helper("lines", |_, mut mac| {
            for command in commands(&mac) {
                match command.as_str() {
                    "none" => mac.write_all(b"no\n").unwrap(),
                    "torn" => return mac.write_all(b"ok\none\n").unwrap(),
                    _ => ["ok\none\n", "two\n", "\n"].iter().for_each(|part| {
                        mac.write_all(part.as_bytes()).unwrap();
                        sleep(LIMIT / 50);
                    }),
                }
            }
        });
        for (command, lines) in [("all\n", Some("one\ntwo\n\n")), ("none\n", None), ("all\n", Some("one\ntwo\n\n"))] {
            assert_eq!(helper.lines(command, LIMIT).unwrap().as_deref(), lines);
            assert_eq!(lock(&helper.free).len(), 1, "one connection for all of them");
        }
        assert!(helper.lines("torn\n", LIMIT).is_err(), "half an answer is no answer");
        fs::remove_dir_all(home.0).unwrap();
    }

    #[test]
    fn a_slow_command_does_not_hold_the_others() {
        let (helper, home) = helper("slow", |_, mut mac| {
            for command in commands(&mac) {
                sleep(if command == "slow" { LIMIT * 4 } else { Duration::ZERO });
                let _ = mac.write_all(b"ok\n");
            }
        });
        assert!(helper.ask("fast\n", LIMIT).unwrap());
        thread::scope(|scope| {
            let slow = scope.spawn(|| helper.ask("slow\n", LIMIT * 20).unwrap());
            sleep(LIMIT / 5);
            assert!((0..5).all(|_| helper.ask("fast\n", LIMIT).unwrap()) && !slow.is_finished());
        });
        fs::remove_dir_all(home.0).unwrap();
    }
}
