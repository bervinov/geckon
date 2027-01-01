//! Which containers fall asleep together and which must not sleep: projects made from the list of running containers.

use super::*;

impl Projects {
    /// Updates the members of the projects from the list of running containers.
    pub fn update(self: &Arc<Self>, list: &Value) {
        let mut last = lock(&self.list);
        *last = list.clone();
        self.regroup(&last);
    }

    pub(super) fn regroup(self: &Arc<Self>, list: &Value) {
        let now = meddlers(list);
        let before = std::mem::replace(&mut *lock(&self.meddlers), now);
        let old = self.all();
        let mut map = Map::default();
        lock(&self.lobbies).extend(lobbies(list));
        let lobbies = lock(&self.lobbies).clone();
        let groups = group(list, &lock(&self.pairs), &lobbies);
        for (keys, members) in groups {
            let ids: BTreeSet<&str> = members.iter().filter_map(|c| c["Id"].as_str()).collect();
            let now: Vec<Container> = members.iter().map(|c| Container::new(c)).collect();
            let marks = |list: &[Container]| list.iter().map(|c| format!("{:?}", c.marks())).collect::<BTreeSet<_>>();
            let same = old.iter().find(|p| marks(&p.containers) == marks(&now));
            let project = same.cloned().unwrap_or_else(|| {
                // The members have changed, so somebody works with the project: wake its previous parts.
                let parts: Vec<_> = old.iter().filter(|p| p.containers.iter().any(|c| ids.contains(c.id.as_str()))).collect();
                parts.iter().for_each(|part| self.ready(part));
                let project = Project::new(&keys, &members, self.now());
                parts.iter().for_each(|part| _ = project.entered.fetch_max(part.entered.load(SeqCst), SeqCst));
                // One that fell asleep healthy is healthy in the new set too. Otherwise compose up, replacing one container,
                // would not start it because of a neighbor Docker has not checked (see mend in src/docker.rs).
                for container in &project.containers {
                    if let Some((woke, healthy)) = self.rest(&container.id) {
                        container.healthy.store(healthy, SeqCst);
                        project.woke.fetch_max(woke, SeqCst);
                    }
                }
                Arc::new(project)
            });
            // Whoever comes through a common web server wakes it. That one may have started later than the project itself.
            if members.iter().any(|member| behind(member, &lobbies)) {
                project.wakeable.store(true, SeqCst);
            }
            for port in members.iter().flat_map(|c| c["Ports"].as_array().into_iter().flatten()) {
                if let Some(port) = port["PublicPort"].as_u64() {
                    map.ports.insert(port as u16, project.clone());
                }
            }
            map.projects.push(project);
        }
        map.projects.sort_by(|a, b| a.name.cmp(&b.name));
        *self.map.write().unwrap_or_else(PoisonError::into_inner) = map;
        // The old project may have fallen asleep while the new list was being made, and nobody is left to wake it now.
        let new = self.all();
        for gone in old.iter().filter(|p| p.asleep.load(SeqCst) && !new.iter().any(|one| Arc::ptr_eq(one, p))) {
            self.ready(gone);
            // Docker does not answer. Then the new projects are asleep instead of the old one, and the next use tries again.
            let heir = |p: &&Arc<Project>| p.containers.iter().any(|c| gone.containers.iter().any(|old| old.id == c.id));
            for project in new.iter().filter(|_| gone.asleep.load(SeqCst)).filter(heir) {
                let held = std::mem::take(&mut *lock(&gone.held));
                lock(&project.held).extend(held);
                project.asleep.store(true, SeqCst);
            }
        }
        // The container that prevents sleep may have appeared when the others were already asleep
        // or falling asleep. Waking can take a while, and this thread opens the ports on the Mac.
        if lock(&self.meddlers).iter().any(|meddler| !before.iter().any(|known| known.id == meddler.id)) {
            let projects = self.clone();
            spawn(move || new.iter().filter(|p| projects.never(p).is_some()).for_each(|p| projects.touch(p)));
        }
    }
}

impl Container {
    fn new(container: &Value) -> Self {
        let (name, labels) = (container_name(container), &container["Labels"]);
        let networks = || container["NetworkSettings"]["Networks"].as_object().into_iter().flatten().map(|(_, network)| network);
        #[cfg(target_os = "macos")]
        let host = vec![crate::net::HOST.into()];
        #[cfg(target_os = "linux")]
        let host =
            networks().flat_map(|network| ["Gateway", "IPv6Gateway"].map(|key| network[key].as_str()?.parse().ok())).flatten().collect();
        Container {
            id: container["Id"].as_str().unwrap_or_default().into(),
            scheduled: on_schedule(labels["com.docker.compose.service"].as_str().unwrap_or(&name)),
            name,
            host,
            addresses: networks()
                .flat_map(|network| {
                    let address = |address: &str, bits: &str, most: u32| {
                        Some((network[address].as_str()?.parse().ok()?, network[bits].as_u64().map_or(most, |bits| most.min(bits as u32))))
                    };
                    [address("IPAddress", "IPPrefixLen", 32), address("GlobalIPv6Address", "GlobalIPv6PrefixLen", 128)]
                })
                .flatten()
                .collect(),
            willing: labels["geckon.sleep"] == "on",
            // Docker before 29 has it only in words: "Up 5 minutes (healthy)", "Up 2 seconds (health: starting)".
            checked: container["Health"]["Status"].as_str().is_some_and(|status| status != "none")
                || container["Status"].as_str().is_some_and(|text| text.contains("health")),
            healthy: AtomicU64::default(),
            by_hand: AtomicBool::default(),
        }
    }

    /// docker exec, geckon wake and a use by name find the project by these, docker rename and a restart change them.
    fn marks(&self) -> (&str, &str, &[(IpAddr, u32)]) {
        (&self.id, &self.name, &self.addresses)
    }
}

impl Project {
    fn new(keys: &BTreeSet<String>, members: &[&Value], now: u64) -> Self {
        let mut containers = Vec::new();
        let (mut wakeable, mut never) = (false, None);
        for member in members {
            let (name, label) = (container_name(member), member["Labels"]["geckon.sleep"].as_str());
            if let Some(app) = member["Image"].as_str().and_then(works_alone).filter(|_| label != Some("on")) {
                never = Some(format!("{app} works on its own, label geckon.sleep=on lets it sleep"));
            }
            for port in member["Ports"].as_array().into_iter().flatten().filter(|p| !p["PublicPort"].is_null()) {
                match port["Type"].as_str() {
                    Some("tcp") => wakeable = true,
                    _ => never = Some(format!("{name} has a UDP port")),
                }
            }
            if member["HostConfig"]["NetworkMode"] == "host" {
                never = Some(format!("{name} uses the host network"));
            }
            if label == Some("off") {
                never = Some("label geckon.sleep=off".to_string());
            }
            containers.push(Container::new(member));
        }
        let mut names: Vec<&str> = keys.iter().filter_map(|key| key.strip_prefix("project:")).collect();
        let compose = !names.is_empty();
        if !compose {
            names = containers.iter().map(|c| c.name.as_str()).collect();
            names.sort();
        }
        let name = names.join("+");
        Project {
            name,
            compose,
            containers,
            never,
            wakeable: AtomicBool::new(wakeable),
            busy: Mutex::default(),
            unwatched: AtomicU64::new(0),
            asleep: AtomicBool::new(false),
            woke: AtomicU64::new(0),
            slept: AtomicU64::new(0),
            dozed: AtomicU64::new(0),
            restless: AtomicU32::new(0),
            used: AtomicU64::new(now),
            entered: AtomicU64::new(0),
            turn: Mutex::new(()),
            behind: Mutex::default(),
            cpu: Mutex::default(),
            held: Mutex::default(),
        }
    }
}

/// Joins the containers of one compose project and the containers that see each other over the network:
/// if only a part falls asleep, the others will not get their answer.
fn group<'a>(list: &'a Value, pairs: &BTreeSet<[String; 2]>, lobbies: &BTreeSet<String>) -> Vec<(BTreeSet<String>, Vec<&'a Value>)> {
    let mut groups: Vec<(BTreeSet<String>, Vec<&Value>)> = Vec::new();
    for container in list.as_array().into_iter().flatten() {
        let id = container["Id"].as_str().unwrap_or_default();
        let mut keys = BTreeSet::from([format!("container:{id}")]);
        keys.extend(pairs.iter().filter(|pair| pair.iter().any(|one| one == id)).map(|pair| format!("pair:{}", pair.join("+"))));
        // docker run --link base: base gets a second name /app/base.
        let names = container["Names"].as_array().into_iter().flatten().filter_map(|name| name.as_str()?.split('/').nth(1));
        keys.extend(names.map(|name| format!("name:{name}")));
        if let Some(project) = container["Labels"]["com.docker.compose.project"].as_str() {
            keys.insert(format!("project:{project}"));
        }
        if let Some(mode) = container["HostConfig"]["NetworkMode"].as_str().filter(|m| m.starts_with("container:")) {
            keys.insert(mode.into());
        }
        let own = |(name, id): &(&str, &str)| !["bridge", "host", "none"].contains(name) && !lobbies.contains(*id);
        keys.extend(networks(container).filter(own).map(|(_, id)| format!("network:{id}")));
        let mut members = vec![container];
        let (linked, rest) = groups.into_iter().partition(|(other, _)| !other.is_disjoint(&keys));
        groups = rest;
        for (other, containers) in linked as Vec<(BTreeSet<String>, Vec<&Value>)> {
            keys.extend(other);
            members.extend(containers);
        }
        groups.push((keys, members));
    }
    groups
}

/// Names of the networks of a container and their numbers.
fn networks(container: &Value) -> impl Iterator<Item = (&str, &str)> {
    let networks = container["NetworkSettings"]["Networks"].as_object().into_iter().flatten();
    networks.map(|(name, network)| (name.as_str(), network["NetworkID"].as_str().unwrap_or(name)))
}

/// On a server one container often lets visitors in to all projects: Traefik, Caddy or nginx on ports 80 and 443. It shares a
/// network with each of them, but that does not make them one project: a sleeping one wakes up when it comes (see
/// src/server/knock.rs). On the Mac nobody would notice that.
fn lobbies(list: &Value) -> impl Iterator<Item = String> {
    let door = |container: &&Value| {
        container["Ports"].as_array().into_iter().flatten().any(|port| [80, 443].iter().any(|number| port["PublicPort"] == *number))
    };
    let all = list.as_array().into_iter().flatten().filter(|_| cfg!(target_os = "linux"));
    all.filter(door).flat_map(networks).map(|(_, id)| id.to_string())
}

/// Whether visitors may come to this container through a common web server. Everybody gets into the default network of Docker
/// without asking, even a program with nothing but a timer that nobody would ever wake. So there it has to declare a port.
fn behind(container: &Value, lobbies: &BTreeSet<String>) -> bool {
    let declares = || container["Ports"].as_array().into_iter().flatten().any(|port| port["Type"] == "tcp");
    networks(container).any(|(name, id)| lobbies.contains(id) && (name != "bridge" || declares()))
}

/// Besides the host network, these are the ones that judge other containers by their health. Docker takes a woken one for
/// unhealthy until its next healthcheck, and the correction from src/docker.rs reaches only programs on the Mac. So Traefik
/// would not let clients in to the woken ones, and autoheal would restart even those asleep.
fn meddlers(list: &Value) -> Vec<Meddler> {
    let all = || list.as_array().into_iter().flatten();
    let socket =
        |mount: &Value| mount["Source"].as_str().is_some_and(|path| path.ends_with("/docker.sock") || path == "/run" || path == "/var/run");
    let holders: Vec<&Value> = all().filter(|one| one["Mounts"].as_array().into_iter().flatten().any(socket)).collect();
    // The socket may belong not to the container itself but to a go-between in its network like docker-socket-proxy. A
    // neighbor in another network is of no use: Traefik of DDEV does not see Docker even if Portainer runs next to it.
    let shared =
        |one: &Value| matches!(one["HostConfig"]["NetworkMode"].as_str(), Some(mode) if mode == "host" || mode.starts_with("container:"));
    let near = |one: &Value, other: &Value| {
        one["Id"] == other["Id"] || shared(one) || shared(other) || networks(one).any(|(_, id)| networks(other).any(|(_, same)| same == id))
    };
    let judge = |one: &Value| {
        let known = |image: &str| ["traefik", "autoheal", "deunhealth", "sablier"].iter().any(|known| image.contains(known));
        one["Image"].as_str().is_some_and(known) && holders.iter().any(|holder| near(one, holder))
    };
    all()
        .filter(|container| container["Labels"]["geckon.sleep"] != "on")
        .filter_map(|container| {
            // On a server we notice whoever comes to a sleeping container, wherever they come from (see src/server/knock.rs).
            let host = cfg!(target_os = "macos") && container["HostConfig"]["NetworkMode"] == "host";
            let id = container["Id"].as_str().unwrap_or_default().into();
            (host || judge(container)).then(|| Meddler { id, name: container_name(container), host })
        })
        .collect()
}

pub fn container_name(container: &Value) -> String {
    container["Names"][0].as_str().unwrap_or("?").trim_start_matches('/').into()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_healthcheck_in_the_list_of_any_docker() {
        let checked = |container: Value| Container::new(&container).checked;
        assert!(checked(json!({ "Health": { "Status": "starting" }, "Status": "Up 5 minutes (Paused)" })));
        for text in ["(healthy)", "(unhealthy)", "(health: starting)"] {
            assert!(checked(json!({ "Status": format!("Up 5 minutes {text}") })), "{text}");
        }
        assert!(!checked(json!({ "Health": { "Status": "none" }, "Status": "Up 5 minutes" })));
    }

    #[test]
    fn a_common_web_server_does_not_make_one_project() {
        let container = |name: &str, project: &str, port: u64, networks: &[&str]| {
            let networks: serde_json::Map<String, Value> =
                networks.iter().map(|name| (name.to_string(), json!({ "NetworkID": name }))).collect();
            json!({
                "Id": name, "Names": [format!("/{name}")], "Labels": { "com.docker.compose.project": project },
                "Ports": [{ "PrivatePort": 80, "PublicPort": port, "Type": "tcp" }], "NetworkSettings": { "Networks": networks },
            })
        };
        let projects = Arc::new(Projects::new(Home(std::env::temp_dir())));
        let groups = |port: Option<u64>| {
            let mut quiet = container("db", "blog", 0, &["blog"]);
            quiet["Ports"] = json!([]);
            let mut hidden = container("site", "blog", 0, &["web", "blog"]);
            hidden["Ports"] = json!([]);
            let door = port.map(|port| container("door", "door", port, &["web"]));
            projects.update(&door.into_iter().chain([container("shop", "shop", 8080, &["other"]), hidden, quiet]).collect());
            let about = |project: &Arc<Project>| (project.name.clone(), project.containers.len(), project.never().is_none());
            projects.all().iter().map(about).collect::<BTreeSet<_>>()
        };
        let project = |name: &str, size: usize| (name.to_string(), size, true);
        assert_eq!(groups(None), BTreeSet::from([project("shop", 1), ("blog".into(), 2, false)]), "nobody could wake the blog yet");
        assert_eq!(groups(Some(8443)), BTreeSet::from([project("shop", 1), project("blog+door", 3)]), "this one is an ordinary neighbour");
        assert_eq!(groups(None), BTreeSet::from([project("shop", 1), ("blog".into(), 2, false)]));
        let together = BTreeSet::from([project("door", 1), project("shop", 1), project("blog", 2)]);
        assert_eq!(groups(Some(443)), together, "a common web server has started later than the blog");
        let blog = projects.find("blog").unwrap();
        blog.asleep.store(true, SeqCst);
        assert_eq!(groups(None), BTreeSet::from([project("shop", 1), project("blog", 2)]), "it is being restarted");
        assert_eq!(groups(Some(443)), together);
        assert!(blog.asleep.load(SeqCst) && Arc::ptr_eq(&blog, &projects.find("blog").unwrap()), "and wakes nobody");
        let mut timer = container("timer", "timer", 0, &["bridge"]);
        timer["Ports"] = json!([]);
        let mut hidden = container("hidden", "hidden", 0, &["bridge"]);
        hidden["Ports"] = json!([{ "PrivatePort": 3000, "Type": "tcp" }]);
        projects.update(&json!([container("door", "door", 80, &["bridge"]), timer, hidden]));
        let sleeps = |name: &str| projects.find(name).unwrap().never().is_none();
        assert_eq!(["door", "timer", "hidden"].map(sleeps), [true, false, true], "nobody would come to a program without ports");
    }
}
