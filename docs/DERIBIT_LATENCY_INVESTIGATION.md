# Deribit Starbase latency investigation

> **Status (2026-12-21): public-source investigation.** This report is based on Deribit/Coinbase
> public papers, Deribit Insights posts, Deribit Starbase documentation and support pages, and
> Coinbase's shared exchange-platform material. No Deribit internals, source code, live LD4 taps
> or non-public benchmarks were available. Claims are separated into **published facts**,
> **plausible mechanisms** and **unverified/open questions**. Latency figures are exchange-side
> request–response measurements as defined by Deribit's Corvil study, not end-to-end client
> latency. The report ends with what is transferable to Matchengine Raft; our own baselines live in
> [`PERFORMANCE.md`](./PERFORMANCE.md) and [`MATCHING.md`](./MATCHING.md).

## 1. Executive summary

- **What Deribit built.** Deribit's **Starbase** program replaced the Classic matching/order-entry
  stack with a deterministic, low-latency matching engine plus a separate binary stack: **SBE order
  entry over TCP**, **SBE market data over UDP multicast (L3 market-by-order)**, **FIX Drop Copy**
  for account-wide reconciliation, and REST utility endpoints. It runs on dedicated physical
  hardware in **Equinix LD4 (Slough, UK)**, with no cloud in the execution path. Classic APIs remain
  available and are still the recommended path for most participants; Starbase trades feature
  breadth for speed and predictability.
- **Published result (headline).** Across six pre-rollout days (5–10 Aug 2026, Classic order entry)
  and six post-rollout days (21–26 Aug 2026, >90% of order-entry messages on Starbase), average
  hourly **P50 fell from 4.8 ms to 76 µs**, **P90 from 26.8 ms to 106 µs**, and **P99 from 113 ms to
  234 µs**. The Deribit Insights summary reports 4.7/26.4/124 ms → 76/106/234 µs; both show roughly
  **60× / 250× / 480–530×** improvements. Post-window daily volume was about **4×** the pre-window
  volume ($4.93B vs $1.24B), so the gain is not a quieter-period artifact.
- **Tail behaviour.** P99 went from roughly **24–26× the median** and an **80–600 ms** intraday band
  to roughly **3× the median** and a **180–420 µs** band. Under load (1.02 billion matching-engine
  events over 24–25 Aug 2026), the median rose only ~10% from the quietest to the busiest event-rate
  bucket; congestion appeared mainly in the tail. In the busiest second (23,836 requests), a 4.5 ms
  microburst contained 691 requests; median latency rose to 609 µs (79 µs baseline), the longest
  round trip was **798 µs**, the microburst P99 was **775 µs**, and the backlog drained within
  **2 ms**.
- **Important attribution nuance.** The paper states that in the *pre* window, matching already ran
  on the Starbase matching engine; only order entry still traversed the Classic gateways. The
  measured pre/post delta therefore isolates the **order-entry/gateway migration and removal of
  Classic stack queueing/risk/session processing**, not the matching engine alone. The broader
  Starbase program includes the engine, gateways, protocols, risk bypass and market-structure
  changes.
- **Why the tails are controlled.** It is not one optimization. The stack combines: removal of
  per-request risk from the critical path (MMP pre-margin/risk bypass); dedicated gateway/market-data
  paths with binary SBE; a single inbound event-loop thread per gateway and a single sequencing
  stream delivering a total order to the engine; hot-hot A/B gateways and A/B multicast feeds;
  deterministic engine design; bounded 10 ms speed bump with FIFO pending queue; dedicated LD4
  hardware, private connectivity, PTP clocks and Corvil passive-tap measurement. The paper reports
  **16–24 µs** lower median latency for MMP pre-margined orders than non-MMP orders, consistent with
  risk processing being removed from the request path.
- **P99.9 / P999 caveat.** The public Deribit/Coinbase paper and Deribit Insights post publish
  **P50, P90 and P99**, plus a microburst maximum of 798 µs. I found **no published P99.9 or P99.99
  percentile** for Starbase as of 2026-12-21, and Deribit says per-hop latency breakdowns are not
  published yet (Corvil monitoring is being deployed in LD4 to produce them). The published
  evidence strongly supports tight P99 and bounded microbursts, but a specific **P99.9/P999 claim
  should be treated as unverified** until Deribit publishes it or a passive-tap dataset includes
  that percentile.
- **What transfers to Matchengine Raft.** The highest-value lessons are measurement discipline
  (wire-to-wire timestamps, load-band/microburst analysis), critical-path separation (risk/margin
  and slow control plane off the matching path), deterministic bounded hot-path work (single writer
  per book, no allocation/unbounded loops, pinned core in a low-latency profile), binary/direct
  protocols, A/B gateway/feed redundancy, and tail-oriented load tests. Bare-metal LD4 colocation,
  no-TLS private paths, a 10 ms speed bump and a 5-node in-region Raft deployment are product or
  deployment choices with availability/security trade-offs, not automatic wins. Our current
  millisecond-class Raft/ledger write path is a different latency budget from Deribit's
  exchange-side gateway/engine measurement; compare like with like.

## 2. Sources, scope and method

Primary sources used:

| # | Source | Date / access | What it establishes |
|---|---|---|---|
| [1] | Deribit by Coinbase, *Starbase: Technical Excellence in Cryptocurrency Markets* / *Measuring the latency impact of an order entry and matching engine migration: evidence from Deribit's Starbase* ([PDF](https://statics.deribit.com/files/starbase-technical-performance.pdf)) | August 2026 | Pre/post study, Corvil/PTP methodology, latency/load/microburst/MMP/public-private/A-B results, caveats and future work |
| [2] | Deribit Insights, *Deribit's New Matching Engine: From Milliseconds to Microseconds* ([link](https://insights.deribit.com/exchange-updates/deribits-new-matching-engine-from-milliseconds-to-microseconds/)) | 21 Sep 2026 | Headline P50/P90/P99 table, P99 band, microburst summary |
| [3] | Deribit Insights, *Starbase: A New Era of High-Performance Trading on Deribit* ([link](https://insights.deribit.com/exchange-updates/starbase-a-new-era-of-high-performance-trading-on-deribit/)) | 12 Mar 2026 | Starbase program goals, three latency layers, SBE/API table, fairness/equalized cabling |
| [4] | Coinbase blog, *Coinbase launches a new matching engine, upgrading its derivatives platform with ultra-low latency and deep liquidity* ([link](https://www.coinbase.com/blog/coinbase-launches-a-new-matching-engine)) | 12 Aug 2026 | 100k+ orders/s, sub-millisecond matching, dedicated infrastructure, shared core with Coinbase International Exchange, speed bump |
| [5] | Deribit docs, *Starbase API Overview* ([link](https://docs.deribit.com/starbase/overview)) | accessed 2026-12-21 | SBE order entry, L3 multicast, FIX Drop Copy, REST, MMP/SMP, access model, UI refresh limits |
| [6] | Deribit docs, *Starbase — Infrastructure, Connectivity & Best Practices* ([link](https://docs.deribit.com/starbase/connectivity-best-practices)) | accessed 2026-12-21 | LD4/no-cloud, private-only access, protocol/transport choices, recommended production architecture, gateway architecture |
| [7] | Deribit docs, *Starbase Gateway Connectivity* ([link](https://docs.deribit.com/starbase/gateway-connectivity)) | accessed 2026-12-21 | Production gateway pairs (BTC/ETH/Tier 2/Tier 3/RWA), hot-hot A/B, order-book ownership, independent rate limits |
| [8] | Deribit docs, *Starbase Multicast Channels* ([link](https://docs.deribit.com/starbase/multicast-channels)) | accessed 2026-12-21 | L3 market-by-order feed, batching, monotonic sequence, A/B twins, snapshot/incremental/retransmit |
| [9] | Deribit docs, *Risk Bypass* ([link](https://docs.deribit.com/starbase/risk-bypass)) and *Market Maker Protection* ([link](https://docs.deribit.com/starbase/mmp)) | accessed 2026-12-21 | MMP pre-margin model, MQQ bound, margin hold, bypass eligibility, freeze/cancel behaviour |
| [10] | Deribit docs, *Speed Bumps* ([link](https://docs.deribit.com/starbase/speed-bumps)) and *Placing a New Order* ([link](https://docs.deribit.com/starbase/placing-new-order)) | accessed 2026-12-21 | 10 ms speed bump mechanics, FIFO pending queue, amendment rules, exemptions/current policy, response semantics |
| [11] | Deribit docs, *Order Management Best Practices* ([link](https://docs.deribit.com/articles/order-management-best-practices)) | accessed 2026-12-21 | Classic Erlang/multi-node gateway path, per-user/per-currency locks, per-instrument queues; Starbase separate stack |
| [12] | Deribit Support, *Server Infrastructure* ([link](https://support.deribit.com/hc/en-us/articles/25944617582877-Server-Infrastructure)) | updated 2026-12-17 | LD4 colocation/cross-connect physical requirements, equal-length twinax, cross-connect path caveats |
| [13] | Frank Yu (Coinbase), *How to Build an Exchange: Sub Millisecond Response Times and 24/7 Uptimes in the Cloud* ([InfoQ](https://www.infoq.com/presentations/exchange-systems-cloud/)) | 23 Apr 2026 | Shared Coinbase exchange-platform context: single-threaded pinned core, Raft 5, stateless gateways, no DB in hot path, bounded work, P99/P99.999 tail discipline |
| [14] | AWS case study, *Coinbase Launches an Ultra-Low-Latency Cryptocurrency Exchange on AWS* ([link](https://aws.amazon.com/solutions/case-studies/coinbase-cryptocurrency-exchange-case-study/)) | accessed 2026-12-21 | Coinbase International Exchange cloud deployment: EC2 z1d/NVMe, cluster placement groups, Raft-based trading logic |
| [15] | Pico, *Measuring the latency impact of an order entry and matching engine migration* ([link](https://www.pico.net/resources/measuring-the-latency-impact-of-an-order-entry-and-matching-engine-migration-evidence-from-deribits-starbase/)) | 19 Nov 2026 | Corroborates the paper's use of passive Corvil capture with nanosecond hardware timestamps |

Method: I read the public paper text (via public indexing/snippets because direct PDF download was
unreliable), Deribit Insights posts, Starbase documentation pages and the Coinbase platform talk,
then cross-checked numbers and qualifiers across sources. Where the Insights summary and the paper
differ slightly (4.7/26.4/124 ms vs 4.8/26.8/113 ms), I use the paper's detailed figures and note
the summary figures. Secondary press coverage was not used as a primary basis for any number.

## 3. What Starbase is, and what actually changed

### 3.1 Program scope

Starbase is a complete architectural overhaul of Deribit's execution stack, not a single library or
matching algorithm:

- **Matching engine:** deterministic, low-latency engine replacing the Classic matching engine.
- **Order entry:** new SBE binary order-entry API over TCP, direct from dedicated gateways to the
  matching engine; supports single orders, amend/cancel, mass quotes (up to 15 double-sided quotes)
  and mass cancel; MMP and self-match prevention (SMP).
- **Market data:** SBE market data over UDP multicast; L3 market-by-order incremental/snapshot
  feeds with retransmit and A/B redundancy; no L2 aggregated feed.
- **Risk/margin:** restructured risk processing; MMP pre-margin/risk bypass for eligible flow;
  margin engine recalculates after fills; Classic risk path remains for non-bypass flow.
- **Reconciliation:** FIX 5.0 SP2 Drop Copy for an account-wide, cross-gateway order/trade audit
  trail; REST utility endpoints (snapshot, purge, reference data).
- **Market structure:** 10 ms fixed speed bump on aggressing orders (with policy changes over time),
  FIFO pending queue, MMP, implied matching, fairness/equalized cabling goals.

Classic APIs (WebSocket, FIX, REST) remain fully supported. Starbase and the Classic API are separate
order-entry protocols with different credentials, sessions, response semantics and order-state
visibility. Starbase trades breadth of functionality for speed and predictability; Deribit's own
docs recommend Classic for most participants and Starbase for institutional/latency-sensitive
market makers.

### 3.2 Timeline and measurement scope

| Date | Event |
|---|---|
| 12 Mar 2026 | Deribit announces Starbase as its next-generation matching engine + binary API program; targets ~1,000× p95 exchange-latency improvement (ms → µs), equalized cable lengths/hops in LD4, FIFO fairness, and SBE order entry/market data |
| 5–10 Aug 2026 | **Pre-window** in the paper: six trading days, Classic order entry; **matching already runs on the Starbase matching engine**; average daily volume $1.24B |
| 11 Aug 2026 09:00 UTC | Starbase order-entry go-live |
| 12 Aug 2026 | Coinbase announces rollout of the new matching engine on Deribit; >100k orders/s, sub-millisecond matching, dedicated infrastructure, shared core execution with Coinbase International Exchange |
| 21–26 Aug 2026 | **Post-window** in the paper: six trading days, >90% of order-entry messages routed through Starbase; average daily volume $4.93B (~4× pre) |
| 24–25 Aug 2026 | High-volume study period: 1.02B matching-engine events; load-band, microburst and public/private timing analyses |
| 21 Sep 2026 | Deribit Insights publishes the headline 76 µs / 106 µs / 234 µs P50/P90/P99 summary |
| 17 / 23 Sep 2026 | Speed-bump policy extended to linear SOL/XRP/HYPE perps (17 Sep) and linear BTC/ETH perps (23 Sep); current docs leave only non-linear BTC/ETH perps exempt |

The critical measurement caveat: the paper's pre-window already used the Starbase matching engine.
The measured improvement therefore reflects the **order-entry/gateway stack migration** (Classic
gateways → Starbase SBE gateways) with matching held on the same engine, plus the removal of
Classic stack queueing/risk/session processing. The broader Starbase program also includes the
engine, protocols, risk bypass and market-structure changes, but the 4.8 ms → 76 µs comparison should
not be attributed to the matching engine alone.

### 3.3 Classic vs Starbase path

Deribit's Classic order-management documentation describes an Erlang-based multi-node platform:
shared API gateways behind a load balancer, a central master/matching-engine cluster, a per-user
per-currency user-lock queue, and per-instrument order-book queues; requests are asynchronous and
multi-threaded, with parallel workers for different currencies/request categories. Queueing grows
with load, so Classic tail latency is activity-dependent.

The Starbase path is separate: its own hot-hot A/B gateways, SBE messages straight to the matching
engine, no layering over FIX/WebSocket, a single inbound event-loop thread per gateway, and a single
sequencing stream feeding the matching engine. The paper's Classic-vs-Starbase comparison is
consistent with removing large sources of queueing and scheduling variability from the Classic
stack.

## 4. Published performance results

### 4.1 Headline request–response latency

Average hourly medians/percentiles across the six-day pre/post windows (paper [1]):

| Metric | Classic order entry (5–10 Aug) | Starbase order entry (21–26 Aug) | Improvement |
|---|---:|---:|---:|
| P50 | 4.8 ms | 76 µs | ~60× |
| P90 | 26.8 ms | 106 µs | ~250× |
| P99 | 113 ms | 234 µs | ~480× |

Deribit Insights [2] summarizes the same comparison as 4.7 ms / 26.4 ms / 124 ms → 76 µs / 106 µs /
234 µs (~61× / ~249× / ~531×). The small differences come from the summary's aggregation/rounding;
the detailed paper figures above are used for the rest of this report.

Additional context from the paper:

- Post-window average daily volume was **$4.93B vs $1.24B** pre-window (~4× higher).
- More than **90%** of order-entry messages in the post window went through Starbase.
- The post window over-represents early-adopting, latency-sensitive participants; the paper
  therefore also analyzes a **like-for-like cohort** of the ten largest market makers by
  Classic-stack order count (81.3% of pre-migration order flow from that group). For that cohort:
  **4.5 ms → 78 µs** P50 (~60×), **24.5 ms → 107 µs** P90 (~230×), **92.5 ms → 226 µs** P99 (~410×).
  The tail gain is smaller than the platform-wide 480–530× because this cohort was already faster on
  Classic; its Classic P99 was 92.5 ms vs 113 ms platform-wide.
- Pre/post measurement points differ: Classic timestamps are software timestamps taken inside the
  Classic application stack; Starbase timestamps are Corvil wire-to-wire captures (see §6). The
  Classic numbers therefore omit network/edge components included in the Starbase measurement and
  are a **lower bound** on the true wire-to-wire improvement.

### 4.2 Tail predictability

| Observation | Classic (pre) | Starbase (post) |
|---|---|---|
| P99 / median | ~24–26× | ~3× |
| Hourly P99 range | roughly 80–600 ms | stable 180–420 µs |
| Matched-load minute (P50 / P90 / P99) | 10 Aug 00:11, 292,801 messages: **18.9 ms / 130.5 ms / 716.7 ms** | 25 Aug 07:49, 294,023 messages: **80.6 µs / 120.6 µs / 379.8 µs** |
| Matched-load reduction | — | **235× / 1,082× / 1,887×** |

The matched-load table is important: it compares the busiest Classic minute with the Starbase minute
carrying a nearly identical message count (~293–294k messages), so the tail improvement is not
explained by lower activity.

### 4.3 Latency under load

The two-day study period (24–25 Aug 2026) recorded **1.020 billion** matching-engine events. Median
ME LOG rate was **4,404 events/s**; P99 ME LOG rate was **23,383 events/s**. One-second buckets:

| ME LOG rate (events/s) | Seconds | P50 (µs) | P90 (µs) | P99 (µs) | Mean (µs) |
|---|---:|---:|---:|---:|---:|
| 0–5k | 96,743 | 73.6 | 96.1 | 125.5 | 75.2 |
| 5–10k | 48,599 | 76.5 | 104.4 | 154.9 | 80.1 |
| 10–20k | 24,044 | 78.5 | 111.6 | 191.0 | 84.7 |
| >20k | 3,414 | 80.9 | 126.8 | 604.6 | 102.3 |

Interpretation from the paper:

- Median rises only ~10% across the full event-rate range (73.6 → 80.9 µs).
- P90 rises ~32% (96.1 → 126.8 µs).
- P99 rises nearly 5× (125.5 → 604.6 µs), concentrated almost entirely in the highest-load bucket
  (>20k events/s).
- Mean rises ~36% (75.2 → 102.3 µs), tracking P90 rather than P50: the distribution is right-skewed,
  so mean latency is not a substitute for the median or tail percentiles.
- The paper notes Classic latency degrades with load; a pre-window at post-window activity would
  likely be slower, so the comparison is conservative.

### 4.4 Microburst case study

The busiest one-second interval outside the 08:00 UTC expiry was **25 Aug 2026 02:41:28 UTC**:

- **23,836** order-entry requests in one second; mean **23.8 requests/ms**.
- Densest millisecond: **295 requests** (~12.4× the mean).
- A **4.5 ms** interval starting 353.0 ms into the second contained **691 requests**.
- During the burst: median **609 µs** vs **79 µs** baseline; longest single round trip **798 µs**
  (~10× baseline); microburst P99 **775 µs**, within 3% of the maximum.
- The backlog drained and latency returned to baseline within **2 ms**.

This is the strongest public evidence for bounded tail latency: even the worst observed burst is
sub-millisecond and recovers in ~2 ms. It is *not* a P99.9 percentile, but it bounds the worst
observed microburst in the study.

### 4.5 MMP pre-margin latency effect

New-order median latency with and without MMP pre-margining (paper Table 5; mass quotes excluded
because options mass quotes must have MMP enabled):

| Instrument class | New MMP orders | Non-MMP orders | MMP median (µs) | Non-MMP median (µs) | Δ (µs) |
|---|---:|---:|---:|---:|---:|
| Perpetual futures | 37,181,947 | 308,934,190 | 63.1 | 87.0 | −23.9 |
| Dated futures | 84,700,908 | 72,402,250 | 68.5 | 88.9 | −20.4 |
| Options | 5,373,086 | 82,310 | 72.1 | 87.9 | −15.8 |

MMP orders are **16–24 µs faster** at the median (18–28% of the non-MMP median, by instrument
class), consistent with removing per-request risk processing from the critical path. The paper is
careful about causality: MMP usage is concentrated among sophisticated participants who may also
have better software/networking, and options market structure complicates the comparison (rate
limits encourage continuous mass quoting, which requires MMP). The result is strongly suggestive,
not a clean randomized experiment.

### 4.6 Public market data vs private confirmations

Using the same Corvil clock for public (outbound multicast L3) and private (gateway response)
timestamps, across **1,978,446,430 matched events** in the post window:

| Message class | Count | P1 (µs) | P25 (µs) | P50 (µs) | P75 (µs) | P99 (µs) | Public first |
|---|---:|---:|---:|---:|---:|---:|---:|
| New order | 451,341,698 | −5.49 | −3.62 | −2.96 | −2.23 | +4.66 | 95.0% |
| Cancel | 447,281,812 | −5.44 | −3.28 | −2.57 | −1.83 | +5.47 | 93.4% |
| Amend | 175,349,307 | −5.35 | −3.61 | −3.03 | −2.37 | +4.23 | 95.9% |
| Mass quote | 904,473,613 | −5.09 | −2.95 | −1.66 | +2.12 | +22.20 | 63.6% |
| All matched | 1,978,446,430 | −5.29 | −3.30 | −2.47 | −0.95 | +14.69 | 80.3% |

Negative values mean the public update crossed its tap before the private response. In aggregate,
public book updates usually reach the wire **~2.5 µs before** the private confirmation. Mass quotes
behave differently with size: up to 10 legs, public updates lead 88–94% of the time (medians −3.20 to
−2.44 µs); at 11–20 legs public leads only 40.2% (median +1.08 µs); at 21–40 legs public trails in
89.7% of cases (median +4.79 µs). This is consistent with larger mass quotes generating more public
leg messages and fan-out work than the private confirmation path.

Deribit also notes that public/private ordering changes incentives: public-first reduces the value
of "canary orders" that try to learn information early, but it can give the trading party less time
to hedge before the trade is reflected in the hedge market. The paper leaves a fill-only analysis
for future work.

### 4.7 A/B gateway symmetry and message amplification

- Order entry was served by **8 gateways in 4 redundant pairs** during the study window (BTC, ETH,
  Tier 2, Tier 3; current docs list 5 pairs after adding RWA). The A and B sides are configured
  identically and presented as interchangeable.
- A/B symmetry (144 hourly buckets per side, pooling the four pairs):

| Metric | A (µs) | B (µs) | A − B (µs) | 95% CI (µs) |
|---|---:|---:|---:|---:|
| P50 | 76.02 | 75.60 | +0.42 | [+0.25, +0.59] |
| P90 | 106.34 | 105.19 | +1.15 | [+0.77, +1.53] |
| P99 | 254.71 | 248.01 | +6.70 | [−1.63, +15.03] |

The small median/P90 difference is statistically visible but tiny; the P99 confidence interval
includes zero. The paper concludes the two sides deliver effectively equivalent latency.

- Outbound/inbound message amplification: the private response component is almost exactly **1.010**
  outbound messages per inbound request; public L3 market-data updates dominate outbound volume.
  Every book update is published from redundant A and B market-data gateways; the two agree to
  within **0.04%** once duplicate captures are removed. Snapshot/recovery channels and periodic
  reference data are excluded from that ratio.

### 4.8 What about P99.9 / P999?

Public Deribit/Coinbase material reports **P50/P90/P99** and the microburst maximum. I did not find a
published P99.9 or P99.99 table, figure or value for Starbase in the paper, Insights post, docs,
Coinbase launch blog or Deribit support pages as of 2026-12-21. The closest public tail evidence is:

- hourly P99 stable in a **180–420 µs** band;
- P99 **379.8 µs** in the matched-load minute (vs 716.7 ms Classic);
- P99 **604.6 µs** in the >20k events/s one-second load bucket;
- microburst P99 **775 µs**, max **798 µs**, with recovery within **2 ms**.

Those numbers indicate a tightly bounded tail, but they are not a P99.9 percentile. Deribit's paper
lists extending microburst analysis and transaction-complexity latency analysis as future work, and
the connectivity docs state per-hop latency breakdowns are not published yet. A P99.9/P999 claim
should therefore be labeled **unverified** until Deribit publishes it or a passive-tap dataset
includes that quantile.

## 5. Architecture and latency solution

### 5.1 Physical infrastructure, location and connectivity

- **Location:** dedicated physical hardware in **Equinix LD4, Slough (UK)**. Deribit's docs state
  that none of its infrastructure is deployed in the cloud.
- **Access:** Starbase is reachable only via **hosted colocation in LD4**, **cross-connect in LD4**
  or **AWS PrivateLink**; there is **no public-internet access**. AWS eu-west-2 (London) and
  ap-northeast-1 (Tokyo) are reachable, but both have higher latency than direct LD4. A server in
  Tokyo still has to reach the matching engine in London and cannot match LD4 round-trip latency.
- **Colocation/cross-connect:** colo servers are limited to 2U, enterprise datacenter hardware,
  redundant PSU, 2×10G SFP+ plus 2×1G RJ45 ports, active-passive bonds (no LACP), 10G single-mode
  LR LC-LC OS2 fiber for cross-connects, redundant diverse paths (north/south through separate
  IDFs/MDFs/MMRs), no client switches/firewalls. Deribit supplies equal-length 10G twinax cables for
  colo customers.
- **Equalization caveat:** the paper says participant cross-connects are equalized to a common fiber
  length *within LD4* (not across the wider Slough campus) and hosted colocation is equalized in
  the same manner. A Deribit support FAQ also states that cross-connect latency depends on distance
  to the MMR and that cross-connect vs hosted solutions are not harmonized at this time. So physical
  distance/fairness is improved but not perfectly uniform, especially across the wider campus.
- **Clocks:** all Starbase infrastructure is synchronized with **PTP**; Corvil's passive taps use
  hardware nanosecond timestamps on a common clock.

### 5.2 Protocol and data path

| Interface | Transport | Role / latency characteristic |
|---|---|---|
| Starbase SBE order entry | TCP | Lowest-latency order entry: place/amend/cancel, mass quotes, MMP/SMP; direct to matching engine; no layering over FIX/WebSocket |
| Starbase SBE market data | UDP multicast | L3 market-by-order incremental + snapshot; A/B twins; retransmit via UDP unicast + UDP return; batched packets; lowest-latency book reconstruction |
| Starbase FIX Drop Copy | TCP (FIX 5.0 SP2) | Account-wide order/trade audit trail across gateways; reconciliation; not the primary order-entry path |
| Starbase REST | plain HTTP | Utility endpoints (order snapshot, purge, reference data); not primary execution/live order-state path |
| Classic WebSocket/FIX/REST | TCP | Feature-rich classic APIs; separate credentials/sessions; not wire/behaviour-compatible with SBE; higher latency/queueing |

Key details:

- **No TLS** on Starbase traffic (SBE order entry, multicast, REST, FIX Drop Copy): all Starbase
  services are private-only (colo/cross-connect/AWS PrivateLink), and Deribit explicitly says
  skipping TLS keeps latency lower. IPv4 only; IPv6, HTTP/3 and QUIC are not supported.
- **No layering:** SBE order entry and SBE market data talk directly to the matching engine and are
  not built on top of FIX/WebSocket internals (nor vice versa).
- **Order entry and market data are separate paths.** Market data is generated independently from
  private responses; the paper timestamps them separately and compares them on the same Corvil
  clock.
- **L3 market-by-order feed:** every matching-engine event affecting the book is reflected,
  including an add followed immediately by a delete; there is no aggregated L2 feed. A single UDP
  packet can contain multiple messages; each gateway publishes from a single event-loop thread, so
  sequence numbers within a channel are strictly increasing and monotonic.
- **A/B redundancy:** multicast channels have A/B twins; docs recommend subscribing to both A and B
  incremental and snapshot feeds for every traded product group. (The multicast docs also note the
  network sends from the active switch and switches to the secondary on failover; clients should
  still subscribe to both.)
- **FIX Drop Copy** is account-wide and cross-gateway; SBE order-entry sessions are session-scoped.
  Open Starbase orders are not visible through classic `private/get_open_orders*` or private order
  subscriptions; use the SBE session, Starbase REST order snapshot or FIX Drop Copy. Deribit's UI
  refreshes open orders/pre-trade risk only every 10 seconds because the UI feed cannot keep up with
  the matching engine; live order state must come from the low-latency interfaces.
- **Recommended production architecture** (Deribit docs): subscribe to both A and B incremental and
  snapshot multicast feeds; reconstruct the L3 book locally; connect to both A and B order-entry
  gateways for each product group; load-balance order flow across A/B with automatic failover;
  consume FIX Drop Copy independently and persist Execution Reports; keep slower control-plane
  functions, analytics and long-term storage outside the critical execution path.

### 5.3 Gateway, sequencing and scaling architecture

- **Hot-hot A/B pairs:** each gateway pair is fully active on both sides (neither is a standby).
  Rate limits on A and B are independent; a 100 req/s per-gateway limit becomes 200 req/s per pair.
  Clients may keep one connection per API key per gateway instance and can connect to all gateway
  pairs simultaneously (5 pairs → up to 10 connections per API key).
- **Order-book ownership:** each gateway pair owns a set of order books; all order books for the
  same underlying asset always live on the same gateway pair so MMP and implied matching are atomic.
  In the study window there were four pairs (BTC, ETH, Tier 2, Tier 3); current docs add RWA as a
  fifth pair. The paper's post-window analysis pools the four pairs; the A/B symmetry test covers
  those four.
- **Single inbound event-loop thread per gateway:** all sessions connected to a gateway share one
  inbound event-loop thread; requests from every session are processed sequentially, in receipt
  order. This is a strong fairness/determinism choice: no per-session worker pool reordering work
  within a gateway.
- **Single sequencing stream:** accepted requests from both Classic and Starbase paths are
  serialized onto a **single sequencing stream** that delivers a total order of events to the
  Starbase matching engine. The paper explicitly says this in its system-architecture description.
- **Failover/sequence resets:** weekly SBE sequence resets are staggered by side (A ≈ 11:55 US
  Central, B ≈ 12:00 US Central); a client connected to both sides keeps one live session through
  the reset by reconnecting to A before B resets. Single-side failure should be transparent if the
  client is connected to both and implements failover. Cross-session amend/cancel acknowledgements
  are duplicated with shared identifiers and must be deduped; fills stay on the submitting session.

### 5.4 Deterministic engine and risk offload

**Deterministic matching path.** Starbase is described as a deterministic, low-latency system with
order entry and market data on dedicated paths and fewer processing steps. The matching engine is
the single ordering point for accepted requests. The paper's explanation of the results is that
Starbase removed large sources of queueing and scheduling variability present in the Classic stack.

**MMP pre-margin / risk bypass.** This is the clearest specific mechanism with a measured latency
delta:

- Ordinarily, a pre-trade risk check evaluates the exposure an order would add against portfolio
  collateral on arrival, sitting between request and response.
- Under MMP pre-margining, a portfolio's worst-case immediate exposure is bounded ahead of time:
  a single execution can fill at most **twice the group's Max Quote Quantity (MQQ)**, so an initial
  margin hold sized to that bound is placed when quotes/MMP config are set. (MQQ is configured per
  index/MMP group and enforced per side per order book.) The arriving order is already
  collateralized.
- The bypass requires **Quantity Limit ≤ Max Quote Quantity** in the MMP configuration; otherwise
  MMP-tagged flow still goes through the risk engine.
- MMP-tagged orders and mass quotes (mass quotes are MMP by default) go **straight from the gateway
  to the matching engine**, skipping the risk module. The bypass applies whether the order makes or
  takes, and is independent of the speed bump (on speed-bumped instruments an aggressing order is
  still made pending for the speed-bump duration).
- When MMP limits are breached, MMP atomically cancels the group's orders and freezes quoting for
  the configured duration (the docs' example is a 1-second freeze); the margin engine recalculates
  IM after fills and communicates the update to Starbase.
- Observed effect: 16–24 µs lower median for MMP orders (Table in §4.5), plus reduced load on the
  risk and margin engines.

This is a concrete example of the broader principle: **remove per-request work from the matching
critical path by bounding and pre-collateralizing risk rather than checking it on every order**.

**Shared Coinbase execution-platform context (not Deribit-specific disclosure).** Coinbase's
12 Aug 2026 launch blog says Deribit's new engine is on the same core execution infrastructure as
Coinbase International Exchange. Coinbase's April 2026 exchange-platform talk [13] describes the
engineering philosophy for that shared platform:

- **Determinism:** put all order handling in **one thread on one CPU core**, not reordering work;
  everything is asynchronous message passing; input log + live state determines output.
- **Durability via Raft, not a database in the hot path:** a 5-node Raft cluster (rather than 3 in
  the cloud), quorum persistence, strongly consistent in-memory replicas that stream updates and
  serve reads in microseconds; gateways are stateless "dumb, fat, fast pipes" with rate limiting
  and no business logic.
- **No multi-AZ in the hot path:** place the tightly coupled Raft/matching nodes close together
  (cluster placement groups); cross-AZ round trips are milliseconds and turn every message into a
  latency outage. Keep DR/region failure recovery separate and exercised with clients.
- **Hot-path discipline:** avoid blocking; avoid allocation on the order path (preallocated buffers,
  off-heap SBE structs, no GC pauses); pin the hot thread to a core, move interrupts off it, busy
  spin; avoid unbounded data/compute and unbounded loops ("that is how you get pathological
  P99.999s"); use indexed access/HashMaps, pagination/continuations for large work; rate-limit and
  remove economically irrelevant traffic; replay to find the single-thread red line (the talk cites
  ~300k as a red line and production cloud spikes to six figures of TPS with P99 < 1 ms).
- The AWS case study [14] adds that Coinbase International Exchange runs on EC2 z1d instances with
  NVMe, cluster placement groups and Aurora for non-hot-path data, with Raft-based trading logic.
  Note the deployment difference: Coinbase International Exchange is cloud/AWS Tokyo; Deribit
  Starbase is dedicated physical hardware in LD4. The software/engineering principles are shared;
  the physical deployment is not identical. Deribit's public Starbase material does not state its
  engine language, hardware, kernel tuning, replication topology or per-hop latency, so the shared
  platform talk should be treated as corroborating context, not a Deribit specification.

### 5.5 Queueing, fairness and the 10 ms speed bump

- **FIFO fairness:** the March 2026 announcement says Starbase assigns priority FIFO much sooner
  than Classic and equalizes cable lengths/network hops within LD4 to give colocated and
  cross-connected traders identical access speeds (subject to the equalization caveat in §5.1).
- **Speed bump:** a fixed-length **10 ms** delay on aggressing orders/quotes in derivatives. The
  paper describes the post-window rule as applying to derivatives with an exemption for perpetuals
  on BTC, ETH, SOL, XRP and HYPE. Current docs (accessed 2026-12-21) reflect later policy changes:
  10 ms applies to all instruments except **non-linear BTC and ETH perpetuals**; linear SOL/XRP/HYPE
  perps were added on 17 Sep 2026 and linear BTC/ETH perps on 23 Sep 2026. The exemption set is
  therefore policy-dependent and changed after the paper's study window.
- **Mechanics:** an aggressive order/quote (one that would immediately match) is made pending for
  the fixed 10 ms duration before entering the book. Pending orders/quotes are held in a FIFO queue;
  timing jitter does not let pending orders overtake each other. Cancellations are never speed
  bumped; block trades, block RFQ trades and position moves are never speed bumped. Amendments to
  aggressing orders/quotes are handled per the docs' table (e.g., resting order amended to aggress
  is removed from the book and made pending; pending order amended to aggress is rejected with
  `SPEED_BUMPED`). The `NewOrderResponse` is sent immediately with `orderState = 4` (queued); an
  unsolicited `OrderPlaced` follows once the speed-bump period expires and the order enters the
  book.
- **Why it exists:** to protect liquidity providers from sub-millisecond latency arbitrage and let
  them quote tighter/deeper while the market transitions from sub-second to sub-millisecond. It is
  a **market-structure/fairness choice**, not a way to make aggressive execution faster.
- **Measurement caveat:** because the gateway responds to an aggressing order upon entry to the
  speed bump, request–response latency understates end-to-end execution latency for the small
  fraction of orders that trade. In the post window, only **0.27%** of order-entry requests that can
  mutate book state resulted in a trade; the highest-trade instruments were the exempt perps.

### 5.6 Market data and public/private ordering

- Market data is a separate L3 multicast path; every book update is published from redundant A and B
  market-data gateways (agreement within 0.04% after duplicate removal in the paper).
- Public updates usually reach the wire before private confirmations (~2.5 µs median), which the
  paper argues reduces the incentive for canary orders. The cost is that the trading party may see
  the private confirmation slightly after the public update, reducing hedging time; the paper
  considers this an open market-quality question and says a fill-only analysis is needed.
- Mass quotes with many legs reverse the ordering because the public fan-out is larger than the
  private confirmation. This is a useful warning for any L3 feed design: per-event public fan-out
  cost grows with leg count and can become the tail driver.
- The docs recommend subscribing to both A/B incremental and snapshot channels, reconstructing the
  book locally, sorting by `sortOrderId` (not message sequence or transaction time), and keeping
  slower control-plane/reference/analytics functions off the critical path.

## 6. Measurement methodology and why the numbers are credible

The paper's methodology is a model for any exchange latency investigation:

- **Passive optical taps + Corvil:** optical taps mirror order-entry and market-data links to an
  out-of-band Corvil aggregation appliance that timestamps captures in hardware at nanosecond
  resolution. The measurement path cannot add latency or exert backpressure on production traffic.
- **Timestamp definitions:** (1) inbound request on the Starbase order-entry path right before the
  gateway; (2) matching-engine timestamp at order-book entry; (3) outbound response on the link
  after the gateway; (4) outbound multicast L3 market data after the market-data gateway. Timestamps
  1, 3 and 4 share the Corvil clock; PTP synchronizes Starbase infrastructure. Classic timestamps
  (′1, ′3, ′4) are software timestamps from separate systems and are not nanosecond-comparable;
  Classic latency is measured inside the application stack and is a lower bound.
- **Scope:** the measured latency is **exchange-side**, from just before the gateway to just after
  the gateway. It excludes the participant's access/network path to the exchange. It also excludes
  post-response execution for aggressing orders held in the speed bump, and does not measure
  settlement, margin-engine or risk-engine latency outside the critical path.
- **Study design:** six pre days ending 9 hours before go-live, six post days starting ~10 days
  after go-live (excluding transition/mixed-routing days); ~4× higher post volume; matched cohort
  analysis to address early-adopter bias; matched-load minute comparison; one-second load buckets
  over two high-volume days; microburst case study; A/B gateway symmetry test; public/private timing
  comparison over 1.978B matched events.
- **Stated limitations:** different measurement points pre/post (Classic software vs Corvil
  wire-to-wire), post-window over-representation of early adopters, no direct measurement of
  market-quality outcomes (spreads, depth, fill rates, implementation shortfall), and public/private
  timing comparison limited to the post window. The paper says linking latency to market outcomes
  and analyzing transaction complexity/microbursts globally are future work.

This combination of passive wire capture, PTP, long windows, load-matched comparisons and explicit
bias discussion is why the published numbers are more credible than a vendor microbenchmark or a
single median figure.

## 7. Why the tails are controlled: synthesis

The published evidence supports the following causal picture. The relative contributions are not
individually quantified except for MMP pre-margin and A/B symmetry; the rest is the paper's
interpretation plus the documented architecture.

| Mechanism | Published evidence | Effect on tail |
|---|---|---|
| **Risk off the critical path** (MMP pre-margin/risk bypass) | MMP orders 16–24 µs faster at median; risk bypass sends MMP-tagged orders/mass quotes straight to matching engine; worst-case exposure bounded by 2× MQQ with pre-held IM | Removes variable per-request risk/margin work and queueing from the request–response path; reduces risk/margin engine load |
| **Separate dedicated gateway/market-data stack** | SBE order entry TCP + L3 UDP multicast; no layering on FIX/WebSocket; dedicated LD4 hardware; no cloud in path; no TLS on private links | Removes Classic multi-node gateway/load-balancer/Erlang/session queueing and parsing/serialization overhead; lower, more predictable baseline |
| **Single event-loop thread per gateway + single sequencing stream** | All sessions on a gateway processed sequentially in receipt order; accepted requests serialized onto one stream to the engine; FIFO | Avoids per-session worker reordering/queueing and lock contention within a gateway; deterministic total order |
| **Deterministic engine and bounded hot-path work** | Paper: deterministic low-latency system with fewer processing steps; Coinbase shared-platform context: one thread on one pinned core, no DB in hot path, no allocation/GC on order path, bounded loops/indexed access, rate limits | Removes scheduling jitter, GC/allocation pauses, unbounded scans and lock waits that create P99/P99.999 outliers |
| **Hot-hot A/B gateways and A/B feeds** | Both A and B active; independent rate limits; A/B latency difference 0.42 µs P50 / 1.15 µs P90 / P99 CI includes zero; A/B feeds agree within 0.04% | Redundancy and extra capacity without a standby penalty; client can load-balance/fail over |
| **Physical locality and fairness** | LD4 colocation, equal-length colo cables, paper says cross-connects equalized within LD4; PTP clocks; 10 ms speed bump with FIFO pending queue | Reduces network spread and latency races; protects market makers from sub-ms pick-offs; note cross-connect/MMR distance caveat |
| **Measurement-driven operations** | Corvil passive taps/PTP, six-day windows, load bands, microburst case study, matched cohort/minute, A/B test | Makes tail behaviour visible and verifiable; prevents optimizing only the median or a synthetic benchmark |
| **Product segmentation** | Classic API remains for feature breadth; Starbase for speed/predictability; incremental migration | Allows the hot path to be narrow and predictable instead of carrying every feature/session behavior on the critical path |

The tail numbers line up with this picture: median is stable under load (+10% across 0–>20k
events/s), P90 rises modestly (+32%), and P99 widens mainly in the highest load bucket (125.5 →
604.6 µs) while remaining sub-millisecond. In the worst microburst, P99 775 µs is within 3% of the
798 µs maximum, and recovery is ~2 ms. The distribution is still right-skewed (mean tracks P90), so
the system has not eliminated tail widening entirely; it has bounded and shortened it dramatically
compared with Classic.

**What is *not* claimed here:** the paper does not publish a P99.9 percentile, per-hop latency
breakdown, engine hardware/kernel details, or the exact replication/consensus path for Starbase.
The Coinbase shared-platform talk's single-threaded pinned-core/Raft-5/no-multi-AZ details are
consistent with the architecture and likely explain much of the determinism, but they are not a
published Deribit Starbase specification. Treat those as corroborating context.

## 8. Open questions and things not disclosed

1. **P99.9 / P99.99 and full tail distribution:** not published; only P50/P90/P99 and the microburst
   P99/max are public. Need continuous passive-tap histograms and worst-second/microburst analysis
   to verify P999.
2. **Per-hop latency breakdown:** network, gateway decode, sequencing, matching engine, response
   encoding and market-data path contributions are not published yet. Deribit says Corvil
   monitoring is being deployed in LD4 to produce these figures.
3. **Engine implementation and tuning:** language/runtime, CPU model, core pinning, hyper-threading,
   NIC/kernel bypass, GC/allocation strategy, queue depths and backpressure/admission policy are not
   disclosed in the Starbase paper/docs. Coinbase's shared-platform talk gives principles, not a
   Deribit bill of materials.
4. **Replication/consensus path:** whether/how Starbase replicates the sequencing stream and
   whether consensus is on the response critical path is not stated in Deribit's public Starbase
   material. Coinbase International Exchange's shared-platform talk describes a 5-node Raft cluster;
   do not assume the exact topology transfers to LD4 Starbase.
5. **Failover and recovery latency:** hot-hot A/B and staggered weekly sequence resets are
   documented, but gateway/feed failover time, packet-loss recovery time, ledger/replay recovery and
   behaviour under exchange-side failures are not quantified.
6. **End-to-end execution latency for aggressing orders:** request–response excludes post-response
   speed-bump execution for the 0.27% of requests that trade; a full trade-lifecycle measurement is
   still needed.
7. **Market-quality outcomes:** the paper explicitly does not measure spreads, depth, fill rates or
   implementation shortfall; lower latency/variance is a plausible channel, not a proven outcome.
8. **Speed-bump policy and exemption effects:** the exemption set changed after the study window
   (Sep 2026), and the net effect on execution latency, spreads and depth over time is still being
   evaluated.
9. **Physical equalization:** paper says cross-connects are equalized within LD4 (not wider Slough
   campus); support FAQ says cross-connect latency still depends on distance to the MMR and
   cross-connect vs hosted are not harmonized at this time. Fairness claims should be read with
   that caveat.
10. **Measurement comparability:** Classic software timestamps vs Starbase Corvil wire-to-wire, and
    early-adopter composition in the post window, limit direct causal attribution; the matched
    cohort and matched-load analyses mitigate but do not eliminate this.

## 9. Applicability to Matchengine Raft

### 9.1 Our current position

Matchengine Raft is a different system from Deribit Starbase:

- We use OpenRaft consensus with a durable WAL/snapshot, separate spot/perp/options ledgers,
  an order BFF, gRPC/HTTP edges and a separate Aeron/NATS market-data service on Kubernetes.
- Our own benchmarks in [`PERFORMANCE.md`](./PERFORMANCE.md) show the gap is mostly outside the
  in-memory book: the four-node no-fsync cluster does ~114k writes/s at 512 in-flight with **P99
  5.76 ms**, and durable single-node writes show **P50/P99 3.9/5.0 ms**; in-process order-book
  operations are tens to hundreds of microseconds and option apply p99 is single-digit microseconds.
  The dominant tail contributors are consensus/transport, HTTP/JSON, WAL/durability, ledger/outbox
  and Kubernetes scheduling — not the matching loop alone.
- Our recent `#62f` work (gRPC keepalive/timeouts, channel eviction, leader rediscovery, backoff and
  warning throttling) already addresses one class of tail/variance source: stale or half-open
  connections during rolling updates. Deribit's hot-hot A/B gateways and connection discipline are
  the same reliability principle at a more extreme latency target.

Deribit's 76 µs is an **exchange-side wire-to-wire** measurement from just before its gateway to
just after its gateway, with matching already on the Starbase engine in both pre/post windows. It
does not include the client's network or (for aggressing trades) speed-bump execution. Our
millisecond-class Raft/ledger numbers and Deribit's 76 µs should not be presented as a like-for-like
comparison; the useful comparison is **per-hop budget and tail shape**.

### 9.2 Transferable ideas

| Deribit mechanism | Why it helps | Matchengine applicability | Notes |
|---|---|---|---|
| Passive wire-to-wire measurement + PTP + Corvil | Measures what participants actually experience; separates gateway/engine/network; exposes microbursts | **Adopt** (start with passive/eBPF/hardware timestamps and PTP or tightly bounded clock sync; extend `PERFORMANCE.md` methodology) | Do not claim P99.9 until measured; publish P50/P90/P99/P99.9/max by load band |
| Remove risk/margin from matching critical path (MMP pre-margin/risk bypass) | Removes variable per-request work and risk-engine queueing | **Adopt/adapt** (review BFF/ledger/risk hops; pre-margin/async risk for market makers where product allows) | Requires margin model/hold semantics; our engine already holds no balances, but ledger/BFF/risk path still adds hops |
| Stateless/dumb-fast gateways + single sequencing point | Avoids business logic/state in edge; gives total order and determinism | **Adopt/adapt** (keep BFF/edge minimal on hot path; Raft log is our sequencer; avoid extra service hops on order entry) | Our BFF is stateless by design; review risk/validation/ledger calls on the critical path |
| Single-threaded deterministic core, pinned core, bounded work, no hot-path allocation/GC | Removes scheduling jitter, allocator pauses, unbounded scans and lock waits | **Adopt/adapt** (low-latency deployment profile: pin/isolate hot core, preallocate buffers, bound loops/collections, indexed lookups, pagination/continuations) | We already have allocation gates and bounded read pages; extend to Raft/engine hot path and low-latency profile |
| Binary protocol (SBE) over TCP; no JSON/TLS on private low-latency path | Lower parse/encode/serialization overhead and fewer copies | **Evaluate/adapt** (SBE/protobuf binary order-entry edge for latency-sensitive flow; keep TLS on public/cloud paths; measure first) | Security/compliance and compatibility trade-offs; Classic/JSON remains for breadth |
| L3 market-by-order UDP multicast, A/B feeds, snapshot/incremental/retransmit | Lowest-latency book reconstruction; scales fan-out; redundancy | **Adapt** (we already have Aeron/NATS; evaluate L3 incremental/A/B feeds for latency-sensitive consumers and separate public market-data path from private confirmations) | Measure public/private ordering and mass-quote fan-out effects |
| Hot-hot A/B gateways/feeds with independent rate limits and failover | No standby penalty; capacity and resilience; smooth failover | **Adopt** (gateway/edge A/B, connection pinning, leader rediscovery, keepalive/backoff) | Our `#62f` keepalive/eviction is foundational; extend to active/active edge if needed |
| 10 ms speed bump + FIFO pending queue | Protects market makers from sub-ms latency races; enables tighter/deeper quotes | **Evaluate as market design** | Not a pure latency win for aggressors; needs spread/depth/fill analysis and product/regulatory review |
| Dedicated LD4 hardware, colocation/cross-connect, no cloud in hot path | Eliminates cloud/virtualization/network jitter and gives physical fairness | **Not transferable for core cloud-native platform; possible low-latency deployment profile** | Could offer a private/colocated gateway/region profile; do not assume cloud can match 76 µs |
| 5-node in-region Raft, no multi-AZ in hot path | Consensus latency stays in microseconds/low milliseconds; 5 voters tolerate 2 failures | **Evaluate** | Trade-off against multi-AZ/region-failure requirements; our `VOTER_SIZING.md` / `RAFT_3NODE_COMPARISON.md` and deployment contracts govern |
| Product segmentation (Classic breadth vs Starbase speed) | Keeps the hot path narrow and predictable | **Adapt** (separate latency-sensitive API/edge from broad REST/WebSocket/console features) | Avoid forcing every feature onto the hot path; keep slow control plane out |
| Rate limits, bounded queues, load shedding, replay red-line testing | Prevents economically irrelevant traffic and unbounded queues from creating pathological tails | **Adopt** | We already have admission limits/rate limits in places; add tail/load-band SLO tests |

### 9.3 Recommended next steps

1. **Measure before optimizing.** Add an exchange-side latency study in the style of the paper:
   define timestamps at edge ingress, sequencing/Raft commit, engine apply, response egress and
   market-data publish; use PTP or bounded clock sync and passive capture/eBPF/hardware timestamps;
   report P50/P90/P99/P99.9/max by one-second load buckets, plus microburst case studies. Extend the
   existing `docs/PERFORMANCE.md` harness rather than building a parallel benchmark suite.
2. **Produce a per-hop latency budget.** Break down our order-entry path (client/edge → BFF →
   ledger/outbox → Raft commit → engine apply → response; and public market-data publish). Our
   current e2e P99 is milliseconds; identify how much is consensus, WAL/fsync, HTTP/JSON, ledger
   serialization, queueing and deployment scheduling. This will show whether the next win is
   transport, durability mode, batching, or edge/risk removal.
3. **Take risk and slow control plane off the critical path.** Audit every validation/risk/ledger
   call on the order-entry path. Where product semantics allow, adopt pre-margin/MMP-like holds so
   eligible flow does not wait on per-request risk; keep console, analytics, long-term storage and
   non-urgent queries off the hot path.
4. **Build a low-latency deployment profile.** Pin/isolate the hot core, move interrupts off it,
   preallocate hot-path buffers, avoid allocation/GC and unbounded loops, keep Raft voters in a
   tight placement group/same zone where the durability contract allows, and avoid cross-zone hops
   in the hot path. Keep multi-AZ/DR as an explicit, tested trade-off rather than an accidental
   latency cost.
5. **Offer a binary/direct path for latency-sensitive flow.** Evaluate SBE/protobuf order entry and
   compact binary market data for market makers; keep JSON/REST/WebSocket for breadth. Consider
   private/colocated connectivity and no-TLS private paths only within a clear security model.
6. **Make market data a first-class low-latency path.** Evaluate L3 incremental multicast/Aeron with
   A/B feeds, sequence-gap recovery, public/private ordering measurement and separate control-plane
   publication; keep bounded queues and explicit GAP/backpressure semantics.
7. **Institutionalize tail testing.** Add matched-load comparisons, microburst replays, A/B
   symmetry checks, cohort-style analysis and a P99.9/max regression gate to CI/benchmarks; treat
   unbounded loops, allocations and cross-zone calls as tail regressions.
8. **Treat speed bump/MMP as product experiments.** If evaluating a speed bump or MMP-like
   protection, measure spreads, depth, fill rates and implementation shortfall, not just latency;
   do not assume a speed bump improves aggressive execution latency.

## 10. Conclusion

Deribit's Starbase is the clearest public example of an exchange rebuilding its order-entry and
matching stack for **microsecond-level, predictable** latency. The published study is unusually
credible for a venue: passive Corvil wire taps, PTP clocks, six-day pre/post windows with 4× higher
post volume, a matched market-maker cohort, a matched-load minute, one-second load bands, a
microburst case study and an A/B gateway symmetry test. The result is a dramatic reduction in both
median and tail latency (P50 4.8 ms → 76 µs; P90 26.8 ms → 106 µs; P99 113 ms → 234 µs; P99 band
80–600 ms → 180–420 µs) and a bounded worst microburst (max 798 µs, recovery within 2 ms).

The solution is a stack of choices rather than a single trick: dedicated physical LD4
infrastructure and private paths, SBE/TCP order entry and L3/UDP multicast market data, hot-hot A/B
gateways and feeds, single event-loop gateways and a single sequencing stream, deterministic
single-threaded hot-path engineering, MMP pre-margin/risk bypass, FIFO fairness and a 10 ms speed
bump, and continuous passive measurement. The paper's own scope caveat matters: in the pre-window,
matching already ran on the Starbase engine, so the measured 4.8 ms → 76 µs gain is primarily the
order-entry/gateway migration and removal of Classic stack queueing/risk/session overhead, not the
matching engine alone.

For Matchengine Raft, the transferable agenda is clear: **measure the full path with wire-quality
timestamps, find and remove queueing/blocking/risk from the hot path, make hot-path work
deterministic and bounded, separate slow control-plane work from execution, and test tails under
realistic load and microbursts.** Bare-metal LD4 colocation, no-TLS private links, a 10 ms speed
bump and an in-region 5-node Raft topology are deployment/product decisions that must be evaluated
against our own security, availability and durability contracts, not copied blindly. Finally,
Deribit has not published P99.9/P99.99, per-hop breakdowns or engine internals; treat a P999 claim
as unverified until we can measure it ourselves or Deribit publishes the data.

## 11. References

1. Deribit by Coinbase, *Starbase: Technical Excellence in Cryptocurrency Markets* / *Measuring the
   latency impact of an order entry and matching engine migration: evidence from Deribit's
   Starbase*, August 2026. <https://statics.deribit.com/files/starbase-technical-performance.pdf>
2. Deribit Insights, *Deribit's New Matching Engine: From Milliseconds to Microseconds*, 21 Sep
   2026. <https://insights.deribit.com/exchange-updates/deribits-new-matching-engine-from-milliseconds-to-microseconds/>
3. Deribit Insights, *Starbase: A New Era of High-Performance Trading on Deribit*, 12 Mar 2026.
   <https://insights.deribit.com/exchange-updates/starbase-a-new-era-of-high-performance-trading-on-deribit/>
4. Coinbase, *Coinbase launches a new matching engine, upgrading its derivatives platform with
   ultra-low latency and deep liquidity*, 12 Aug 2026.
   <https://www.coinbase.com/blog/coinbase-launches-a-new-matching-engine>
5. Deribit docs, *Starbase API Overview*.
   <https://docs.deribit.com/starbase/overview>
6. Deribit docs, *Starbase — Infrastructure, Connectivity & Best Practices*.
   <https://docs.deribit.com/starbase/connectivity-best-practices>
7. Deribit docs, *Starbase Gateway Connectivity*.
   <https://docs.deribit.com/starbase/gateway-connectivity>
8. Deribit docs, *Starbase Multicast Channels*.
   <https://docs.deribit.com/starbase/multicast-channels>
9. Deribit docs, *Risk Bypass* and *Market Maker Protection*.
   <https://docs.deribit.com/starbase/risk-bypass> ·
   <https://docs.deribit.com/starbase/mmp>
10. Deribit docs, *Speed Bumps* and *Placing a New Order*.
    <https://docs.deribit.com/starbase/speed-bumps> ·
    <https://docs.deribit.com/starbase/placing-new-order>
11. Deribit docs, *Order Management Best Practices*.
    <https://docs.deribit.com/articles/order-management-best-practices>
12. Deribit Support, *Server Infrastructure*, updated 2026-12-17.
    <https://support.deribit.com/hc/en-us/articles/25944617582877-Server-Infrastructure>
13. Frank Yu (Coinbase), *How to Build an Exchange: Sub Millisecond Response Times and 24/7 Uptimes
    in the Cloud*, InfoQ, 23 Apr 2026.
    <https://www.infoq.com/presentations/exchange-systems-cloud/>
14. AWS, *Coinbase Launches an Ultra-Low-Latency Cryptocurrency Exchange on AWS*.
    <https://aws.amazon.com/solutions/case-studies/coinbase-cryptocurrency-exchange-case-study/>
15. Pico, *Measuring the latency impact of an order entry and matching engine migration: evidence
    from Deribit's Starbase*, 19 Nov 2026.
    <https://www.pico.net/resources/measuring-the-latency-impact-of-an-order-entry-and-matching-engine-migration-evidence-from-deribits-starbase/>

Internal context: [`PERFORMANCE.md`](./PERFORMANCE.md), [`MATCHING.md`](./MATCHING.md),
[`THIRD_PARTY_INVESTIGATION.md`](./THIRD_PARTY_INVESTIGATION.md),
[`VOTER_SIZING.md`](./VOTER_SIZING.md), [`RAFT_3NODE_COMPARISON.md`](./RAFT_3NODE_COMPARISON.md).
