//! The transfer itself. Images go as a stream between two Dockers, volumes through guest/copier in two temporary containers.

use super::*;

/// A program for Linux that reads and assembles a volume (guest/copier/copier.c).
pub(super) const COPIER: &[u8] = include_bytes!("../../guest/copier/copier");
/// This many images with a common base go in one stream. More would be a pity to lose when it breaks off.
const GROUP: usize = 8;

pub(super) struct Import<'a> {
    pub(super) home: &'a Home,
    pub(super) from: Docker,
    pub(super) to: Docker,
    pub(super) arch: String,
    /// An image of the source in which copier runs. It is chosen at the first volume.
    pub(super) carrier: Option<String>,
    /// The same kind of image on our side, made of one file.
    pub(super) own_image: Option<Temporary>,
    pub(super) count: usize,
}

impl Import<'_> {
    pub(super) fn perform(mut self, name: &str, socket: &Path, plan: &Plan) -> Result {
        let began = Instant::now();
        let volumes: Vec<&Volume> = plan.volumes.iter().filter(|volume| volume.skip.is_empty()).collect();
        let images: Vec<&Image> = plan.images.iter().filter(|image| image.skip.is_empty()).collect();
        let total = volumes.len() + images.len();
        let (mut number, mut copied, mut failed) = (0, [0; 2], 0);
        // Volumes first: images can be downloaded again, but the data exists only here.
        for volume in volumes {
            number += 1;
            let mut line = Progress::new(self.home, format!("[{number}/{total}] volume {}", volume.name));
            let result = self.copy_volume(volume, &mut line);
            if line.finish(result) {
                copied[0] += 1;
            } else {
                failed += 1;
                self.check(name)?;
            }
        }
        let mut queue = self.groups(images);
        while let Some(group) = queue.pop() {
            let names = group.images.iter().flat_map(|image| &image.names).map(String::as_str).collect::<Vec<_>>().join(", ");
            let last = number + group.images.len();
            let place = if last == number + 1 { last.to_string() } else { format!("{}-{last}", number + 1) };
            let mut line = Progress::new(self.home, format!("[{place}/{total}] image {names}"));
            let result = self.copy_images(&group, &mut line);
            if result.is_err() && group.images.len() > 1 && self.check(name).is_ok() {
                line.clear(); // one bad image must not get in the way of the others
                queue.extend(group.images.into_iter().rev().map(|image| Group { images: vec![image], platform: group.platform.clone() }));
                continue;
            }
            copied[1] += if result.is_ok() { group.images.len() } else { 0 };
            number = last;
            if !line.finish(result) {
                failed += 1;
                self.check(name)?;
            }
        }

        let (volumes, images) = (plural(copied[0], "volume"), plural(copied[1], "image"));
        say!("\nCopied in {} s: {volumes}, {images}.\n", began.elapsed().as_secs());
        plan.ask_to_stop(name, socket);
        plan.advise(name);
        if failed > 0 {
            return Err(format!("not copied: {failed}. Run the same command again, finished items are not copied twice").into());
        }
        Ok(())
    }

    /// After a failure: if one of the Dockers has died, the rest cannot be copied.
    fn check(&self, source: &str) -> Result {
        let dead = [(&self.from, source), (&self.to, "geckon")].into_iter().find(|(docker, _)| docker.get("/version").is_err());
        dead.map_or(Ok(()), |(_, name)| {
            Err(format!("{name} stopped answering. Restart it and run the same command again, finished items are not copied twice").into())
        })
    }

    /// Images with a common base go in one stream, and common layers are sent once. The first group comes last.
    fn groups<'i>(&self, images: Vec<&'i Image>) -> Vec<Group<'i>> {
        let mut groups: Vec<(String, Group)> = Vec::new();
        for image in images {
            let info = self.from.get(&format!("/images/{}/json", image.id)).unwrap_or_default();
            let (os, arch) = (text(&info["Os"]), text(&info["Architecture"]));
            // Without this Docker looks for its own processor in an image made for another one, and does not find it.
            let platform = if arch == self.arch {
                String::new()
            } else {
                json!({ "os": os, "architecture": arch, "variant": info["Variant"] }).to_string()
            };
            let base = text(&info["RootFS"]["Layers"][0]);
            match groups.iter_mut().find(|(other, group)| other == base && group.platform == platform && group.images.len() < GROUP) {
                Some((_, group)) => group.images.push(image),
                None => groups.push((base.into(), Group { images: vec![image], platform })),
            }
        }
        groups.into_iter().rev().map(|(_, group)| group).collect()
    }

    fn copy_images(&self, group: &Group, line: &mut Progress) -> Result {
        let mut names = Vec::new();
        for image in &group.images {
            if !image.here {
                names.extend(&image.names);
                continue;
            }
            for name in &image.names {
                let (repository, tag) = name.rsplit_once(':').unwrap_or((name, "latest"));
                let path = format!("/images/{}/tag?repo={}&tag={}", image.id, encode(repository), encode(tag));
                self.to.json("POST", &path, &Value::Null)?;
            }
        }
        if names.is_empty() {
            return Ok(());
        }
        line.note("the source is preparing it");
        let mut query: Vec<String> = names.iter().map(|name| format!("names={}", encode(name))).collect();
        if !group.platform.is_empty() {
            query.push(format!("platform={}", encode(&group.platform)));
        }
        let mut source = self.from.stream(&format!("/images/get?{}", query.join("&")))?;
        let target = http::connect(&self.to.socket)?;
        let answer = target.try_clone()?;
        let loaded = listen(&target, move || {
            let mut messages = String::new();
            Answer::new(answer)?.read_to_string(&mut messages)?;
            check_messages(&messages)
        })?;
        if let Err(error) = self.send_images(&mut source, &target, line) {
            cut(&target);
            return Err(error);
        }
        line.note("unpacking");
        hear(loaded)?;
        for name in names {
            self.to.get(&format!("/images/{}/json", encode(name))).map_err(|_| format!("{name} is missing from geckon after loading"))?;
        }
        Ok(())
    }

    fn send_images(&self, source: &mut Answer, target: &UnixStream, line: &mut Progress) -> Result {
        let mut output = BufWriter::with_capacity(BUFFER, target);
        let head = "Host: docker\r\nConnection: close\r\nContent-Type: application/x-tar\r\nTransfer-Encoding: chunked";
        write!(output, "POST {}/images/load?quiet=1 HTTP/1.1\r\n{head}\r\n\r\n", self.to.api)?;
        let mut zeros = 0;
        loop {
            let data = source.fill_buf()?;
            let size = data.len();
            let last = data.iter().rev().take_while(|byte| **byte == 0).count();
            zeros = if last == size { zeros + size } else { last };
            if size == 0 && zeros < 1024 {
                return Err(broken_off()); // a tar archive ends with two empty blocks
            }
            let sent = write!(output, "{size:x}\r\n").and_then(|()| output.write_all(data)).and_then(|()| output.write_all(b"\r\n"));
            if sent.is_err() || size == 0 {
                let _ = output.flush();
                return Ok(()); // if the receiver refused, the reason will be in its answer
            }
            source.consume(size);
            line.add(size)?;
        }
    }

    fn copy_volume(&mut self, volume: &Volume, line: &mut Progress) -> Result {
        let name = &volume.name;
        let create = json!({ "Name": name, "Driver": "local", "DriverOpts": volume.options, "Labels": volume.labels });
        if volume.elsewhere() {
            return self.to.json("POST", "/volumes/create", &create).map(|_| ());
        }
        if !["arm64", "aarch64"].contains(&self.arch.as_str()) {
            return Err("volumes can be copied only from a Docker for Apple silicon".into());
        }
        line.total = volume.size.unwrap_or(0);
        // The subscription comes before the check, so that a container started between them is not lost.
        let filter = json!({ "type": ["volume"], "event": ["mount"], "volume": [name] });
        let mut events = self.from.stream(&format!("/events?filters={}", encode(&filter.to_string())))?;
        let users = writers(&self.from.get("/containers/json")?, name);
        if !users.is_empty() {
            return Err(format!("just taken by running {}", users.join(", ")).into());
        }

        let (_reader, mut source) = self.start_reader(name)?;
        let (staging, mut target) = self.start_writer(name)?;
        let mut complaint = String::new();
        let mut output = BufWriter::with_capacity(BUFFER, target.stream.get_ref().try_clone()?);
        let staged = listen(output.get_ref(), move || Ok((reply(&mut target)?, target)))?;
        let mut refused = false;
        while let Some((kind, mut left)) = frame(&mut source)? {
            if kind == 2 {
                source.by_ref().take(left as u64).read_to_string(&mut complaint)?;
                continue;
            }
            line.add(left)?;
            while left > 0 {
                let part = source.fill_buf()?;
                let part = &part[..part.len().min(left)];
                if part.is_empty() {
                    return Err(broken_off());
                }
                refused = refused || output.write_all(part).is_err(); // copier itself will tell the reason
                left -= part.len();
                let size = part.len();
                source.consume(size);
            }
            if refused {
                break;
            }
        }
        // The reader could have been killed in the middle of a volume, so copier itself reports success.
        if !refused && complaint != "ok\n" {
            return Err(if complaint.is_empty() { broken_off() } else { explain(&complaint).into() });
        }
        let _ = output.flush();
        line.note("writing to disk");
        let (answer, mut target) = hear(staged)?;
        if answer != "staged" {
            return Err(format!("copier: {answer}").into());
        }

        // The list of containers is needed in case the go-between of the other Docker held an event back.
        if changed(&mut events)? || !writers(&self.from.get("/containers/json")?, name).is_empty() {
            return Err("another container started using it during the copy".into());
        }
        let users =
            each(&self.to.get("/containers/json")?).filter(|container| mounts(container, name)).map(container_name).collect::<Vec<_>>();
        if !users.is_empty() {
            return Err(format!("in geckon it is already used by container {}", users.join(", ")).into());
        }
        self.to.json("POST", "/volumes/create", &create)?;
        output.write_all(b"C")?;
        output.flush()?;
        let answer = reply(&mut target)?;
        drop(staging);
        match answer.split(' ').collect::<Vec<_>>()[..] {
            ["ok", files, "0"] => line.result = format!("{files} files"),
            ["ok", files, lost] => line.result = format!("{files} files, xattrs not accepted: {lost}"),
            _ => return Err(format!("copier: {answer}").into()),
        }
        Ok(())
    }

    /// A container at the source that reads a volume.
    fn start_reader(&mut self, volume: &str) -> Result<(Temporary, Answer)> {
        let carriers = match &self.carrier {
            Some(image) => vec![image.clone()],
            None => self.carriers()?,
        };
        let mut problem = "the source has no images, and a volume cannot be read without one. Pull any there, for example alpine".into();
        for image in carriers {
            match self.start(false, &image, json!(["pack"]), &format!("{volume}:/from:ro,nocopy")) {
                Ok(started) => {
                    self.carrier = Some(image);
                    return Ok(started);
                }
                Err(error) => problem = error,
            }
        }
        Err(problem)
    }

    /// Images of the source in which copier can run: first small ones and those without volumes of their own.
    fn carriers(&self) -> Result<Vec<String>> {
        let list = self.from.get("/images/json")?;
        let mut images: Vec<(u64, &str)> = each(&list).map(|image| (image["Size"].as_u64().unwrap_or(0), text(&image["Id"]))).collect();
        images.sort();
        let mut found = Vec::new();
        for (_, id) in images.into_iter().take(20) {
            let Ok(image) = self.from.get(&format!("/images/{id}/json")) else { continue };
            let volumes = image["Config"]["Volumes"].as_object().is_some_and(|volumes| !volumes.is_empty());
            found.push((volumes || text(&image["Architecture"]) != self.arch, id.to_string()));
        }
        found.sort_by_key(|image| image.0); // the order by size is kept
        Ok(found.into_iter().take(5).map(|image| image.1).collect())
    }

    /// A container on our side that assembles the volume `volume` from the stream. Returns the temporary volume too.
    fn start_writer(&mut self, volume: &str) -> Result<((Temporary, Temporary), Answer)> {
        if self.own_image.is_none() {
            let image = Temporary::new(&self.to, OWN_IMAGE.into());
            check_messages(&self.to.send_archive("POST", "/images/create?fromSrc=-&repo=geckon-import&tag=latest")?)?;
            self.own_image = Some(image);
        }
        self.count += 1;
        let staging = format!("geckon-import-{}-{}", std::process::id(), self.count);
        let guard = Temporary::new(&self.to, format!("/volumes/{staging}"));
        let created = self.to.json("POST", "/volumes/create", &json!({ "Name": staging, "Labels": { LABEL: "unfinished" } }))?;
        let root = Path::new(text(&created["Mountpoint"])).ancestors().nth(2).ok_or("no folder with volumes")?;
        let command = json!(["unpack", format!("/volumes/{staging}/_data"), format!("/volumes/{volume}/_data")]);
        let (container, stream) = self.start(true, "geckon-import:latest", command, &format!("{}:/volumes", root.display()))?;
        Ok(((container, guard), stream)) // the container is removed before the volume
    }

    /// Creates a container with copier, connects to it and starts it.
    pub(super) fn start(&mut self, ours: bool, image: &str, command: Value, mount: &str) -> Result<(Temporary, Answer)> {
        self.count += 1;
        let docker = if ours { &self.to } else { &self.from };
        let name = format!("geckon-import-{}-{}", std::process::id(), self.count);
        let container = Temporary::new(docker, format!("/containers/{name}?force=1&v=1"));
        docker.json(
            "POST",
            &format!("/containers/create?name={name}"),
            &json!({
                "Image": image, "Entrypoint": ["/geckon-copier"], "Cmd": command, "User": "0:0", "WorkingDir": "/",
                "Healthcheck": { "Test": ["NONE"] }, "Labels": { LABEL: "unfinished" },
                "OpenStdin": ours, "StdinOnce": ours, "AttachStdin": ours, "AttachStdout": true, "AttachStderr": true,
                // Without LogConfig the contents of the volume would get into the log of the container too.
                "HostConfig": {
                    "Binds": [mount], "AutoRemove": true, "NetworkMode": "none", "LogConfig": { "Type": "none" },
                    "Memory": docker.enough, "MemorySwap": docker.enough,
                },
            }),
        )?;
        if !ours {
            docker.send_archive("PUT", &format!("/containers/{name}/archive?path=/"))?;
        }
        let stream = docker.attach(&name, if ours { "&stdin=1" } else { "" })?;
        container.attached(stream.stream.get_ref());
        docker.json("POST", &format!("/containers/{name}/start"), &Value::Null)?;
        Ok((container, stream))
    }
}

/// Images that go in one stream.
struct Group<'a> {
    images: Vec<&'a Image>,
    /// Empty if the image is for the same processor as Docker itself.
    platform: String,
}

type Listener<T> = JoinHandle<std::result::Result<T, String>>;

/// Listens to the receiver while somebody writes to it. When Docker refuses in the middle, it does not close the
/// connection, and writing to it would hang, so we close it ourselves.
pub(super) fn listen<T: Send + 'static>(stream: &UnixStream, work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<Listener<T>> {
    let stream = stream.try_clone()?;
    Ok(thread::spawn(move || {
        work().map_err(|error| {
            cut(&stream);
            in_words(error).to_string()
        })
    }))
}

/// Breaks the connection. One side at a time: on macOS Both leaves writing open if the peer has closed reading.
fn cut(stream: &UnixStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.shutdown(Shutdown::Read);
}

pub(super) fn hear<T>(listener: Listener<T>) -> Result<T> {
    Ok(listener.join().map_err(|_| "the copy was interrupted")??)
}

/// The next chunk of the container output: 1 is stdout, 2 is stderr, and its length.
pub fn frame(stream: &mut impl BufRead) -> Result<Option<(u8, usize)>> {
    if stream.fill_buf()?.is_empty() {
        return Ok(None);
    }
    let mut head = [0; 8];
    stream.read_exact(&mut head)?;
    let [kind, _, _, _, size @ ..] = head;
    Ok(Some((kind, u32::from_be_bytes(size) as usize)))
}

/// The line that copier answered with.
pub(super) fn reply(stream: &mut Answer) -> Result<String> {
    let (mut answer, mut complaint) = (String::new(), String::new());
    while !answer.ends_with('\n') {
        let Some((kind, size)) = frame(stream)? else { break };
        stream.by_ref().take(size as u64).read_to_string(if kind == 1 { &mut answer } else { &mut complaint })?;
    }
    match (answer.trim(), complaint.as_str()) {
        ("", "") => Err("the copy was interrupted".into()),
        ("", complaint) => Err(explain(complaint).into()),
        (answer, _) => Ok(answer.into()),
    }
}

/// Translates copier's complaint: the Linux error code, the action, the file.
pub(super) fn explain(complaint: &str) -> String {
    let mut words = complaint.trim_end().splitn(3, ' ');
    let code = words.next().and_then(|code| code.parse().ok()).unwrap_or(0);
    let (action, file) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    match (code, action) {
        (28, _) => "the disk of geckon is full, the setting disk_gb makes it larger".to_string(),
        (_, "rename") => already_there(),
        (0, "changed") => format!("file {file} changed while it was read"),
        (0, _) => format!("the data stream is broken ({action})"),
        // Up to 34 the codes of Linux and macOS are the same, except 11.
        (1..=34, _) => format!("{file}: {}", io::Error::from_raw_os_error(code)),
        _ => format!("{file}: Linux error {code} ({action})"),
    }
}

pub(super) fn already_there() -> String {
    "geckon already has this volume, and it is not empty".to_string()
}

/// A broken connection in words, not as a macOS error code.
pub(super) fn in_words(error: Box<dyn std::error::Error>) -> Box<dyn std::error::Error> {
    match error.downcast_ref().map(io::Error::kind) {
        Some(ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::BrokenPipe) => "Docker broke off the connection".into(),
        _ => error,
    }
}

fn broken_off() -> Box<dyn std::error::Error> {
    "the source broke off the transfer".into()
}

/// Has anybody begun to write to the volume since the subscription? Our own container has no right to write.
pub(super) fn changed(events: &mut Answer) -> Result<bool> {
    events.stream.get_ref().set_read_timeout(Some(Duration::from_millis(20)))?;
    let mut line = String::new();
    loop {
        match events.read_line(&mut line) {
            Ok(0) => return Err("the source stopped reporting events".into()),
            Ok(_) if line.contains(r#""read/write":"true""#) => return Ok(true),
            Ok(_) => line.clear(),
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(false),
            Err(error) => return Err(error.into()),
        }
    }
}

/// A tar archive with a single program, copier.
pub(super) fn copier_archive() -> Vec<u8> {
    let mut head = [0; 512];
    let mut field = |at: usize, value: &str| head[at..at + value.len()].copy_from_slice(value.as_bytes());
    field(0, "geckon-copier");
    field(100, "0000755\0");
    field(108, "0000000\0");
    field(116, "0000000\0");
    field(124, &format!("{:011o}\0", COPIER.len()));
    field(136, "00000000000\0");
    field(148, "        0"); // the place of the checksum counts as spaces, then the type: an ordinary file
    field(257, "ustar\x0000");
    let sum: u32 = head.iter().map(|&byte| u32::from(byte)).sum();
    head[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut archive = [&head[..], COPIER].concat();
    archive.resize(archive.len().next_multiple_of(512) + 1024, 0);
    archive
}
