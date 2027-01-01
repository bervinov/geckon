//! What to move: images and volumes of the source that we do not have yet, and the reasons why something stays behind.

use super::*;

pub(super) struct Image {
    pub(super) id: String,
    /// Names that geckon does not have yet.
    pub(super) names: Vec<String>,
    size: u64,
    /// Empty if we copy it, otherwise the reason why not.
    pub(super) skip: String,
    title: String,
    /// geckon already has the image itself, only names are missing.
    pub(super) here: bool,
}

pub(super) struct Volume {
    pub(super) name: String,
    pub(super) size: Option<u64>,
    pub(super) skip: String,
    /// Running containers of the source that write to this volume. With them it is skipped.
    users: Vec<String>,
    pub(super) labels: Value,
    pub(super) options: Value,
}

impl Volume {
    /// The contents are not in Docker but in a Mac folder or on a server: we move only the description.
    pub(super) fn elsewhere(&self) -> bool {
        !text(&self.options["device"]).is_empty()
    }
}

pub(super) struct Plan {
    pub(super) images: Vec<Image>,
    pub(super) volumes: Vec<Volume>,
    /// Images without a name: leftovers of builds.
    unnamed: (usize, u64),
    /// Volumes without a name and the containers they belong to.
    anonymous: Vec<(Option<u64>, String)>,
    /// Commands that bring the compose projects up.
    projects: BTreeMap<String, String>,
    /// Projects whose folders are no longer on the Mac: the volumes are copied, but nothing is left to start them with.
    lost: BTreeMap<String, String>,
    containers: Vec<String>,
    networks: Vec<String>,
}

impl Plan {
    pub(super) fn new(from: &Docker, to: Option<&Docker>, only: &BTreeSet<&str>) -> Result<Plan> {
        let containers = from.get("/containers/json?all=1")?;
        let wanted = |name: &str| only.is_empty() || only.iter().any(|only| is_called(name, only));
        let mut plan = Plan {
            images: Vec::new(),
            volumes: Vec::new(),
            unnamed: (0, 0),
            anonymous: Vec::new(),
            projects: BTreeMap::new(),
            lost: BTreeMap::new(),
            containers: Vec::new(),
            networks: Vec::new(),
        };
        plan.add_images(from, to, &wanted)?;
        plan.add_volumes(from, to, only, &containers)?;
        for container in each(&containers).filter(|container| container["Labels"][LABEL].is_null()) {
            let labels = &container["Labels"];
            match labels["com.docker.compose.project"].as_str() {
                Some(project) => match compose_command(labels) {
                    Some(command) => _ = plan.projects.insert(project.into(), command),
                    None => _ = plan.lost.insert(project.into(), text(&labels["com.docker.compose.project.working_dir"]).into()),
                },
                None => plan.containers.push(format!("{} ({})", container_name(container), text(&container["Image"]))),
            }
        }
        for network in each(&from.get("/networks")?) {
            let name = text(&network["Name"]);
            if !["bridge", "host", "none"].contains(&name) && network["Labels"]["com.docker.compose.network"].is_null() {
                plan.networks.push(network_options(network, &containers) + name);
            }
        }
        Ok(plan)
    }

    fn add_images(&mut self, from: &Docker, to: Option<&Docker>, wanted: &dyn Fn(&str) -> bool) -> Result {
        let mut present: HashMap<String, String> = HashMap::new(); // name -> id
        let mut ids = BTreeSet::new();
        if let Some(to) = to {
            for image in each(&to.get("/images/json")?) {
                ids.insert(text(&image["Id"]).to_string());
                for name in each(&image["RepoTags"]).chain(each(&image["RepoDigests"])) {
                    present.insert(text(name).into(), text(&image["Id"]).into());
                }
            }
        }
        for image in each(&from.get("/images/json")?) {
            let (id, size) = (text(&image["Id"]).to_string(), image["Size"].as_u64().unwrap_or(0));
            let named = |key: &str| each(&image[key]).map(|name| text(name).to_string()).filter(|name| !name.contains("<none>"));
            let mut names: Vec<String> = named("RepoTags").filter(|name| !name.contains('@')).collect();
            if names.is_empty() {
                match named("RepoDigests").next().as_ref() {
                    // Such a name is lost when loading, but the same image can always be downloaded by that name.
                    Some(title) if wanted(title) => {
                        let skip = "pulled by digest, Docker will pull it again".to_string();
                        self.images.push(Image { id, names, size, skip, title: title.clone(), here: false });
                    }
                    Some(_) => {}
                    None => self.unnamed = (self.unnamed.0 + 1, self.unnamed.1 + size),
                }
                continue;
            }
            names.sort();
            names.retain(|name| wanted(name));
            if names.is_empty() {
                continue;
            }
            let (title, mut skip) = (names.join(", "), String::new());
            let mut other = false;
            names.retain(|name| match (to, present.get(name)) {
                (Some(_), Some(there)) if *there == id => false,
                // The id depends on how the image is stored, so when the ids differ we compare the contents.
                (Some(to), Some(_)) => {
                    let same = matches!((contents(from, name), contents(to, name)), (Ok(a), Ok(b)) if a == b);
                    other |= !same;
                    false
                }
                _ => true,
            });
            if names.is_empty() {
                skip = if other {
                    "geckon has another version under this name, keeping it".to_string()
                } else {
                    "already in geckon".to_string()
                };
            }
            let here = ids.contains(&id);
            self.images.push(Image { id, names, size, skip, title, here });
        }
        self.images.sort_by(|a, b| a.title.cmp(&b.title));
        Ok(())
    }

    fn add_volumes(&mut self, from: &Docker, to: Option<&Docker>, only: &BTreeSet<&str>, containers: &Value) -> Result {
        let present = to.map(Docker::volume_sizes).unwrap_or_default();
        let sizes = from.volume_sizes();
        for volume in each(&from.get("/volumes")?["Volumes"]) {
            let name = text(&volume["Name"]).to_string();
            let size = sizes.get(&name).copied();
            let nameless = name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit());
            if nameless && !only.contains(name.as_str()) {
                let owners = each(containers).filter(|container| mounts(container, &name)).map(container_name);
                self.anonymous.push((size, owners.collect::<Vec<_>>().join(", ")));
                continue;
            }
            if !volume["Labels"][LABEL].is_null() || !(only.is_empty() || only.contains(name.as_str())) {
                continue;
            }
            let mut item = Volume {
                users: Vec::new(),
                skip: String::new(),
                labels: volume["Labels"].clone(),
                options: volume["Options"].clone(),
                name,
                size,
            };
            let device = text(&item.options["device"]);
            let driver = text(&volume["Driver"]);
            if driver != "local" {
                item.skip = format!("made by plugin {driver}, copy it by hand");
            } else if text(&item.options["o"]).contains("bind")
                && !["/Users/", "/Volumes/", "/private/", "/tmp/"].iter().any(|on_mac| device.starts_with(on_mac))
            {
                item.skip = format!("it is the folder {device} inside the old VM, copy it by hand");
            } else if present.get(&item.name).is_some_and(|size| *size > 0) {
                item.skip = already_there();
            } else if !item.elsewhere() {
                item.users = writers(containers, &item.name);
                if !item.users.is_empty() {
                    item.skip = format!("in use by running {}", item.users.join(", "));
                }
            }
            self.volumes.push(item);
        }
        self.volumes.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(())
    }

    pub(super) fn has(&self, name: &str) -> bool {
        self.volumes.iter().any(|volume| volume.name == name)
            || self.images.iter().any(|image| image.title.split(", ").any(|title| is_called(title, name)))
    }

    pub(super) fn size(&self) -> u64 {
        let images = self.images.iter().filter(|image| image.skip.is_empty()).map(|image| image.size);
        let volumes = self.volumes.iter().filter(|volume| volume.skip.is_empty()).filter_map(|volume| volume.size);
        images.chain(volumes).sum()
    }

    pub(super) fn show(&self, source: &str, compared: bool) {
        let line = |title: &str, size: Option<u64>, note: &str| say!("  {title:<44} {:>8}  {note}", size.map_or("?".into(), human));
        let sum = |sizes: Vec<Option<u64>>| match sizes.iter().flatten().sum() {
            0 => String::new(),
            size if sizes.contains(&None) => format!(", more than {}", human(size)),
            size => format!(", {}", human(size)),
        };
        let images: Vec<&Image> = self.images.iter().filter(|image| image.skip.is_empty()).collect();
        let size = sum(images.iter().map(|image| Some(image.size)).collect());
        say!("\nImages to copy: {} of {}{size}", images.len(), self.images.len());
        for image in &self.images {
            line(&image.title, Some(image.size), &image.skip);
        }
        let volumes: Vec<&Volume> = self.volumes.iter().filter(|volume| volume.skip.is_empty()).collect();
        let size = sum(volumes.iter().map(|volume| volume.size).collect());
        say!("\nVolumes to copy: {} of {}{size}", volumes.len(), self.volumes.len());
        for volume in &self.volumes {
            let note = if !volume.skip.is_empty() {
                volume.skip.clone()
            } else if volume.elsewhere() {
                "its data is not in Docker, creating the same volume".to_string()
            } else {
                String::new()
            };
            line(&volume.name, volume.size, &note);
        }
        say!();
        if !compared {
            say!("geckon is not running, so I cannot tell what it already has.");
        }
        if self.unnamed.0 > 0 {
            let (images, size) = (plural(self.unnamed.0, "image"), human(self.unnamed.1));
            say!("Not copying {images} without a name, {size}: usually leftovers of builds.");
        }
        let anonymous: Vec<_> = self.anonymous.iter().filter(|volume| volume.0 != Some(0)).collect();
        if !anonymous.is_empty() {
            let owners: Vec<&str> = anonymous.iter().map(|volume| volume.1.as_str()).filter(|owners| !owners.is_empty()).collect();
            let owners = if owners.is_empty() { String::new() } else { format!(" Containers: {}.", owners.join(", ")) };
            let (volumes, size) = (plural(anonymous.len(), "volume"), sum(anonymous.iter().map(|volume| volume.0).collect()));
            say!("Not copying {volumes} without a name{size}: the data stays in {source}.{owners}");
        }
    }

    /// What to stop at the source to move the volumes in use too.
    pub(super) fn ask_to_stop(&self, name: &str, socket: &Path) {
        let users: BTreeSet<&str> = self.volumes.iter().flat_map(|volume| &volume.users).map(String::as_str).collect();
        if users.is_empty() {
            return;
        }
        // The name default depends on DOCKER_HOST, and that may already be geckon.
        let named = name != "default" && !name.contains('/');
        let docker = if named { format!("docker --context {name}") } else { format!("docker -H unix://{}", socket.display()) };
        say!("Volumes in use are skipped: while a container writes, a copy of its database may be incomplete. Stop them and repeat:");
        say!("  {docker} stop {}\n  geckon import {name}\n", users.into_iter().collect::<Vec<_>>().join(" "));
    }

    /// What to do after the import.
    pub(super) fn advise(&self, name: &str) {
        say!("Next: point the docker command to geckon and start the projects, docker compose creates their containers.");
        say!("  geckon use");
        self.projects.values().for_each(|command| say!("  {command}"));
        if self.projects.is_empty() {
            say!("  docker compose up -d");
        } else {
            say!("If a project still runs in {name}, stop it there first: they need the same ports.");
        }
        if name == "orbstack" {
            say!(
                "There are no *.orb.local addresses here. Sites open at *.localhost, geckon status lists them, and a database needs a published port."
            );
        }
        if !self.lost.is_empty() {
            say!(
                "\nThe folders of these projects are not on this Mac. Start them from their compose file and with the same name (docker compose -p):"
            );
            self.lost.iter().for_each(|(project, folder)| say!("  {project} ({folder})"));
        }
        if !self.networks.is_empty() {
            say!("\nNetworks made by hand, create them here too:");
            self.networks.iter().for_each(|network| say!("  docker network create {network}"));
        }
        if !self.containers.is_empty() {
            say!(
                "\nContainers made without compose, create them again with the same docker run or program. What they wrote not to a volume but to themselves is still in {name}:"
            );
            self.containers.iter().for_each(|container| say!("  {container}"));
        }
    }
}

/// An image may be named without a tag too.
pub(super) fn is_called(image: &str, name: &str) -> bool {
    image.strip_prefix(name).is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '@']) && !rest.contains('/'))
}

/// Options of docker network create. We name the addresses only if a container has a fixed one: otherwise new ones will do.
pub(super) fn network_options(network: &Value, containers: &Value) -> String {
    let fixed = |container: &Value| {
        !text(&container["NetworkSettings"]["Networks"][text(&network["Name"])]["IPAMConfig"]["IPv4Address"]).is_empty()
    };
    let mut options = String::new();
    if network["Internal"] == true {
        options += "--internal ";
    }
    if each(containers).any(fixed) {
        for config in each(&network["IPAM"]["Config"]) {
            for (key, field) in [("--subnet", "Subnet"), ("--ip-range", "IPRange"), ("--gateway", "Gateway")] {
                let value = text(&config[field]);
                if !value.is_empty() {
                    options += &format!("{key} {value} ");
                }
            }
        }
    }
    options
}

/// The command that brings the project up. A name not taken from the folder is required: compose finds volumes by it.
pub(super) fn compose_command(labels: &Value) -> Option<String> {
    let label = |key: &str| text(&labels[format!("com.docker.compose.project{key}")]);
    let (name, folder) = (label(""), Path::new(label(".working_dir")));
    let usual: String =
        folder.file_name()?.to_str()?.to_lowercase().chars().filter(|&c| c.is_ascii_alphanumeric() || c == '-' || c == '_').collect();
    let mut command = format!("cd {} && docker compose", quote(folder.to_str()?));
    if name != usual.trim_start_matches(['-', '_']) {
        command += &format!(" -p {name}");
    }
    let files: Vec<&Path> = label(".config_files").split(',').filter(|file| !file.is_empty()).map(Path::new).collect();
    let found_by_itself = |file: &&Path| {
        let name = file.file_stem().unwrap_or_default().to_string_lossy();
        file.parent() == Some(folder) && ["compose", "docker-compose", "compose.override", "docker-compose.override"].contains(&&*name)
    };
    if !files.iter().all(found_by_itself) {
        for file in files {
            command += &format!(" -f {}", quote(&file.strip_prefix(folder).unwrap_or(file).to_string_lossy()));
        }
    }
    // compose finds the usual .env on its own, but with --env-file it no longer reads it.
    let environment: Vec<&Path> = label(".environment_file").split(',').filter(|file| !file.is_empty()).map(Path::new).collect();
    if environment != [folder.join(".env")] {
        for file in environment {
            command += &format!(" --env-file {}", quote(&file.strip_prefix(folder).unwrap_or(file).to_string_lossy()));
        }
    }
    folder.is_dir().then(|| command + " up -d")
}

/// Everything that defines an image, without ids and names.
fn contents(docker: &Docker, name: &str) -> Result<Value> {
    let image = docker.get(&format!("/images/{}/json", encode(name)))?;
    let config =
        |key: &str| Some(image["Config"][key].clone()).filter(|value| !matches!(value, Value::Null) && *value != json!([]) && *value != "");
    let config: Vec<_> = ["Env", "Cmd", "Entrypoint", "WorkingDir", "User", "Labels", "ExposedPorts"].map(config).into();
    Ok(json!([image["RootFS"]["Layers"], image["Architecture"], image["Os"], config]))
}

pub(super) fn mounts(container: &Value, volume: &str) -> bool {
    each(&container["Mounts"]).any(|mount| mount["Type"] == "volume" && mount["Name"] == volume)
}

/// Running containers that can write to the volume.
pub(super) fn writers(containers: &Value, volume: &str) -> Vec<String> {
    let working = |container: &&Value| ["running", "paused", "restarting"].contains(&text(&container["State"]));
    let writes = |container: &&Value| {
        each(&container["Mounts"]).any(|mount| mount["Type"] == "volume" && mount["Name"] == volume && mount["RW"] != false)
    };
    each(containers).filter(working).filter(writes).map(container_name).collect()
}
