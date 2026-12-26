use super::{Policy, record};
use crate::core::{Result, bad, digest, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rustls_pki_types::{CertificateDer, UnixTime};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use x509_parser::prelude::*;

const ROOTS: [&[u8]; 2] = [
    include_bytes!("roots/google-rsa.der"),
    include_bytes!("roots/google-ec.der"),
];
const EXTENSION: &str = "1.3.6.1.4.1.11129.2.1.17";
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct Evidence {
    pub public_key: String,
    pub level: String,
    pub package: String,
    pub signatures: Vec<String>,
    pub patch: Option<u32>,
    pub root: String,
    pub serials: Vec<String>,
    pub until: i64,
    pub debug: bool,
}
pub(super) fn known_root(root: &str) -> bool {
    ROOTS.iter().any(|v| digest(v) == root)
}
fn parsed(bytes: &[u8]) -> Result<X509Certificate<'_>> {
    let (rest, c) = parse_x509_certificate(bytes).map_err(|_| bad("无法读取 Android 证明证书"))?;
    ensure(rest.is_empty(), "证明证书含额外数据")?;
    Ok(c)
}
fn record_ext<'a>(cert: &X509Certificate<'a>) -> Result<Option<&'a [u8]>> {
    let mut records = cert
        .extensions()
        .iter()
        .filter(|e| e.oid.to_id_string() == EXTENSION);
    let result = records.next().map(|v| v.value);
    ensure(records.next().is_none(), "证书含重复的密钥证明")?;
    Ok(result)
}
fn serial(cert: &X509Certificate<'_>) -> String {
    let raw = hex::encode(cert.raw_serial());
    let number = raw.trim_start_matches('0');
    if number.is_empty() {
        "0".into()
    } else {
        number.into()
    }
}
pub(super) fn verify(
    policy: &Policy,
    nonce: &[u8],
    public_key: &str,
    chain: &[String],
    at: i64,
) -> Result<Evidence> {
    ensure(
        (1..=8).contains(&chain.len()) && nonce.len() == 32 && at > 0,
        "证明证书链长度无效",
    )?;
    let key = super::super::device_proof::public_key(public_key)?;
    let certificates = chain
        .iter()
        .map(|s| {
            ensure(!s.is_empty() && s.len() <= 8192, "证明证书超出限制")?;
            STANDARD
                .decode(s)
                .map(CertificateDer::from)
                .map_err(|_| bad("证书编码无效"))
        })
        .collect::<Result<Vec<_>>>()?;
    let roots = ROOTS.map(CertificateDer::from);
    let anchors = roots
        .iter()
        .map(|d| webpki::anchor_from_trusted_cert(d).map_err(|_| bad("Android 证明信任根无效")))
        .collect::<Result<Vec<_>>>()?;
    let end =
        webpki::EndEntityCert::try_from(&certificates[0]).map_err(|_| bad("硬件签名证书无效"))?;
    let mut inter = &certificates[1..];
    if inter.last().is_some_and(|v| roots.contains(v)) {
        inter = &inter[..inter.len() - 1];
    }
    let path = end
        .verify_for_usage(
            webpki::ALL_VERIFICATION_ALGS,
            &anchors,
            inter,
            UnixTime::since_unix_epoch(Duration::from_secs(at as u64)),
            webpki::KeyUsage::client_auth(),
            None,
            None,
        )
        .map_err(|_| bad("证书链未通过 Google Android 信任根、用途或有效期校验"))?;
    let anchor = anchors
        .iter()
        .position(|a| std::ptr::eq(a, path.anchor()))
        .ok_or_else(|| bad("证明信任根不匹配"))?;
    let root = parsed(&roots[anchor])?;
    let leaf = parsed(&certificates[0])?;
    ensure(
        leaf.public_key().raw == key
            && leaf
                .key_usage()
                .map_err(|_| bad("证书签名用途无效"))?
                .is_none_or(|k| k.value.digital_signature()),
        "证书与本次签名密钥不符",
    )?;
    let mut until = leaf
        .validity()
        .not_after
        .timestamp()
        .min(root.validity().not_after.timestamp());
    let mut serials = vec![serial(&root), serial(&leaf)];
    // Only the first attestation extension from the pinned root can vouch for a key.
    ensure(record_ext(&root)?.is_none(), "证明不属于当前密钥")?;
    for intermediate in path.intermediate_certificates() {
        let der = intermediate.der();
        let ca = parsed(&der)?;
        ensure(
            record_ext(&ca)?.is_none(),
            "上级证书已有密钥证明，无法认证当前签名密钥",
        )?;
        until = until.min(ca.validity().not_after.timestamp());
        serials.push(serial(&ca));
    }
    ensure(
        serials.len() == inter.len() + 2 && at <= until,
        "证明证书链不完整或已过期",
    )?;
    let record = record::read(
        record_ext(&leaf)?.ok_or_else(|| bad("证书缺少 Android 密钥证明"))?,
        nonce,
    )?;
    ensure(
        policy.accepts(&record.package, &record.signatures),
        "证明中的应用包名或签名与平台配置不符",
    )?;
    Ok(Evidence {
        public_key: public_key.into(),
        level: record.level.into(),
        package: record.package,
        signatures: record.signatures,
        patch: record.patch,
        root: digest(ROOTS[anchor]),
        serials,
        until,
        debug: policy.debug,
    })
}
