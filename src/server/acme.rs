//! ACME (RFC 8555): asks an authority such as Let's Encrypt for a certificate. The authority first makes sure that the name of the
//! site leads to us: it comes there over http and looks for a proof that only we can know (the check http-01).

use std::{
    fs,
    path::Path,
    sync::Arc,
    thread::sleep,
    time::{Duration, Instant},
};

use ring::{
    digest::{SHA256, digest},
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use rustls::{
    ClientConfig,
    pki_types::{PrivatePkcs8KeyDer, pem::PemObject},
};
use serde_json::{Value, json};

use crate::{
    certificates::save,
    der::{ALTERNATIVE_NAME, BITS, ECDSA_SHA256, SEQUENCE, base64, der, extension, pair, pem, public},
    http::each,
    web::{self, Answer},
};

/// Where the authority looks for a proof.
pub const PROOFS: &str = "/.well-known/acme-challenge/";
/// The attribute "extensions that I would like to have" (PKCS #9).
const WISHES: &[u8] = &[6, 9, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 9, 14];
/// How long the authority may think about one step.
const THINKING: Duration = Duration::from_secs(90);
const ODD: &str = "the authority answers not as RFC 8555 says";

/// Why there is no certificate, in words for the user, and how many seconds we should wait.
#[derive(Debug)]
pub struct Refusal {
    pub why: String,
    pub wait: Option<u64>,
    /// The authority has understood the request and does not want it, so it is of no use to repeat it.
    pub firm: bool,
}

impl<T: std::fmt::Display> From<T> for Refusal {
    fn from(error: T) -> Self {
        Refusal { why: error.to_string(), wait: None, firm: false }
    }
}

type Result<T = ()> = std::result::Result<T, Refusal>;

/// An order that the authority is about to fulfil, and the key of the certificate. If geckon ends at this moment, the next one
/// takes the certificate and does not ask for another.
#[derive(Clone, Debug)]
pub struct Order {
    pub url: String,
    pub key: String,
}

/// An authority that knows us.
pub struct Authority {
    config: Arc<ClientConfig>,
    /// Which address is for what.
    directory: Value,
    key: EcdsaKeyPair,
    /// The address of our account.
    account: String,
    /// Every request needs a new one, and every answer brings it.
    nonce: Option<String>,
}

impl Authority {
    /// `file` keeps the key of our account and the e-mail that the authority knows.
    pub fn open(url: &str, email: &str, file: &Path) -> Result<Self> {
        let config = web::trusted()?;
        let directory = json(&ask(&config, "GET", url, "")?)?;
        if directory["meta"]["externalAccountRequired"] == true {
            return Err("this authority wants an account that is made on its site, and geckon cannot use one".into());
        }
        let known: Value = fs::read_to_string(file).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        let mut key = known["key"].as_str().unwrap_or_default().to_string();
        if key.is_empty() {
            // The authority must not learn about a key that a power cut could take from us.
            key = new_key()?;
            save(file, &json!({ "key": key }).to_string())?;
        }
        let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &open(&key)?, &SystemRandom::new());
        let key_pair = key_pair.map_err(|error| format!("{} is damaged, delete it: {error}", file.display()))?;
        let mut us = Authority { config, directory, key: key_pair, account: String::new(), nonce: None };
        // If it knows this key already, it answers with the account that is there.
        let contact = json!([format!("mailto:{email}")]);
        let answer = us.post(&us.place("newAccount")?, Some(&json!({ "termsOfServiceAgreed": true, "contact": contact })))?;
        us.account = answer.header("location").ok_or(ODD)?.into();
        if known["email"] != email {
            if answer.status == 200 {
                us.post(&us.account.clone(), Some(&json!({ "contact": contact })))?;
            }
            save(file, &json!({ "key": key, "email": email }).to_string())?;
        }
        Ok(us)
    }

    /// A certificate for this name with everything above it, and before them its key. `prove` puts a proof where the authority
    /// looks for it, `keep` writes an order down. `last` is the order that may still have a certificate for us.
    pub fn certificate(
        &mut self,
        name: &str,
        last: &mut Option<Order>,
        prove: impl Fn(&str, String),
        keep: impl Fn(&Order) -> std::io::Result<()>,
    ) -> Result<String> {
        if let Some(order) = last {
            let state = match self.settle(&order.url, "processing") {
                // Nobody knows what has become of it, and the certificate may be waiting there.
                Err(refusal) if !refusal.firm => return Err(refusal),
                state => state.unwrap_or_default(),
            };
            if state["status"] == "valid" {
                let text = self.take(&state, &order.key)?;
                *last = None;
                return Ok(text);
            }
        }
        let wish = json!({ "identifiers": [{ "type": "dns", "value": name }] });
        let answer = self.post(&self.place("newOrder")?, Some(&wish))?;
        let url = answer.header("location").ok_or(ODD)?.to_string();
        for check in each(&json(&answer)?["authorizations"]) {
            self.pass(check.as_str().ok_or(ODD)?, &prove)?;
        }
        let state = self.settle(&url, "pending")?;
        let order = last.insert(Order { url, key: new_key()? });
        keep(order)?;
        let request = request(name, &open(&order.key)?)?;
        self.post(state["finalize"].as_str().ok_or_else(|| trouble(&state))?, Some(&json!({ "csr": base64url(&request) })))?;
        let state = self.settle(&order.url, "processing")?;
        self.take(&state, &order.key)
    }

    /// Lets the authority look whether the name leads here.
    fn pass(&mut self, url: &str, prove: impl Fn(&str, String)) -> Result {
        let state = json(&self.post(url, None)?)?;
        // It remembers for a while that it has looked already.
        if state["status"] == "valid" {
            return Ok(());
        }
        let check = each(&state["challenges"]).find(|check| check["type"] == "http-01");
        let check = check.ok_or("this authority does not check names over http, and geckon knows no other way")?;
        // It becomes a part of an address, and only these letters may be in it.
        let known = |token: &&str| token.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte));
        let token = check["token"].as_str().filter(known).ok_or(ODD)?;
        prove(token, format!("{token}.{}", self.thumbprint()));
        self.post(check["url"].as_str().ok_or(ODD)?, Some(&json!({})))?;
        let state = self.settle(url, "pending")?;
        if state["status"] == "valid" { Ok(()) } else { Err(trouble(&state)) }
    }

    fn take(&mut self, order: &Value, key: &str) -> Result<String> {
        let answer = self.post(order["certificate"].as_str().ok_or_else(|| trouble(order))?, None)?;
        let chain = String::from_utf8(answer.body)?;
        // RFC 8555 asks to make sure that there is nothing else, for example another key.
        if chain.matches("-----BEGIN").count() != chain.matches("-----BEGIN CERTIFICATE-----").count() {
            return Err(ODD.into());
        }
        Ok(format!("{key}{chain}"))
    }

    /// Waits until something is in another state than this one.
    fn settle(&mut self, url: &str, passing: &str) -> Result<Value> {
        let begin = Instant::now();
        loop {
            let answer = self.post(url, None)?;
            let state = json(&answer)?;
            if state["status"] != passing {
                return Ok(state);
            }
            if begin.elapsed() > THINKING {
                return Err("the authority has not made up its mind in a minute and a half".into());
            }
            sleep(Duration::from_secs(wait(&answer).unwrap_or(1).clamp(1, 30)));
        }
    }

    /// A signed request. None: only to read what is there.
    fn post(&mut self, url: &str, what: Option<&Value>) -> Result<Answer> {
        let mut last = Refusal::from(ODD);
        for _ in 0..3 {
            let nonce = match self.nonce.take() {
                Some(nonce) => nonce,
                None => ask(&self.config, "HEAD", &self.place("newNonce")?, "")?.header("replay-nonce").ok_or(ODD)?.into(),
            };
            let mut head = json!({ "alg": "ES256", "nonce": nonce, "url": url });
            match self.account.is_empty() {
                true => head["jwk"] = serde_json::from_str(&self.jwk())?,
                false => head["kid"] = json!(self.account),
            }
            let head = base64url(head.to_string().as_bytes());
            let what = what.map_or(String::new(), |what| base64url(what.to_string().as_bytes()));
            let signature = self.key.sign(&SystemRandom::new(), format!("{head}.{what}").as_bytes())?;
            let body = json!({ "protected": head, "payload": what, "signature": base64url(signature.as_ref()) });
            let answer = ask(&self.config, "POST", url, &body.to_string())?;
            self.nonce = answer.header("replay-nonce").map(str::to_string);
            if matches!(answer.status, 200..300) {
                return Ok(answer);
            }
            let problem = json(&answer).unwrap_or_default();
            let firm = matches!(answer.status, 400..=428);
            last = Refusal { wait: wait(&answer), firm, ..trouble(&json!({ "error": problem, "status": answer.status })) };
            // It has forgotten the nonce, and there is a new one in this answer.
            if problem["type"] != "urn:ietf:params:acme:error:badNonce" {
                break;
            }
        }
        Err(last)
    }

    fn place(&self, what: &str) -> Result<String> {
        Ok(self.directory[what].as_str().ok_or(ODD)?.into())
    }

    /// Our public key. RFC 7638 needs exactly these letters for the thumbprint.
    fn jwk(&self) -> String {
        let (x, y) = self.key.public_key().as_ref()[1..].split_at(32);
        format!(r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#, base64url(x), base64url(y))
    }

    fn thumbprint(&self) -> String {
        base64url(digest(&SHA256, self.jwk().as_bytes()).as_ref())
    }
}

fn ask(config: &Arc<ClientConfig>, method: &str, url: &str, body: &str) -> Result<Answer> {
    let host = url.split('/').nth(2).unwrap_or(url);
    Ok(web::ask(config, method, url, body).map_err(|error| format!("cannot talk to {host}: {error}"))?)
}

fn json(answer: &Answer) -> Result<Value> {
    Ok(serde_json::from_slice(&answer.body).map_err(|_| ODD)?)
}

fn wait(answer: &Answer) -> Option<u64> {
    answer.header("retry-after")?.parse().ok()
}

/// What the authority says about an order, a check or a request that did not work out.
fn trouble(state: &Value) -> Refusal {
    let own = &state["error"];
    let checks = each(&state["challenges"]).map(|check| &check["error"]);
    let details = std::iter::once(own).chain(each(&own["subproblems"])).chain(checks).filter_map(|error| error["detail"].as_str());
    let details: Vec<_> = details.collect();
    match details.is_empty() {
        true => format!("the authority does not say why, only {}", state["status"]).into(),
        false => format!("the authority says: {}", details.join(" ")).into(),
    }
}

pub fn new_key() -> Result<String> {
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new())?;
    Ok(pem("PRIVATE KEY", key.as_ref()))
}

pub fn open(key: &str) -> Result<Vec<u8>> {
    Ok(PrivatePkcs8KeyDer::from_pem_slice(key.as_bytes())?.secret_pkcs8_der().to_vec())
}

/// A request for a certificate (PKCS #10): the name, our key, and a signature that shows that the key is ours.
fn request(name: &str, key: &[u8]) -> Result<Vec<u8>> {
    let key = pair(key)?;
    let names = extension(ALTERNATIVE_NAME, false, &der(SEQUENCE, &[&der(0x82, &[name.as_bytes()])]));
    let wishes = der(SEQUENCE, &[WISHES, &der(0x31, &[&der(SEQUENCE, &[&names])])]);
    let body = der(SEQUENCE, &[&[2, 1, 0], &der(SEQUENCE, &[]), &public(key.public_key().as_ref()), &der(0xa0, &[&wishes])]);
    let signature = key.sign(&SystemRandom::new(), &body)?;
    Ok(der(SEQUENCE, &[&body, &der(SEQUENCE, &[ECDSA_SHA256]), &der(BITS, &[&[0], signature.as_ref()])]))
}

pub fn base64url(data: &[u8]) -> String {
    base64(data).trim_end_matches('=').replace('+', "-").replace('/', "_")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rest of the talk is checked with an authority of our own, see tests/authority.js.
    #[test]
    fn says_what_the_authority_says() {
        let say = |state: Value| trouble(&state).why;
        let detail =
            json!({ "type": "urn:ietf:params:acme:error:compound", "detail": "Two troubles.", "subproblems": [{ "detail": "No CAA." }] });
        assert_eq!(say(json!({ "status": 400, "error": detail })), "the authority says: Two troubles. No CAA.");
        let checks = json!([{ "type": "dns-01" }, { "type": "http-01", "error": { "detail": "1.2.3.4: Timeout during connect" } }]);
        assert_eq!(say(json!({ "status": "invalid", "challenges": checks })), "the authority says: 1.2.3.4: Timeout during connect");
        assert_eq!(say(json!({ "status": 503, "error": null })), "the authority does not say why, only 503");
        assert_eq!(base64url(&[0xfb, 0xff, 0xfe, 0xff]), "-__-_w");
    }
}
