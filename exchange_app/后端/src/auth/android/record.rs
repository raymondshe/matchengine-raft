use crate::core::{Result, bad, ensure};
use std::collections::BTreeMap;
use x509_parser::asn1_rs::{Any, Class, FromDer};

const MALFORMED: &str = "Android 密钥证明的数据结构无效";
fn parts(mut bytes: &[u8]) -> Result<Vec<Any<'_>>> {
    let mut items = Vec::new();
    while !bytes.is_empty() {
        ensure(items.len() < 96, MALFORMED)?;
        let (rest, item) = Any::from_der(bytes).map_err(|_| bad(MALFORMED))?;
        items.push(item);
        bytes = rest;
    }
    Ok(items)
}
fn data<'a>(v: &Any<'a>, tag: u32) -> Result<&'a [u8]> {
    ensure(
        v.class() == Class::Universal
            && v.tag().0 == tag
            && v.header.constructed() == matches!(tag, 16 | 17),
        MALFORMED,
    )?;
    Ok(v.data)
}
fn single(raw: &[u8]) -> Result<Any<'_>> {
    let (rest, v) = Any::from_der(raw).map_err(|_| bad(MALFORMED))?;
    ensure(rest.is_empty(), MALFORMED)?;
    Ok(v)
}
fn number(v: &Any<'_>, tag: u32) -> Result<u32> {
    let bytes = data(v, tag)?;
    ensure(
        !bytes.is_empty()
            && bytes.len() <= 5
            && bytes[0] < 128
            && (bytes.len() == 1 || bytes[0] != 0 || bytes[1] >= 128),
        MALFORMED,
    )?;
    bytes.iter().try_fold(0u32, |n, &b| {
        n.checked_mul(256)
            .and_then(|n| n.checked_add(b.into()))
            .ok_or_else(|| bad(MALFORMED))
    })
}
fn authorizations<'a>(v: &Any<'a>) -> Result<BTreeMap<u32, Any<'a>>> {
    let mut fields = BTreeMap::new();
    for tagged in parts(data(v, 16)?)? {
        ensure(
            tagged.class() == Class::ContextSpecific && tagged.header.constructed(),
            MALFORMED,
        )?;
        ensure(
            fields
                .insert(tagged.tag().0, single(tagged.data)?)
                .is_none(),
            MALFORMED,
        )?;
    }
    Ok(fields)
}
fn required<'a, 'b>(fields: &'b BTreeMap<u32, Any<'a>>, tag: u32) -> Result<&'b Any<'a>> {
    fields
        .get(&tag)
        .ok_or_else(|| bad("硬件证明缺少必需的密钥授权"))
}
fn allowed(fields: &BTreeMap<u32, Any<'_>>, tag: u32) -> Result<Vec<u32>> {
    parts(data(required(fields, tag)?, 17)?)?
        .iter()
        .map(|v| number(v, 2))
        .collect()
}

pub(super) struct Record {
    pub level: &'static str,
    pub package: String,
    pub signatures: Vec<String>,
    pub patch: Option<u32>,
}
pub(super) fn read(extension: &[u8], nonce: &[u8]) -> Result<Record> {
    let items = parts(data(&single(extension)?, 16)?)?;
    ensure(
        items.len() == 8 && number(&items[0], 2)? >= 2 && number(&items[2], 2)? >= 3,
        MALFORMED,
    )?;
    let attestation = number(&items[1], 10)?;
    let keymaster = number(&items[3], 10)?;
    ensure(
        matches!(attestation, 1 | 2) && matches!(keymaster, 1 | 2),
        "此密钥未获得硬件安全级别证明",
    )?;
    ensure(data(&items[4], 4)? == nonce, "硬件证明与本次挑战不符")?;
    data(&items[5], 4)?;
    let software = authorizations(&items[6])?;
    let hardware = authorizations(&items[7])?;
    let purposes = allowed(&hardware, 1)?;
    ensure(
        purposes.contains(&2)
            && purposes.iter().all(|p| matches!(p, 2 | 3))
            && allowed(&hardware, 5)? == [4]
            && number(required(&hardware, 2)?, 2)? == 3
            && number(required(&hardware, 3)?, 2)? == 256
            && number(required(&hardware, 10)?, 2)? == 1
            && number(required(&hardware, 702)?, 2)? == 0
            && !software.contains_key(&600)
            && !hardware.contains_key(&600),
        "硬件密钥用途、算法或生成来源不符",
    )?;
    let boot = parts(data(required(&hardware, 704)?, 16)?)?;
    ensure(
        (3..=4).contains(&boot.len())
            && !data(&boot[0], 4)?.is_empty()
            && data(&boot[1], 1)? == [0xff]
            && number(&boot[2], 10)? == 0,
        "设备须启用已锁定的验证启动",
    )?;
    if boot.len() == 4 {
        data(&boot[3], 4)?;
    }
    let app = match (software.get(&709), hardware.get(&709)) {
        (Some(v), None) | (None, Some(v)) => v,
        _ => return Err(bad("硬件证明缺少唯一的应用身份")),
    };
    let identity = parts(data(&single(data(app, 4)?)?, 16)?)?;
    ensure(identity.len() == 2, MALFORMED)?;
    let packages = parts(data(&identity[0], 17)?)?;
    ensure(packages.len() == 1, "证明中的应用身份与本平台不符")?;
    let package = parts(data(&packages[0], 16)?)?;
    ensure(package.len() == 2, MALFORMED)?;
    let name = std::str::from_utf8(data(&package[0], 4)?)
        .map_err(|_| bad(MALFORMED))?
        .to_owned();
    data(&package[1], 2)?;
    let signatures = parts(data(&identity[1], 17)?)?
        .iter()
        .map(|v| {
            let x = data(v, 4)?;
            ensure(x.len() == 32, MALFORMED)?;
            Ok(hex::encode(x))
        })
        .collect::<Result<Vec<_>>>()?;
    ensure(!signatures.is_empty() && signatures.len() <= 8, MALFORMED)?;
    Ok(Record {
        level: if keymaster == 2 { "StrongBox" } else { "TEE" },
        package: name,
        signatures,
        patch: hardware.get(&706).map(|v| number(v, 2)).transpose()?,
    })
}

#[cfg(test)]
mod tests {
    use super::read;

    fn tlv(tag: &[u8], value: &[u8]) -> Vec<u8> {
        let mut result = tag.to_vec();
        if value.len() < 128 {
            result.push(value.len() as u8);
        } else {
            assert!(value.len() < 256);
            result.extend([0x81, value.len() as u8]);
        }
        result.extend(value);
        result
    }
    fn list(tag: u8, children: &[Vec<u8>]) -> Vec<u8> {
        tlv(&[tag], &children.concat())
    }
    fn field(tag: u16, value: &[u8]) -> Vec<u8> {
        match tag {
            0..31 => tlv(&[0xa0 | tag as u8], value),
            31..128 => tlv(&[0xbf, tag as u8], value),
            _ => tlv(&[0xbf, 0x80 | (tag >> 7) as u8, (tag & 127) as u8], value),
        }
    }
    fn sample(
        level: u8,
        locked: bool,
        boot: u8,
        purposes: &[u8],
        digest: u8,
        origin: u8,
        extra_package: bool,
    ) -> Vec<u8> {
        let int = |n| tlv(&[2], &[n]);
        let octets = |v: &[u8]| tlv(&[4], v);
        let set = |ns: &[u8]| list(0x31, &ns.iter().copied().map(int).collect::<Vec<_>>());
        let package = list(0x30, &[octets(b"test.wallet"), int(1)]);
        let packages = if extra_package {
            vec![package.clone(), package]
        } else {
            vec![package]
        };
        let identity = list(
            0x30,
            &[list(0x31, &packages), list(0x31, &[octets(&[0xac; 32])])],
        );
        let software = list(0x30, &[field(709, &octets(&identity))]);
        let boot_state = list(
            0x30,
            &[
                octets(&[1; 4]),
                tlv(&[1], &[if locked { 0xff } else { 0 }]),
                tlv(&[10], &[boot]),
                octets(&[2; 4]),
            ],
        );
        let hardware = list(
            0x30,
            &[
                field(1, &set(purposes)),
                field(2, &int(3)),
                field(3, &tlv(&[2], &[1, 0])),
                field(5, &set(&[digest])),
                field(10, &int(1)),
                field(702, &int(origin)),
                field(704, &boot_state),
            ],
        );
        list(
            0x30,
            &[
                int(100),
                tlv(&[10], &[level]),
                int(100),
                tlv(&[10], &[level]),
                octets(&[0x45; 32]),
                octets(&[]),
                software,
                hardware,
            ],
        )
    }

    #[test]
    fn reads_verified_boot_tee_and_strongbox_with_one_app_identity() {
        for (n, expected) in [(1, "TEE"), (2, "StrongBox")] {
            let der = sample(n, true, 0, &[2, 3], 4, 0, false);
            let record = read(&der, &[0x45; 32]).unwrap();
            assert_eq!(record.level, expected);
            assert_eq!(record.package, "test.wallet");
            assert_eq!(record.signatures, vec!["ac".repeat(32)]);
        }
    }

    #[test]
    fn requires_verified_boot_hardware_origin_signing_purpose_and_challenge() {
        for invalid in [
            sample(0, true, 0, &[2], 4, 0, false),
            sample(1, false, 0, &[2], 4, 0, false),
            sample(1, true, 2, &[2], 4, 0, false),
            sample(1, true, 0, &[1, 2], 4, 0, false),
            sample(1, true, 0, &[2], 2, 0, false),
            sample(1, true, 0, &[2], 4, 2, false),
            sample(1, true, 0, &[2], 4, 0, true),
        ] {
            assert!(read(&invalid, &[0x45; 32]).is_err());
        }
        let mut valid = sample(1, true, 0, &[2], 4, 0, false);
        assert!(read(&valid, &[0x46; 32]).is_err());
        assert!(read(&valid[..valid.len() - 1], &[0x45; 32]).is_err());
        valid.push(0);
        assert!(read(&valid, &[0x45; 32]).is_err());
    }
}
