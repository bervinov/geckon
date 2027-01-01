//! What docker inspect and lists of containers say about a sleeping one. To Docker it is paused and unhealthy, and programs
//! decide from that what to do: DDEV refuses to run a command in it or starts the whole site anew, and supabase status ends
//! with an error. But everybody can use the container, the first request wakes it. So geckon describes it as it was before it
//! fell asleep. Only the words for people stay: docker ps prints "Up 5 minutes (Paused)". Until the first healthcheck after
//! the wake-up Docker still calls it unhealthy, and that is corrected too.

use std::io::Read;

use super::*;

/// The beginning of the state in docker inspect, and the same of a container that is not paused.
const STATE: [&str; 2] =
    [r#""State":{"Status":"paused","Running":true,"Paused":true,"#, r#""State":{"Status":"running","Running":true,"Paused":false,"#];
const HEALTH: [&str; 2] = [r#""Health":{"Status":"unhealthy","#, r#""Health":{"Status":"healthy","#];
/// A longer answer goes to the client directly, past us (see LARGEST in src/list.rs).
const LARGEST: u64 = 64 << 20;

/// By id, and whether the container was healthy.
pub type Sleepers = HashMap<String, bool>;

impl Projects {
    /// The answer to docker inspect of a sleeping container or to a request for a list. None: the request is about something else,
    /// or nobody sleeps.
    pub fn portrait(&self, method: &str, path: &str) -> Option<String> {
        let what = path.split('?').next()?.split_once("/containers/").filter(|_| method == "GET")?.1;
        let sleepers = self.sleepers();
        if sleepers.is_empty() {
            return None;
        }
        let ask = |path: &str| {
            let mut answer = Vec::new();
            http::open(&self.home.vm_docker(), "GET", path, "").ok()?.take(LARGEST).read_to_end(&mut answer).ok()?;
            (answer.len() < LARGEST as usize).then_some(answer)
        };
        if what == "json" {
            self.inform_all(); // others may have just woken up, and Docker does not know it yet
            let wider = with_paused(path);
            let mut answer = ask(wider.as_deref().unwrap_or(path))?;
            self.mend(&mut answer, &mut String::new());
            return list(&answer, &self.and_since(sleepers), wider.is_some());
        }
        let all = self.all();
        let healthy = sleepers.get(&container(&all, what.strip_suffix("/json")?)?.1.id)?;
        Some(inspect(&String::from_utf8(ask(path)?).ok()?, *healthy))
    }

    /// The same for a list that Docker has already sent. `sleepers` slept before it was asked.
    pub fn portray(&self, text: String, sleepers: Sleepers) -> String {
        let sleepers = self.and_since(sleepers);
        if sleepers.is_empty() { text } else { list(text.as_bytes(), &sleepers, false).unwrap_or(text) }
    }

    /// Those that a person has paused are not ours.
    pub fn sleepers(&self) -> Sleepers {
        let all = self.all();
        let asleep = all.iter().filter(|project| project.asleep.load(SeqCst)).flat_map(|project| &project.containers);
        asleep.filter(|c| !c.by_hand.load(SeqCst)).map(|c| (c.id.clone(), c.healthy.load(SeqCst) > 0)).collect()
    }

    /// While Docker was answering, some may have woken up and others fallen asleep. Its answer may be from before or after.
    fn and_since(&self, mut sleepers: Sleepers) -> Sleepers {
        sleepers.extend(self.sleepers());
        sleepers
    }

    /// After a pause Docker considers a container unhealthy until the next healthcheck has passed, and compose up refuses
    /// to start those that depend on it. The container fell asleep healthy, so we answer that until this check. `container`
    /// is the one the previous piece of the answer was about.
    pub fn mend(&self, piece: &mut [u8], container: &mut String) {
        if self.recovering() {
            mend(piece, container, |id| self.rested(id));
        }
    }
}

/// The length of the answer does not change: spaces take the extra room.
fn mend(piece: &mut [u8], container: &mut String, rested: impl Fn(&str) -> bool) {
    const SICK: [(&[u8], &[u8]); 2] = [(br#""Status":"unhealthy""#, br#""Status":"healthy"  "#), (br#"(unhealthy)""#, br#"(healthy)"  "#)];
    for at in 0..piece.len() {
        if let Some(id) = piece[at..].strip_prefix(b"\"Id\":\"") {
            *container = String::from_utf8_lossy(id.split(|&byte| byte == b'"').next().unwrap_or_default()).into_owned();
        } else if let Some((sick, well)) = SICK.iter().find(|(sick, _)| piece[at..].starts_with(sick))
            && rested(container)
        {
            piece[at..at + sick.len()].copy_from_slice(well);
        }
    }
}

/// People read this text too, so everything stays in its place.
fn inspect(text: &str, healthy: bool) -> String {
    let text = text.replacen(STATE[0], STATE[1], 1);
    if healthy { text.replacen(HEALTH[0], HEALTH[1], 1) } else { text }
}

/// `running`: those that a person has paused are not wanted.
fn list(answer: &[u8], sleepers: &Sleepers, running: bool) -> Option<String> {
    let mut list: Value = serde_json::from_slice(answer).ok()?;
    let asleep = |container: &Value| sleepers.get(container["Id"].as_str()?).filter(|_| container["State"] == "paused");
    let containers = list.as_array_mut()?;
    containers.retain(|container| !running || container["State"] != "paused" || asleep(container).is_some());
    for container in containers {
        if let Some(&healthy) = asleep(container) {
            container["State"] = "running".into();
            if let Some(health) = container.pointer_mut("/Health/Status").filter(|_| healthy) {
                *health = "healthy".into();
            }
        }
    }
    Some(list.to_string())
}

/// The same request, but for paused containers too, if it is for running ones only. This is how Testcontainers looks for the
/// container that the last run has left for it.
fn with_paused(path: &str) -> Option<String> {
    let (before, rest) = path.split_once("filters=")?;
    let (filters, after) = rest.split_at(rest.find('&').unwrap_or(rest.len()));
    let mut filters: Value = serde_json::from_str(&http::decode(filters)?).ok()?;
    match filters.get_mut("status")? {
        Value::Object(wanted) if wanted.contains_key("running") => _ = wanted.insert("paused".into(), true.into()),
        Value::Array(wanted) if wanted.contains(&json!("running")) => wanted.push("paused".into()), // an old client
        _ => return None,
    }
    Some(format!("{before}filters={}{after}", http::encode(&filters.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_of_a_sleeping_container() {
        let info = |state: &str, health: &str| {
            format!(r#"{{"Id":"ab","Args":["\"State\":{{\"Status\":\"paused\""],"State":{{{state},"Restarting":false,"Pid":7,"#)
                + &format!(r#""Health":{{"Status":"{health}","FailingStreak":0,"Log":[{{"Output":"unhealthy"}}]}}}},"Name":"/web"}}"#)
        };
        let paused = r#""Status":"paused","Running":true,"Paused":true"#;
        let running = r#""Status":"running","Running":true,"Paused":false"#;
        assert_eq!(inspect(&info(paused, "unhealthy"), true), info(running, "healthy"));
        assert_eq!(inspect(&info(paused, "unhealthy"), false), info(running, "unhealthy"), "it was so before it fell asleep");
        assert_eq!(inspect(&info(running, "starting"), true), info(running, "starting"), "it has just woken up");
    }

    #[test]
    fn health_right_after_a_sleep() {
        let (well, sick) = ("a".repeat(64), "b".repeat(64));
        let list = |state: &str| {
            format!(r#"[{{"Id":"{well}","Status":"Up 2 minutes ({state}}},{{"Id":"{sick}","Status":"Up 2 minutes (unhealthy)"}}]"#)
        };
        let info = |state: &str| format!(r#"{{"Id":"{well}","State":{{"Health":{{"Status":"{state},"FailingStreak":0}}}}}}"#);
        for (before, after) in [(list("unhealthy)\""), list("healthy)\"  ")), (info("unhealthy\""), info("healthy\"  "))] {
            let (mut data, mut container) = (before.into_bytes(), String::new());
            mend(&mut data, &mut container, |id| id == well);
            assert_eq!(String::from_utf8(data).unwrap(), after);
        }
        // The id of the container came in the previous chunk.
        let (mut data, mut container) = (br#""Status":"unhealthy","FailingStreak":0"#.to_vec(), well.clone());
        mend(&mut data, &mut container, |id| id == well);
        assert_eq!(data, br#""Status":"healthy"  ,"FailingStreak":0"#);
    }

    #[test]
    fn a_list_with_sleeping_containers() {
        let one =
            |id: &str, state: &str, health: &str| json!({"Id": id, "State": state, "Health": {"Status": health}, "Status": "Up (Paused)"});
        let sleepers = Sleepers::from([("well".into(), true), ("sick".into(), false), ("woken".into(), true)]);
        let text = json!([
            one("well", "paused", "unhealthy"),
            one("sick", "paused", "unhealthy"),
            one("woken", "exited", "unhealthy"),
            one("by-hand", "paused", "unhealthy"),
            {"Id": "well", "State": "paused"},
        ]);
        let mut wanted = vec![
            one("well", "running", "healthy"),
            one("sick", "running", "unhealthy"),
            one("woken", "exited", "unhealthy"),
            one("by-hand", "paused", "unhealthy"),
            json!({"Id": "well", "State": "running"}),
        ];
        let seen = |running| serde_json::from_str::<Value>(&list(text.to_string().as_bytes(), &sleepers, running).unwrap()).unwrap();
        assert_eq!(seen(false), json!(wanted));
        wanted.remove(3);
        assert_eq!(seen(true), json!(wanted), "only the running ones were asked for");
        assert_eq!(list(br#"{"message":"client version is too old"}"#, &sleepers, false), None);
    }

    #[test]
    fn a_question_about_running_containers() {
        let path = |filters: &str| format!("/v1.54/containers/json?all=1&filters={}&limit=1", http::encode(filters));
        for (asked, sent) in [
            (
                r#"{"label":{"a b=1":true},"status":{"running":true}}"#,
                r#"{"label":{"a b=1":true},"status":{"paused":true,"running":true}}"#,
            ),
            (r#"{"status":["created","running"]}"#, r#"{"status":["created","running","paused"]}"#),
        ] {
            assert_eq!(with_paused(&path(asked)), Some(path(sent)));
        }
        for other in [r#"{"status":{"exited":true}}"#, r#"{"name":{"running":true}}"#, "{"] {
            assert_eq!(with_paused(&path(other)), None);
        }
        assert_eq!(with_paused("/containers/json?all=1"), None);
    }
}
