use super::*;
use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
};
use zeroize::Zeroizing;

struct Material {
    master: hmac::Key,
    id: String,
}

pub struct Keys {
    file: PathBuf,
    key: OnceLock<Material>,
}

fn key_error() -> Error {
    unavailable("验证器密钥不可用，请由运营人员核对本账本对应的密钥文件")
}

fn read_key(path: &Path) -> std::io::Result<Zeroizing<[u8; 32]>> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
    }
    let mut file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() != 32 {
        return Err(ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    let mut key = Zeroizing::new([0u8; 32]);
    file.read_exact(key.as_mut())?;
    Ok(key)
}

fn material(path: &Path, may_create: bool) -> Result<Material> {
    let key = match read_key(path) {
        Ok(key) => key,
        Err(err) if err.kind() == ErrorKind::NotFound && may_create => {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| key_error())?;
            let mut fresh = Zeroizing::new([0u8; 32]);
            OsRng.fill_bytes(fresh.as_mut());
            tmp.write_all(fresh.as_ref())
                .and_then(|()| tmp.as_file().sync_all())
                .map_err(|_| key_error())?;
            match tmp.persist_noclobber(path) {
                Ok(_) => {
                    #[cfg(unix)]
                    File::open(parent)
                        .and_then(|dir| dir.sync_all())
                        .map_err(|_| key_error())?;
                }
                Err(e) if e.error.kind() == ErrorKind::AlreadyExists => {}
                Err(_) => return Err(key_error()),
            }
            read_key(path).map_err(|_| key_error())?
        }
        Err(_) => return Err(key_error()),
    };
    Ok(Material {
        master: hmac::Key::new(hmac::HMAC_SHA256, key.as_ref()),
        id: digest(key.as_ref()),
    })
}

impl Keys {
    pub fn for_ledger(path: &Path) -> Self {
        let mut default = path.as_os_str().to_owned();
        default.push(".authenticator.key");
        let file = std::env::var_os("EXCHANGE_AUTHENTICATOR_KEY_FILE")
            .filter(|p| !p.is_empty())
            .unwrap_or(default);
        Self {
            file: file.into(),
            key: OnceLock::new(),
        }
    }
    pub(in crate::auth) async fn get(
        &self,
        c: &mut SqliteConnection,
        initial: bool,
    ) -> Result<&hmac::Key> {
        let known: Option<String> =
            sqlx::query_scalar("SELECT key_id FROM authenticator_authority WHERE singleton=1")
                .fetch_optional(&mut *c)
                .await?;
        if self.key.get().is_none() {
            let k = material(&self.file, initial && known.is_none())?;
            if known.as_ref().is_some_and(|id| *id != k.id) {
                return Err(key_error());
            }
            let _ = self.key.set(k);
        }
        let k = self.key.get().ok_or_else(key_error)?;
        match known {
            Some(id) if id == k.id => {}
            None if initial => {
                sqlx::query("INSERT INTO authenticator_authority(singleton,key_id) VALUES(1,?)")
                    .bind(&k.id)
                    .execute(c)
                    .await?;
            }
            _ => return Err(key_error()),
        }
        Ok(&k.master)
    }
}

pub(super) fn derive(
    key: &hmac::Key,
    domain: &str,
    owner: &str,
    enrollment: &str,
) -> Zeroizing<[u8; 20]> {
    let tag = hmac::sign(
        key,
        format!("exchange-authenticator-v1/{domain}/{owner}/{enrollment}").as_bytes(),
    );
    let mut result = Zeroizing::new([0; 20]);
    result.copy_from_slice(&tag.as_ref()[..20]);
    result
}

fn digits(key: &[u8], counter: u64) -> [u8; 6] {
    let mac = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key),
        &counter.to_be_bytes(),
    );
    let data = mac.as_ref();
    let offset = (data[19] & 15) as usize;
    let mut n = (u32::from_be_bytes(data[offset..offset + 4].try_into().unwrap()) & 0x7fff_ffff)
        % 1_000_000;
    let mut out = [b'0'; 6];
    for v in out.iter_mut().rev() {
        *v += (n % 10) as u8;
        n /= 10;
    }
    out
}

pub(super) fn valid_step(secret: &[u8], code: &str, time: i64, after: i64) -> Option<i64> {
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let current = time.div_euclid(30);
    let mut matched = None;
    for step in [current - 1, current, current + 1] {
        if step >= 0
            && bool::from(digits(secret, step as u64).ct_eq(code.as_bytes()))
            && step > after
        {
            matched = Some(step);
        }
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rfc6238_sha1_vectors_and_replay_window() {
        let key = b"12345678901234567890";
        for (time, code) in [
            (59, "287082"),
            (1111111109, "081804"),
            (1111111111, "050471"),
            (1234567890, "005924"),
            (2000000000, "279037"),
            (20000000000, "353130"),
        ] {
            assert_eq!(valid_step(key, code, time, -1), Some(time / 30));
            assert_eq!(valid_step(key, code, time, time / 30), None);
            assert_eq!(valid_step(key, code, time + 60, -1), None);
        }
    }
}
