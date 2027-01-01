//! Just as much of DER and PEM as certificates need. On the Mac geckon writes them itself (src/https.rs), on a server it asks an
//! authority for them (src/server/acme.rs) and reads there until when they are valid.

use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair},
};

use crate::Result;

// Ready pieces: the numbers of algorithms and extensions (RFC 5280 and 5480).
pub const ECDSA_SHA256: &[u8] = &[6, 8, 0x2a, 0x86, 0x48, 0xce, 0x3d, 4, 3, 2];
const EC_KEY: &[u8] = &[6, 7, 0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1];
const P256: &[u8] = &[6, 8, 0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7];
pub const ALTERNATIVE_NAME: u8 = 17;

pub const SEQUENCE: u8 = 0x30;
pub const OCTETS: u8 = 4;
pub const BITS: u8 = 3;

/// A value: kind, length, content.
pub fn der(kind: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let size = (body.len() as u32).to_be_bytes();
    let size = &size[size.iter().take_while(|&&byte| byte == 0).count()..];
    let head = if body.len() < 128 { vec![kind, body.len() as u8] } else { [&[kind, 0x80 | size.len() as u8], size].concat() };
    [head, body].concat()
}

/// The first value of the data: its kind, its content, and what comes after it.
#[cfg(target_os = "linux")]
pub fn split(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&[kind, size], rest) = data.split_first_chunk()?;
    let (size, rest) = match size {
        ..=0x7f => (size as usize, rest),
        0x81..=0x84 => {
            let (size, rest) = rest.split_at_checked(size as usize - 0x80)?;
            (size.iter().fold(0, |sum, &byte| sum << 8 | byte as usize), rest)
        }
        _ => return None,
    };
    let (value, rest) = rest.split_at_checked(size)?;
    Some((kind, value, rest))
}

pub fn extension(kind: u8, critical: bool, value: &[u8]) -> Vec<u8> {
    let critical: &[u8] = if critical { &[1, 1, 0xff] } else { &[] };
    der(SEQUENCE, &[&[6, 3, 0x55, 0x1d, kind], critical, &der(OCTETS, &[value])])
}

/// The public half of a key as it stands in a certificate.
pub fn public(point: &[u8]) -> Vec<u8> {
    der(SEQUENCE, &[&der(SEQUENCE, &[EC_KEY, P256]), &der(BITS, &[&[0], point])])
}

pub fn pair(pkcs8: &[u8]) -> Result<EcdsaKeyPair> {
    let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8, &SystemRandom::new());
    Ok(key.map_err(|error| error.to_string())?)
}

pub fn base64(data: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let letters = data.chunks(3).flat_map(|chunk| {
        let bits = chunk.iter().fold(0, |bits, &byte| bits << 8 | u32::from(byte)) << (8 * (3 - chunk.len()));
        (0..4).map(move |at| if at > chunk.len() { '=' } else { LETTERS[(bits >> (18 - 6 * at)) as usize & 63] as char })
    });
    letters.collect()
}

/// `kind` is what the first line says: CERTIFICATE or PRIVATE KEY.
pub fn pem(kind: &str, data: &[u8]) -> String {
    let text = base64(data);
    let lines: Vec<&str> = (0..text.len()).step_by(64).map(|at| &text[at..text.len().min(at + 64)]).collect();
    format!("-----BEGIN {kind}-----\n{}\n-----END {kind}-----\n", lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, pem::PemObject};

    use super::*;

    #[test]
    fn encodings() {
        for (size, head) in [(127, vec![4, 127]), (128, vec![4, 0x81, 128]), (256, vec![4, 0x82, 1, 0]), (65536, vec![4, 0x83, 1, 0, 0])] {
            let value = der(OCTETS, &[&vec![7; size]]);
            assert_eq!((value.len(), &value[..head.len()]), (head.len() + size, &head[..]));
            #[cfg(target_os = "linux")]
            assert_eq!(split(&[&value[..], b"rest"].concat()), Some((OCTETS, &vec![7; size][..], &b"rest"[..])));
        }
        #[cfg(target_os = "linux")]
        for torn in [&[][..], &[4], &[4, 1], &[4, 0x80, 0], &[4, 0x82, 1], &[4, 0x85, 0, 0, 0, 0, 1, 7], &[4, 0x84, 255, 255, 255, 255, 7]]
        {
            assert_eq!(split(torn), None, "{torn:?}");
        }
        for size in 0..200u8 {
            let data: Vec<u8> = (0..size).map(|byte| byte.wrapping_mul(77)).collect();
            assert_eq!(CertificateDer::from_pem_slice(pem("CERTIFICATE", &data).as_bytes()).unwrap().as_ref(), data);
            assert_eq!(PrivatePkcs8KeyDer::from_pem_slice(pem("PRIVATE KEY", &data).as_bytes()).unwrap().secret_pkcs8_der(), data);
        }
    }
}
