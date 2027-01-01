//! Projects for `geckon status`: lines for the user and JSON for the window.

use super::*;

impl Projects {
    pub fn report(&self) -> String {
        let projects = self.all();
        let sleeping: Vec<_> = projects.iter().filter(|p| p.asleep.load(SeqCst)).cloned().collect();
        let look = (!sleeping.is_empty()).then(|| self.look("usage", &sleeping)).and_then(Result::ok).unwrap_or_default();
        let (mut text, mut total) = (String::new(), 0);
        for project in &projects {
            let state = if project.asleep.load(SeqCst) {
                let swapped: u64 = project.containers.iter().filter_map(|c| look.usage.get(&c.id)).map(|usage| usage[2]).sum();
                total += swapped;
                let time = span(project.rest());
                let memory = match swapped >> 20 {
                    0 => tight(&self.home).map_or(String::new(), |why| format!(", memory kept: {why}")),
                    _ => format!(", {} of its memory is {PLACE}", size(swapped)),
                };
                format!("asleep for {time}{memory}")
            } else if let Some(reason) = self.awake(project) {
                format!("running, stays awake: {reason}")
            } else if let Some(limit) = self.limit() {
                format!("running, sleeps in {}", span(self.left(project, limit)))
            } else {
                "running".to_string()
            };
            let _ = writeln!(text, "project {} - {state}", project.name);
        }
        if total >> 20 > 0 {
            let (count, all, memory) = (sleeping.len(), projects.len(), size(total));
            let _ = writeln!(text, "sleep   {count} of {all} projects asleep, {memory} of their memory is {PLACE}");
        }
        text
    }

    /// Projects for `geckon status --json`, the answer is described in src/status.rs.
    pub fn json(&self) -> Value {
        let (projects, links) = (self.all(), lock(&self.links).clone());
        let look = (!projects.is_empty()).then(|| self.look("usage", &projects)).and_then(Result::ok).unwrap_or_default();
        let links = |kind: &str, name: &str| {
            links[kind].as_array().into_iter().flatten().filter(|link| link["container"] == name).cloned().collect::<Vec<_>>()
        };
        let list = projects.iter().map(|project| {
            let asleep = project.asleep.load(SeqCst);
            let reason = self.awake(project).filter(|_| !asleep);
            let left = self.limit().filter(|_| !asleep && reason.is_none()).map(|limit| self.left(project, limit).as_secs());
            let containers = project.containers.iter().map(|container| {
                let [ticks, memory, swapped] = look.usage.get(&container.id).copied().unwrap_or_default();
                let sites: Vec<_> = links("sites", &container.name).iter().map(|site| site["url"].clone()).collect();
                json!({
                    "id": container.id, "name": container.name, "memory": memory, "on_disk": swapped, "cpu_ms": ticks * 10,
                    "ports": links("ports", &container.name), "sites": sites,
                })
            });
            json!({
                "name": project.name, "compose": project.compose, "asleep_for": asleep.then(|| project.rest().as_secs()),
                "sleeps_in": left, "stays_awake": reason, "containers": containers.collect::<Vec<_>>(),
            })
        });
        let version = env!("CARGO_PKG_VERSION");
        let mut all = json!({ "version": version, "projects": list.collect::<Vec<_>>(), "sites_trouble": lock(&self.links)["trouble"] });
        if cfg!(target_os = "linux") {
            all["certificates"] = lock(&self.links)["certificates"].clone();
        }
        all
    }
}

/// "5 min", "3 h" or "2 d".
pub fn span(time: Duration) -> String {
    match time.as_secs() / 60 {
        0 => "less than a minute".to_string(),
        minutes @ 1..120 => format!("{minutes} min"),
        minutes @ 120..2880 => format!("{} h", minutes / 60),
        minutes => format!("{} days", minutes / 1440),
    }
}

/// "512 MB" or "1.4 GB".
fn size(bytes: u64) -> String {
    match bytes >> 20 {
        mega @ 0..1000 => format!("{mega} MB"),
        mega => {
            let (whole, part) = (mega / 1024, mega % 1024 * 10 / 1024);
            format!("{whole}.{part} GB")
        }
    }
}
