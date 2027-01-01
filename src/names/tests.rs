use std::{
    io::Read,
    sync::{
        atomic::{AtomicU16, Ordering::SeqCst},
        mpsc::{Receiver, channel},
    },
};

use super::*;
use crate::{
    https::tests::{enable, visitor},
    net::tests::{ALONE, is_punctual},
    sites::web_port,
    socket,
    talk::Place,
};

#[test]
fn own_names() {
    for (host, name) in [
        ("web.shop.localhost", Some("web.shop")),
        ("WEB.Shop.LocalHost", Some("web.shop")),
        ("web.shop.localhost:8000", Some("web.shop")),
        ("web.shop.localhost.", Some("web.shop")),
        ("web.shop.localhost.:80", Some("web.shop")),
        ("my_app.localhost", Some("my-app")),
        ("localhost", Some("")),
        ("localhost:80", Some("")),
        ("127.0.0.1", Some("")),
        ("127.0.0.1:80", Some("")),
        ("[::1]", Some("")),
        ("[::1]:80", Some("")),
        // A name that is not ours: this is how DNS rebinding looks.
        ("evil.com", None),
        ("evil.com:80", None),
        ("localhost.evil.com", None),
        ("web.shop.localhost.evil.com", None),
        ("shoplocalhost", None),
        (".localhost", None),
        ("192.168.1.5", None),
        ("127.0.0.1.evil.com", None),
        ("[::ffff:7f00:1]", None),
        ("", None),
    ] {
        assert_eq!(own_name(host).as_deref(), name, "{host}");
    }
}

/// Feeds the stream whole, byte by byte, and in two parts with the cut at any place.
fn talk(stream: &str) -> (Option<String>, bool) {
    let feed = |parts: &[&[u8]]| {
        let mut talk = Talk::default();
        let same = parts.iter().all(|part| talk.read(part));
        (talk.host, same)
    };
    let stream = stream.as_bytes();
    let whole = feed(&[stream]);
    assert_eq!(feed(&stream.chunks(1).collect::<Vec<_>>()), whole, "byte by byte");
    for at in 1..stream.len() {
        assert_eq!(feed(&[&stream[..at], &stream[at..]]), whole, "cut at {at}");
    }
    whole
}

const OTHER_NAME: &str = "GET /other HTTP/1.1\r\nHost: b.localhost\r\n\r\n";

#[test]
fn first_name() {
    let host = |stream| talk(stream).0;
    assert_eq!(host("GET / HTTP/1.1\r\nHost: a.localhost\r\n\r\n").as_deref(), Some("a.localhost"));
    assert_eq!(host("GET / HTTP/1.1\r\nhost:a.localhost:80 \r\n\r\n").as_deref(), Some("a.localhost:80"));
    assert_eq!(host("GET / HTTP/1.1\nX: 1\nHOST: a.localhost\n\n").as_deref(), Some("a.localhost"));
    // The name is known before the whole header has come.
    assert_eq!(host("POST / HTTP/1.1\r\nHost: a.localhost\r\nCookie: ").as_deref(), Some("a.localhost"));
    assert_eq!(host("GET / HTTP/1.1\r\nHost: a.local"), None);
    assert_eq!(host("GET / HTTP/1.1\r\nX-Host: a.localhost\r\n\r\n"), None);
    assert_eq!(host("GET / HTTP/1.1\r\n\r\nHost: a.localhost\r\n\r\n"), None);
    assert_eq!(host("PRI * HTTP/2.0\r\n\r\nSM\r\n\r\nHost: a.localhost\r\n"), None);
    assert_eq!(host("\u{16}\u{3}\u{1}\r\nHost: a.localhost\r\n"), None);
}

/// There is no name to wait for any more: this is not HTTP/1 or there is no name in it.
#[test]
fn no_name() {
    let free = |stream: &[u8]| {
        let mut talk = Talk::default();
        talk.read(stream);
        talk.host.is_none() && talk.place == Place::Free
    };
    assert!(free(b"\x16\x03\x01\x02\x00\x01"), "TLS");
    assert!(free(b"PRI * HTTP/2.0\r\n"), "HTTP/2");
    assert!(free(b"GET / HTTP/1.0\r\n\r\n"), "no Host");
    assert!(free(b"hello\r\n"));
    assert!(!free(b"GET / HT"));
    assert!(!free(b"GET / HTTP/1.1\r\n"));
    assert!(!free(b"\r\n"));
}

#[test]
fn same_name() {
    let get = "GET /1 HTTP/1.1\r\nHost: a.localhost\r\n\r\n";
    let fake = OTHER_NAME;
    let size = fake.len();
    let same = |stream: String| talk(&stream).1;

    assert!(same(get.repeat(3)));
    assert!(same(format!("{get}\r\n{get}")), "an extra line break");
    assert!(same(format!("{get}GET /2 HTTP/1.1\r\nHost: A.LOCALHOST\r\n\r\n")), "letter case");
    assert!(same(format!("{get}GET /2 HTTP/1.1\r\nAccept: */*\r\n\r\n")), "without Host");
    assert!(!same(format!("{get}{fake}")));
    assert!(!same(format!("{get}{get}{fake}")));

    // The body of the request looks like a request to another name, but it is only a body.
    let post = format!("POST / HTTP/1.1\r\nHost: a.localhost\r\nContent-Length: {size}\r\n\r\n{fake}");
    assert!(same(format!("{post}{get}")));
    assert!(!same(format!("{post}{fake}")), "after the body");
    assert!(!same(format!("{post}{get}{fake}")), "the second request has no body");
    let zero = "POST / HTTP/1.1\r\nHost: a.localhost\r\nContent-Length: 0\r\n\r\n";
    assert!(!same(format!("{zero}{fake}")), "after an empty body");

    let head = "POST / HTTP/1.1\r\nHost: a.localhost\r\nTransfer-Encoding: gzip, Chunked\r\n\r\n";
    let chunks = format!("{size:x};name=value\r\n{fake}\r\n{size:X}\r\n{fake}\r\n0\r\nTrailer: 1\r\n\r\n");
    assert!(same(format!("{head}{chunks}{get}")));
    assert!(!same(format!("{head}{chunks}{fake}")), "after a body in chunks");
    assert!(!same(format!("{head}{chunks}{get}{fake}")), "the second request has no chunks");

    // After Upgrade it is not HTTP.
    let socket = "GET /ws HTTP/1.1\r\nHost: a.localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
    assert!(same(format!("{socket}{fake}")));
    // Ordinary pages send this header with every request.
    let page = "GET / HTTP/1.1\r\nHost: a.localhost\r\nUpgrade-Insecure-Requests: 1\r\n\r\n";
    assert!(!same(format!("{page}{fake}")));
}

fn container(name: &str, ip: &str, ports: &[(u16, u16)], labels: &[(&str, &str)]) -> Value {
    let ports: Vec<Value> = ports
        .iter()
        .map(|&(inner, outer)| match outer {
            0 => json!({"PrivatePort": inner, "Type": "tcp"}),
            _ => json!({"IP": "0.0.0.0", "PrivatePort": inner, "PublicPort": outer, "Type": "tcp"}),
        })
        .collect();
    let labels: serde_json::Map<String, Value> = labels.iter().map(|&(key, value)| (key.to_string(), value.into())).collect();
    json!({
        "Id": format!("id-{name}"),
        "Names": [format!("/{name}")],
        "Ports": ports,
        "Labels": labels,
        "HostConfig": {"NetworkMode": "bridge"},
        "NetworkSettings": {"Networks": {"bridge": {"IPAddress": ip}}},
    })
}

fn compose(project: &str, service: &str, number: &str, ip: &str, ports: &[(u16, u16)], more: &[(&str, &str)]) -> Value {
    let labels = [
        ("com.docker.compose.project", project),
        ("com.docker.compose.service", service),
        ("com.docker.compose.container-number", number),
        ("com.docker.compose.oneoff", "False"),
    ];
    container(&format!("{project}-{service}-{number}"), ip, ports, &[&labels, more].concat())
}

/// Where the name leads: the container and the address.
fn target(sites: &BTreeMap<String, Site>, name: &str) -> String {
    match sites.get(name) {
        Some(Site { container, address: Ok(address), .. }) => format!("{container} {address}"),
        Some(_) => "not a site".into(),
        None => "unknown".into(),
    }
}

#[test]
fn project_names() {
    let sites = sites(&json!([
        compose("shop", "db", "1", "172.18.0.2", &[(5432, 5432)], &[]),
        compose("shop", "api", "1", "172.18.0.3", &[(8000, 0)], &[]),
        compose("shop", "web", "2", "172.18.0.5", &[(3000, 0)], &[]),
        compose("shop", "web", "10", "172.18.0.6", &[(3000, 0)], &[]),
        compose("shop", "web", "1", "172.18.0.4", &[(3000, 0)], &[]),
        container("nginx", "172.17.0.2", &[(80, 0)], &[]),
        container("My_App.v2", "172.17.0.3", &[(9000, 0)], &[]),
    ]));
    assert_eq!(target(&sites, "web.shop"), "shop-web-1 172.18.0.4:3000");
    assert_eq!(target(&sites, "api.shop"), "shop-api-1 172.18.0.3:8000");
    assert_eq!(target(&sites, "shop"), "shop-web-1 172.18.0.4:3000");
    assert_eq!(target(&sites, "shop-web-2"), "shop-web-2 172.18.0.5:3000");
    assert_eq!(target(&sites, "db.shop"), "not a site");
    assert_eq!(target(&sites, "nginx"), "nginx 172.17.0.2:80");
    assert_eq!(target(&sites, "my-app.v2"), "My_App.v2 172.17.0.3:9000");
    assert_eq!(target(&sites, "other"), "unknown");
    let shown: Vec<&str> = listed(&sites).map(|(name, _)| name).collect();
    assert_eq!(shown, ["api.shop", "my-app.v2", "nginx", "shop", "shop-web-10", "shop-web-2", "web.shop"]);
}

#[test]
fn subdomains() {
    let sites =
        sites(&json!([compose("shop", "web", "1", "172.18.0.2", &[(80, 0)], &[]), container("nginx", "172.17.0.2", &[(80, 0)], &[]),]));
    let container = |name| find(&sites, name).map(|site| site.container.as_str());
    assert_eq!(container("a.b.web.shop"), Some("shop-web-1"));
    assert_eq!(container("a.nginx"), Some("nginx"));
    // A misspelled service name must not lead to the main site.
    assert_eq!(container("wbe.shop"), None);
    assert_eq!(container("ashop"), None);
    assert_eq!(container(""), None);
}

#[test]
fn main_site() {
    type Service<'a> = (&'a str, &'a [(u16, u16)], &'a [(&'a str, &'a str)]); // name, ports, labels
    let main = |services: &[Service]| {
        let list: Vec<Value> = services
            .iter()
            .enumerate()
            .map(|(i, (name, ports, labels))| compose("shop", name, "1", &format!("172.18.0.{}", i + 2), ports, labels))
            .collect();
        target(&sites(&json!(list)), "shop").split(' ').next().unwrap().to_string()
    };
    let order: [u16; 6] = [80, 3000, 5173, 8000, 8080, 1234];
    for (i, &better) in order.iter().enumerate() {
        for &worse in &order[i + 1..] {
            assert_eq!(main(&[("a", &[(worse, 1000)], &[]), ("z", &[(better, 0)], &[])]), "shop-z-1", "{better} {worse}");
        }
    }
    // With equal ports, the one opened on the Mac wins, and then the one whose number there is smaller.
    assert_eq!(main(&[("admin", &[(80, 0)], &[]), ("site", &[(80, 8080)], &[])]), "shop-site-1");
    assert_eq!(main(&[("admin", &[(80, 8081)], &[]), ("site", &[(80, 8080)], &[])]), "shop-site-1");
    assert_eq!(main(&[("b", &[(80, 0)], &[]), ("a", &[(80, 0)], &[])]), "shop-a-1");
    // The label names the port, but does not make the site the main one.
    assert_eq!(main(&[("mail", &[(1025, 0), (8025, 0)], &[("geckon.port", "8025")]), ("web", &[(80, 0)], &[])]), "shop-web-1");
    assert_eq!(main(&[("db", &[(5432, 0)], &[]), ("odd", &[(7000, 0)], &[])]), "shop-odd-1");
    assert_eq!(main(&[("db", &[(5432, 0)], &[])]), "not");
}

#[test]
fn clashes() {
    let all = sites(&json!([
        compose("shop", "web", "1", "172.18.0.2", &[(80, 0)], &[]),
        container("shop", "172.17.0.2", &[(80, 0)], &[]),
        container("web.shop", "172.17.0.3", &[(80, 0)], &[]),
        compose("web.shop", "x", "1", "172.19.0.2", &[(80, 0)], &[]),
        container("db", "172.17.0.4", &[(5432, 0)], &[]),
        compose("db", "admin", "1", "172.20.0.2", &[(80, 0)], &[]),
    ]));
    assert_eq!(target(&all, "shop"), "shop 172.17.0.2:80", "a container matters more than a project");
    assert_eq!(target(&all, "web.shop"), "web.shop 172.17.0.3:80", "a container matters more than a service and a project");
    assert_eq!(target(&all, "db"), "db-admin-1 172.20.0.2:80", "the container has no site, but the project has one");

    // A stopped first copy has no address, and a one-off command is never a site.
    let mut run = compose("shop", "web", "1", "172.18.0.9", &[(80, 0)], &[]);
    run["Labels"]["com.docker.compose.oneoff"] = "True".into();
    run["Names"] = json!(["/shop-web-run-1"]);
    let copies =
        sites(&json!([run, compose("shop", "web", "1", "", &[(80, 0)], &[]), compose("shop", "web", "2", "172.18.0.3", &[(80, 0)], &[]),]));
    assert_eq!(target(&copies, "web.shop"), "shop-web-2 172.18.0.3:80");
    assert_eq!(target(&copies, "shop"), "shop-web-2 172.18.0.3:80");
    assert_eq!(target(&copies, "shop-web-run-1"), "shop-web-run-1 172.18.0.9:80");
}

#[test]
fn web_ports() {
    let port = |ports: &[(u16, u16)], labels: &[(&str, &str)]| web_port(&container("c", "", ports, labels)).ok();
    assert_eq!(port(&[(7000, 0)], &[]), Some(7000), "the only one");
    assert_eq!(port(&[(7000, 0), (80, 0)], &[]), Some(80));
    assert_eq!(port(&[(8080, 0), (3000, 0), (8000, 0)], &[]), Some(3000));
    assert_eq!(port(&[(8080, 0), (8000, 0)], &[]), Some(8000));
    assert_eq!(port(&[(5173, 5173), (24678, 24678)], &[]), Some(5173));
    assert_eq!(port(&[(80, 0), (443, 0)], &[]), Some(80));
    assert_eq!(port(&[(1025, 0), (8025, 0)], &[]), Some(8025), "mail is not a site");
    assert_eq!(port(&[(5432, 5432)], &[]), None, "a database is not a site");
    // Ports opened on the Mac take precedence over those declared in the image.
    assert_eq!(port(&[(80, 0), (3000, 3000)], &[]), Some(3000));
    assert_eq!(port(&[(15671, 0), (15672, 15672), (5672, 5672)], &[]), Some(15672));
    assert_eq!(port(&[(80, 0), (443, 8443)], &[]), Some(80), "HTTPS will not do");
    assert_eq!(port(&[(7000, 0), (7001, 0)], &[]), None, "unclear");
    assert_eq!(port(&[], &[]), None);
    // The label takes precedence over everything and works even without a declared port.
    assert_eq!(port(&[(80, 0)], &[("geckon.port", "7001")]), Some(7001));
    assert_eq!(port(&[], &[("geckon.port", " 5432 ")]), Some(5432));
    for label in ["off", "0", "70000", "", "-1"] {
        assert_eq!(port(&[(80, 0)], &[("geckon.port", label)]), None, "{label}");
    }
    let udp = json!({"Names": ["/dns"], "Ports": [{"PrivatePort": 80, "Type": "udp"}]});
    assert!(web_port(&udp).is_err(), "UDP is not a site");
}

#[test]
fn addresses() {
    let mut app = container("app", "", &[], &[("geckon.port", "8080")]);
    app["HostConfig"]["NetworkMode"] = "container:id-vpn".into();
    app["NetworkSettings"]["Networks"] = json!({});
    let mut host = app.clone();
    host["Names"] = json!(["/host"]);
    host["HostConfig"]["NetworkMode"] = "host".into();
    host["NetworkSettings"]["Networks"] = json!({"host": {"IPAddress": ""}});
    let mut alone = app.clone();
    alone["Names"] = json!(["/alone"]);
    alone["HostConfig"]["NetworkMode"] = "none".into();
    let mut two = container("two", "", &[(80, 0)], &[]);
    two["NetworkSettings"]["Networks"] = json!({"a": {"IPAddress": ""}, "b": {"IPAddress": "172.20.0.2"}});
    let all = sites(&json!([app, host, alone, two, container("vpn", "172.18.0.7", &[], &[])]));
    assert_eq!(target(&all, "app"), "app 172.18.0.7:8080");
    assert_eq!(target(&all, "host"), "host 192.168.127.2:8080");
    assert_eq!(target(&all, "alone"), "not a site");
    assert_eq!(target(&all, "two"), "two 172.20.0.2:80");
}

/// Addresses on a port of our own, the other end of the link to the VM and the connections it has not taken yet.
fn names_on(port: u16) -> (Arc<Names>, UnixStream, Receiver<TcpStream>) {
    names_in(Home(std::env::temp_dir().join("geckon-no-such-folder")), 0, port)
}

fn names_in(home: Home, secure: u16, port: u16) -> (Arc<Names>, UnixStream, Receiver<TcpStream>) {
    let (near, far) = UnixStream::pair().unwrap();
    let (flying, landed) = channel();
    let network = Arc::new(Mutex::new((near, channel().1)));
    let mut names = Names::new(&home, network, flying, Arc::new(Projects::new(home.clone())));
    (names.gates[0].port, names.gates[1].port) = (secure, port);
    (Arc::new(names), far, landed)
}

/// A port that is not among those macOS gives to the connections of other tests, nor that of a test like this one.
fn quiet() -> TcpListener {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let from = 20000 + (std::process::id() % 2000 * 10) as u16 + NEXT.fetch_add(1, SeqCst);
    (from..).step_by(10).find_map(|port| TcpListener::bind(("127.0.0.1", port)).ok()).unwrap()
}

#[test]
fn takes_and_yields_the_port() {
    let _alone = ALONE.lock();
    let other = quiet();
    let port = other.local_addr().unwrap().port();
    let (names, ..) = names_on(port);
    let list = json!([container("c", "172.17.0.2", &[(80, 0)], &[])]);
    let free = || TcpListener::bind(("127.0.0.1", port)).is_ok();
    let owner = "owner".to_string();
    let link = format!("http://c.localhost:{port} c\n");

    let (busy, again) = names.update(&list, |_| None);
    assert!(again && !busy.contains(&link) && busy.contains(&port.to_string()), "{busy}");
    drop(other);
    assert_eq!(names.update(&list, |_| None), (busy, true), "the program may simply have restarted");
    assert!(free());
    assert_eq!(names.json(), [Value::Null; 0], "the port is closed, there are no addresses");
    let (text, again) = names.update(&list, |_| None);
    assert!(!again && text.ends_with(&link), "{text}");
    assert_eq!(names.json(), [json!({ "container": "c", "url": format!("http://c.localhost:{port}") })]);
    assert!(!free());

    let (text, again) = names.update(&list, |_| Some(&owner));
    assert!(!again && !text.contains(&link) && text.contains("owner"), "{text}");
    assert!(free(), "the container needs the port more");
    assert!(names.update(&list, |_| None).0.ends_with(&link) && !free(), "after a container there is no need to wait");
    assert_eq!(names.update(&json!([]), |_| None), (String::new(), false));
    assert!(free(), "without addresses the port is not needed");

    let (names, ..) = names_on(0);
    assert_eq!(names.update(&list, |_| None), (String::new(), false));
    assert!(lock(&names.gates[1].listener).is_none(), "names_port=0 turns it off");
}

/// See door_is_punctual in net/tests.rs.
#[test]
fn port_is_punctual() {
    let _alone = ALONE.lock();
    let (names, ..) = names_on(quiet().local_addr().unwrap().port());
    assert!(!names.update(&json!([container("c", "172.17.0.2", &[(80, 0)], &[])]), |_| None).1);
    is_punctual("names");
}

#[test]
fn hands_over_the_connection() {
    let _alone = ALONE.lock();
    let port = quiet().local_addr().unwrap().port();
    let (names, mut far, landed) = names_on(port);
    assert!(!names.update(&json!([container("c", "172.17.0.2", &[(3000, 0)], &[])]), |_| None).1);
    let ask = |host: &str, from: &str| {
        let mut client = TcpStream::connect((from, port)).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        // The header comes in parts.
        for part in ["GET / HT", "TP/1.1\r\nHost: ", host, "\r\n\r\n"] {
            client.write_all(part.as_bytes()).unwrap();
            thread::sleep(Duration::from_millis(5));
        }
        client
    };
    let status = |host: &str| {
        let mut text = String::new();
        ask(host, "::1").read_to_string(&mut text).unwrap();
        (text[9..12].to_string(), text.contains("http://c.localhost"))
    };
    assert_eq!(status("evil.com"), ("421".into(), false), "a site from the internet must not learn even the list");
    assert_eq!(status("x.localhost"), ("404".into(), true));
    assert_eq!(status("localhost"), ("404".into(), true));

    let mut client = ask("c.localhost", "127.0.0.1");
    let mut message = [0; 8];
    far.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    far.read_exact(&mut message).unwrap();
    assert_eq!(message, [net::JOIN, 0, 11, 184, 172, 17, 0, 2]);
    // Until the virtual machine has answered, the connection is open on our side too, and the request is untouched.
    let mut kept = landed.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut request = [0; 37];
    kept.read_exact(&mut request).unwrap();
    assert_eq!(&request, b"GET / HTTP/1.1\r\nHost: c.localhost\r\n\r\n");
    kept.write_all(b"answer").unwrap();
    kept.shutdown(Shutdown::Write).unwrap(); // closing is not enough: the copy nobody took is still in the kernel
    let mut answer = String::new();
    client.read_to_string(&mut answer).unwrap();
    assert_eq!(answer, "answer");
}

/// Each request gets a header, the rest is untouched, however the stream is cut.
#[test]
fn adds_a_header() {
    let get = "GET /1 HTTP/1.1\r\nHost: a.localhost\r\n\r\n";
    let post = format!("POST / HTTP/1.1\r\nHost: a.localhost\r\nContent-Length: {}\r\n\r\n{get}", get.len());
    let chunks = format!("POST / HTTP/1.1\r\nHost: a.localhost\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{get}\r\n0\r\n\r\n", get.len());
    let socket = format!("GET /2 HTTP/1.1\r\nHost: a.localhost\r\nUpgrade: websocket\r\n\r\n{get}");
    let marked = |request: &str| request.replacen("HTTP/1.1\r\n", "HTTP/1.1\r\nX: 1\r\n", 1);
    let requests = [get, &post, "\r\n", &chunks, get, &socket];
    let (stream, wanted) = (requests.concat(), requests.map(marked).concat());
    let copied = |parts: &[&[u8]]| {
        let (mut talk, mut to) = (Talk::default(), Vec::new());
        assert!(parts.iter().all(|part| talk.copy(part, |line| [line, b"X: 1\r\n"].concat(), &mut to)));
        String::from_utf8(to).unwrap()
    };
    let stream = stream.as_bytes();
    assert_eq!(copied(&[stream]), wanted);
    assert_eq!(copied(&stream.chunks(1).collect::<Vec<_>>()), wanted, "byte by byte");
    for at in 1..stream.len() {
        assert_eq!(copied(&[&stream[..at], &stream[at..]]), wanted, "cut at {at}");
    }
    let foreign = format!("{get}{OTHER_NAME}");
    assert!(!Talk::default().copy(foreign.as_bytes(), <[u8]>::to_vec, &mut Vec::new()));
}

#[test]
fn decrypts_https() {
    let _alone = ALONE.lock();
    let port = quiet().local_addr().unwrap().port();
    let folder = std::env::temp_dir().join(format!("geckon-secure-{}", std::process::id()));
    let home = enable(&folder);
    let (certificate, key) = (Authority::load(&home).unwrap().certificate, home.https_key());
    let (names, mut far, landed) = names_in(home, port, 0);
    let list = json!([container("c", "172.17.0.2", &[(3000, 0)], &[])]);
    assert_eq!(names.update(&list, |_| None), (format!("site    https://c.localhost:{port} c\n"), false));
    assert_eq!(names.json(), [json!({ "container": "c", "url": format!("https://c.localhost:{port}") })]);
    far.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

    let ask = |greeted: &str, host: &str| {
        let client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut client = rustls::StreamOwned::new(visitor(&*certificate, greeted), client);
        for part in ["GET / HT", "TP/1.1\r\nHost: ", host, "\r\n\r\n"] {
            client.write_all(part.as_bytes())?;
        }
        Ok::<_, std::io::Error>(client)
    };
    let status = |greeted, host| {
        let mut text = String::new();
        ask(greeted, host).unwrap().read_to_string(&mut text).unwrap(); // the client also waits for TLS to say goodbye
        text[9..12].to_string()
    };
    assert_eq!(status("x.localhost", "x.localhost"), "404");
    assert_eq!(status("c.localhost", "evil.com"), "421");
    assert_eq!(status("a.localhost", "c.localhost"), "421", "the certificate is for another name");
    assert!(ask("evil.com", "c.localhost").and_then(|mut client| client.read(&mut [0; 9])).is_err());

    let mut arrive = |host| {
        let client = ask("c.localhost", host).unwrap();
        let mut message = [0; 8];
        far.read_exact(&mut message).unwrap();
        assert_eq!(message, [net::JOIN, 0, 11, 184, 172, 17, 0, 2]);
        let mut kept = landed.recv_timeout(Duration::from_secs(5)).unwrap();
        kept.set_nonblocking(false).unwrap();
        kept.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        kept.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut request = vec![0; 52 + host.len()];
        kept.read_exact(&mut request).unwrap();
        assert_eq!(String::from_utf8(request).unwrap(), format!("GET / HTTP/1.1\r\nX-Forwarded-Proto: https\r\nHost: {host}\r\n\r\n"));
        (client, kept)
    };
    let (mut client, mut kept) = arrive("C.localhost:443");
    // A lot of data both ways: further on it goes in pieces.
    let data: Vec<u8> = (0..3_000_000u32).map(|n| (n.wrapping_mul(n) >> 7) as u8).collect();
    let (sent, echo) = (
        data.clone(),
        thread::spawn(move || {
            let mut got = vec![0; 3_000_000];
            kept.read_exact(&mut got).unwrap();
            kept.write_all(&got).unwrap();
            kept.shutdown(Shutdown::Write).unwrap();
            kept
        }),
    );
    client.write_all(&sent).unwrap();
    let mut answer = Vec::new();
    client.read_to_end(&mut answer).unwrap();
    assert!(answer == data, "{} bytes came", answer.len());
    drop(echo.join());

    // The container broke off its answer. The client must see a break, not an end.
    let (mut client, mut kept) = arrive("c.localhost");
    kept.write_all(b"half").unwrap();
    let mut half = [0; 4];
    client.read_exact(&mut half).unwrap();
    socket::sever(&kept);
    assert_eq!(unsafe { libc::disconnectx(kept.as_raw_fd(), 0, 0) }, 0); // closing is not enough, see above
    let end = client.read(&mut [0; 9]);
    assert!(end.is_err(), "{end:?}");
    // And when the client itself is still writing at that time.
    let (mut client, mut kept) = arrive("c.localhost");
    kept.write_all(b"half").unwrap();
    let cut = thread::spawn(move || {
        kept.read_exact(&mut vec![0; 300_000]).unwrap();
        socket::sever(&kept);
        assert_eq!(unsafe { libc::disconnectx(kept.as_raw_fd(), 0, 0) }, 0);
    });
    let _ = client.write_all(&data);
    cut.join().unwrap();
    let end = client.read_to_end(&mut Vec::new());
    assert!(end.is_err(), "{end:?}");

    // The client has said goodbye and then sent something more: for the container this is an ordinary end.
    let (mut client, mut kept) = arrive("c.localhost");
    let mut last = Vec::new();
    client.conn.send_close_notify();
    client.conn.write_tls(&mut last).unwrap();
    last.extend([0; 20_000]);
    client.sock.write_all(&last).unwrap();
    assert_eq!(kept.read(&mut [0; 9]).unwrap(), 0);

    // The client left in the middle of an answer.
    let (client, mut kept) = arrive("c.localhost");
    socket::sever(&client.sock);
    drop(client);
    let gone = loop {
        if let Err(error) = kept.write_all(&data) {
            break error.kind();
        }
    };
    assert_ne!(gone, std::io::ErrorKind::WouldBlock, "the container did not learn that the client is gone");

    std::fs::remove_file(key).unwrap();
    assert_eq!(names.update(&list, |_| None), (String::new(), false));
    assert!(TcpListener::bind(("127.0.0.1", port)).is_ok(), "https is turned off, the port is free");
    std::fs::remove_dir_all(folder).unwrap();
}
