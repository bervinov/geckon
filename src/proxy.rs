//! The proxy from the macOS settings. Docker and containers do not know about it: their connections to ports 80 and
//! 443 are moved to it here, on the Mac side. So it can be on 127.0.0.1 of the Mac itself, and the settings can change
//! on the go. macOS decides if an address needs a proxy and which one: exceptions and PAC scripts are as in Safari.

use std::{
    collections::HashMap,
    ffi::c_void,
    fmt::Display,
    io::{Error, ErrorKind, Read, Result, Write},
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs},
    os::fd::OwnedFd,
    ptr::{null, null_mut},
    sync::{Arc, LazyLock, Mutex, PoisonError, RwLock},
    thread,
    time::{Duration, Instant},
};

use rustls::server::Acceptor;

use crate::{
    apple::{Object, Ref, UTF8, array, each, integer, number, same, string, text},
    carry::{CLIENT, SERVER, carry, pair, peek},
    der::base64,
    lan, net, socket,
    talk::Talk,
    text::{note, tame},
    threads::lock,
};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: Ref;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFRetain(object: Ref) -> Ref;
    fn CFDictionaryCreateMutable(allocator: Ref, capacity: isize, keys: *const c_void, values: *const c_void) -> Ref;
    fn CFDictionaryCreateMutableCopy(allocator: Ref, capacity: isize, from: Ref) -> Ref;
    fn CFDictionaryGetValue(dictionary: Ref, key: Ref) -> Ref;
    fn CFDictionarySetValue(dictionary: Ref, key: Ref, value: Ref);
    fn CFURLCreateWithBytes(allocator: Ref, text: *const u8, size: isize, encoding: u32, base: Ref) -> Ref;
    fn CFURLGetString(url: Ref) -> Ref;
    fn CFRunLoopGetCurrent() -> Ref;
    fn CFRunLoopAddSource(runloop: Ref, source: Ref, mode: Ref);
    fn CFRunLoopSourceInvalidate(source: Ref);
    fn CFRunLoopRun();
    fn CFRunLoopRunInMode(mode: Ref, seconds: f64, once: u8) -> i32;
    fn CFRunLoopStop(runloop: Ref);
}

#[link(name = "CFNetwork", kind = "framework")]
unsafe extern "C" {
    static kCFProxyTypeKey: Ref;
    static kCFProxyHostNameKey: Ref;
    static kCFProxyPortNumberKey: Ref;
    static kCFProxyUsernameKey: Ref;
    static kCFProxyPasswordKey: Ref;
    static kCFProxyAutoConfigurationURLKey: Ref;
    static kCFProxyTypeNone: Ref;
    static kCFProxyTypeHTTP: Ref;
    static kCFProxyTypeHTTPS: Ref;
    static kCFProxyTypeSOCKS: Ref;
    static kCFProxyTypeAutoConfigurationURL: Ref;
    fn CFNetworkCopyProxiesForURL(url: Ref, settings: Ref) -> Ref;
    fn CFNetworkExecuteProxyAutoConfigurationURL(
        script: Ref,
        url: Ref,
        done: extern "C" fn(*mut c_void, Ref, Ref),
        context: *const Context,
    ) -> Ref;
}

#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCDynamicStoreCreate(allocator: Ref, name: Ref, changed: extern "C" fn(Ref, Ref, *mut c_void), context: *const c_void) -> Ref;
    fn SCDynamicStoreKeyCreateProxies(allocator: Ref) -> Ref;
    fn SCDynamicStoreSetNotificationKeys(store: Ref, keys: Ref, patterns: Ref) -> u8;
    fn SCDynamicStoreCreateRunLoopSource(allocator: Ref, store: Ref, order: isize) -> Ref;
    fn SCDynamicStoreCopyProxies(store: Ref) -> Ref;
}

/// CFStreamClientContext.
#[repr(C)]
struct Context {
    version: isize,
    info: *mut c_void,
    retain: Ref,
    release: Ref,
    describe: Ref,
}

/// The settings by which we decide where to go.
struct Settings {
    /// The way macOS gives them.
    system: Object,
    /// The name and password from the proxy setting. Those in a macOS keychain cannot be read without asking the user.
    login: Option<String>,
    /// When the PAC script was silent. Outside the company its address is often silent, we cannot wait each time.
    lost: Mutex<Option<Instant>>,
}

/// None: nobody needs a proxy.
static SETTINGS: RwLock<Option<Arc<Settings>>> = RwLock::new(None);

/// How long we wait for the answer of a proxy and for the first words of a client.
const PATIENCE: Duration = Duration::from_secs(20);

/// How long we wait for the PAC script, and how long we leave it alone if it was silent. But if it refused at
/// once, we ask it the next time too: a Mac that has just woken up has no network yet, it comes in seconds.
const SCRIPT: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 20 });
const REST: Duration = Duration::from_secs(60);

/// This many connections at once: each has its own thread, and macOS gives a program only a few thousand of them.
const MANY: usize = if cfg!(test) { 20 } else { 1000 };
/// The error when there are already that many.
pub const BUSY: i32 = libc::EBUSY;

/// Addresses for examples (RFC 5737), real networks do not have them. Names that only the proxy knows get them.
const NOWHERE: [u8; 3] = [198, 51, 100];

/// The proxy to connect to.
#[derive(Clone, Debug, PartialEq)]
struct Server {
    socks: bool,
    host: String,
    port: u16,
    /// name:password
    login: Option<String>,
}

impl Server {
    /// The header with the name and password.
    fn pass(&self) -> String {
        self.login.as_ref().map(|login| format!("Proxy-Authorization: Basic {}\r\n", base64(login.as_bytes()))).unwrap_or_default()
    }
}

/// Is the setting proxy valid: off, on (macOS decides) or the address of a proxy.
pub fn understood(choice: &str) -> bool {
    matches!(choice, "on" | "off") || server(choice).is_some()
}

/// Follows the settings of macOS, unless `choice`, the setting proxy, says otherwise.
pub fn install(choice: Option<String>) {
    if choice.as_deref() == Some("off") {
        return;
    }
    // SAFETY: the objects live as long as the thread, and macOS calls `changed` in it too, from CFRunLoopRun.
    let _ = thread::Builder::new().name("proxy".into()).spawn(move || unsafe {
        if let Some(server) = choice.as_deref().and_then(server) {
            return renew(chosen(&Object(SCDynamicStoreCopyProxies(null())), &server), server.login);
        }
        extern "C" fn changed(store: Ref, _keys: Ref, _info: *mut c_void) {
            // SAFETY: `store` is alive, the thread proxy holds it.
            renew(Object(unsafe { SCDynamicStoreCopyProxies(store) }), None);
        }
        let store = Object(SCDynamicStoreCreate(null(), text("geckon").0, changed, null()));
        if store.0.is_null() {
            return;
        }
        let key = Object(SCDynamicStoreKeyCreateProxies(null()));
        SCDynamicStoreSetNotificationKeys(store.0, array(&[key]).0, null());
        let source = Object(SCDynamicStoreCreateRunLoopSource(null(), store.0, 0));
        CFRunLoopAddSource(CFRunLoopGetCurrent(), source.0, kCFRunLoopDefaultMode);
        changed(store.0, null(), null_mut()); // after the subscription: this way no change between them is missed
        CFRunLoopRun();
    });
}

fn renew(system: Object, login: Option<String>) {
    // SAFETY: `system` is a dictionary: null is sorted out before (`needed`). integer checks what is behind the key.
    let on = |key: &str| unsafe { integer(CFDictionaryGetValue(system.0, text(key).0)) == Some(1) };
    let kinds = ["HTTPEnable", "HTTPSEnable", "SOCKSEnable", "ProxyAutoConfigEnable", "ProxyAutoDiscoveryEnable"];
    let needed = !system.0.is_null() && kinds.into_iter().any(on);
    *SETTINGS.write().unwrap_or_else(PoisonError::into_inner) = needed.then(|| Settings { system, login, lost: Mutex::default() }.into());
}

/// The proxy is set in geckon. Exceptions still come from macOS.
fn chosen(system: &Object, server: &Server) -> Object {
    // SAFETY: `system` is a dictionary or nothing. The new dictionary retains everything put into it.
    let settings = Object(unsafe {
        match system.0.is_null() {
            true => {
                CFDictionaryCreateMutable(null(), 0, &raw const kCFTypeDictionaryKeyCallBacks, &raw const kCFTypeDictionaryValueCallBacks)
            }
            false => CFDictionaryCreateMutableCopy(null(), 0, system.0),
        }
    });
    // SAFETY: the dictionary is ours and may be changed, and it retains the key and the value itself.
    let set = |key: &str, value: Object| unsafe { CFDictionarySetValue(settings.0, text(key).0, value.0) };
    for kind in ["HTTP", "HTTPS", "SOCKS"] {
        set(&format!("{kind}Enable"), number(i32::from(server.socks == (kind == "SOCKS"))));
        set(&format!("{kind}Proxy"), text(&server.host));
        set(&format!("{kind}Port"), number(server.port.into()));
    }
    ["ProxyAutoConfigEnable", "ProxyAutoDiscoveryEnable"].into_iter().for_each(|key| set(key, number(0)));
    settings
}

/// The address of a proxy from the setting: [http://|socks5://][name:password@]address:port.
fn server(address: &str) -> Option<Server> {
    let (scheme, rest) = address.split_once("://").unwrap_or(("http", address));
    let (login, place) = rest.rsplit_once('@').map_or((None, rest), |(login, place)| (Some(login.to_string()), place));
    let (host, port) = place.trim_end_matches('/').rsplit_once(':')?;
    let host = host.trim_matches(['[', ']']);
    // https:// here would mean that one speaks TLS with the proxy itself too, and we cannot do that.
    let known = matches!(scheme, "http" | "socks" | "socks5" | "socks5h") && !host.is_empty();
    known.then_some(Server { socks: scheme.starts_with("socks"), host: host.into(), port: port.parse().ok()?, login })
}

fn settings() -> Option<Arc<Settings>> {
    SETTINGS.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Is there a proxy for anybody at all.
pub fn active() -> bool {
    settings().is_some()
}

/// An address for a name that macOS has not found. In strict networks only the proxy knows outside names. It gets the
/// name from us, we from the first words of the client, but without an address it says nothing. None: no proxy needed.
pub fn stand_in(name: &str) -> Option<[u8; 4]> {
    settings().and_then(|settings| address(&settings, name))
}

fn address(settings: &Settings, name: &str) -> Option<[u8; 4]> {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    // There are no names of one word or with these endings outside.
    if matches!(name.rsplit_once('.')?.1, "arpa" | "internal" | "invalid" | "local" | "localhost" | "test") {
        return None;
    }
    let ([a, b, c], sum) = (NOWHERE, name.bytes().fold(0, |sum: u32, byte| sum * 31 % 254 + u32::from(byte)));
    let proxied = ways(settings, &format!("https://{name}/"))[0].as_ref().is_some_and(|server| !inside(server));
    proxied.then_some([a, b, c, (sum % 254 + 1) as u8])
}

/// A connection where we are on the other end instead of `to`: where to go becomes clear from the first words
/// of the client. None: no proxy is needed. A proxy usually does not pass other ports, they go straight.
pub fn open(to: &SocketAddr) -> Option<Result<OwnedFd>> {
    let nowhere = matches!(to.ip(), IpAddr::V4(ip) if ip.octets().starts_with(&NOWHERE));
    let refused = || nowhere.then(|| Err(ErrorKind::ConnectionRefused.into()));
    let secure = match to.port() {
        80 | 443 if !to.ip().is_loopback() => to.port() == 443,
        _ => return refused(),
    };
    let (Some(settings), to) = (settings(), *to) else { return refused() };
    static ALL: LazyLock<Arc<()>> = LazyLock::new(Arc::default);
    let one = ALL.clone();
    if Arc::strong_count(&one) > MANY + 1 {
        return Some(Err(Error::from_raw_os_error(BUSY))); // Linux will try again
    }
    Some(pair().and_then(|(ours, theirs)| {
        // The stack is larger than usual: Apple's libraries work here.
        thread::Builder::new().stack_size(512 << 10).spawn(move || {
            let _one = one;
            serve(theirs, to, secure, &settings)
        })?;
        Ok(ours.into())
    }))
}

/// Whether the proxy lives in a container of this same virtual machine.
fn inside(server: &Server) -> bool {
    let here = |ip: IpAddr| ip.is_loopback() || lan::address() == Some(ip);
    net::ours(server.port) && (server.host == "localhost" || server.host.parse().is_ok_and(here))
}

/// A container sees only that the connection broke, so we log the reason, the same one at most once an hour: programs
/// retry without end. The words of the proxy come from outside.
fn failure(place: &str, error: impl Display) -> Error {
    const HOUR: Duration = Duration::from_secs(3600);
    static SAID: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Mutex::default);
    let text = tame(&format!("{place}: {error}"));
    let mut said = lock(&SAID);
    said.retain(|_, at| at.elapsed() < HOUR);
    if said.len() < 1000 && said.insert(text.clone(), Instant::now()).is_none() {
        note(&format!("proxy {text}"));
    }
    Error::other(text)
}

fn serve(client: TcpStream, to: SocketAddr, secure: bool, settings: &Settings) -> Result<()> {
    socket::sever(&client); // an ordinary end instead of a break would mean that the server answered with nothing
    client.set_nonblocking(false)?;
    client.set_read_timeout(Some(PATIENCE))?;
    let straight = |client| {
        let site = TcpStream::connect_timeout(&to, PATIENCE).map_err(|error| failure(&to.to_string(), error))?;
        carry(client, site, Default::default(), pass)
    };
    let name = match peek(&client, if secure { tls_name } else { http_name }) {
        Ok(Some(name)) => name,
        Ok(None) if secure => to.ip().to_string(),
        Ok(None) => return straight(client),
        Err(error) if error.kind() == ErrorKind::WouldBlock => to.ip().to_string(), // silent, waits for the server
        Err(error) => return Err(error),
    };
    // The Host header may have a port too.
    let host = name.rsplit_once(':').filter(|(_, port)| port.parse::<u16>().is_ok()).map_or(&*name, |(host, _)| host);
    let mut trouble = Error::from(ErrorKind::NotFound);
    for way in ways(settings, &format!("{}://{host}/", if secure { "https" } else { "http" })) {
        // The proxy needs no proxy for itself: a client may know about it and come straight to it.
        let Some(server) = way.filter(|server| server.host != host) else { return straight(client) };
        let place = format!("{}:{}", server.host, server.port);
        // Connections of a proxy in a container come here too: sent through it they would come back to it, without end.
        if inside(&server) {
            failure(&place, "it runs in a container itself, so containers connect without it".to_string());
            return straight(client);
        }
        let mut proxy = match reach(&server) {
            Ok(proxy) => proxy,
            Err(error) => {
                trouble = failure(&place, error);
                continue; // macOS lists the spare ones in order
            }
        };
        if !server.socks && !secure {
            let mut talk = Talk::default();
            return carry(client, proxy, Default::default(), |from, data, out| match from {
                SERVER => pass(from, data, out),
                _ if talk.copy(data, |line| whole(line, &name, &server), &mut out[SERVER]) => Ok(false),
                _ => Err(failure(&place, format!("{name} and another name in one connection"))),
            });
        }
        let enter = if server.socks { socks } else { tunnel };
        enter(&mut proxy, &server, host, to.port()).map_err(|error| failure(&place, format!("{host}: {error}")))?;
        return carry(client, proxy, Default::default(), pass);
    }
    Err(trouble)
}

/// Passes on as it is.
fn pass(from: usize, data: &[u8], out: &mut [Vec<u8>; 2]) -> Result<bool> {
    out[if from == CLIENT { SERVER } else { CLIENT }].extend(data);
    Ok(false)
}

/// The name from a TLS handshake. Some(None): there is no name, None: wait for more.
fn tls_name(mut head: &[u8]) -> Option<Option<String>> {
    let mut acceptor = Acceptor::default();
    while !head.is_empty() && acceptor.read_tls(&mut head).is_ok() {}
    match acceptor.accept() {
        Ok(None) => None,
        Ok(Some(accepted)) => Some(accepted.client_hello().server_name().map(Into::into)),
        Err(_) => Some(None),
    }
}

/// The name from an HTTP request. Some(None): the client does not speak HTTP, or speaks to a proxy itself, at its address.
fn http_name(head: &[u8]) -> Option<Option<String>> {
    let target = head.split(|&byte| byte == b' ').nth(1);
    if target.is_some_and(|target| !target.starts_with(b"/")) {
        return Some(None);
    }
    let mut talk = Talk::default();
    talk.read(head);
    (talk.host.is_some() || talk.free()).then_some(talk.host)
}

/// The first line of a request the way a proxy needs it, with the full address.
fn whole(line: &[u8], name: &str, server: &Server) -> Vec<u8> {
    let at = line.iter().position(|&byte| byte == b' ').map_or(0, |space| space + 1);
    [&line[..at], b"http://", name.as_bytes(), &line[at..], server.pass().as_bytes()].concat()
}

fn reach(server: &Server) -> Result<TcpStream> {
    let mut last = Error::from(ErrorKind::NotFound);
    for address in (server.host.as_str(), server.port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, PATIENCE) {
            Ok(proxy) => {
                proxy.set_read_timeout(Some(PATIENCE))?;
                proxy.set_nodelay(true)?;
                return Ok(proxy);
            }
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// Asks an HTTP proxy to connect us with `host`.
fn tunnel(proxy: &mut TcpStream, server: &Server, host: &str, port: u16) -> Result<()> {
    write!(proxy, "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n{}\r\n", server.pass())?;
    let (mut answer, mut byte) = (Vec::new(), [0]);
    // Byte by byte: data from the server itself may follow at once.
    while !answer.ends_with(b"\r\n\r\n") {
        if answer.len() == 16 << 10 {
            return Err(ErrorKind::InvalidData.into());
        }
        proxy.read_exact(&mut byte)?;
        answer.push(byte[0]);
    }
    let line = String::from_utf8_lossy(answer.split(|&byte| byte == b'\r').next().unwrap_or_default()).into_owned();
    match line.split(' ').nth(1).is_some_and(|code| code.starts_with('2')) {
        true => Ok(()),
        false => Err(Error::other(line)),
    }
}

/// The same for SOCKS5 (RFC 1928 and 1929). The name goes as it is: only the proxy may be able to find its address.
fn socks(proxy: &mut TcpStream, server: &Server, host: &str, port: u16) -> Result<()> {
    let refused = |code: u8| Error::other(format!("SOCKS {code}"));
    let sized = |text: &str| Ok::<_, Error>([&[u8::try_from(text.len()).map_err(Error::other)?], text.as_bytes()].concat());
    let method = if server.login.is_some() { 2 } else { 0 };
    proxy.write_all(&[5, 1, method])?;
    let mut answer = [0; 2];
    proxy.read_exact(&mut answer)?;
    if answer != [5, method] {
        return Err(refused(answer[1]));
    }
    if let Some((name, password)) = server.login.as_ref().and_then(|login| login.split_once(':')) {
        proxy.write_all(&[&[1][..], &sized(name)?, &sized(password)?].concat())?;
        proxy.read_exact(&mut answer)?;
        if answer[1] != 0 {
            return Err(refused(answer[1]));
        }
    }
    proxy.write_all(&[&[5, 1, 0, 3][..], &sized(host)?, &port.to_be_bytes()].concat())?;
    let mut head = [0; 4];
    proxy.read_exact(&mut head)?;
    if head[1] != 0 {
        return Err(refused(head[1]));
    }
    // The address from which the proxy went out to the network, and the port.
    let size = match head[3] {
        1 => 4,
        4 => 16,
        _ => {
            let mut size = [0];
            proxy.read_exact(&mut size)?;
            size[0].into()
        }
    };
    proxy.read_exact(&mut vec![0; size + 2])
}

/// Which proxies the Mac would use for this address, in order. None: it goes straight there.
fn ways(settings: &Settings, address: &str) -> Vec<Option<Server>> {
    let mut ways = Vec::new();
    // SAFETY: the address length is correct, `renew` keeps no null settings. The objects live until the block ends.
    unsafe {
        let url = Object(CFURLCreateWithBytes(null(), address.as_ptr(), address.len() as isize, UTF8, null()));
        if !url.0.is_null() {
            collect(&Object(CFNetworkCopyProxiesForURL(url.0, settings.system.0)), url.0, settings, &mut ways);
        }
    }
    if ways.is_empty() { vec![None] } else { ways }
}

unsafe fn collect(list: &Object, url: Ref, settings: &Settings, ways: &mut Vec<Option<Server>>) {
    // SAFETY: `list` lives until the function ends, it has dictionaries with keys from
    // CFNetwork. What kind the values are is checked by same, string and integer.
    unsafe {
        for one in each(list) {
            let value = |key| CFDictionaryGetValue(one, key);
            let is = |kind| same(value(kCFProxyTypeKey), kind);
            if is(kCFProxyTypeAutoConfigurationURL) {
                let lost = || lock(&settings.lost);
                let ask = |lost: &mut Option<Instant>| match lost {
                    Some(since) if since.elapsed() < REST => false,
                    Some(since) => {
                        *since = Instant::now(); // one asks again, and the rest go straight while it waits
                        true
                    }
                    None => true,
                };
                if ask(&mut lost()) {
                    let (place, asked) = (value(kCFProxyAutoConfigurationURLKey), Instant::now());
                    collect(&script(place, url), url, settings, ways);
                    *lost() = (ways.is_empty() && asked.elapsed() > SCRIPT / 2).then(Instant::now);
                    if !ways.is_empty() {
                        return; // the rest of the list is what to do without the script
                    }
                    failure(
                        &string(CFURLGetString(place)).unwrap_or_default(),
                        "the script did not answer, connecting directly".to_string(),
                    );
                }
            } else if is(kCFProxyTypeNone) {
                ways.push(None);
            } else if is(kCFProxyTypeHTTP) || is(kCFProxyTypeHTTPS) || is(kCFProxyTypeSOCKS) {
                let login = string(value(kCFProxyUsernameKey)).zip(string(value(kCFProxyPasswordKey)));
                ways.extend(string(value(kCFProxyHostNameKey)).map(|host| {
                    Some(Server {
                        socks: is(kCFProxyTypeSOCKS),
                        host,
                        port: integer(value(kCFProxyPortNumberKey)).and_then(|port| port.try_into().ok()).unwrap_or(80),
                        login: login.map(|(name, password)| format!("{name}:{password}")).or_else(|| settings.login.clone()),
                    })
                }));
            }
        }
    }
}

/// The answer of a PAC script for an address. macOS downloads and runs it and remembers what it downloaded: in the test
/// below, three downloads for two dozen questions. If that fails, the list is empty and we go straight, like macOS.
fn script(place: Ref, url: Ref) -> Object {
    extern "C" fn done(list: *mut c_void, answer: Ref, _error: Ref) {
        // SAFETY: `list` is a variable in script. It is still there: script is now waiting in
        // CFRunLoopRunInMode, and then calls CFRunLoopSourceInvalidate, and after that we are not called.
        unsafe {
            if !answer.is_null() {
                *list.cast::<Ref>() = CFRetain(answer);
            }
            CFRunLoopStop(CFRunLoopGetCurrent());
        }
    }
    let mut list: Ref = null();
    let context = Context { version: 0, info: (&raw mut list).cast(), retain: null(), release: null(), describe: null() };
    // SAFETY: `list` and `context` live as long as `done` may be called: until CFRunLoopSourceInvalidate.
    unsafe {
        let source = Object(CFNetworkExecuteProxyAutoConfigurationURL(place, url, done, &context));
        if !source.0.is_null() {
            CFRunLoopAddSource(CFRunLoopGetCurrent(), source.0, kCFRunLoopDefaultMode);
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, SCRIPT.as_secs_f64(), 0);
            CFRunLoopSourceInvalidate(source.0);
        }
    }
    Object(list)
}

#[cfg(test)]
pub mod tests {
    use std::{
        net::{Shutdown, TcpListener},
        sync::{
            MutexGuard,
            atomic::{AtomicUsize, Ordering::SeqCst},
        },
    };

    use super::*;
    use crate::https::tests::visitor;

    /// Turns the proxy on for the whole program while the result lives: all the tests share its one set of settings.
    pub fn through(address: &str) -> impl Drop + use<> {
        static ONE: Mutex<()> = Mutex::new(());
        struct Off(#[allow(dead_code)] MutexGuard<'static, ()>);
        impl Drop for Off {
            fn drop(&mut self) {
                *SETTINGS.write().unwrap_or_else(PoisonError::into_inner) = None;
            }
        }
        let one = Off(lock(&ONE));
        *SETTINGS.write().unwrap_or_else(PoisonError::into_inner) = (!address.is_empty()).then(|| settings(address).into());
        one
    }

    /// macOS settings with exceptions and, if needed, with a script.
    fn system(more: &[(&str, Object)]) -> Object {
        let settings = chosen(&Object(null()), &server("127.0.0.1:1").unwrap());
        let except = array(&["*.corp", "intra", "10.0.0.0/8"].map(text));
        unsafe { CFDictionarySetValue(settings.0, text("ExceptionsList").0, except.0) };
        for (key, value) in more {
            unsafe { CFDictionarySetValue(settings.0, text(key).0, value.0) };
        }
        settings
    }

    fn settings(address: &str) -> Settings {
        let server = server(address).unwrap();
        Settings { system: chosen(&system(&[]), &server), login: server.login, lost: Mutex::default() }
    }

    #[test]
    fn addresses() {
        let is = |address: &str, socks, host: &str, port, login: Option<&str>| {
            let wanted = Server { socks, host: host.into(), port, login: login.map(Into::into) };
            assert_eq!(server(address), Some(wanted), "{address}");
        };
        is("proxy.corp:3128", false, "proxy.corp", 3128, None);
        is("http://127.0.0.1:8080/", false, "127.0.0.1", 8080, None);
        is("http://me:p@ss:1@proxy:80", false, "proxy", 80, Some("me:p@ss:1"));
        is("socks5://[::1]:1080", true, "::1", 1080, None);
        for bad in ["", "proxy", "proxy:x", "http://:80", "ftp://proxy:21", "https://proxy:443", "on"] {
            assert_eq!(server(bad), None, "{bad}");
        }
    }

    #[test]
    fn macos_chooses_the_way() {
        let http = Server { socks: false, host: "proxy.test".into(), port: 3128, login: Some("a:b".into()) };
        let through = |settings: &Settings, address: &str| ways(settings, address);
        let settings_http = settings("a:b@proxy.test:3128");
        for address in ["http://example.com/", "https://example.com/", "http://1.2.3.4/", "https://corp/"] {
            assert_eq!(through(&settings_http, address), [Some(http.clone())], "{address}");
        }
        for address in ["http://db.corp/", "https://git.db.corp/", "http://intra/", "https://10.1.2.3/"] {
            assert_eq!(through(&settings_http, address), [None], "an exception {address}");
        }
        let socks = Server { socks: true, host: "proxy.test".into(), port: 1080, login: None };
        assert_eq!(through(&settings("socks5://proxy.test:1080"), "https://example.com/"), [Some(socks)]);
    }

    #[test]
    fn stands_in_only_for_the_proxy() {
        let _off = through("");
        let settings = settings("proxy.test:3128");
        let given = |name| address(&settings, name);
        assert!(given("registry-1.docker.io.").is_some_and(|address| address.starts_with(&NOWHERE)));
        assert_eq!(given("Example.COM."), given("example.com."));
        assert_ne!(given("a.example.com."), given("b.example.com."));
        for near in ["db.", "git.corp.", "metadata.google.internal.", "printer.local.", "1.0.0.127.in-addr.arpa."] {
            assert_eq!(given(near), None, "{near}");
        }
        // There is no such name, and the proxy is off by now: a refusal at once, not in a minute.
        for port in [80, 443, 5432] {
            assert!(open(&SocketAddr::from(([198, 51, 100, 7], port))).unwrap().is_err(), "{port}");
        }
        assert!(open(&"1.2.3.4:443".parse().unwrap()).is_none());
    }

    /// macOS downloads and runs the PAC script.
    #[test]
    fn script_chooses_the_way() {
        let door = TcpListener::bind("127.0.0.1:0").unwrap();
        let place = format!("http://{}/proxy.pac", door.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(0));
        let count = asked.clone();
        thread::spawn(move || {
            let script = "function FindProxyForURL(url, host) { return host == 'far.test' ? 'PROXY p.test:8080; SOCKS s.test:1080; DIRECT' : 'DIRECT' }";
            for mut client in door.incoming().flatten() {
                let _ = client.read(&mut [0; 4096]);
                *count.lock().unwrap() += 1;
                let _ = write!(
                    client,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-ns-proxy-autoconfig\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{script}",
                    script.len()
                );
            }
        });
        let off = ["HTTPEnable", "HTTPSEnable"].map(|key| (key, number(0)));
        let system = system(&[("ProxyAutoConfigEnable", number(1)), ("ProxyAutoConfigURLString", text(&place))]);
        off.iter().for_each(|(key, value)| unsafe { CFDictionarySetValue(system.0, text(key).0, value.0) });
        let settings = Settings { system, login: None, lost: Mutex::new(Instant::now().checked_sub(REST)) }; // it was silent then
        let server = |socks, host: &str, port| Some(Server { socks, host: host.into(), port, login: None });
        assert_eq!(ways(&settings, "https://far.test/"), [server(false, "p.test", 8080), server(true, "s.test", 1080), None]);
        assert_eq!(ways(&settings, "http://near.test/"), [None]);
        (0..20).for_each(|n| _ = ways(&settings, &format!("https://{n}.test/")));
        assert!(*asked.lock().unwrap() < 10, "macOS downloads the script for every connection");
        assert!(settings.lost.lock().unwrap().is_none());
    }

    /// The server with the script is silent: we wait once, then go straight. If it refuses, we ask again next time.
    #[test]
    fn silent_script_is_left_alone() {
        let scripted = |address: String| {
            let system = system(&[("ProxyAutoConfigEnable", number(1)), ("ProxyAutoConfigURLString", text(&format!("http://{address}/")))]);
            ["HTTPEnable", "HTTPSEnable"].iter().for_each(|key| unsafe { CFDictionarySetValue(system.0, text(key).0, number(0).0) });
            let settings = Settings { system, login: None, lost: Mutex::default() };
            assert_eq!(ways(&settings, "https://far.test/"), [None]);
            settings
        };
        assert!(scripted("127.0.0.1:1".into()).lost.lock().unwrap().is_none());
        let door = TcpListener::bind("127.0.0.1:0").unwrap(); // one can connect to it, but there will be no answer
        let settings = scripted(door.local_addr().unwrap().to_string());
        let again = Instant::now();
        assert_eq!(ways(&settings, "https://near.test/"), [None]);
        assert!(again.elapsed() < SCRIPT / 2, "the silent script is asked again");
        *settings.lost.lock().unwrap() = Instant::now().checked_sub(REST);
        let ask = || (Instant::now(), ways(&settings, "https://far.test/")).0.elapsed() > SCRIPT / 2;
        let waited = thread::scope(|scope| [(); 3].map(|()| scope.spawn(ask)).map(|one| u8::from(one.join().unwrap())));
        assert_eq!(waited.iter().sum::<u8>(), 1, "after a minute only one has to wait");
    }

    #[test]
    fn names_from_the_first_words() {
        let mut hello = Vec::new();
        visitor(None, "web.example.com").write_tls(&mut hello).unwrap();
        assert_eq!(tls_name(&hello), Some(Some("web.example.com".into())));
        for size in 0..hello.len() {
            assert_eq!(tls_name(&hello[..size]), None, "{size}");
        }
        assert_eq!(tls_name(b"SSH-2.0-OpenSSH_10.0\r\n"), Some(None));
        assert_eq!(http_name(b"GET / HTTP/1.1\r\nHost: a.test:80\r\n"), Some(Some("a.test:80".into())));
        assert_eq!(http_name(b"GET / HTTP/1.1\r\nHost: a.te"), None);
        for own in [
            "CONNECT a.test:443 HTTP/1.1\r\nHost: a.test:443\r\n",
            "GET http://a.test/ HTTP/1.1\r\nHost: a.test\r\n",
            "GET / HTTP/1.0\r\n\r\n",
        ] {
            assert_eq!(http_name(own.as_bytes()), Some(None), "{own}");
        }
    }

    fn replace(data: &[u8], what: &[u8], with: &[u8]) -> Vec<u8> {
        match data.windows(what.len()).position(|part| part == what) {
            Some(at) => [&data[..at], with, &replace(&data[at + what.len()..], what, with)].concat(),
            None => data.to_vec(),
        }
    }

    /// The client says `first`, the proxy reads `wanted` and says `answer`. Returns what reached the client and how it ended.
    fn visit(address: &str, secure: bool, talk: &[(&[u8], &[u8])], first: &[u8]) -> (Vec<u8>, Result<usize>) {
        let door = TcpListener::bind("127.0.0.1:0").unwrap();
        let place = door.local_addr().unwrap();
        let settings = settings(&address.replace("PROXY", &place.to_string()));
        let (ours, theirs) = pair().unwrap();
        ours.set_nonblocking(false).unwrap();
        ours.set_read_timeout(Some(PATIENCE)).unwrap();
        thread::scope(|scope| {
            scope.spawn(|| serve(theirs, place, secure, &settings));
            scope.spawn(|| {
                if talk.is_empty() {
                    return;
                }
                let (mut proxy, _) = door.accept().unwrap();
                proxy.set_read_timeout(Some(PATIENCE)).unwrap();
                for (wanted, answer) in talk {
                    // The port is known only here: in HTTP it is in digits, in SOCKS in two bytes.
                    let port = if wanted[0] == 5 { place.port().to_be_bytes().to_vec() } else { place.port().to_string().into_bytes() };
                    let wanted = replace(wanted, b"PORT", &port);
                    let mut got = vec![0; wanted.len()];
                    proxy.read_exact(&mut got).unwrap();
                    assert_eq!(String::from_utf8_lossy(&got), String::from_utf8_lossy(&wanted));
                    proxy.write_all(answer).unwrap();
                }
            });
            (&ours).write_all(first).unwrap();
            let mut got = Vec::new();
            let end = (&ours).read_to_end(&mut got);
            let _ = ours.shutdown(Shutdown::Write); // macOS does not carry out Both after the end of the other side
            (got, end)
        })
    }

    #[test]
    fn goes_through_the_proxy() {
        let request = b"GET /a?b HTTP/1.1\r\nHost: far.test\r\n\r\nPOST / HTTP/1.1\r\nHost: far.test\r\nContent-Length: 4\r\n\r\nGET ";
        let whole = b"GET http://far.test/a?b HTTP/1.1\r\nHost: far.test\r\n\r\nPOST http://far.test/ HTTP/1.1\r\nHost: far.test\r\nContent-Length: 4\r\n\r\nGET ";
        assert_eq!(visit("PROXY", false, &[(whole, b"HTTP/1.1 200 OK")], request).0, b"HTTP/1.1 200 OK");
        let login = b"GET http://far.test/ HTTP/1.1\r\nProxy-Authorization: Basic bWU6cGFzcw==\r\nHost: far.test\r\n\r\n";
        assert_eq!(visit("me:pass@PROXY", false, &[(login, b"ok")], b"GET / HTTP/1.1\r\nHost: far.test\r\n\r\n").0, b"ok");
        let near = b"GET / HTTP/1.1\r\nHost: db.corp\r\n\r\n";
        assert_eq!(visit("127.0.0.1:1", false, &[(near, b"near")], near).0, b"near", "an exception goes straight to the server");
        let own = b"CONNECT far.test:443 HTTP/1.1\r\nHost: far.test:443\r\n\r\n";
        assert_eq!(visit("127.0.0.1:1", false, &[(own, b"200")], own).0, b"200", "the client talks to the proxy itself");

        let mut hello = Vec::new();
        visitor(None, "far.test").write_tls(&mut hello).unwrap();
        // In this check the server is in the same place as the proxy, so it has the same port and not 443.
        let (got, end) = visit(
            "PROXY",
            true,
            &[
                (b"CONNECT far.test:PORT HTTP/1.1\r\nHost: far.test:PORT\r\n\r\n", b"HTTP/1.1 200 Connected\r\nX: 1\r\n\r\nhello"),
                (&hello, b"!"),
            ],
            &hello,
        );
        assert_eq!((&got[..], end.is_ok()), (&b"hello!"[..], true));
        let connect = b"CONNECT far.test:PORT HTTP/1.1\r\nHost: far.test:PORT\r\nProxy-Authorization: Basic YTpi\r\n\r\n";
        let (got, end) = visit("a:b@PROXY", true, &[(connect, b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\nno")], &hello);
        assert!(got.is_empty() && end.is_err(), "the proxy refused: the client sees a break, not an end");
        let greeting: &[(&[u8], &[u8])] = &[
            (b"\x05\x01\x02", b"\x05\x02"),
            (b"\x01\x01a\x01b", b"\x01\x00"),
            (b"\x05\x01\x00\x03\x08far.testPORT", b"\x05\x00\x00\x01\x01\x02\x03\x04\x00\x50"),
            (&hello, b"through socks"),
        ];
        assert_eq!(visit("socks5://a:b@PROXY", true, greeting, &hello).0, b"through socks");
        let (got, end) = visit(
            "socks5://PROXY",
            true,
            &[(b"\x05\x01\x00", b"\x05\x00"), (b"\x05\x01\x00\x03\x08far.testPORT", b"\x05\x05\x00\x01\x00\x00\x00\x00\x00\x00")],
            &hello,
        );
        assert!(got.is_empty() && end.is_err(), "SOCKS refused");
        let (got, end) = visit("127.0.0.1:1", true, &[], &hello);
        assert!(got.is_empty() && end.is_err(), "the proxy is gone: the client sees a break, not an end");
    }

    /// A proxy in a container, such as mitmproxy or a VPN. It goes to the real server through the same network as all.
    #[test]
    fn a_proxy_in_a_container_is_not_its_own_client() {
        let door = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = door.local_addr().unwrap().port();
        let _on = through(&format!("127.0.0.1:{port}"));
        net::mark(port, true);
        let far = SocketAddr::from(([169, 254, 7, 7], 443)); // nobody there, and the packets stay in their own network
        let came = Arc::new(AtomicUsize::new(0));
        let count = came.clone();
        thread::spawn(move || {
            for mut client in door.incoming().flatten() {
                count.fetch_add(1, SeqCst);
                thread::spawn(move || {
                    let _ = client.read(&mut [0; 1024]);
                    let _ = client.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
                    let Some(Ok(on)) = open(&far) else { return };
                    let mut on = TcpStream::from(on);
                    on.set_nonblocking(false).unwrap();
                    let _ = std::io::copy(&mut client, &mut on);
                });
            }
        });
        let mut hello = Vec::new();
        visitor(None, "far.test").write_tls(&mut hello).unwrap();
        TcpStream::from(open(&far).unwrap().unwrap()).write_all(&hello).unwrap();
        assert_eq!(stand_in("nobody.example"), None, "past the proxy there is no such name, and the answer must come at once");
        thread::sleep(Duration::from_millis(300));
        net::mark(port, false);
        assert_eq!(came.load(SeqCst), 0, "the connections go in a circle");
    }

    #[test]
    fn odd_answers() {
        let mut hello = Vec::new();
        visitor(None, "far.test").write_tls(&mut hello).unwrap();
        let connect = b"CONNECT far.test:PORT HTTP/1.1\r\nHost: far.test:PORT\r\n\r\n";
        let endless = [&b"HTTP/1.1 200 OK\r\n"[..], &b"X: 1\r\n".repeat(3000)].concat();
        for answer in [&b"HTTP/1.1 200 O"[..], &[0xaa; 20_000], &endless] {
            let (got, end) = visit("PROXY", true, &[(connect, answer)], &hello);
            assert!(got.is_empty() && end.is_err(), "{} {end:?}", got.len());
        }
        assert_eq!(failure("a:1", "502 x\ngeckon-error: y\r").to_string(), "a:1: 502 xgeckon-error: y", "the log is read line by line");
    }
}
