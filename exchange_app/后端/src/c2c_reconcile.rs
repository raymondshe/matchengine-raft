use crate::{auth, core::*};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteConnectOptions};
use std::path::Path;
use tokio::sync::Semaphore;

static AUDIT: Semaphore = Semaphore::const_new(1);
// Group each source by owner before merging. Separate whole units and atoms before SQL sums
// so even a total above i64::MAX atoms can be compared exactly in Rust.
const SOURCES:&str="SELECT owner uid,'ad' kind,count(*) n,SUM(remaining/100000000) whole,SUM(remaining%100000000) atoms,0 aux_whole,0 aux_atoms
  FROM ads WHERE active=1 AND side='sell' GROUP BY owner
  UNION ALL SELECT seller,'order',count(*),SUM(quantity/100000000),SUM(quantity%100000000),0,0
  FROM p2p_orders WHERE state IN ('pending','paid','disputed') GROUP BY seller
  UNION ALL SELECT uid,'funding',1,held/100000000,held%100000000,0,0 FROM wallets WHERE wallet='funding' AND asset='USDT' AND held<>0
  UNION ALL SELECT uid,'bond',1,held/100000000,held%100000000,free/100000000,free%100000000 FROM wallets WHERE wallet='merchant_bond' AND asset='USDT'
  UNION ALL SELECT uid,'journal',count(*),SUM(held_delta/100000000),SUM(held_delta%100000000),SUM(free_delta/100000000),SUM(free_delta%100000000)
  FROM movements WHERE wallet='merchant_bond' AND asset='USDT' GROUP BY uid
  UNION ALL SELECT merchant,'reserved',count(*),SUM(amount/100000000),SUM(amount%100000000),0,0 FROM merchant_claims WHERE state='pending' AND amount>0 GROUP BY merchant
  UNION ALL SELECT uid,'terms',1,required/100000000,required%100000000,0,0 FROM merchant_terms";
const CONVERT_HOLDS: &str = " UNION ALL SELECT owner,'convert',count(*),SUM(quantity/100000000),SUM(quantity%100000000),0,0 FROM convert_plans WHERE mode='limit' AND state='active' AND pay_wallet='funding' AND source='USDT' GROUP BY owner";
#[derive(Default)]
struct Balances {
    ads: i128,
    escrow: i128,
    convert: i128,
    held: i128,
    bond: i128,
    bond_free: i128,
    journal: i128,
    journal_free: i128,
    reserved: i128,
    required: i128,
}
#[derive(Default)]
struct Report {
    accounts: i64,
    ads: i64,
    orders: i64,
    mismatches: i64,
    short: i64,
    inventory: i128,
    escrow: i128,
    convert: i128,
    held: i128,
    bond: i128,
    journal: i128,
    reserved: i128,
}
impl Report {
    fn account(&mut self, uid: &str, b: &Balances, emit: &mut impl FnMut(Value)) {
        self.accounts += 1;
        self.inventory += b.ads;
        self.escrow += b.escrow;
        self.convert += b.convert;
        self.held += b.held;
        self.bond += b.bond;
        self.journal += b.journal;
        self.reserved += b.reserved;
        self.short += i64::from(b.bond < b.required);
        let mut flags = Vec::new();
        if b.held != b.ads + b.escrow + b.convert {
            flags.push("funding_hold")
        }
        if b.bond != b.journal || b.bond_free != b.journal_free {
            flags.push("bond_journal")
        }
        if b.bond_free != 0 {
            flags.push("bond_free")
        }
        if b.reserved > b.bond {
            flags.push("bond_reserved")
        }
        if !flags.is_empty() {
            self.mismatches += 1;
            emit(
                json!({"user":uid,"checks":flags,"adStock":fmt_wide(b.ads),"orderEscrow":fmt_wide(b.escrow),
                "convertHold":fmt_wide(b.convert),"expectedHold":fmt_wide(b.ads+b.escrow+b.convert),"fundingHeld":fmt_wide(b.held),"bond":fmt_wide(b.bond),
                "bondJournal":fmt_wide(b.journal),"bondFree":fmt_wide(b.bond_free),"journalFree":fmt_wide(b.journal_free),"reserved":fmt_wide(b.reserved)}),
            );
        }
    }
    fn summary(self, at: i64) -> Value {
        json!({"asOfMs":at,"asset":"USDT","accounts":self.accounts,"activeSellAds":self.ads,"openOrders":self.orders,
            "adStock":fmt_wide(self.inventory),"orderEscrow":fmt_wide(self.escrow),"convertHold":fmt_wide(self.convert),"expectedHold":fmt_wide(self.inventory+self.escrow+self.convert),
            "fundingHeld":fmt_wide(self.held),"bond":fmt_wide(self.bond),"bondJournal":fmt_wide(self.journal),"reserved":fmt_wide(self.reserved),
            "belowRequired":self.short,"mismatches":self.mismatches})
    }
}
async fn run(c: &mut SqliteConnection, mut emit: impl FnMut(Value)) -> Result<Value> {
    let at = now_ms();
    let has_convert: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='convert_plans')")
            .fetch_one(&mut *c)
            .await?;
    let sources = format!(
        "{}{} ORDER BY uid",
        SOURCES,
        if has_convert { CONVERT_HOLDS } else { "" }
    );
    let mut rows = sqlx::query(&sources).fetch(&mut *c);
    let mut last = None;
    let mut balance = Balances::default();
    let mut report = Report::default();
    while let Some(r) = rows.try_next().await? {
        let uid = r.get::<&str, _>("uid");
        if last.as_deref() != Some(uid) {
            if let Some(prev) = last.as_deref() {
                report.account(prev, &balance, &mut emit);
            }
            last = Some(uid.to_owned());
            balance = Balances::default();
        }
        let wide = |units: &str, atoms: &str| {
            i128::from(r.get::<i64, _>(units)) * i128::from(SCALE)
                + i128::from(r.get::<i64, _>(atoms))
        };
        let amount = wide("whole", "atoms");
        match r.get::<&str, _>("kind") {
            "ad" => {
                balance.ads = amount;
                report.ads += r.get::<i64, _>("n");
            }
            "order" => {
                balance.escrow = amount;
                report.orders += r.get::<i64, _>("n");
            }
            "convert" => balance.convert = amount,
            "funding" => balance.held = amount,
            "bond" => {
                balance.bond = amount;
                balance.bond_free = wide("aux_whole", "aux_atoms");
            }
            "journal" => {
                balance.journal = amount;
                balance.journal_free = wide("aux_whole", "aux_atoms");
            }
            "reserved" => balance.reserved = amount,
            "terms" => balance.required = amount,
            _ => return Err(bad("对账数据源无效")),
        }
    }
    if let Some(uid) = last {
        report.account(&uid, &balance, &mut emit);
    }
    drop(rows);
    let mut fiat_checked = 0i64;
    let mut fiat_errors = 0i64;
    let mut booked = sqlx::query(crate::p2p::BOOKED).fetch(&mut *c);
    while let Some(r) = booked.try_next().await? {
        fiat_checked += 1;
        if !crate::p2p::exact_fiat(&r) {
            fiat_errors += 1;
            emit(
                json!({"user":r.get::<&str,_>("seller"),"order":r.get::<&str,_>("id"),"checks":["fiat_amount"]}),
            );
        }
    }
    drop(booked);
    let (selected, selected_errors) = crate::c2c_offers::audit::inspect(c, &mut emit).await?;
    let (orders, terms, active, book) = crate::c2c_express::audit(c, &mut emit).await?;
    let (quoted_receiving, confirmed_receiving, receiving_errors) =
        crate::c2c_express::receiving::inspect(c, &mut emit).await?;
    let (slot_receipts, slot_errors) = crate::c2c_taker_slots::audit(c, &mut emit).await?;
    let (business, business_errors) = crate::c2c_business::audit(c, &mut emit).await?;
    let (changes, editions) = crate::c2c_ad_history::audit(c, &mut emit).await?;
    let (exits, exit_differences) = crate::merchant_exits::audit(c, &mut emit).await?;
    let (appeals, appeal_differences) = crate::c2c_appeals::audit(c, &mut emit).await?;
    let (cancellations, cancel_errors) = crate::c2c_cancellations::audit(c, &mut emit).await?;
    let (payees, routed, payee_errors) = crate::c2c_payees::audit::inspect(c, &mut emit).await?;
    let (incoming, matched, incoming_errors) = crate::c2c_incoming::audit(c, &mut emit).await?;
    let (overpayments, open_excess, excess_errors) =
        crate::c2c_incoming::audit_excess(c, &mut emit).await?;
    let (short_events, short_confirmed, short_errors) =
        crate::c2c_shortfalls::audit(c, &mut emit).await?;
    let (refunds, confirmed, refund_errors) = crate::c2c_refunds::audit(c, &mut emit).await?;
    let (waiting, reminders, followup_errors) =
        crate::c2c_release_wait::audit(c, &mut emit).await?;
    let (fast, fast_errors) = crate::c2c_fast::reports::audit(c, &mut emit).await?;
    let (limited_ads, admissions, experience_errors) =
        crate::c2c_experience::audit(c, &mut emit).await?;
    let (reviewed_notes, greetings, note_errors) = crate::c2c_ad_notes::audit(c, &mut emit).await?;
    let (activity_available, activity_errors) = crate::c2c_activity::audit(c).await?;
    let (blocked, checked, block_errors) = crate::c2c_blocks::audit(c, &mut emit).await?;
    let (feedback, feedback_cases, feedback_errors) =
        crate::c2c_feedback::audit::inspect(c, &mut emit).await?;
    let (samples, floating_ads, floating_orders, floating_errors) =
        crate::c2c_floating::audit::inspect(c, &mut emit).await?;
    report.mismatches += fiat_errors
        + note_errors
        + slot_errors
        + business_errors
        + floating_errors
        + excess_errors
        + feedback_errors
        + receiving_errors
        + experience_errors
        + block_errors
        + activity_errors
        + selected_errors
        + followup_errors
        + short_errors
        + refund_errors
        + fast_errors
        + incoming_errors
        + payee_errors
        + cancel_errors
        + terms
        + active
        + book
        + editions
        + exit_differences
        + appeal_differences;
    let mut summary = report.summary(at);
    summary["fiatOrders"] = json!(fiat_checked);
    summary["fiatAmountDifferences"] = json!(fiat_errors);
    summary["reviewedMerchantTerms"] = json!(reviewed_notes);
    summary["merchantGreetings"] = json!(greetings);
    summary["merchantNoteDifferences"] = json!(note_errors);
    summary["overpayments"] = json!(overpayments);
    summary["openOverpaymentReviews"] = json!(open_excess);
    summary["overpaymentDifferences"] = json!(excess_errors);
    summary["referenceSamples"] = json!(samples);
    summary["floatingAds"] = json!(floating_ads);
    summary["floatingOrders"] = json!(floating_orders);
    summary["floatingDifferences"] = json!(floating_errors);
    summary["feedbackCount"] = json!(feedback);
    summary["feedbackAppeals"] = json!(feedback_cases);
    summary["feedbackDifferences"] = json!(feedback_errors);
    summary["experienceAds"] = json!(limited_ads);
    summary["experienceOrders"] = json!(admissions);
    summary["experienceDifferences"] = json!(experience_errors);
    summary["blockedRelationships"] = json!(blocked);
    summary["checkedCounterpartyOrders"] = json!(checked);
    summary["counterpartyDifferences"] = json!(block_errors);
    summary["waitingForRelease"] = json!(waiting);
    summary["releaseReminders"] = json!(reminders);
    summary["activityDifferences"] = json!(activity_errors);
    summary["activityAvailable"] = json!(activity_available);
    summary["releaseNoticeDifferences"] = json!(followup_errors);
    summary["shortfallEvents"] = json!(short_events);
    summary["shortfallsConfirmed"] = json!(short_confirmed);
    summary["shortfallDifferences"] = json!(short_errors);
    summary["fiatRefunds"] = json!(refunds);
    summary["confirmedFiatRefunds"] = json!(confirmed);
    summary["fiatRefundDifferences"] = json!(refund_errors);
    summary["fastGuarantees"] = json!(fast);
    summary["fastGuaranteeDifferences"] = json!(fast_errors);
    summary["incomingRecords"] = json!(incoming);
    summary["incomingReleases"] = json!(matched);
    summary["incomingDifferences"] = json!(incoming_errors);
    summary["activePaymentMethods"] = json!(payees);
    summary["routedOrders"] = json!(routed);
    summary["paymentMethodDifferences"] = json!(payee_errors);
    summary["cancellations"] = json!(cancellations);
    summary["cancellationDifferences"] = json!(cancel_errors);
    summary["escrowAppeals"] = json!(appeals);
    summary["appealDifferences"] = json!(appeal_differences);
    summary["merchantExits"] = json!(exits);
    summary["exitDifferences"] = json!(exit_differences);
    summary["takerAdmissions"] = json!(slot_receipts);
    summary["takerSlotDifferences"] = json!(slot_errors);
    summary["businessEvents"] = json!(business);
    summary["businessDifferences"] = json!(business_errors);
    summary["adChanges"] = json!(changes);
    summary["adDifferences"] = json!(editions);
    summary["selectedOfferOrders"] = json!(selected);
    summary["selectedOfferDifferences"] = json!(selected_errors);
    summary["expressOrders"] = json!(orders);
    summary["expressReceivingAtQuote"] = json!(quoted_receiving);
    summary["expressReceivingAtConfirmation"] = json!(confirmed_receiving);
    summary["expressReceivingDifferences"] = json!(receiving_errors);
    summary["expressDifferences"] = json!(terms);
    summary["activeTakerDifferences"] = json!(active);
    summary["channelBookDifferences"] = json!(book);
    Ok(summary)
}
pub async fn report(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    auth::user(&mut c, &h).await?.admin()?;
    let _permit = AUDIT.try_acquire().map_err(|_| {
        Error(
            StatusCode::TOO_MANY_REQUESTS,
            "已有托管对账正在执行，请稍后重试".into(),
        )
    })?;
    let mut issues = Vec::new();
    let summary = run(&mut c, |row| {
        if issues.len() < 100 {
            issues.push(row)
        }
    })
    .await?;
    c.commit().await?;
    Ok(Json(
        json!({"summary":summary,"items":issues,"sampleLimit":100}),
    ))
}
pub async fn cli(path: &Path) -> Result<()> {
    let mut c = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false),
    )
    .await?;
    let mut tx = c.begin().await?;
    let summary = run(&mut tx, |row| {
        println!("{}", json!({"type":"difference","account":row}))
    })
    .await?;
    tx.commit().await?;
    println!("{}", json!({"type":"summary","summary":summary}));
    ensure(
        summary["mismatches"] == 0,
        "C2C 账目存在差异，详情见逐账户报告",
    )
}
