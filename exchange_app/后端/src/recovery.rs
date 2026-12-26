mod handoff;
use crate::{core::*, ledger, trade::references::Feed};
use age::{secrecy::ExposeSecret, x25519};
use ring::signature::{self, Ed25519KeyPair, KeyPair};
use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufReader, Read, Seek, Write},
    path::Path,
    time::{Duration, Instant},
};
use tempfile::{Builder, TempDir};
use zeroize::Zeroizing;

const RECEIPT: &str = "receipt.json";
const ARCHIVE: &str = "ledger.age";
const DB: &str = "exchange.sqlite3";
const SIGN_CHECKPOINT: &[u8] = b"exchange/ledger/checkpoint/v1\0";
const SIGN_HANDOFF: &[u8] = b"exchange/ledger/handoff/v1\0";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Boundary {
    movement: i64,
    fill: i64,
    order: i64,
    audit: i64,
    commands: i64,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Checkpoint {
    version: u8,
    id: String,
    authority: String,
    recipient: String,
    environment: String,
    generation: i64,
    fence: Option<String>,
    captured_ms: i64,
    through: Boundary,
    database_bytes: u64,
    database_sha256: String,
    business_sha256: String,
    archive_bytes: u64,
    archive_sha256: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Signed<T> {
    data: T,
    signature: String,
}

fn io_error(_: std::io::Error) -> Error {
    bad("账本文件操作失败，请核对路径、权限和可用空间")
}
fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}
fn file_new(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).map_err(io_error)
}
fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(io_error)
}
fn scratch(folder: &Path) -> Result<TempDir> {
    let mut builder = Builder::new();
    builder.prefix(".ledger-staging-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(folder).map_err(io_error)
}
fn private_dirs(path: &Path) -> Result<()> {
    let mut dirs = fs::DirBuilder::new();
    dirs.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dirs.mode(0o700);
    }
    dirs.create(path).map_err(io_error)
}
fn publish(dir: TempDir, target: &Path) -> Result<()> {
    sync_dir(dir.path())?;
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, dir.path(), CWD, target, RenameFlags::NOREPLACE)
            .map_err(|_| bad("无法发布到新目录，目标可能已存在"))?;
        let _ = dir.keep();
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    {
        fs::create_dir(target).map_err(|_| bad("发布需要全新的目标目录"))?;
        // Publish the receipt last on platforms without exclusive directory rename.
        let mut files = fs::read_dir(dir.path())
            .map_err(io_error)?
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(io_error)?;
        files.sort_by_key(|f| f.file_name() == RECEIPT);
        for file in files {
            fs::rename(file.path(), target.join(file.file_name())).map_err(io_error)?;
        }
        sync_dir(target)?;
    }
    sync_dir(parent(target))
}
fn new_target(path: &Path) -> Result<()> {
    ensure(
        path.file_name().is_some()
            && fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "请指定尚未存在的目标目录",
    )?;
    ensure(parent(path).is_dir(), "目标的上级目录不存在")
}
fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut file = file_new(path)?;
    serde_json::to_writer(&mut file, value).map_err(|_| bad("无法保存恢复凭证"))?;
    file.write_all(b"\n")
        .and_then(|_| file.sync_all())
        .map_err(io_error)
}
fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(io_error)?
        .take(32769)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    ensure(bytes.len() <= 32768, "恢复凭证过长")?;
    serde_json::from_slice(&bytes).map_err(|_| bad("恢复凭证格式无效"))
}
fn signing_key(db: &Connection) -> Result<Ed25519KeyPair> {
    let seed = Zeroizing::new(db.query_row(
        "SELECT seed FROM ledger_authority WHERE singleton=1",
        [],
        |r| r.get::<_, Vec<u8>>(0),
    )?);
    Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|_| bad("账本签名身份异常"))
}
fn authority(db: &Connection) -> Result<String> {
    Ok(hex::encode(signing_key(db)?.public_key().as_ref()))
}
fn signing_input<T: Serialize>(domain: &[u8], value: &T) -> Result<Vec<u8>> {
    let mut bytes = domain.to_vec();
    serde_json::to_writer(&mut bytes, value).map_err(|_| bad("恢复凭证编码失败"))?;
    Ok(bytes)
}
fn sign<T: Serialize>(db: &Connection, domain: &[u8], data: T) -> Result<Signed<T>> {
    let sig = signing_key(db)?.sign(&signing_input(domain, &data)?);
    Ok(Signed {
        data,
        signature: hex::encode(sig.as_ref()),
    })
}
fn verify<T: Serialize>(pin: &str, domain: &[u8], signed: &Signed<T>) -> Result<()> {
    let key = hex::decode(pin).map_err(|_| bad("账本签名公钥格式无效"))?;
    let sig = hex::decode(&signed.signature).map_err(|_| bad("恢复凭证签名格式无效"))?;
    signature::UnparsedPublicKey::new(&signature::ED25519, key)
        .verify(&signing_input(domain, &signed.data)?, &sig)
        .map_err(|_| bad("恢复凭证与受信账本签名不符"))
}
fn boundary(db: &Connection) -> Result<Boundary> {
    Ok(db.query_row("SELECT (SELECT COALESCE(MAX(seq),0) FROM movements),(SELECT COALESCE(MAX(seq),0) FROM fills),
        (SELECT COALESCE(MAX(seq),0) FROM orders),(SELECT COALESCE(MAX(seq),0) FROM audit),(SELECT COUNT(*) FROM commands)",[],
        |r|Ok(Boundary{movement:r.get(0)?,fill:r.get(1)?,order:r.get(2)?,audit:r.get(3)?,commands:r.get(4)?}))?)
}
// Authenticate each decrypted chunk before writing it to the private recovery directory.
fn restore_bytes(reader: impl Read, mut destination: impl Write, limit: u64) -> Result<u64> {
    let mut stream = reader.take(limit);
    let mut buffer = [0u8; 65536];
    let mut written = 0u64;
    loop {
        let n = match stream.read(&mut buffer) {
            Ok(0) => return Ok(written),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(bad("加密备份未通过完整性校验")),
        };
        destination.write_all(&buffer[..n]).map_err(io_error)?;
        written += n as u64;
    }
}
fn hash(file: &mut File) -> Result<(u64, String)> {
    file.rewind().map_err(io_error)?;
    let mut bytes = [0u8; 65536];
    let mut sha = Sha256::new();
    let mut size = 0_u64;
    loop {
        let n = file.read(&mut bytes).map_err(io_error)?;
        if n == 0 {
            break;
        }
        sha.update(&bytes[..n]);
        size += n as u64;
    }
    file.rewind().map_err(io_error)?;
    Ok((size, hex::encode(sha.finalize())))
}
const DOMAIN_CHECKS: &[&str] = &[
    "audit-c2c",
    "audit-convert",
    "audit-withdrawals",
    "audit-funding",
    "audit-insurance",
    "audit-trade-fees",
    "audit-spot-settlements",
    "audit-quote-market",
    "audit-perp-closes",
    "audit-exit-coverage",
    "audit-entry-exits",
    "audit-perp-conditions",
    "audit-order-limits",
    "audit-device-activity",
    "audit-close-all",
    "audit-cancel-orders",
    "audit-order-deadlines",
    "audit-self-trades",
    "audit-spot-reductions",
    "audit-margin-conditions",
    "audit-isolated-margin",
    "audit-margin-topups",
    "audit-margin-calls",
    "audit-price-matches",
    "audit-spot-pegs",
    "audit-condition-pegs",
    "audit-spot-trailing",
    "audit-account-protection",
    "audit-support",
];

fn check_database(db: &Connection, path: &Path) -> Result<Value> {
    let valid: String = db.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))?;
    ensure(valid == "ok", "SQLite 页面完整性检查失败")?;
    let broken: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
        [],
        |r| r.get(0),
    )?;
    ensure(!broken, "数据库外键存在差异")?;
    let report = ledger::inspect(db)?;
    ensure(
        report["mismatches"] == 0,
        "资金总账未通过校验，运行 audit-wallets 可查看差异",
    )?;
    let executable = std::env::current_exe().map_err(io_error)?;
    for check in DOMAIN_CHECKS {
        let status = std::process::Command::new(&executable)
            .arg(check)
            .env("EXCHANGE_DB", path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(io_error)?;
        ensure(status.success(), &format!("恢复点业务对账未通过 {check}"))?;
    }
    Ok(report)
}
fn open_existing(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(8))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL")?;
    Ok(db)
}
fn copy_live(source: &Path, target: &Path) -> Result<i64> {
    let mut source = ledger::read_only(source)?;
    let tx = source.transaction()?;
    // This first page read pins the WAL snapshot before other customers commit.
    let state: String = tx.query_row(
        "SELECT state FROM ledger_authority WHERE singleton=1",
        [],
        |r| r.get(0),
    )?;
    let captured = now_ms();
    ensure(
        state == "active" || state == "fenced",
        "恢复核对副本不能作为备份主库",
    )?;
    file_new(target)?;
    let mut dest = open_existing(target)?;
    {
        let job = Backup::new(&tx, &mut dest)?;
        let mut progress = Instant::now();
        loop {
            match job.step(256)? {
                StepResult::Done => break,
                StepResult::More => {
                    progress = Instant::now();
                    std::thread::yield_now();
                }
                StepResult::Busy | StepResult::Locked
                    if progress.elapsed() < Duration::from_secs(10) =>
                {
                    std::thread::sleep(Duration::from_millis(10))
                }
                _ => return Err(unavailable("SQLite 快照长时间未取得进展")),
            }
        }
    }
    tx.commit()?;
    // A portable archive consists of one closed SQLite database without pending sidecars.
    dest.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get::<_, String>(0))?;
    drop(dest);
    File::open(target)
        .and_then(|f| f.sync_all())
        .map_err(io_error)?;
    Ok(captured)
}

fn public_key(text: &str) -> Result<x25519::Recipient> {
    text.parse()
        .map_err(|_| bad("恢复收件公钥无效，需要 age 的 X25519 公钥"))
}
fn identity(path: &Path) -> Result<x25519::Identity> {
    let file = File::open(path).map_err(io_error)?;
    let meta = file.metadata().map_err(io_error)?;
    ensure(meta.is_file() && meta.len() <= 8192, "恢复私钥文件无效")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure(
            meta.permissions().mode() & 0o077 == 0,
            "请仅允许文件所有者读取恢复私钥",
        )?;
    }
    let mut body = Zeroizing::new(String::new());
    file.take(8193)
        .read_to_string(&mut body)
        .map_err(io_error)?;
    let mut keys = body
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'));
    let secret = keys
        .next()
        .ok_or_else(|| bad("恢复私钥为空"))?
        .parse()
        .map_err(|_| bad("恢复私钥格式无效"))?;
    ensure(keys.next().is_none(), "请选择唯一的恢复私钥")?;
    Ok(secret)
}
fn keygen(path: &Path) -> Result<Value> {
    let key = x25519::Identity::generate();
    let mut out = tempfile::NamedTempFile::new_in(parent(path)).map_err(io_error)?;
    writeln!(out, "{}", key.to_string().expose_secret())
        .and_then(|_| out.as_file().sync_all())
        .map_err(io_error)?;
    out.persist_noclobber(path)
        .map_err(|_| bad("恢复私钥目标已存在或无法写入"))?;
    sync_dir(parent(path))?;
    Ok(json!({"recipient":key.to_public().to_string()}))
}

fn backup(
    source: &Path,
    recipient: &x25519::Recipient,
    dest: &Path,
    pin: Option<&str>,
) -> Result<Value> {
    new_target(dest)?;
    let spool = std::env::var_os("EXCHANGE_BACKUP_WORKDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let work = scratch(&spool)?;
    let database = work.path().join(DB);
    let captured = copy_live(source, &database)?;
    let db = ledger::read_only(&database)?;
    let source_key = authority(&db)?;
    ensure(
        pin.is_none_or(|p| p == source_key),
        "备份来源已更换账本身份",
    )?;
    let audit = check_database(&db, &database)?;
    let (generation, fence): (i64, Option<String>) = db.query_row(
        "SELECT generation,fence FROM ledger_authority WHERE singleton=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    handoff::verify_guards(&db, fence.is_some())?;
    let through = boundary(&db)?;
    let stage = scratch(parent(dest))?;
    let mut plain = File::open(&database).map_err(io_error)?;
    let (database_bytes, database_sha256) = hash(&mut plain)?;
    let mut cipher = file_new(&stage.path().join(ARCHIVE))?;
    let encrypt =
        age::Encryptor::with_recipients(std::iter::once(recipient as &dyn age::Recipient))
            .map_err(|_| bad("无法建立备份加密"))?;
    let mut stream = encrypt.wrap_output(&mut cipher).map_err(io_error)?;
    std::io::copy(&mut plain, &mut stream).map_err(io_error)?;
    stream.finish().map_err(io_error)?;
    cipher.sync_all().map_err(io_error)?;
    let (archive_bytes, archive_sha256) = hash(&mut cipher)?;
    let manifest = Checkpoint {
        version: 1,
        id: id(),
        authority: source_key,
        recipient: recipient.to_string(),
        environment: ledger::environment(&db)?.into(),
        generation,
        fence,
        captured_ms: captured,
        through,
        database_bytes,
        database_sha256,
        business_sha256: handoff::business_hash(&db)?,
        archive_bytes,
        archive_sha256,
    };
    let signed = sign(&db, SIGN_CHECKPOINT, manifest)?;
    write_json(&stage.path().join(RECEIPT), &signed)?;
    publish(stage, dest)?;
    Ok(
        json!({"path":dest,"checkpoint":signed.data,"wallets":audit["wallets"],"mismatches":audit["mismatches"]}),
    )
}

fn load_receipt(path: &Path, pin: &str) -> Result<Signed<Checkpoint>> {
    let receipt: Signed<Checkpoint> = read_json(path)?;
    verify(pin, SIGN_CHECKPOINT, &receipt)?;
    ensure(
        receipt.data.version == 1
            && receipt.data.authority == pin
            && uuid::Uuid::parse_str(&receipt.data.id).is_ok(),
        "恢复点不属于所选账本",
    )?;
    Ok(receipt)
}
fn restore(bundle: &Path, pin: &str, key_path: &Path, target: &Path) -> Result<Value> {
    new_target(target)?;
    let signed = load_receipt(&bundle.join(RECEIPT), pin)?;
    let m = &signed.data;
    let key = identity(key_path)?;
    ensure(
        key.to_public().to_string() == m.recipient,
        "恢复私钥与本备份收件人不匹配",
    )?;
    let mut cipher = File::open(bundle.join(ARCHIVE)).map_err(io_error)?;
    ensure(
        hash(&mut cipher)? == (m.archive_bytes, m.archive_sha256.clone()),
        "加密备份摘要与签名回执不符",
    )?;
    let stage = scratch(parent(target))?;
    let path = stage.path().join(DB);
    let mut plain = file_new(&path)?;
    let decrypt = age::Decryptor::new_buffered(BufReader::new(cipher))
        .map_err(|_| bad("备份加密格式无效"))?;
    ensure(!decrypt.is_scrypt(), "备份未使用收件公钥加密")?;
    let mut stream = decrypt
        .decrypt(std::iter::once(&key as &dyn age::Identity))
        .map_err(|_| bad("备份解密失败"))?;
    let size = restore_bytes(&mut stream, &mut plain, m.database_bytes.saturating_add(1))?;
    ensure(
        size == m.database_bytes && hash(&mut plain)?.1 == m.database_sha256,
        "解密后的账本与原签名摘要不符",
    )?;
    plain.sync_all().map_err(io_error)?;
    drop(plain);
    let mut db = open_existing(&path)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let (generation, fence, state): (i64, Option<String>, String) = tx.query_row(
        "SELECT generation,fence,state FROM ledger_authority WHERE singleton=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure(
        authority(&tx)? == pin
            && ledger::environment(&tx)? == m.environment
            && generation == m.generation
            && fence == m.fence
            && ((state == "active" && fence.is_none()) || (state == "fenced" && fence.is_some()))
            && boundary(&tx)? == m.through
            && handoff::business_hash(&tx)? == m.business_sha256,
        "恢复账本身份、资金边界或业务环境不一致",
    )?;
    let audit = check_database(&tx, &path)?;
    handoff::verify_guards(&tx, fence.is_some())?;
    if fence.is_none() {
        handoff::install_guards(&tx)?;
    }
    let target_id = id();
    tx.execute("UPDATE ledger_authority SET state='review',target=?,checkpoint=?,grant_target=NULL WHERE singleton=1",(&target_id,&m.id))?;
    tx.commit()?;
    drop(db);
    File::open(&path)
        .and_then(|f| f.sync_all())
        .map_err(io_error)?;
    write_json(&stage.path().join(RECEIPT), &signed)?;
    publish(stage, target)?;
    Ok(
        json!({"state":"review","target":target_id,"checkpoint":m.id,"environment":m.environment,"through":m.through,
        "wallets":audit["wallets"],"mismatches":audit["mismatches"],"database":target.join(DB)}),
    )
}

pub(crate) fn writer_access(path: &Path) -> Result<File> {
    private_dirs(parent(path))?;
    gate(path, false)
}
// All supported older writers already hold this shared lock. The first release
// server takes it exclusively until its ledger marker is committed. Thereafter
// release workers and maintenance commands can use the ordinary shared lock.
pub(crate) async fn service_access(path: &Path, command: &str) -> Result<(File, bool)> {
    if command != "serve" && !command.starts_with("serve-") {
        return Ok((writer_access(path)?, false));
    }
    private_dirs(parent(path))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(shared) = try_gate(path, false)? {
            if path.exists() {
                let marker: i64 =
                    ledger::read_only(path)?
                        .query_row("PRAGMA application_id", [], |r| r.get(0))?;
                let promotes_lan = command == "serve" && ledger::original_marker(marker) == 0;
                // First selection of a permanent pricing source must not race a
                // running poller that made a different choice for this ledger.
                let select_dual =
                    std::env::var("EXCHANGE_PERP_REFERENCE").as_deref() == Ok("dual-v1");
                let select_bitget =
                    std::env::var("EXCHANGE_SANDBOX_PERP_PROVIDER").as_deref() == Ok("bitget");
                let pricing_change = if select_dual || select_bitget {
                    let table = if select_dual {
                        "dual_policy"
                    } else {
                        "sandbox_bitget_quotes"
                    };
                    !ledger::read_only(path)?.query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                        [table],
                        |r| r.get::<_, bool>(0),
                    )?
                } else {
                    false
                };
                if marker & ledger::CURRENT_FORMAT == ledger::CURRENT_FORMAT
                    && !promotes_lan
                    && !pricing_change
                {
                    return Ok((shared, false));
                }
            }
            drop(shared);
            if let Some(exclusive) = try_gate(path, true)? {
                return Ok((exclusive, true));
            }
        }
        ensure(
            Instant::now() < deadline,
            "升级账本格式或首次绑定合约行情需要独占账本，请先停止使用该账本的旧写服务",
        )?;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
// A second service could have taken the exclusive gate during the unlock
// below, installing its first source without changing the file or its marker.
fn verify_price_source(db: &Connection, expected: Feed) -> Result<()> {
    let binding: (bool, bool) = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='dual_policy'),
                EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='sandbox_bitget_quotes')",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure(
        matches!(
            (expected, binding),
            (Feed::Perp, (false, false))
                | (Feed::Dual, (true, false))
                | (Feed::Bitget, (false, true))
        ),
        "启动期间合约行情来源已变更，请核对账本后重启服务",
    )
}
pub(crate) fn share_promoted_writer(
    file: &File,
    path: &Path,
    expected: i64,
    pricing: Feed,
) -> Result<()> {
    let identity = file_identity(path).map_err(io_error)?;
    // Converting an already-held lock is platform dependent. Recheck the file
    // and recovery fence under the final shared lock before serving requests.
    file.unlock().map_err(io_error)?;
    file.lock_shared().map_err(io_error)?;
    let db = ledger::read_only(path)?;
    let active: bool = db.query_row(
        "SELECT state='active' FROM ledger_authority WHERE singleton=1",
        [],
        |r| r.get(0),
    )?;
    let marker: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    ensure(
        identity == file_identity(path).map_err(io_error)? && active && marker == expected,
        "服务格式切换期间账本已变更，请核对账本后重启服务",
    )?;
    verify_price_source(&db, pricing)
}
fn gate(path: &Path, exclusive: bool) -> Result<File> {
    try_gate(path, exclusive)?.ok_or_else(|| bad("该账本已有活动服务或写入维护任务"))
}
fn try_gate(path: &Path, exclusive: bool) -> Result<Option<File>> {
    ensure(
        path.exists()
            || fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "无法锁定现有账本路径",
    )?;
    let actual = if path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure(
                fs::metadata(path).map_err(io_error)?.nlink() == 1,
                "写服务需要使用唯一的账本文件",
            )?;
        }
        path.canonicalize().map_err(io_error)?
    } else {
        parent(path)
            .canonicalize()
            .map_err(io_error)?
            .join(path.file_name().ok_or_else(|| bad("账本路径无效"))?)
    };
    let mut name = actual.into_os_string();
    name.push(".writers.lock");
    let mut opts = OpenOptions::new();
    opts.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(name).map_err(io_error)?;
    let result = if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    match result {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(io_error(e)),
    }
}
#[cfg(unix)]
fn file_identity(path: &Path) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(path)?;
    Ok((m.dev(), m.ino()))
}
#[cfg(not(unix))]
fn file_identity(path: &Path) -> std::io::Result<std::time::SystemTime> {
    fs::metadata(path)?.created()
}
fn follow(source: &Path, pubkey: &str, folder: &Path, seconds: &str) -> Result<()> {
    let recipient = public_key(pubkey)?;
    let seconds: u64 = seconds.parse().map_err(|_| bad("备份周期须为整秒"))?;
    ensure((1..=86400).contains(&seconds), "备份周期应为 1 至 86400 秒")?;
    private_dirs(folder)?;
    let mut inode = file_identity(source).map_err(io_error)?;
    let mut db = ledger::read_only(source)?;
    let pinned = authority(&db)?;
    let mut last = None;
    loop {
        let attempt = (|| -> Result<()> {
            let actual = file_identity(source).map_err(io_error)?;
            if actual != inode {
                let replacement = ledger::read_only(source)?;
                ensure(
                    authority(&replacement)? == pinned,
                    "主账本身份已变化，需要为新账本单独配置备份",
                )?;
                db = replacement;
                inode = actual;
                last = None;
            }
            let version: i64 = db.query_row("PRAGMA data_version", [], |r| r.get(0))?;
            if last != Some(version) {
                let path = folder.join(format!("checkpoint-{}-{}", now_ms(), id()));
                let v = backup(source, &recipient, &path, Some(&pinned))?;
                println!("{v}");
                last = Some(version);
            }
            Ok(())
        })();
        if let Err(e) = attempt {
            eprintln!("备份本轮未发布，将在下轮重试。{}", e.1);
        }
        std::thread::sleep(Duration::from_secs(seconds));
    }
}
pub fn is_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "ledger-recovery-key"
            | "ledger-backup-authority"
            | "backup-ledger"
            | "follow-ledger"
            | "restore-ledger"
            | "fence-ledger"
            | "authorize-ledger-handoff"
            | "activate-ledger"
            | "activate-ledger-after-loss"
    )
}
pub async fn cli(cmd: &str, path: &Path, args: Vec<String>) -> Result<()> {
    let cmd = cmd.to_owned();
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let vals: Vec<_> = args.iter().map(String::as_str).collect();
        let output = match (cmd.as_str(), vals.as_slice()) {
            ("ledger-recovery-key", [p]) => keygen(Path::new(p))?,
            ("ledger-backup-authority", []) => {
                let db = ledger::read_only(&path)?;
                json!({"authority":authority(&db)?,"environment":ledger::environment(&db)?})
            }
            ("backup-ledger", [r, p]) => backup(&path, &public_key(r)?, Path::new(p), None)?,
            ("follow-ledger", [r, p, s]) => return follow(&path, r, Path::new(p), s),
            ("restore-ledger", [b, pin, k, p]) => {
                restore(Path::new(b), pin, Path::new(k), Path::new(p))?
            }
            ("fence-ledger", []) => handoff::fence(&path)?,
            ("authorize-ledger-handoff", [manifest, target]) => {
                handoff::grant(&path, Path::new(manifest), target)?
            }
            ("activate-ledger", [grant]) => handoff::activate(&path, Path::new(grant))?,
            ("activate-ledger-after-loss", [target, receipt, isolation, settlement]) => {
                handoff::after_loss(&path, target, Path::new(receipt), isolation, settlement)?
            }
            _ => return Err(bad("账本恢复命令参数无效，请参照项目的账本备份与恢复说明")),
        };
        println!("{output}");
        Ok(())
    })
    .await
    .map_err(|_| bad("账本恢复任务中断"))?
}

#[cfg(test)]
mod restore_io_tests {
    use super::*;
    #[test]
    fn recheck_source_under_the_final_shared_lock() {
        let db = Connection::open_in_memory().unwrap();
        for (stmt, allowed) in [
            ("SELECT 1", Some(Feed::Perp)),
            ("CREATE TABLE dual_policy(id INTEGER)", Some(Feed::Dual)),
            ("CREATE TABLE sandbox_bitget_quotes(id INTEGER)", None),
            ("DROP TABLE dual_policy", Some(Feed::Bitget)),
        ] {
            db.execute_batch(stmt).unwrap();
            for feed in [Feed::Perp, Feed::Bitget, Feed::Dual, Feed::Spot] {
                assert_eq!(
                    verify_price_source(&db, feed).is_ok(),
                    Some(feed) == allowed
                );
            }
        }
    }

    #[test]
    fn recovery_reports_destination_failure_separately_from_authentication() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(
            restore_bytes(&b"data"[..], Full, 5)
                .unwrap_err()
                .1
                .contains("可用空间")
        );
        let mut output = Vec::new();
        assert_eq!(restore_bytes(&b"data"[..], &mut output, 3).unwrap(), 3);
        assert_eq!(output, b"dat");
    }
}
