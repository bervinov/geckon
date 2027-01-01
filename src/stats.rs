//! docker stats --no-stream. The percent of the processor is the difference of two measurements, and dockerd waits a second between
//! them. But the kernel keeps the time of a container always and to a millisecond, so a fifth of a second is enough. Both are taken
//! by dockerd itself, both after the question, and the answer says as usual when each of them was.

use std::{io::Write, ops::Range, thread::sleep, time::Duration};

use serde_json::Value;

use crate::{
    http::Socket,
    list::{List, address, minor, whole},
};

/// So much time passes between the measurements. dockerd counts the share of the processor in ticks of 10 ms, but over all processors
/// together: with twelve of them that is an error of about a percent of the number. Less than 0.2 s is not worth it: programs that
/// wake up ten times a second would get into every second measurement only.
const WINDOW: Duration = Duration::from_millis(200);
/// This is how dockerd writes a time that never was: the container is not running.
const NEVER: &str = "\"0001-01-01T00:00:00Z\"";

/// Answers docker stats --no-stream. None: the request has to go to Docker, which tells about an error and about a stopped container.
pub fn answer(request: &[u8], client: &mut Socket, docker: &List) -> Option<bool> {
    let question = question(request).filter(|_| docker.quick_stats)?;
    let ask = || docker.ask(question.as_bytes(), 1, Duration::from_secs(5)).ok()?.pop();
    let (_, first) = ask()?;
    value(&first, "read").filter(|read| first[read.clone()] != *NEVER)?;
    sleep(WINDOW);
    let (head, second) = ask()?;
    let body = join(&first, second)?;
    Some(client.write_all(whole(&head, &body).as_bytes()).is_ok())
}

/// The same question, but about one measurement and at once. There is such a key since version 1.41 of the API.
fn question(request: &[u8]) -> Option<String> {
    let (path, query) = address(request)?.split_once('?')?;
    let (version, name) = path.strip_suffix("/stats")?.split_once("/containers/")?;
    let once = matches!(query, "stream=false" | "stream=0" | "stream=False") && !name.contains('/');
    let knows = version.is_empty() || minor(version).is_some_and(|minor| minor >= 41);
    (once && knows).then(|| format!("GET {path}?stream=false&one-shot=true HTTP/1.1\r\nHost: docker\r\n\r\n"))
}

/// The second measurement with the first one written into it. None: the container was stopped or restarted meanwhile.
fn join(first: &str, mut second: String) -> Option<String> {
    let part = |json: &str, key| Some(json[value(json, key)?].to_string());
    let used = |json: &str| serde_json::from_str::<Value>(&part(json, "cpu_stats")?).ok()?["cpu_usage"]["total_usage"].as_u64();
    let same = part(first, "id") == part(&second, "id") && part(&second, "read")? != NEVER && used(first)? <= used(&second)?;
    if !same {
        return None;
    }
    for (from, to) in [("read", "preread"), ("cpu_stats", "precpu_stats")] {
        second.replace_range(value(&second, to)?, &part(first, from)?);
    }
    Some(second)
}

/// Where the value of a key is in the answer of dockerd: a string without quotes in it, or a set of numbers in braces.
fn value(json: &str, key: &str) -> Option<Range<usize>> {
    let key = format!("\"{key}\":");
    let begin = json.find(&key)? + key.len();
    let mut depth = 0;
    let length = match json.as_bytes().get(begin)? {
        b'"' => json[begin + 1..].find('"')? + 2,
        b'{' => {
            let last = json[begin..].bytes().position(|byte| {
                depth += i32::from(byte == b'{') - i32::from(byte == b'}');
                depth == 0
            });
            last? + 1
        }
        _ => return None,
    };
    Some(begin..begin + length)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::Read,
        os::unix::net::{UnixListener, UnixStream},
        sync::{Arc, Mutex},
    };

    use super::*;
    use crate::{docker::handle, home::Home, projects::Projects, shortcuts::Shortcuts, threads::lock, threads::spawn};

    fn sample(id: char, read: &str, used: u64) -> String {
        format!(
            r#"{{"id":"{id}","name":"/web","os_type":"linux","read":"{read}","cpu_stats":{{"cpu_usage":{{"total_usage":{used},"usage_in_kernelmode":1}},"system_cpu_usage":{},"online_cpus":12,"throttling_data":{{"periods":0}}}},"memory_stats":{{"usage":7}},"networks":{{"eth0":{{"rx_bytes":1}}}},"preread":"0001-01-01T00:00:00Z","precpu_stats":{{"cpu_usage":{{"total_usage":0,"usage_in_kernelmode":0}},"throttling_data":{{"periods":0}}}}}}
"#,
            used * 10
        )
    }

    #[test]
    fn only_a_single_answer_with_both_samples() {
        let ask = |path: &str| question(format!("GET {path} HTTP/1.1\r\nHost: docker\r\nUser-Agent: x\r\n\r\n").as_bytes());
        let one = "?stream=false&one-shot=true HTTP/1.1\r\nHost: docker\r\n\r\n";
        for path in ["/v1.52/containers/web/stats", "/containers/web/stats", "/v1.41/containers/a.b-c_1/stats"] {
            for query in ["stream=false", "stream=0", "stream=False"] {
                assert_eq!(ask(&format!("{path}?{query}")), Some(format!("GET {path}{one}")));
            }
        }
        for path in [
            "/v1.52/containers/web/stats",
            "/v1.52/containers/web/stats?stream=true",
            "/v1.40/containers/web/stats?stream=false",
            "/v1.52/containers/web/stats?stream=false&one-shot=true",
            "/v1.52/containers/web/json?stream=false",
            "/v1.52/containers/a/b/stats?stream=false",
            "/v1.x/containers/web/stats?stream=false",
        ] {
            assert_eq!(ask(path), None, "{path}");
        }
    }

    #[test]
    fn the_first_sample_goes_into_the_second() {
        let (first, second) = (sample('a', "2026-12-27T01:00:00.1Z", 100), sample('a', "2026-12-27T01:00:00.3Z", 150));
        let joined: Value = serde_json::from_str(&join(&first, second.clone()).unwrap()).unwrap();
        let (first, second): (Value, Value) = (serde_json::from_str(&first).unwrap(), serde_json::from_str(&second).unwrap());
        assert_eq!((&joined["preread"], &joined["precpu_stats"]), (&first["read"], &first["cpu_stats"]));
        for key in ["id", "name", "read", "cpu_stats", "memory_stats", "networks"] {
            assert_eq!(joined[key], second[key], "{key}");
        }
        // Restarted, stopped, another container with the same name.
        for other in
            [sample('a', "2026-12-27T01:00:00.3Z", 99), sample('a', "0001-01-01T00:00:00Z", 0), sample('b', "2026-12-27T01:00:00.3Z", 150)]
        {
            assert_eq!(join(&sample('a', "2026-12-27T01:00:00.1Z", 100), other), None);
        }
    }

    /// What the client gets and what a dockerd that has these answers ready is asked about.
    fn talk(name: &str, answers: Vec<String>) -> (String, Vec<String>) {
        let home = Home(std::env::temp_dir().join(format!("geckon-stats-{name}-{}", std::process::id())));
        home.create().unwrap();
        let _ = fs::remove_file(home.vm_docker());
        let (listener, asked) = (UnixListener::bind(home.vm_docker()).unwrap(), Arc::new(Mutex::new(Vec::new())));
        let (log, answers) = (asked.clone(), Arc::new(Mutex::new(answers.into_iter())));
        let serve = move |mut mac: UnixStream| {
            let mut buffer = [0; 4096];
            while let Ok(length @ 1..) = mac.read(&mut buffer) {
                let request = String::from_utf8_lossy(&buffer[..length]).to_string();
                lock(&log).push(request.split(' ').nth(1).unwrap().to_string());
                let body = lock(&answers).next().unwrap();
                let _ = write!(mac, "HTTP/1.1 200 OK\r\nServer: Docker\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            }
        };
        let serve = Arc::new(serve);
        spawn(move || {
            for mac in listener.incoming().flatten() {
                let serve = serve.clone();
                spawn(move || serve(mac));
            }
        });
        let (shortcuts, projects) = (Shortcuts::new(&home), Arc::new(Projects::new(Home(home.0.clone()))));
        let (mut client, near) = UnixStream::pair().unwrap();
        let far = UnixStream::connect(home.vm_docker()).unwrap();
        spawn(move || _ = handle(Socket(near), Socket(far), &projects, &String::new, &shortcuts));
        client.write_all(b"GET /v1.52/containers/web/stats?stream=false HTTP/1.1\r\nHost: docker\r\n\r\n").unwrap();
        let mut got = [0; 4096];
        let length = client.read(&mut got).unwrap();
        fs::remove_dir_all(home.0).unwrap();
        let asked = lock(&asked).clone();
        (String::from_utf8_lossy(&got[..length]).into(), asked)
    }

    #[test]
    fn dockerd_answers_when_it_is_not_that_simple() {
        const ONE: &str = "/v1.52/containers/web/stats?stream=false&one-shot=true";
        let (first, second) = (sample('a', "2026-12-27T01:00:00.1Z", 100), sample('a', "2026-12-27T01:00:00.3Z", 150));
        let (got, asked) = talk("usual", vec![first.clone(), second.clone()]);
        assert_eq!(asked, [ONE; 2]);
        assert!(got.ends_with(&join(&first, second).unwrap()), "{got}");
        let stopped = sample('a', "0001-01-01T00:00:00Z", 0);
        let (got, asked) = talk("stopped", vec![stopped.clone(), stopped.clone()]);
        assert_eq!(asked, [ONE, "/v1.52/containers/web/stats?stream=false"]);
        assert!(got.ends_with(&stopped), "{got}");
    }
}
