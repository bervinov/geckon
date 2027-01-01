//! Addresses like https://service.project.localhost: our own certificate authority and the command `geckon https`.
//!
//! The key of the authority lies in the geckon folder. Any program of this user can steal it, so the authority itself
//! may vouch only for localhost and names under it (Name Constraints), and both macOS and browsers send those to this
//! same Mac. A certificate for each name is issued when somebody comes to it for the first time.
//!
//! Our own code writes the certificates, about a hundred lines: there are only two kinds, their fields are constant,
//! and rcgen would bring time, yasna and pem with it. Code of others checks them: webpki in the tests below, macOS,
//! curl and node in tests/check.sh. The handshake and the encryption are wholly up to rustls and ring.

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};
use rustls::{
    ServerConfig,
    crypto::{CryptoProvider, ring::sign::any_ecdsa_type},
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    server::{ClientHello, ResolvesServerCert},
    sign::{CertifiedKey, SigningKey},
};

use crate::{
    Result,
    der::{self, ALTERNATIVE_NAME, BITS, ECDSA_SHA256, OCTETS, SEQUENCE, der, extension, pair, pem},
    home::Home,
    http,
    threads::lock,
};

const DAY: u64 = 24 * 3600;
/// How long the authority is valid. To renew it, run `geckon https on` again, and macOS asks for the password again.
const AUTHORITY_DAYS: u64 = 730;
/// How long a certificate for a name is valid. Over 825 days macOS does not trust even your own authorities.
const SITE_DAYS: u64 = 30;
/// How many names we remember. Any page can make up as many as it likes.
const MANY: usize = 1000;

// Numbers of extensions (RFC 5280), the others are in src/der.rs.
const COMMON_NAME: &[u8] = &[6, 3, 0x55, 4, 3];
const SERVER_AUTH: &[u8] = &[6, 8, 0x2b, 6, 1, 5, 5, 7, 3, 1];
const KEY_ID: u8 = 14;
const KEY_USAGE: u8 = 15;
const BASIC: u8 = 19;
const NAME_CONSTRAINTS: u8 = 30;
const AUTHORITY_ID: u8 = 35;
const EXTENDED_USAGE: u8 = 37;

/// The certificate authority of this geckon folder.
pub struct Authority {
    key: EcdsaKeyPair,
    pub certificate: Vec<u8>,
    /// One for all names, lives only in memory.
    site_key: Arc<dyn SigningKey>,
    site_public: Vec<u8>,
    sites: Mutex<HashMap<String, (Arc<CertifiedKey>, SystemTime)>>,
}

impl Authority {
    /// A new key and certificate of the authority.
    fn create() -> Result<(Vec<u8>, Vec<u8>)> {
        let random = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).map_err(|_| "cannot make a key")?;
        let key = pair(pkcs8.as_ref())?;
        let id = key_id(key.public_key().as_ref());
        let mark: String = id[..4].iter().map(|byte| format!("{byte:02x}")).collect();
        let name = name(&format!("geckon, only for *.localhost ({mark})"));
        let zone = |kind: u8, base: &[u8]| der(SEQUENCE, &[&der(kind, &[base])]);
        let extensions = [
            extension(BASIC, true, &der(SEQUENCE, &[&[1, 1, 0xff], &[2, 1, 0]])), // an authority that makes no others
            extension(KEY_USAGE, true, &[BITS, 2, 2, 4]),                         // only to sign certificates
            extension(EXTENDED_USAGE, false, &der(SEQUENCE, &[SERVER_AUTH])),
            // Names: localhost and all under it. A limit on names does not cover IP addresses, so they are all forbidden too.
            extension(
                NAME_CONSTRAINTS,
                true,
                &der(SEQUENCE, &[&der(0xa0, &[&zone(0x82, b"localhost")]), &der(0xa1, &[&zone(0x87, &[0; 8]), &zone(0x87, &[0; 32])])]),
            ),
            extension(KEY_ID, false, &der(OCTETS, &[&id])),
        ];
        let certificate = certificate(&key, &name, &name, key.public_key().as_ref(), AUTHORITY_DAYS, &extensions)?;
        Ok((pkcs8.as_ref().to_vec(), certificate))
    }

    /// The authority that `geckon https on` has created. None: https is not on or the files are not of one authority.
    pub fn load(home: &Home) -> Option<Self> {
        let key = pair(&fs::read(home.https_key()).ok()?).ok()?;
        let certificate = parse(&fs::read_to_string(home.https_certificate()).ok()?)?;
        let public = key.public_key().as_ref();
        let same = certificate.windows(public.len()).any(|part| part == public);
        same.then(|| Self::new(key, certificate).ok()).flatten()
    }

    fn new(key: EcdsaKeyPair, certificate: Vec<u8>) -> Result<Self> {
        let site = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new()).map_err(|_| "cannot make a key")?;
        let site_public = pair(site.as_ref())?.public_key().as_ref().to_vec();
        let site_key = any_ecdsa_type(&PrivatePkcs8KeyDer::from(site.as_ref()).into())?;
        Ok(Authority { key, certificate, site_key, site_public, sites: Mutex::default() })
    }

    /// TLS settings for the https port.
    pub fn config(self) -> Result<Arc<ServerConfig>> {
        let builder = ServerConfig::builder_with_provider(provider()).with_safe_default_protocol_versions()?;
        let mut config = builder.with_no_client_auth().with_cert_resolver(Arc::new(self));
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }

    /// A certificate for a name: one already issued or a new one.
    fn site(&self, name: &str) -> Result<Arc<CertifiedKey>> {
        let mut sites = lock(&self.sites);
        let fresh = |issued: &SystemTime| issued.elapsed().is_ok_and(|age| age < Duration::from_secs(DAY));
        if let Some((site, _)) = sites.get(name).filter(|(_, issued)| fresh(issued)) {
            return Ok(site.clone());
        }
        if sites.len() >= MANY {
            sites.clear();
        }
        let chain = vec![CertificateDer::from(self.issue(name)?)];
        let site = Arc::new(CertifiedKey::new(chain, self.site_key.clone()));
        sites.insert(name.into(), (site.clone(), SystemTime::now()));
        Ok(site)
    }

    /// The subject is empty, the name is only in Subject Alternative Name: there it may be longer than 64 letters.
    fn issue(&self, name: &str) -> Result<Vec<u8>> {
        let extensions = [
            extension(BASIC, true, &der(SEQUENCE, &[])),
            extension(KEY_USAGE, true, &[BITS, 2, 7, 0x80]), // only a signature in the handshake
            extension(EXTENDED_USAGE, false, &der(SEQUENCE, &[SERVER_AUTH])),
            extension(ALTERNATIVE_NAME, true, &der(SEQUENCE, &[&der(0x82, &[name.as_bytes()])])),
            extension(AUTHORITY_ID, false, &der(SEQUENCE, &[&der(0x80, &[&key_id(self.key.public_key().as_ref())])])),
        ];
        let issuer = subject(&self.certificate).ok_or("the certificate is broken")?;
        certificate(&self.key, issuer, &der(SEQUENCE, &[]), &self.site_public, SITE_DAYS, &extensions)
    }
}

/// Ciphers. The ring library is small. rustls no longer recommends it, because it has no
/// post-quantum key exchange, but here that is not needed: the conversation never leaves this Mac.
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    rustls::crypto::ring::default_provider().into()
}

impl std::fmt::Debug for Authority {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Authority") // the key has no place in a log
    }
}

impl ResolvesServerCert for Authority {
    /// None breaks the handshake: the authority vouches for no other names, even if they lead to this Mac.
    fn resolve(&self, hello: ClientHello) -> Option<Arc<CertifiedKey>> {
        let name = hello.server_name().filter(|name| *name == "localhost" || name.ends_with(".localhost"))?;
        self.site(name).ok()
    }
}

// Commands

pub fn on(home: &Home) -> Result {
    home.create()?;
    let _alone = alone(home)?;
    let file = home.https_certificate();
    let fresh = Authority::load(home).is_none_or(|old| lapses(&old.certificate, SystemTime::now()));
    if fresh {
        remove(home)?;
        let (key, certificate) = Authority::create()?;
        for (path, mode, data) in [(home.https_key(), 0o600, key), (file.clone(), 0o644, pem("CERTIFICATE", &certificate).into())] {
            let _ = fs::remove_file(&path);
            let mut file = OpenOptions::new().write(true).create_new(true).mode(mode).open(path)?;
            file.write_all(&data)?;
            file.sync_all()?; // macOS saves the trust itself; if a power loss took these files, it could not be removed
        }
    }
    println!(
        "macOS will ask for your password: it is about to trust the certificates that geckon makes for *.localhost, and for no other names"
    );
    if let Err(error) = security(&["add-trusted-cert", "-r", "trustRoot", "-p", "ssl", &file.to_string_lossy()]) {
        // Without trust browsers would scare the user at every address, so then we do not turn it on. macOS could
        // already have put the certificate into the keychain. And the old one, which it already trusted, may work on.
        if fresh {
            let _ = (remove(home), fs::remove_file(&file));
            refresh(home);
            return Err(format!("macOS did not trust the certificate, https stays off: {error}").into());
        }
        return Err(format!("macOS did not trust the certificate again: {error}").into());
    }
    refresh(home);
    let file = file.display();
    println!(
        "https is on: https://NAME.localhost, the addresses are in geckon status\nPrograms with their own list of certificates, such as Node, Python and Java, need this file: {file}"
    );
    Ok(())
}

pub fn off(home: &Home) -> Result {
    let was = forget(home)?;
    refresh(home);
    println!("https is {}", if was { "off" } else { "already off" });
    Ok(())
}

/// The same for uninstall.
pub fn forget(home: &Home) -> Result<bool> {
    let _alone = home.0.exists().then(|| alone(home)).transpose()?;
    remove(home)
}

/// While one command waits for the password, another would remove its key, and the trust in the certificate would stay.
fn alone(home: &Home) -> Result<File> {
    let folder = File::open(&home.0)?;
    folder.try_lock().map_err(|_| "another geckon https command is waiting for your password")?;
    Ok(folder)
}

/// Removes the authority from the trusted ones. Returns true if https was on.
fn remove(home: &Home) -> Result<bool> {
    let file = home.https_certificate();
    let _ = fs::remove_file(home.https_key()); // first: without the key the trust means nothing either
    let Some(certificate) = fs::read_to_string(&file).ok().and_then(|text| parse(&text)) else { return Ok(false) };
    let print: String = digest::digest(&digest::SHA256, &certificate).as_ref().iter().map(|byte| format!("{byte:02X}")).collect();
    // The user could have deleted it already, in Keychain Access.
    if let Err(error) =
        security(&["delete-certificate", "-t", "-Z", &print]).or_else(|error| match security(&["find-certificate", "-a", "-Z"]) {
            Ok(list) if !list.contains(&print) => Ok(list),
            _ => Err(error),
        })
    {
        return Err(format!("the key is deleted, but macOS still trusts the certificate: {error}. Repeat geckon https off or delete \"geckon, only for *.localhost\" in Keychain Access").into());
    }
    fs::remove_file(file)?;
    Ok(true)
}

/// A line for status if the authority is about to expire.
pub fn trouble(home: &Home) -> Option<String> {
    let certificate = parse(&fs::read_to_string(home.https_certificate()).ok()?)?;
    let until = until(&certificate)?;
    let date = format!("20{}-{}-{}", &until[..2], &until[2..4], &until[4..6]);
    lapses(&certificate, SystemTime::now()).then(|| format!("https   the certificate is valid until {date}, renew it: geckon https on\n"))
}

/// The background process opens or closes the port at once, not at the next change in containers.
fn refresh(home: &Home) {
    if home.running() && home.attended() {
        let _ = http::open(&home.docker(), "POST", "/geckon/refresh", "");
    }
}

/// The macOS command for keychains. It shows the window with the password. Taken from PATH: tests put a fake there.
fn security(arguments: &[&str]) -> Result<String> {
    let output = Command::new("security").args(arguments).output()?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).into()),
        false => Err(String::from_utf8_lossy(&output.stderr).trim().into()),
    }
}

// Certificates: just as much as two kinds of them need

fn name(text: &str) -> Vec<u8> {
    der(SEQUENCE, &[&der(0x31, &[&der(SEQUENCE, &[COMMON_NAME, &der(12, &[text.as_bytes()])])])])
}

/// A signed certificate. It is valid from a day earlier: clocks are sometimes wrong.
fn certificate(key: &EcdsaKeyPair, issuer: &[u8], subject: &[u8], public: &[u8], days: u64, extensions: &[Vec<u8>]) -> Result<Vec<u8>> {
    let random = SystemRandom::new();
    let mut serial = [0; 16];
    random.fill(&mut serial).map_err(|_| "no random numbers")?;
    serial[0] = serial[0] & 0x7f | 0x40; // a positive number without extra zeros in front
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?.as_secs();
    let algorithm = der(SEQUENCE, &[ECDSA_SHA256]);
    let time = |at: u64| der(0x17, &[utc(at).as_bytes()]);
    let body = der(
        SEQUENCE,
        &[
            &[0xa0, 3, 2, 1, 2], // version three
            &der(2, &[&serial]),
            &algorithm,
            issuer,
            &der(SEQUENCE, &[&time(now - DAY), &time(now + days * DAY)]),
            subject,
            &der::public(public),
            &der(0xa3, &[&der(SEQUENCE, &[&extensions.concat()])]),
        ],
    );
    let signature = key.sign(&random, &body).map_err(|_| "cannot sign")?;
    Ok(der(SEQUENCE, &[&body, &algorithm, &der(BITS, &[&[0], signature.as_ref()])]))
}

fn key_id(public: &[u8]) -> [u8; 20] {
    digest::digest(&digest::SHA256, public).as_ref()[..20].try_into().unwrap()
}

/// UTC time as YYMMDDhhmmssZ. The century is not needed: until 2050 certificates use only two digits.
fn utc(seconds: u64) -> String {
    // SAFETY: tm has numbers and a pointer to the name of the time zone, zeros are fine for them.
    let mut time = unsafe { std::mem::zeroed::<libc::tm>() };
    // SAFETY: both variables live longer than the call.
    unsafe { libc::gmtime_r(&(seconds as i64), &mut time) };
    let date = [time.tm_year % 100, time.tm_mon + 1, time.tm_mday, time.tm_hour, time.tm_min, time.tm_sec];
    date.map(|part| format!("{part:02}")).concat() + "Z"
}

/// Where the validity ends in a certificate. Only we write them, so they all look the same: two dates of 13 characters.
fn after_term(certificate: &[u8]) -> Option<usize> {
    certificate.windows(4).position(|start| start == [SEQUENCE, 30, 0x17, 13]).map(|start| start + 32)
}

/// Until when a certificate is valid.
fn until(certificate: &[u8]) -> Option<&str> {
    let end = after_term(certificate)?;
    std::str::from_utf8(certificate.get(end - 13..end)?).ok()
}

/// Whether it expires within a month.
fn lapses(certificate: &[u8], now: SystemTime) -> bool {
    let now = now.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
    until(certificate).is_none_or(|until| until < utc(now + 30 * DAY).as_str())
}

/// The subject of the authority's certificate, together with its kind and length.
fn subject(certificate: &[u8]) -> Option<&[u8]> {
    let from = after_term(certificate)?;
    certificate.get(from..from + 2 + *certificate.get(from + 1)? as usize)
}

fn parse(text: &str) -> Option<Vec<u8>> {
    use rustls::pki_types::pem::PemObject;
    CertificateDer::from_pem_slice(text.as_bytes()).ok().map(|certificate| certificate.to_vec())
}

#[cfg(test)]
pub mod tests {
    use std::path::Path;

    use rustls::{ClientConfig, ClientConnection, Connection, RootCertStore, ServerConnection};

    use super::*;

    /// A geckon folder where https is on, but macOS does not know about it.
    pub fn enable(folder: &Path) -> Home {
        let _ = fs::remove_dir_all(folder);
        let home = Home(folder.into());
        home.create().unwrap();
        let (key, certificate) = Authority::create().unwrap();
        fs::write(home.https_key(), key).unwrap();
        fs::write(home.https_certificate(), pem("CERTIFICATE", &certificate)).unwrap();
        home
    }

    fn authority() -> Authority {
        let (key, certificate) = Authority::create().unwrap();
        Authority::new(pair(&key).unwrap(), certificate).unwrap()
    }

    /// A browser that trusts only this authority and has come to the address `name`.
    pub fn visitor<'a>(certificate: impl Into<Option<&'a [u8]>>, name: &str) -> ClientConnection {
        let mut roots = RootCertStore::empty();
        if let Some(certificate) = certificate.into() {
            roots.add(CertificateDer::from(certificate.to_vec())).unwrap();
        }
        let builder = ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().unwrap();
        let config = builder.with_root_certificates(roots).with_no_client_auth();
        ClientConnection::new(config.into(), name.to_string().try_into().unwrap()).unwrap()
    }

    /// A handshake in memory.
    fn greet(mut client: Connection, server: Arc<ServerConfig>) -> std::result::Result<(), rustls::Error> {
        let mut server = Connection::from(ServerConnection::new(server).unwrap());
        while client.is_handshaking() || server.is_handshaking() {
            for (from, to) in [(&mut client, &mut server) as (&mut Connection, &mut Connection)] {
                let mut wire = Vec::new();
                while from.wants_write() {
                    from.write_tls(&mut wire).unwrap();
                }
                let mut wire = &wire[..];
                while !wire.is_empty() {
                    to.read_tls(&mut wire).unwrap();
                    to.process_new_packets()?;
                }
                let mut wire = Vec::new();
                while to.wants_write() {
                    to.write_tls(&mut wire).unwrap();
                }
                let mut wire = &wire[..];
                while !wire.is_empty() {
                    from.read_tls(&mut wire).unwrap();
                    from.process_new_packets()?;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn vouches_only_for_localhost() {
        let visit = |name: &str| {
            let authority = authority();
            greet(visitor(&*authority.certificate, name).into(), authority.config().unwrap())
        };
        for name in ["web.shop.localhost", "localhost", "my-app.localhost", &format!("{}.localhost", vec!["a".repeat(63); 3].join("."))] {
            assert_eq!(visit(name), Ok(()), "{name}");
        }
        for name in ["example.com", "localhost.example.com", "evillocalhost", "127.0.0.1", "::1"] {
            assert!(visit(name).is_err(), "the server must not answer for {name}");
        }
    }

    /// The key was stolen and is used to sign anything.
    #[test]
    fn the_stolen_key_is_of_no_use() {
        #[derive(Debug)]
        struct Forger(Arc<CertifiedKey>);
        impl ResolvesServerCert for Forger {
            fn resolve(&self, _: ClientHello) -> Option<Arc<CertifiedKey>> {
                Some(self.0.clone())
            }
        }
        for (name, allowed) in [("example.com", false), ("evillocalhost", false), ("localhost.com", false), ("a.localhost", true)] {
            let authority = authority();
            let forger = Forger(authority.site(name).unwrap());
            let builder = ServerConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().unwrap();
            let config = builder.with_no_client_auth().with_cert_resolver(Arc::new(forger));
            let result = greet(visitor(&*authority.certificate, name).into(), config.into());
            match allowed {
                true => assert_eq!(result, Ok(()), "{name}"),
                false => assert!(format!("{result:?}").contains("NameConstraintViolation"), "{name}: {result:?}"),
            }
        }
    }

    #[test]
    fn remembers_the_issued() {
        let authority = authority();
        let first = authority.site("a.localhost").unwrap();
        assert!(Arc::ptr_eq(&first, &authority.site("a.localhost").unwrap()));
        authority.sites.lock().unwrap().get_mut("a.localhost").unwrap().1 -= Duration::from_secs(2 * DAY);
        assert!(!Arc::ptr_eq(&first, &authority.site("a.localhost").unwrap()), "yesterday's one is issued anew");
        for number in 0..MANY + 10 {
            authority.site(&format!("{number}.localhost")).unwrap();
        }
        assert!(authority.sites.lock().unwrap().len() <= MANY);
    }

    #[test]
    fn terms() {
        assert_eq!([0, 951_825_600, 1_798_264_799].map(utc), ["700101000000Z", "000229120000Z", "261226055959Z"]);
        let (_, certificate) = Authority::create().unwrap();
        let later = |days: u64| SystemTime::now() + Duration::from_secs(days * DAY);
        assert!(!lapses(&certificate, later(0)) && !lapses(&certificate, later(AUTHORITY_DAYS - 31)));
        assert!(lapses(&certificate, later(AUTHORITY_DAYS - 29)) && lapses(&certificate, later(AUTHORITY_DAYS + 1)));
        assert!(lapses(b"", later(0)), "a damaged one is issued anew too");
    }

    #[test]
    fn needs_both_files() {
        let folder = std::env::temp_dir().join(format!("geckon-https-{}", std::process::id()));
        let home = enable(&folder);
        assert!(Authority::load(&home).is_some());
        let key = fs::read(home.https_key()).unwrap();
        fs::remove_file(home.https_key()).unwrap();
        assert!(Authority::load(&home).is_none());
        fs::write(home.https_key(), &key[1..]).unwrap();
        assert!(Authority::load(&home).is_none());
        fs::write(home.https_key(), Authority::create().unwrap().0).unwrap();
        assert!(Authority::load(&home).is_none(), "the key is of another authority");
        fs::remove_dir_all(folder).unwrap();
    }
}
