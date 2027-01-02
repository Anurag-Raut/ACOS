//! Integration tests for APK signature-scheme verification.

use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use raydo_apk::Apk;
use raydo_services::apk_verify::{verify_apk, SignatureScheme};
use raydo_test_support::require_some;
use sha2::{Digest, Sha256, Sha512};

const ID_V2: u32 = 0x7109_871a;
const ID_V3: u32 = 0xf053_68c0;
const ID_V3_1: u32 = 0x1b93_ad61;
const STRIPPING_PROTECTION_ATTR: u32 = 0xbeeff00d;
const PROOF_OF_ROTATION_ATTR: u32 = 0x3ba06f8c;
const ROTATION_MIN_SDK_ATTR: u32 = 0x559f_8b02;
const DEV_RELEASE_ATTR: u32 = 0xc2a6b3ba;

const SIG_RSA_PSS_SHA256: u32 = 0x0101;
const SIG_RSA_PSS_SHA512: u32 = 0x0102;
const SIG_RSA_PKCS1_SHA256: u32 = 0x0103;
const SIG_RSA_PKCS1_SHA512: u32 = 0x0104;
const SIG_ECDSA_SHA256: u32 = 0x0201;
const SIG_ECDSA_SHA512: u32 = 0x0202;
const SIG_DSA_SHA256: u32 = 0x0301;
const SIG_VERITY_RSA_PKCS1_SHA256: u32 = 0x0421;
const SIG_VERITY_ECDSA_SHA256: u32 = 0x0423;
const SIG_VERITY_DSA_SHA256: u32 = 0x0425;

const DIGEST_CHUNKED_SHA256: u32 = 1;
const DIGEST_CHUNKED_SHA512: u32 = 2;
const DIGEST_CHUNKED_VERITY_SHA256: u32 = 3;

const OID_MD5: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x02, 0x05];
const OID_SHA1: &[u8] = &[0x2b, 0x0e, 0x03, 0x02, 0x1a];
const OID_SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const OID_SHA384: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
const OID_SHA512: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03];
const OID_MD5_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x04];
const OID_SHA1_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x05];
const OID_SHA256_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
const OID_SHA384_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c];
const OID_SHA512_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d];
const OID_SHA1_ECDSA: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x01];
const OID_SHA256_ECDSA: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const OID_SHA384_ECDSA: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];
const OID_SHA512_ECDSA: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x04];
const OID_SHA1_DSA: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x38, 0x04, 0x03];
const OID_SHA256_DSA: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x02];
const OID_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01];
const OID_SIGNED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
const OID_CONTENT_TYPE: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x03];
const OID_MESSAGE_DIGEST: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x04];

const MARKER: &[u8] = b"Raydo-APK-VERIFY-CONTENT-MARKER";

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "raydo-apkverify-{}-{id}-{label}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn openssl_available() -> bool {
    Command::new("openssl")
        .arg("version")
        .output()
        .is_ok_and(|out| out.status.success())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyKind {
    Rsa,
    P256,
    P384,
    P521,
    Dsa,
}

#[derive(Clone)]
struct KeyMaterial {
    key_pem: PathBuf,
    cert_der: Vec<u8>,
    spki_der: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HashAlg {
    Md5,
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl HashAlg {
    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Md5 => {
                let mut md = openssl_digest_direct("md5", data);
                md.truncate(16);
                md
            }
            Self::Sha1 => openssl_digest_direct("sha1", data),
            Self::Sha256 => openssl_digest_direct("sha256", data),
            Self::Sha384 => openssl_digest_direct("sha384", data),
            Self::Sha512 => openssl_digest_direct("sha512", data),
        }
    }

    fn openssl_flag(self) -> &'static str {
        match self {
            Self::Md5 => "-md5",
            Self::Sha1 => "-sha1",
            Self::Sha256 => "-sha256",
            Self::Sha384 => "-sha384",
            Self::Sha512 => "-sha512",
        }
    }

    fn oid(self) -> &'static [u8] {
        match self {
            Self::Md5 => OID_MD5,
            Self::Sha1 => OID_SHA1,
            Self::Sha256 => OID_SHA256,
            Self::Sha384 => OID_SHA384,
            Self::Sha512 => OID_SHA512,
        }
    }

    fn jar_attr(self) -> &'static str {
        match self {
            Self::Md5 => panic!("MD5 is not an accepted JAR manifest digest"),
            Self::Sha1 => "SHA1",
            Self::Sha256 => "SHA-256",
            Self::Sha384 => "SHA-384",
            Self::Sha512 => "SHA-512",
        }
    }
}

fn openssl_digest_direct(name: &str, data: &[u8]) -> Vec<u8> {
    use sha2::Digest as _;
    match name {
        "md5" => md5_digest(data),
        "sha1" => sha1_digest(data),
        "sha256" => Sha256::digest(data).to_vec(),
        "sha384" => {
            use sha2::Sha384;
            Sha384::digest(data).to_vec()
        }
        "sha512" => Sha512::digest(data).to_vec(),
        _ => unreachable!(),
    }
}

fn md5_digest(data: &[u8]) -> Vec<u8> {
    let dir = TempDir::new("md5");
    let input = dir.path.join("input.bin");
    std::fs::write(&input, data).expect("write md5 input");
    let out = Command::new("openssl")
        .args(["dgst", "-md5", "-binary"])
        .arg(&input)
        .output()
        .expect("run openssl md5");
    assert!(out.status.success(), "openssl md5 failed");
    out.stdout
        .windows(16)
        .next_back()
        .expect("md5 bytes")
        .to_vec()
}

fn sha1_digest(data: &[u8]) -> Vec<u8> {
    use sha2::Digest as _;
    sha1::Sha1::digest(data).to_vec()
}

fn run_checked(cmd: &mut Command) {
    let out = cmd.output().expect("spawn command");
    assert!(
        out.status.success(),
        "command failed: {cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn generate_key(dir: &TempDir, name: &str, kind: KeyKind) -> KeyMaterial {
    let key = dir.path.join(format!("{name}.key.pem"));
    let cert = dir.path.join(format!("{name}.cert.pem"));
    let cert_der = dir.path.join(format!("{name}.cert.der"));
    let spki_der = dir.path.join(format!("{name}.spki.der"));
    let subject = format!("/CN=Raydo-{name}");
    match kind {
        KeyKind::Rsa => {
            run_checked(
                Command::new("openssl").args([
                    "req",
                    "-x509",
                    "-newkey",
                    "rsa:2048",
                    "-nodes",
                    "-keyout",
                    key.to_str().unwrap(),
                    "-out",
                    cert.to_str().unwrap(),
                    "-subj",
                    &subject,
                    "-days",
                    "3650",
                    "-sha256",
                ]),
            );
        }
        KeyKind::P256 | KeyKind::P384 | KeyKind::P521 => {
            let curve = match kind {
                KeyKind::P256 => "prime256v1",
                KeyKind::P384 => "secp384r1",
                KeyKind::P521 => "secp521r1",
                _ => unreachable!(),
            };
            run_checked(
                Command::new("openssl").args([
                    "ecparam",
                    "-name",
                    curve,
                    "-genkey",
                    "-noout",
                    "-out",
                    key.to_str().unwrap(),
                ]),
            );
            run_checked(
                Command::new("openssl").args([
                    "req",
                    "-x509",
                    "-new",
                    "-key",
                    key.to_str().unwrap(),
                    "-out",
                    cert.to_str().unwrap(),
                    "-subj",
                    &subject,
                    "-days",
                    "3650",
                    "-sha256",
                ]),
            );
        }
        KeyKind::Dsa => {
            let params = dir.path.join(format!("{name}.dsaparam.pem"));
            run_checked(
                Command::new("openssl").args([
                    "dsaparam",
                    "-out",
                    params.to_str().unwrap(),
                    "2048",
                ]),
            );
            run_checked(
                Command::new("openssl").args([
                    "gendsa",
                    "-out",
                    key.to_str().unwrap(),
                    params.to_str().unwrap(),
                ]),
            );
            run_checked(
                Command::new("openssl").args([
                    "req",
                    "-x509",
                    "-new",
                    "-key",
                    key.to_str().unwrap(),
                    "-out",
                    cert.to_str().unwrap(),
                    "-subj",
                    &subject,
                    "-days",
                    "3650",
                    "-sha256",
                ]),
            );
        }
    }
    run_checked(
        Command::new("openssl").args([
            "x509",
            "-in",
            cert.to_str().unwrap(),
            "-outform",
            "DER",
            "-out",
            cert_der.to_str().unwrap(),
        ]),
    );
    run_checked(
        Command::new("openssl").args([
            "pkey",
            "-in",
            key.to_str().unwrap(),
            "-pubout",
            "-outform",
            "DER",
            "-out",
            spki_der.to_str().unwrap(),
        ]),
    );
    KeyMaterial {
        key_pem: key,
        cert_der: std::fs::read(&cert_der).expect("read cert DER"),
        spki_der: std::fs::read(&spki_der).expect("read spki DER"),
    }
}

#[derive(Clone, Copy)]
enum SignSpec {
    RsaPssSha256,
    RsaPssSha512,
    RsaPkcs1(HashAlg),
    Ecdsa(HashAlg),
    Dsa(HashAlg),
}

fn sign_message(dir: &TempDir, key: &KeyMaterial, spec: SignSpec, message: &[u8]) -> Vec<u8> {
    let message_path = dir.path.join("sign-message.bin");
    let signature_path = dir.path.join("sign-output.bin");
    std::fs::write(&message_path, message).expect("write sign message");
    let mut cmd = Command::new("openssl");
    cmd.arg("dgst");
    match spec {
        SignSpec::RsaPssSha256 => {
            cmd.args(["-sha256", "-sigopt", "rsa_padding_mode:pss", "-sigopt", "rsa_pss_saltlen:32"]);
        }
        SignSpec::RsaPssSha512 => {
            cmd.args(["-sha512", "-sigopt", "rsa_padding_mode:pss", "-sigopt", "rsa_pss_saltlen:64"]);
        }
        SignSpec::RsaPkcs1(hash) | SignSpec::Ecdsa(hash) | SignSpec::Dsa(hash) => {
            cmd.arg(hash.openssl_flag());
        }
    }
    cmd.arg("-sign").arg(&key.key_pem);
    cmd.arg("-out").arg(&signature_path).arg(&message_path);
    run_checked(&mut cmd);
    std::fs::read(&signature_path).expect("read signature")
}

fn find_eocd(bytes: &[u8]) -> usize {
    let min = bytes.len().saturating_sub(22 + 0xffff);
    for pos in (min..=bytes.len() - 22).rev() {
        if &bytes[pos..pos + 4] == b"PK\x05\x06" {
            let comment = u16::from_le_bytes([bytes[pos + 20], bytes[pos + 21]]) as usize;
            if pos + 22 + comment == bytes.len() {
                return pos;
            }
        }
    }
    panic!("EOCD not found");
}

fn read_u32(bytes: &[u8], pos: usize) -> u32 {
    u32::from_le_bytes(bytes[pos..pos + 4].try_into().expect("u32"))
}

fn lp(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    out
}

fn chunked_content_digest(base: &[u8], use_sha512: bool) -> Vec<u8> {
    let eocd = find_eocd(base);
    let cd_size = read_u32(base, eocd + 12) as usize;
    let cd_offset = read_u32(base, eocd + 16) as usize;
    assert_eq!(cd_offset + cd_size, eocd);
    let mut patched_eocd = base[eocd..].to_vec();
    patched_eocd[16..20].copy_from_slice(&(cd_offset as u32).to_le_bytes());
    let sections: [&[u8]; 3] = [
        &base[..cd_offset],
        &base[cd_offset..eocd],
        &patched_eocd,
    ];
    const CHUNK: usize = 1024 * 1024;
    if !use_sha512 {
        let mut chunk_digests = Vec::new();
        for section in sections {
            for chunk in section.chunks(CHUNK) {
                let mut h = Sha256::new();
                h.update([0xa5]);
                h.update((chunk.len() as u32).to_le_bytes());
                h.update(chunk);
                chunk_digests.push(h.finalize());
            }
        }
        let mut top = Sha256::new();
        top.update([0x5a]);
        top.update((chunk_digests.len() as u32).to_le_bytes());
        for digest in chunk_digests {
            top.update(digest);
        }
        top.finalize().to_vec()
    } else {
        let mut chunk_digests = Vec::new();
        for section in sections {
            for chunk in section.chunks(CHUNK) {
                let mut h = Sha512::new();
                h.update([0xa5]);
                h.update((chunk.len() as u32).to_le_bytes());
                h.update(chunk);
                chunk_digests.push(h.finalize());
            }
        }
        let mut top = Sha512::new();
        top.update([0x5a]);
        top.update((chunk_digests.len() as u32).to_le_bytes());
        for digest in chunk_digests {
            top.update(digest);
        }
        top.finalize().to_vec()
    }
}

fn verity_content_digest(base: &[u8]) -> Vec<u8> {
    let salt = [0u8; 8];
    let mut blocks = base.to_vec();
    let rem = blocks.len() % 4096;
    if rem != 0 {
        blocks.resize(blocks.len() + (4096 - rem), 0);
    }
    let mut level = Vec::new();
    for chunk in blocks.chunks(4096) {
        let mut h = Sha256::new();
        h.update(salt);
        h.update(chunk);
        level.extend_from_slice(&h.finalize());
    }
    pad_verity_level(&mut level);
    while level.len() > 4096 {
        let mut next = Vec::new();
        for chunk in level.chunks(4096) {
            let mut h = Sha256::new();
            h.update(salt);
            h.update(chunk);
            next.extend_from_slice(&h.finalize());
        }
        pad_verity_level(&mut next);
        level = next;
    }
    let mut root_hasher = Sha256::new();
    root_hasher.update(salt);
    root_hasher.update(&level[..4096]);
    let root = root_hasher.finalize();
    let mut digest = Vec::with_capacity(40);
    digest.extend_from_slice(&root);
    digest.extend_from_slice(&(base.len() as i64).to_le_bytes());
    digest
}

fn pad_verity_level(level: &mut Vec<u8>) {
    let target = if level.is_empty() {
        4096
    } else {
        level.len().div_ceil(4096) * 4096
    };
    level.resize(target, 0);
}

fn content_digest_bytes(base: &[u8], alg: u32) -> Vec<u8> {
    match alg {
        DIGEST_CHUNKED_SHA256 => chunked_content_digest(base, false),
        DIGEST_CHUNKED_SHA512 => chunked_content_digest(base, true),
        DIGEST_CHUNKED_VERITY_SHA256 => verity_content_digest(base),
        other => panic!("unsupported content digest {other}"),
    }
}

fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, data) in entries {
            writer.start_file(*name, options).expect("start zip entry");
            writer.write_all(data).expect("write zip entry");
        }
        writer.finish().expect("finish zip");
    }
    cursor.into_inner()
}

fn build_base_apk(aligned: bool) -> Vec<u8> {
    let mut pad_len = 0usize;
    loop {
        let padding = vec![0u8; pad_len];
        let mut entries: Vec<(&str, &[u8])> = vec![
            ("AndroidManifest.xml", b"raydo-test-manifest"),
            ("assets/payload.bin", MARKER),
        ];
        if pad_len > 0 {
            entries.push(("assets/pad.bin", &padding));
        }
        let bytes = build_zip(&entries);
        if !aligned {
            return bytes;
        }
        let eocd = find_eocd(&bytes);
        let cd_offset = read_u32(&bytes, eocd + 16) as usize;
        let rem = cd_offset % 4096;
        if rem == 0 {
            return bytes;
        }
        pad_len += 4096 - rem;
    }
}

fn rewrite_zip_entry(apk: &[u8], target: &str, mutate: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut archive = zip::ZipArchive::new(Cursor::new(apk)).expect("zip archive");
    let mut out = Cursor::new(Vec::new());
    let mut mutate = Some(mutate);
    {
        let mut writer = zip::ZipWriter::new(&mut out);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).expect("zip entry");
            let name = entry.name().to_string();
            if name == target {
                let mut data = Vec::new();
                entry.read_to_end(&mut data).expect("read target entry");
                (mutate.take().expect("unique target entry"))(&mut data);
                writer.start_file(&name, options).expect("start target");
                writer.write_all(&data).expect("write target");
            } else if entry.is_dir() {
                writer.add_directory(&name, options).expect("add directory");
            } else {
                writer.raw_copy_file(entry).expect("raw copy entry");
            }
        }
        writer.finish().expect("finish zip");
    }
    assert!(mutate.is_none(), "target entry {target} was not found");
    out.into_inner()
}

fn append_zip_entry(apk: &[u8], name: &str, data: &[u8]) -> Vec<u8> {
    let mut archive = zip::ZipArchive::new(Cursor::new(apk)).expect("zip archive");
    let mut out = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut out);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for index in 0..archive.len() {
            let entry = archive.by_index(index).expect("zip entry");
            let entry_name = entry.name().to_string();
            if entry.is_dir() {
                writer.add_directory(&entry_name, options).expect("add directory");
            } else {
                writer.raw_copy_file(entry).expect("raw copy entry");
            }
        }
        writer.start_file(name, options).expect("start appended entry");
        writer.write_all(data).expect("write appended entry");
        writer.finish().expect("finish zip");
    }
    out.into_inner()
}

fn flip_marker(apk: &[u8]) -> Vec<u8> {
    let positions: Vec<usize> = apk
        .windows(MARKER.len())
        .enumerate()
        .filter(|(_, window)| *window == MARKER)
        .map(|(index, _)| index)
        .collect();
    assert_eq!(positions.len(), 1, "unique content marker");
    let mut mutated = apk.to_vec();
    mutated[positions[0]] ^= 0xff;
    mutated
}

fn encode_attr(id: u32, body: &[u8]) -> Vec<u8> {
    let mut attr = id.to_le_bytes().to_vec();
    attr.extend_from_slice(body);
    lp(&attr)
}

fn encode_attrs(attrs: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (id, body) in attrs {
        out.extend_from_slice(&encode_attr(*id, body));
    }
    out
}

struct Record {
    alg: u32,
    digest_alg: u32,
    sign: Option<SignSpec>,
    tamper: bool,
}

fn scheme_pair(
    dir: &TempDir,
    base: &[u8],
    scheme: u32,
    sign_key: &KeyMaterial,
    embedded: &KeyMaterial,
    public_key_spki: &[u8],
    records: &[Record],
    min_sdk: u32,
    max_sdk: u32,
    attrs: &[(u32, Vec<u8>)],
) -> (u32, Vec<u8>) {
    let is_v3 = scheme == ID_V3 || scheme == ID_V3_1;
    let mut digest_records = Vec::new();
    let mut digest_cache: Vec<(u32, Vec<u8>)> = Vec::new();
    for record in records {
        let digest = match digest_cache
            .iter()
            .find(|(alg, _)| *alg == record.digest_alg)
        {
            Some((_, value)) => value.clone(),
            None => {
                let value = content_digest_bytes(base, record.digest_alg);
                digest_cache.push((record.digest_alg, value.clone()));
                value
            }
        };
        let mut digest_record = record.alg.to_le_bytes().to_vec();
        digest_record.extend_from_slice(&lp(&digest));
        digest_records.extend_from_slice(&lp(&digest_record));
    }
    let digests = lp(&digest_records);
    let mut certificates = Vec::new();
    let cert_record = lp(&embedded.cert_der);
    certificates.extend_from_slice(&cert_record);
    let certificates = lp(&certificates);
    let attrs_bytes = encode_attrs(attrs);
    let signed_data = if is_v3 {
        let mut data = digests;
        data.extend_from_slice(&certificates);
        data.extend_from_slice(&min_sdk.to_le_bytes());
        data.extend_from_slice(&max_sdk.to_le_bytes());
        data.extend_from_slice(&lp(&attrs_bytes));
        data
    } else {
        let mut data = digests;
        data.extend_from_slice(&certificates);
        data.extend_from_slice(&lp(&attrs_bytes));
        data
    };
    let mut signature_records = Vec::new();
    for record in records {
        let mut signature = match record.sign {
            Some(spec) => sign_message(dir, sign_key, spec, &signed_data),
            None => Vec::new(),
        };
        if record.tamper {
            assert!(!signature.is_empty());
            let last = signature.len() - 1;
            signature[last] ^= 0xff;
        }
        let mut signature_record = record.alg.to_le_bytes().to_vec();
        signature_record.extend_from_slice(&lp(&signature));
        signature_records.extend_from_slice(&lp(&signature_record));
    }
    let signatures = lp(&signature_records);
    let public_key = lp(public_key_spki);
    let mut signer = lp(&signed_data);
    if is_v3 {
        signer.extend_from_slice(&min_sdk.to_le_bytes());
        signer.extend_from_slice(&max_sdk.to_le_bytes());
    }
    signer.extend_from_slice(&signatures);
    signer.extend_from_slice(&public_key);
    let signers = lp(&signer);
    let value = lp(&signers);
    (scheme, value)
}

fn assemble_signed_apk(base: &[u8], pair_values: &[(u32, Vec<u8>)], pad_to_4096: bool) -> Vec<u8> {
    let eocd = find_eocd(base);
    let cd_size = read_u32(base, eocd + 12) as usize;
    let cd_offset = read_u32(base, eocd + 16) as usize;
    assert_eq!(cd_offset + cd_size, eocd);
    let mut pairs = pair_values.to_vec();
    if pad_to_4096 {
        assert_eq!(cd_offset % 4096, 0);
        let pairs_len: usize = pairs.iter().map(|(_, value)| 12 + value.len()).sum();
        let rem = (32 + pairs_len) % 4096;
        if rem != 0 {
            let mut needed = 4096 - rem;
            if needed < 12 {
                needed += 4096;
            }
            pairs.push((0x0bad_f00d, vec![0u8; needed - 12]));
        }
    }
    let mut pair_bytes = Vec::new();
    for (id, value) in &pairs {
        let len = 4u64 + value.len() as u64;
        pair_bytes.extend_from_slice(&len.to_le_bytes());
        pair_bytes.extend_from_slice(&id.to_le_bytes());
        pair_bytes.extend_from_slice(value);
    }
    let size_field = (pair_bytes.len() + 24) as u64;
    let mut block = Vec::new();
    block.extend_from_slice(&size_field.to_le_bytes());
    block.extend_from_slice(&pair_bytes);
    block.extend_from_slice(&size_field.to_le_bytes());
    block.extend_from_slice(b"APK Sig Block 42");
    if pad_to_4096 {
        assert_eq!(block.len() % 4096, 0);
    }
    let new_cd_offset = cd_offset + block.len();
    let mut out = Vec::new();
    out.extend_from_slice(&base[..cd_offset]);
    out.extend_from_slice(&block);
    out.extend_from_slice(&base[cd_offset..eocd]);
    let mut final_eocd = base[eocd..].to_vec();
    final_eocd[16..20].copy_from_slice(&(new_cd_offset as u32).to_le_bytes());
    out.extend_from_slice(&final_eocd);
    out
}

fn parse_apk(bytes: &[u8]) -> Apk {
    Apk::from_bytes(bytes.to_vec()).expect("parse APK")
}

fn verify(bytes: &[u8], target_sdk: u32) -> Result<(SignatureScheme, Vec<Vec<u8>>), String> {
    let apk = parse_apk(bytes);
    verify_apk(&apk, target_sdk).map(|verified| (verified.scheme, verified.signers))
}

fn assert_negative_signature(bytes: &[u8], target_sdk: u32, context: &str) {
    let err = verify(bytes, target_sdk).expect_err(context);
    assert!(
        err.to_ascii_lowercase().contains("signature") || err.contains("did not verify"),
        "{context}: unexpected error: {err}"
    );
}

fn assert_negative_content(bytes: &[u8], target_sdk: u32, context: &str) {
    let err = verify(bytes, target_sdk).expect_err(context);
    assert!(
        err.to_ascii_lowercase().contains("digest"),
        "{context}: unexpected error: {err}"
    );
}

#[test]
fn v2_and_v3_signature_algorithms_positive_and_negative() {
    let Some(()) = require_some(
        openssl_available().then_some(()),
        "v2_and_v3_signature_algorithms_positive_and_negative",
        "openssl is required to generate test keys and signatures",
    ) else {
        return;
    };
    let dir = TempDir::new("v2v3");
    let rsa_a = generate_key(&dir, "rsa-a", KeyKind::Rsa);
    let rsa_b = generate_key(&dir, "rsa-b", KeyKind::Rsa);
    let p256_a = generate_key(&dir, "p256-a", KeyKind::P256);
    let p256_b = generate_key(&dir, "p256-b", KeyKind::P256);
    let p384_a = generate_key(&dir, "p384-a", KeyKind::P384);
    let p384_b = generate_key(&dir, "p384-b", KeyKind::P384);
    let p521_a = generate_key(&dir, "p521-a", KeyKind::P521);
    let p521_b = generate_key(&dir, "p521-b", KeyKind::P521);
    let dsa_a = generate_key(&dir, "dsa-a", KeyKind::Dsa);
    let dsa_b = generate_key(&dir, "dsa-b", KeyKind::Dsa);
    let base = build_base_apk(true);
    let variants: Vec<(&str, u32, u32, SignSpec, &KeyMaterial, &KeyMaterial)> = vec![
        ("rsa-pkcs1-sha256", SIG_RSA_PKCS1_SHA256, DIGEST_CHUNKED_SHA256, SignSpec::RsaPkcs1(HashAlg::Sha256), &rsa_a, &rsa_b),
        ("rsa-pkcs1-sha512", SIG_RSA_PKCS1_SHA512, DIGEST_CHUNKED_SHA512, SignSpec::RsaPkcs1(HashAlg::Sha512), &rsa_a, &rsa_b),
        ("rsa-pss-sha256", SIG_RSA_PSS_SHA256, DIGEST_CHUNKED_SHA256, SignSpec::RsaPssSha256, &rsa_a, &rsa_b),
        ("rsa-pss-sha512", SIG_RSA_PSS_SHA512, DIGEST_CHUNKED_SHA512, SignSpec::RsaPssSha512, &rsa_a, &rsa_b),
        ("ecdsa-p256-sha256", SIG_ECDSA_SHA256, DIGEST_CHUNKED_SHA256, SignSpec::Ecdsa(HashAlg::Sha256), &p256_a, &p256_b),
        ("ecdsa-p256-sha512", SIG_ECDSA_SHA512, DIGEST_CHUNKED_SHA512, SignSpec::Ecdsa(HashAlg::Sha512), &p256_a, &p256_b),
        ("ecdsa-p384-sha256", SIG_ECDSA_SHA256, DIGEST_CHUNKED_SHA256, SignSpec::Ecdsa(HashAlg::Sha256), &p384_a, &p384_b),
        ("ecdsa-p384-sha512", SIG_ECDSA_SHA512, DIGEST_CHUNKED_SHA512, SignSpec::Ecdsa(HashAlg::Sha512), &p384_a, &p384_b),
        ("ecdsa-p521-sha256", SIG_ECDSA_SHA256, DIGEST_CHUNKED_SHA256, SignSpec::Ecdsa(HashAlg::Sha256), &p521_a, &p521_b),
        ("ecdsa-p521-sha512", SIG_ECDSA_SHA512, DIGEST_CHUNKED_SHA512, SignSpec::Ecdsa(HashAlg::Sha512), &p521_a, &p521_b),
        ("dsa-sha256", SIG_DSA_SHA256, DIGEST_CHUNKED_SHA256, SignSpec::Dsa(HashAlg::Sha256), &dsa_a, &dsa_b),
        ("verity-rsa-sha256", SIG_VERITY_RSA_PKCS1_SHA256, DIGEST_CHUNKED_VERITY_SHA256, SignSpec::RsaPkcs1(HashAlg::Sha256), &rsa_a, &rsa_b),
        ("verity-ecdsa-sha256", SIG_VERITY_ECDSA_SHA256, DIGEST_CHUNKED_VERITY_SHA256, SignSpec::Ecdsa(HashAlg::Sha256), &p256_a, &p256_b),
        ("verity-dsa-sha256", SIG_VERITY_DSA_SHA256, DIGEST_CHUNKED_VERITY_SHA256, SignSpec::Dsa(HashAlg::Sha256), &dsa_a, &dsa_b),
    ];
    for (label, alg, digest_alg, sign_spec, key_a, key_b) in variants {
        for (scheme, scheme_id, expected_scheme) in [
            ("v2", ID_V2, SignatureScheme::V2),
            ("v3", ID_V3, SignatureScheme::V3),
        ] {
            let records = [Record {
                alg,
                digest_alg,
                sign: Some(sign_spec),
                tamper: false,
            }];
            let pair = scheme_pair(
                &dir,
                &base,
                scheme_id,
                key_a,
                key_a,
                &key_a.spki_der,
                &records,
                34,
                34,
                &[],
            );
            let positive = assemble_signed_apk(
                &base,
                &[pair],
                digest_alg == DIGEST_CHUNKED_VERITY_SHA256,
            );
            let (verified_scheme, signers) = verify(&positive, 34)
                .unwrap_or_else(|e| panic!("{label}/{scheme} positive failed: {e}"));
            assert_eq!(verified_scheme, expected_scheme, "{label}/{scheme}");
            assert_eq!(signers, vec![key_a.cert_der.clone()], "{label}/{scheme}");

            let changed_content = flip_marker(&positive);
            assert_negative_content(
                &changed_content,
                34,
                &format!("{label}/{scheme} changed content"),
            );

            let tampered_records = [Record {
                alg,
                digest_alg,
                sign: Some(sign_spec),
                tamper: true,
            }];
            let tampered_pair = scheme_pair(
                &dir,
                &base,
                scheme_id,
                key_a,
                key_a,
                &key_a.spki_der,
                &tampered_records,
                34,
                34,
                &[],
            );
            let tampered = assemble_signed_apk(
                &base,
                &[tampered_pair],
                digest_alg == DIGEST_CHUNKED_VERITY_SHA256,
            );
            assert_negative_signature(
                &tampered,
                34,
                &format!("{label}/{scheme} changed signature"),
            );

            let other_key_pair = scheme_pair(
                &dir,
                &base,
                scheme_id,
                key_a,
                key_b,
                &key_b.spki_der,
                &records,
                34,
                34,
                &[],
            );
            let other_key = assemble_signed_apk(
                &base,
                &[other_key_pair],
                digest_alg == DIGEST_CHUNKED_VERITY_SHA256,
            );
            assert_negative_signature(
                &other_key,
                34,
                &format!("{label}/{scheme} other key in certificate"),
            );
        }
    }
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 63) as usize] as char);
        out.push(TABLE[((triple >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn der_len(len: usize) -> Vec<u8> {
    if len < 0x80 {
        vec![len as u8]
    } else if len <= 0xff {
        vec![0x81, len as u8]
    } else if len <= 0xffff {
        vec![0x82, (len >> 8) as u8, len as u8]
    } else {
        vec![
            0x83,
            (len >> 16) as u8,
            (len >> 8) as u8,
            len as u8,
        ]
    }
}

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend_from_slice(&der_len(content.len()));
    out.extend_from_slice(content);
    out
}

fn seq(items: &[&[u8]]) -> Vec<u8> {
    let mut content = Vec::new();
    for item in items {
        content.extend_from_slice(item);
    }
    tlv(0x30, &content)
}

fn set(items: &[&[u8]]) -> Vec<u8> {
    let mut content = Vec::new();
    for item in items {
        content.extend_from_slice(item);
    }
    tlv(0x31, &content)
}

fn oid(bytes: &[u8]) -> Vec<u8> {
    tlv(0x06, bytes)
}

fn integer(bytes: &[u8]) -> Vec<u8> {
    tlv(0x02, bytes)
}

fn octet(bytes: &[u8]) -> Vec<u8> {
    tlv(0x04, bytes)
}

fn null_der() -> Vec<u8> {
    vec![0x05, 0x00]
}

fn der_read(data: &[u8], pos: &mut usize) -> (u8, Vec<u8>, Vec<u8>) {
    let start = *pos;
    let tag = data[start];
    let first = data[start + 1];
    let (len, header_len) = if first & 0x80 == 0 {
        (first as usize, 2usize)
    } else {
        let count = (first & 0x7f) as usize;
        let mut len = 0usize;
        for i in 0..count {
            len = (len << 8) | data[start + 2 + i] as usize;
        }
        (len, 2 + count)
    };
    let content_start = start + header_len;
    let end = content_start + len;
    let content = data[content_start..end].to_vec();
    let full = data[start..end].to_vec();
    *pos = end;
    (tag, content, full)
}

fn cert_issuer_serial(cert_der: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut pos = 0usize;
    let (tag, content, _) = der_read(cert_der, &mut pos);
    assert_eq!(tag, 0x30);
    let mut p = 0usize;
    let (tbs_tag, tbs, _) = der_read(&content, &mut p);
    assert_eq!(tbs_tag, 0x30);
    let mut t = 0usize;
    let mut first = der_read(&tbs, &mut t);
    if first.0 == 0xa0 {
        first = der_read(&tbs, &mut t);
    }
    assert_eq!(first.0, 0x02);
    let serial = first.2;
    let (sig_tag, _, _) = der_read(&tbs, &mut t);
    assert_eq!(sig_tag, 0x30);
    let (issuer_tag, _, issuer) = der_read(&tbs, &mut t);
    assert_eq!(issuer_tag, 0x30);
    (issuer, serial)
}

fn digest_alg_ident(hash: HashAlg) -> Vec<u8> {
    seq(&[&oid(hash.oid()), &null_der()])
}

fn signature_alg_ident(key_kind: KeyKind, hash: HashAlg) -> (Vec<u8>, SignSpec) {
    let (sign_oid, spec) = match key_kind {
        KeyKind::Rsa => {
            let s = SignSpec::RsaPkcs1(hash);
            let oid_bytes = match hash {
                HashAlg::Md5 => OID_MD5_RSA,
                HashAlg::Sha1 => OID_SHA1_RSA,
                HashAlg::Sha256 => OID_SHA256_RSA,
                HashAlg::Sha384 => OID_SHA384_RSA,
                HashAlg::Sha512 => OID_SHA512_RSA,
            };
            (oid_bytes, s)
        }
        KeyKind::P256 | KeyKind::P384 | KeyKind::P521 => {
            let s = SignSpec::Ecdsa(hash);
            let oid_bytes = match hash {
                HashAlg::Sha1 => OID_SHA1_ECDSA,
                HashAlg::Sha256 => OID_SHA256_ECDSA,
                HashAlg::Sha384 => OID_SHA384_ECDSA,
                HashAlg::Sha512 => OID_SHA512_ECDSA,
                HashAlg::Md5 => panic!("MD5 ECDSA is unsupported"),
            };
            (oid_bytes, s)
        }
        KeyKind::Dsa => {
            let s = SignSpec::Dsa(hash);
            let oid_bytes = match hash {
                HashAlg::Sha1 => OID_SHA1_DSA,
                HashAlg::Sha256 => OID_SHA256_DSA,
                HashAlg::Md5 | HashAlg::Sha384 | HashAlg::Sha512 => {
                    panic!("unsupported DSA hash")
                }
            };
            (oid_bytes, s)
        }
    };
    (seq(&[&oid(sign_oid)]), spec)
}

struct V1Spec {
    pkcs7_hash: HashAlg,
    jar_hash: HashAlg,
    signed_attrs: bool,
    key_kind: KeyKind,
}

fn build_v1_apk(
    dir: &TempDir,
    sign_key: &KeyMaterial,
    embedded: &KeyMaterial,
    spec: &V1Spec,
    tamper_signature: bool,
    x_android_signed: Option<&str>,
) -> Vec<u8> {
    let manifest_entry_data = b"raydo-test-manifest";
    let payload_data = MARKER;
    let entries: [(&str, &[u8]); 2] = [
        ("AndroidManifest.xml", manifest_entry_data),
        ("assets/payload.bin", payload_data),
    ];
    let mut manifest = Vec::new();
    manifest.extend_from_slice(b"Manifest-Version: 1.0\r\n\r\n");
    let mut chunks: Vec<(&str, usize, usize)> = Vec::new();
    for (name, data) in entries {
        let start = manifest.len();
        manifest.extend_from_slice(format!("Name: {name}\r\n").as_bytes());
        manifest.extend_from_slice(
            format!(
                "{}-Digest: {}\r\n",
                spec.jar_hash.jar_attr(),
                base64_encode(&spec.jar_hash.digest(data))
            )
            .as_bytes(),
        );
        manifest.extend_from_slice(b"\r\n");
        chunks.push((name, start, manifest.len()));
    }
    let mut sf = Vec::new();
    sf.extend_from_slice(b"Signature-Version: 1.0\r\n");
    sf.extend_from_slice(b"Created-By: 1.0 (Raydo test)\r\n");
    if let Some(ids) = x_android_signed {
        sf.extend_from_slice(format!("X-Android-APK-Signed: {ids}\r\n").as_bytes());
    }
    sf.extend_from_slice(
        format!(
            "{}-Digest-Manifest: {}\r\n\r\n",
            spec.jar_hash.jar_attr(),
            base64_encode(&spec.jar_hash.digest(&manifest))
        )
        .as_bytes(),
    );
    for (name, start, end) in &chunks {
        sf.extend_from_slice(format!("Name: {name}\r\n").as_bytes());
        sf.extend_from_slice(
            format!(
                "{}-Digest: {}\r\n\r\n",
                spec.jar_hash.jar_attr(),
                base64_encode(&spec.jar_hash.digest(&manifest[*start..*end]))
            )
            .as_bytes(),
        );
    }

    let (issuer, serial) = cert_issuer_serial(&embedded.cert_der);
    let issuer_serial = seq(&[&issuer, &serial]);
    let (sig_alg, sign_spec) = signature_alg_ident(spec.key_kind, spec.pkcs7_hash);
    let digest_alg = digest_alg_ident(spec.pkcs7_hash);
    let signer_info = if spec.signed_attrs {
        let content_type_attr = seq(&[&oid(OID_CONTENT_TYPE), &set(&[&oid(OID_DATA)])]);
        let message_digest_attr = seq(&[
            &oid(OID_MESSAGE_DIGEST),
            &set(&[&octet(&spec.pkcs7_hash.digest(&sf))]),
        ]);
        let mut attr_content = content_type_attr;
        attr_content.extend_from_slice(&message_digest_attr);
        let attrs_full = tlv(0xa0, &attr_content);
        let signed_attrs_der = tlv(0x31, &attr_content);
        let mut sig = sign_message(dir, sign_key, sign_spec, &signed_attrs_der);
        if tamper_signature {
            let last = sig.len() - 1;
            sig[last] ^= 0xff;
        }
        let signer_info = seq(&[
            &integer(&[1]),
            &issuer_serial,
            &digest_alg,
            &attrs_full,
            &sig_alg,
            &octet(&sig),
        ]);
        signer_info
    } else {
        let mut sig = sign_message(dir, sign_key, sign_spec, &sf);
        if tamper_signature {
            let last = sig.len() - 1;
            sig[last] ^= 0xff;
        }
        seq(&[
            &integer(&[1]),
            &issuer_serial,
            &digest_alg,
            &sig_alg,
            &octet(&sig),
        ])
    };
    let digest_algorithms = set(&[&digest_alg]);
    let content_info = seq(&[&oid(OID_DATA)]);
    let certs = tlv(0xa0, &embedded.cert_der);
    let signer_infos = set(&[&signer_info]);
    let signed_data = seq(&[
        &integer(&[1]),
        &digest_algorithms,
        &content_info,
        &certs,
        &signer_infos,
    ]);
    let pkcs7 = seq(&[&oid(OID_SIGNED_DATA), &tlv(0xa0, &signed_data)]);
    let ext = match spec.key_kind {
        KeyKind::Rsa => "RSA",
        KeyKind::Dsa => "DSA",
        KeyKind::P256 | KeyKind::P384 | KeyKind::P521 => "EC",
    };
    let sf_name = "META-INF/KEY.SF";
    let block_name = format!("META-INF/KEY.{ext}");
    let entries: [(&str, &[u8]); 5] = [
        ("AndroidManifest.xml", manifest_entry_data),
        ("assets/payload.bin", payload_data),
        ("META-INF/MANIFEST.MF", &manifest),
        (sf_name, &sf),
        (block_name.as_str(), &pkcs7),
    ];
    build_zip(&entries)
}

#[test]
fn v1_jar_signatures_positive_and_negative() {
    let Some(()) = require_some(
        openssl_available().then_some(()),
        "v1_jar_signatures_positive_and_negative",
        "openssl is required to generate test keys and signatures",
    ) else {
        return;
    };
    let dir = TempDir::new("v1");
    let rsa_a = generate_key(&dir, "rsa-a", KeyKind::Rsa);
    let rsa_b = generate_key(&dir, "rsa-b", KeyKind::Rsa);
    let p256_a = generate_key(&dir, "p256-a", KeyKind::P256);
    let p256_b = generate_key(&dir, "p256-b", KeyKind::P256);
    let p384_a = generate_key(&dir, "p384-a", KeyKind::P384);
    let p384_b = generate_key(&dir, "p384-b", KeyKind::P384);
    let p521_a = generate_key(&dir, "p521-a", KeyKind::P521);
    let p521_b = generate_key(&dir, "p521-b", KeyKind::P521);
    let dsa_a = generate_key(&dir, "dsa-a", KeyKind::Dsa);
    let dsa_b = generate_key(&dir, "dsa-b", KeyKind::Dsa);
    let mut combos: Vec<(&str, KeyKind, HashAlg, HashAlg, &KeyMaterial, &KeyMaterial)> = Vec::new();
    for (label, hash, jar_hash) in [
        ("rsa-md5", HashAlg::Md5, HashAlg::Sha256),
        ("rsa-sha1", HashAlg::Sha1, HashAlg::Sha1),
        ("rsa-sha256", HashAlg::Sha256, HashAlg::Sha256),
        ("rsa-sha512", HashAlg::Sha512, HashAlg::Sha512),
    ] {
        combos.push((label, KeyKind::Rsa, hash, jar_hash, &rsa_a, &rsa_b));
    }
    combos.push(("ecdsa-p256-sha1", KeyKind::P256, HashAlg::Sha1, HashAlg::Sha1, &p256_a, &p256_b));
    combos.push(("ecdsa-p256-sha256", KeyKind::P256, HashAlg::Sha256, HashAlg::Sha256, &p256_a, &p256_b));
    combos.push(("ecdsa-p384-sha384", KeyKind::P384, HashAlg::Sha384, HashAlg::Sha384, &p384_a, &p384_b));
    combos.push(("ecdsa-p521-sha512", KeyKind::P521, HashAlg::Sha512, HashAlg::Sha512, &p521_a, &p521_b));
    combos.push(("dsa-sha1", KeyKind::Dsa, HashAlg::Sha1, HashAlg::Sha1, &dsa_a, &dsa_b));
    combos.push(("dsa-sha256", KeyKind::Dsa, HashAlg::Sha256, HashAlg::Sha256, &dsa_a, &dsa_b));

    for (label, key_kind, pkcs7_hash, jar_hash, key_a, key_b) in combos {
        for signed_attrs in [true, false] {
            let spec = V1Spec {
                pkcs7_hash,
                jar_hash,
                signed_attrs,
                key_kind,
            };
            let context = format!("{label}/attrs={signed_attrs}");
            let positive = build_v1_apk(&dir, key_a, key_a, &spec, false, None);
            let (scheme, signers) = verify(&positive, 29)
                .unwrap_or_else(|e| panic!("{context} positive failed: {e}"));
            assert_eq!(scheme, SignatureScheme::V1, "{context}");
            assert_eq!(signers, vec![key_a.cert_der.clone()], "{context}");

            let target_err = verify(&positive, 30).expect_err("target SDK 30 v1 refusal");
            assert!(target_err.to_ascii_lowercase().contains("v2") || target_err.contains("30"), "{context}: {target_err}");

            let changed_content =
                rewrite_zip_entry(&positive, "assets/payload.bin", |data| data[0] ^= 0xff);
            assert_negative_content(&changed_content, 29, &format!("{context} changed content"));

            let changed_signature = build_v1_apk(&dir, key_a, key_a, &spec, true, None);
            assert_negative_signature(
                &changed_signature,
                29,
                &format!("{context} changed signature"),
            );

            let other_key = build_v1_apk(&dir, key_a, key_b, &spec, false, None);
            assert_negative_signature(&other_key, 29, &format!("{context} other key in certificate"));
        }
    }
}

#[test]
fn v1_strict_jar_edge_cases() {
    let Some(()) = require_some(
        openssl_available().then_some(()),
        "v1_strict_jar_edge_cases",
        "openssl is required to generate test keys and signatures",
    ) else {
        return;
    };
    let dir = TempDir::new("v1edge");
    let rsa_a = generate_key(&dir, "rsa-a", KeyKind::Rsa);
    let spec = V1Spec {
        pkcs7_hash: HashAlg::Sha256,
        jar_hash: HashAlg::Sha256,
        signed_attrs: true,
        key_kind: KeyKind::Rsa,
    };
    let positive = build_v1_apk(&dir, &rsa_a, &rsa_a, &spec, false, None);
    verify(&positive, 29).expect("v1 positive");

    let unsigned = build_zip(&[
        ("AndroidManifest.xml", b"raydo-test-manifest"),
        ("assets/payload.bin", MARKER),
    ]);
    assert!(verify(&unsigned, 29).is_err(), "unsigned APK must fail");

    let with_unsigned_entry = append_zip_entry(&positive, "assets/unsigned.bin", b"extra");
    let err = verify(&with_unsigned_entry, 29).expect_err("unsigned entry must fail");
    assert!(err.to_ascii_lowercase().contains("certificates"), "{err}");

    for (ids, should_pass) in [("2", false), ("3", false), ("1", true)] {
        let apk = build_v1_apk(&dir, &rsa_a, &rsa_a, &spec, false, Some(ids));
        if should_pass {
            verify(&apk, 29).expect("non-stripping scheme id ignored");
        } else {
            let err = verify(&apk, 29).expect_err("stripped scheme must fail");
            assert!(err.to_ascii_lowercase().contains("stripped"), "{ids}: {err}");
        }
    }
}

fn por_level(
    dir: &TempDir,
    signer: Option<(&KeyMaterial, SignSpec)>,
    cert: &KeyMaterial,
    signed_alg: u32,
    level_alg: u32,
) -> Vec<u8> {
    let mut signed_data = lp(&cert.cert_der);
    signed_data.extend_from_slice(&signed_alg.to_le_bytes());
    let signature = match signer {
        Some((key, spec)) => sign_message(dir, key, spec, &signed_data),
        None => Vec::new(),
    };
    let mut level = lp(&signed_data);
    level.extend_from_slice(&0u32.to_le_bytes());
    level.extend_from_slice(&level_alg.to_le_bytes());
    level.extend_from_slice(&lp(&signature));
    lp(&level)
}

#[test]
fn proof_of_rotation_lineage() {
    let Some(()) = require_some(
        openssl_available().then_some(()),
        "proof_of_rotation_lineage",
        "openssl is required to generate test keys and signatures",
    ) else {
        return;
    };
    let dir = TempDir::new("por");
    let rsa_a = generate_key(&dir, "rsa-a", KeyKind::Rsa);
    let rsa_b = generate_key(&dir, "rsa-b", KeyKind::Rsa);
    let base = build_base_apk(false);
    let spec = SignSpec::RsaPkcs1(HashAlg::Sha256);
    let records = [Record {
        alg: SIG_RSA_PKCS1_SHA256,
        digest_alg: DIGEST_CHUNKED_SHA256,
        sign: Some(spec),
        tamper: false,
    }];
    let alg = SIG_RSA_PKCS1_SHA256;
    let mut por = 0u32.to_le_bytes().to_vec();
    por.extend_from_slice(&por_level(&dir, None, &rsa_a, alg, alg));
    por.extend_from_slice(&por_level(&dir, Some((&rsa_a, spec)), &rsa_b, alg, alg));
    let build = |leaf: &KeyMaterial, attrs: &[(u32, Vec<u8>)]| {
        let pair = scheme_pair(
            &dir,
            &base,
            ID_V3,
            leaf,
            leaf,
            &leaf.spki_der,
            &records,
            34,
            34,
            attrs,
        );
        assemble_signed_apk(&base, &[pair], false)
    };
    let positive = build(&rsa_b, &[(PROOF_OF_ROTATION_ATTR, por.clone())]);
    let (scheme, signers) = verify(&positive, 34).expect("valid proof of rotation");
    assert_eq!(scheme, SignatureScheme::V3);
    assert_eq!(signers, vec![rsa_b.cert_der.clone()]);

    let mut tampered_por = por.clone();
    let last = tampered_por.len() - 1;
    tampered_por[last] ^= 0xff;
    let tampered = build(&rsa_b, &[(PROOF_OF_ROTATION_ATTR, tampered_por)]);
    assert_negative_signature(&tampered, 34, "tampered proof of rotation signature");

    let wrong_terminal = build(&rsa_a, &[(PROOF_OF_ROTATION_ATTR, por)]);
    let err = verify(&wrong_terminal, 34).expect_err("terminal cert mismatch must fail");
    assert!(err.to_ascii_lowercase().contains("terminal"), "{err}");
}

#[test]
fn v2_v3_selection_and_additional_attributes() {
    let Some(()) = require_some(
        openssl_available().then_some(()),
        "v2_v3_selection_and_additional_attributes",
        "openssl is required to generate test keys and signatures",
    ) else {
        return;
    };
    let dir = TempDir::new("select");
    let rsa = generate_key(&dir, "rsa", KeyKind::Rsa);
    let base = build_base_apk(false);
    let sign = Some(SignSpec::RsaPkcs1(HashAlg::Sha256));
    let single = [Record {
        alg: SIG_RSA_PKCS1_SHA256,
        digest_alg: DIGEST_CHUNKED_SHA256,
        sign,
        tamper: false,
    }];
    let build_v2 = |attrs: &[(u32, Vec<u8>)]| {
        let pair = scheme_pair(
            &dir,
            &base,
            ID_V2,
            &rsa,
            &rsa,
            &rsa.spki_der,
            &single,
            0,
            0,
            attrs,
        );
        assemble_signed_apk(&base, &[pair], false)
    };
    let plain_v2 = build_v2(&[]);
    let (scheme, _) = verify(&plain_v2, 34).expect("v2 positive");
    assert_eq!(scheme, SignatureScheme::V2);

    let stripped_v2 = build_v2(&[(STRIPPING_PROTECTION_ATTR, 3u32.to_le_bytes().to_vec())]);
    let err = verify(&stripped_v2, 34).expect_err("v2 stripped v3 attr must fail");
    assert!(err.to_ascii_lowercase().contains("stripped"), "{err}");
    let ignored_attr = build_v2(&[(STRIPPING_PROTECTION_ATTR, 2u32.to_le_bytes().to_vec())]);
    verify(&ignored_attr, 34).expect("non-v3 stripping attr is ignored");

    let unknown_only = [Record {
        alg: 0x7f7f,
        digest_alg: DIGEST_CHUNKED_SHA256,
        sign: None,
        tamper: false,
    }];
    let unknown_pair = scheme_pair(
        &dir,
        &base,
        ID_V2,
        &rsa,
        &rsa,
        &rsa.spki_der,
        &unknown_only,
        0,
        0,
        &[],
    );
    let unknown_apk = assemble_signed_apk(&base, &[unknown_pair], false);
    let err = verify(&unknown_apk, 34).expect_err("unknown-only algorithms must fail");
    assert!(err.to_ascii_lowercase().contains("supported"), "{err}");

    let records = [
        Record {
            alg: 0x7f7f,
            digest_alg: DIGEST_CHUNKED_SHA256,
            sign: None,
            tamper: false,
        },
        Record {
            alg: SIG_RSA_PKCS1_SHA256,
            digest_alg: DIGEST_CHUNKED_SHA256,
            sign: Some(SignSpec::RsaPkcs1(HashAlg::Sha256)),
            tamper: false,
        },
    ];
    let mixed_pair = scheme_pair(
        &dir,
        &base,
        ID_V2,
        &rsa,
        &rsa,
        &rsa.spki_der,
        &records,
        0,
        0,
        &[],
    );
    let mixed_apk = assemble_signed_apk(&base, &[mixed_pair], false);
    verify(&mixed_apk, 34).expect("unknown algorithm is skipped");

    let best_records = [
        Record {
            alg: SIG_RSA_PKCS1_SHA256,
            digest_alg: DIGEST_CHUNKED_SHA256,
            sign: Some(SignSpec::RsaPkcs1(HashAlg::Sha256)),
            tamper: false,
        },
        Record {
            alg: SIG_RSA_PKCS1_SHA512,
            digest_alg: DIGEST_CHUNKED_SHA512,
            sign: Some(SignSpec::RsaPkcs1(HashAlg::Sha512)),
            tamper: false,
        },
    ];
    let best_pair = scheme_pair(
        &dir,
        &base,
        ID_V2,
        &rsa,
        &rsa,
        &rsa.spki_der,
        &best_records,
        0,
        0,
        &[],
    );
    let best_apk = assemble_signed_apk(&base, &[best_pair], false);
    verify(&best_apk, 34).expect("two algorithms both verify");

    let best_tampered_records = [
        Record {
            alg: SIG_RSA_PKCS1_SHA256,
            digest_alg: DIGEST_CHUNKED_SHA256,
            sign: Some(SignSpec::RsaPkcs1(HashAlg::Sha256)),
            tamper: false,
        },
        Record {
            alg: SIG_RSA_PKCS1_SHA512,
            digest_alg: DIGEST_CHUNKED_SHA512,
            sign: Some(SignSpec::RsaPkcs1(HashAlg::Sha512)),
            tamper: true,
        },
    ];
    let best_tampered_pair = scheme_pair(
        &dir,
        &base,
        ID_V2,
        &rsa,
        &rsa,
        &rsa.spki_der,
        &best_tampered_records,
        0,
        0,
        &[],
    );
    let best_tampered = assemble_signed_apk(&base, &[best_tampered_pair], false);
    assert_negative_signature(&best_tampered, 34, "best algorithm tampered");

    let build_v3 = |scheme_id: u32, min_sdk: u32, max_sdk: u32, attrs: &[(u32, Vec<u8>)]| {
        let pair = scheme_pair(
            &dir,
            &base,
            scheme_id,
            &rsa,
            &rsa,
            &rsa.spki_der,
            &single,
            min_sdk,
            max_sdk,
            attrs,
        );
        assemble_signed_apk(&base, &[pair], false)
    };
    let v3_ok = build_v3(ID_V3, 34, 34, &[]);
    let (scheme, _) = verify(&v3_ok, 34).expect("v3 targeted signer");
    assert_eq!(scheme, SignatureScheme::V3);
    let v3_low = build_v3(ID_V3, 23, 33, &[]);
    verify(&v3_low, 34).expect_err("v3 signer for older platform must fail");
    let v3_high = build_v3(ID_V3, 35, 40, &[]);
    verify(&v3_high, 34).expect_err("v3 signer for newer platform must fail");
    let v31_ok = build_v3(ID_V3_1, 34, 34, &[]);
    let (scheme, _) = verify(&v31_ok, 34).expect("v3.1 targeted signer");
    assert_eq!(scheme, SignatureScheme::V31);

    let v31_skipped_pair = scheme_pair(
        &dir,
        &base,
        ID_V3_1,
        &rsa,
        &rsa,
        &rsa.spki_der,
        &single,
        35,
        40,
        &[],
    );
    let v3_pair = scheme_pair(
        &dir,
        &base,
        ID_V3,
        &rsa,
        &rsa,
        &rsa.spki_der,
        &single,
        34,
        34,
        &[],
    );
    let with_v3 = assemble_signed_apk(&base, &[v31_skipped_pair.clone(), v3_pair], false);
    let (scheme, _) = verify(&with_v3, 34).expect("v3.1 skip falls back to v3");
    assert_eq!(scheme, SignatureScheme::V3);
    let v2_pair = scheme_pair(
        &dir,
        &base,
        ID_V2,
        &rsa,
        &rsa,
        &rsa.spki_der,
        &single,
        0,
        0,
        &[],
    );
    let with_v2 = assemble_signed_apk(&base, &[v31_skipped_pair, v2_pair], false);
    let (scheme, _) = verify(&with_v2, 34).expect("v3.1 skip falls back to v2");
    assert_eq!(scheme, SignatureScheme::V2);

    let v3_unsupported_with_v2 = assemble_signed_apk(
        &base,
        &[
            {
                let pair = scheme_pair(
                    &dir,
                    &base,
                    ID_V3,
                    &rsa,
                    &rsa,
                    &rsa.spki_der,
                    &single,
                    23,
                    33,
                    &[],
                );
                pair
            },
            scheme_pair(
                &dir,
                &base,
                ID_V2,
                &rsa,
                &rsa,
                &rsa.spki_der,
                &single,
                0,
                0,
                &[],
            ),
        ],
        false,
    );
    verify(&v3_unsupported_with_v2, 34)
        .expect_err("unsupported v3 signer must not fall back to v2");

    let v31_for_35 = scheme_pair(
        &dir,
        &base,
        ID_V3_1,
        &rsa,
        &rsa,
        &rsa.spki_der,
        &single,
        35,
        40,
        &[],
    );
    let v3_rotation_ok = scheme_pair(
        &dir,
        &base,
        ID_V3,
        &rsa,
        &rsa,
        &rsa.spki_der,
        &single,
        34,
        34,
        &[(ROTATION_MIN_SDK_ATTR, 35u32.to_le_bytes().to_vec())],
    );
    let rotation_ok = assemble_signed_apk(&base, &[v31_for_35.clone(), v3_rotation_ok], false);
    let (scheme, _) = verify(&rotation_ok, 34).expect("matching rotation min sdk attr");
    assert_eq!(scheme, SignatureScheme::V3);
    let v3_rotation_bad = scheme_pair(
        &dir,
        &base,
        ID_V3,
        &rsa,
        &rsa,
        &rsa.spki_der,
        &single,
        34,
        34,
        &[(ROTATION_MIN_SDK_ATTR, 36u32.to_le_bytes().to_vec())],
    );
    let rotation_bad = assemble_signed_apk(&base, &[v31_for_35, v3_rotation_bad], false);
    let err = verify(&rotation_bad, 34).expect_err("mismatched rotation min sdk attr");
    assert!(err.to_ascii_lowercase().contains("v3.1"), "{err}");

    let dev_release_v31 = scheme_pair(
        &dir,
        &base,
        ID_V3_1,
        &rsa,
        &rsa,
        &rsa.spki_der,
        &single,
        34,
        34,
        &[(DEV_RELEASE_ATTR, Vec::new())],
    );
    let dev_release = assemble_signed_apk(
        &base,
        &[
            dev_release_v31,
            scheme_pair(
                &dir,
                &base,
                ID_V3,
                &rsa,
                &rsa,
                &rsa.spki_der,
                &single,
                34,
                34,
                &[],
            ),
        ],
        false,
    );
    let (scheme, _) = verify(&dev_release, 34).expect("dev release v3.1 signer is skipped");
    assert_eq!(scheme, SignatureScheme::V3);

    let bad_por = scheme_pair(
        &dir,
        &base,
        ID_V3,
        &rsa,
        &rsa,
        &rsa.spki_der,
        &single,
        34,
        34,
        &[
            (PROOF_OF_ROTATION_ATTR, Vec::new()),
            (PROOF_OF_ROTATION_ATTR, Vec::new()),
        ],
    );
    let bad_por_apk = assemble_signed_apk(&base, &[bad_por], false);
    verify(&bad_por_apk, 34).expect_err("duplicate proof-of-rotation attribute must fail");
}
