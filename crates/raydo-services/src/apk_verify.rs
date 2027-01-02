//! Cryptographic verification of APK signatures.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};

use raydo_apk::Apk;
use md5::Md5;
use rsa::pkcs8::{AssociatedOid, DecodePublicKey};
use rsa::signature::hazmat::PrehashVerifier;
use rsa::{Pkcs1v15Sign, Pss, RsaPublicKey};
use sha1::Sha1;
use sha2::{Digest, Sha224, Sha256, Sha384, Sha512};

const APK_SIG_BLOCK_MAGIC: &[u8; 16] = b"APK Sig Block 42";
const ID_V2: u32 = 0x7109_871a;
const ID_V3: u32 = 0xf053_68c0;
const ID_V3_1: u32 = 0x1b93_ad61;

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

const CONTENT_DIGEST_CHUNKED_SHA256: u32 = 1;
const CONTENT_DIGEST_CHUNKED_SHA512: u32 = 2;
const CONTENT_DIGEST_VERITY_CHUNKED_SHA256: u32 = 3;

const STRIPPING_PROTECTION_ATTR_ID: u32 = 0xbeeff00d;
const PROOF_OF_ROTATION_ATTR_ID: u32 = 0x3ba06f8c;
const ROTATION_MIN_SDK_VERSION_ATTR_ID: u32 = 0x559f8b02;
const ROTATION_ON_DEV_RELEASE_ATTR_ID: u32 = 0xc2a6b3ba;

const PLATFORM_SDK: u32 = 34;
const MAX_V2_SIGNERS: usize = 10;
const MAX_V1_SIGNERS: usize = 10;

const EC_PUBLIC_KEY_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const P256_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const P384_OID: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
const P521_OID: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x23];

const SIGNED_DATA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
const DATA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01];
const MESSAGE_DIGEST_ATTR_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x04];
const CONTENT_TYPE_ATTR_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x03];

const MD5_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x02, 0x05];
const SHA1_OID: &[u8] = &[0x2b, 0x0e, 0x03, 0x02, 0x1a];
const SHA224_OID: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x04];
const SHA256_OID: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const SHA384_OID: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
const SHA512_OID: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03];

const RSA_ENCRYPTION_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const MD5_WITH_RSA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x04];
const SHA1_WITH_RSA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x05];
const SHA256_WITH_RSA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
const SHA384_WITH_RSA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c];
const SHA512_WITH_RSA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d];
const SHA224_WITH_RSA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0e];
const DSA_ENCRYPTION_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x38, 0x04, 0x01];
const DSA_WITH_SHA1_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x38, 0x04, 0x03];
const DSA_WITH_SHA224_OID: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x01];
const DSA_WITH_SHA256_OID: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x02];
const DSA_WITH_SHA384_OID: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x03];
const DSA_WITH_SHA512_OID: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x04];
const ECDSA_WITH_SHA1_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x01];
const ECDSA_WITH_SHA224_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x01];
const ECDSA_WITH_SHA256_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const ECDSA_WITH_SHA384_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];
const ECDSA_WITH_SHA512_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x04];

/// The verified APK signature scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureScheme {
    V1,
    V2,
    V3,
    V31,
}

/// The verified signature scheme and signer leaf certificates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedApk {
    pub scheme: SignatureScheme,
    pub signers: Vec<Vec<u8>>,
}

/// Verify an APK using the signature schemes accepted for its target SDK.
pub fn verify_apk(apk: &Apk, target_sdk: u32) -> Result<VerifiedApk, String> {
    let bytes = apk.raw_bytes();
    let mut rotation_min_sdk = None;
    if let Some(info) = find_signature(bytes, ID_V3_1)? {
        if let Some(verified) =
            verify_v3_block(bytes, &info, ID_V3_1, &mut rotation_min_sdk)?
        {
            return Ok(verified);
        }
    }
    if let Some(info) = find_signature(bytes, ID_V3)? {
        if let Some(verified) = verify_v3_block(bytes, &info, ID_V3, &mut rotation_min_sdk)? {
            return Ok(verified);
        }
        return Err(
            "APK Signature Scheme v3 signer does not target this platform version".to_string(),
        );
    }
    if let Some(info) = find_signature(bytes, ID_V2)? {
        return verify_v2_block(bytes, &info);
    }
    if target_sdk >= 30 {
        return Err(
            "APK is not signed with APK Signature Scheme v2 or newer (target SDK >= 30)"
                .to_string(),
        );
    }
    verify_v1(bytes)
}

struct SignatureInfo<'a> {
    block: &'a [u8],
    signing_block_offset: usize,
    central_dir_offset: usize,
    eocd_offset: usize,
}

fn read_u32_le(bytes: &[u8], pos: usize) -> Result<u32, String> {
    let slice = bytes
        .get(pos..pos + 4)
        .ok_or_else(|| "truncated uint32".to_string())?;
    Ok(u32::from_le_bytes(slice.try_into().expect("uint32")))
}

fn read_u64_le(bytes: &[u8], pos: usize) -> Result<u64, String> {
    let slice = bytes
        .get(pos..pos + 8)
        .ok_or_else(|| "truncated uint64".to_string())?;
    Ok(u64::from_le_bytes(slice.try_into().expect("uint64")))
}

fn lp<'a>(bytes: &'a [u8], pos: &mut usize) -> Result<&'a [u8], String> {
    let len = read_u32_le(bytes, *pos)? as usize;
    let start = *pos + 4;
    let end = start
        .checked_add(len)
        .ok_or_else(|| "length-prefixed field overflow".to_string())?;
    let slice = bytes
        .get(start..end)
        .ok_or_else(|| "truncated length-prefixed field".to_string())?;
    *pos = end;
    Ok(slice)
}

fn find_eocd(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 22 {
        return None;
    }
    let max_start = bytes.len() - 22;
    let min_start = max_start.saturating_sub(0xffff);
    for pos in (min_start..=max_start).rev() {
        if &bytes[pos..pos + 4] == b"PK\x05\x06" {
            let comment = u16::from_le_bytes([bytes[pos + 20], bytes[pos + 21]]) as usize;
            if pos + 22 + comment == bytes.len() {
                return Some(pos);
            }
        }
    }
    None
}

fn find_signature<'a>(bytes: &'a [u8], block_id: u32) -> Result<Option<SignatureInfo<'a>>, String> {
    let Some(eocd) = find_eocd(bytes) else {
        return Ok(None);
    };
    let (Ok(cd_size), Ok(cd_offset)) = (
        read_u32_le(bytes, eocd + 12),
        read_u32_le(bytes, eocd + 16),
    ) else {
        return Ok(None);
    };
    let cd_size = cd_size as usize;
    let cd_offset = cd_offset as usize;
    if cd_offset > eocd || cd_offset.checked_add(cd_size) != Some(eocd) || cd_offset < 32 {
        return Ok(None);
    }
    if bytes.get(cd_offset - 16..cd_offset) != Some(APK_SIG_BLOCK_MAGIC.as_slice()) {
        return Ok(None);
    }
    let Ok(size_footer) = read_u64_le(bytes, cd_offset - 24) else {
        return Ok(None);
    };
    if size_footer < 24 || size_footer > i32::MAX as u64 - 8 {
        return Ok(None);
    }
    let total_size = size_footer + 8;
    if total_size > cd_offset as u64 {
        return Ok(None);
    }
    let block_start = cd_offset - total_size as usize;
    let Ok(size_header) = read_u64_le(bytes, block_start) else {
        return Ok(None);
    };
    if size_header != size_footer {
        return Ok(None);
    }
    let pair_end = cd_offset - 24;
    let pairs = &bytes[block_start + 8..pair_end];
    let mut pos = 0usize;
    while pos < pairs.len() {
        if pairs.len() - pos < 8 {
            return Ok(None);
        }
        let Ok(len) = read_u64_le(pairs, pos) else {
            return Ok(None);
        };
        if !(4..=i32::MAX as u64).contains(&len) {
            return Ok(None);
        }
        let len = len as usize;
        let record_start = pos + 8;
        if len > pairs.len() - record_start {
            return Ok(None);
        }
        let id = u32::from_le_bytes(
            pairs[record_start..record_start + 4]
                .try_into()
                .expect("pair id"),
        );
        let value_start = record_start + 4;
        let value_end = record_start + len;
        if id == block_id {
            return Ok(Some(SignatureInfo {
                block: &pairs[value_start..value_end],
                signing_block_offset: block_start,
                central_dir_offset: cd_offset,
                eocd_offset: eocd,
            }));
        }
        pos = value_end;
    }
    Ok(None)
}

enum SignerOutcome {
    Verified(Vec<u8>),
    Skipped,
}

fn verify_v2_block(bytes: &[u8], info: &SignatureInfo<'_>) -> Result<VerifiedApk, String> {
    let mut pos = 0;
    let signers = lp(info.block, &mut pos)?;
    let mut signer_pos = 0usize;
    let mut signer_count = 0usize;
    let mut content_digests = BTreeMap::new();
    let mut leaf_certs = Vec::new();
    let mut rotation_min_sdk = None;
    while signer_pos < signers.len() {
        signer_count += 1;
        if signer_count > MAX_V2_SIGNERS {
            return Err(format!(
                "APK Signature Scheme v2 only supports a maximum of {MAX_V2_SIGNERS} signers"
            ));
        }
        let signer = lp(signers, &mut signer_pos)
            .map_err(|e| format!("Failed to parse/verify signer #{signer_count} block: {e}"))?;
        let outcome = verify_block_signer(
            signer,
            ID_V2,
            &mut rotation_min_sdk,
            &mut content_digests,
        )
        .map_err(|e| format!("Failed to parse/verify signer #{signer_count} block: {e}"))?;
        if let SignerOutcome::Verified(leaf) = outcome {
            leaf_certs.push(leaf);
        }
    }
    if signer_count == 0 {
        return Err("No signers found".to_string());
    }
    if content_digests.is_empty() {
        return Err("No content digests found".to_string());
    }
    verify_integrity(bytes, info, &content_digests)?;
    Ok(VerifiedApk {
        scheme: SignatureScheme::V2,
        signers: leaf_certs,
    })
}

fn verify_v3_block(
    bytes: &[u8],
    info: &SignatureInfo<'_>,
    block_id: u32,
    rotation_min_sdk: &mut Option<u32>,
) -> Result<Option<VerifiedApk>, String> {
    let mut pos = 0;
    let signers = lp(info.block, &mut pos)?;
    let mut signer_pos = 0usize;
    let mut signer_count = 0usize;
    let mut verified_leaf = None;
    let mut content_digests = BTreeMap::new();
    while signer_pos < signers.len() {
        let signer = lp(signers, &mut signer_pos)
            .map_err(|e| format!("Failed to parse/verify signer #{signer_count} block: {e}"))?;
        match verify_block_signer(signer, block_id, rotation_min_sdk, &mut content_digests) {
            Ok(SignerOutcome::Skipped) => continue,
            Ok(SignerOutcome::Verified(leaf)) => {
                signer_count += 1;
                verified_leaf = Some(leaf);
            }
            Err(e) => {
                return Err(format!(
                    "Failed to parse/verify signer #{signer_count} block: {e}"
                ))
            }
        }
    }
    if signer_count < 1 || verified_leaf.is_none() {
        if block_id == ID_V3 {
            return Err("No signers found".to_string());
        }
        return Ok(None);
    }
    if signer_count != 1 {
        return Err(
            "APK Signature Scheme V3 only supports one signer: multiple signers found"
                .to_string(),
        );
    }
    if content_digests.is_empty() {
        return Err("No content digests found".to_string());
    }
    verify_integrity(bytes, info, &content_digests)?;
    let scheme = if block_id == ID_V3_1 {
        SignatureScheme::V31
    } else {
        SignatureScheme::V3
    };
    Ok(Some(VerifiedApk {
        scheme,
        signers: vec![verified_leaf.expect("verified leaf cert")],
    }))
}

fn verify_block_signer(
    signer: &[u8],
    block_id: u32,
    rotation_min_sdk: &mut Option<u32>,
    content_digests: &mut BTreeMap<u32, Vec<u8>>,
) -> Result<SignerOutcome, String> {
    let is_v3 = block_id == ID_V3 || block_id == ID_V3_1;
    let mut pos = 0usize;
    let signed_data = lp(signer, &mut pos)?;
    let (min_sdk, max_sdk) = if is_v3 {
        let min = read_u32_le(signer, pos)?;
        let max = read_u32_le(signer, pos + 4)?;
        pos += 8;
        if PLATFORM_SDK < min || PLATFORM_SDK > max {
            if block_id == ID_V3_1 {
                *rotation_min_sdk = Some(match *rotation_min_sdk {
                    Some(current) => current.min(min),
                    None => min,
                });
            }
            return Ok(SignerOutcome::Skipped);
        }
        (Some(min), Some(max))
    } else {
        (None, None)
    };
    let signatures = lp(signer, &mut pos)?;
    let public_key = lp(signer, &mut pos)?;

    let mut signature_count = 0usize;
    let mut signature_algorithms = Vec::new();
    let mut best_algorithm: Option<(u32, u32, Vec<u8>)> = None;
    let mut sig_pos = 0usize;
    while sig_pos < signatures.len() {
        signature_count += 1;
        let record = lp(signatures, &mut sig_pos)
            .map_err(|e| format!("Failed to parse signature record #{signature_count}: {e}"))?;
        if record.len() < 8 {
            return Err("Signature record too short".to_string());
        }
        let sig_algorithm = read_u32_le(record, 0)?;
        signature_algorithms.push(sig_algorithm);
        if !is_supported_signature_algorithm(sig_algorithm) {
            continue;
        }
        let rank = content_digest_rank(sig_algorithm);
        let replace = match &best_algorithm {
            None => true,
            Some((_, best_rank, _)) => rank > *best_rank,
        };
        if replace {
            let mut record_pos = 4usize;
            let sig_bytes = lp(record, &mut record_pos)?;
            best_algorithm = Some((sig_algorithm, rank, sig_bytes.to_vec()));
        }
    }
    let Some((best_sig_algorithm, _, best_sig_bytes)) = best_algorithm else {
        return if signature_count == 0 {
            Err("No signatures found".to_string())
        } else {
            Err("No supported signatures found".to_string())
        };
    };
    verify_signature_direct(public_key, best_sig_algorithm, signed_data, &best_sig_bytes)?;

    let mut signed_pos = 0usize;
    let digests = lp(signed_data, &mut signed_pos)?;
    let mut digest_algorithms = Vec::new();
    let mut content_digest = None;
    let mut digest_pos = 0usize;
    while digest_pos < digests.len() {
        let record = lp(digests, &mut digest_pos)
            .map_err(|e| format!("Failed to parse digest record: {e}"))?;
        if record.len() < 8 {
            return Err("Record too short".to_string());
        }
        let digest_algorithm = read_u32_le(record, 0)?;
        digest_algorithms.push(digest_algorithm);
        if digest_algorithm == best_sig_algorithm {
            let mut record_pos = 4usize;
            content_digest = Some(lp(record, &mut record_pos)?.to_vec());
        }
    }
    if signature_algorithms != digest_algorithms {
        return Err(
            "Signature algorithms don't match between digests and signatures records".to_string(),
        );
    }
    let digest_algorithm = content_digest_algorithm(best_sig_algorithm);
    let content_digest = content_digest.ok_or_else(|| "Missing content digest".to_string())?;
    if let Some(previous) = content_digests.get(&digest_algorithm) {
        if previous != &content_digest {
            return Err(
                "Contents digest does not match the digest specified by a preceding signer"
                    .to_string(),
            );
        }
    } else {
        content_digests.insert(digest_algorithm, content_digest);
    }

    let certificates = lp(signed_data, &mut signed_pos)?;
    let mut certs = Vec::new();
    let mut cert_pos = 0usize;
    while cert_pos < certificates.len() {
        let encoded = lp(certificates, &mut cert_pos)?;
        certificate_spki(encoded)?;
        certs.push(encoded);
    }
    if certs.is_empty() {
        return Err("No certificates listed".to_string());
    }
    let leaf_cert = certs[0];
    let certificate_spki_bytes = certificate_spki(leaf_cert)?;
    if public_key != certificate_spki_bytes {
        return Err("Public key mismatch between certificate and signature record".to_string());
    }

    let (signed_min_sdk, additional_attrs) = if is_v3 {
        let signed_min = read_u32_le(signed_data, signed_pos)?;
        if Some(signed_min) != min_sdk {
            return Err(
                "minSdkVersion mismatch between signed and unsigned in v3 signer block"
                    .to_string(),
            );
        }
        let signed_max = read_u32_le(signed_data, signed_pos + 4)?;
        if Some(signed_max) != max_sdk {
            return Err(
                "maxSdkVersion mismatch between signed and unsigned in v3 signer block"
                    .to_string(),
            );
        }
        signed_pos += 8;
        let attrs = lp(signed_data, &mut signed_pos)?;
        (Some(signed_min), attrs)
    } else {
        (None, lp(signed_data, &mut signed_pos)?)
    };
    if is_v3 {
        if let AttrOutcome::PlatformNotSupported = verify_v3_additional_attributes(
            additional_attrs,
            leaf_cert,
            block_id,
            signed_min_sdk.expect("v3 signed min sdk"),
            rotation_min_sdk,
        )? {
            return Ok(SignerOutcome::Skipped);
        }
    } else {
        verify_v2_additional_attributes(additional_attrs)?;
    }
    Ok(SignerOutcome::Verified(leaf_cert.to_vec()))
}

fn verify_v2_additional_attributes(attrs: &[u8]) -> Result<(), String> {
    let mut pos = 0usize;
    while pos < attrs.len() {
        let attr = lp(attrs, &mut pos)?;
        if attr.len() < 4 {
            return Err("Remaining buffer too short to contain additional attribute ID".to_string());
        }
        let id = read_u32_le(attr, 0)?;
        if id == STRIPPING_PROTECTION_ATTR_ID {
            if attr.len() - 4 < 4 {
                return Err(
                    "V2 Signature Scheme Stripping Protection Attribute value too small".to_string(),
                );
            }
            let vers = read_u32_le(attr, 4)?;
            if vers == 3 {
                return Err(
                    "V2 signature indicates APK is signed using APK Signature Scheme v3, but none was found. Signature stripped?"
                        .to_string(),
                );
            }
        }
    }
    Ok(())
}

enum AttrOutcome {
    Ok,
    PlatformNotSupported,
}

fn verify_v3_additional_attributes(
    attrs: &[u8],
    leaf_cert: &[u8],
    block_id: u32,
    signed_min_sdk: u32,
    rotation_min_sdk: &mut Option<u32>,
) -> Result<AttrOutcome, String> {
    let mut pos = 0usize;
    let mut por_certs: Option<Vec<Vec<u8>>> = None;
    while pos < attrs.len() {
        let attr = lp(attrs, &mut pos)?;
        if attr.len() < 4 {
            return Err("Remaining buffer too short to contain additional attribute ID".to_string());
        }
        let id = read_u32_le(attr, 0)?;
        let body = &attr[4..];
        match id {
            PROOF_OF_ROTATION_ATTR_ID => {
                if por_certs.is_some() {
                    return Err(
                        "Encountered multiple Proof-of-rotation records when verifying APK Signature Scheme v3 signature"
                            .to_string(),
                    );
                }
                let certs = verify_proof_of_rotation(body)?;
                if let Some(last) = certs.last() {
                    if last.as_slice() != leaf_cert {
                        return Err(
                            "Terminal certificate in Proof-of-rotation record does not match APK signing certificate"
                                .to_string(),
                        );
                    }
                }
                por_certs = Some(certs);
            }
            ROTATION_MIN_SDK_VERSION_ATTR_ID => {
                if body.len() < 4 {
                    return Err(
                        "Remaining buffer too short to contain rotation minSdkVersion value"
                            .to_string(),
                    );
                }
                let attr_min = read_u32_le(body, 0)?;
                match rotation_min_sdk {
                    None => {
                        return Err(format!(
                            "Expected a v3.1 signing block targeting SDK version {attr_min}, but a v3.1 block was not found"
                        ))
                    }
                    Some(rotation) if *rotation != attr_min => {
                        return Err(format!(
                            "Expected a v3.1 signing block targeting SDK version {attr_min}, but the v3.1 block was targeting {rotation}"
                        ))
                    }
                    Some(_) => {}
                }
            }
            ROTATION_ON_DEV_RELEASE_ATTR_ID => {
                if block_id == ID_V3_1 && PLATFORM_SDK == signed_min_sdk {
                    *rotation_min_sdk = Some(signed_min_sdk);
                    return Ok(AttrOutcome::PlatformNotSupported);
                }
            }
            _ => {}
        }
    }
    Ok(AttrOutcome::Ok)
}

fn verify_proof_of_rotation(por: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    if por.len() < 4 {
        return Err("Proof-of-rotation record is truncated".to_string());
    }
    let mut pos = 4usize;
    let mut last_spki: Option<Vec<u8>> = None;
    let mut last_sig_algorithm: Option<u32> = None;
    let mut seen = BTreeSet::new();
    let mut certs = Vec::new();
    while pos < por.len() {
        let level = lp(por, &mut pos)?;
        let mut level_pos = 0usize;
        let signed_data = lp(level, &mut level_pos)?;
        let _flags = read_u32_le(level, level_pos)?;
        let sig_algorithm = read_u32_le(level, level_pos + 4)?;
        let mut sig_pos = level_pos + 8;
        let signature = lp(level, &mut sig_pos)?;
        if let (Some(spki), Some(alg)) = (last_spki.as_deref(), last_sig_algorithm) {
            verify_signature_direct(spki, alg, signed_data, signature)?;
        }
        let mut data_pos = 0usize;
        let encoded_cert = lp(signed_data, &mut data_pos)?;
        let signed_sig_algorithm = read_u32_le(signed_data, data_pos)?;
        if let Some(previous_alg) = last_sig_algorithm {
            if previous_alg != signed_sig_algorithm {
                return Err(
                    "Signing algorithm ID mismatch when verifying Proof-of-rotation record"
                        .to_string(),
                );
            }
        }
        let spki = certificate_spki(encoded_cert)?.to_vec();
        if !seen.insert(encoded_cert.to_vec()) {
            return Err(
                "Encountered duplicate entries in Proof-of-rotation record. All signing certificates should be unique"
                    .to_string(),
            );
        }
        certs.push(encoded_cert.to_vec());
        last_spki = Some(spki);
        last_sig_algorithm = Some(sig_algorithm);
    }
    Ok(certs)
}

fn is_supported_signature_algorithm(alg: u32) -> bool {
    matches!(
        alg,
        SIG_RSA_PSS_SHA256
            | SIG_RSA_PSS_SHA512
            | SIG_RSA_PKCS1_SHA256
            | SIG_RSA_PKCS1_SHA512
            | SIG_ECDSA_SHA256
            | SIG_ECDSA_SHA512
            | SIG_DSA_SHA256
            | SIG_VERITY_RSA_PKCS1_SHA256
            | SIG_VERITY_ECDSA_SHA256
            | SIG_VERITY_DSA_SHA256
    )
}

fn content_digest_algorithm(alg: u32) -> u32 {
    match alg {
        SIG_RSA_PSS_SHA256
        | SIG_RSA_PKCS1_SHA256
        | SIG_ECDSA_SHA256
        | SIG_DSA_SHA256 => CONTENT_DIGEST_CHUNKED_SHA256,
        SIG_RSA_PSS_SHA512 | SIG_RSA_PKCS1_SHA512 | SIG_ECDSA_SHA512 => {
            CONTENT_DIGEST_CHUNKED_SHA512
        }
        SIG_VERITY_RSA_PKCS1_SHA256
        | SIG_VERITY_ECDSA_SHA256
        | SIG_VERITY_DSA_SHA256 => CONTENT_DIGEST_VERITY_CHUNKED_SHA256,
        _ => CONTENT_DIGEST_CHUNKED_SHA256,
    }
}

fn content_digest_rank(alg: u32) -> u32 {
    match content_digest_algorithm(alg) {
        CONTENT_DIGEST_CHUNKED_SHA512 => 3,
        CONTENT_DIGEST_VERITY_CHUNKED_SHA256 => 2,
        _ => 1,
    }
}

fn verify_integrity(
    bytes: &[u8],
    info: &SignatureInfo<'_>,
    content_digests: &BTreeMap<u32, Vec<u8>>,
) -> Result<(), String> {
    if content_digests.is_empty() {
        return Err("No digests provided".to_string());
    }
    let eocd = bytes
        .get(info.eocd_offset..)
        .ok_or_else(|| "EOCD offset out of range".to_string())?;
    if eocd.len() < 20 {
        return Err("EOCD too short".to_string());
    }
    let mut patched_eocd = eocd.to_vec();
    let block_offset = u32::try_from(info.signing_block_offset)
        .map_err(|_| "APK Signing Block offset out of range".to_string())?;
    patched_eocd[16..20].copy_from_slice(&block_offset.to_le_bytes());
    let before = bytes
        .get(..info.signing_block_offset)
        .ok_or_else(|| "APK signing block offset out of range".to_string())?;
    let central_dir = bytes
        .get(info.central_dir_offset..info.eocd_offset)
        .ok_or_else(|| "APK central directory out of range".to_string())?;
    let sections = [before, central_dir, patched_eocd.as_slice()];
    let mut verified = false;
    if let Some(expected) = content_digests.get(&CONTENT_DIGEST_CHUNKED_SHA256) {
        let actual = chunked_digest_sha256(&sections);
        if actual.as_slice() != expected.as_slice() {
            return Err("SHA-256 digest of contents did not verify".to_string());
        }
        verified = true;
    }
    if let Some(expected) = content_digests.get(&CONTENT_DIGEST_CHUNKED_SHA512) {
        let actual = chunked_digest_sha512(&sections);
        if actual.as_slice() != expected.as_slice() {
            return Err("SHA-512 digest of contents did not verify".to_string());
        }
        verified = true;
    }
    if let Some(expected) = content_digests.get(&CONTENT_DIGEST_VERITY_CHUNKED_SHA256) {
        verify_verity_digest(bytes, info, expected)?;
        verified = true;
    }
    if !verified {
        return Err("No known digest exists for integrity check".to_string());
    }
    Ok(())
}

fn chunked_digest_sha256(sections: &[&[u8]]) -> [u8; 32] {
    const CHUNK: usize = 1024 * 1024;
    let mut chunk_digests: Vec<[u8; 32]> = Vec::new();
    for section in sections {
        for chunk in section.chunks(CHUNK) {
            let mut hasher = Sha256::new();
            hasher.update([0xa5]);
            hasher.update((chunk.len() as u32).to_le_bytes());
            hasher.update(chunk);
            chunk_digests.push(hasher.finalize().into());
        }
    }
    let mut top = Sha256::new();
    top.update([0x5a]);
    top.update((chunk_digests.len() as u32).to_le_bytes());
    for digest in chunk_digests {
        top.update(digest);
    }
    top.finalize().into()
}

fn chunked_digest_sha512(sections: &[&[u8]]) -> [u8; 64] {
    const CHUNK: usize = 1024 * 1024;
    let mut chunk_digests: Vec<[u8; 64]> = Vec::new();
    for section in sections {
        for chunk in section.chunks(CHUNK) {
            let mut hasher = Sha512::new();
            hasher.update([0xa5]);
            hasher.update((chunk.len() as u32).to_le_bytes());
            hasher.update(chunk);
            chunk_digests.push(hasher.finalize().into());
        }
    }
    let mut top = Sha512::new();
    top.update([0x5a]);
    top.update((chunk_digests.len() as u32).to_le_bytes());
    for digest in chunk_digests {
        top.update(digest);
    }
    top.finalize().into()
}

fn verify_verity_digest(
    bytes: &[u8],
    info: &SignatureInfo<'_>,
    expected: &[u8],
) -> Result<(), String> {
    if expected.len() != 40 {
        return Err(format!("Verity digest size is wrong: {}", expected.len()));
    }
    let signing_block_size = info.central_dir_offset - info.signing_block_offset;
    let source_length = i64::from_le_bytes(expected[32..40].try_into().expect("source length"));
    if source_length != bytes.len() as i64 - signing_block_size as i64 {
        return Err("APK content size did not verify".to_string());
    }
    if info.signing_block_offset % 4096 != 0 {
        return Err(format!(
            "APK Signing Block does not start at the page boundary: {}",
            info.signing_block_offset
        ));
    }
    if signing_block_size % 4096 != 0 {
        return Err(format!(
            "Size of APK Signing Block is not a multiple of 4096: {signing_block_size}"
        ));
    }
    let eocd_cd_offset_field = info
        .eocd_offset
        .checked_add(16)
        .ok_or_else(|| "EOCD offset overflow".to_string())?;
    if eocd_cd_offset_field + 4 > bytes.len() {
        return Err("EOCD too short".to_string());
    }
    let patched = (info.signing_block_offset as u32).to_le_bytes();
    let segments: [&[u8]; 4] = [
        &bytes[..info.signing_block_offset],
        &bytes[info.central_dir_offset..eocd_cd_offset_field],
        &patched,
        &bytes[eocd_cd_offset_field + 4..],
    ];
    let mut seg_index = 0usize;
    let mut seg_pos = 0usize;
    let salt = [0u8; 8];
    let mut level = Vec::new();
    loop {
        let mut block = [0u8; 4096];
        let mut filled = 0usize;
        while filled < block.len() {
            while seg_index < segments.len() && seg_pos >= segments[seg_index].len() {
                seg_index += 1;
                seg_pos = 0;
            }
            if seg_index >= segments.len() {
                break;
            }
            let segment = segments[seg_index];
            let take = (block.len() - filled).min(segment.len() - seg_pos);
            block[filled..filled + take].copy_from_slice(&segment[seg_pos..seg_pos + take]);
            filled += take;
            seg_pos += take;
        }
        if filled == 0 {
            break;
        }
        let mut hasher = Sha256::new();
        hasher.update(salt);
        hasher.update(block);
        level.extend_from_slice(&hasher.finalize());
    }
    pad_to_page(&mut level);
    while level.len() > 4096 {
        let mut next = Vec::new();
        for block in level.chunks(4096) {
            let mut hasher = Sha256::new();
            hasher.update(salt);
            hasher.update(block);
            next.extend_from_slice(&hasher.finalize());
        }
        pad_to_page(&mut next);
        level = next;
    }
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(&level[..4096]);
    let root = hasher.finalize();
    if root.as_slice() != &expected[..32] {
        return Err("APK verity digest of contents did not verify".to_string());
    }
    Ok(())
}

fn pad_to_page(level: &mut Vec<u8>) {
    let target = if level.is_empty() {
        4096
    } else {
        level.len().div_ceil(4096) * 4096
    };
    level.resize(target, 0);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DigestAlg {
    Md5,
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

impl DigestAlg {
    fn from_oid(oid: &[u8]) -> Option<Self> {
        if oid == MD5_OID {
            Some(Self::Md5)
        } else if oid == SHA1_OID {
            Some(Self::Sha1)
        } else if oid == SHA224_OID {
            Some(Self::Sha224)
        } else if oid == SHA256_OID {
            Some(Self::Sha256)
        } else if oid == SHA384_OID {
            Some(Self::Sha384)
        } else if oid == SHA512_OID {
            Some(Self::Sha512)
        } else {
            None
        }
    }

    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Md5 => Md5::digest(data).to_vec(),
            Self::Sha1 => Sha1::digest(data).to_vec(),
            Self::Sha224 => Sha224::digest(data).to_vec(),
            Self::Sha256 => Sha256::digest(data).to_vec(),
            Self::Sha384 => Sha384::digest(data).to_vec(),
            Self::Sha512 => Sha512::digest(data).to_vec(),
        }
    }

    fn attr_name(self) -> &'static str {
        match self {
            Self::Md5 => "MD5",
            Self::Sha1 => "SHA1",
            Self::Sha224 => "SHA-224",
            Self::Sha256 => "SHA-256",
            Self::Sha384 => "SHA-384",
            Self::Sha512 => "SHA-512",
        }
    }
}

fn verify_signature_direct(
    spki: &[u8],
    algorithm: u32,
    message: &[u8],
    signature: &[u8],
) -> Result<(), String> {
    match algorithm {
        SIG_RSA_PSS_SHA256 => {
            let key = RsaPublicKey::from_public_key_der(spki)
                .map_err(|e| format!("RSA public key: {e}"))?;
            let digest = Sha256::digest(message);
            key.verify(Pss::new::<Sha256>(), &digest, signature)
                .map_err(|_| "RSA-PSS SHA-256 signature did not verify".to_string())
        }
        SIG_RSA_PSS_SHA512 => {
            let key = RsaPublicKey::from_public_key_der(spki)
                .map_err(|e| format!("RSA public key: {e}"))?;
            let digest = Sha512::digest(message);
            key.verify(Pss::new::<Sha512>(), &digest, signature)
                .map_err(|_| "RSA-PSS SHA-512 signature did not verify".to_string())
        }
        SIG_RSA_PKCS1_SHA256 | SIG_VERITY_RSA_PKCS1_SHA256 => {
            rsa_pkcs1_verify::<Sha256>(spki, message, signature)
        }
        SIG_RSA_PKCS1_SHA512 => rsa_pkcs1_verify::<Sha512>(spki, message, signature),
        SIG_ECDSA_SHA256 | SIG_VERITY_ECDSA_SHA256 => {
            verify_ecdsa(spki, &Sha256::digest(message), signature)
        }
        SIG_ECDSA_SHA512 => verify_ecdsa(spki, &Sha512::digest(message), signature),
        SIG_DSA_SHA256 | SIG_VERITY_DSA_SHA256 => {
            verify_dsa(spki, &Sha256::digest(message), signature)
        }
        other => Err(format!(
            "Unknown APK signature algorithm 0x{other:x}"
        )),
    }
}

fn rsa_pkcs1_verify<D>(spki: &[u8], message: &[u8], signature: &[u8]) -> Result<(), String>
where
    D: Digest + AssociatedOid,
{
    let key = RsaPublicKey::from_public_key_der(spki)
        .map_err(|e| format!("RSA public key: {e}"))?;
    let digest = D::digest(message);
    key.verify(Pkcs1v15Sign::new::<D>(), &digest, signature)
        .map_err(|_| "RSA PKCS#1 v1.5 signature did not verify".to_string())
}

fn rsa_pkcs1_verify_prehashed<D>(
    spki: &[u8],
    prehash: &[u8],
    signature: &[u8],
) -> Result<(), String>
where
    D: Digest + AssociatedOid,
{
    let key = RsaPublicKey::from_public_key_der(spki)
        .map_err(|e| format!("RSA public key: {e}"))?;
    key.verify(Pkcs1v15Sign::new::<D>(), prehash, signature)
        .map_err(|_| "RSA PKCS#1 v1.5 signature did not verify".to_string())
}

enum KeyKind {
    Rsa,
    Dsa,
    Ec,
}

fn parse_signature_oid(oid: &[u8]) -> Result<(KeyKind, Option<DigestAlg>), String> {
    let value = if oid == RSA_ENCRYPTION_OID {
        (KeyKind::Rsa, None)
    } else if oid == MD5_WITH_RSA_OID {
        (KeyKind::Rsa, Some(DigestAlg::Md5))
    } else if oid == SHA1_WITH_RSA_OID {
        (KeyKind::Rsa, Some(DigestAlg::Sha1))
    } else if oid == SHA224_WITH_RSA_OID {
        (KeyKind::Rsa, Some(DigestAlg::Sha224))
    } else if oid == SHA256_WITH_RSA_OID {
        (KeyKind::Rsa, Some(DigestAlg::Sha256))
    } else if oid == SHA384_WITH_RSA_OID {
        (KeyKind::Rsa, Some(DigestAlg::Sha384))
    } else if oid == SHA512_WITH_RSA_OID {
        (KeyKind::Rsa, Some(DigestAlg::Sha512))
    } else if oid == DSA_ENCRYPTION_OID {
        (KeyKind::Dsa, None)
    } else if oid == DSA_WITH_SHA1_OID {
        (KeyKind::Dsa, Some(DigestAlg::Sha1))
    } else if oid == DSA_WITH_SHA224_OID {
        (KeyKind::Dsa, Some(DigestAlg::Sha224))
    } else if oid == DSA_WITH_SHA256_OID {
        (KeyKind::Dsa, Some(DigestAlg::Sha256))
    } else if oid == DSA_WITH_SHA384_OID {
        (KeyKind::Dsa, Some(DigestAlg::Sha384))
    } else if oid == DSA_WITH_SHA512_OID {
        (KeyKind::Dsa, Some(DigestAlg::Sha512))
    } else if oid == EC_PUBLIC_KEY_OID {
        (KeyKind::Ec, None)
    } else if oid == ECDSA_WITH_SHA1_OID {
        (KeyKind::Ec, Some(DigestAlg::Sha1))
    } else if oid == ECDSA_WITH_SHA224_OID {
        (KeyKind::Ec, Some(DigestAlg::Sha224))
    } else if oid == ECDSA_WITH_SHA256_OID {
        (KeyKind::Ec, Some(DigestAlg::Sha256))
    } else if oid == ECDSA_WITH_SHA384_OID {
        (KeyKind::Ec, Some(DigestAlg::Sha384))
    } else if oid == ECDSA_WITH_SHA512_OID {
        (KeyKind::Ec, Some(DigestAlg::Sha512))
    } else {
        return Err("Unknown PKCS#7 signature algorithm".to_string());
    };
    Ok(value)
}

fn verify_v1_signature(
    spki: &[u8],
    key_kind: KeyKind,
    digest_alg: DigestAlg,
    message: &[u8],
    signature: &[u8],
) -> Result<(), String> {
    let prehash = digest_alg.digest(message);
    match key_kind {
        KeyKind::Rsa => match digest_alg {
            DigestAlg::Md5 => rsa_pkcs1_verify_prehashed::<Md5>(spki, &prehash, signature),
            DigestAlg::Sha1 => rsa_pkcs1_verify_prehashed::<Sha1>(spki, &prehash, signature),
            DigestAlg::Sha224 => {
                rsa_pkcs1_verify_prehashed::<Sha224>(spki, &prehash, signature)
            }
            DigestAlg::Sha256 => {
                rsa_pkcs1_verify_prehashed::<Sha256>(spki, &prehash, signature)
            }
            DigestAlg::Sha384 => {
                rsa_pkcs1_verify_prehashed::<Sha384>(spki, &prehash, signature)
            }
            DigestAlg::Sha512 => {
                rsa_pkcs1_verify_prehashed::<Sha512>(spki, &prehash, signature)
            }
        },
        KeyKind::Dsa => verify_dsa(spki, &prehash, signature),
        KeyKind::Ec => verify_ecdsa(spki, &prehash, signature),
    }
}

#[derive(Clone, Copy)]
enum EcCurve {
    P256,
    P384,
    P521,
}

impl EcCurve {
    fn field_size(self) -> usize {
        match self {
            Self::P256 => 32,
            Self::P384 => 48,
            Self::P521 => 66,
        }
    }
}

fn parse_ec_spki(spki: &[u8]) -> Result<(EcCurve, &[u8]), String> {
    let mut pos = 0usize;
    let (tag, content, _, end) = der_tlv(spki, &mut pos)?;
    if tag != 0x30 || end != spki.len() {
        return Err("Invalid EC SubjectPublicKeyInfo".to_string());
    }
    let mut p = 0usize;
    let (alg_tag, alg_content, _, _) = der_tlv(content, &mut p)?;
    if alg_tag != 0x30 {
        return Err("Invalid EC AlgorithmIdentifier".to_string());
    }
    let mut ap = 0usize;
    let (oid_tag, oid, _, _) = der_tlv(alg_content, &mut ap)?;
    if oid_tag != 0x06 || oid != EC_PUBLIC_KEY_OID {
        return Err("Unsupported EC public key algorithm".to_string());
    }
    let (param_tag, param, _, _) = der_tlv(alg_content, &mut ap)?;
    if param_tag != 0x06 {
        return Err("Unsupported EC parameters".to_string());
    }
    let curve = if param == P256_OID {
        EcCurve::P256
    } else if param == P384_OID {
        EcCurve::P384
    } else if param == P521_OID {
        EcCurve::P521
    } else {
        return Err("Unsupported EC curve".to_string());
    };
    let (bs_tag, bs, _, _) = der_tlv(content, &mut p)?;
    if bs_tag != 0x03 || bs.is_empty() || bs[0] != 0 {
        return Err("Invalid EC subject public key".to_string());
    }
    Ok((curve, &bs[1..]))
}

fn parse_ecdsa_der_signature(signature: &[u8], field_size: usize) -> Result<Vec<u8>, String> {
    let mut pos = 0usize;
    let (tag, content, _, end) = der_tlv(signature, &mut pos)?;
    if tag != 0x30 || end != signature.len() {
        return Err("Invalid ECDSA signature".to_string());
    }
    let mut p = 0usize;
    let (r_tag, r, _, _) = der_tlv(content, &mut p)?;
    let (s_tag, s, _, _) = der_tlv(content, &mut p)?;
    if r_tag != 0x02 || s_tag != 0x02 || p != content.len() {
        return Err("Invalid ECDSA signature".to_string());
    }
    let normalize = |bytes: &[u8]| -> Result<Vec<u8>, String> {
        if bytes.is_empty() {
            return Err("Invalid ECDSA signature integer".to_string());
        }
        let mut start = 0usize;
        while start + 1 < bytes.len() && bytes[start] == 0 {
            start += 1;
        }
        let trimmed = &bytes[start..];
        if trimmed.len() > field_size {
            return Err("ECDSA signature integer too large".to_string());
        }
        let mut out = vec![0u8; field_size];
        out[field_size - trimmed.len()..].copy_from_slice(trimmed);
        Ok(out)
    };
    let r = normalize(r)?;
    let s = normalize(s)?;
    let mut raw = Vec::with_capacity(field_size * 2);
    raw.extend_from_slice(&r);
    raw.extend_from_slice(&s);
    Ok(raw)
}

fn padded_ecdsa_prehash(digest: &[u8], field_size: usize) -> Vec<u8> {
    if digest.len() < field_size {
        let mut out = vec![0u8; field_size - digest.len()];
        out.extend_from_slice(digest);
        out
    } else {
        digest.to_vec()
    }
}

fn verify_ecdsa(spki: &[u8], digest: &[u8], signature: &[u8]) -> Result<(), String> {
    let (curve, point) = parse_ec_spki(spki)?;
    let field_size = curve.field_size();
    let raw_signature = parse_ecdsa_der_signature(signature, field_size)?;
    let prehash = padded_ecdsa_prehash(digest, field_size);
    match curve {
        EcCurve::P256 => {
            let key = p256::ecdsa::VerifyingKey::from_sec1_bytes(point)
                .map_err(|e| format!("EC public key: {e}"))?;
            let signature = p256::ecdsa::Signature::from_slice(&raw_signature)
                .map_err(|e| format!("ECDSA signature: {e}"))?;
            key.verify_prehash(&prehash, &signature)
                .map_err(|_| "ECDSA signature did not verify".to_string())
        }
        EcCurve::P384 => {
            let key = p384::ecdsa::VerifyingKey::from_sec1_bytes(point)
                .map_err(|e| format!("EC public key: {e}"))?;
            let signature = p384::ecdsa::Signature::from_slice(&raw_signature)
                .map_err(|e| format!("ECDSA signature: {e}"))?;
            key.verify_prehash(&prehash, &signature)
                .map_err(|_| "ECDSA signature did not verify".to_string())
        }
        EcCurve::P521 => {
            let key = p521::ecdsa::VerifyingKey::from_sec1_bytes(point)
                .map_err(|e| format!("EC public key: {e}"))?;
            let signature = p521::ecdsa::Signature::from_slice(&raw_signature)
                .map_err(|e| format!("ECDSA signature: {e}"))?;
            key.verify_prehash(&prehash, &signature)
                .map_err(|_| "ECDSA signature did not verify".to_string())
        }
    }
}

fn verify_dsa(spki: &[u8], digest: &[u8], signature: &[u8]) -> Result<(), String> {
    let key = dsa::VerifyingKey::from_public_key_der(spki)
        .map_err(|e| format!("DSA public key: {e}"))?;
    let signature =
        dsa::Signature::try_from(signature).map_err(|e| format!("DSA signature: {e}"))?;
    key.verify_prehash(digest, &signature)
        .map_err(|_| "DSA signature did not verify".to_string())
}

fn der_tlv<'a>(
    data: &'a [u8],
    pos: &mut usize,
) -> Result<(u8, &'a [u8], &'a [u8], usize), String> {
    let start = *pos;
    let tag = *data
        .get(start)
        .ok_or_else(|| "truncated DER tag".to_string())?;
    if tag & 0x1f == 0x1f {
        return Err("unsupported DER tag".to_string());
    }
    let first = *data
        .get(start + 1)
        .ok_or_else(|| "truncated DER length".to_string())?;
    let (len, len_bytes) = if first & 0x80 == 0 {
        (first as usize, 1usize)
    } else {
        let count = (first & 0x7f) as usize;
        if count == 0 || count > 4 {
            return Err("unsupported DER length".to_string());
        }
        let mut len = 0usize;
        for i in 0..count {
            let byte = *data
                .get(start + 2 + i)
                .ok_or_else(|| "truncated DER long length".to_string())?;
            len = (len << 8) | usize::from(byte);
        }
        (len, 1 + count)
    };
    let content_start = start + 1 + len_bytes;
    let end = content_start
        .checked_add(len)
        .ok_or_else(|| "DER length overflow".to_string())?;
    let full = data
        .get(start..end)
        .ok_or_else(|| "truncated DER value".to_string())?;
    let content = &data[content_start..end];
    *pos = end;
    Ok((tag, content, full, end))
}

fn certificate_spki(cert_der: &[u8]) -> Result<&[u8], String> {
    let mut pos = 0usize;
    let (tag, content, _, end) = der_tlv(cert_der, &mut pos)?;
    if tag != 0x30 || end != cert_der.len() {
        return Err("Invalid X.509 certificate".to_string());
    }
    let mut p = 0usize;
    let (tbs_tag, tbs, _, _) = der_tlv(content, &mut p)?;
    if tbs_tag != 0x30 {
        return Err("Invalid X.509 TBSCertificate".to_string());
    }
    let mut t = 0usize;
    let mut first = der_tlv(tbs, &mut t)?;
    if first.0 == 0xA0 {
        first = der_tlv(tbs, &mut t)?;
    }
    if first.0 != 0x02 {
        return Err("Invalid X.509 serial number".to_string());
    }
    let (sig_tag, _, _, _) = der_tlv(tbs, &mut t)?;
    if sig_tag != 0x30 {
        return Err("Invalid X.509 signature algorithm".to_string());
    }
    let (issuer_tag, _, _, _) = der_tlv(tbs, &mut t)?;
    if issuer_tag != 0x30 {
        return Err("Invalid X.509 issuer".to_string());
    }
    let (validity_tag, _, _, _) = der_tlv(tbs, &mut t)?;
    if validity_tag != 0x30 {
        return Err("Invalid X.509 validity".to_string());
    }
    let (subject_tag, _, _, _) = der_tlv(tbs, &mut t)?;
    if subject_tag != 0x30 {
        return Err("Invalid X.509 subject".to_string());
    }
    let (spki_tag, _, spki, _) = der_tlv(tbs, &mut t)?;
    if spki_tag != 0x30 {
        return Err("Invalid X.509 subject public key info".to_string());
    }
    Ok(spki)
}

fn certificate_issuer_serial(cert_der: &[u8]) -> Result<(&[u8], &[u8]), String> {
    let mut pos = 0usize;
    let (tag, content, _, end) = der_tlv(cert_der, &mut pos)?;
    if tag != 0x30 || end != cert_der.len() {
        return Err("Invalid X.509 certificate".to_string());
    }
    let mut p = 0usize;
    let (tbs_tag, tbs, _, _) = der_tlv(content, &mut p)?;
    if tbs_tag != 0x30 {
        return Err("Invalid X.509 TBSCertificate".to_string());
    }
    let mut t = 0usize;
    let mut serial = der_tlv(tbs, &mut t)?;
    if serial.0 == 0xA0 {
        serial = der_tlv(tbs, &mut t)?;
    }
    if serial.0 != 0x02 {
        return Err("Invalid X.509 serial number".to_string());
    }
    let (sig_tag, _, _, _) = der_tlv(tbs, &mut t)?;
    if sig_tag != 0x30 {
        return Err("Invalid X.509 signature algorithm".to_string());
    }
    let (issuer_tag, _, issuer, _) = der_tlv(tbs, &mut t)?;
    if issuer_tag != 0x30 {
        return Err("Invalid X.509 issuer".to_string());
    }
    Ok((issuer, serial.1))
}

fn parse_pkcs7_signed_data(block: &[u8]) -> Result<&[u8], String> {
    let mut pos = 0usize;
    let (tag, content, _, end) = der_tlv(block, &mut pos)?;
    if tag != 0x30 || end != block.len() {
        return Err("Invalid PKCS#7 ContentInfo".to_string());
    }
    let mut p = 0usize;
    let (oid_tag, oid, _, _) = der_tlv(content, &mut p)?;
    if oid_tag != 0x06 || oid != SIGNED_DATA_OID {
        return Err("PKCS#7 ContentInfo is not SignedData".to_string());
    }
    let (ctx_tag, ctx_content, _, _) = der_tlv(content, &mut p)?;
    if ctx_tag != 0xA0 {
        return Err("PKCS#7 SignedData wrapper is missing".to_string());
    }
    let mut w = 0usize;
    let (sd_tag, sd_content, _, sd_end) = der_tlv(ctx_content, &mut w)?;
    if sd_tag != 0x30 || sd_end != ctx_content.len() {
        return Err("Invalid PKCS#7 SignedData".to_string());
    }
    Ok(sd_content)
}

fn parse_algorithm_identifier_oid<'a>(data: &'a [u8], pos: &mut usize) -> Result<&'a [u8], String> {
    let (tag, content, _, _) = der_tlv(data, pos)?;
    if tag != 0x30 {
        return Err("Invalid AlgorithmIdentifier".to_string());
    }
    let mut p = 0usize;
    let (oid_tag, oid, _, _) = der_tlv(content, &mut p)?;
    if oid_tag != 0x06 {
        return Err("AlgorithmIdentifier has no OID".to_string());
    }
    Ok(oid)
}

fn verify_pkcs7(block: &[u8], sf: &[u8]) -> Result<Vec<u8>, String> {
    let signed_data = parse_pkcs7_signed_data(block)?;
    let mut pos = 0usize;
    let (version_tag, _, _, _) = der_tlv(signed_data, &mut pos)?;
    if version_tag != 0x02 {
        return Err("PKCS#7 SignedData has no version".to_string());
    }
    let (digest_algs_tag, _, _, _) = der_tlv(signed_data, &mut pos)?;
    if digest_algs_tag != 0x31 {
        return Err("PKCS#7 SignedData has no digestAlgorithms".to_string());
    }
    let (content_info_tag, _, _, _) = der_tlv(signed_data, &mut pos)?;
    if content_info_tag != 0x30 {
        return Err("PKCS#7 SignedData has no contentInfo".to_string());
    }
    let mut certs: Vec<&[u8]> = Vec::new();
    let mut signer_infos: Option<&[u8]> = None;
    while pos < signed_data.len() {
        let (tag, content, _, _) = der_tlv(signed_data, &mut pos)?;
        match tag {
            0xA0 => {
                let mut cp = 0usize;
                while cp < content.len() {
                    let (ct, _, cert_full, _) = der_tlv(content, &mut cp)?;
                    if ct != 0x30 {
                        return Err("Invalid PKCS#7 certificate set".to_string());
                    }
                    certs.push(cert_full);
                }
            }
            0xA1 => {}
            0x31 => signer_infos = Some(content),
            _ => return Err("Unexpected PKCS#7 SignedData element".to_string()),
        }
    }
    let signer_infos = signer_infos.ok_or_else(|| "PKCS#7 has no SignerInfos".to_string())?;
    let mut ip = 0usize;
    let mut verified = None;
    while ip < signer_infos.len() {
        let (tag, signer_info, _, _) = der_tlv(signer_infos, &mut ip)?;
        if tag != 0x30 {
            return Err("Invalid PKCS#7 SignerInfo".to_string());
        }
        if let Ok(Some(cert)) = verify_pkcs7_signer(signer_info, &certs, sf) {
            if verified.is_none() {
                verified = Some(cert.to_vec());
            }
        }
    }
    verified.ok_or_else(|| "Failed to verify signature: no verified SignerInfos".to_string())
}

fn verify_pkcs7_signer<'a>(
    signer_info: &'a [u8],
    certs: &[&'a [u8]],
    sf: &[u8],
) -> Result<Option<&'a [u8]>, String> {
    let mut pos = 0usize;
    let (version_tag, _, _, _) = der_tlv(signer_info, &mut pos)?;
    if version_tag != 0x02 {
        return Err("SignerInfo has no version".to_string());
    }
    let (sid_tag, sid_content, _, _) = der_tlv(signer_info, &mut pos)?;
    let (issuer, serial) = if sid_tag == 0x30 {
        let mut sp = 0usize;
        let (issuer_tag, _, issuer_full, _) = der_tlv(sid_content, &mut sp)?;
        let (serial_tag, serial_content, _, _) = der_tlv(sid_content, &mut sp)?;
        if issuer_tag != 0x30 || serial_tag != 0x02 {
            return Err("Invalid SignerInfo issuer and serial number".to_string());
        }
        (issuer_full, serial_content)
    } else if sid_tag == 0x80 {
        return Ok(None);
    } else {
        return Err("Invalid SignerInfo sid".to_string());
    };
    let digest_oid = parse_algorithm_identifier_oid(signer_info, &mut pos)?;
    let Some(digest_alg) = DigestAlg::from_oid(digest_oid) else {
        return Ok(None);
    };
    let mut peek_pos = pos;
    let (peek_tag, _, _, _) = der_tlv(signer_info, &mut peek_pos)?;
    let signed_attrs = if peek_tag == 0xA0 {
        let (tag, content, full, _) = der_tlv(signer_info, &mut pos)?;
        if tag != 0xA0 {
            return Err("Invalid SignerInfo signed attributes".to_string());
        }
        Some((full, content))
    } else {
        None
    };
    let sig_oid = parse_algorithm_identifier_oid(signer_info, &mut pos)?;
    let (sig_tag, signature, _, _) = der_tlv(signer_info, &mut pos)?;
    if sig_tag != 0x04 {
        return Err("SignerInfo has no signature".to_string());
    }
    let Some(cert) = certs.iter().copied().find(|cert| {
        certificate_issuer_serial(cert)
            .is_ok_and(|(cert_issuer, cert_serial)| cert_issuer == issuer && cert_serial == serial)
    }) else {
        return Ok(None);
    };
    let cert_spki = certificate_spki(cert)?;
    let signed_bytes = if let Some((attrs_full, attrs_content)) = signed_attrs {
        let mut ap = 0usize;
        let mut message_digest: Option<&[u8]> = None;
        while ap < attrs_content.len() {
            let (attr_tag, attr_content, _, _) = der_tlv(attrs_content, &mut ap)?;
            if attr_tag != 0x30 {
                return Err("Invalid signed attribute".to_string());
            }
            let mut cp = 0usize;
            let (attr_oid_tag, attr_oid, _, _) = der_tlv(attr_content, &mut cp)?;
            if attr_oid_tag != 0x06 {
                return Err("Signed attribute has no OID".to_string());
            }
            let (values_tag, values_content, _, _) = der_tlv(attr_content, &mut cp)?;
            if values_tag != 0x31 {
                return Err("Signed attribute has no value set".to_string());
            }
            if attr_oid == MESSAGE_DIGEST_ATTR_OID {
                let mut vp = 0usize;
                let (value_tag, value_content, _, _) = der_tlv(values_content, &mut vp)?;
                if value_tag != 0x04 {
                    return Err("messageDigest attribute is not an OCTET STRING".to_string());
                }
                message_digest = Some(value_content);
            } else if attr_oid == CONTENT_TYPE_ATTR_OID {
                let mut vp = 0usize;
                let (value_tag, value_content, _, _) = der_tlv(values_content, &mut vp)?;
                if value_tag != 0x06 || value_content != DATA_OID {
                    return Err("Unexpected contentType attribute".to_string());
                }
            }
        }
        let Some(expected_digest) = message_digest else {
            return Err("Signed attributes have no messageDigest".to_string());
        };
        let computed = digest_alg.digest(sf);
        if computed.as_slice() != expected_digest {
            return Err("messageDigest attribute does not match signature file".to_string());
        }
        let mut signed = attrs_full.to_vec();
        if signed.is_empty() {
            return Err("Empty signed attributes".to_string());
        }
        signed[0] = 0x31;
        signed
    } else {
        sf.to_vec()
    };
    let (key_kind, sig_digest_alg) = parse_signature_oid(sig_oid)?;
    if let Some(expected) = sig_digest_alg {
        if expected != digest_alg {
            return Err("Signature algorithm digest does not match digestAlgorithm".to_string());
        }
    }
    verify_v1_signature(
        cert_spki,
        key_kind,
        digest_alg,
        &signed_bytes,
        signature,
    )?;
    Ok(Some(cert))
}

type AttrMap = BTreeMap<String, String>;

struct ManifestReader<'a> {
    buf: &'a [u8],
    pos: usize,
    consecutive_line_breaks: usize,
    name: String,
    value: String,
}

impl<'a> ManifestReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            consecutive_line_breaks: 0,
            name: String::new(),
            value: String::new(),
        }
    }

    fn read_header(&mut self) -> Result<bool, String> {
        if self.consecutive_line_breaks > 1 {
            self.consecutive_line_breaks = 0;
            return Ok(false);
        }
        self.read_name()?;
        self.consecutive_line_breaks = 0;
        self.read_value()?;
        Ok(self.consecutive_line_breaks > 0)
    }

    fn read_name(&mut self) -> Result<(), String> {
        let mark = self.pos;
        while self.pos < self.buf.len() {
            let byte = self.buf[self.pos];
            self.pos += 1;
            if byte != b':' {
                continue;
            }
            let name_bytes = &self.buf[mark..self.pos - 1];
            let name = String::from_utf8_lossy(name_bytes).to_string();
            let Some(space) = self.buf.get(self.pos) else {
                return Err(format!("Invalid value for attribute '{name}'"));
            };
            if *space != b' ' {
                return Err(format!("Invalid value for attribute '{name}'"));
            }
            self.pos += 1;
            if name_bytes.is_empty()
                || !name_bytes
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
            {
                return Err("Invalid attributes name".to_string());
            }
            self.name = name;
            return Ok(());
        }
        Ok(())
    }

    fn read_value(&mut self) -> Result<(), String> {
        let mut last_cr = false;
        let mut mark = self.pos;
        let mut last = self.pos;
        let mut value_buf = Vec::new();
        while self.pos < self.buf.len() {
            let next = self.buf[self.pos];
            self.pos += 1;
            match next {
                0 => return Err("NUL character in a manifest".to_string()),
                b'\n' => {
                    if last_cr {
                        last_cr = false;
                    } else {
                        self.consecutive_line_breaks += 1;
                    }
                    continue;
                }
                b'\r' => {
                    last_cr = true;
                    self.consecutive_line_breaks += 1;
                    continue;
                }
                b' ' => {
                    if self.consecutive_line_breaks == 1 {
                        value_buf.extend_from_slice(&self.buf[mark..last]);
                        mark = self.pos;
                        self.consecutive_line_breaks = 0;
                        continue;
                    }
                }
                _ => {}
            }
            if self.consecutive_line_breaks >= 1 {
                self.pos -= 1;
                break;
            }
            last = self.pos;
        }
        value_buf.extend_from_slice(&self.buf[mark..last]);
        self.value = String::from_utf8_lossy(&value_buf).into_owned();
        Ok(())
    }
}

struct ManifestData {
    main: AttrMap,
    entries: BTreeMap<String, AttrMap>,
    chunks: BTreeMap<String, (usize, usize)>,
    main_end: usize,
}

fn parse_manifest(buf: &[u8], with_chunks: bool) -> Result<ManifestData, String> {
    let mut reader = ManifestReader::new(buf);
    let mut main = AttrMap::new();
    while reader.read_header()? {
        let name = reader.name.to_ascii_lowercase();
        main.insert(name, reader.value.clone());
    }
    let main_end = reader.pos;
    let mut entries: BTreeMap<String, AttrMap> = BTreeMap::new();
    let mut chunks = BTreeMap::new();
    let mut mark = reader.pos;
    while reader.read_header()? {
        if reader.name.to_ascii_lowercase() != "name" {
            return Err("Entry is not named".to_string());
        }
        let entry_name = reader.value.clone();
        let mut attrs = AttrMap::new();
        while reader.read_header()? {
            let name = reader.name.to_ascii_lowercase();
            attrs.insert(name, reader.value.clone());
        }
        if with_chunks {
            if chunks.contains_key(&entry_name) {
                return Err(
                    "A jar verifier does not support more than one entry with the same name"
                        .to_string(),
                );
            }
            chunks.insert(entry_name.clone(), (mark, reader.pos));
            mark = reader.pos;
        }
        let entry = entries.entry(entry_name).or_default();
        for (key, value) in attrs {
            entry.insert(key, value);
        }
    }
    Ok(ManifestData {
        main,
        entries,
        chunks,
        main_end,
    })
}

fn decode_base64(input: &[u8]) -> Option<Vec<u8>> {
    if input.len() % 4 == 1 {
        return None;
    }
    let padding = input.iter().rev().take_while(|&&byte| byte == b'=').count();
    if padding > 2 {
        return None;
    }
    let data = &input[..input.len() - padding];
    if data.contains(&b'=') {
        return None;
    }
    if padding > 0 && input.len() % 4 != 0 {
        return None;
    }
    if data.len() % 4 == 1 {
        return None;
    }
    let value = |byte: u8| -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    let mut index = 0usize;
    while index + 4 <= data.len() {
        let a = value(data[index])?;
        let b = value(data[index + 1])?;
        let c = value(data[index + 2])?;
        let d = value(data[index + 3])?;
        out.push((a << 2) | (b >> 4));
        out.push((b << 4) | (c >> 2));
        out.push((c << 6) | d);
        index += 4;
    }
    match data.len() - index {
        0 => {}
        2 => {
            let a = value(data[index])?;
            let b = value(data[index + 1])?;
            out.push((a << 2) | (b >> 4));
        }
        3 => {
            let a = value(data[index])?;
            let b = value(data[index + 1])?;
            let c = value(data[index + 2])?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        }
        _ => return None,
    }
    Some(out)
}

fn verify_digest_attr(
    attrs: &AttrMap,
    suffix: &str,
    data: &[u8],
    start: usize,
    end: usize,
    ignore_second_endline: bool,
    ignorable: bool,
) -> Result<bool, String> {
    let end = end.min(data.len());
    if start > end {
        return Err("Invalid manifest digest range".to_string());
    }
    for alg in [
        DigestAlg::Sha512,
        DigestAlg::Sha384,
        DigestAlg::Sha256,
        DigestAlg::Sha1,
    ] {
        let key = format!("{}{}", alg.attr_name(), suffix).to_ascii_lowercase();
        let Some(hash) = attrs.get(&key) else {
            continue;
        };
        let slice_end =
            if ignore_second_endline && end >= 2 && data[end - 1] == b'\n' && data[end - 2] == b'\n'
            {
                end - 1
            } else {
                end
            };
        let computed = alg.digest(&data[start..slice_end]);
        let Some(decoded) = decode_base64(hash.as_bytes()) else {
            return Ok(false);
        };
        return Ok(decoded == computed);
    }
    Ok(ignorable)
}

fn verify_v1_entry(
    name: &str,
    data: &[u8],
    manifest: &ManifestData,
    signatures: &BTreeMap<String, BTreeMap<String, AttrMap>>,
    certificates: &BTreeMap<String, Vec<u8>>,
) -> Result<Option<Vec<Vec<u8>>>, String> {
    let Some(attrs) = manifest.entries.get(name) else {
        return Ok(None);
    };
    let mut certs = Vec::new();
    for (signature_file, sf_entries) in signatures {
        if sf_entries.contains_key(name) {
            if let Some(cert) = certificates.get(signature_file) {
                certs.push(cert.clone());
            }
        }
    }
    if certs.is_empty() {
        return Ok(None);
    }
    for alg in [
        DigestAlg::Sha512,
        DigestAlg::Sha384,
        DigestAlg::Sha256,
        DigestAlg::Sha1,
    ] {
        let key = format!("{}-Digest", alg.attr_name()).to_ascii_lowercase();
        if let Some(hash) = attrs.get(&key) {
            let computed = alg.digest(data);
            let Some(decoded) = decode_base64(hash.as_bytes()) else {
                return Err(format!("META-INF/MANIFEST.MF has invalid digest for {name}"));
            };
            if decoded != computed {
                return Err(format!("META-INF/MANIFEST.MF has invalid digest for {name}"));
            }
            return Ok(Some(certs));
        }
    }
    Ok(None)
}

fn read_zip_entry(archive: &mut zip::ZipArchive<Cursor<&[u8]>>, index: usize) -> Result<Vec<u8>, String> {
    let mut entry = archive
        .by_index(index)
        .map_err(|e| format!("Failed to read ZIP entry: {e}"))?;
    let mut data = Vec::new();
    entry
        .read_to_end(&mut data)
        .map_err(|e| format!("Failed to decompress ZIP entry: {e}"))?;
    Ok(data)
}

fn verify_v1(bytes: &[u8]) -> Result<VerifiedApk, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("APK is not a ZIP archive: {e}"))?;
    let entry_count = archive.len();
    let mut names = Vec::with_capacity(entry_count);
    let mut dirs = Vec::with_capacity(entry_count);
    let mut seen = BTreeSet::new();
    for index in 0..entry_count {
        let entry = archive
            .by_index(index)
            .map_err(|e| format!("Failed to read ZIP entry: {e}"))?;
        let name = entry.name().to_string();
        if !seen.insert(name.clone()) {
            return Err(format!("Duplicate ZIP entry {name}"));
        }
        names.push(name);
        dirs.push(entry.is_dir());
    }
    let mut meta: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for index in 0..entry_count {
        if dirs[index] || !names[index].starts_with("META-INF/") {
            continue;
        }
        let data = read_zip_entry(&mut archive, index)?;
        meta.insert(names[index].clone(), data);
    }
    let manifest_bytes = meta
        .get("META-INF/MANIFEST.MF")
        .ok_or_else(|| "APK has no META-INF/MANIFEST.MF".to_string())?
        .clone();
    let manifest = parse_manifest(&manifest_bytes, true)?;
    for entry_name in manifest.entries.keys() {
        if !seen.contains(entry_name) {
            return Err(format!("File {entry_name} in manifest does not exist"));
        }
    }
    let mut certificates: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut signatures: BTreeMap<String, BTreeMap<String, AttrMap>> = BTreeMap::new();
    let cert_keys: Vec<String> = meta
        .keys()
        .filter(|name| {
            name.ends_with(".DSA") || name.ends_with(".RSA") || name.ends_with(".EC")
        })
        .cloned()
        .collect();
    let mut signer_count = 0usize;
    'cert_loop: for cert_file in cert_keys {
        signer_count += 1;
        if signer_count > MAX_V1_SIGNERS {
            return Err(format!(
                "APK Signature Scheme v1 only supports a maximum of {MAX_V1_SIGNERS} signers"
            ));
        }
        let Some(dot) = cert_file.rfind('.') else {
            continue;
        };
        let signature_file = format!("{}.SF", &cert_file[..dot]);
        let Some(sf_bytes) = meta.get(&signature_file) else {
            continue;
        };
        let Some(signature_block) = meta.get(&cert_file) else {
            continue;
        };
        let leaf_cert = verify_pkcs7(signature_block, sf_bytes)
            .map_err(|e| format!("APK failed verification of {signature_file}: {e}"))?;
        certificates.insert(signature_file.clone(), leaf_cert);
        let Ok(sf) = parse_manifest(sf_bytes, false) else {
            continue;
        };
        if let Some(ids) = sf.main.get("x-android-apk-signed") {
            let mut stripped_v2 = false;
            let mut stripped_v3 = false;
            for token in ids.split(',') {
                let token = token.trim();
                if token.is_empty() {
                    continue;
                }
                if let Ok(id) = token.parse::<i32>() {
                    if id == 2 {
                        stripped_v2 = true;
                        break;
                    }
                    if id == 3 {
                        stripped_v3 = true;
                        break;
                    }
                }
            }
            if stripped_v2 {
                return Err(format!(
                    "{signature_file} indicates APK is signed using APK Signature Scheme v2, but no such signature was found. Signature stripped?"
                ));
            }
            if stripped_v3 {
                return Err(format!(
                    "{signature_file} indicates APK is signed using APK Signature Scheme v3, but no such signature was found. Signature stripped?"
                ));
            }
        }
        if !sf.main.contains_key("signature-version") {
            continue;
        }
        let created_by_signtool = sf
            .main
            .get("created-by")
            .is_some_and(|value| value.contains("signtool"));
        if manifest.main_end > 0 && !created_by_signtool {
            let ok = verify_digest_attr(
                &sf.main,
                "-Digest-Manifest-Main-Attributes",
                &manifest_bytes,
                0,
                manifest.main_end,
                false,
                true,
            )?;
            if !ok {
                return Err(format!("APK failed verification of {signature_file}"));
            }
        }
        let digest_suffix = if created_by_signtool {
            "-Digest"
        } else {
            "-Digest-Manifest"
        };
        let whole_manifest_ok = verify_digest_attr(
            &sf.main,
            digest_suffix,
            &manifest_bytes,
            0,
            manifest_bytes.len(),
            false,
            false,
        )?;
        if !whole_manifest_ok {
            for (entry_name, entry_attrs) in &sf.entries {
                let Some((start, end)) = manifest.chunks.get(entry_name) else {
                    continue 'cert_loop;
                };
                let ok = verify_digest_attr(
                    entry_attrs,
                    "-Digest",
                    &manifest_bytes,
                    *start,
                    *end,
                    created_by_signtool,
                    false,
                )?;
                if !ok {
                    return Err(format!(
                        "{signature_file} has invalid digest for {entry_name}"
                    ));
                }
            }
        }
        signatures.insert(signature_file, sf.entries);
    }
    let manifest_index = names
        .iter()
        .position(|name| name == "AndroidManifest.xml")
        .ok_or_else(|| "APK has no AndroidManifest.xml".to_string())?;
    let manifest_entry = read_zip_entry(&mut archive, manifest_index)?;
    let Some(last_certs) = verify_v1_entry(
        "AndroidManifest.xml",
        &manifest_entry,
        &manifest,
        &signatures,
        &certificates,
    )?
    else {
        return Err("APK has no certificates at entry AndroidManifest.xml".to_string());
    };
    for index in 0..entry_count {
        let name = &names[index];
        if dirs[index] || name.starts_with("META-INF/") || name == "AndroidManifest.xml" {
            continue;
        }
        let data = read_zip_entry(&mut archive, index)?;
        let Some(entry_certs) = verify_v1_entry(name, &data, &manifest, &signatures, &certificates)?
        else {
            return Err(format!("APK has no certificates at entry {name}"));
        };
        if entry_certs != last_certs {
            return Err(format!(
                "APK has mismatched certificates at entry {name}"
            ));
        }
    }
    Ok(VerifiedApk {
        scheme: SignatureScheme::V1,
        signers: last_certs,
    })
}
