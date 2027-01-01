//! Certificates of the sites, for https. A worker asks an authority for them one after another, keeps them in the folder of geckon
//! and renews them in time. Visitors get what is here already: nobody waits for the authority.
//!
//! An authority gives only so many certificates and forgives only so many failures. So we make sure first that a new name leads
//! here, after a failure we make a pause, and a restart shortens nothing.

use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Write},
    mem::take,
    net::ToSocketAddrs,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant, SystemTime},
};

use ring::rand::{SecureRandom, SystemRandom};
use rustls::{
    client::verify_server_name,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject},
    server::{ClientHello, ParsedCertificate, ResolvesServerCert},
    sign::CertifiedKey,
};
use serde_json::{Value, json};

use crate::{
    acme::{Authority, Order, PROOFS, Refusal, base64url},
    der::split,
    home::Home,
    projects::report::span,
    secure::provider,
    text::{note, tame},
    threads::lock,
    web,
};

const LETS_ENCRYPT: &str = "https://acme-v02.api.letsencrypt.org/directory";
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
/// How many seconds we wait after the first failure, the second one and so on. Let's Encrypt forgives five an hour for a name.
const PAUSES: [u64; 4] = [60, 600, 6000, DAY];

/// Those of the geckon that works here, for the command `geckon https`.
pub static OURS: OnceLock<Arc<Certificates>> = OnceLock::new();

#[derive(Debug)]
pub struct Certificates {
    /// Whom we ask: the address of the authority and the e-mail for it. Or what to do if nobody has agreed to its terms.
    whom: Result<(String, String), String>,
    folder: PathBuf,
    sites: Mutex<BTreeMap<String, Site>>,
    changed: Condvar,
    /// What the authority will look for: a site, a path and the proof that is there.
    proofs: Mutex<Vec<[String; 3]>>,
}

#[derive(Clone, Debug, Default)]
struct Site {
    certificate: Option<Certificate>,
    /// When to ask for the next one, in seconds since 1970 as everything here.
    next: u64,
    /// Failures in a row, and what was wrong with the last one.
    tries: usize,
    why: String,
    order: Option<Order>,
    /// Since when we know this name.
    since: u64,
    /// The user says that the name leads here, even if we do not see that.
    sure: bool,
}

#[derive(Clone, Debug)]
struct Certificate {
    ours: Arc<CertifiedKey>,
    from: u64,
    until: u64,
}

impl Certificates {
    pub fn new(home: &Home) -> Self {
        let given = |name: &str| home.setting(name).filter(|text| !text.is_empty());
        let authority = given("https_authority").unwrap_or(LETS_ENCRYPT.into());
        let host = authority.split('/').nth(2).unwrap_or_default().to_string();
        // The certificates of another authority may be of no use: one for trials gives those that no browser believes.
        let folder = home.0.join("https").join(&host);
        let agreed = given("https_terms").is_some_and(|terms| terms == "agree");
        let whom = given("https_email").filter(|email| agreed && email.contains('@')).map(|email| (authority.clone(), email));
        let whom = whom.ok_or_else(|| {
            let whose = if authority == LETS_ENCRYPT { "Let's Encrypt, https://letsencrypt.org/repository/" } else { &host };
            let config = home.0.join("config");
            format!(
                "If you agree to the terms of {whose}, add the lines https_terms=agree and https_email=YOUR@ADDRESS to {} and restart geckon",
                config.display()
            )
        });
        Certificates { whom, folder, sites: Mutex::default(), changed: Condvar::new(), proofs: Mutex::default() }
    }

    /// None: https is on. Or how to turn it on.
    pub fn off(&self) -> Option<&str> {
        self.whom.as_ref().err().map(String::as_str)
    }

    /// Which sites there are now.
    pub fn want<'a>(&self, names: impl Iterator<Item = &'a String>) {
        let mut sites = lock(&self.sites);
        let mut known = take(&mut *sites);
        for name in names.filter(|name| fits(name)) {
            sites.insert(name.clone(), known.remove(name).unwrap_or_else(|| self.open(name)));
        }
        self.changed.notify_all();
    }

    /// The worker, it never ends. `told` learns about every change.
    pub fn work(&self, told: impl Fn()) {
        let Ok((url, email)) = &self.whom else { return };
        let mut sites = lock(&self.sites);
        loop {
            let now = now();
            for (name, site) in sites.iter_mut().filter(|(_, site)| !site.why.is_empty() && too_late(site.next)) {
                *site = self.open(name);
            }
            let first = sites.iter().map(|(name, site)| (site.next, name.clone())).min();
            let next = first.as_ref().map_or(u64::MAX, |(next, _)| *next);
            if let Some((_, name)) = first.filter(|_| next <= now) {
                drop(sites);
                self.renew(url, email, &name);
                told();
                sites = lock(&self.sites);
            } else {
                // Somebody may set the clock of the server meanwhile.
                let pause = Duration::from_secs((next - now).min(HOUR));
                sites = self.changed.wait_timeout(sites, pause).unwrap_or_else(PoisonError::into_inner).0;
            }
        }
    }

    fn renew(&self, url: &str, email: &str, name: &str) {
        let Some(mut site) = lock(&self.sites).get(name).cloned() else { return };
        // The user may say this while we are looking.
        let sure = || lock(&self.sites).get(name).is_some_and(|site| site.sure);
        let result = match site.certificate.is_some() || sure() {
            true => Ok(()),
            false => self.leads_here(name).or_else(|why| if sure() { Ok(()) } else { Err(why) }),
        };
        // A name of today may begin to work any minute, and one that has led nowhere for a week can wait.
        let result = result.map_err(|why| (why, (now().saturating_sub(site.since) / 10).clamp(60, HOUR)));
        let result = result.and_then(|()| {
            self.ask(url, email, name, &mut site).map_err(|refusal| {
                site.tries += 1;
                let pause = PAUSES[site.tries.min(PAUSES.len()) - 1];
                (refusal.why, pause.max(refusal.wait.unwrap_or(0)).min(DAY))
            })
        });
        lock(&self.proofs).clear();
        match result {
            Ok(certificate) => {
                note(&format!("{name} has a certificate until {}", date(certificate.until)));
                site = Site { next: certificate.renewal(), certificate: Some(certificate), ..Site::default() };
            }
            Err((why, pause)) => {
                let why = tame(&why);
                if why != site.why {
                    note(&format!("no new certificate for {name}: {why}"));
                }
                (site.why, site.next) = (why, now() + pause);
                if site.tries > 0 {
                    let _ = self.write(name, &site);
                }
            }
        }
        if let Some(place) = lock(&self.sites).get_mut(name) {
            *place = Site { sure: false, ..site };
        }
        self.changed.notify_all();
    }

    fn ask(&self, url: &str, email: &str, name: &str, site: &mut Site) -> Result<Certificate, Refusal> {
        DirBuilder::new().recursive(true).mode(0o700).create(&self.folder)?;
        let mut authority = Authority::open(url, email, &self.folder.join("account.json"))?;
        let prove = |token: &str, proof| self.prove(name, token, proof);
        let mut order = site.order.take();
        let keep = |order: &Order| self.write(name, &Site { order: Some(order.clone()), ..site.clone() });
        let text = authority.certificate(name, &mut order, prove, keep);
        site.order = order;
        let text = text?;
        let certificate = Certificate::read(&text).filter(|certificate| certificate.is_for(name));
        let certificate = certificate.ok_or("the authority has sent something that is not a certificate for this name")?;
        // We would ask for the next one at once, and so again and again, until the authority has had enough of us.
        if certificate.renewal() <= now() {
            let (until, today) = (date(certificate.until), date(now()));
            let why = format!("the new one is good only until {until}, and by the clock of this server it is {today}. Check the clock");
            return Err(Refusal { wait: Some(DAY), ..why.into() });
        }
        save(&self.file(name, "pem"), &text)?;
        let _ = fs::remove_file(self.file(name, "json"));
        Ok(certificate)
    }

    /// The authority would see for itself where a new name leads, but it counts such failures, and we can look every minute.
    fn leads_here(&self, name: &str) -> Result<(), String> {
        let addresses = (name, 80).to_socket_addrs().map_err(|error| format!("this name has no address: {error}"))?;
        let mut token = [0; 16];
        SystemRandom::new().fill(&mut token).map_err(|_| "no random numbers")?;
        let token = base64url(&token);
        self.prove(name, &token, token.clone());
        let end = Instant::now() + web::WHOLE; // whoever has made this name can give it a thousand addresses
        for address in addresses {
            // If nobody answers, only the authority can tell: many servers do not see their own address from inside.
            let Ok(answer) = web::get(address, name, &format!("{PROOFS}{token}"), end) else { continue };
            if !matches!(answer.status, 300..400) && answer.body != token.as_bytes() {
                return Err(format!("this name leads to {}, and geckon does not answer there", address.ip()));
            }
        }
        Ok(())
    }

    pub fn prove(&self, name: &str, token: &str, proof: String) {
        lock(&self.proofs).push([name.into(), format!("{PROOFS}{token}"), proof]);
    }

    /// What to answer to this request, if it is from the authority.
    pub fn proof(&self, name: &str, path: &str) -> Option<String> {
        lock(&self.proofs).iter().find(|[site, place, _]| site == name && place == path).map(|[.., proof]| proof.clone())
    }

    /// Whether visitors can come to this site over https.
    pub fn good(&self, name: &str) -> bool {
        lock(&self.sites).get(name).and_then(|site| site.certificate.as_ref()).is_some_and(|certificate| certificate.until > now())
    }

    /// For `geckon status`: until when there is a certificate, or why there is none.
    pub fn tell(&self, name: &str) -> String {
        let sites = lock(&self.sites);
        let Some(site) = sites.get(name) else { return "no certificate: only a name like shop.example.com can have one".into() };
        let now = now();
        let state = match site.certificate.as_ref().map(|certificate| certificate.until) {
            Some(until) if until <= now => format!("the certificate has expired on {}", date(until)),
            Some(until) => format!("certificate until {}", date(until)),
            None => "no certificate".into(),
        };
        let why = match (&*site.why, &site.certificate) {
            ("", None) => " yet, asking for it",
            ("", Some(_)) => "",
            (_, None) => ": ",
            (_, Some(_)) => ", and there is no new one: ",
        };
        let then = span(Duration::from_secs(site.next.saturating_sub(now)));
        let then = if site.why.is_empty() { String::new() } else { format!("{}. We try again in {then}", site.why) };
        format!("{state}{why}{then}")
    }

    /// For `geckon status --json`: until when the certificate is good, in seconds since 1970, and why there is no new one.
    pub fn json(&self) -> Value {
        let state = |site: &Site| {
            let until = site.certificate.as_ref().map(|certificate| certificate.until);
            json!({ "until": until, "trouble": Some(&site.why).filter(|why| !why.is_empty()) })
        };
        lock(&self.sites).iter().map(|(name, site)| (name.clone(), state(site))).collect::<serde_json::Map<_, _>>().into()
    }

    /// The command `geckon https SITE`: does not wait for the end of a pause, but waits for the answer of the authority.
    pub fn hurry(&self, name: &str) -> Result<String, String> {
        let mut sites = lock(&self.sites);
        let site = sites.get_mut(name).ok_or_else(|| format!("there is no site {name} here that could have a certificate"))?;
        // Nobody needs a new one while this one is fresh, and there are only five a week.
        if site.certificate.as_ref().is_none_or(|certificate| certificate.renewal() <= now()) {
            (site.next, site.tries, site.sure) = (0, 0, true);
            self.changed.notify_all();
            let asking = |sites: &mut BTreeMap<String, Site>| sites.get(name).is_some_and(|site| site.next == 0);
            sites = self.changed.wait_timeout_while(sites, Duration::from_secs(55), asking).unwrap_or_else(PoisonError::into_inner).0;
        }
        drop(sites);
        let text = format!("{name}: {}\n", self.tell(name));
        if self.good(name) { Ok(text) } else { Err(text) }
    }

    fn file(&self, name: &str, kind: &str) -> PathBuf {
        self.folder.join(format!("{name}.{kind}"))
    }

    /// Takes from the disk what an earlier geckon knew about this site.
    fn open(&self, name: &str) -> Site {
        let read = |kind| fs::read_to_string(self.file(name, kind)).unwrap_or_default();
        let pem = read("pem");
        let certificate = Certificate::read(&pem);
        let state: Value = serde_json::from_str(&read("json")).unwrap_or_default();
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        let order = Order { url: text(&state["order"]["url"]), key: text(&state["order"]["key"]) };
        // Its certificate is here already: a power cut has kept us from deleting this.
        let done = !order.key.is_empty() && pem.starts_with(&order.key);
        let site = Site { order: Some(order).filter(|order| !done && !order.url.is_empty()), since: now(), ..Site::default() };
        let next = certificate.as_ref().map_or(0, Certificate::renewal);
        match state["next"].as_u64().filter(|&pause| !done && !too_late(pause)) {
            Some(pause) => {
                let tries = state["tries"].as_u64().unwrap_or(0) as usize;
                Site { next: next.max(pause), certificate, tries, why: text(&state["why"]), ..site }
            }
            None => Site { next, certificate, ..site },
        }
    }

    fn write(&self, name: &str, site: &Site) -> io::Result<()> {
        let order = site.order.as_ref().map(|order| json!({ "url": order.url, "key": order.key }));
        let state = json!({ "tries": site.tries, "next": site.next, "why": site.why, "order": order });
        save(&self.file(name, "json"), &state.to_string())
    }
}

impl ResolvesServerCert for Certificates {
    /// A robot that comes to the address of the server says no name or a wrong one. It gets no certificate and learns nothing.
    fn resolve(&self, hello: ClientHello) -> Option<Arc<CertifiedKey>> {
        Some(lock(&self.sites).get(hello.server_name()?)?.certificate.as_ref()?.ours.clone())
    }
}

impl Certificate {
    /// From a file with the key, the certificate and everything above it.
    fn read(text: &str) -> Option<Self> {
        let chain: Vec<_> = CertificateDer::pem_slice_iter(text.as_bytes()).collect::<Result<_, _>>().ok()?;
        let (from, until) = term(chain.first()?)?;
        let key = PrivateKeyDer::from_pem_slice(text.as_bytes()).ok()?;
        let ours = CertifiedKey::from_der(chain, key, &provider()).ok()?; // makes sure that they belong together
        Some(Certificate { ours: ours.into(), from, until })
    }

    fn is_for(&self, name: &str) -> bool {
        let certificate = self.ours.cert.first().and_then(|certificate| ParsedCertificate::try_from(certificate).ok());
        let name = ServerName::try_from(name).ok();
        certificate.zip(name).is_some_and(|(certificate, name)| verify_server_name(&certificate, &name).is_ok())
    }

    /// When a third of its time is left, or a half if there is little of it: so advises Let's Encrypt.
    fn renewal(&self) -> u64 {
        let term = self.until.saturating_sub(self.from);
        self.until - term / if term < 10 * DAY { 2 } else { 3 }
    }
}

/// From when and until when a certificate is good.
fn term(certificate: &[u8]) -> Option<(u64, u64)> {
    let body = split(split(certificate)?.1)?.1;
    let mut fields = std::iter::successors(split(body), |(.., rest)| split(rest));
    // Before it come the version, which may be missing, the number, the algorithm and the authority.
    let (_, term, _) = fields.find(|(kind, ..)| *kind != 0xa0).and_then(|_| fields.nth(2))?;
    let (kind, from, rest) = split(term)?;
    let (other, until, _) = split(rest)?;
    Some((moment(kind, from)?, moment(other, until)?))
}

/// The time in a certificate: YYMMDDhhmmssZ or, after 2049, YYYYMMDDhhmmssZ.
fn moment(kind: u8, text: &[u8]) -> Option<u64> {
    let digits = std::str::from_utf8(text).ok()?.strip_suffix('Z').filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()))?;
    let digits = if kind == 23 { format!("{}{digits}", if digits < "50" { 20 } else { 19 }) } else { digits.into() };
    let part = |from: usize, to: usize| digits.get(from..to).filter(|_| digits.len() == 14)?.parse::<i32>().ok();
    // SAFETY: tm has numbers and a pointer to the name of the time zone, zeros are fine for them.
    let mut time = unsafe { std::mem::zeroed::<libc::tm>() };
    (time.tm_year, time.tm_mon, time.tm_mday) = (part(0, 4)? - 1900, part(4, 6)? - 1, part(6, 8)?);
    (time.tm_hour, time.tm_min, time.tm_sec) = (part(8, 10)?, part(10, 12)?, part(12, 14)?);
    // SAFETY: it reads and writes only `time`.
    u64::try_from(unsafe { libc::timegm(&mut time) }).ok()
}

/// YYYY-MM-DD.
fn date(seconds: u64) -> String {
    // SAFETY: see moment.
    let mut time = unsafe { std::mem::zeroed::<libc::tm>() };
    // SAFETY: both variables live longer than the call.
    unsafe { libc::gmtime_r(&(seconds as i64), &mut time) };
    format!("{}-{:02}-{:02}", time.tm_year + 1900, time.tm_mon + 1, time.tm_mday)
}

fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// Nobody waits longer than a day after a failure. If somebody has to, the clock of the server was wrong when it began.
fn too_late(next: u64) -> bool {
    next > now() + 2 * DAY
}

/// Whether this can be a name from the internet. It also becomes the name of a file.
fn fits(name: &str) -> bool {
    let parts: Vec<_> = name.split('.').collect();
    let known = |part: &&str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    let address = parts.last().is_some_and(|part| part.bytes().all(|byte| byte.is_ascii_digit()));
    parts.len() > 1 && name.len() < 254 && parts.iter().all(known) && !address
}

/// After a power cut there is either the old file or the new one. Only root can read it.
pub fn save(file: &Path, text: &str) -> io::Result<()> {
    let new = file.with_extension("new");
    let mut data = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
    data.write_all(text.as_bytes())?;
    data.sync_all()?;
    fs::rename(new, file)?;
    File::open(file.parent().unwrap_or(file))?.sync_all()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::{
        acme::{new_key, open},
        der::{ALTERNATIVE_NAME, BITS, ECDSA_SHA256, SEQUENCE, der, extension, pair, public},
    };
    use ring::signature::KeyPair;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    /// A file with a key and a certificate for this name, signed by itself.
    pub fn file(name: &str, from: u64, until: u64) -> String {
        let key = new_key().unwrap();
        let pair = pair(&open(&key).unwrap()).unwrap();
        let time = |at: u64| {
            // SAFETY: see moment.
            let mut time = unsafe { std::mem::zeroed::<libc::tm>() };
            // SAFETY: both variables live longer than the call.
            unsafe { libc::gmtime_r(&(at as i64), &mut time) };
            let parts = [time.tm_mon + 1, time.tm_mday, time.tm_hour, time.tm_min, time.tm_sec].map(|part| format!("{part:02}")).concat();
            let year = (time.tm_year + 1900).to_string();
            if year < "2050".into() {
                der(23, &[format!("{}{parts}Z", &year[2..]).as_bytes()])
            } else {
                der(24, &[format!("{year}{parts}Z").as_bytes()])
            }
        };
        let (algorithm, nobody) = (der(SEQUENCE, &[ECDSA_SHA256]), der(SEQUENCE, &[]));
        let names = extension(ALTERNATIVE_NAME, false, &der(SEQUENCE, &[&der(0x82, &[name.as_bytes()])]));
        let term = der(SEQUENCE, &[&time(from), &time(until)]);
        let key_info = public(pair.public_key().as_ref());
        let version = [0xa0, 3, 2, 1, 2];
        let body = [&version[..], &[2, 1, 1], &algorithm, &nobody, &term, &nobody, &key_info, &der(0xa3, &[&der(SEQUENCE, &[&names])])];
        let body = der(SEQUENCE, &body);
        let signature = pair.sign(&SystemRandom::new(), &body).unwrap();
        let whole = der(SEQUENCE, &[&body, &algorithm, &der(BITS, &[&[0], signature.as_ref()])]);
        key + &crate::der::pem("CERTIFICATE", &whole)
    }

    /// Certificates in a new folder, where this site has this file already.
    pub fn with(folder: &str, name: &str, file: &str) -> (Certificates, Home) {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let number = COUNT.fetch_add(1, Relaxed); // several tests may call this at the same time
        let home = Home(std::env::temp_dir().join(format!("geckon-{folder}-{}-{number}", std::process::id())));
        let ours = Certificates::new(&home);
        fs::create_dir_all(&ours.folder).unwrap();
        save(&ours.file(name, "pem"), file).unwrap();
        ours.want([name.to_string()].iter());
        (ours, home)
    }

    #[test]
    fn reads_only_its_own_files() {
        let start = moment(23, b"261228123456Z").unwrap();
        assert_eq!((start, date(start)), (1_798_461_296, "2026-12-28".into()));
        assert_eq!((moment(23, b"700101000001Z"), moment(24, b"20500101000000Z")), (Some(1), Some(2_524_608_000)));
        let good = file("a.com", start, start + 90 * DAY);
        let found = Certificate::read(&good).unwrap();
        assert_eq!((found.from, found.until, found.renewal()), (start, start + 90 * DAY, start + 60 * DAY));
        assert!(found.is_for("a.com") && !found.is_for("b.com") && !found.is_for("www.a.com"));
        let short = Certificate::read(&file("a.com", start, start + 6 * DAY)).unwrap();
        assert_eq!(short.renewal(), start + 3 * DAY);
        // After 2049 the year has four digits.
        let late = Certificate::read(&file("a.com", start, start + 30 * 365 * DAY)).unwrap();
        assert_eq!((late.until, date(late.until)), (start + 30 * 365 * DAY, "2056-12-20".into()));
        // A key from another certificate, a file cut short, and none at all.
        let other = file("a.com", start, start + 90 * DAY);
        let at = other.find("-----BEGIN CERTIFICATE").unwrap();
        for wrong in
            [other[..at].to_string() + &good[at..], good[..good.len() - 40].into(), good[at..].into(), other[..at].into(), String::new()]
        {
            assert!(Certificate::read(&wrong).is_none(), "{wrong}");
        }
        for wrong in ["", "Z", "26122812345Z", "2612281234567Z", "26122812345xZ", "261228123456"] {
            assert_eq!(moment(23, wrong.as_bytes()), None, "{wrong}");
        }
    }

    #[test]
    fn names_from_the_internet() {
        for (name, fit) in [
            ("shop.example.com", true),
            ("xn--e1afmkfd.xn--p1ai", true),
            ("shop", false),
            ("localhost", false),
            ("203.0.113.7", false),
            ("[::1]", false),
            ("*.example.com", false),
            ("a..com", false),
            (".com", false),
            ("a.com/../../etc/x", false),
            ("a_b.com", false),
            ("", false),
        ] {
            assert_eq!(fits(name), fit, "{name}");
        }
    }

    #[test]
    fn every_failure_makes_the_pause_longer() {
        let (ours, home) = with("pauses", "a.com", "");
        for (tries, pause) in [60, 600, 6000, DAY, DAY].into_iter().enumerate() {
            lock(&ours.sites).get_mut("a.com").unwrap().sure = true; // it does not matter where the name leads
            ours.renew("https://127.0.0.1:1/nobody-is-there", "me@a.com", "a.com");
            let site = lock(&ours.sites)["a.com"].clone();
            assert!((pause - 9..=pause).contains(&(site.next - now())) && !site.why.is_empty(), "{site:?}");
            let known = ours.open("a.com");
            assert_eq!((known.tries, known.next, known.why), (tries + 1, site.next, site.why), "after a restart");
        }
        fs::remove_dir_all(&home.0).unwrap();
    }

    /// The server has started with a clock that is years ahead, something did not work out, and then the clock was set right.
    #[test]
    fn a_wrong_clock_does_not_stop_us() {
        let (mut ours, home) = with("clock", "a.com", &file("a.com", now() - 80 * DAY, now() + 10 * DAY));
        ours.whom = Ok(("https://127.0.0.1:1/nobody-is-there".into(), "me@a.com".into()));
        let wrong = Site { next: now() + 999 * DAY, tries: 4, why: "it is closed".into(), ..lock(&ours.sites)["a.com"].clone() };
        lock(&ours.sites).insert("a.com".into(), wrong);
        let (tell, told) = std::sync::mpsc::channel();
        let ours = Arc::new(ours);
        let works = ours.clone();
        std::thread::spawn(move || works.work(|| tell.send(()).unwrap_or_default()));
        told.recv_timeout(Duration::from_secs(5)).expect("it waits for years");
        assert_eq!(lock(&ours.sites)["a.com"].tries, 1);
        fs::remove_dir_all(&home.0).unwrap();
    }

    #[test]
    fn a_restart_keeps_what_was_known() {
        let (now, name) = (now(), "a.com");
        let fresh = file(name, now - DAY, now + 89 * DAY);
        let (ours, home) = with("store", name, &fresh);
        assert!(ours.good(name) && !ours.good("b.com"));
        assert_eq!(ours.tell(name), format!("certificate until {}", date(now + 89 * DAY)));
        assert_eq!(ours.tell("shop"), "no certificate: only a name like shop.example.com can have one");
        assert_eq!(ours.open(name).next, now + 59 * DAY);
        // A fresh one is not asked for again, whoever wants that: the answer comes at once.
        assert_eq!(ours.hurry(name).unwrap(), format!("a.com: certificate until {}\n", date(now + 89 * DAY)));
        assert!(ours.hurry("b.com").is_err());

        let order = Some(Order { url: "https://ca/order/1".into(), key: "a key".into() });
        let site = Site { next: now + 500, tries: 2, why: "it is closed".into(), order, ..Site::default() };
        ours.write("b.com", &site).unwrap();
        ours.want([name.to_string(), "b.com".into(), "shop".into()].iter());
        let known = lock(&ours.sites).get("b.com").cloned().unwrap();
        assert_eq!((known.next, known.tries, known.order.unwrap().key), (now + 500, 2, "a key".into()));
        assert_eq!(ours.tell("b.com"), "no certificate: it is closed. We try again in 8 min");
        assert_eq!(ours.json()["b.com"], json!({ "until": null, "trouble": "it is closed" }));
        // The clock was wrong then, but the order is as good as before.
        ours.write("c.com", &Site { next: now + 999 * DAY, ..site.clone() }).unwrap();
        let known = ours.open("c.com");
        assert_eq!((known.next, known.tries, &*known.why, known.order.unwrap().key), (0, 0, "", "a key".into()));
        // A power cut came after the certificate and before we deleted what we knew about its order.
        let order = Some(Order { url: "https://ca/order/2".into(), key: fresh[..200].into() });
        ours.write(name, &Site { order, ..site }).unwrap();
        let known = ours.open(name);
        assert_eq!((known.next, known.tries, &*known.why, known.order.is_none()), (now + 59 * DAY, 0, "", true));
        // An old one still works, but there will be a new one.
        save(&ours.file("d.com", "pem"), &file("d.com", now - 80 * DAY, now + 10 * DAY)).unwrap();
        save(&ours.file("e.com", "pem"), &file("e.com", now - 91 * DAY, now - DAY)).unwrap();
        ours.want(["d.com".to_string(), "e.com".into()].iter());
        assert!(ours.good("d.com") && ours.open("d.com").next < now);
        assert!(!ours.good("e.com") && ours.tell("e.com").starts_with(&format!("the certificate has expired on {}", date(now - DAY))));
        assert!(!ours.good(name), "nobody needs this site any more");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(ours.file(name, "pem")).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(&home.0).unwrap();
    }
}
