```
███╗   ███╗ █████╗ ████████╗ ██████╗██╗  ██╗███████╗███╗   ██╗ ██████╗ ██╗███╗   ██╗███████╗    ██████╗  █████╗ ███████╗████████╗
████╗ ████║██╔══██╗╚══██╔══╝██╔════╝██║  ██║██╔════╝████╗  ██║██╔════╝ ██║████╗  ██║██╔════╝    ██╔══██╗██╔══██╗██╔════╝╚══██╔══╝
██╔████╔██║███████║   ██║   ██║     ███████║█████╗  ██╔██╗ ██║██║  ███╗██║██╔██╗ ██║█████╗      ██████╔╝███████║█████╗     ██║
██║╚██╔╝██║██╔══██║   ██║   ██║     ██╔══██║██╔══╝  ██║╚██╗██║██║   ██║██║██║╚██╗██║██╔══╝      ██╔══██╗██╔══██║██╔══╝     ██║
██║ ╚═╝ ██║██║  ██║   ██║   ╚██████╗██║  ██║███████╗██║ ╚████║╚██████╔╝██║██║ ╚████║███████╗    ██║  ██║██║  ██║██║        ██║
╚═╝     ╚═╝╚═╝  ╚═╝   ╚═╝    ╚═════╝╚═╝  ╚═╝╚══════╝╚═╝  ╚═══╝ ╚═════╝ ╚═╝╚═╝  ╚═══╝╚══════╝    ╚═╝  ╚═╝╚═╝  ╚═╝╚═╝        ╚═╝
```

# ⚡ Matchengine Raft

<p align="center">
  <img src="./match_engine/MatchEngineRaft.png" alt="Matchengine Raft logo" width="380">
</p>

[![CI](https://github.com/raymondshe/matchengine-raft/actions/workflows/ci.yml/badge.svg)](https://github.com/raymondshe/matchengine-raft/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-%E2%89%A5%201.89-orange.svg)](https://www.rust-lang.org)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](./LICENSE)
[![快照 v11](https://img.shields.io/badge/%E5%BF%AB%E7%85%A7-v11-blue.svg)](./docs)
[![行情线格式 v7](https://img.shields.io/badge/%E8%A1%8C%E6%83%85%20wire-v7-blue.svg)](./docs/MARKET_DATA_PLAN.md)
[![现货账本 wire v6](https://img.shields.io/badge/%E7%8E%B0%E8%B4%A7%E8%B4%A6%E6%9C%AC%20wire-v6-blue.svg)](./ledger/README.md)
[![永续 wire/snapshot v8](https://img.shields.io/badge/%E6%B0%B8%E7%BB%AD%20wire%2Fsnapshot-v8-blue.svg)](./perp_ledger/README.md)
[![期权 wire/snapshot v3](https://img.shields.io/badge/%E6%9C%9F%E6%9D%83%20wire%2Fsnapshot-v3-blue.svg)](./options_ledger/README.md)
[![WAL fsync: 可配置](https://img.shields.io/badge/WAL%20fsync-%E5%8F%AF%E9%85%8D%E7%BD%AE-blue.svg)](./docs/zh-CN/STORAGE.md)

**三套交易所服务——现货（Spot）、永续（Perpetual）与期权（Options）——共用一套 Raft 复制撮合平台。期权 V1 产品面已完成。**

<sub>[English README](./README.md)</sub>

Matchengine Raft 在同一套确定性核心上运行现货、USDT 本位永续和期权交易所。三套服务共用
撮合引擎、行情链路、下单 BFF、交易终端和 Kubernetes 控制平面；每套服务拥有独立的 Raft 账本、
订单生命周期和风险模型。每一次状态变化都可观察：重放日志、导出快照、复现成交，或在运维控制台里
实时查看订单簿。

**🧭 本页导航：** ♾️ [永续](#永续服务) · 💱 [现货](#现货服务) · 📈 [期权](#期权服务) · 🧱 [共享基础](#所有服务共用的基础) ·
🏗️ [架构](#架构) · 🚀 [快速开始](#快速开始) · 🔐 [安全边界](#安全与部署边界) ·
📊 [性能](#性能) · 📚 [文档](#文档与测试)。

## 🌐 三套服务，一套平台

| | ♾️ **永续服务** | 💱 **现货服务** | 📈 **期权服务** |
|---|---|---|---|
| **产品** | USDT 本位线性永续，v1 逐仓保证金，mark price 风险 | 现货交易，预冻结、maker/taker 手续费和按资产结算 | 欧式现金交割单腿期权；每个合约一个单 symbol 引擎进程，复用现货 supervisor mode 将一条链打包进 3-pod 合约族 shard；QQQ/USD 参考 |
| **状态** | **V1 已完成并在实验室验证**——保证金/风险、mark、funding、liquidation/ADL、TP/SL、抵押桥、HA | **已完整实现并端到端验证**——ledger-only 下单、冻结、成交、手续费、3/5 投票 HA、对账和备份演练 | **V1 产品面已完成并在实验室验证**——账本/pricer/BFF/控制平面/终端、发现注册、上市/到期、QQQ 实时 supervisor 链（quickstart profile 为 146 合约/4 个到期日）和 supervisor 管理的 risk/expiry worker；每日到期/下一日期轮换（#56 D0–D4/R0–R4）已完成，包括日期物化、ready 投影、零滚动接入、结算/退役和有界保留；公开 `/market`/`/public` 别名、私有 `/private/stream` user-data WebSocket 和完整期权流（`optionMarkPrice`、`!index@arr`、`!optionSymbol`、`optionTicker`、`optionOpenInterest`、Greeks/risk）均已实现（#49c 完成）；动态 target/chain revision catalog（#54 S3）已上线 |
| **核心账本** | [`perp_ledger/`](./perp_ledger/README.md) — 独立 OpenRaft group，wire **v8**、snapshot **v9** | [`ledger/`](./ledger/README.md) — 独立 OpenRaft group，wire **v6**、snapshot **v8** | [`options_ledger/`](./options_ledger/README.md) — 独立 OpenRaft group，wire **v3**、snapshot **v5** |
| **下单链路** | `PlacePerpIntent` → `perp-dispatcher` → engine → `perp-ingestor`/D21 router → position | `PlaceIntent` → dispatcher → engine → ingestor → 冻结/手续费 | `PlaceOptionIntent` → `options-dispatcher` → engine → `options-ingestor` → position |
| **风险模型** | 逐仓保证金、杠杆档位、mark、funding、liquidation/ADL/insurance | 预冻结、精确手续费、无仓位风险 | 压力 IM/MM、5×/8× 策略上限、close-only 和强制平仓 |
| **特色** | mark 触发 TP/SL、三源 mark、engine-order ADL + backstop auction、现货↔永续抵押桥 | `Submit` 合批、`SubmitBatch`、claim/lease outbox、18 位定点精确记账 | 500 档窗口化链、图表/盘口、加保证金桥、`OptionLedgerService`、合约族发现/上市生命周期、82 合约参考 full-chain supervisor shard（quickstart 为 146）；risk/expiry worker 也由 supervisor 管理 |
| **启动** | `./scripts/demo-perp-mvp.sh` 或 `./scripts/demo-local-mvp.sh` | `./scripts/demo-local-mvp.sh` 或 `./scripts/demo-pair.sh` | `kubectl apply -f k8s_control_plane/deploy/options-qqq.yaml`；`./scripts/options-orbstack-smoke.sh` |

**流动性：** [liquidity-rs](https://github.com/raymondshe/liquidity-rs) 是本交易所的流动性方案，
覆盖现货、永续和期权市场。

**永续服务是主产品路径**，**期权（Options）V1 产品面也已完整**：采用欧式、现金交割的
单腿合约，复用同一套引擎、行情和控制平面，并使用独立的 options ledger。期权账本位于
[`options_ledger/`](./options_ledger/README.md)，账本外 [`options-pricer`](./options_ledger/README.md)
负责 mark/IV/Greeks 与 replicated stress checkpoint。期权栈包括行情动态发现、期权 BFF
（原生 `/options/v1` 与 Binance 兼容 `/eapi/v1` REST 子集）、到期/风险平仓 worker、期权 CRD 与
`OptionLedgerService` 控制平面渲染/API/GUI、合约族发现/ready 门禁与到期生命周期、packed supervisor
合约族 shard 和 risk/expiry worker supervisor（生产参考为 82 合约在一个 3-pod shard，quickstart
为 146 合约/4 个到期日，一个合并的 worker pod；risk/expiry 已批处理为每个 cell 一个 expiry
子进程（读取渲染的 `expiry-0.json` 每合约条款）和一个 risk 子进程（重复 `--contract`），加三个
单例共 5 个子进程，不随合约数增长），以及
chain-first 终端（500 档窗口化链路、图表/盘口页、WebSocket 盘口与成交、加保证金流程和手机底部
面板）。每个合约缓存 30 秒的 replicated spec，合约 settled 后短路轮询，因此空闲轮询不会变成
每次 tick 一次账本读取。每日到期/下一日期轮换（#56）已完成并在实验室验证：**R0** 删除平仓/强平/结算后的执行状态；**D0/D1a**
增加 additive `spec.listing`/`status.chain` schema、纯规划器与 `/plan` 预览，并物化某日期的
expiry/series/symbol/deployment/route CR 和 `openTs` 门禁；**D1b** 发布 ready 链
（`ListingPartial`/`ChainReady`）并渲染 pricer 投影；**D2** 热加载 ledger bootstrap、dispatcher/
ingestor target 文件和 BFF targets，新日期无需滚动；**D3** 从 ledger 投影结算、接受行情/kline
收盘源，并在保留期后退役日期；**R1–R4** 限制 ledger 终态、忽略过期 mark、裁剪前归档并修复
reduce-only 成交竞态。D4 已在 OrbStack quickstart 验证：40 合约/11 个到期日、`ChainReady`，
且 `liveExpiries` 2→10 轮换期间无 pod 重启。仓库内置的 quickstart profile 在同一个
按每个日期一个 supervisor shard 物化三个每日日期；每个日期 21 个行权价、以实时 QQQ 指数为中心
（42 合约），加上 20 个静态合约共 146 合约/4 个到期日。
私有/公开 WebSocket（#49c）见 [`OPTIONS_WEBSOCKETS.md`](./docs/options/OPTIONS_WEBSOCKETS.md)：账本 `StreamUserEvents`/`GetUserOverview` 事件流、NATS JetStream KV listen key（进程内 fallback）、BFF fan-out hub 和行情 `/market`/`/public` 别名，不新增 pod 或 CRD。
现货服务是资产基础，
也是 ledger-only 下单的参考实现。组件架构与 V1 设计见
[`docs/options/OPTIONS_SYSTEM_DESIGN.md`](./docs/options/OPTIONS_SYSTEM_DESIGN.md)；精简的市场/功能调研摘要和决策 O1–O12 见
[`docs/options/OPTIONS_SYSTEM_SURVEY.md`](./docs/options/OPTIONS_SYSTEM_SURVEY.md)。

<a name="期权服务"></a>
### 📈 期权——账本、定价、控制平面与交易终端

期权 V1 与永续服务并行。期权账本位于 [`options_ledger/`](./options_ledger/README.md)，
作为独立 OpenRaft group 运行，拥有自己的 wire/snapshot 版本，并支持
[设计](./docs/options/OPTIONS_SYSTEM_DESIGN.md)中的第一形态：
一个标的（参考示例为 QQQ/USD）、以报价资产（USD）计价和结算的欧式现金交割单腿合约，
每个合约复用一个不变的 engine/Raft group。账本外的
[`options-pricer`](./options_ledger/README.md) 计算 Black-Scholes mark、bid/ask IV、Greeks
和 QQQ/USD 压力 checkpoint，发布 NATS mark/IV/Greeks 视图，并提供有界的
`/v1/chain`/`/v1/surface` 读模型。订单 BFF 提供期权 target、原生
`/options/v1` 账户/持仓/保证金/链/订单读接口以及带 HMAC 的 `/eapi/v1` REST 子集；
`options-expiry`/`options-risk` 负责到期结算和带保险/短缺瀑布的强制平仓，可由每个 component 一个
`options-worker-supervisor` pod 管理、每合约一个子进程；expiry 子进程缓存 30 秒的 replicated
contract spec（状态写入后失效），并在合约 settled 后停止轮询，因此大链不会每次 poll 都读一次账本。每个新合约引擎会向行情服务注册，行情服务
无需重启即可增加对应的 feed、WebSocket 流和 TDengine 历史。期权卖方可以缴纳基于压力测试的保证金，
并在策略上限内使用杠杆（标准 5×、做市商 8×）；买方权利金全额支付，且权利金永远不是保证金基数。
行情服务提供每个已发现合约的行情流。终端采用 chain-first 布局：到期/行权价过滤、500 档窗口化双边
call/put 链、合约/标的图表、WebSocket 盘口/成交（BFF 回退）、保证金/杠杆票据、加保证金/抵押流程、
持仓/订单/行权历史和手机底部面板。选中的合约复用终端唯一的 `/md/ws`，账户/订单推送走期权
`/private/stream`；只有当前活跃的浏览器标签页持有这两个 socket。#57 性能/规模优化已落地
（copy-on-write 快照、按合约增量 OI、索引化历史分页、follower 优先的 postcard 读），仅剩 1M
仓位的验收复跑。`OptionLedgerService` 控制平面 cell 负责账本、worker、发现注册
和上市/到期生命周期。定价、IV/Greeks 和 mark 留在账本之外；到期、自动行权和现金结算由账本确定性
执行。公开期权 `/market`/`/public` 别名和私有 `/private/stream` user-data WS 已实现订单、成交、
账户和持仓推送，以及 `optionMarkPrice`/`!index@arr`/`!optionSymbol`/`optionTicker`/`optionOpenInterest`
和私有 `GREEK_UPDATE`/`RISK_LEVEL_CHANGE`（#49c 完成）。组合单/RFQ、美式行权、实物交割和组合保证金明确放在后续阶段。
每日日期会物化为 `<target>-<YYMMDD>` supervisor shard（静态 12-25 链为
`quick-options-261225`，后续日期为 `quick-options-<YYMMDD>`）。`placement.templateShard`
把克隆模板与生成前缀分开；`SymbolShard.spec.workloadName` 可固定原来的 Kubernetes workload 名，
因此仅重命名 catalog 时会原地接管现有 StatefulSet、Service 和 PVC，不会重建每个合约的引擎状态。
日期在 ledger 报告 `Delisted` 并超过保留期后，operator 会删除该日期的
`TradingSymbol`/series/expiry/deployment CR 和 date shard；模板 shard 到期时只暂停。

[期权账本 →](./options_ledger/README.md) ·
[架构与 V1 设计 →](./docs/options/OPTIONS_SYSTEM_DESIGN.md) ·
[实时合约 billboard（read model）→](./docs/CONTRACT_BILLBOARD.md) ·
[交易 UI →](./docs/options/OPTIONS_TRADING_UI.md) ·
[Binance 兼容 API →](./docs/options/OPTIONS_BINANCE_API.md) ·
[保证金与卖方杠杆 →](./docs/options/OPTIONS_MARGIN_AND_LEVERAGE.md) ·
[期权调研摘要与决策 O1–O12 →](./docs/options/OPTIONS_SYSTEM_SURVEY.md)

#### 期权组件

| 组件 | 职责 |
|---|---|
| [`options_ledger/`](./options_ledger/README.md) | Raft 账本：合约、USD 抵押/冻结、带符号持仓、风险策略/检查点/mark、权利金/IM 预留、intent/outbox 和到期结算 |
| `options-dispatcher` | 唯一 engine 写入者：在复制 lease 下领取 outbox 记录，按 target 分组并合并为一个 engine `Batch` |
| `options-ingestor` | 有序成交/生命周期摄取（`ApplyOptionEvents`），`--ingest` 模式下每个 target 一个循环 |
| `options-bridge` | 现货托管 ↔ 期权抵押桥：deposit/withdraw、对账、卡住转账报告和 `bridge_not_backed` 门禁 |
| `options-cli` | 合约/账户/持仓/风险/结算管理、成员管理、统计、state digest 和 pending-outbox 读取 |
| `options-worker-supervisor` | risk/expiry 每个 component 一个 pod，从渲染的 `workers.json` 每合约启动一个子进程；配置变化时增删或替换子进程、失败按退避重启，并提供 `/health`、`/ready`、`/processes` |
| [`trading_terminal/`](./trading_terminal/README.md) | chain-first 期权页：窗口化链、合约/标的图表、实时盘口/成交、保证金票据、加保证金和手机底部面板 |
| [`k8s_control_plane/`](./k8s_control_plane/README.md) | `OptionLedgerService` cell、合约族/发现门禁、上市/到期状态和期权备份 |
| 合约族 supervisor | 已用于实盘 QQQ 链：复用现有 `supervisor` 模式，每个 underlying/容量桶一个 3-pod shard，每 pod 每合约一个单 symbol 引擎子进程，`processes.json` 支持每日到期轮换的增删；热/单合约仍可用 dedicated shard；动态 target catalog（S3）已上线（[grouping note](./docs/options/OPTIONS_ENGINE_GROUPING.md)）。 |

![实时 QQQ/USD 期权交易终端](./docs/options/trading-terminal-options.jpg)

*OrbStack quickstart 上的实时 QQQ/USD 期权终端：最近的每日到期日以实时指数为中心的 21 个行权价，146 个合约 target（三条每日链加静态 12-25 链），以及 chain/book 切换、mark/Greeks 和 ledger 保证金票据。*

实盘 QQQ 参考 cell 列出完整的 **82 合约** `qqq-261225` 链（400–800，每 10 点一个行权价，call/put），运行在一个 3-pod supervisor shard 中，每个合约在每个 pod 一个引擎子进程。risk/expiry 以及 dispatcher/ingestor/bridge 作为一个合并的 `options-worker-supervisor` pod 的子进程运行（1 个批处理 expiry、1 个批处理 risk 加 3 个单例，共 5 个子进程），新行权价只更新渲染出的 ConfigMap 并替换受影响的子进程；每个合约缓存 contract spec 30 秒并在 settled 后短路，稳态轮询不再读取账本。上图为 quickstart 实验室：每个每日到期日 21 个行权价，四个到期日共 146 个合约。500 档 `?optionsStress=500` 仍为 dev-only 渲染/性能视图。

<a name="永续服务"></a>
## ♾️ 永续服务

永续服务是一套完整的逐仓保证金永续合约交易所。抵押、仓位和风险保存在与现货**独立的 Raft
group** 中，因此永续流量、快照、wire 升级和故障不会影响现货余额。USDT 只能通过幂等、可断点恢复的
抵押桥在两套账本之间移动。

<p align="center">
  <a href="./docs/perp/perp-ha.html"><img src="./docs/perp/perp-ha.png" alt="永续服务架构与各组件 HA 模式" width="1000"></a>
</p>

<p align="center"><em>永续服务及各组件 HA 模式。<a href="./docs/perp/perp-ha.html">打开交互式架构图</a>。</em></p>

### 端到端生命周期

```text
现货 USDT 余额
      │  perp-bridge：存入
      ▼
永续抵押账户 ── PlacePerpIntent（预留逐仓保证金 + submit outbox）
      │                              │
      │                              ├─ perp-dispatcher（唯一引擎写入者，ClaimOutbox lease）
      │                              │      └─ engine Batch（限价/市价、reduce-only、amend）
      │                              │               └─ BindPerpOrder（引擎 sequence）
      │                              ▼
      │                       perp-ingestor / D21 router（有序事件）
      │                              └─ ApplyPerpEvents / ApplyPerpPostings
      ▼
仓位 + 保证金 + 开仓/已实现/未实现 PnL
      │
      ├─ perp-mark ──► mark/index、价格带、TP/SL 触发
      ├─ perp-funding ──► 累计 funding index、分块 sweep
      └─ perp-liquidator ──► auction、engine-order ADL、insurance backstop
```

普通下单由 BFF 返回持久 pending intent；dispatcher 执行唯一的引擎写入并绑定 sequence；ingestor
按引擎日志顺序应用成交。成交把订单冻结转为仓位保证金，更新价格加权开仓价和已实现 PnL，部分平仓按
比例释放保证金（全平释放全部保证金——v13 修复）。reduce-only 订单不能反向开仓，同一
`(user, instrument, side)` 的未成交 reduce-only 数量通过派生索引预留。

### 保证金与风险

- **v1 逐仓保证金。** 每个 `(user, instrument)` 仓位拥有独立保证金，一个仓位不能占用另一个仓位的
  抵押。杠杆按 instrument 配置，并受维持保证金档位约束。
- **精确仓位数学。** 开仓价和 PnL 使用 18 位 `Fixed`。账本跟踪开仓、已实现/未实现 PnL、由维持
  保证金档位计算的强平价、初始保证金、增量 open interest 和仓位数量。
- **instrument 配置。** 价格/数量 tick、杠杆档位、手续费、仓位/订单上限、价格带、funding 参数和
  insurance pool 都是复制状态，不是本地策略。
- **订单形态。** 支持基础数量限价/市价单、reduce-only 平仓/减仓和 amend。stop/trailing/pegged/
  iceberg/quote-volume 形态在永续 intent 路径被拒绝，因为 ingestor 为每个订单只绑定一个引擎
  sequence；止损保护由 mark 触发的 TP/SL 条件单完成。
- **风险闸门。** BFF 在账本或引擎写入前拒绝 stale、unhealthy 或超出价格带的 mark；现货 escrow
  不足时以 `bridge_not_backed` 拒绝新增风险，reduce-only 和撤单继续。

### Mark、funding 与强平

- **Mark（`perp-mark`）。** 聚合 Binance、OKX、Bybit、Gate.io 的实时报价（或规范化文件/mock），
  执行来源 quorum、离群、新鲜度和偏离保护，计算三源 `median(P1, P2, P3)`，并叠加 basis EMA、
  funding-time basis 和合约参考价。它通过 Core NATS 发布 `<prefix>.mark.<instrument>` 并提供
  `GET /v1/mark/{id}`；行情服务将其转换为公开 `markPrice` 流。发布、mark 触发/checkpoint worker
  和 `--risk-ms` 快照任务各自独立运行，慢账本 RPC 不会延迟下一次 mark 发布。普通下单/成交**不携带
  mark**；只有风险/触发决策携带其使用的 mark 和 epoch。
- **Funding（`perp-funding`）。** 计算 `clamp(venue_rate + interest, ±cap) * interval / 8h`、下一个
  累计价格加权 index，并驱动 `BeginFundingSweep` / `SettleFundingChunk` / `EndFundingSweep`。
  重启从 `last_chunk + 1` 继续；付款方以保证金为上限，缺口在 `EndFundingSweep` 由
  insurance/ADL 瀑布覆盖。默认每块 **10,000 个仓位**，因此 1M 仓位一个 epoch 是 100 条 entry。
- **强平（`perp-liquidator`）。** 分页 `GetLiquidatable`，先部分平仓，再提交
  `StartLiquidationAuction`，携带确定性 decision id、mark epoch 和 position sequence。按 instrument
  (`--budget`)、按 cell (`--cell-budget`) 和 quote notional (`--notional-budget`) 的上限是精确的：
  每个决策的 notional 在写入前预留，被账本拒绝时退回；最多 128 个决策合成一个
  `PerpCommand::Batch`。
- **ADL 与 backstop。** 在强平 IOC 之前，账本按破产价从派生的 `(instrument, side)` 排名索引创建
  engine-order ADL 对手方，再为剩余量创建 `BACKSTOP_USER` 持有的 insurance-vault backstop 订单。
  对手方让出的利润吸收缺口，因此成交的 auction 按当前权益结算，不消耗 insurance。
  `perp-liquidator` 在 `--risk-order-ttl-ms`（默认 60 s）后清扫未成交 auction 订单。
- **瀑布。** 未成交 auction 依次回退到 grouped insurance pool → 盈利仓位的 ADL margin clawback →
  按比例 socialized loss。`FundInsurance` 可为 pool 注资；终端展示 funding、insurance、
  open interest、保证金率和 ADL rank。

### Mark 触发 TP/SL

`PlacePerpConditional` 保存带独立冻结的 mark 触发止盈/止损，并建立按 instrument 排序的触发索引。
`TriggerPerpConditional` 记录有界、幂等的决策（`mark_epoch`、`mark`、`position_seq`），复用冻结并
通过 outbox 推送普通 submit。stale mark/position 或未穿越的 mark 在变更前被拒绝；重复 decision id
幂等；对已触发条件单的第二个决策冲突。终端 Positions 页可下全仓 mark TP/SL，下单票据支持条件单
模式，条件单页可查询和撤销。

### 抵押桥

`perp-bridge` 把 USDT 从现货用户转到保留的现货 escrow 用户，再记入永续抵押（存入）；或从永续抵押
扣款，由 escrow 支付现货用户（提取）。永续侧是持久 `BridgeTransfer` 表；每一段都幂等，现货外部
ref 使用命名空间，现货账本镜像无需改动。任意两段之间崩溃都可恢复且不会重复转账。worker 每次对账
记录 `spot_escrow` 与永续负债，暴露 pending/failed/stuck transfer；BFF 钱包转账和终端 Wallet 页
使用该流程。

### 永续组件

| 二进制 / crate | 作用 |
|---|---|
| [`perp_ledger/`](./perp_ledger/README.md) | Raft 账本：instrument、抵押、仓位、保证金/风险、funding、条件单、强平/ADL、桥 transfer、binding 和快照 |
| `perp-dispatcher` | 唯一引擎写入者：按复制 lease 领取 outbox，按 target 分组，一个引擎 `Batch` + 一个账本 `Batch` |
| `perp-ingestor` | 有序成交/生命周期 ingestor；`PerpIngestorSet` 覆盖多 target，D21 `PerpRouter` 将跨 cell 成交拆成幂等 posting |
| `perp-mark` | 多场所 index/mark 发布、NATS `markPrice` 来源、可选 checkpoint 和实时 TP/SL 触发 worker |
| `perp-funding` | funding rate 生产者和分块 sweep 驱动 |
| `perp-liquidator` | 强平 auction 提议者，精确的 instrument/cell/notional 预算 |
| `perp-bridge` | 现货 escrow ↔ 永续抵押 worker，含对账和 `bridge_not_backed` 闸门 |
| `perp-cli` | 读/管理 CLI：instrument、账户/仓位、funding、强平、risk order、backstop、pending outbox、成员管理 |

### 运行永续服务

```sh
# 永续 V1：现货账本 + 永续账本 + 引擎 + dispatcher + ingestor + bridge + demo BFF
./scripts/demo-perp-mvp.sh
MVP_SMOKE=1 ./scripts/demo-perp-mvp.sh   # 完整自测后退出

# 单机现货 + 永续，带 React 终端
./scripts/demo-local-mvp.sh --terminal
./scripts/demo-local-mvp.sh --smoke
```

mark worker 监听 `127.0.0.1:27700`；funding 和 liquidator worker 与其并行，BFF target 携带
`perpMarkAddr`。端口与资源占用见
[`docs/RUNBOOK.md`](./docs/RUNBOOK.md#bare-metal-single-node-demo-no-orbstack)，完整流程见
[`docs/perp/PERPETUAL_MVP.md`](./docs/perp/PERPETUAL_MVP.md)。

要不用鼠标也能让订单簿动起来，保持栈运行并启动永续模拟器：

```sh
python3 scripts/perp-sim.py --bff http://127.0.0.1:24900 \
  --mark-url http://127.0.0.1:24980/ready
```

它围绕实时 mark 维护双边 maker ladder，用 taker 用户发市价单，并在自由 USDT 不足时通过 BFF 从现货
补足永续抵押。

![永续交易终端：mark/index、仓位和抵押钱包](./docs/perp/trading-terminal-perp.png)

*共享终端在永续模式：mark/index、funding 倒计时、保证金/风险卡片、带 ROE 和 reduce-only 平仓的
仓位、TP/SL 编辑器和条件单页。*

### 永续 API 接口

内部 API 是 gRPC `LedgerApi`（protobuf envelope，版本化 postcard payload）。`GetUserState` 为 BFF
的 1 Hz 轮询返回一致的每用户视图（账户、仓位、条件单、transfer、mark 和风险）。JSON `Read` 面覆盖
`stats`、`instrument`、`position(s)`、`risk`、`instrument_risk`、`liquidations`、`funding`、
`funding_sweep`、`insurance`、`conditional`、`decision`、`triggerable`、`target`、`bindings`、
`posting`、`bridge`、桥负债/支撑、`outbox` 和 lease 统计。完整 key 和命令见
[`perp_ledger/README.md`](./perp_ledger/README.md)。

### 永续证据

- 测试：`perp_ha`（三投票 leader kill；读、写、`ClaimOutbox`、`SubmitBatch` 继续）、
  `perp_router_ha`（跨 cell 成交穿过 taker-cell leader kill）、`perp_pipeline`（完整
  dispatcher→engine→ingestor 仓位链路）、`perp_router`（两 cell 拆分、幂等、close-only）、
  `target_scale`（1,000 target）、`perp_bridge`（escrow 往返和崩溃恢复）。
- 证据：1M 仓位 bench、100k 方向 mass-crash drill，发布 **p99 ≤ 50 µs、drain ≤ 2 s** SLO
  （`PERP_SLO_CHECK=1 ... -- --check`），以及实时三投票矩阵。
- 实验室部署：三投票永续账本（`walSync: true`）、三投票永续引擎 shard、优雅 leader kill/rejoin、
  跨 cell router failover、V1 钱包/仓位/条件单 UI、抵押桥，以及永续状态/指标/探针/SIGTERM 运维路径。

设计记录：[`docs/perp/PERPETUAL_DESIGN.md`](./docs/perp/PERPETUAL_DESIGN.md)（当前契约：[`perp_ledger/README.md`](./perp_ledger/README.md)） ·
[规模审计](./docs/perp/PERPETUAL_SCALE_AUDIT.md) ·
[行业笔记](./docs/perp/PERPETUAL_INDUSTRY_NOTES.md) ·
[mark price](./docs/perp/MARK_PRICE.md) ·
[liquidation 与 funding](./docs/perp/LIQUIDATION_AND_FUNDING.md)。

<a name="现货服务"></a>
## 💱 现货服务

现货服务是资产基础：每个 symbol 一个确定性撮合引擎、一个独立的 Raft 账本管理余额/冻结/订单 intent，
以及 ledger-only 下单契约。它已完整实现并端到端验证，包括三投票 failover、精确手续费结算、对账和
共享备份/恢复演练。

### 现货订单生命周期

```text
BFF PlaceIntent ──► 账本 Raft entry：冻结最坏情况 hold + order intent + submit outbox
      │ 返回 202 和 intent id/status URL
      ▼
dispatcher（唯一引擎写入者；复制 claim/lease）
      └─ engine Batch：Place/Cancel/Amend
               └─ BindOrder / reject / expire
      ▼
ingestor：按 (log_index, ordinal) 读取引擎 StreamEvents
      └─ ApplyEngineEvents / SettleBatch：释放冻结、借贷记账、maker/taker 手续费
```

BFF 在预留持久化后立即返回 `202`；执行是之后可观察的独立步骤。正数 `--order-wait-ms` 可恢复等待
bind。引擎记录手续费但不持有余额：现货账本在引擎写入前冻结交易资产，并从该冻结中结算精确的
maker/taker 手续费。

[![下单系统、clearing 与撮合引擎——账本集成](./docs/order-clearing-engine.png)](./docs/order-clearing-engine.html)

*现货下单、clearing/结算与撮合引擎，账本是余额权威。[打开交互式架构图](./docs/order-clearing-engine.html)。*

### 现货服务能力

- 复式、内存账户：available/held bucket、deposit、withdraw、reserve、release、transfer 和 order
  intent。余额不会为负；每种资产总和为零。
- intent/outbox 生命周期：`PlaceIntent`、`CancelIntent`/`AmendIntent`、bind/reject/expire、
  `SettleFill`、原子 `SettleBatch` 和有序 `ApplyEngineEvents`。
- wire 6 合批：并发 `Submit` 合成一个 `LedgerCommand::Batch`；最多八条 entry 共用一次 WAL
  append/fsync，`SubmitBatch` 把 1..=128 条命令作为一个 RPC/entry。
- claim/lease outbox dispatcher 作为唯一引擎写入者，burst-safe quarantine：只有此前被复制 claim
  过的记录才会隔离，仅排队的记录不会被误删。
- 引擎 cursor 与记账在同一个 Raft entry；ingestor 遇到未知 sequence 或溢出字段会阻塞而不是跳过。
- `--status-addr` 上的 `/health`、`/ready`、`/metrics` 和内置控制台；Kubernetes 中按 target 的
  ingestor Lease 和 HPA；`ledger-cli reconcile` 对账。

### 现货组件

| 组件 | 作用 |
|---|---|
| [`ledger/`](./ledger/README.md) | 现货资产账本：账户/冻结、order intent/outbox、结算、快照、dispatcher 和 ingestor |
| `dispatcher` | outbox 恢复 worker 和唯一引擎写入者 |
| `ingestor` | 有序引擎事件消费；应用成交/生命周期并推进 cursor |
| [`order_system/`](./order_system/README.md) | 共享 BFF：现货下单/撤单/改单、钱包、冻结估算和事件 |
| [`match_engine/`](./match_engine/README.md) | 每 symbol 撮合引擎和 Raft group |
| [`market_data_system/`](./market_data_system/README.md) | 订单簿/成交 feed 和 TDengine 历史 K 线 |
| [`trading_terminal/`](./trading_terminal/README.md) | 共享终端的现货模式：实时盘口/成交、K 线、下单票据和钱包 |

### 运行现货服务

```sh
./scripts/demo-local-mvp.sh --terminal   # 现货 + 永续栈，终端 :24900
./scripts/demo-pair.sh                   # 两个引擎 + 下单台
./scripts/test-cluster.sh                # 四节点引擎集群和成员变更演练
```

节点、dispatcher 和 ingestor 命令见 [`ledger/README.md`](./ledger/README.md)，精简后的设计决策见
[`docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md`](./docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md)（当前契约以 [`ledger/README.md`](./ledger/README.md) 为准）。

![现货交易终端：订单簿、成交和实时 K 线](./docs/spot/trading-terminal-spot.png)

*共享终端在现货模式：行情驱动的订单簿、成交、历史 K 线和账本钱包。*

### 现货证据

- 测试：账本 intent/outbox/结算、三投票 leader kill、dispatcher 崩溃恢复、reconcile 各类不一致、
  follower redirect、备份/恢复 digest 一致、引擎集群恢复和重放。
- 实验室部署：六个 ledger-enforced symbol、3 投票 `ledger-ha`、按 target Lease + HPA、follower
  read、HTTP 写保护/leader kill/ingestor restart 矩阵和 `ledger-cli reconcile` clean。

<a name="所有服务共用的基础"></a>
## 🧱 所有服务共用的基础

以下组件由现货、永续和期权服务共用。三套服务的区别在账本、订单 intent 类型和风险模型，不在撮合、行情和
运维基础。

| 组件 | 提供的能力 | 使用方 | README |
|---|---|---|---|
| [`match_engine/`](./match_engine/README.md) | 确定性价格-时间订单簿、完整订单类型、18 位定点、Raft/WAL/快照、复制事件和行情 tap | 三套——每个服务每个 symbol 一个引擎 group | [引擎](./match_engine/README.md) |
| [`market_data_system/`](./market_data_system/README.md) | Aeron/NATS/JSONL 消费、Binance 风格 WebSocket、TDengine 历史 K 线和公开 `markPrice` 流 | 三套——现货/期权订单簿与成交、永续 mark/index | [行情](./market_data_system/README.md) |
| [`order_system/`](./order_system/README.md) | 无状态下单 BFF/WebUI，现货、永续和期权 target、钱包桥、仓位和借用的 Binance 风格 REST 子集 | 三套 | [下单台](./order_system/README.md) |
| [`trading_terminal/`](./trading_terminal/README.md) | React/TS Binance 风格终端，Spots/Perpetuals/Options/Wallet 页面、一个公共 + 一个私有 socket、chain-first 期权页、K 线、仓位和条件单 | 三套 | [终端](./trading_terminal/README.md) |
| [`liquidity-rs`](https://github.com/raymondshe/liquidity-rs) | 现货、永续和期权市场的流动性方案 | 三套 | [流动性](https://github.com/raymondshe/liquidity-rs#readme) |
| [`k8s_control_plane/`](./k8s_control_plane/README.md) | CRD、Lease 选举 operator、渲染/滚动、`LedgerService`、`PerpLedgerService`、`OptionLedgerService`、行情、下单系统和签名备份 | 三套 | [控制平面](./k8s_control_plane/README.md) |
| [`match_engine::store`](./docs/STORAGE.md) | 分段 WAL、原子快照、恢复和带服务状态 digest 的可移植备份/校验/恢复 bundle | 引擎和三个账本服务 | [存储](./docs/STORAGE.md) · [备份演练](./docs/RAFT_BACKUP_RESTORE.md) |
| [`shared/service/`](./shared/service/) | `matchengine-service`：Kubernetes `Lease` 客户端/管理器、SIGTERM/Ctrl-C 优雅关闭、`now_ms` 与 Origin/action-header 防护 | 引擎、三个账本、下单台和行情服务 | [共享组件](./docs/SHARED_COMPONENTS.md) |
| [`shared/ledger-kit/`](./shared/ledger-kit/) | `matchengine-ledger-kit`：版本化 wire 编码、保持各产品 proto 包名的通用 Raft gRPC 传输、submit 合批、redirect/bootstrap 辅助和抵押桥状态机/CLI 辅助 | 三个账本 crate | [共享组件](./docs/SHARED_COMPONENTS.md) |

### 撮合引擎

- **价格-时间优先**：GTC、IOC、FOK、GTD、Day、市价、market-to-limit、post-only、iceberg、
  stop-market、stop-limit、trailing-stop 和 pegged 订单，以及自成交保护。
- **改单/撤单优先级**：同价减量保留时间优先；价格或数量增加以新 sequence 重新排队。
- **按资产手续费**：maker/taker、rebate 和精确 notional；crypto/FX 默认收取 received asset，
  ETF/equity 以 quote 结算。支持 base 或 quote volume 和 tick/lot 校验。
- **18 位定点精确计算**：从 API 输入到撮合、事件、快照和行情 feed，撮合路径没有 `f64`。
- **Raft 与持久化**：OpenRaft 0.10 + gRPC、Pre-Vote 和领导权转移；可配置 fsync 的分段校验 WAL；
  原子快照和快照 + WAL 尾部恢复；批量写入和重复 id 去重。
- **事件与读**：`POST /events` 游标/长轮询、gRPC `StreamEvents`、leader 一致的 `local_lease` 读与
  `ReadIndex` 回退、follower read 和按节点写入准入。
- **备份/恢复**：一个可移植的节点目录 bundle（SHA-256 文件校验 + 逻辑状态 digest）适用于引擎、
  现货账本和永续账本；见 [`docs/RAFT_BACKUP_RESTORE.md`](./docs/RAFT_BACKUP_RESTORE.md)。

### 行情与历史 K 线

- **确定性 feed**：leader-gated shadow book、BBO、depth 快照/增量、生命周期事件、OHLC bar 和紧凑
  二进制 wire（v7），带严格参考解码器。
- **传输**：feature-gated Aeron（流 2001–2007 加 stream-2010 快照请求）和直接 NATS；独立服务也接受
  JSONL 回放。
- **Binance 风格 WebSocket**：`<symbol>@bookTicker`、`@trade`、`@depth`、`@kline_*`、
  `@markPrice` 和 status 流；实时 `UNSUBSCRIBE`/`SUBSCRIBE`、conflation、连接/订阅/字节预算和
  4,096 客户端 fan-out 验证。
- **TDengine 历史**：稀疏成交 `1s` bar 加 `1m`/`5m` rollup，读时 `INTERVAL` 生成更粗粒度，端到端
  精确 decimal 文本，按 symbol 的 writer Lease、REST 尾部回填和 `/klines` / `/bars` / WS 回放。
  见 [`docs/HISTORICAL_BARS.md`](./docs/HISTORICAL_BARS.md)。

### 下单与终端

BFF 无状态并服务所有用户：target 列表描述每个引擎/symbol，可选 `ledgerAddr`（现货）或
`perpLedgerAddr`/`perpInstrument`/`perpTarget`（永续）。现货 target 默认 ledger-only 下单；永续
target 通过 `PlacePerpIntent` 预留保证金。一秒 target 缓存保护引擎免受每客户端轮询，终端从行情
WebSocket 读取订单簿和成交。React 终端是同一个 SPA 的 **Spots / Perpetuals / Options / Wallet**
页面，包含 Binance 风格订单簿、K 线、下单票据、钱包转账、Positions/条件单页和 chain-first 期权
工作区。下单经 BFF，浏览器绝不调用引擎 `/write`。

终端同时只保留一个公共 `/md/ws`（可选的 `/mdopt/ws` 期权 cell 回退是唯一例外）和一个私有 socket：现货/永续使用
`/demo/api/private/stream`（余额和成交事件复用一条连接），期权页使用 listen-key
`/private/stream`，钱包页在 desk stream 未覆盖其 target 时使用 `/demo/api/private/assets`。
`LiveTabProvider` 通过 2 秒 localStorage lease 选出一个可见/正在交互的浏览器标签页；后台标签页
释放连接，6 秒未续租的 claim 可被接管。`data-live-tab` 与 `data-private-sockets` 暴露诊断状态。

### Kubernetes 控制平面

- 十七个 `matching.io/v1` CRD：十六个控制平面类型（十五个期望状态类型，包括
  `LedgerService`、`PerpLedgerService`、期权目录 `OptionUnderlying`/`OptionExpiry`/
  `OptionSeries`/`OptionsRiskPolicy`/`OptionLedgerService`、`MarketDataService`、`OrderSystem`
  和 `TradingTerminal`，加上 operator 写入的 `LiveContract` 只读模型），以及行情服务读取的
  辅助 `MarketDataRegistration` CRD；期望状态保存在 Kubernetes API server，绝不直接写 etcd。
- Lease 选举 operator 应用/清理 workload、引导 Raft、应用 symbol 配置、在 quorum/release/capacity
  门禁后逐 Pod 滚动、在有限窗口内保留过期 PVC 后清理，并执行跨 shard cutover/rollback；同时为每个
  现货、永续和期权合约投影一个 `LiveContract` 只读对象（terms、engine/feed/ledger 引用、
  grouping、phase、ready 和单调 revision），仅在内容变化时写入；期权合约还带有按 family 的
  `group` 块（phase、close-only 标志和 chain revision），终端、行情和 worker 只刷新受影响的
  family；另带不可变结算块和退市 tombstone，在保留期后清理。
- 永续 cell 获得专用引擎 shard、`PerpLedgerService` StatefulSet、dispatcher/ingestor/bridge
  Deployment、instrument bootstrap ConfigMap、HTTP 状态探针、可抓取的 `/metrics` 监听器和只读
  `/console/`；期权 cell 使用 `OptionLedgerService`，同样带探针/console、按合约的 worker 和
  discovery 门禁的行情；现货 cell 获得带可选 ingestor/dispatcher worker 和按 target Lease/HPA 的
  `LedgerService`。
- 只读的现货、永续和期权账本控制台由各自 status listener 提供，并通过 `spec.consoleHost`
  从管理器链接；只有现货控制台保留受保护的管理动作。
- 签名备份/演练 bundle、管理 GUI、可观测栈（metrics-server、Prometheus bridge、Grafana、Loki）和
  参考验收矩阵均已就位。
- 期权按日期 shard 命名为 `<target>-<YYMMDD>`，并可用 `spec.workloadName`
  固定原 workload 名，使 `quick-options` → `quick-options-261225` 这类 catalog 重命名原地接管
  StatefulSet/Service/PVC，不重置每个合约的引擎状态；已退市日期在 ledger 报告 `Delisted`
  并超过保留期后，连同 symbol、CR 和 date shard 一起清理，模板 shard 只暂停。
- 管理器通过 `/api/v1/catalog` 的 `symbolLabels` 把内部小写 CR/引擎名映射为统一的展示标签：
  现货 `GBP-USD`、永续 `BTC-USDT-PERP`、期权 `QQQ-261225-500-C`
  （`BASE-YYMMDD-STRIKE-C|P`）。
- 每个 manager 请求都带 `X-Request-ID`：边缘接受或生成，响应回显，日志记录
  method/path/status/latency，写入 audit 行和错误体，并通过 engine/ledger console 代理继续传递。

![Kubernetes 控制平面管理 GUI](./docs/kubernetes-control-plane.png)

*管理 GUI：shard 目录、放置/校验、每个 shard 的 release/capacity 门禁、备份状态、升级和引擎
控制台链接，以及行情、下单系统、现货、永续、期权和终端视图。*

<a name="架构"></a>
## 🏗️ 架构

本项目扩展了 [example-raft-kv](https://github.com/datafuselabs/openraft/tree/main/example-raft-kv)，
增加了持久化存储、gRPC 传输和实时行情链路。每套服务由多个独立 Raft group 组成：每个现货 symbol
引擎一个、每个永续 symbol 引擎一个、每个期权合约引擎一个、一个现货账本 group、一个永续账本 group
和一个按标的划分的期权账本 group（D21 router 分片时还有按 cell 的 group）。

<p align="center"><strong>🏗️ 现货与永续架构</strong></p>

<p align="center">
  <a href="./docs/matchengine-raft-spot-perp.html"><img src="./docs/matchengine-raft-spot-perp.png" alt="matchengine-raft 现货与永续平台：共享下单 BFF、独立的现货/永续 Raft 账本与引擎、NATS 行情总线、行情服务与 TDengine，以及 Kubernetes 控制平面" width="1000"></a>
</p>

<p align="center"><em>现货与永续各自运行独立的 Raft 账本和 symbol 引擎；outbox dispatcher 是唯一引擎写入者，NATS 把引擎与 mark 帧送到行情层。🖼️ <a href="./docs/matchengine-raft-spot-perp.html">打开交互图</a>。</em></p>

<p align="center"><strong>📈 期权架构</strong></p>

<p align="center">
  <a href="./docs/options/options-system-architecture.html"><img src="./docs/options/options-system-architecture.svg" alt="期权架构：chain-first 终端与 BFF、每个标的一个期权账本、dispatcher 与 ingestor、3-pod supervisor 合约族 shard 中每合约一个 3 投票引擎组、账本外 pricer/risk、supervisor 管理的 expiry/risk worker、行情发现和 Kubernetes 控制平面" width="1000"></a>
</p>

<p align="center"><em>期权复用同一套模式：每个合约一个不变的 3 投票引擎组，打包进 3-pod supervisor 合约族 shard；每个标的一个独立期权账本，以及一对 dispatcher/ingestor。定价、mark 和 IV 留在账本之外；risk/expiry 每个 component 每个 cell 由一个 supervisor pod 管理。🖼️ <a href="./docs/options/options-system-architecture.html">打开交互图</a> · <a href="./docs/options/OPTIONS_SYSTEM_DESIGN.md">期权设计</a>。</em></p>

<p align="center"><strong>⚙️ 运行时架构</strong></p>

<p align="center">
  <a href="./docs/matchengine-raft-runtime.html"><img src="./docs/matchengine-raft-runtime.png" alt="三投票撮合引擎运行时、下单台和行情层" width="1000"></a>
</p>

<p align="center"><em>三投票引擎集群、按用户 ID 共享的下单台层，以及 leader-gated feed 分发到无状态行情实例。</em></p>

Raft RPC、可信服务 `MatchEngineApi` 和 `EventService` 流使用 `port + 1000` 的 gRPC；公开应用/管理
JSON API 仍在 `--http-addr`。现货、永续和期权账本各自暴露 gRPC API 和 wire/snapshot 版本。BFF 和
clearing worker 使用 gRPC；`MATCHENGINE_HTTP_WRITES=0` 可在客户端迁移后关闭 JSON 下单路由。

**运行时说明。** `RAFT_CORE_WORKERS` 把 RaftCore 和状态机 worker 移到专用 runtime；leader 一致读
默认 `local_lease` 并在 lease 过期时回退 `ReadIndex`，`/read` 保持本地；行情 egress 使用有界
`try_send`，慢订阅者不会阻塞 `apply`。现货路径在 `PlaceIntent` 持久化后返回 `202`；永续路径在
`PlacePerpIntent` 预留保证金后返回。账本 API 合并并发 submit，outbox dispatcher（复制 claim/lease）
是唯一引擎写入者。

<a name="快速开始"></a>
## 🚀 快速开始

最快的方式是笔记本 demo：一个脚本启动账本、引擎、BFF、行情和终端，模拟器让两个订单簿持续变化。

| 目标 | 入口 |
|---|---|
| **⭐ 体验永续交易** | [`docs/perp/PERPETUAL_MVP.md`](./docs/perp/PERPETUAL_MVP.md) 或 `./scripts/demo-perp-mvp.sh` |
| **⭐ 现货 + 永续 + 终端** | [`docs/RUNBOOK.md`](./docs/RUNBOOK.md#bare-metal-single-node-demo-no-orbstack) 或 `./scripts/demo-local-mvp.sh --terminal` |
| **⭐ 在 OrbStack 体验现货、永续和期权** | [最小 OrbStack 实验室](#quickstart-orbstack) 或 `./scripts/quickstart-orbstack.sh` |
| 查看单引擎和 HTTP API | [运行引擎](#运行引擎) |
| 演练复制、成员变更和恢复 | [启动本地集群](#启动本地集群) |
| 运行现货账本及其 Raft 测试 | [`ledger/README.md`](./ledger/README.md) |
| 运行永续账本、dispatcher、ingestor 和 worker | [`perp_ledger/README.md`](./perp_ledger/README.md) |
| 运维多 symbol 集群 | [`k8s_control_plane/README.md`](./k8s_control_plane/README.md) |
| 先理解设计再运行 | [架构](#架构) 和 [文档](#文档与测试) |

<a name="quickstart-orbstack"></a>
### 最小 OrbStack 实验室：现货 + 永续 + 期权

`./scripts/quickstart-orbstack.sh` 在 `match-quickstart` 命名空间部署一套最小栈：

- 一个现货市场（GBP/USD）、一个永续（BTC/USDT）和一个 20 合约的静态 QQQ 期权链
  （10 个 call + 10 个 put，行权价 600-690），以及控制平面根据 `spec.listing` 每日物化的日期；
- 现货、永续和期权账本各一个投票者，每个引擎 shard 三个小投票者；
- 一个 NATS 行情服务、一个下单 BFF 和一个交易终端，通过 ingress-nginx 控制器与受管 Docker 前门发布到本机回环端口 8080/8099/18081；
- 实时外部永续 mark（Binance + Bybit + Gate）和 QQQ/USD 指数（Yahoo，Nasdaq 兜底），以及永续 funding/liquidation worker；
- 单节点 TDengine 历史行情存储，终端可以加载历史 K 线；
- 只管理该命名空间的 manager/operator 控制平面。

20 个静态合约链为 600-690，围绕约 650 的实时 QQQ 指数。
完整实验室使用更宽的 400-800 行权价链。quickstart 的 `OptionLedgerService` 启用了
`spec.listing`，operator 会为每个日期创建独立的 supervisor shard，并按实时指数中心生成 21 个
行权价；内置 profile 从三个日期（每个日期 42 合约）开始，加上 20 个静态合约共
146 合约/4 个到期日，子进程上限为 64。静态 12-25 链的 shard 为 `quick-options-261225`，
通过 `workloadName: quick-options` 保持原 pods/PVC；新物化日期使用
`quick-options-<YYMMDD>`；生成日期沿用同一 `<target>-<YYMMDD>` 约定。控制平面可以
只读预览该计划：

```shell
curl -s 'http://127.0.0.1:8099/api/v1/option-ledger-services/quick-options-ledger/plan?anchor=630.35' | jq
```

预览为只读，解析日期、行权价和确定性合约 id。物化与零滚动投影已上线；只有计划超出 shard
容量或槽位冲突时才返回 `capacity_exceeded`/`slot_conflict`。`./scripts/options-daily-rotation.sh live`
会新增一个日期并验证无 pod 重启。

需要 OrbStack Kubernetes，建议至少 8 GiB 空闲内存（调度请求约 4 GiB）。首次或源码变更后先构建
八个本地镜像，再启动。脚本会预加载 digest 固定的基础镜像，并通过 `docker buildx bake --load`
从 `docker/orbstack.Dockerfile` 一次构建全部目标；共享的 Rust 构建阶段配合 BuildKit cache mount
让全部 Linux 二进制只编译一次，其余目标只叠加各自的小型运行时层：

```shell
./scripts/publish-images.sh --build
./scripts/quickstart-orbstack.sh
```

**在浏览器中打开：**
- **终端：** **[http://127.0.0.1:8080](http://127.0.0.1:8080)**
- **控制平面：** **[http://127.0.0.1:8099](http://127.0.0.1:8099)**
- **下单 BFF：** **[http://127.0.0.1:18081](http://127.0.0.1:18081)**（demo UI 位于 `/demo/`）

脚本会在需要时安装共享的 `ingress-nginx` 控制器，并启动后台 Docker 容器
`match-quickstart-frontdoor`（`--restart unless-stopped`），发布本机回环端口 8080、8099 和
18081。三个 Ingress host 位于 `k8s_control_plane/deploy/quickstart/ingress.yaml`；前门按监听端口
同时重写 `Host` 和 `Origin`，确保浏览器同源写操作通过 manager 与下单系统的守卫检查。无需保持任何
端口转发 shell；`status` 显示前门状态，`down` 会将其删除，`--no-forward`（别名
`--no-ingress`）可在不启动前门的情况下部署。

现货、永续和期权账本的每一行都通过 manager 代理链接到内嵌 **Web UI**，无需额外端口转发。

用户 0-9 已在现货账本入金；在终端 **Wallet** 把 USDT 转到永续、把 USD 转到期权。期权链显示
行权价 600-690 的 10 个 call 和 10 个 put，带 mark、IV、Greeks 和压力保证金。

`./scripts/quickstart-orbstack.sh status` 查看 pod 和 CR 状态；`down` 删除命名空间和 demo 数据，
保留共享 CRD 和已构建镜像。单节点 TDengine 保存历史 K 线，不含 Prometheus/Grafana/Loki 可观测性栈；
适合首次体验，不是持久化生产 cell。

### 运行引擎

```shell
cd match_engine
cargo build --release
cargo run --release --bin matchengine-raft -- --id 1 --http-addr 127.0.0.1:21001
```

无需 `protoc`：build script 会自带。需要 Rust 1.89 或更高（edition 2024）。

### 启动本地集群

```shell
./scripts/test-cluster.sh
```

脚本会构建、启动四节点集群、初始化、添加 learner、变更成员，并从每个节点读回订单簿。使用
`--nodes N`、`--base-port`、`--keep`、`--no-fsync`、`status` 和 `stop` 控制。手动启动、成员变更、
故障演练和恢复见 [runbook](./docs/RUNBOOK.md)。

### 运行 demo

```shell
./scripts/demo-perp-mvp.sh               # 永续 V1：现货账本 + 永续账本 + 引擎 + worker + BFF
./scripts/demo-local-mvp.sh --terminal   # 现货 + 永续 + 行情 + 终端
./scripts/demo-pair.sh                   # 两个引擎 + 下单台
./scripts/market-data-system.sh          # 两个引擎 + 行情 WebSocket 服务
```

不用点击也能让订单簿动起来：保持栈运行，在另一个终端启动一个或两个模拟器：

```shell
python3 scripts/spot-sim.py --bff http://127.0.0.1:24900 --target btcusdt
python3 scripts/perp-sim.py --bff http://127.0.0.1:24900 \
  --mark-url http://127.0.0.1:24980/ready
```

ladder、仓位和 `ps`/`top` 选项见
[模拟器与资源占用指南](./docs/RUNBOOK.md#spot-perpetual-and-options-simulators)。

<a name="安全与部署边界"></a>
## 🔐 安全与部署边界

HTTP API 和 gRPC 监听器（HTTP 端口 + 1000、Raft、`MatchEngineApi` 和 events）按设计是**明文且
无鉴权**的。这是内部撮合平台，不是面向公网的网关：只绑定 loopback 或可信私网，防火墙封闭两个端口，
并在前面的 gateway 终止 TLS 和客户端认证。TLS/mTLS 和 API 鉴权是 [`TODO.md`](./TODO.md) 中的 P0
生产门禁，故意不放进撮合进程——在那里只会增加延迟，却保护不了公网面。

节点绑定非 loopback 地址时会打印警告。请求在进入 Raft 前于边缘受限：

| 面 | 限制 |
|---|---|
| 应用/管理 JSON body | 1 MiB（`MAX_REQUEST_BODY_BYTES`） |
| `client_order_id` | 1–128 字节，ASCII 字母/数字加 `. _ - :`；空值拒绝 |
| `/read` key | 1–128 可打印 ASCII 字节 |
| `/events` 页大小 | 1–1000 事件 |
| `/events` 长轮询等待 | 0–1000 ms（`wait_ms`） |
| `/write_batch` | 1–128 非嵌套请求，`client_order_id` 唯一 |
| gRPC Raft 消息 | 64 MiB（`MAX_MESSAGE_SIZE`） |
| gRPC 快照流 | 总共 256 MiB（`MAX_SNAPSHOT_BYTES`），每个 chunk 落盘前检查 |

非法 JSON/字段返回 `400`，超大 body 返回 `413`。复制的 `client_order_id` 去重表最多保留 262,144
条，key 上限同时限制内存。

<a name="性能"></a>
## 📊 性能

参考机器（Apple M4，Rust 1.93.1，release bench profile）的头条数据。仅订单簿的行不含 HTTP、Raft 和
WAL；复制行使用四个进程内 loopback voter 且关闭 WAL fsync。方法、分位数、持久化模式和注意事项见
[`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md)。

**笔记本占用。** 完整 12 进程的现货+永续 Rust 路径——两个引擎、两个账本、BFF、行情服务和 worker——在 debug
demo、两个模拟器交易时约 **257 MiB RSS**；release 且无终端约 **153 MiB**。`top` 采样繁忙的撮合和
ingestion 进程各 1–2% CPU。Vite dev server 是独立的约 130 MiB 开发进程；生产由 nginx 提供构建后的
静态文件。复现方法见
[bare-metal runbook](./docs/RUNBOOK.md#resource-footprint-on-a-laptop)。

**永续服务。** 100k 方向 mass-crash drill 在 ~0.24–0.29 s 内接受 50,000 个 auction 决策加 50,000
个 engine-order ADL 决策（决策 p99 ~12–18 µs）；发布 SLO 为 **决策 p99 ≤ 50 µs、drain ≤ 2 s**
（`PERP_SLO_CHECK=1 cargo bench --bench positions -- --check`）。开发机上 fill apply p50 ~0.75 µs /
p99 ~1.6 µs，10,000 仓位 funding 块约 6 ms。1M 仓位 fixture 恢复派生索引并编码约 49.6 MiB 快照；
每用户仓位/状态读保持在微秒级。见 [`perp_ledger/README.md`](./perp_ledger/README.md#verify)。

**期权账本。** 状态使用 copy-on-write（`Arc<OptionState>`）：快照在锁内做 O(1) clone，编码在锁外；
100k 仓位实测 **2 µs** clone、130 ms encode、38 ms write、6.28 MB，重叠写入复制状态约 8 ms。
`/metrics` 暴露 `options_snapshot_*` 和 `options_apply_cow_*`；1M 仓位验收复跑仍属于 #57。按合约的
`(contract,user)` 索引、增量 OI 计数和索引化历史分页让 risk/console/order 读不再扫描全表。

**Ledger-only 下单（OrbStack 实验室）。** 账本 API 把在途写入之后排队的 `Submit` 合并成一个
`Batch` Raft entry。BFF 在持久预留后返回 `202`；执行（dispatcher 的引擎写入和 bind）是之后独立的一步。

| 工作负载 | 结果 |
|---|---:|
| gRPC 持久 `PlaceIntent`，C=1 / 8 / 32 / 64 / 256 | 61.6 / 1,889 / 5,047 / **8,010** / **16,258** intents/s |
| BFF 下单（IOC，集群内 HTTP），C=1 / 8 / 32 / 64 / 128 | 220 / 844 / 2,795 / 4,244 / **6,752** orders/s |
| BFF 下单，C=128，两个 BFF 副本 | **8,907** orders/s |
| Execution drain，每条记录一次引擎写入 + 一次 bind | 实验室引擎 every-append fsync 下约 20–25 orders/s |

`202` 是持久预留，不是成交：dispatcher 对每条 outbox 记录执行一次引擎写入和一次账本 bind
（[`docs/QUEUE_OF_QUEUES.md`](./docs/QUEUE_OF_QUEUES.md)）。这些是 OrbStack 实验室三投票、
every-append fsync 的数字，不是 Apple M4 参考机；方法和每个并发度的分位数见
[`docs/ORDER_SYSTEM_BENCH.md`](./docs/ORDER_SYSTEM_BENCH.md)。

**订单簿与 apply-path 性能。** 索引化 parked stop、GTD deadline 和 pegged 订单移除了每次请求的
三个扫描；响应只在客户端等待时构建。

| 工作负载 | 结果 |
|---|---:|
| 订单簿深层 sweep（100 档） | 11.66M fills/s |
| 订单簿深层撤单 | 19.63M cancels/s |
| BBO advance / BBO query | 20.37M advances/s / 434.5M queries/s |
| 真实混合回放（add/cancel/amend/stop/iceberg/taker） | 3.09M ops/s |
| Peg discovery，5k 订单簿，无 peg | 0.41 µs/apply |
| Peg discovery，32 个 pegged 订单 | 2.3 µs/apply |
| `apply_path` 每 entry 分配（rest / cancel / fill） | 0.17 / 0.00 / 1.00 |
| 复制写，512 在途（预连接） | 114,484 writes/s，p99 5.76 ms |
| 复制写，1,024 在途（预连接） | 99,330 writes/s，p99 8.74 ms |
| 复制顺序 128 订单 batch | 227,319 orders/s |
| local-lease 线性一致读（1 / 64 读者） | 27,357 / 56,924 reads/s；p50 34.8 / 53.5 µs |
| local-lease follower read（1 / 64 读者） | 12,564 / 39,473 reads/s；p50 78.4 / 198.1 µs |
| 行情 feed（null sink） | 495k fills/s，8,192 帧队列 0 drop |
| WAL append / read，无 fsync（仅存储） | 2.15M / 5.66M entries/s |

仅订单簿数字是单进程最佳情况，不是端到端容量。四节点行使用 loopback 上的 3-of-4 quorum，所有节点在
同一进程；不建模跨主机网络延迟、独立磁盘竞争或主机故障。预连接写入在 512–1,024 在途时进入平台期。
every-append 持久化在单节点顺序路径低得多
（262 writes/s），而单节点 100 × 32 batch 可达 180k orders/s；权衡见 PERFORMANCE.md。

**推荐生产配置。** 为最大吞吐，保持 `RAFT_WAL_FSYNC_MS` 未设置（默认；至少四个 voter），保持
`RAFT_CORE_WORKERS` 未设置和 OpenRaft `300/1/0` 默认，使用 32–128 订单的 `/write_batch`。服务器
默认每节点限制 1,024 个并发 `/write`/`/write_batch`，超出返回 `429` 并应退避重试；把
`--max-inflight-writes` 降到 `512` 可在约 1,024 并发客户端时收紧尾部，设为 `0` 可关闭拒绝。仅在
NTP/PTP 保持时钟漂移有界时使用默认 local-lease 读，否则设置 `--read-policy read_index`。如果已确认
写入必须在非干净崩溃后存活，设置 `RAFT_WAL_FSYNC_MS=0` 并合批写入以摊销 fsync。不要使用 10 ms
fsync 模式、1 ms batch linger、1,024-entry payload/purge 设置、async WAL 或 thin LTO；它们都不如
默认值。见
[生产配置决策](./docs/PERFORMANCE.md#production-configuration-decisions-2026-11-08)。

## 🔭 可观测性界面

一个 Grafana dashboard 覆盖 Raft 和行情速率、scrape 健康、告警、operator reconcile/rollout 计数和
永续 worker 健康。`ledger-probe` Deployment 每 60 秒验证 BFF 202 handoff 和账本
`Σ user + clearing = 0` 不变量；`LedgerProbeDown`、`LedgerHandoffProbeFailed`、`LedgerClearingImbalance` 和
`LedgerProbeStale` 在失败时告警。实验室栈是
[`k8s_control_plane/deploy/prometheus/`](./k8s_control_plane/deploy/prometheus) 加上引擎/行情
`/metrics` 的 JSON→text bridge。安装、验证和其他视图见
[`docs/OBSERVABILITY.md`](./docs/OBSERVABILITY.md)。

![Grafana 实验室可观测性 dashboard](./docs/grafana-observability.png)

<a name="文档与测试"></a>
## 📚 文档与测试

**服务概览**
- [现货文档](./docs/spot/README.md) — 手续费扣减、账本设计、Raft 实现、恢复和流水线延迟。
- [永续文档](./docs/perp/README.md) — 设计、MVP、规模审计、行业笔记、mark price 和 liquidation/funding。
- [期权文档](./docs/options/README.md) — 调研、功能清单、设计原则和开放决策。
- [永续服务](./perp_ledger/README.md) — 账本、保证金/风险、mark、funding、liquidation/ADL、router、bridge、API 和命令。
- [期权服务](./options_ledger/README.md) — 账本、合约/风险、权利金与压力保证金、dispatcher/ingestor/bridge、到期结算、API 和命令。
- [现货服务](./ledger/README.md) — 账户/冻结、order intent/outbox、dispatcher、ingestor、HA、对账和扩展。
- [永续 V1 MVP](./docs/perp/PERPETUAL_MVP.md) — 一键栈、钱包桥、交易和仓位 walkthrough。
- [永续设计记录](./docs/perp/PERPETUAL_DESIGN.md) — 仓位/保证金、mark/funding、liquidation/insurance/ADL、bridge 和开放决策日志（当前契约：[`perp_ledger/README.md`](./perp_ledger/README.md)）。
- [永续规模审计](./docs/perp/PERPETUAL_SCALE_AUDIT.md) — 数千 symbol、约 1M 仓位、WAL/快照和分片计算。
- [永续行业笔记](./docs/perp/PERPETUAL_INDUSTRY_NOTES.md) — Binance/OKX/Bybit/Hyperliquid/dYdX/Deribit 机制和来源。
- [期权系统设计](./docs/options/OPTIONS_SYSTEM_DESIGN.md) — 下一个产品优先级：组件架构、contract-family supervisor、独立账本、定价/风险、到期结算和阶段门禁。
- [期权调研](./docs/options/OPTIONS_SYSTEM_SURVEY.md) — 精简的市场/功能调研、设计原则、复用映射和决策 O1–O12 的结果。
- [Mark price](./docs/perp/MARK_PRICE.md) — 公式、来源策略、错误码和示例。
- [Liquidation 与 funding](./docs/perp/LIQUIDATION_AND_FUNDING.md) — auction、ADL、insurance、socialized loss 和 funding sweep。
- [账本恢复矩阵](./docs/spot/LEDGER_RECOVERY_MATRIX.md) — 崩溃、驱逐、隔离和 resync 场景。
- [现货账本设计](./docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md) — 精简后的设计决策、冻结/复式记账依据、跨 cell 与数据库投影契约和未决项（当前契约：[`ledger/README.md`](./ledger/README.md)）。
- [账本 Raft 实现](./docs/spot/LEDGER_RAFT_IMPLEMENTATION.md) — 历史蓝图与架构/复用决策（当前契约：[`ledger/README.md`](./ledger/README.md)）。
- [备份与恢复](./docs/RAFT_BACKUP_RESTORE.md) — 共享演练契约和按服务的状态 digest。

**共享平台**
- [供应链](./.github/workflows/security.yml) — SHA 固定的 Actions、digest 固定的基础镜像、`scripts/check-pins.py`、RustSec `cargo audit` 和 SPDX SBOM 产物。
- [引擎 README](./match_engine/README_CN.md) — 构建/运行、引擎配置和内部结构。
- [API](./docs/API.md) — HTTP 应用/管理路由、gRPC Raft 服务和 `MatchEngineApi`。
- [产品 API 参考](./docs/API_REFERENCE.md) — Spot、Perpetual、Options 的 BFF REST、共享公共行情 WebSocket、统一 desk 私有流和 options listen-key 私有流。
- [存储](./docs/zh-CN/STORAGE.md) — WAL、快照、恢复和导出工具。
- [撮合](./docs/zh-CN/MATCHING.md) — 订单类型和改单规则。
- [撮合结果](./docs/MATCH_RESULTS.md) — 事件、游标和幂等。
- [测试](./docs/TESTING.md) — 集群套件、回放矩阵和故障测试。
- [性能](./docs/PERFORMANCE.md) — 测量基线和 methodology。
- [下单基准](./docs/ORDER_SYSTEM_BENCH.md) — ledger-only 下单吞吐、fsync 模式和 execution 延迟。
- [Queue-of-queues 合批](./docs/QUEUE_OF_QUEUES.md) — submit coalescer 和 dispatcher/ingestor 合批设计。
- [Kubernetes 行情](./docs/AERON_K8S_MESSAGE_BUS.md) — 消息总线、multicast 约束和 scale-out profile。
- [历史 K 线](./docs/HISTORICAL_BARS.md) — TDengine schema、精确 decimal 契约、HA 契约和测量；[交互式 Archify 导出](./docs/historical-bars-tdengine.html) 与 PNG 预览一起签入。
- [实验室可观测性](./docs/OBSERVABILITY.md) — HPA CPU 的 metrics-server、Prometheus bridge、operator 指标、告警、Grafana dashboard 和 Loki 日志。
- [Runbook](./docs/RUNBOOK.md) — 集群、升级、迁移和恢复流程。
- [第三方调研](./docs/THIRD_PARTY_INVESTIGATION.md) — 精简的外部引擎调研：结论、可借鉴经验和防护要点。
- [TODO](./TODO.md) — 当前优先级和路线图。

```shell
cargo test --manifest-path match_engine/Cargo.toml --locked
cargo test --manifest-path k8s_control_plane/Cargo.toml --locked
cargo test --manifest-path market_data_system/Cargo.toml --locked
cargo test --manifest-path order_system/Cargo.toml --locked
cargo test --manifest-path ledger/Cargo.toml
cargo test --manifest-path perp_ledger/Cargo.toml --locked
cargo test --manifest-path options_ledger/Cargo.toml --locked
```

## 🤝 联系方式与致谢

- Google Chat: [rshen.sy@gmail.com](https://chat.google.com/u/0/dm/rshen.sy@gmail.com)
- 本项目 fork 自 OpenRaft 项目的
  [example-raft-kv](https://github.com/datafuselabs/openraft/tree/main/example-raft-kv)。
- 特别感谢 Databend 社区和 Zhang Yanpo 的支持。

## 📄 License

MIT — 见 [`LICENSE`](./LICENSE)。

本项目始于 OpenRaft 项目
[example-raft-kv](https://github.com/datafuselabs/openraft/tree/main/example-raft-kv) 的 fork，
原项目采用 MIT 或 Apache-2.0 双许可。原始版权和许可声明继续适用于派生代码；本仓库以 `LICENSE`
中的 MIT 许可分发。
