//! Two independent public futures feeds. Never construct a price from one venue.
use super::*;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::time::Duration;

const MEXC: &str = "https://api.mexc.com/api/v1/contract/ticker";
pub const SOURCE: &str = "bitget-mexc-usdt-v1";
pub(super) const LAG: i64 = 15_000;
pub(super) const SKEW: i64 = 5_000;
pub(super) const SPREAD: i64 = 5_000;
pub(super) const BASIS: i64 = 20_000;
const WAIT: i64 = 500;
pub(in crate::trade) type Checked<T> = std::result::Result<T, &'static str>;

#[derive(Debug, Clone, PartialEq)]
pub(in crate::trade) struct Input {
    pub at: i64,
    pub mark: String,
    pub index: String,
}
#[derive(Debug, Clone, PartialEq)]
pub(in crate::trade) struct Quote {
    pub bitget: Input,
    pub mexc: Input,
    pub mark: i64,
    pub index: i64,
    pub received: i64,
    pub mark_ppm: i64,
    pub index_ppm: i64,
}
fn spread(x: i64, y: i64) -> i64 {
    // Ceiling in millionths of the smaller price. A one-atom excess must fail.
    let base = i128::from(x.min(y));
    ((i128::from((x - y).abs()) * 1_000_000 + base - 1) / base).min(i128::from(i64::MAX)) as i64
}
fn midpoint(x: i64, y: i64) -> i64 {
    (x + y + 1) / 2
} // Both bounded by MAX_FIXED.

impl Input {
    fn atoms(&self) -> Checked<(i64, i64)> {
        let mark = sandbox_perp::atoms(&self.mark).ok_or("invalid")?;
        let index = sandbox_perp::atoms(&self.index).ok_or("invalid")?;
        if spread(mark, index) > BASIS {
            return Err("basis");
        }
        Ok((mark, index))
    }
}

impl Quote {
    pub fn new(bitget: Input, mexc: Input, received: i64) -> Checked<Self> {
        for t in [bitget.at, mexc.at] {
            if !(1_000_000_000_000..10_000_000_000_000).contains(&t)
                || !(0..=LAG).contains(&received.saturating_sub(t))
            {
                return Err("stale");
            }
        }
        if bitget.at.abs_diff(mexc.at) > SKEW as u64 {
            return Err("clock_gap");
        }
        let (a, b) = bitget.atoms()?;
        let (c, d) = mexc.atoms()?;
        let mark_ppm = spread(a, c);
        let index_ppm = spread(b, d);
        if mark_ppm > SPREAD || index_ppm > SPREAD {
            return Err("spread");
        }
        Ok(Self {
            bitget,
            mexc,
            received,
            mark: midpoint(a, c),
            index: midpoint(b, d),
            mark_ppm,
            index_ppm,
        })
    }
    pub fn at(&self) -> i64 {
        self.bitget.at.max(self.mexc.at)
    }
    pub fn view(&self, symbol: &str) -> Value {
        let input = |t: &Input| json!({"atMs":t.at,"mark":t.mark,"index":t.index});
        json!({"symbol":symbol,"atMs":self.at(),"receivedMs":self.received,
            "bitget":input(&self.bitget),"mexc":input(&self.mexc),"mark":fmt(self.mark),"index":fmt(self.index),
            "markPpm":self.mark_ppm,"indexPpm":self.index_ppm})
    }
}

// RawValue preserves the exact digits of MEXC's JSON numbers. In particular,
// price text must not be parsed as floating point before ledger rounding.
#[derive(Deserialize)]
struct Mexc<'a> {
    success: bool,
    code: i64,
    #[serde(borrow)]
    data: Vec<MexcRow<'a>>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MexcRow<'a> {
    symbol: &'a str,
    fair_price: Option<&'a RawValue>,
    index_price: Option<&'a RawValue>,
    timestamp: Option<&'a RawValue>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BitgetRow<'a> {
    symbol: &'a str,
    mark_price: Option<&'a str>,
    index_price: Option<&'a str>,
    ts: Option<&'a str>,
    delivery_time: Option<&'a RawValue>,
    delivery_status: Option<&'a str>,
}
#[derive(Deserialize)]
struct Bitget<'a> {
    code: &'a str,
    #[serde(borrow)]
    data: Vec<BitgetRow<'a>>,
}
type Batch = [Checked<Input>; 4];
fn take<T>(rows: &[T], matches: impl Fn(&T) -> bool) -> Checked<&T> {
    let mut it = rows.iter().filter(|x| matches(x));
    let row = it.next().ok_or("missing")?;
    if it.next().is_some() {
        return Err("duplicate");
    }
    Ok(row)
}
fn time(raw: &str) -> Checked<i64> {
    if raw.len() != 13 || !raw.bytes().all(|n| n.is_ascii_digit()) {
        return Err("invalid");
    }
    raw.parse().map_err(|_| "invalid")
}
fn bitget(data: &[u8]) -> Checked<Batch> {
    let batch: Bitget = serde_json::from_slice(data).map_err(|_| "invalid")?;
    if batch.code != "00000" || batch.data.len() > 8192 {
        return Err("invalid");
    }
    Ok(BASES.map(|asset| {
        let symbol = format!("{asset}USDT");
        let row = take(&batch.data, |r| r.symbol == symbol)?;
        if row.delivery_time.is_some() || row.delivery_status.is_some_and(|v| !v.is_empty()) {
            return Err("invalid");
        }
        Ok(Input {
            at: time(row.ts.ok_or("invalid")?)?,
            mark: row.mark_price.ok_or("invalid")?.into(),
            index: row.index_price.ok_or("invalid")?.into(),
        })
    }))
}
fn mexc(data: &[u8]) -> Checked<Batch> {
    let batch: Mexc = serde_json::from_slice(data).map_err(|_| "invalid")?;
    if !batch.success || batch.code != 0 || batch.data.len() > 8192 {
        return Err("invalid");
    }
    Ok(BASES.map(|asset| {
        let symbol = format!("{asset}_USDT");
        let r = take(&batch.data, |r| r.symbol == symbol)?;
        Ok(Input {
            at: time(r.timestamp.ok_or("invalid")?.get())?,
            mark: r.fair_price.ok_or("invalid")?.get().into(),
            index: r.index_price.ok_or("invalid")?.get().into(),
        })
    }))
}
pub(super) fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(7))
        .build()
        .map_err(|_| bad("行情连接初始化失败"))
}
async fn fetch(
    http: &reqwest::Client,
    address: &str,
    parse: fn(&[u8]) -> Checked<Batch>,
) -> Checked<Batch> {
    let response = http.get(address).send().await.map_err(|_| "unavailable")?;
    match response.status().as_u16() {
        200 => {}
        451 | 403 => return Err("restricted"),
        429 => return Err("rate_limited"),
        _ => return Err("unavailable"),
    }
    parse(
        &limited_body(response, 2 * 1024 * 1024)
            .await
            .map_err(|_| "invalid")?,
    )
}
pub(super) async fn read(http: &reqwest::Client) -> [Checked<Quote>; 4] {
    let url = format!("{}{}", sandbox_perp::ORIGIN, sandbox_perp::PATH);
    let (a, b) = tokio::join!(fetch(http, &url, bitget), fetch(http, MEXC, mexc));
    let arrived = now_ms();
    let pairs: [Checked<(Input, Input)>; 4] = std::array::from_fn(|i| {
        let x = a.as_ref().map_err(|e| *e)?[i].clone()?;
        let y = b.as_ref().map_err(|e| *e)?[i].clone()?;
        if x.at.max(y.at).saturating_sub(arrived) > WAIT {
            return Err("stale");
        }
        Ok((x, y))
    });
    let delay = pairs
        .iter()
        .flatten()
        .map(|(x, y)| x.at.max(y.at).saturating_sub(arrived))
        .max()
        .unwrap_or(0);
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay as u64)).await;
    }
    let received = now_ms();
    pairs.map(|p| p.and_then(|(x, y)| Quote::new(x, y, received)))
}
#[cfg(test)]
mod tests {
    use super::*;
    const T: i64 = 1_800_000_000_000;
    fn item(mark: &str, index: &str, t: i64) -> Input {
        Input {
            mark: mark.into(),
            index: index.into(),
            at: t,
        }
    }
    #[test]
    fn paired_decimal_rounding_and_outliers() {
        let a = item("100", "100", T);
        let b = item("100.00000000500000000001", "99.99999999499", T + 1);
        let q = Quote::new(a.clone(), b, T + 2).unwrap();
        assert_eq!(
            (q.at(), q.mark, q.index),
            (T + 1, 10_000_000_001, 10_000_000_000)
        );
        for (m, i, reason) in [
            ("100.50000001", "100", "spread"),
            ("100", "100.50000001", "spread"),
            ("0", "100", "invalid"),
            ("1e2", "100", "invalid"),
            ("103", "100", "basis"),
            ("100", "-1", "invalid"),
        ] {
            assert_eq!(Quote::new(a.clone(), item(m, i, T), T), Err(reason));
        }
        let exact = Quote::new(a, item("100.5", "100.5", T), T).unwrap();
        assert_eq!((exact.mark_ppm, exact.index_ppm), (5000, 5000));
    }
    #[test]
    fn paired_times_must_be_current_and_close() {
        for (offset, now, err) in [
            (5000, 15000, None),
            (5001, 5500, Some("clock_gap")),
            (0, 15001, Some("stale")),
            (1, 0, Some("stale")),
        ] {
            assert_eq!(
                Quote::new(item("1", "1", T), item("1", "1", T + offset), T + now).err(),
                err
            );
        }
    }
    #[test]
    fn no_float_coercion_ambiguous_products_or_cross_asset_fallback() {
        let m=mexc(br#"{"success":true,"code":0,"data":[{"symbol":"BTC_USDT","timestamp":1800000000000,"fairPrice":100.0000000049999999999999,"indexPrice":100},{"symbol":"ETH_USDT"},{"symbol":"ETH_USDT"},{"symbol":"SOL_USDC"}]}"#).unwrap();
        assert_eq!(m[0].as_ref().unwrap().mark, "100.0000000049999999999999");
        assert_eq!(m[0].as_ref().unwrap().atoms().unwrap().0, 100 * 100_000_000);
        assert_eq!(m[1], Err("duplicate"));
        assert_eq!(m[3], Err("missing"));
        let a=bitget(br#"{"code":"00000","data":[{"symbol":"SOLUSDT","markPrice":"100","indexPrice":"100","deliveryTime":"1800000000999","ts":"1800000000000"},{"symbol":"ETHUSDT","ts":"1800000000000","markPrice":"1"}]}"#).unwrap();
        assert_eq!(a[3], Err("invalid"));
        assert_eq!(a[1], Err("invalid"));
        assert!(mexc(br#"{"success":false,"code":0,"data":[]}"#).is_err());
        assert!(bitget(br#"{"code":"00000","data":[{"symbol":"BTCUSDT","ts":"1800000000000","ts":"1800000000000"}]}"#).is_err());
    }
}
