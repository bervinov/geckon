//! Certificates of a company. A gateway that inspects its traffic replaces the certificates of sites with its own,
//! and the Mac trusts them because the administrator has added the authority of the gateway. Docker in Linux does not
//! know it and could not download a single image, so we give Docker the same ones. Apple's own authorities are not
//! needed: Linux has nearly the same. What the user has trusted is often meant for one site, Docker does not get it.

use std::{
    fs::{self, OpenOptions},
    io::{Result, Write},
    path::{Path, PathBuf},
    ptr::null,
    slice,
};

use crate::{
    apple::{Object, Ref, each, integer, same, text},
    der::pem,
    home::Home,
    text::note,
};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDataGetBytePtr(data: Ref) -> *const u8;
    fn CFDataGetLength(data: Ref) -> isize;
    fn CFDictionaryGetValue(dictionary: Ref, key: Ref) -> Ref;
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecPolicyAppleSSL: Ref;
    static kSecPolicyOid: Ref;
    fn SecCertificateCopyData(certificate: Ref) -> Ref;
    fn SecPolicyCopyProperties(policy: Ref) -> Ref;
    fn SecTrustSettingsCopyCertificates(domain: u32, list: *mut Ref) -> i32;
    fn SecTrustSettingsCopyTrustSettings(certificate: Ref, domain: u32, settings: *mut Ref) -> i32;
}

/// Who has decided whether to trust a certificate: the user or the administrator.
const USER: u32 = 0;
const ADMIN: u32 = 1;

/// Where guest/initrd/init puts them: Go programs take authorities from all files of this folder.
const PLACE: &str = "rootfs/ssl/certs/geckon.pem";

const BEGIN: &str = "-----BEGIN CERTIFICATE-----";

/// Is the setting certificates valid: off, on (macOS decides) or a PEM file.
pub fn understood(choice: &str) -> bool {
    matches!(choice, "on" | "off") || fs::read_to_string(choice).is_ok_and(|text| text.contains(BEGIN))
}

/// What to start Linux from: `plain`, or a copy of it that also holds the certificates.
pub fn initrd(home: &Home, plain: PathBuf) -> PathBuf {
    let own = home.initrd();
    let _ = fs::remove_file(&own);
    let certificates = match home.setting("certificates").as_deref() {
        Some("off") => return plain,
        None | Some("on") => trusted(),
        Some(file) => fs::read_to_string(file).unwrap_or_default(), // checked in system::check
    };
    let count = certificates.matches(BEGIN).count();
    if count == 0 {
        return plain;
    }
    match add(&plain, &own, certificates.as_bytes()) {
        Ok(()) => {
            note(&format!("Docker trusts the certificates of the organization: {count}"));
            own
        }
        Err(error) => {
            note(&format!("could not pass the certificates to Linux: {error}"));
            plain
        }
    }
}

/// A copy on the same disk takes no space, and the Linux kernel reads several archives in a row as one.
fn add(plain: &Path, own: &Path, certificates: &[u8]) -> Result<()> {
    let size = fs::copy(plain, own)?;
    OpenOptions::new().append(true).open(own)?.write_all(&archive(size, certificates))
}

/// A cpio archive with one file. Records start at multiples of 4 from the start of the whole file, which is `before` bytes back.
fn archive(before: u64, content: &[u8]) -> Vec<u8> {
    let mut archive = Vec::new();
    let fill = |archive: &mut Vec<u8>| archive.resize((archive.len() + before as usize).next_multiple_of(4) - before as usize, 0);
    fill(&mut archive);
    let folders = PLACE.match_indices('/').skip(1).map(|(end, _)| (&PLACE[..end], 0o40755, &[][..]));
    for (name, mode, content) in folders.chain([(PLACE, 0o100644, content), ("TRAILER!!!", 0, &[])]) {
        // File number, mode, owner, group, number of links, time, size, disk and device, length of the name, checksum.
        let numbers = [0, mode, 0, 0, 1, 0, content.len(), 0, 0, 0, 0, name.len() + 1, 0];
        archive.extend(b"070701");
        archive.extend(numbers.iter().flat_map(|number| format!("{number:08x}").into_bytes()));
        archive.extend(name.as_bytes());
        archive.push(0);
        fill(&mut archive);
        archive.extend(content);
        fill(&mut archive);
    }
    archive
}

/// Certificates that the administrator of this Mac trusts for sites, with no special conditions. A denial by the user wins.
fn trusted() -> String {
    // SAFETY: what functions with Copy in their name return lives while its Object
    // lives, and the bytes of a certificate are copied before it is released.
    unsafe {
        let mut list = null();
        SecTrustSettingsCopyCertificates(ADMIN, &mut list);
        let list = Object(list);
        let settings = |certificate, domain| {
            let mut settings = null();
            (SecTrustSettingsCopyTrustSettings(certificate, domain, &mut settings) == 0).then_some(Object(settings))
        };
        each(&list)
            .filter(|&certificate| {
                settings(certificate, USER).or_else(|| settings(certificate, ADMIN)).is_some_and(|settings| allows(&settings))
            })
            .map(|certificate| {
                let data = Object(SecCertificateCopyData(certificate));
                pem("CERTIFICATE", slice::from_raw_parts(CFDataGetBytePtr(data.0), CFDataGetLength(data.0) as usize))
            })
            .collect()
    }
}

/// Do the trust settings allow any site. An empty list means "always trust".
fn allows(settings: &Object) -> bool {
    const ALLOWED: [i32; 2] = [1, 2]; // trust as a root, trust as a root although it is not one
    const DENIED: i32 = 3;
    // SAFETY: `rule` is a dictionary from `settings`, and the caller holds that one.
    let value = |rule, key: &str| unsafe { CFDictionaryGetValue(rule, text(&format!("kSecTrustSettings{key}")).0) };
    // SAFETY: `policy` lives together with the dictionary it lies in, and Object holds its properties.
    let sites = |rule: &Ref| unsafe {
        let policy = value(*rule, "Policy");
        policy.is_null() || {
            let policy = Object(SecPolicyCopyProperties(policy));
            !policy.0.is_null() && same(CFDictionaryGetValue(policy.0, kSecPolicyOid), kSecPolicyAppleSSL)
        }
    };
    let rules: Vec<Ref> = each(settings).collect();
    // For one site, one program or one use does not yet mean for everybody.
    let plain = |rule: &&Ref| ["PolicyString", "Application", "KeyUsage"].iter().all(|key| value(**rule, key).is_null());
    // SAFETY: integer checks the kind of the value.
    let result = |rule: &Ref| unsafe { integer(value(*rule, "Result")) }.unwrap_or(ALLOWED[0]);
    let about = || rules.iter().filter(|rule| sites(rule));
    let denied = about().any(|rule| result(rule) == DENIED);
    rules.is_empty() || !denied && about().filter(plain).any(|rule| ALLOWED.contains(&result(rule)))
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;
    use crate::apple::{array, number};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: std::ffi::c_void;
        static kCFTypeDictionaryValueCallBacks: std::ffi::c_void;
        fn CFDictionaryCreate(
            allocator: Ref,
            keys: *const Ref,
            values: *const Ref,
            count: isize,
            key: *const std::ffi::c_void,
            value: *const std::ffi::c_void,
        ) -> Ref;
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecPolicyCreateSSL(server: u8, name: Ref) -> Ref;
        fn SecPolicyCreateBasicX509() -> Ref;
    }

    fn rule(values: Vec<(&str, Object)>) -> Object {
        let keys: Vec<_> = values.iter().map(|(key, _)| text(&format!("kSecTrustSettings{key}"))).collect();
        let (keys, values): (Vec<_>, Vec<_>) = (keys.iter().map(|key| key.0).collect(), values.iter().map(|(_, value)| value.0).collect());
        let (one, two) = (&raw const kCFTypeDictionaryKeyCallBacks, &raw const kCFTypeDictionaryValueCallBacks);
        Object(unsafe { CFDictionaryCreate(null(), keys.as_ptr(), values.as_ptr(), keys.len() as isize, one, two) })
    }

    #[test]
    fn only_for_every_site() {
        let ssl = || ("Policy", Object(unsafe { SecPolicyCreateSSL(1, null()) }));
        let mail = || ("Policy", Object(unsafe { SecPolicyCreateBasicX509() }));
        let result = |code| ("Result", number(code));
        let is = |rules: &[Object], wanted, what: &str| assert_eq!(allows(&array(rules)), wanted, "{what}");
        is(&[], true, "trust always");
        is(&[rule(vec![])], true, "trust always, written in another way");
        is(&[rule(vec![ssl(), result(1)])], true, "sites");
        is(&[rule(vec![mail(), result(1)]), rule(vec![ssl(), result(2)])], true, "sites too");
        is(&[rule(vec![mail(), result(1)])], false, "not sites");
        is(&[rule(vec![result(4)])], false, "neither yes nor no");
        is(&[rule(vec![result(3)])], false, "denied");
        is(&[rule(vec![result(1)]), rule(vec![ssl(), result(3)])], false, "denied for sites");
        is(&[rule(vec![ssl(), ("PolicyString", text("one.corp")), result(1)])], false, "one site");
        is(&[rule(vec![ssl(), ("KeyUsage", number(1)), result(1)])], false, "one use");
    }

    /// Another program can read what was added too, wherever it begins.
    #[test]
    fn adds_a_file_to_the_archive() {
        let folder = std::env::temp_dir().join(format!("geckon-roots-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let (plain, own, part) = (folder.join("plain"), folder.join("own"), folder.join("part"));
        for size in 0..5 {
            fs::write(&plain, vec![7; size]).unwrap();
            for content in [&b"one"[..], b"four", &[b'x'; 5000]] {
                add(&plain, &own, content).unwrap();
                let whole = fs::read(&own).unwrap();
                assert_eq!((whole.len() % 4, &whole[..size]), (0, &vec![7; size][..]));
                fs::write(&part, &whole[size.next_multiple_of(4)..]).unwrap();
                let tar = |keys: &str| {
                    Command::new("bsdtar").arg(keys).arg(&part).args((keys == "-xOf").then_some(PLACE)).output().unwrap().stdout
                };
                assert_eq!(tar("-xOf"), content);
                assert_eq!(String::from_utf8(tar("-tf")).unwrap(), "rootfs/ssl\nrootfs/ssl/certs\nrootfs/ssl/certs/geckon.pem\n");
            }
        }
        fs::remove_dir_all(&folder).unwrap();
    }
}
