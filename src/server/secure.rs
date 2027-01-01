//! What a client says and hears: as it is, or over TLS. The rest of geckon sees only the words, so https goes the same way as http.

use std::{
    borrow::Cow,
    io::{Error, Read, Result, Write},
    sync::Arc,
};

use rustls::{ServerConfig, ServerConnection, crypto::CryptoProvider, server::ResolvesServerCert};

/// Ciphers. The ring library is small and builds without cmake. rustls recommends another one, because ring has no post-quantum
/// key exchange: SECURITY.md tells about that.
#[allow(deprecated)]
pub fn provider() -> Arc<CryptoProvider> {
    rustls::crypto::ring::default_provider().into()
}

/// How we talk to visitors. The names that have no certificate get no answer, see resolve in src/server/certificates.rs.
pub fn config(certificates: Arc<dyn ResolvesServerCert>) -> Arc<ServerConfig> {
    let builder = ServerConfig::builder_with_provider(provider()).with_safe_default_protocol_versions();
    let builder = builder.expect("ring knows the ciphers of both versions of TLS");
    let mut config = builder.with_no_client_auth().with_cert_resolver(certificates);
    // Without HTTP/2: docs/server.md tells why.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config.into()
}

/// Our end of a line with a client. None: plain http.
pub struct Line(Option<Box<ServerConnection>>);

impl Line {
    pub fn new(config: Option<&Arc<ServerConfig>>) -> Result<Self> {
        let Some(config) = config else { return Ok(Line(None)) };
        let mut tls = ServerConnection::new(config.clone()).map_err(Error::other)?;
        tls.set_buffer_limit(None); // `work` in src/carry.rs watches how much lies in it
        Ok(Line(Some(tls.into())))
    }

    /// The name that the client has said in the handshake: the certificate was for this one.
    pub fn name(&self) -> Option<&str> {
        self.0.as_ref()?.server_name()
    }

    /// The words of the client in this data, and whether it will say no more. What TLS itself answers is added to `out`, even
    /// with an error: the client learns from it what is wrong.
    pub fn hear<'a>(&mut self, mut data: &'a [u8], out: &mut Vec<u8>) -> Result<(Cow<'a, [u8]>, bool)> {
        let Some(tls) = &mut self.0 else { return Ok((data.into(), data.is_empty())) };
        let (mut words, mut over) = (Vec::new(), data.is_empty());
        // After the goodbye rustls takes no data.
        while !data.is_empty() && !over {
            tls.read_tls(&mut data)?;
            let state = match tls.process_new_packets() {
                Ok(state) => state,
                Err(error) => {
                    flush(tls, out);
                    return Err(Error::other(error));
                }
            };
            let (from, size) = (words.len(), state.plaintext_bytes_to_read());
            words.resize(from + size, 0);
            tls.reader().read_exact(&mut words[from..])?;
            over = state.peer_has_closed();
        }
        flush(tls, out);
        Ok((words.into(), over))
    }

    /// What has been added to `out` after this place are words for the client, and now they are ready for the way.
    pub fn say(&mut self, out: &mut Vec<u8>, from: usize) -> Result<()> {
        if let Some(tls) = &mut self.0 {
            tls.writer().write_all(&out.split_off(from))?;
            flush(tls, out);
        }
        Ok(())
    }

    /// The goodbye. Without it the client would think that the answer was cut off.
    pub fn end(&mut self, out: &mut Vec<u8>) {
        if let Some(tls) = &mut self.0 {
            tls.send_close_notify();
            flush(tls, out);
        }
    }
}

fn flush(tls: &mut ServerConnection, out: &mut Vec<u8>) {
    while tls.wants_write() && tls.write_tls(out).is_ok_and(|size| size > 0) {}
}

#[cfg(test)]
pub mod tests {
    use rustls::{
        ClientConfig, ClientConnection, RootCertStore,
        pki_types::{CertificateDer, ServerName, pem::PemObject},
    };

    use super::*;
    use crate::certificates::tests::{file, with};

    /// A visitor who asks for this name and trusts the certificate in this file.
    pub fn visitor(name: &str, file: &str) -> ClientConnection {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from_pem_slice(file.as_bytes()).unwrap()).unwrap();
        let config = ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions().unwrap();
        let mut config = config.with_root_certificates(roots).with_no_client_auth();
        config.enable_sni = !name.is_empty();
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()]; // as browsers do
        let name = if name.is_empty() { "a.com" } else { name };
        ClientConnection::new(config.into(), ServerName::try_from(name.to_string()).unwrap()).unwrap()
    }

    #[test]
    fn only_a_known_name_gets_an_answer() {
        let file = file("a.com", 1_700_000_000, 4_000_000_000);
        let (ours, home) = with("line", "a.com", &file);
        let config = config(Arc::new(ours));
        std::fs::remove_dir_all(&home.0).unwrap();
        // Everything goes in pieces of this size, and what comes after a request is an answer.
        for size in [1, 1000, usize::MAX] {
            for (name, known) in [("a.com", true), ("A.com", true), ("b.com", false), ("", false)] {
                let (mut line, mut client) = (Line::new(Some(&config)).unwrap(), visitor(name, &file));
                let (mut heard, mut told, mut refused, mut over) = (Vec::<u8>::new(), Vec::<u8>::new(), false, false);
                let (mut asked, mut left, mut knows_why) = (false, false, false);
                while !over && !refused {
                    if !client.is_handshaking() && !asked {
                        client.writer().write_all(b"hello").unwrap();
                        client.send_close_notify();
                        asked = true;
                    }
                    let mut data = Vec::new();
                    while client.wants_write() {
                        client.write_tls(&mut data).unwrap();
                    }
                    assert!(!data.is_empty(), "nobody has anything to say");
                    let mut out = Vec::new();
                    for part in data.chunks(size) {
                        let Ok((words, last)) = line.hear(part, &mut out) else {
                            refused = true;
                            break;
                        };
                        heard.extend(&words[..]);
                        left = last;
                    }
                    if heard == b"hello" && left && line.name() == Some("a.com") {
                        assert_eq!(line.hear(b"rest", &mut out).unwrap(), (b""[..].into(), true), "after the goodbye");
                        let from = out.len();
                        out.extend(vec![7; 100_000]);
                        line.say(&mut out, from).unwrap();
                        line.end(&mut out);
                    }
                    let mut out = &out[..];
                    while !out.is_empty() && client.read_tls(&mut out).unwrap() > 0 {
                        match client.process_new_packets() {
                            Ok(state) => {
                                let from = told.len();
                                told.resize(from + state.plaintext_bytes_to_read(), 0);
                                client.reader().read_exact(&mut told[from..]).unwrap();
                                over = state.peer_has_closed();
                            }
                            Err(error) => knows_why = matches!(error, rustls::Error::AlertReceived(_)),
                        }
                    }
                }
                assert_eq!((refused, knows_why, told.len()), (!known, !known, if known { 100_000 } else { 0 }), "{name} {size}");
                assert_eq!(client.alpn_protocol(), known.then_some(&b"http/1.1"[..]));
            }
        }
        let mut line = Line::new(Some(&config)).unwrap();
        assert!(line.hear(b"GET / HTTP/1.1\r\nHost: a.com\r\n\r\n", &mut Vec::new()).is_err());
        // Without TLS everything goes as it is.
        let (mut line, mut out) = (Line::new(None).unwrap(), b"as it is".to_vec());
        assert_eq!(line.hear(b"hello", &mut Vec::new()).unwrap(), (b"hello"[..].into(), false));
        assert!(line.hear(b"", &mut Vec::new()).unwrap().1);
        line.say(&mut out, 3).unwrap();
        line.end(&mut out);
        assert_eq!(out, b"as it is");
    }
}
