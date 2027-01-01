use super::*;

pub(crate) fn invalid(has_holding: bool) -> String {
    include_str!("../../../xlan_limits_audit.sql").replace(
        "__HOLDING_RULE__",
        if has_holding {
            "p.holding_rule"
        } else {
            "NULL"
        },
    )
}
pub(crate) const COLUMNS: &str = "SELECT
  (SELECT COUNT(*) FROM pragma_table_info('xlan_preferences') WHERE name IN ('margin_mode','perp_mode','reserve','daily_limit'))
  +(SELECT COUNT(*) FROM pragma_table_info('xlan_settlements') WHERE name IN ('free_before','spent_after'))";
pub(crate) const TRACES: &str = "SELECT EXISTS(SELECT 1 FROM audit WHERE action='set_xlan_rules')
 OR EXISTS(SELECT 1 FROM sqlite_schema WHERE name IN ('xlan_limits_start','xlan_day_cursor','xlan_require_scopes','xlan_require_budget'))";

pub(super) async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(COLUMNS).fetch_one(&mut *c).await?;
    if n == 0 {
        ensure(
            !sqlx::query_scalar::<_, bool>(TRACES)
                .fetch_one(&mut *c)
                .await?,
            "星澜币限额记录缺失",
        )?;
        sqlx::raw_sql(include_str!("../../../xlan_limits_upgrade.sql"))
            .execute(&mut *c)
            .await?;
    } else {
        ensure(n == 6, "星澜币限额字段不完整")?;
    }
    ensure(
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM xlan_limits_start WHERE singleton=1)",
        )
        .fetch_one(&mut *c)
        .await?,
        "缺少星澜币限额升级记录",
    )?;
    sqlx::raw_sql(include_str!("../../../xlan_limits.sql"))
        .execute(c)
        .await?;
    Ok(())
}
pub(crate) const DAY: i64 = 86_400_000;
pub(crate) const SHIFT: i64 = 28_800_000;
pub(crate) fn day(at: i64) -> i64 {
    (at + SHIFT) / DAY
}

// The writer holds BEGIN IMMEDIATE. Only the first fill that day after an
// upgrade has to sum old receipts. Changing a setting never resets this cursor.
pub(super) async fn spent(c: &mut SqliteConnection, uid: &str, at: i64) -> Result<i64> {
    let d = day(at);
    let row: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT spent_after FROM xlan_settlements
        WHERE uid=? AND ((at_ms+28800000)/86400000)=? ORDER BY seq DESC LIMIT 1",
    )
    .bind(uid)
    .bind(d)
    .fetch_optional(&mut *c)
    .await?;
    match row {
        Some(Some(t)) => Ok(t),
        None => Ok(0),
        Some(None) => Ok(sqlx::query_scalar(
            "SELECT COALESCE(SUM(-delta),0) FROM xlan_settlements
            WHERE uid=? AND ((at_ms+28800000)/86400000)=? AND delta<0",
        )
        .bind(uid)
        .bind(d)
        .fetch_one(c)
        .await?),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Rules {
    spot: String,
    margin: String,
    perp: String,
    pub(crate) reserve: i64,
    pub(crate) holding: String,
    pub(crate) daily: Option<i64>,
}
impl Rules {
    fn uniform(mode: &str) -> Self {
        Self {
            spot: mode.into(),
            margin: mode.into(),
            perp: mode.into(),
            reserve: 0,
            holding: "off".into(),
            daily: None,
        }
    }
    pub(crate) fn row(r: &SqliteRow) -> Self {
        let m = r.get::<&str, _>("mode");
        Self {
            spot: m.into(),
            margin: r.get::<Option<&str>, _>("margin_mode").unwrap_or(m).into(),
            perp: r.get::<Option<&str>, _>("perp_mode").unwrap_or(m).into(),
            reserve: r.get("reserve"),
            holding: r
                .get::<Option<&str>, _>("holding_rule")
                .unwrap_or("off")
                .into(),
            daily: r.get("daily_limit"),
        }
    }
    pub(crate) fn scope(&self, venue: &str, wallet: &str) -> &str {
        if venue == "perp" {
            &self.perp
        } else if wallet.starts_with("margin:") {
            &self.margin
        } else {
            &self.spot
        }
    }
    fn api(&self, seq: i64) -> Value {
        let mut data = json!({"mode":self.spot,"revision":seq.to_string(),"earnPercent":5,"refundPercent":20,
        "scopes":{"spot":self.spot,"margin":self.margin,"perp":self.perp},
        "reserve":fmt(self.reserve),"dailyLimit":self.daily.map(fmt)});
        if self.holding != "off" {
            data["holdingRule"] = json!(self.holding);
        }
        data
    }
    fn parse(v: &Value) -> Result<Self> {
        let amount = |key: &str| -> Result<i64> {
            let s = text(v, key, 32)?;
            let n = decimal_atoms(s)?;
            ensure(
                n <= CAP && !s.ends_with('.'),
                "XLAN 数量需在 0 到 1 亿之间，最多 8 位小数",
            )?;
            Ok(n)
        };
        let mode =
            |key: &str| -> Result<String> { Ok(choice(v, key, &["off", "auto", "earn"])?.into()) };
        ensure(v.get("dailyLimit").is_some(), "请明确每日抵扣上限")?;
        let daily = if v["dailyLimit"].is_null() {
            None
        } else {
            let n = amount("dailyLimit")?;
            ensure(n > 0, "每日抵扣上限须大于零")?;
            Some(n)
        };
        Ok(Self {
            spot: mode("spot")?,
            margin: mode("margin")?,
            perp: mode("perp")?,
            reserve: amount("reserve")?,
            holding: if v.get("holdingRule").is_none() {
                "off".into()
            } else {
                let name = choice(v, "holdingRule", &holding::OPTIONS)?;
                ensure(v["holdingRule"] == name, "请核对持币保护")?;
                name.into()
            },
            daily,
        })
    }
    fn expands(&self, old: &Self) -> bool {
        [&self.spot, &self.margin, &self.perp]
            .into_iter()
            .zip([&old.spot, &old.margin, &old.perp])
            .any(|(new, prior)| {
                new == "auto"
                    && (prior != "auto"
                        || self.reserve < old.reserve
                        || holding::relaxes(&old.holding, &self.holding)
                        || self.daily.unwrap_or(CAP) > old.daily.unwrap_or(CAP))
            })
    }
    pub(super) fn limited_by(
        &self,
        mode: &str,
        paid: i64,
        rate: i64,
        free: i64,
        used: i64,
        held: i64,
        refund: i64,
    ) -> Option<&'static str> {
        if mode != "auto" || rate <= 0 || calculate(mode, paid, rate, CAP, 0, false).1 <= refund {
            return None;
        }
        let keep = self.keep(free, held);
        if self
            .daily
            .is_some_and(|n| (n - used).max(0) < (free - keep).max(0))
        {
            Some("daily")
        } else if keep > self.reserve && free > 0 {
            Some("holding")
        } else if self.reserve > 0 && free > 0 {
            Some("reserve")
        } else {
            Some("balance")
        }
    }
    pub(crate) fn floor(&self, total: i64) -> i64 {
        holding::guard_floor(&self.holding, total)
    }
    fn keep(&self, free: i64, held: i64) -> i64 {
        self.reserve.max(self.floor(free + held) - held)
    }
    pub(crate) fn protection(&self, free: i64, held: i64) -> Value {
        json!({"rule":self.holding,"floor":fmt(self.floor(free+held)),"locked":fmt(held),
             "free":fmt(free),"reserve":fmt(self.reserve),"keepFree":fmt(self.keep(free,held).min(free))})
    }
    pub(crate) fn spendable(&self, free: i64, used: i64, held: i64) -> i64 {
        (free - self.keep(free, held))
            .max(0)
            .min((self.daily.unwrap_or(CAP) - used).max(0))
    }
    pub(super) async fn budget(
        &self,
        c: &mut SqliteConnection,
        uid: &str,
        free: i64,
        held: i64,
    ) -> Result<Value> {
        let t = now_ms();
        let used = spent(c, uid, t).await?;
        let mut data = json!({"serverMs":t,"resetMs":(day(t)+1)*DAY-SHIFT,"used":fmt(used),
            "remaining":self.daily.map(|n|fmt((n-used).max(0))),"spendable":fmt(self.spendable(free,used,held))});
        if self.holding != "off" {
            data["holding"] = self.protection(free, held);
        }
        Ok(data)
    }
}

pub(super) async fn current(c: &mut SqliteConnection, uid: &str) -> Result<(i64, Rules)> {
    let row = sqlx::query("SELECT * FROM xlan_preferences WHERE uid=? ORDER BY seq DESC LIMIT 1")
        .bind(uid)
        .fetch_optional(c)
        .await?;
    Ok(row
        .map(|r| (r.get("seq"), Rules::row(&r)))
        .unwrap_or_else(|| (0, Rules::uniform("off"))))
}
pub async fn preference(c: &mut SqliteConnection, uid: &str) -> Result<Value> {
    let (seq, rules) = current(c, uid).await?;
    Ok(rules.api(seq))
}

pub async fn set(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    ensure(u.role == "customer", "请使用顾客账户")?;
    u.active()?;
    let (seq, old) = current(c, &u.id).await?;
    ensure(
        v["expected"] == seq.to_string().as_str(),
        "星澜币设置已变化，请刷新后确认",
    )?;
    let rules = if v["kind"] == "set_xlan_rules" {
        ensure(
            v.as_object()
                .is_some_and(|m| m.len() == if m.contains_key("holdingRule") { 8 } else { 7 })
                && (old.holding == "off" || v.get("holdingRule").is_some()),
            "请核对分市场设置和持币保护，请使用新版页面",
        )?;
        Rules::parse(v)?
    } else {
        ensure(
            v.as_object().is_some_and(|m| m.len() == 3),
            "分市场设置请使用新版保存方式",
        )?;
        ensure(
            old == Rules::uniform(&old.spot),
            "已设置分市场规则或限额，请使用新版星澜币页面",
        )?;
        Rules::uniform(choice(v, "mode", &["off", "earn", "auto"])?)
    };
    if old == rules {
        return Ok(old.api(seq));
    }
    if rules.expands(&old) {
        ensure(
            auth::protection::outbound_until(c, &u.id).await? == 0,
            "账户恢复保护期内暂停开启自动抵扣或放宽抵扣限制",
        )?;
    }
    let at = now_ms();
    let fill: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM fills")
        .fetch_one(&mut *c)
        .await?;
    let id=sqlx::query("INSERT INTO xlan_preferences(uid,mode,margin_mode,perp_mode,reserve,daily_limit,after_fill,at_ms,holding_rule) VALUES(?,?,?,?,?,?,?,?,?)")
      .bind(&u.id).bind(&rules.spot).bind(&rules.margin).bind(&rules.perp).bind(rules.reserve).bind(rules.daily).bind(fill).bind(at).bind(&rules.holding)
      .execute(&mut *c).await?.last_insert_rowid();
    let reason = format!(
        "{}|{}|{}|{}|{}|{fill}|{at}|hold/{}",
        rules.spot,
        rules.margin,
        rules.perp,
        rules.reserve,
        rules.daily.unwrap_or(0),
        rules.holding
    );
    crate::core::audit(c, &u.id, "set_xlan_rules", &id.to_string(), &reason).await?;
    Ok(rules.api(id))
}

pub(super) async fn changes(
    c: &mut SqliteConnection,
    uid: &str,
    before: Option<i64>,
) -> Result<Value> {
    let cursor = before.unwrap_or(i64::MAX);
    ensure(cursor > 0, "设置记录分页无效")?;
    let rows = sqlx::query(
        "SELECT * FROM xlan_preferences WHERE uid=? AND seq<? ORDER BY seq DESC LIMIT 11",
    )
    .bind(uid)
    .bind(cursor)
    .fetch_all(c)
    .await?;
    let items = rows
        .iter()
        .take(10)
        .map(|r| {
            let mut p = Rules::row(r).api(r.get("seq"));
            p["createdMs"] = json!(r.get::<i64, _>("at_ms"));
            p["afterFill"] = json!(r.get::<i64, _>("after_fill").to_string());
            p
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"items":items,"next":(rows.len()>10).then(||rows[9].get::<i64,_>("seq").to_string())}),
    )
}
// The two estimates are mutually exclusive scenarios at a single snapshot.
// They authorize nothing and never reserve credit or write to the ledger.
pub async fn preview(
    State(a): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    ensure(u.role == "customer", "请使用顾客账户")?;
    ensure(
        v.as_object().is_some_and(|m| m.len() == 5),
        "请核对手续费试算字段",
    )?;
    let market = choice(&v, "market", &["spot", "margin", "perp"])?;
    let side = choice(&v, "side", &["buy", "sell"])?;
    let symbol = base(&v)?;
    let maker = nonnegative_fixed(text(&v, "maker", 32)?)?;
    let taker = nonnegative_fixed(text(&v, "taker", 32)?)?;
    ensure(maker > 0 || taker > 0, "请输入预计手续费")?;
    let venue = if market == "perp" { "perp" } else { "spot" };
    let asset = asset_for(venue, side, symbol);
    let (seq, rule) = current(&mut c, &u.id).await?;
    let mode = match market {
        "margin" => rule.margin.as_str(),
        "perp" => rule.perp.as_str(),
        _ => rule.spot.as_str(),
    };
    let b = bnb::preference(&mut c, &u.id).await?;
    let priority = if venue == "perp" {
        b["futures"]["enabled"] == true
    } else {
        b["enabled"] == true
    };
    let at = now_ms();
    let (rate, through) = if priority || mode == "off" {
        (0, 0)
    } else {
        bnb::average(&mut c, asset, at, at).await?
    };
    let (free, held) = crate::launchpool::units(&mut c, &u.id).await?;
    let used = spent(&mut c, &u.id, at).await?;
    let available = rule.spendable(free, used, held);
    let (issued, _) = totals(&mut c).await?;
    let project = |paid: i64| {
        if paid == 0 || mode == "off" {
            return Value::Null;
        }
        let (delta, refund, state) = calculate(mode, paid, rate, available, issued, priority);
        json!({"paid":fmt(paid),"state":state,"refund":fmt(refund),"delta":fmt(delta),
             "limitedBy":rule.limited_by(mode,paid,rate,free,used,held,refund)})
    };
    Ok(Json(
        json!({"owner":u.id,"market":market,"symbol":symbol,"side":side,"asset":asset,
      "mode":mode,"revision":seq.to_string(),"serverMs":at,"resetMs":(day(at)+1)*DAY-SHIFT,
      "rate":fmt(rate),"observedMs":through,"spendable":fmt(available),"bnb":priority,
      "holding":(rule.holding!="off").then(||rule.protection(free,held)),
      "dailyRemaining":rule.daily.map(|n|fmt((n-used).max(0))),
      "maker":project(maker),"taker":project(taker)}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_reserve_and_total_threshold_overlap_instead_of_stacking() {
        let mut rule = Rules::uniform("auto");
        rule.holding = "follow".into();
        rule.reserve = 3_000_000;
        let old = rule.clone();
        assert_eq!(rule.spendable(4_000_000, 0, 2_000_000), 1_000_000);
        assert_eq!(rule.spendable(4_000_000, 0, 1_000_000), 0);
        assert_eq!(rule.spendable(6_000_000, 0, 0), 1_000_000);
        rule.daily = Some(900_000);
        assert_eq!(rule.spendable(6_000_000, 200_000, 0), 700_000);
        rule.holding = "off".into();
        assert!(rule.expands(&old));
        rule.holding = "vip5".into();
        assert!(!rule.expands(&old));
    }

    #[test]
    fn guard_allows_tightening_but_blocks_wider_automatic_burns() {
        let mut p = Rules::uniform("auto");
        p.daily = Some(777);
        p.reserve = 40;
        let mut q = p.clone();
        q.daily = Some(700);
        q.margin = "earn".into();
        assert!(!q.expands(&p));
        assert!(p.expands(&q));
        q.daily = None;
        assert!(q.expands(&p));
        q.daily = Some(777);
        q.reserve = 39;
        assert!(q.expands(&p));
        assert!(!Rules::uniform("off").expands(&q));
        assert_eq!(p.spendable(1000, 778, 0), 0);
        assert_eq!(p.spendable(100, 200, 0), 60);
        assert_eq!(p.spendable(100, 776, 0), 1);
    }

    #[tokio::test]
    async fn beijing_midnight_is_shared_across_legacy_and_new_receipts() -> Result<()> {
        use sqlx::Connection;
        let mut c = SqliteConnection::connect("sqlite::memory:").await?;
        let midnight = DAY * 20_000 - SHIFT;
        sqlx::raw_sql("CREATE TABLE xlan_settlements(seq INTEGER PRIMARY KEY,uid TEXT,at_ms INTEGER,delta INTEGER,spent_after INTEGER)").execute(&mut c).await?;
        for (uid, t, delta, cumulative) in [
            ("u", -1, -15, None),
            ("b", 1, -25, Some(25)),
            ("u", 0, -7, None),
            ("u", 0, 5, None),
        ] {
            sqlx::query(
                "INSERT INTO xlan_settlements(uid,at_ms,delta,spent_after) VALUES(?,?,?,?)",
            )
            .bind(uid)
            .bind(midnight + t)
            .bind(delta)
            .bind(cumulative)
            .execute(&mut c)
            .await?;
        }
        assert_eq!(spent(&mut c, "u", midnight - 1).await?, 15);
        assert_eq!(spent(&mut c, "u", midnight).await?, 7);
        sqlx::query(
            "INSERT INTO xlan_settlements(uid,at_ms,delta,spent_after) VALUES('u',?,-3,10)",
        )
        .bind(midnight + 2)
        .execute(&mut c)
        .await?;
        assert_eq!(spent(&mut c, "u", midnight + DAY - 1).await?, 10);
        assert_eq!(spent(&mut c, "u", midnight + DAY).await?, 0);
        Ok(())
    }
}
