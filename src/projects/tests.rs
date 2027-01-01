use std::{
    collections::HashSet,
    fs,
    io::{BufRead, Write as _},
    os::unix::net::UnixListener,
    thread,
};

use super::{farewell::number, *};

#[test]
fn swapped_memory_comes_back_even_without_the_helper() {
    let (projects, ..) = project("fill");
    let _ = fs::remove_file(projects.home.control());
    let listener = UnixListener::bind(projects.home.control()).unwrap();
    let script = Arc::new(Mutex::new(Vec::new()));
    let asked = script.clone();
    thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let (mut input, mut line) = (std::io::BufReader::new(client), String::new());
            input.read_line(&mut line).unwrap();
            line.starts_with("fill").then(|| lock(&asked).push(line)); // falling asleep sends a request as well
        }
    });
    projects.leave("c3").unwrap().fill();
    assert_eq!(*lock(&script), ["fill id3\n"], "there is no helper, the script works");
    let helper = helper(&projects);
    projects.leave("c3").unwrap().fill();
    assert_eq!((lock(&helper).join(";").as_str(), lock(&script).len()), ("fill id3", 1), "and with the helper the script does not run");
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn a_stop_may_hurry_unless_something_has_just_come_in() {
    let (projects, big, fake) = project("hurry");
    let asked = helper(&projects);
    projects.ready(&big);
    // What the helper is asked for and how long it should still wait.
    let hurry = || {
        let before = lock(&asked).len();
        let mut leaving = projects.leave("c3").unwrap();
        leaving.hurry();
        let line = lock(&asked).get(before).cloned()?;
        let (question, rest) = line.strip_suffix(" 172.18.0.3/32")?.rsplit_once(' ')?;
        Some((question.to_string(), rest.parse::<u64>().unwrap(), leaving))
    };
    // On a busy Mac the fake Docker and helper may not make it in time.
    let hurried = || (0..20).find_map(|_| hurry()).unwrap();
    let (question, rest, first) = hurried();
    assert_eq!(
        (question.as_str(), rest),
        ("stop id3 77 2", 0),
        "the signal from the settings of the container, and nobody has used the project for a long time"
    );
    assert!(hurry().is_none(), "it is already being stopped");
    drop(first);
    for (exec, waits) in [("other", false), ("id3", true), ("id5", true), ("lost", true)] {
        lock(&projects.execs).clear();
        projects.enter(&format!("exec/{exec}")); // the fake Docker puts an exec into the container of the same name
        assert_eq!(hurried().1 > 8000, waits, "{exec}");
    }
    lock(&projects.execs).clear();
    (0..60).for_each(|exec| projects.enter(&format!("exec/slow{exec}")));
    let begin = Instant::now();
    assert!(hurry().is_none() && begin.elapsed() < Duration::from_secs(2), "Docker hardly answers: {:?}", begin.elapsed());
    lock(&projects.execs).clear();
    assert_eq!(hurried().1, 0);
    projects.enter("containers/c5");
    assert!(hurried().1 > 8000);
    assert!(projects.sleep(&big));
    big.slept.fetch_sub(60_000, SeqCst); // it slept for a minute but has been awake only for a moment since then
    projects.ready(&big);
    assert!(hurried().1 > 8000);
    projects.update(&containers(19)); // the set of containers has changed, but the mark has stayed
    assert!(hurried().1 > 8000);
    // geckon itself shuts down: about all except the one being stopped already. Neither sleep nor our pause counts.
    let big = projects.find("big").unwrap();
    lock(&fake).paused.insert("id5".into());
    assert!(projects.sleep(&big));
    big.slept.fetch_sub(5_000, SeqCst);
    let first = projects.leave("c3").unwrap();
    let all =
        (0..20).map(|_| projects.farewells()).find(|all| all.split(';').count() == 17).expect("except the one that a person has paused");
    let all: Vec<Vec<&str>> = all.split(';').map(|one| one.split(' ').collect()).collect();
    assert!(all.iter().all(|one| one[1..3] == ["77", "2"] && one[3].parse::<u64>().unwrap() > 8000), "{all:?}");
    drop(first);
    projects.ready(&big);
    lock(&projects.meddlers).push(Meddler { id: "id9".into(), name: "proxy".into(), host: true });
    assert!(hurry().is_none() && projects.farewells().is_empty(), "from the host network they are reached past us");
    lock(&projects.meddlers).clear();
    assert!(projects.leave("c3").unwrap().tell());
    assert_eq!(lock(&asked).last().unwrap(), "leave id3", "the neighbors learn that it is being stopped");
    lock(&fake).deaf = 1;
    assert!(hurry().is_none(), "Docker has not said what container this is");
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn signals_by_name_and_number() {
    let known = [
        ("SIGTERM", 15),
        ("term", 15),
        ("15", 15),
        ("SIGINT", 2),
        ("sigQuit", 3),
        ("WINCH", 28),
        ("SYS", 31),
        ("RTMIN", 34),
        ("SIGRTMIN+3", 37),
        ("9", 9),
    ];
    known.iter().for_each(|&(name, signal)| assert_eq!(number(name), Some(signal), "{name}"));
    ["", "0", "65", "-1", "FOO", "SIGRTMIN%2B3", "SIGRTMAX-1", "RTMINX"].iter().for_each(|name| assert_eq!(number(name), None, "{name}"));
}

/// A dockerd that can only pause. `deaf`: how many of the next requests it will drop without an answer.
#[derive(Default)]
struct Fake {
    paused: HashSet<String>,
    removed: HashSet<String>,
    deaf: usize,
    /// The only docker exec in every container.
    exec: Value,
    /// What the database says about its jobs.
    jobs: &'static str,
}

impl Fake {
    fn answer(&mut self, path: &str) -> Option<String> {
        if self.deaf > 0 {
            self.deaf -= 1;
            return None;
        }
        if path == "/exec/only/json" {
            return Some(format!("HTTP/1.0 200 -\r\n\r\n{}", self.exec));
        }
        if path == "/exec/asked/start" {
            return Some(format!("HTTP/1.1 200 OK\r\nContent-Type: application/vnd.docker.raw-stream\r\n\r\n{}", self.jobs));
        }
        if let Some(exec) = path.strip_prefix("/exec/") {
            let container = exec.strip_suffix("/json").filter(|exec| *exec != "lost")?;
            sleep(Duration::from_millis(if container.starts_with("slow") { 100 } else { 0 }));
            return Some(format!("HTTP/1.0 200 -\r\n\r\n{}", json!({"ContainerID": container})));
        }
        if path.contains("/containers/json?") {
            // After a pause Docker calls a container unhealthy until the next healthcheck. The id comes first in its answers.
            let one = |i: usize| {
                let [state, text] = if self.paused.contains(&format!("id{i}")) { ["paused", "Paused"] } else { ["running", "unhealthy"] };
                let health = r#""Health":{"Status":"unhealthy","FailingStreak":1}"#;
                format!(r#"{{"Id":"id{i}","State":"{state}","Status":"Up 2 minutes ({text})",{health}}}"#)
            };
            return Some(format!("HTTP/1.0 200 -\r\n\r\n[{}]", (0..20).map(one).collect::<Vec<_>>().join(",")));
        }
        let (name, action) = path.split_once("/containers/")?.1.split_once('/')?;
        let id = name.replacen('c', "id", 1); // docker inspect goes with the name that the person has typed
        let (status, body) = match action.split('?').next()? {
            _ if self.removed.contains(&id) => (404, json!({"message": "No such container"})),
            "json" => (
                200,
                json!({
                    "State": {"Paused": self.paused.contains(&id), "Health": {"Status": "healthy"}, "Pid": 77},
                    "Config": {"StopSignal": "SIGINT", "Healthcheck": {"Test": ["CMD-SHELL", "/check.sh"]}},
                    "HostConfig": {"PidMode": ""}, "ExecIDs": if self.exec.is_null() { json!(null) } else { json!(["only"]) },
                }),
            ),
            "exec" => (201, json!({"Id": "asked"})),
            "pause" if self.paused.insert(id.clone()) => (204, Value::Null),
            "unpause" if self.paused.remove(&id) => (204, Value::Null),
            _ => (500, json!({"message": "is not paused"})),
        };
        Some(format!("HTTP/1.0 {status} -\r\n\r\n{body}"))
    }
}

fn containers(count: usize) -> Value {
    (0..count)
        .map(|i| {
            json!({
                "Id": format!("id{i}"), "Names": [format!("/c{i}")], "Labels": {"com.docker.compose.project": "big"},
                "Ports": [{"PublicPort": 28000 + i, "Type": "tcp"}],
                "NetworkSettings": {"Networks": {"big": {"IPAddress": format!("172.18.0.{i}")}}},
            })
        })
        .collect()
}

fn home(name: &str) -> Home {
    let home = Home(std::env::temp_dir().join(format!("geckon-{name}-{}", std::process::id())));
    home.create().unwrap();
    home
}

/// A new sleep_after, as a person or the window would write it.
fn choose(home: &Home, seconds: u64) {
    assert!(std::env::var_os("GECKON_SLEEP_AFTER").is_none(), "the variable overrides the settings file, unset it for the tests");
    fs::write(home.0.join("config"), format!("sleep_after={seconds}\n")).unwrap();
}

/// A sleeping project of 20 containers.
fn project(name: &str) -> (Arc<Projects>, Arc<Project>, Arc<Mutex<Fake>>) {
    let home = home(name);
    let _ = fs::remove_file(home.vm_docker());
    let listener = UnixListener::bind(home.vm_docker()).unwrap();
    let fake = Arc::new(Mutex::new(Fake::default()));
    let dockerd = fake.clone();
    thread::spawn(move || {
        for mut client in listener.incoming().flatten() {
            let mut line = String::new();
            let _ = std::io::BufReader::new(&client).read_line(&mut line);
            if let Some(answer) = lock(&dockerd).answer(line.split(' ').nth(1).unwrap_or_default()) {
                let _ = client.write_all(answer.as_bytes());
            }
        }
    });
    let mut projects = Projects::new(home);
    projects.began -= Duration::from_secs(100); // or one that woke in the first second looks like one that never slept
    let projects = Arc::new(projects);
    projects.update(&containers(20));
    let big = projects.find("big").unwrap();
    assert!(projects.sleep(&big) && lock(&fake).paused.len() == 20);
    (projects, big, fake)
}

/// A helper that wakes. Returns what it was asked to wake.
fn helper(projects: &Projects) -> Arc<Mutex<Vec<String>>> {
    let _ = fs::remove_file(projects.home.helper());
    let listener = UnixListener::bind(projects.home.helper()).unwrap();
    let woken = Arc::new(Mutex::new(Vec::new()));
    let asked = woken.clone();
    thread::spawn(move || {
        for mut client in listener.incoming().flatten() {
            let asked = asked.clone();
            thread::spawn(move || {
                let mut lines = std::io::BufReader::new(client.try_clone().unwrap()).lines();
                while let Some(Ok(line)) = lines.next() {
                    lock(&asked).push(line);
                    client.write_all(b"ok\n").unwrap();
                }
            });
        }
    });
    woken
}

#[test]
fn clients_do_not_wait_for_docker() {
    let (projects, big, fake) = project("ahead");
    let woken = helper(&projects);
    let docker = lock(&fake); // does not answer
    let (watcher, sleeper) = (projects.clone(), big.clone());
    thread::spawn(move || watcher.notice_manual_wake(&sleeper)); // has asked about the sleeping one and waits too
    sleep(Duration::from_millis(50));
    let (send, woke) = std::sync::mpsc::channel();
    let (again, same) = (projects.clone(), big.clone());
    thread::spawn(move || {
        again.touch(&same);
        send.send(()).unwrap();
    });
    // The watcher puts up with a silent Docker for 5 seconds, so the client gets less.
    woke.recv_timeout(Duration::from_secs(3)).expect("it waited for Docker");
    assert!(!big.asleep.load(SeqCst) && docker.paused.len() == 20);
    assert_eq!(*lock(&woken), [format!("wake {}", big.ids())]);
    drop(docker);
    projects.ready(&big);
    assert!(lock(&fake).paused.is_empty(), "for a Docker command it is not enough that the project is awake");

    // The project may fall asleep again at once, and late news of the previous wake-up does not wake it.
    for _ in 0..20 {
        projects.touch(&big);
        assert!(projects.sleep(&big));
    }
    sleep(Duration::from_millis(300));
    assert_eq!((lock(&fake).paused.len(), big.asleep.load(SeqCst)), (20, true));
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn docker_unpause_is_noticed_only_in_the_same_sleep() {
    let (projects, big, fake) = project("notice");
    lock(&fake).paused.clear();
    let turn = lock(&big.turn);
    let (watcher, same) = (projects.clone(), big.clone());
    let watching = thread::spawn(move || watcher.notice_manual_wake(&same));
    sleep(Duration::from_millis(300)); // Docker has answered that all are running
    big.slept.fetch_add(1, SeqCst); // but the project has woken up and fallen asleep again since then
    drop(turn);
    watching.join().unwrap();
    assert!(big.asleep.load(SeqCst));
    projects.notice_manual_wake(&big);
    assert!(!big.asleep.load(SeqCst));
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn a_container_paused_by_hand_stays_paused() {
    let (projects, big, fake) = project("hand");
    projects.touch(&big);
    lock(&fake).paused.insert("id5".into());
    for helped in [false, true] {
        let woken = helped.then(|| helper(&projects));
        assert!(projects.sleep(&big) && lock(&fake).paused.len() == 20);
        projects.ready(&big);
        assert_eq!(lock(&fake).paused, HashSet::from(["id5".into()]));
        assert!(woken.is_none_or(|woken| !lock(&woken)[0].contains("id5")));
    }
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn a_rested_container_stays_healthy_when_compose_replaces_another() {
    let (projects, big, _) = project("rested");
    projects.ready(&big);
    let (old, new) = (containers(20), containers(21));
    projects.update(&old.as_array().unwrap()[1..].into()); // the old c0 is already deleted,
    assert!(projects.rested("id1"));
    projects.update(&new.as_array().unwrap()[1..].into()); // and the new one is started
    assert!(projects.rested("id1") && !projects.rested("id20"));
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn questions_about_sleeping_containers_are_answered_here() {
    let (projects, big, fake) = project("portrait");
    let asked = |method: &str, path: &str| projects.portrait(method, path).is_some();
    for path in ["/v1.54/containers/c3/json", "/containers/id3/json?size=1", "/containers/id3/json"] {
        assert!(asked("GET", path), "{path}");
    }
    assert!(!asked("GET", "/containers/c3/logs") && !asked("POST", "/containers/c3/json") && !asked("GET", "/containers/nobody/json"));
    let states = |query: &str| {
        let list: Value = serde_json::from_str(&projects.portrait("GET", &format!("/v1.54/containers/json?{query}")).unwrap()).unwrap();
        let count = |state: &str| http::each(&list).filter(|container| container["State"] == state).count();
        [count("running"), count("paused")]
    };
    assert_eq!(states("all=1"), [20, 0]);
    assert!(big.asleep.load(SeqCst), "none of this wakes it");

    projects.ready(&big);
    assert!(!asked("GET", "/containers/c3/json") && !asked("GET", "/containers/json?all=1"), "nobody sleeps");
    lock(&fake).paused.insert("id3".into());
    assert!(projects.sleep(&big) && !asked("GET", "/containers/c3/json"), "a person has paused it");
    assert!(asked("GET", "/containers/c4/json"));
    assert_eq!(states("all=1"), [19, 1]);
    assert_eq!(states(&format!("filters={}", http::encode(r#"{"status":{"running":true}}"#))), [19, 0]);
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn a_list_tells_a_woken_container_from_sleeping_ones() {
    let (projects, big, fake) = project("list");
    projects.ready(&big);
    let mut list = containers(20);
    list[19]["Labels"]["com.docker.compose.project"] = "small".into();
    list[19]["NetworkSettings"]["Networks"] = json!({"small": {"IPAddress": "172.19.0.2"}});
    projects.update(&list);
    let [big, small] = ["big", "small"].map(|name| projects.find(name).unwrap());
    assert!(projects.sleep(&big) && projects.sleep(&small));
    projects.ready(&small);
    lock(&fake).paused.insert("id19".into()); // we have woken it ourselves, and Docker has not heard of it yet
    *lock(&small.behind) = true;
    let list = projects.portrait("GET", "/containers/json?all=1").unwrap();
    let count = |text: &str| list.matches(text).count();
    assert_eq!((count(r#""State":"running""#), count("(Paused)"), count("unhealthy")), (20, 19, 0), "{list}");
    assert!(lock(&fake).paused.len() == 19 && big.asleep.load(SeqCst));
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn who_sits_in_a_container() {
    let (projects, big, fake) = project("exec");
    projects.ready(&big);
    let opened = |program: &str, arguments: Value, attached: bool, running: bool| {
        lock(&fake).exec = json!({
            "Running": running, "OpenStdin": false, "OpenStdout": attached, "OpenStderr": attached,
            "ProcessConfig": {"entrypoint": program, "arguments": arguments},
        });
        projects.opened(&big).unwrap().is_some()
    };
    assert!(opened("sh", json!([]), true, true));
    assert!(!opened("sh", json!([]), true, false), "it has ended");
    assert!(!opened("/bin/sh", json!(["-c", "/check.sh"]), true, true), "a healthcheck");
    assert!(!opened("bash", json!(["-c", "/start.sh"]), false, true), "docker exec -d, this is how DDEV starts a web server");
    assert!(!opened(".mutagen/agents/0.18.1/mutagen-agent", json!(["synchronizer", "--log-level=info"]), true, true));
    lock(&fake).exec = json!({"Running": true, "ProcessConfig": {"entrypoint": "sh", "arguments": []}});
    assert!(projects.opened(&big).unwrap().is_some(), "Docker has not said whether anybody sits there");
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn the_database_is_asked_about_its_jobs() {
    let (projects, big, fake) = project("jobs");
    projects.ready(&big);
    let look = |command: &str| Look { commands: vec![("id3".into(), command.into())], ..Look::default() };
    let launcher = look("postgres: main: pg_cron launcher ");
    for (answer, busy) in [("0\r\n", false), ("2\r\n", true), ("sh: psql: not found\r\n", true), ("", true)] {
        lock(&fake).jobs = answer;
        assert_eq!(projects.planned(&big, &launcher), busy.then(|| "c3 runs jobs on a schedule".into()), "{answer:?}");
        assert_eq!(projects.planned(&big, &look("postgres: main: walwriter ")), None);
    }
    lock(&fake).deaf = 1;
    assert!(projects.planned(&big, &launcher).is_some(), "Docker has not answered");
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn a_stopping_container_keeps_its_project_awake() {
    let (projects, big, fake) = project("leave");
    projects.touch(&big);
    let leaving = projects.leave("c3").unwrap();
    assert!(!projects.sleep(&big) && lock(&fake).paused.is_empty());
    drop(leaving);
    assert!(projects.sleep(&big));
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn a_name_is_stronger_than_the_beginning_of_an_id() {
    let projects = Arc::new(Projects::new(Home(std::env::temp_dir())));
    let list = [("db41", "web"), ("77aa", "db")]
        .map(|(id, name)| json!({"Id": id, "Names": [format!("/{name}")], "Labels": {"com.docker.compose.project": name}}));
    projects.update(&json!(list));
    for (asked, id) in [("db", "77aa"), ("web", "db41"), ("db4", "db41"), ("77", "77aa")] {
        assert_eq!(projects.find(asked).unwrap().containers[0].id, id, "{asked}");
        assert_eq!(projects.leave(asked).unwrap().id, id, "{asked}");
    }
}

#[test]
fn linked_projects_answer_to_every_name() {
    let projects = Arc::new(Projects::new(Home(std::env::temp_dir())));
    let list = [("a", "shop"), ("b", "docs")].map(|(id, name)| {
        json!({
            "Id": id, "Names": [format!("/{id}")], "Labels": {"com.docker.compose.project": name},
            "Ports": [{"PublicPort": 80, "Type": "tcp"}], "NetworkSettings": {"Networks": {"common": {}}},
        })
    });
    projects.update(&json!(list));
    // `geckon status` shows the common name, and the window uses it too.
    for name in ["docs", "shop", "docs+shop", "a"] {
        assert_eq!(projects.find(name).unwrap().name, "docs+shop", "{name}");
    }
    assert!(projects.find("shop+docs").is_none());
}

#[test]
fn a_meddler_keeps_other_projects_awake() {
    let projects = Arc::new(Projects::new(Home(std::env::temp_dir())));
    let never = |image: &str, mount: Value, health: [&str; 2], label: &str| {
        let mut list = containers(1);
        list[0]["Health"]["Status"] = health[0].into();
        let judge = json!({"Id": "judge", "Names": ["/judge"], "Image": image, "Mounts": [{"Source": "/Users/me"}, mount], "Health": {"Status": health[1]}, "Labels": {"geckon.sleep": label}, "Ports": [{"PublicPort": 80, "Type": "tcp"}]});
        list.as_array_mut().unwrap().push(judge);
        projects.update(&json!([])); // the healthcheck of a container does not change, so the old ones are remembered
        projects.update(&list);
        ["big", "judge"].map(|name| projects.never(&projects.find(name).unwrap()).is_some())
    };
    let socket = || json!({"Source": "/var/run/docker.sock", "Mode": "ro", "RW": false});
    for source in ["/var/run/docker.sock", "/run/docker.sock", "/var/run", "/run", "/Users/me/.geckon/docker.sock"] {
        assert_eq!(never("traefik:v3", json!({"Source": source}), ["starting", "none"], ""), [true, false], "{source}");
    }
    assert_eq!(never("willfarrell/autoheal", socket(), ["healthy", "healthy"], ""), [true, false]);
    assert_eq!(never("traefik:v3", socket(), ["none", "healthy"], ""), [false; 2], "it does not watch itself");
    assert_eq!(never("traefik:v3", socket(), ["healthy", "none"], "on"), [false; 2], "the label allows sleep");
    assert_eq!(never("traefik:v3", json!({"Source": "/var/run/mysqld"}), ["healthy", "none"], ""), [false; 2], "it cannot see Docker");
    assert_eq!(
        never("localstack/localstack", socket(), ["healthy", "none"], ""),
        [false; 2],
        "it does not care about the health of others"
    );
    let mut list = containers(1);
    list.as_array_mut().unwrap().push(json!({"Id": "host", "Names": ["/host"], "HostConfig": {"NetworkMode": "host"}}));
    projects.update(&list);
    assert!(projects.never(&projects.find("big").unwrap()).is_some(), "nobody can wake it from inside Linux");

    // Traefik without the socket, and next to it somebody who has it.
    for (network, mode, watched) in [("edge", "edge", true), ("panel", "panel", false), ("host", "host", true), ("", "container:vpn", true)]
    {
        let mut list = containers(1);
        list[0]["Health"]["Status"] = "healthy".into();
        let networks = |name: &str| json!({"Networks": {name: {"NetworkID": format!("the {name}")}}});
        list.as_array_mut().unwrap().extend([
            json!({"Id": "judge", "Names": ["/judge"], "Image": "ddev/ddev-traefik-router:v1.25.6", "NetworkSettings": networks("edge")}),
            json!({"Id": "holder", "Names": ["/holder"], "Image": "portainer/portainer-ce", "Mounts": [socket()],
                "NetworkSettings": networks(network), "HostConfig": {"NetworkMode": mode}, "Labels": {"geckon.sleep": "on"}}),
        ]);
        projects.update(&json!([]));
        projects.update(&list);
        let judged = lock(&projects.meddlers).iter().any(|meddler| meddler.name == "judge");
        assert_eq!(judged, watched, "{mode}");
    }
}

#[test]
fn a_new_meddler_wakes_those_already_asleep() {
    let (projects, big, fake) = project("meddler");
    let mut list = containers(20);
    list.as_array_mut().unwrap().push(json!({"Id": "host", "Names": ["/host"], "HostConfig": {"NetworkMode": "host"}}));
    let awake = || {
        (0..300).any(|_| {
            sleep(Duration::from_millis(10));
            !big.asleep.load(SeqCst) && lock(&fake).paused.is_empty()
        })
    };
    let (turn, (send, done)) = (lock(&big.turn), std::sync::mpsc::channel()); // waking takes a while
    let (follower, same) = (projects.clone(), list.clone());
    thread::spawn(move || {
        follower.update(&same);
        send.send(()).unwrap();
    });
    done.recv_timeout(Duration::from_secs(3)).expect("the ports on the Mac waited for the waking");
    drop(turn);
    assert!(awake());
    assert!(projects.sleep(&big), "it can be put to sleep by command");
    projects.update(&list);
    sleep(Duration::from_millis(100));
    assert!(big.asleep.load(SeqCst), "it was known already");

    // The watcher has decided to put the project to sleep, and right then such a container appears again.
    projects.touch(&big);
    let used = big.used.load(SeqCst);
    projects.update(&containers(20));
    sleep(Duration::from_millis(5));
    projects.update(&list);
    projects.sleep_unless_used(&big, used, Duration::ZERO);
    assert!(awake(), "it fell asleep next to it");
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn the_sleep_of_the_mac_counts_as_sleep() {
    let (projects, big, _) = project("lid");
    big.dozed.fetch_sub(100_000, SeqCst); // the Mac was closed, and the other clocks stood still meanwhile
    let slept = projects.json()["projects"][0]["asleep_for"].as_u64();
    assert!(slept.is_some_and(|slept| (100..110).contains(&slept)) && projects.report().contains("1 "), "{slept:?}: {}", projects.report());
    for (how, restless) in [("a long sleep", 0), ("a short one", 1)] {
        projects.touch(&big);
        assert_eq!(big.restless.load(SeqCst), restless, "{how}");
        assert!(projects.sleep(&big));
    }
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn a_new_term_shows_at_once() {
    let (projects, big, _) = project("term");
    projects.touch(&big);
    big.restless.store(0, SeqCst); // a short sleep would double the term
    // Meanwhile the second may have changed, or it may not.
    for (term, minutes) in [(3600, ["60 ", "59 "]), (0, [""; 2]), (1800, ["30 ", "29 "])] {
        choose(&projects.home, term);
        let left = projects.json()["projects"][0]["sleeps_in"].as_u64();
        assert!(left.unwrap_or(0).abs_diff(term) < 5 && left.is_some() == (term > 0), "{term}: {left:?}");
        let report = projects.report();
        assert!(minutes.iter().any(|left| report.contains(left)), "{term}: {report}");
    }
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn never_is_obeyed_in_the_middle_of_a_pass() {
    choose(&home("never"), 1);
    let (projects, big, fake) = project("never");
    projects.touch(&big);
    big.restless.store(0, SeqCst);
    big.used.store(0, SeqCst); // nobody has used it for a long time
    let _ = fs::remove_file(projects.home.control());
    let linux = UnixListener::bind(projects.home.control()).unwrap();
    let (send, looks) = std::sync::mpsc::channel();
    thread::spawn(move || {
        for client in linux.incoming().flatten() {
            let mut line = String::new();
            let _ = std::io::BufReader::new(&client).read_line(&mut line);
            line.starts_with("look").then(|| send.send(client));
        }
    });
    let watcher = projects.clone();
    thread::spawn(move || watcher.watch_idle());
    // The first look remembers the CPU use, the second one sees that the project does nothing.
    let look = || looks.recv_timeout(Duration::from_secs(30)).expect("the watcher does not look");
    look().write_all(b"ok\n").unwrap();
    let mut second = look();
    let docker = lock(&fake);
    second.write_all(b"ok\n").unwrap();
    drop(second);
    sleep(Duration::from_millis(300)); // the watcher asks Docker whether a docker exec is open in the containers, and Docker is thinking
    choose(&projects.home, 0);
    drop(docker);
    sleep(Duration::from_secs(1));
    assert!(!big.asleep.load(SeqCst) && lock(&fake).paused.is_empty());
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn nobody_falls_asleep_on_a_full_mac() {
    let (projects, big, fake) = project("full");
    choose(&projects.home, 10); // the watcher looks once a second
    helper(&projects);
    fs::write(projects.home.log(), "geckon: this Mac is full, whatever Linux writes to its disk waits\n").unwrap();
    let docker = lock(&fake); // waits for the disk together with the containers
    projects.touch(&big); // the helper wakes it without Docker, which learns of it later
    let (send, done) = std::sync::mpsc::channel();
    let (again, same) = (projects.clone(), big.clone());
    thread::spawn(move || {
        again.inform_all(); // docker ps
        send.send((again.command("sleep/big", &String::new), again.sleep(&same))).unwrap();
    });
    let (told, slept) = done.recv_timeout(Duration::from_secs(20)).expect("somebody waits for Docker");
    assert!(told.unwrap_err().contains("run out of disk space") && !slept && !big.asleep.load(SeqCst));
    let watcher = projects.clone();
    thread::spawn(move || watcher.watch_idle());
    let late = Instant::now() + Duration::from_secs(20);
    while !projects.report().contains("stays awake: this Mac ran out of disk space") {
        assert!(Instant::now() < late, "{}", projects.report());
        sleep(Duration::from_millis(20));
    }
    fs::write(projects.home.log(), "geckon: there is space again, the disk of Linux went on after 5 s\n").unwrap();
    drop(docker);
    projects.inform_all();
    assert!(lock(&fake).paused.is_empty(), "Docker still thinks that the project is paused");
    assert!(projects.sleep(&big));
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn after_a_meddler_the_project_is_watched_from_the_start() {
    let home = home("watched");
    choose(&home, 10); // the watcher looks once a second
    let mut projects = Projects::new(home);
    projects.began -= Duration::from_secs(60);
    let projects = Arc::new(projects);
    let mut list = containers(1);
    list.as_array_mut().unwrap().push(json!({"Id": "host", "Names": ["/host"], "HostConfig": {"NetworkMode": "host"}}));
    projects.update(&list);
    let (big, watcher) = (projects.find("big").unwrap(), projects.clone());
    thread::spawn(move || watcher.watch_idle());
    let late = Instant::now() + Duration::from_secs(30);
    while big.unwatched.load(SeqCst) == 0 {
        assert!(Instant::now() < late, "the watcher did not notice that sleep is not allowed");
        sleep(Duration::from_millis(20));
    }
    big.used.store(0, SeqCst); // nobody has used it for a long time
    projects.update(&containers(1)); // host is gone
    assert!(projects.left(&big, Duration::from_secs(10)) > Duration::from_secs(5));
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn a_replaced_project_does_not_stay_frozen() {
    let (projects, big, fake) = project("replaced");
    projects.update(&containers(19));
    assert!(lock(&fake).paused.is_empty(), "the set of containers has changed");
    assert!(!projects.sleep(&big) && lock(&fake).paused.is_empty(), "the decision to put it to sleep was made earlier");
    assert!(projects.sleep(&projects.find("big").unwrap()));
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn a_replaced_project_is_not_forgotten_while_docker_is_silent() {
    let (projects, big, fake) = project("forgotten");
    lock(&fake).deaf = usize::MAX;
    projects.update(&containers(19));
    let next = projects.find("big").unwrap();
    assert!(!Arc::ptr_eq(&next, &big) && next.asleep.load(SeqCst) && lock(&fake).paused.len() == 20);
    lock(&fake).deaf = 0;
    projects.touch_port(28003);
    assert_eq!((lock(&fake).paused.len(), next.asleep.load(SeqCst)), (1, false), "all except the one that is not there any more");
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn a_request_cancels_the_decision_to_sleep() {
    let (projects, big, fake) = project("cancel");
    projects.touch(&big);
    let decided = big.used.load(SeqCst);
    sleep(Duration::from_millis(2));
    projects.touch(&big); // it came while the project was being checked
    assert!(!projects.sleep_unless_used(&big, decided, Duration::ZERO) && !big.asleep.load(SeqCst));
    assert!(lock(&fake).paused.is_empty());
    assert!(projects.sleep(&big), "without new use it goes to sleep");
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn wakes_every_container() {
    let (projects, big, fake) = project("wake");
    lock(&fake).deaf = 30; // Docker is overwhelmed and drops connections
    projects.touch_port(28003);
    assert_eq!((lock(&fake).paused.len(), big.asleep.load(SeqCst)), (0, false));
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn a_visit_by_name_wakes() {
    let (projects, big, fake) = project("name");
    projects.touch_address("172.18.0.99".parse().unwrap());
    assert!(big.asleep.load(SeqCst), "there is no such address");
    projects.touch_address("172.18.0.7".parse().unwrap());
    assert_eq!((lock(&fake).paused.len(), big.asleep.load(SeqCst)), (0, false));

    // Without ports only a project already visited by name can sleep. After a restart its address is different.
    for address in ["172.18.0.2", "172.18.0.3"] {
        projects.update(&json!([{"Id": "id", "Names": ["/c"], "NetworkSettings": {"Networks": {"n": {"IPAddress": address}}}}]));
        let site = projects.find("c").unwrap();
        assert!(site.never().is_some());
        projects.touch_address(address.parse().unwrap());
        assert!(site.never().is_none());
    }
    fs::remove_dir_all(&projects.home.0).unwrap();
}

#[test]
fn a_removed_container_does_not_hold_the_others() {
    let (projects, big, fake) = project("gone");
    lock(&fake).removed.insert("id7".into());
    let begin = Instant::now();
    projects.touch(&big);
    assert_eq!((lock(&fake).paused.len(), big.asleep.load(SeqCst)), (1, false), "only the deleted one is listed as paused");
    assert!(begin.elapsed() < Duration::from_secs(1));
    fs::remove_dir_all(&projects.home.0).unwrap();
}
