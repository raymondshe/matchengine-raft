use super::*;
use rusqlite::{OptionalExtension, TransactionBehavior, types::ValueRef};

fn hash_bytes(h: &mut Sha256, bytes: &[u8]) {
    h.update((bytes.len() as u64).to_be_bytes());
    h.update(bytes);
}
fn hash_rows(db: &Connection, h: &mut Sha256, sql: &str) -> Result<()> {
    let mut stmt = db.prepare(sql)?;
    let cols = stmt.column_count();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        h.update(b"R");
        for col in 0..cols {
            match row.get_ref(col)? {
                ValueRef::Null => h.update(b"N"),
                ValueRef::Integer(v) => {
                    h.update(b"I");
                    h.update(v.to_be_bytes())
                }
                ValueRef::Real(v) => {
                    h.update(b"F");
                    h.update(v.to_bits().to_be_bytes())
                }
                ValueRef::Text(v) => {
                    h.update(b"T");
                    hash_bytes(h, v)
                }
                ValueRef::Blob(v) => {
                    h.update(b"B");
                    hash_bytes(h, v)
                }
            }
        }
    }
    h.update(b"E");
    Ok(())
}
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

const GUARD_PREFIX: &str = "ledger_write_guard_";
fn guard_definitions(db: &Connection) -> Result<std::collections::BTreeMap<String, String>> {
    let mut tables=db.prepare("SELECT name FROM pragma_table_list WHERE schema='main' AND type='table' AND name NOT GLOB 'sqlite_*' AND name<>'ledger_authority'")?;
    let mut definitions = std::collections::BTreeMap::new();
    let mut rows = tables.query([])?;
    while let Some(r) = rows.next()? {
        let table: String = r.get(0)?;
        for op in ["INSERT", "UPDATE", "DELETE"] {
            let name = format!("{GUARD_PREFIX}{}_{table}", op.to_ascii_lowercase());
            let sql = format!(
                "CREATE TRIGGER {} BEFORE {op} ON {} BEGIN SELECT RAISE(ABORT,'ledger is fenced for recovery'); END",
                quoted(&name),
                quoted(&table)
            );
            definitions.insert(name, sql);
        }
    }
    Ok(definitions)
}
fn installed_guards(db: &Connection) -> Result<std::collections::BTreeMap<String, String>> {
    let mut stmt=db.prepare("SELECT name,sql FROM main.sqlite_schema WHERE type='trigger' AND name GLOB 'ledger_write_guard_*'")?;
    Ok(stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}
pub(super) fn verify_guards(db: &Connection, guarded: bool) -> Result<()> {
    let actual = installed_guards(db)?;
    ensure(
        if guarded {
            actual == guard_definitions(db)?
        } else {
            actual.is_empty()
        },
        "恢复副本的数据库写入保护与预期不一致",
    )
}
pub(super) fn install_guards(db: &Connection) -> Result<()> {
    verify_guards(db, false)?;
    for sql in guard_definitions(db)?.into_values() {
        db.execute_batch(&sql)?;
    }
    Ok(())
}
fn remove_guards(db: &Connection) -> Result<()> {
    verify_guards(db, true)?;
    for name in installed_guards(db)?.keys() {
        db.execute_batch(&format!("DROP TRIGGER {}", quoted(name)))?;
    }
    Ok(())
}

// Pages change when the target enters review. Hash all schema and application rows separately
// so that even a non-financial change during recovery is caught before enabling the writers.
pub(super) fn business_hash(db: &Connection) -> Result<String> {
    let mut h = Sha256::new();
    h.update(b"exchange/logical-database/v1\0");
    hash_rows(
        db,
        &mut h,
        "SELECT type,name,tbl_name,sql FROM main.sqlite_schema WHERE NOT(type='trigger' AND name GLOB 'ledger_write_guard_*') ORDER BY type,name,tbl_name",
    )?;
    let mut tables=db.prepare("SELECT name,wr FROM pragma_table_list WHERE schema='main' AND type='table' AND name<>'sqlite_schema' ORDER BY name")?;
    let mut list = tables.query([])?;
    while let Some(row) = list.next()? {
        let name: String = row.get(0)?;
        hash_bytes(&mut h, name.as_bytes());
        if name == "ledger_authority" {
            hash_rows(
                db,
                &mut h,
                "SELECT singleton,seed,generation FROM main.ledger_authority ORDER BY singleton",
            )?;
        } else {
            let table = quoted(&name);
            let sql = if row.get::<_, bool>(1)? {
                let mut pk = db.prepare(
                    "SELECT name FROM pragma_table_info(?,'main') WHERE pk>0 ORDER BY pk",
                )?;
                let cols = pk
                    .query_map([&name], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                ensure(!cols.is_empty(), "账本表缺少可验证的主键")?;
                format!(
                    "SELECT * FROM main.{table} ORDER BY {}",
                    cols.iter().map(|n| quoted(n)).collect::<Vec<_>>().join(",")
                )
            } else {
                format!("SELECT _rowid_,* FROM main.{table} ORDER BY _rowid_")
            };
            hash_rows(db, &mut h, &sql)?;
        }
    }
    Ok(hex::encode(h.finalize()))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Grant {
    version: u8,
    authority: String,
    generation: i64,
    fence: String,
    checkpoint: String,
    target: String,
}

pub(super) fn fence(path: &Path) -> Result<Value> {
    let _gate = gate(path, true)?;
    let mut db = open_existing(path)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (state, existing): (String, Option<String>) = tx.query_row(
        "SELECT state,fence FROM ledger_authority WHERE singleton=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let marker = match (state.as_str(), existing) {
        ("active", None) => {
            let token = id();
            install_guards(&tx)?;
            tx.execute(
                "UPDATE ledger_authority SET state='fenced',fence=? WHERE singleton=1",
                [&token],
            )?;
            token
        }
        ("fenced", Some(token)) => token,
        _ => return Err(bad("当前账本不能作为主库封存")),
    };
    verify_guards(&tx, true)?;
    let result = json!({"state":"fenced","fence":marker,"authority":authority(&tx)?,"through":boundary(&tx)?});
    tx.commit()?;
    Ok(result)
}
pub(super) fn grant(path: &Path, manifest: &Path, target: &str) -> Result<Value> {
    ensure(uuid::Uuid::parse_str(target).is_ok(), "恢复目标编号无效")?;
    let _gate = gate(path, true)?;
    let mut db = open_existing(path)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let pin = authority(&tx)?;
    let m = load_receipt(manifest, &pin)?.data;
    let (generation,state,fence,assigned,checkpoint):(i64,String,Option<String>,Option<String>,Option<String>)=
        tx.query_row("SELECT generation,state,fence,grant_target,checkpoint FROM ledger_authority WHERE singleton=1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    ensure(
        state == "fenced" && fence.is_some() && fence == m.fence && generation == m.generation,
        "只可从已封存主库的最终备份签发交接",
    )?;
    ensure(
        assigned.is_none()
            || (assigned.as_deref() == Some(target) && checkpoint.as_deref() == Some(&m.id)),
        "本次主库交接已经指定了其他目标或恢复点",
    )?;
    ensure(
        boundary(&tx)? == m.through && business_hash(&tx)? == m.business_sha256,
        "最终备份与已封存主库不一致",
    )?;
    tx.execute(
        "UPDATE ledger_authority SET grant_target=?,checkpoint=? WHERE singleton=1",
        (target, &m.id),
    )?;
    verify_guards(&tx, true)?;
    let record = sign(
        &tx,
        SIGN_HANDOFF,
        Grant {
            version: 1,
            authority: pin,
            generation,
            fence: fence.unwrap_or_default(),
            checkpoint: m.id,
            target: target.into(),
        },
    )?;
    tx.commit()?;
    Ok(json!(record))
}
struct Activation<'a> {
    target: &'a str,
    receipt: &'a Checkpoint,
    method: &'a str,
    evidence: Value,
}

fn enable(db: &Connection, path: &Path, activation: Activation<'_>) -> Result<Value> {
    let m = activation.receipt;
    let target = activation.target;
    let old: Option<(i64, String, String, String)> = db
        .query_row(
            "SELECT generation,checkpoint,method,evidence FROM ledger_activations WHERE target=?",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    if let Some((generation, checkpoint, method, evidence)) = old {
        ensure(
            checkpoint == m.id
                && method == activation.method
                && evidence == activation.evidence.to_string().as_str(),
            "目标已有不同的接管凭证",
        )?;
        return Ok(
            json!({"activatedGeneration":generation,"target":target,"checkpoint":checkpoint,"replayed":true}),
        );
    }
    let (generation, state, local_target, checkpoint, fence): (
        i64,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = db.query_row(
        "SELECT generation,state,target,checkpoint,fence FROM ledger_authority WHERE singleton=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    ensure(
        state == "review"
            && local_target.as_deref() == Some(target)
            && checkpoint.as_deref() == Some(&m.id)
            && generation == m.generation
            && fence == m.fence
            && ledger::environment(db)? == m.environment,
        "恢复目标、环境或恢复点不匹配",
    )?;
    let local = load_receipt(&path.with_file_name(RECEIPT), &m.authority)?;
    ensure(
        local.data.id == m.id
            && local.data.archive_sha256 == m.archive_sha256
            && local.data.business_sha256 == m.business_sha256
            && boundary(db)? == m.through
            && business_hash(db)? == m.business_sha256,
        "待接管账本与指定恢复点的业务记录不一致",
    )?;
    check_database(db, path)?;
    remove_guards(db)?;
    if activation.method == "disaster" {
        // Authorizations could have been revoked after the archived cut.
        db.execute("INSERT INTO device_audit(uid,action,label,at_ms) SELECT uid,'disaster_recovery',device_label,? FROM account_devices",[now_ms()])?;
        db.execute_batch("DELETE FROM sessions;
            UPDATE account_devices SET device_hash='',session_hash=NULL,generation=generation+1;
            UPDATE email_challenges SET status='failed' WHERE status IN ('sending','ready');
            UPDATE withdrawal_codes SET state='replaced' WHERE state IN ('sending','ready');
            UPDATE c2c_release_challenges SET status='superseded' WHERE status IN ('sending','ready')")?;
    }
    let next = generation
        .checked_add(1)
        .ok_or_else(|| bad("账本代次超出范围"))?;
    db.execute("INSERT INTO ledger_activations(generation,checkpoint,target,method,evidence,created) VALUES(?,?,?,?,?,?)",
        rusqlite::params![next,m.id,target,activation.method,activation.evidence.to_string(),now_ms()])?;
    db.execute("UPDATE ledger_authority SET generation=?,state='active',fence=NULL,grant_target=NULL,target=NULL,checkpoint=NULL WHERE singleton=1",[next])?;
    Ok(
        json!({"activatedGeneration":next,"target":target,"checkpoint":m.id,"method":activation.method,"replayed":false}),
    )
}
pub(super) fn activate(path: &Path, grant_path: &Path) -> Result<Value> {
    let _gate = gate(path, true)?;
    let mut db = open_existing(path)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let pin = authority(&tx)?;
    let g: Signed<Grant> = read_json(grant_path)?;
    verify(&pin, SIGN_HANDOFF, &g)?;
    let m = load_receipt(&path.with_file_name(RECEIPT), &pin)?.data;
    ensure(
        g.data.version == 1
            && g.data.authority == pin
            && g.data.checkpoint == m.id
            && g.data.generation == m.generation
            && m.fence.as_deref() == Some(&g.data.fence),
        "交接许可与选定恢复点不匹配",
    )?;
    let result = enable(
        &tx,
        path,
        Activation {
            target: &g.data.target,
            receipt: &m,
            method: "handoff",
            evidence: json!({"sourceSignature":g.signature}),
        },
    )?;
    tx.commit()?;
    Ok(result)
}
pub(super) fn after_loss(
    path: &Path,
    target: &str,
    independent: &Path,
    fencing: &str,
    reconciliation: &str,
) -> Result<Value> {
    ensure(uuid::Uuid::parse_str(target).is_ok(), "恢复目标编号无效")?;
    ensure(
        [fencing, reconciliation].iter().all(|s| {
            !s.trim().is_empty() && s.chars().count() <= 256 && !s.chars().any(char::is_control)
        }),
        "请填写原主机隔离和恢复点后业务核对的记录编号",
    )?;
    let _gate = gate(path, true)?;
    let mut db = open_existing(path)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let pin = authority(&tx)?;
    let m = load_receipt(independent, &pin)?.data;
    let result = enable(
        &tx,
        path,
        Activation {
            target,
            receipt: &m,
            method: "disaster",
            evidence: json!({"primaryFence":fencing,"postCheckpointReconciliation":reconciliation}),
        },
    )?;
    tx.commit()?;
    Ok(result)
}
