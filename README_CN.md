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
[![Rust](https://img.shields.io/badge/rust-%E2%89%A5%201.95-orange.svg)](https://www.rust-lang.org)
[![云原生](https://img.shields.io/badge/%E4%BA%91%E5%8E%9F%E7%94%9F-Kubernetes%20%2B%20CRD-blue.svg)](#云原生设计)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](./LICENSE)
[![快照 v11](https://img.shields.io/badge/%E5%BF%AB%E7%85%A7-v11-blue.svg)](./docs)
[![行情线格式 v7](https://img.shields.io/badge/%E8%A1%8C%E6%83%85%20wire-v7-blue.svg)](./docs/MARKET_DATA_PLAN.md)
[![现货账本 wire v10](https://img.shields.io/badge/%E7%8E%B0%E8%B4%A7%E8%B4%A6%E6%9C%AC%20wire-v10-blue.svg)](./ledger/README.md)
[![永续 wire/snapshot v8](https://img.shields.io/badge/%E6%B0%B8%E7%BB%AD%20wire%2Fsnapshot-v8-blue.svg)](./perp_ledger/README.md)
[![期权 wire/snapshot v3](https://img.shields.io/badge/%E6%9C%9F%E6%9D%83%20wire%2Fsnapshot-v3-blue.svg)](./options_ledger/README.md)
[![交割 wire/snapshot v1](https://img.shields.io/badge/%E4%BA%A4%E5%89%B2%20wire%2Fsnapshot-v1-blue.svg)](./delivery_ledger/README.md)
[![WAL fsync: 可配置](https://img.shields.io/badge/WAL%20fsync-%E5%8F%AF%E9%85%8D%E7%BD%AE-blue.svg)](./docs/zh-CN/STORAGE.md)

**一套用于研究、教育、技术讨论以及持牌机构技术评估的确定性、Raft 复制撮合与清算内核。**

<sub>[English README](./README.md)</sub>

Matchengine Raft 是一个用 Rust 编写的**通用撮合、账本与清算基础设施项目**，为技术实验提供确定性
价格—时间撮合引擎、复制账本与清算流程、行情传输和 Kubernetes 原生运维能力。它**不是**开箱即用的
交易所、券商、清算机构、托管机构、支付服务或虚拟货币交易解决方案。

<span style="color: purple;">本项目是一个开源项目，用于演示如何由一人公司创建和维护交易所软件。</span>

> **网格交易——设计与实现中。** 平台正在设计和实现网格交易服务：产品账本原生策略子账户、纯确定性
> `grid-core` 状态机、BFF `/api/v1/grids` 路由与 Spot Grid 终端工作区。账本/BFF/终端 MVP 已在现有
> 现货标的（GBP/USD、SPYI/USD、XAU/USD）上线；成交驱动补单、复制准入控制与无状态网格 observer 已上线，
> 终端完整对齐（#69g：交互式图表区间、策略订单/成交/PnL/划转明细与共享 bot 组件）、专用网格
> 私有流推送、修订式 TP/SL 编辑与 drain/close 告警已上线；控制面接入（#69e）与公共网格 API
> 保障（#69f）仍在推进中。
> 详见 [网格交易功能规范](./docs/grid/GRID_TRADING_FUNCTIONAL_SPEC.md) 与
> [实施计划](./docs/grid/GRID_TRADING_IMPLEMENTATION_PLAN.md)。

**本页导航：** ☁️ [云原生设计](#云原生设计) · 🚚 [交割合约](#交割合约) ·
📈 [期权](#期权服务) · ♾️ [永续](#永续服务) · 💱 [现货](#现货服务) ·
🧮 [网格交易——设计与实现中](#网格交易服务) ·
🧱 [共享平台](#所有服务共用的基础) · 🏗️ [架构](#架构) · 🚀 [快速开始](#快速开始) ·
📊 [性能](#性能) · 📚 [文档与测试](#文档与测试) ·
⚖️ [项目定位与合规](#scope-and-compliance)。

## ✨ 为什么选择 Matchengine Raft

- **一套核心，五套产品服务。** 确定性价格-时间撮合引擎同时服务现货、永续、期权和交割合约市场，
  以及构建在现货账本之上的网格交易服务；各产品独立的账本与风险模型通过复制 outbox 流水线隔离，
  一个市场的流量或快照不会触碰另一个市场的余额。
- **云原生设计。** Kubernetes 是控制平面，而不是事后包装：`matching.io/v1` CRD 在 API server
  中保存期望状态，Lease 选举的 operator 在 quorum/release/capacity 门禁下协调 workload，无状态的
  BFF、终端、行情和 worker 副本与 Raft 投票者各自独立扩缩容。
- **交易所级精确记账。** 价格、数量、手续费和 PnL 从 API 输入到撮合、事件和快照都使用 18 位
  定点数，撮合路径没有 `f64`。
- **Ledger-first、崩溃安全的订单流。** BFF 提交持久预留后返回 `202`；复制 lease 选出唯一
  dispatcher 写入引擎，ingestor 按确定性日志顺序应用成交。重放、快照和备份/恢复完整保留这段历史。
- **真正可交易的前端。** 共享 React/TS 终端包含现货、永续、交割、期权、网格和钱包页面：实时
  WebSocket 订单簿与成交、K 线、下单票据、仓位与风险、TP/SL、抵押转账、带到期日的交割合约选择、
  chain-first 期权工作区、Spot Grid 网格工作区和响应式移动端。
- **一条脚本搭起完整本地实验室。** OrbStack quickstart 一次部署现货、永续、交割合约和实时多到期日
  QQQ/USD 期权链，以及行情、交易终端、历史存储和 Kubernetes 控制平面。
- **天然可观测。** 可查看日志、导出快照、复现成交、在内嵌控制台实时观察订单簿、抓取
  `/metrics`，并使用提供的 Grafana 与告警栈监控整个平台。

<a name="云原生设计"></a>
## ☁️ 云原生设计

Matchengine Raft 按 Kubernetes 原生平台构建，而不是把一组进程简单塞进容器。控制平面、生命周期
和运维都是声明式、云原生的：

- **期望状态保存在 Kubernetes API server。** `matching.io/v1` CRD 描述引擎、账本、期权目录、
  交割 cell、行情、下单系统和终端。Lease 选举的 operator 渲染 workload、PDB、NetworkPolicy、ConfigMap 和
  Ingress，引导 Raft、应用 symbol 配置，并且只在 `LiveContract` 只读模型真正变化时写入；没有任何
  组件直接写 etcd。
- **带门禁的安全滚动运维。** operator 在 readiness、quorum、release 和 capacity 门禁后逐 Pod
  滚动，在有限窗口内保留过期 PVC，并支持跨 shard cutover/rollback。按 target 的 Lease/HPA 控制、
  PDB、优雅 drain、签名备份/演练 bundle 和服务状态 digest 都是平台契约的一部分。
- **无状态边缘，复制状态。** 下单 BFF、交易终端、行情服务和 worker supervisor 是无状态或
  leader 选举副本，可水平扩展；撮合引擎和现货/永续/期权/交割账本把复制状态保存在带分段 WAL 和原子
  快照的 Raft 投票者中。worker 通过复制 lease 发现领导权，而不是依赖 Pod 本地锁。
- **从笔记本到生产同构。** OrbStack quickstart 在回环端口 8080/8099/18081 上运行同一套 CRD、
  operator、ingress 前门、行情历史存储、BFF 和终端，无需保持端口转发 shell；kustomize overlay
  和 digest 固定的镜像把同一拓扑带到生产集群。指标、`/health`/`/ready` 探针、内嵌账本控制台、
  Grafana dashboard 和结构化日志让平台默认可观测。

<a name="three-services-one-platform"></a><a name="five-product-services-one-platform"></a>
## 🌐 五套产品服务，一套平台

| | 🚚 **交割合约服务** | 📈 **期权服务** | ♾️ **永续服务** | 💱 **现货服务** | 🧮 **网格交易服务** *(设计与实现中)* |
|---|---|---|---|---|---|
| **产品** | 带到期日、现金交割的反向（币本位保证金）季度合约，BTC/ETH 当季 + 次季 | 面向高流动性 ETF/法币标的（参考 QQQ/USD）的欧式现金交割单腿期权 | USDT 本位线性永续，逐仓保证金与 mark price 风险 | 现货交易，预冻结、maker/taker 手续费与按资产结算 | 基于现有现货标的（GBP/USD、SPYI/USD、XAU/USD）的现货网格策略：等差价格阶梯、独立策略子账户、TP/SL、运行中追加/提取资金。**状态：账本/BFF/终端 MVP 与成交驱动补单、准入控制、网格 observer、专用私有流、TP/SL 编辑与终端完整对齐已上线；控制面接入与公共 API 保障仍在推进中** |
| **核心账本** | [`delivery_ledger/`](./delivery_ledger/README.md) — 独立 OpenRaft group，wire **v1**、snapshot **v1**（`MRDLVSNAP`） | [`options_ledger/`](./options_ledger/README.md) — 独立 OpenRaft group，wire **v3**、snapshot **v5** | [`perp_ledger/`](./perp_ledger/README.md) — 独立 OpenRaft group，wire **v8**、snapshot **v9** | [`ledger/`](./ledger/README.md) — 独立 OpenRaft group，wire **v10**、snapshot **v14** | [`grid-core/`](./grid-core/README.md) 纯状态机 + [`ledger/`](./ledger/README.md) 策略子账户、成交驱动网格生命周期与准入控制（wire **v10**、snapshot **v14**） |
| **下单链路** | `PlaceDeliveryIntent` → `delivery-dispatcher` → engine → `delivery-ingestor` → 反向仓位 | `PlaceOptionIntent` → dispatcher → engine → ingestor → position | `PlacePerpIntent` → `perp-dispatcher` → engine → `perp-ingestor`/D21 router → position | `PlaceIntent` → dispatcher → engine → ingestor → 冻结/手续费 | `CreateGrid`/`FenceGrid`/`TransferStrategyFund` → 现货账本策略子账户与子订单 intent → dispatcher → engine（post-only 阶梯）；成交回补钩子待接入 |
| **风险模型** | 逐仓币本位保证金、无 funding、mark 触发强平/ADL、close-only 截止、到期窗口结算与保险/短缺 | 压力 IM/MM、5×/8× 卖方上限、close-only 与强制平仓 | 逐仓保证金、杠杆档位、mark、funding、liquidation/ADL/insurance | 预冻结、精确手续费、无仓位风险 | 独立策略账户、base/quote 资金包络、确定性 `required_reserve`/`takeable`、标的 tick/lot 规则、复制策略与 kill switch |
| **特色能力** | 当季 + 次季带日期选择器、30 分钟指数均值结算、现货↔交割币本位桥、worker supervisor、`DeliveryLedgerService` cell | Chain-first 终端、500 档窗口化链、每日到期轮换、兼容 API | Mark 触发 TP/SL、多场所 mark、engine-order ADL + backstop auction、现货↔永续抵押桥 | `Submit` 合批、`SubmitBatch`、claim/lease outbox、18 位定点精确记账 | 确定性 `grid-core`、`AccountOwner::Strategy` 子账户、`/api/v1/grids` 路由、Spot Grid 终端（`?view=grid`）、GBP/USD、SPYI/USD 与 XAU/USD 实盘标的；详见 [实施计划](./docs/grid/GRID_TRADING_IMPLEMENTATION_PLAN.md) |
| **快速体验** | `./scripts/quickstart-orbstack.sh` → `/?view=delivery` | `./scripts/quickstart-orbstack.sh` | `./scripts/demo-perp-mvp.sh` | `./scripts/demo-local-mvp.sh --terminal` | OrbStack 实验室 `/?view=grid` · `./scripts/demo-spot-grid.sh` |

**流动性：** [liquidity-rs](https://github.com/raymondshe/liquidity-rs) 是本交易所的流动性方案，
覆盖现货、永续、期权和交割合约市场，并可与网格策略配合提供流动性。

<a name="交割合约"></a><a name="交割合约下一优先产品"></a>
## 🚚 交割合约——反向 COIN-M 季度合约

交割合约 V1 已在 OrbStack 实验室**端到端实现**：参考 COIN-M 的带到期日、现金交割、反向
（币本位保证金）季度合约，运行 BTC/USD 与 ETH/USD 当季 + 次季合约（`BTCUSD_QUARTER`、
`BTCUSD_NEXT_QUARTER`、`ETHUSD_QUARTER`、`ETHUSD_NEXT_QUARTER`）并显示到期日。保证金、手续费、
盈亏均以标的币计价结算；无 funding；到期日为 3/6/9/12 月最后一个周五 08:00 UTC；到期前 10 分钟
进入 close-only；结算价为最后 30 分钟内每秒指数样本的算术平均（1,800 个样本）。

<a href="./docs/delivery-futures.html"><img src="./docs/delivery-futures.png" alt="交割合约 V1 架构：BFF/API/终端、每个抵押币一个交割账本 cell、承载 dispatcher/ingestor/bridge/mark/expiry/liquidator 子进程的 worker supervisor、现货托管桥、打包 supervisor 引擎 shard、行情服务与通过 DeliveryLedgerService 管理的 Lease 选举 operator" width="1000"></a>

<p align="center"><em>交割合约 V1：每个抵押币一个独立反向交割账本 cell，每个 cell 一套 supervisor
管理的 worker，一个打包 supervisor 引擎 shard，共享现货托管桥与 Lease 选举控制平面。🖼️
<a href="./docs/delivery-futures.html">打开交互图</a>。</em></p>

- **[`delivery_ledger/`](./delivery_ledger/README.md)** — 独立 OpenRaft group，wire **v1** /
  snapshot **v1**（`MRDLVSNAP`）：反向合约乘数数学、币本位档位 IM/MM、调和入场价、base-coin
  手续费/PnL、`Listed → Trading → CloseOnly → ExpiryHalt → Settling → Settled → Delisted` 生命周期、
  分页幂等结算与保险/短缺（余额永不为负）、D21 路由 posting，以及 `delivery-ledger`/`delivery-cli`/
  worker 二进制。`delivery-dispatcher` 是唯一引擎写入者；`delivery-ingestor` 按序应用成交；
  `delivery-bridge` 在现货托管账户与交割账户间搬移 base coin；`delivery-expiry` 驱动截止/停机/
  结算；`delivery-liquidator` 提交反向 mark 强平提案并在 `ExpiryHalt` 停止；`delivery-mark` 发布
  index/mark 与滚动结算窗口（V1 `--live` mark 等于现货指数，实时抓取失败时发布不健康
  mark 且不写 checkpoint；`mockIndex` 仅用于离线模式；basis 字段为 0）。
- **控制平面** — manager/operator 管理 `DeliveryLedgerService` cell：校验合约与现货路由，渲染 Raft
  StatefulSet、API/headless/mark Service、bootstrap 与 worker ConfigMap、PDB、NetworkPolicy 以及每个
  cell 一个 worker-supervisor Deployment，并写入 cell 状态/condition。`OrderSystem` delivery target
  携带账本/mark 地址和合约条款。
- **BFF 与终端** — `order_system/` 提供 `Product::Delivery`、币本位冻结与反向保证金/手续费估算、
  合约状态与 mark 健康/价格带门禁、共享下单/条件单/钱包路由，以及原生
  `/delivery/v1/{contracts,mark/{symbol},positions,account,orders,settlements}` 读接口。反向
  reduce-only 交割订单不占初始保证金，下单、条件单和改单均只冻结 base-coin 手续费预留；BFF 与
  账本会拒绝仅含 mock 的 live mark 或超过 `maxMarkDeviationBps` 的跳变。终端 **Delivery** 页面
  （`/?view=delivery`）显示带到期日的合约选择、合约信息条（阶段/到期倒计时/乘数/mark）、整数合约
  反向票据、仓位/订单及 Delivery 钱包账户与现货↔交割转账。
- **Quickstart 实验室** — `match-quickstart` 运行 `delivery-btc` 与 `delivery-eth`（合约 1/2，symbol
  101–104，API 端口 7500/7510，mark 端口 7505/7515），共享一个打包 `quick-delivery` supervisor
  引擎 shard（槽位 21301–21304）以及按 cell 管理的 worker supervisor。

![实时 BTC/USD 与 ETH/USD 交割合约交易终端](./docs/delivery/trading-terminal-delivery.png)

*OrbStack quickstart 上的实时 BTC/USD 与 ETH/USD 交割合约交易终端：带到期日的合约选择器、显示阶段/到期/mark 的合约信息条、反向合约票据、仓位/订单与 Delivery 钱包桥。*

V1 架构、决策 D1–D16、剩余工作和详细状态见 [`docs/delivery/README.md`](./docs/delivery/README.md)；
设计记录见 [`DELIVERY_FUTURES_DESIGN.md`](./docs/delivery/DELIVERY_FUTURES_DESIGN.md)，产品机制见
[`DELIVERY_FUTURES_SURVEY.md`](./docs/delivery/DELIVERY_FUTURES_SURVEY.md)，源码复用映射见
[`DELIVERY_FUTURES_REUSE_MAP.md`](./docs/delivery/DELIVERY_FUTURES_REUSE_MAP.md)。季度挂牌/移仓
规划器通过 `spec.listing` 按需启用；SMA basis/多场所指数细化、`/dapi/v1` 兼容与规模/故障演练加固
仍在规划中。

<a name="期权服务"></a>
## 📈 期权——账本、定价、控制平面与交易终端

期权 V1 与永续服务并行，拥有独立的 OpenRaft 账本和发布节奏。它支持单一高流动性标的上的欧式、
现金交割、单腿合约——参考部署为 QQQ/USD——每个合约复用一个不变的 engine/Raft group。账本外的
[`options-pricer`](./options_ledger/README.md) 计算 Black-Scholes mark、bid/ask IV、Greeks 和
QQQ/USD 压力 checkpoint，发布 NATS mark/IV/Greeks 视图并提供有界的 `/v1/chain` 与
`/v1/surface` 读模型。

期权 BFF 在 [`order_system/`](./order_system/README.md) 中增加 ledger-only 期权 target、
原生 `/options/v1` 账户/持仓/保证金/链/订单读接口，以及带签名的 `/eapi/v1` 兼容 REST
子集。`options-expiry` 与 `options-risk` 负责确定性到期结算和带保险/短缺瀑布的健康触发强平；
risk 与 expiry 作为一个 `options-worker-supervisor` pod 的批处理子进程运行，每个 cell 一套，
因此新增行权价或日期只需替换受影响的配置与 worker。每个合约缓存 30 秒的 replicated spec，并在
合约 settled 后短路轮询，避免大链的空闲轮询变成每 tick 每合约一次账本读取。

新合约引擎会向行情服务注册，行情服务无需重启即可增加对应 feed、WebSocket 流和 TDengine 历史。
期权卖方缴纳基于压力测试的保证金，并可在策略上限内对空头使用杠杆（标准 5×、做市商 8×）；
买方权利金全额支付，且权利金永远不是保证金基数。终端采用 chain-first 布局：到期与行权价过滤、
500 档窗口化双边 call/put 链、合约/标的图表、带 BFF 回退的实时 WebSocket 盘口与成交、保证金/
杠杆票据、加保证金/抵押流程、持仓/订单/行权历史以及手机底部面板。选中的合约复用终端统一的
`/md/ws`，账户/订单推送使用 `/private/stream`；只有当前活跃的浏览器标签页持有这两个 socket。

定价、IV、Greeks 和 mark 留在账本之外；到期、自动行权和现金结算由账本确定性执行。每日日期会
物化为 `<target>-<YYMMDD>` supervisor shard。`placement.templateShard` 将克隆模板与生成前缀分开，
`SymbolShard.spec.workloadName` 让 catalog 重命名原地接管现有 StatefulSet、Service 和 PVC，
而不是重建每个合约的引擎状态。日期退市并超过保留期后，其 catalog CR 和 date shard 会被清理；
已退役的模板只暂停。移除 target 或引擎 shard 不会让到期链订单永久卡住：dispatcher 仍会领取并
直接终结 halted 或已过截止时间合约的撤单/下单/改单 outbox 记录（无需引擎写入），`options-expiry`
也会从账本合约目录发现渲染 worker 配置中缺失的合约。期权账本的 copy-on-write 快照、索引化读和历史分页已在
[验收表](./docs/options/OPTIONS_LEDGER_ACCEPTANCE.md) 中通过 100k/1M 仓位验证。组合单/RFQ、
美式行权、实物交割和组合保证金明确放在后续阶段。

### 🔭 到期与结算前景

V1 已经把完整到期生命周期实现为确定性、可重启恢复的账本操作：cutoff/close-only → 到期 halt
并撤销工作订单 → 来源 quorum 结算价与已发布证据 → ITM 自动行权 → 精确现金记账、手续费和
insurance/shortfall 瀑布 → 不可变结算记录、退市和保留期清理。每日日期通过同一个 operator 和
supervisor shard 物化与退役。以下预测是方向性的，并在 [`TODO.md`](./TODO.md) 中作为规划清单跟踪
（不构成发布承诺）：

| 阶段 | 重点 | 方向 |
|---|---|---|
| **当前 — V1 基线** | 单腿欧式现金结算 | 每日到期轮换、close-only/到期 halt、来源 quorum 结算、自动行权、零和现金记账、insurance/shortfall 瀑布、结算证据与 tombstone 保留 |
| **近期 — P2 预测** | 结算透明度和运维工具 | 发布并监控结算指数来源/quorum/兜底规则，增加缺源/争议/恢复演练与告警、到期/结算通知和终端预览（预期内在价值、行权/结算历史）、cash-secured put 策略、大链到期/结算 soak 以及期权账本用户范围分片 |
| **远期 — P3 预测** | 产品深度 | 多腿/组合行权与结算净额、RFQ/block/组合执行；如有产品需求再评估美式行权或实物交割；期货/永续期权和多标的链；组合/SPAN 跨产品保证金和链上机制 |

<p align="center"><strong>📈 期权架构</strong></p>

<p align="center">
  <a href="./docs/options/options-system-architecture.html"><img src="./docs/options/options-system-architecture.svg" alt="期权架构：chain-first 终端与 BFF、每个标的一个期权账本、dispatcher 与 ingestor、3-pod supervisor 合约族 shard 中每合约一个 3 投票引擎组、账本外 pricer/risk、supervisor 管理的 expiry/risk worker、行情发现和 Kubernetes 控制平面" width="1000"></a>
</p>

<p align="center"><em>期权复用同一套模式：每个合约一个不变的 3 投票引擎组，打包进 3-pod supervisor 合约族 shard；每个标的一个独立期权账本，以及一对 dispatcher/ingestor。定价、mark 和 IV 留在账本之外；risk/expiry 以及 dispatcher/ingestor/bridge 每个 cell 作为一个合并的 worker-supervisor pod 子进程运行。🖼️ <a href="./docs/options/options-system-architecture.html">打开交互图</a> · <a href="./docs/options/OPTIONS_SYSTEM_DESIGN.md">期权设计</a>。</em></p>

[期权账本 →](./options_ledger/README.md) ·
[架构与 V1 设计 →](./docs/options/OPTIONS_SYSTEM_DESIGN.md) ·
[实时合约 billboard（read model）→](./docs/CONTRACT_BILLBOARD.md) ·
[交易 UI →](./docs/options/OPTIONS_TRADING_UI.md) ·
[兼容 API →](./docs/API_REFERENCE.md) ·
[保证金与卖方杠杆 →](./docs/options/OPTIONS_MARGIN_AND_LEVERAGE.md) ·
[期权调研摘要与决策 O1–O12 →](./docs/options/OPTIONS_SYSTEM_SURVEY.md)

### 期权组件

| 组件 | 职责 |
|---|---|
| [`options_ledger/`](./options_ledger/README.md) | Raft 账本：合约、USD 抵押/冻结、带符号持仓、风险策略/检查点/mark、权利金/IM 预留、intent/outbox 和到期结算 |
| `options-dispatcher` | 唯一 engine 写入者：在复制 lease 下领取 outbox 记录，按 target 分组并合并为一个 engine `Batch` |
| `options-ingestor` | 有序成交/生命周期摄取（`ApplyOptionEvents`），`--ingest` 模式下每个 target 一个循环 |
| `options-bridge` | 现货托管 ↔ 期权抵押桥：deposit/withdraw、对账、卡住转账报告和 `bridge_not_backed` 门禁 |
| `options-cli` | 合约/账户/持仓/风险/结算管理、成员管理、统计、state digest 和 pending-outbox 读取 |
| `options-worker-supervisor` | 每个 cell 运行一个 `options-risk` 和一个 `options-expiry` 子进程（按合约条款读取渲染配置），失败按退避重启，并提供 `/health`、`/ready`、`/processes` |
| [`trading_terminal/`](./trading_terminal/README.md) | Chain-first 期权页：窗口化链、合约/标的图表、实时盘口/成交、保证金票据、加保证金流程和手机底部面板 |
| [`k8s_control_plane/`](./k8s_control_plane/README.md) | `OptionLedgerService` cell、合约族/发现门禁、上市/到期状态和期权备份 |
| 合约族 supervisor | 复用现有 `supervisor` 模式：每个 underlying/容量桶一个 3-pod shard，每 pod 每合约一个单 symbol 引擎子进程，`processes.json` 支持每日到期轮换的增删；热/单合约仍可用 dedicated shard（[grouping note](./docs/options/OPTIONS_ENGINE_GROUPING.md)）。 |

![实时 QQQ/USD 期权交易终端](./docs/options/trading-terminal-options.png)

*OrbStack quickstart 上的实时 QQQ/USD 期权终端：围绕实时指数的每日到期链、chain/book 切换、mark/Greeks 条和 ledger 保证金票据。*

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
比例释放保证金（全平释放全部保证金）。reduce-only 订单不能反向开仓，同一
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

- **Mark（`perp-mark`）。** 聚合 OKX、Bybit、Gate.io 等主流场所的实时报价（或规范化文件/mock），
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

![永续交易终端：mark/index、仓位和抵押钱包](./docs/perp/trading-terminal-perp.png)

*共享终端在永续模式：mark/index、funding 倒计时、保证金/风险卡片、带 ROE 和 reduce-only 平仓的仓位、TP/SL 编辑器和条件单页。*

面向浏览器/合作伙伴的永续 REST 与公开 WebSocket 契约见
[产品 API 参考](./docs/API_REFERENCE.md#4-perpetual-bff)。内部 gRPC `LedgerApi` 使用 protobuf
envelope 和版本化 postcard payload：`GetUserState` 为 BFF 返回一致的每用户视图，JSON `Read` 面覆盖
stats、instrument、position、risk、liquidations、funding、insurance、conditional、target、binding、
bridge 状态、outbox 和 lease 统计。完整 key 与命令见
[`perp_ledger/README.md`](./perp_ledger/README.md)。

用 `./scripts/demo-perp-mvp.sh` 运行（`MVP_SMOKE=1 ./scripts/demo-perp-mvp.sh` 可执行完整自测后
退出），或用 `./scripts/demo-local-mvp.sh --terminal` 体验现货 + 永续与终端。设计与运维文档：
[永续文档](./docs/perp/README.md) ·
[V1 合约规范](./docs/perp/PERPETUAL_V1_CONTRACT.md) ·
[容量预算](./docs/perp/PERPETUAL_CAPACITY_BUDGET.md) ·
[设计记录](./docs/perp/PERPETUAL_DESIGN.md) ·
[MVP 流程](./docs/perp/PERPETUAL_MVP.md) ·
[mark price](./docs/perp/MARK_PRICE.md) ·
[liquidation 与 funding](./docs/perp/LIQUIDATION_AND_FUNDING.md)。

<a name="现货服务"></a>
## 💱 现货服务

现货服务是资产基础：每个 symbol 一个确定性撮合引擎、一个独立的 Raft 账本管理余额/冻结/订单
intent，以及 ledger-only 下单契约。它已完整实现并端到端验证，包括三投票 failover、精确手续费
结算、对账和共享备份/恢复演练。面向浏览器/合作伙伴的 REST 与公开 WebSocket 契约见
[产品 API 参考](./docs/API_REFERENCE.md#3-spot-bff)。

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

![现货交易终端：订单簿、成交和实时 K 线](./docs/spot/trading-terminal-spot.png)

*共享终端在现货模式：行情驱动的订单簿、成交、历史 K 线和账本钱包。*

用 `./scripts/demo-local-mvp.sh --terminal` 运行（现货 + 永续栈，终端位于
`http://127.0.0.1:24900`），用 `./scripts/demo-pair.sh` 体验两个引擎 + 下单台，或用
`./scripts/test-cluster.sh` 演练四节点引擎集群与成员变更。节点、dispatcher 和 ingestor 命令见
[`ledger/README.md`](./ledger/README.md)，手续费、恢复、扩展和设计说明见
[现货文档](./docs/spot/README.md)。

<a name="网格交易服务"></a>
## 🧮 网格交易服务

网格交易是当前活跃的**产品线**，构建在现货账本的策略子账户与纯确定性的
[`grid-core/`](./grid-core/README.md) 状态机之上。BFF `/api/v1/grids` 路由和 Spot Grid 终端工作区
（`?view=grid`）已在现有现货标的（GBP/USD、SPYI/USD、XAU/USD）上线：终端采用主流现货网格工作流，提供
实时 `1s/1m/5m/15m/30m/1H/4H/1D` K 线、MA/EMA/BOLL/VWAP 指标与网格价位覆盖、带指示性收益/单格下单量预览的分步创建票据，以及可筛选的 **My Grids**
策略组合、生命周期操作和运行中追加/提取资金。成交驱动补单、复制准入控制、无状态网格 observer、
交互式图表区间控制、策略订单/成交/PnL/划转明细、专用网格私有流、修订式 TP/SL 编辑、drain/close
告警与共享 bot 组件已实现；控制面接入与公共 API 保障仍在推进中；详见 [功能规范](./docs/grid/GRID_TRADING_FUNCTIONAL_SPEC.md)、
[架构设计](./docs/grid/GRID_TRADING_ARCHITECTURE.md) 和
[实施计划](./docs/grid/GRID_TRADING_IMPLEMENTATION_PLAN.md)。

<p align="center"><strong>🧮 网格交易架构</strong></p>

<p align="center">
  <a href="./docs/grid/grid-trading-architecture.html"><img src="./docs/grid/grid-trading-architecture.svg" alt="网格交易服务架构：原生网格 API 与终端连接无状态下单 BFF，三个产品账本 cell 各自拥有策略子账户或仓位、网格状态与 outbox，现有 dispatcher、撮合引擎与 ingestor 通过共享 grid-core 完成原子成交结算，grid-observer 读取公开行情并提交带证据的决策，控制平面复用现有产品 release train" width="1000"></a>
</p>

<p align="center"><em>产品账本原生网格架构（方案 C）：每个产品账本拥有策略子账户、网格状态、子订单 intent 与通过共享确定性 <code>grid-core</code> 完成的原子成交回调；现有 dispatcher/ingestor 仍是唯一引擎路径，<code>grid-observer</code> 提交带证据的决策，控制平面复用现有产品 release train。目标架构：现货账本/BFF/终端 MVP、成交补单、准入控制与 <code>grid-observer</code> 已上线，永续/交割适配器仍在实现中。🖼️ <a href="./docs/grid/grid-trading-architecture.html">打开交互图</a> · <a href="./docs/grid/GRID_TRADING_ARCHITECTURE.md">架构设计</a>。</em></p>

![实时 OrbStack Spot Grid 终端：GBP/USD 区间图表、现货网格创建票据和运行中的网格组合](./docs/grid/trading-terminal-grid.png)

*实时 OrbStack Spot Grid 工作区：`/md/klines` K 线、MA/EMA/BOLL/VWAP 与网格/TP/SL 覆盖、现货网格创建票据，以及
**My Grids** 中运行中的 GBP/USD 策略。*

<a name="所有服务共用的基础"></a>
## 🧱 所有服务共用的基础

以下组件由现货、永续、期权和交割合约服务共用。各服务的区别在账本、订单 intent 类型和风险模型，不在
撮合、行情和运维基础。

| 组件 | 提供的能力 | 使用方 | README |
|---|---|---|---|
| [`match_engine/`](./match_engine/README.md) | 确定性价格-时间订单簿、完整订单类型、18 位定点、Raft/WAL/快照、复制事件和行情 tap | 全部四套——每个服务每个 symbol 一个引擎 group | [引擎](./match_engine/README.md) |
| [`market_data_system/`](./market_data_system/README.md) | Aeron/NATS/JSONL 消费、交易所风格 WebSocket、TDengine 历史 K 线和公开 `markPrice` 流 | 全部四套——现货/期权订单簿与成交、永续和交割 mark/index | [行情](./market_data_system/README.md) |
| [`order_system/`](./order_system/README.md) | 无状态下单 BFF/WebUI，现货、永续、期权和交割 target、钱包桥、仓位、原生 `/delivery/v1` 读接口和借用的 交易所风格 REST 子集 | 全部四套 | [下单台](./order_system/README.md) |
| [`trading_terminal/`](./trading_terminal/README.md) | React/TS 交易所风格终端，Spots/Perpetuals/Delivery/Options/Wallet 页面、一个公共 + 一个私有 socket、交割合约信息条、chain-first 期权页、K 线、仓位和条件单 | 全部四套 | [终端](./trading_terminal/README.md) |
| [`liquidity-rs`](https://github.com/raymondshe/liquidity-rs) | 现货、永续和期权市场的流动性方案 | 现货、永续、期权 | [流动性](https://github.com/raymondshe/liquidity-rs#readme) |
| [`k8s_control_plane/`](./k8s_control_plane/README.md) | CRD、Lease 选举 operator、渲染/滚动、`LedgerService`、`PerpLedgerService`、`OptionLedgerService`、`DeliveryLedgerService`、行情、下单系统、终端和签名备份 | 全部四套 | [控制平面](./k8s_control_plane/README.md) |
| [`match_engine::store`](./docs/STORAGE.md) | 分段 WAL、原子快照、恢复和带服务状态 digest 的可移植备份/校验/恢复 bundle | 引擎和全部四个账本服务（备份 kind 当前覆盖现货/永续/期权） | [存储](./docs/zh-CN/STORAGE.md) · [备份演练](./docs/RAFT_BACKUP_RESTORE.md) |
| [`shared/service/`](./shared/service/) | `matchengine-service`：Kubernetes `Lease` 客户端/管理器、SIGTERM/Ctrl-C 优雅关闭、`now_ms` 与 Origin/action-header 防护 | 引擎、全部四个账本、下单台和行情服务 | [共享组件](./docs/SHARED_COMPONENTS.md) |
| [`shared/ledger-kit/`](./shared/ledger-kit/) | `matchengine-ledger-kit`：版本化 wire 编码、保持各产品 proto 包名的通用 Raft gRPC 传输、submit 合批、redirect/bootstrap 辅助和抵押桥状态机 | 全部四个账本 crate | [共享组件](./docs/SHARED_COMPONENTS.md) |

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
  现货账本和永续账本；见
  [`docs/RAFT_BACKUP_RESTORE.md`](./docs/RAFT_BACKUP_RESTORE.md)。

### 行情与历史 K 线

- **确定性 feed**：leader-gated shadow book、BBO、depth 快照/增量、生命周期事件、OHLC bar 和紧凑
  二进制 wire（v7），带严格参考解码器。
- **传输**：feature-gated Aeron（流 2001–2007 加 stream-2010 快照请求）和直接 NATS；独立服务也接受
  JSONL 回放。
- **交易所风格 WebSocket**：`<symbol>@bookTicker`、`@trade`、`@depth`、`@kline_*`、
  `@markPrice` 和 status 流；实时 `UNSUBSCRIBE`/`SUBSCRIBE`、conflation、连接/订阅/字节预算和
  4,096 客户端 fan-out 验证。期权市场使用 `/market` 与 `/public` 别名，以及
  [`OPTIONS_WEBSOCKETS.md`](./docs/options/OPTIONS_WEBSOCKETS.md) 记录的私有 listen-key
  `/private/stream` 推送。
- **TDengine 历史**：稀疏成交 `1s` bar 加 `1m`/`5m` rollup，读时 `INTERVAL` 生成更粗粒度，端到端
  精确 decimal 文本，按 symbol 的 writer Lease、REST 尾部回填和 `/klines` / `/bars` / WS 回放。
  见 [`docs/HISTORICAL_BARS.md`](./docs/HISTORICAL_BARS.md)。

### 下单与终端

BFF 无状态并服务所有用户：target 列表描述每个引擎/symbol，可选 `ledgerAddr`（现货）、
`perpLedgerAddr`/`perpInstrument`/`perpTarget`（永续）、`optionsLedgerAddr`/`optionsContract`/
`optionsTarget`（期权）或 `deliveryLedgerAddr`/`deliveryContract`/`deliveryTarget`/
`deliveryMarkAddr`（交割）。现货 target 默认 ledger-only 下单；永续 target 通过
`PlacePerpIntent` 预留保证金；交割 target 通过 `PlaceDeliveryIntent` 预留币本位抵押品，并执行
合约状态与 mark 健康/新鲜度/价格带门禁。一秒 target 缓存保护引擎免受每客户端轮询，终端从行情
WebSocket 读取订单簿和成交。React 终端是同一个 SPA 的 **Spots / Perpetuals / Delivery / Options /
Wallet** 页面，包含交易所风格订单簿、K 线、下单票据、钱包转账、Positions/条件单页、带到期日的
交割合约工作区和 chain-first 期权工作区。下单经 BFF，浏览器绝不调用引擎 `/write`。

终端同时只保留一个公共 `/md/ws`（可选的 `/mdopt/ws` 期权 cell 回退是唯一例外）和一个私有 socket。
`LiveTabProvider` 通过 2 秒 lease 选出一个可见/正在交互的浏览器标签页；后台标签页释放连接，并显示
待机提示和 **Use here** 接管按钮。用户 id、当前视图、市场与筛选条件在刷新后保留，新构建只显示明确
的 Reload 提示而不会在会话中静默刷新，离开 Options 时会清除其查询参数。Wallet 页面复用永续 target
的 desk 私有流推送永续与共享现货余额以及实时仓位/风险，在 Delivery 账户显示交割抵押品与币本位桥
转账；期权抵押品与待处理转账按自适应节奏对账；期权票据的保证金报价按需获取，提交时用 stale-risk
重试而不是后台轮询。`data-live-tab` 与 `data-private-sockets` 暴露诊断状态。

### Kubernetes 控制平面

- 十八个 `matching.io/v1` CRD：十七个控制平面类型（十六个期望状态类型，包括
  `LedgerService`、`PerpLedgerService`、`DeliveryLedgerService`、期权目录
  `OptionUnderlying`/`OptionExpiry`/`OptionSeries`/`OptionsRiskPolicy`/`OptionLedgerService`、
  `MarketDataService`、`OrderSystem` 和 `TradingTerminal`，加上 operator 写入的 `LiveContract`
  只读模型），以及行情服务读取的辅助 `MarketDataRegistration` CRD。期望状态保存在 Kubernetes API
  server，绝不直接写 etcd。
- Lease 选举 operator 应用/清理 workload、引导 Raft、应用 symbol 配置、在 quorum/release/capacity
  门禁后逐 Pod 滚动、在有限窗口内保留过期 PVC 后清理，并执行跨 shard cutover/rollback；同时为每个
  现货、永续和期权合约投影一个 `LiveContract` 只读对象（terms、engine/feed/ledger 引用、grouping、
  phase、ready 和单调 revision），仅在内容变化时写入；期权合约还带有按 family 的 `group` 块
  （phase、close-only 标志和 chain revision），终端、行情和 worker 只刷新受影响的 family；另带
  不可变结算块和退市 tombstone，在保留期后清理。
- 永续 cell 获得专用引擎 shard、`PerpLedgerService` StatefulSet、dispatcher/ingestor/bridge
  Deployment、instrument bootstrap ConfigMap、HTTP 状态探针、可抓取的 `/metrics` 监听器和只读
  `/console/`；期权 cell 使用 `OptionLedgerService`，同样带探针/console、按合约的 worker 和
  discovery 门禁的行情；现货 cell 获得带可选 ingestor/dispatcher worker 和按 target Lease/HPA 的
  `LedgerService`；交割 cell 使用 `DeliveryLedgerService` StatefulSet、合约 bootstrap 与 worker
  ConfigMap、每个 cell 一个 worker-supervisor pod（dispatcher/ingestor/bridge/mark/expiry/liquidator）
  以及 API/mark/console Service 和 `/health`/`/ready`/`/metrics` 探针。
- 只读的现货、永续、期权和交割账本控制台由各自 status listener 提供，并通过 `spec.consoleHost`
  （或交割 console API 代理）从管理器链接；只有现货控制台保留受保护的管理动作。
- 签名备份/演练 bundle、管理 GUI、可观测栈（metrics-server、Prometheus bridge、Grafana、Loki）和
  参考验收矩阵均已就位。
- 期权按日期 shard 命名为 `<target>-<YYMMDD>`，并可用 `spec.workloadName` 固定原 workload 名，
  使 `quick-options` → `quick-options-261225` 这类 catalog 重命名原地接管 StatefulSet/Service/PVC，
  不重置每个合约的引擎状态；已退市日期在 ledger 报告 `Delisted` 并超过保留期后，连同 symbol、CR
  和 date shard 一起清理，模板 shard 只暂停。
- 管理器通过 `/api/v1/catalog` 的 `symbolLabels` 把内部小写 CR/引擎名映射为统一的展示标签：
  现货 `GBP-USD`、永续 `BTC-USDT-PERP`、交割 `BTC-USD-261225`、期权 `QQQ-261225-500-C`
  （`BASE-YYMMDD-STRIKE-C|P`）。每个 manager 请求都带 `X-Request-ID`：边缘接受或生成，响应回显，
  日志记录 method/path/status/latency，写入 audit 行和错误体，并通过 engine/ledger console 代理
  继续传递。

![Kubernetes 控制平面管理 GUI](./docs/kubernetes-control-plane.png)

*管理 GUI：shard 目录、放置/校验、每个 shard 的 release/capacity 门禁、备份状态、升级和引擎
控制台链接，以及行情、下单系统、现货、永续、交割、期权和终端视图。*

<a name="架构"></a>
## 🏗️ 架构

本项目扩展了 [example-raft-kv](https://github.com/datafuselabs/openraft/tree/main/example-raft-kv)，
增加了持久化存储、gRPC 传输和实时行情链路。每套服务由多个独立 Raft group 组成：每个现货 symbol
引擎一个、每个永续 symbol 引擎一个、每个期权合约引擎一个、每个交割合约引擎一个、一个现货账本 group、
一个永续账本 group、每个标的划分的期权账本 group，以及每个抵押币一个交割账本 group（D21 router
分片时还有按 cell 的 group）。

<p align="center"><strong>🏗️ 现货与永续架构</strong></p>

<p align="center">
  <a href="./docs/matchengine-raft-spot-perp.html"><img src="./docs/matchengine-raft-spot-perp.png" alt="matchengine-raft 现货与永续平台：共享下单 BFF、独立的现货/永续 Raft 账本与引擎、NATS 行情总线、行情服务与 TDengine，以及 Kubernetes 控制平面" width="1000"></a>
</p>

<p align="center"><em>现货与永续各自运行独立的 Raft 账本和 symbol 引擎；outbox dispatcher 是唯一引擎写入者，NATS 把引擎与 mark 帧送到行情层。🖼️ <a href="./docs/matchengine-raft-spot-perp.html">打开交互图</a>。</em></p>

<p align="center"><strong>⚙️ 运行时架构</strong></p>

<p align="center">
  <a href="./docs/matchengine-raft-runtime.html"><img src="./docs/matchengine-raft-runtime.png" alt="三投票撮合引擎运行时、下单台和行情层" width="1000"></a>
</p>

<p align="center"><em>三投票引擎集群、按用户 ID 共享的下单台层，以及 leader-gated feed 分发到无状态行情实例。</em></p>

Raft RPC、可信服务 `MatchEngineApi` 和 `EventService` 流使用 `port + 1000` 的 gRPC；公开应用/管理
JSON API 仍在 `--http-addr`。现货、永续、期权和交割账本各自暴露 gRPC API 和 wire/snapshot 版本。
BFF 和 clearing worker 使用 gRPC；`MATCHENGINE_HTTP_WRITES=0` 可在客户端迁移后关闭 JSON 下单路由。

**运行时说明。** `RAFT_CORE_WORKERS` 在引擎和四个账本二进制中都可把 RaftCore 和状态机 worker 移到专用 runtime；leader 一致读
默认 `local_lease` 并在 lease 过期时回退 `ReadIndex`，`/read` 保持本地；行情 egress 使用有界
`try_send`，慢订阅者不会阻塞 `apply`。现货路径在 `PlaceIntent` 持久化后返回 `202`；永续路径在
`PlacePerpIntent` 预留保证金后返回；交割路径在 `PlaceDeliveryIntent` 预留币本位抵押品后返回。
账本 API 合并并发 submit，用缓冲池化的零拷贝 `Bytes` 信封保持原有 postcard wire 版本，outbox dispatcher（复制 claim/lease）是唯一引擎写入者。
已提交的现货订单/成交与永续订单/成交/划转历史可由现货 `projector` 和 `perp-projector` 异步投影到
PostgreSQL。配置 `PROJECTION_DATABASE_URL` 后，BFF 的 `/api/v3/allOrders`、`/api/v3/myTrades`、
`/fapi/v1/allOrders`、`/fapi/v1/userTrades` 和 `/fapi/v1/income` 由 keyset 分页 SQL 历史提供；
未配置时回退到内存保留窗口。

**PostgreSQL 历史与 2027-01-02 运维状态。** 两个 projector 采用有界批提交
（`--commit-max-entries` 1024、4 MiB 字节、1000 ms 年龄）与按表合并写入，并配有按订单的
成交索引（`spot_fills_user_order_idx` / `perp_fills_user_order_idx`）、带 `target_id` 的现货
成交量查询和数值型 income 游标。确定性网格子订单可能记录 0 时间戳；projector 会从 journal
提交时间回填既有订单/成交历史，并对新的 0 时间戳使用投影时间，因此终端历史始终显示有效时间。
终端十列 History 表格在横向滚动容器中按可读宽度显示；History 仅在打开、切换筛选或显式点击
**Refresh** 时请求，不做后台轮询。现货交易模拟器改为按盘口最优价交替发送可成交 IOC 单，
实验环境现货做市商以静态 GBP/USD 公允价锚定报价并位于竞争网格价差之内，因此 user 1 持续产生
现货 maker 成交并由 `/api/v3/myTrades?symbol=gbpusd&userId=1` 按最新优先返回。`delivery-mark` 例行 checkpoint/publish 日志降为
DEBUG，生命周期/失败恢复保持 INFO/WARN；`perp-dispatcher` 提供 `/health`/`/ready`/`/metrics`
拒单原因计数，预期 crossing 拒单记 INFO，其他异常拒单保持 WARN；`liquidity-rs` 做市 bot 采用
有界长轮询与轻量状态对账，BFF 准入请求约减半并消除未知订单改单 400。OrbStack quickstart
实验环境为全部 11 个目标运行定时签名备份（manager 健康检查 `backup ok 11/11 fresh`）；专用
历史服务提供审计化、fail-closed 的 `POST /history/repair`（精确缺口、非空输入、
`confirm`/`complete`、Lease/fence、`bar_imports`/`bar_revisions` 审计）；2026-12-22 四个输入
缺失标的仍未关闭（`/ready` 保持 503），直到有权威输入。

<a name="快速开始"></a>
## 🚀 快速开始

最快的方式是笔记本 demo：一个脚本启动账本、引擎、BFF、行情和终端，模拟器让订单簿持续变化。

| 目标 | 入口 |
|---|---|
| **⭐ 在 OrbStack 体验现货、永续、交割和期权** | [最小 OrbStack 实验室](#quickstart-orbstack) 或 `./scripts/quickstart-orbstack.sh` |
| **⭐ 体验现货 + 永续与交易终端** | [`docs/RUNBOOK.md`](./docs/RUNBOOK.md#bare-metal-single-node-demo-no-orbstack) 或 `./scripts/demo-local-mvp.sh --terminal` |
| **⭐ 只体验永续交易** | [`docs/perp/PERPETUAL_MVP.md`](./docs/perp/PERPETUAL_MVP.md) 或 `./scripts/demo-perp-mvp.sh` |
| 查看单引擎和 HTTP API | [运行引擎](#运行引擎) |
| 演练复制、成员变更和恢复 | [启动本地集群](#启动本地集群) |
| 运维多 symbol 集群 | [`k8s_control_plane/README.md`](./k8s_control_plane/README.md) |
| 先理解设计再运行 | [架构](#架构) 和 [文档](#文档与测试) |

<a name="quickstart-orbstack"></a>
### 最小 OrbStack 实验室：现货 + 永续 + 交割 + 期权

`./scripts/quickstart-orbstack.sh` 在 `match-quickstart` 命名空间部署一套紧凑的、接近生产形态的栈：

- 三个现货市场（GBP/USD、SPYI/USD 与 XAU/USD）、一个永续（BTC/USDT）、BTC/USD 与 ETH/USD 交割合约（当季 + 次季）以及
  一条实时 QQQ/USD 期权链，其每日到期日期由控制平面自动物化；
- 现货、永续、交割（每个抵押币一个 cell）和期权各一个投票者的账本，每个引擎 shard 三个小投票者；
- 一个 NATS 行情服务、一个下单 BFF 和一个交易终端，通过 ingress-nginx 控制器与受管 Docker 前门
  发布到本机回环端口 8080/8099/18081；
- 实时外部永续 mark（多场所：Bybit + Gate 等）、交割 mark（现货指数，实时失败保持不健康且不发布 `mockIndex`）、
  QQQ/USD 指数（Yahoo，CNBC 兜底）、SPYI/USD mark（Yahoo、CNBC、Nasdaq；`spyiusd@markPrice@1s`）和
  XAU/USD mark（api.gold-api.com，CNBC 兜底；`xauusd@markPrice@1s`），以及永续 funding/liquidation
  worker 和按 cell 管理的交割 worker supervisor；
- 单节点 TDengine 历史行情存储，终端可以加载历史 K 线；
- 只管理该命名空间的 manager/operator 控制平面，并链接到每个内嵌账本 Web UI。

需要 OrbStack Kubernetes，建议至少 8 GiB 空闲内存（调度请求约 4 GiB）。首次或源码变更后先构建本地
镜像，再启动栈。脚本会预加载 digest 固定的基础镜像，并通过 `docker buildx bake --load` 从
`docker/orbstack.Dockerfile` 一次构建全部目标；共享的 Rust 构建阶段配合 BuildKit cache mount
让全部 Linux 二进制只编译一次，其余目标只叠加各自的小型运行时层：

```shell
./scripts/publish-images.sh --build
./scripts/quickstart-orbstack.sh
```

**在浏览器中打开：**
- **终端：** **[http://127.0.0.1:8080](http://127.0.0.1:8080)**（交割视图：`/?view=delivery`）
- **控制平面：** **[http://127.0.0.1:8099](http://127.0.0.1:8099)**
- **下单 BFF：** **[http://127.0.0.1:18081](http://127.0.0.1:18081)**（REST/WS API 基路径 `/api/v1`）

脚本会在需要时安装共享的 `ingress-nginx` 控制器，并启动后台 Docker 容器
`match-quickstart-frontdoor`（`--restart unless-stopped`），发布本机回环端口 8080、8099 和
18081。三个 Ingress host 位于 `k8s_control_plane/deploy/quickstart/ingress.yaml`；前门按监听端口
同时重写 `Host` 和 `Origin`，确保浏览器同源写操作通过 manager 与下单系统的守卫检查。无需保持任何
端口转发 shell；`status` 显示前门状态，`down` 会将其删除，`--no-forward`（别名
`--no-ingress`）可在不启动前门的情况下部署。

用户 0–9 和专用模拟器账户 9001–9003 已在现货账本入金 GBP、USD、XAU、USDT、BTC 和 ETH。用户 1–4
保留给手动交易者；用户 1 是终端默认的干净 demo 账户，用户 2 则配置了更高余额用于深度手动/
期权测试（100,000,000 USD 和 USDT、10,000,000 GBP、10,000 XAU、1,000 BTC、10,000 ETH）。SPYI/USD 做市账户
使用 1000，已入金 1,000,000,000 USD/USDT、100,000,000 GBP/SPYI、100,000 XAU、10,000 BTC 和 100,000 ETH。外部
`liquidity-rs` 机器人使用 9001（现货/永续/交割做市）、9002（成交流水模拟器）和 9003（期权做市），
SPYI/USD 做市与模拟器使用 1000。
在终端 **Wallet** 把 USDT
转到永续、BTC/ETH 转到交割、USD 转到期权。`/?view=delivery` 的交割页面显示带到期日的 BTC/ETH
当季与次季合约；期权链在实时到期日期上显示 mark、IV、Greeks 和压力保证金。
`./scripts/quickstart-orbstack.sh status` 查看 pod 和 CR 状态；`down` 删除命名空间和 demo 数据，
保留共享 CRD 和已构建镜像。单节点 TDengine 保存历史 K 线，不含 Prometheus/Grafana/Loki 可观测性栈；
适合首次体验，不是持久化生产 cell。

### 笔记本 demo

```shell
./scripts/demo-perp-mvp.sh               # 永续 V1：现货账本 + 永续账本 + 引擎 + worker + BFF
./scripts/demo-local-mvp.sh --terminal   # 现货 + 永续 + 行情 + 终端，位于 :24900
./scripts/demo-pair.sh                   # 两个引擎 + 下单台
./scripts/market-data-system.sh          # 两个引擎 + 行情 WebSocket 服务
```

不用点击也能让本地栈的订单簿动起来：保持栈运行，在另一个终端启动一个或两个模拟器：

```shell
python3 scripts/spot-sim.py --bff http://127.0.0.1:24900 --target btcusdt
python3 scripts/perp-sim.py --bff http://127.0.0.1:24900 \
  --mark-url http://127.0.0.1:24980/ready
```

ladder、仓位和 `ps`/`top` 选项见
[模拟器与资源占用指南](./docs/RUNBOOK.md#spot-perpetual-and-options-simulators)。

### 运行引擎

```shell
cd match_engine
cargo build --release
cargo run --release --bin matchengine-raft -- --id 1 --http-addr 127.0.0.1:21001
```

无需 `protoc`：build script 会自带。需要 Rust 1.95 或更高（edition 2024）。

### 启动本地集群

```shell
./scripts/test-cluster.sh
```

脚本会构建、启动四节点集群、初始化、添加 learner、变更成员，并从每个节点读回订单簿。使用
`--nodes N`、`--base-port`、`--keep`、`--no-fsync`、`status` 和 `stop` 控制。手动启动、成员变更、
故障演练和恢复见 [runbook](./docs/RUNBOOK.md)。

<a name="性能"></a>
## 📊 性能

参考机器（Apple M4，release profile）的头条数据。仅订单簿的行不含 HTTP、Raft 和 WAL；复制行使用
四个进程内 loopback voter 且关闭 WAL fsync。方法、分位数、持久化模式和注意事项见
[`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md)。

**下单 API 延迟——2026-12-27 收尾权威基线。** 在 OrbStack `match-quickstart` 实测
（`liquidity-rs` 机器人停止，探针用户 3；源码 `f1e2ade` 加 2026-12-27 未提交工作树；订单 BFF
`matchengine-order-system:0.0.41-67finish3`；引擎分片 `matchengine-raft:0.0.41-67finish1` 且全部
启用 `RAFT_WAL_FSYNC_MS=0`、`MATCHENGINE_ASYNC_WAL=1`、`RAFT_CORE_WORKERS=2`；
现货/永续/交割账本 `0.0.41-wait1`，期权账本 `0.0.41-wait2`；HPA 在规范/等待/期权测试时为 1
副本，私有 WS 触发扩容后为 2 副本）。测量脚本使用单个持久化 `httpx.Client`、每产品一个持久化
私有 WebSocket，并与服务端分进程运行（`bench_mm_latency.py`：每读端点 80 个样本、每产品 20 次
单笔循环、12 × 10 笔批次；`bench_private_ws_latency.py`：每产品 30 次循环）。完整来源、门槛、
原始 `http.client` 入口表、本地写入尾部表与注意事项见
[`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md#canonical-hft-gates-and-live-order-api-baseline-2026-12-27)。

| 实时下单 API 路径 | 2026-12-27 收尾权威结果 |
|---|---:|
| State p50——现货 / 现货 `fresh=1` / 永续 / 交割 / 期权 | **0.50 / 0.91 / 0.51 / 0.50 / 0.49 ms**（p99 2.47 / 1.22 / 1.01 / 1.06 / 1.07 ms） |
| 盘口 / backends / 期权 mark / 现货事件 | p50 **0.71 / 0.54 / 0.47 / 0.55 ms**（事件 p99 1.04 ms，100 笔分页；backends p99 10.17 ms 为主机尖峰） |
| 16 worker 轮询——原始 `http.client` 入口：state 现货 / state 永续 / 事件现货 | **11,114 / 10,424 / 7,841 rps**；p50 **1.17 / 1.31 / 1.70 ms**，p90 **2.10 / 2.21 / 2.84 ms** |
| 16 worker 轮询——规范 `httpx`：state 现货 / state 永续 / 事件现货 | **3,126 / 2,432 / 2,797 rps**；p50 **4.43 / 5.46 / 4.80 ms**，p90 **7.37 / 9.23 / 8.21 ms**（`/health` 下限 4.69/8.05 ms） |
| 单笔 place——现货 / 永续 / 交割 / 期权 | p50 **9.45 / 9.02 / 4.63 / 5.04 ms**（现货/永续 bound 含 5 ms REST 轮询；交割/期权含票据 `wait_ms`；专用等待脚本 place 4.46–5.31 ms p50） |
| 单笔 amend / cancel——现货 / 永续 / 交割 / 期权 | amend p50 **5.49 / 4.99 / 4.93 / 1.52 ms**；cancel p50 **5.59 / 4.93 / 4.51 / 1.35 ms** |
| 10 笔批次——交割 / 期权服务端等待 bound | p50 **6.45 / 8.98 ms**（p99 9.03 / 11.16 ms）；现货/永续 HTTP 接受 1.79 / 1.66 ms，客户端异步全 bound 轮询 21.17 / 18.70 ms（含测试工具开销） |
| 原生期权批量撤单（`/options/v1/orders/cancel/batch`） | 专用运行 p50 **6.95 ms** / p99 **9.14 ms**（规范运行含主机尖峰 8.69/13.78；5 合约、10 单）；80 样本稳态接受 p50 1.45 / p99 5.19 ms |
| 私有 WebSocket place WS——现货 / 永续 / 交割 / 期权 | p50 **5.76 / 5.12 / 7.61 / 1.52 ms**；amend WS **5.25 / 5.47 / 5.34 / 0.25 ms**；cancel WS **4.99 / 4.45 / 4.72 / 0.26 ms**；无丢失 WS 事件 |
| BFF `bff_outbox_wait` / `bff_ledger` / `bff_total` | p50 **4.19 / 0.30 / 0.85 ms**（p99 10.49 / 1.44 / 8.39 ms） |
| 引擎本地 5k offered/s（`e2e`，`RAFT_CORE_WORKERS=2`） | 服务端 p50 **1.22 ms** / p99 **4.43 ms**；四节点每次追加异步 WAL 串行 p50 **12.08 ms** / p99 **18.28 ms** |

发布门槛仍大多为 **partial**：顺序读 p50 0.47–1.06 ms，接近 ≤1 ms 门槛，仍有偶发主机 p99 尖峰；
原始入口 16 worker state/事件达到目标，但 Python `httpx` 路径受其 `/health` 客户端下限限制；
期权接受 p50 与 20 样本 p99 达标（80 样本 p99 5.19 ms），等待型下单与批量撤单 p50 仍高于目标；
引擎 5k 服务端 p99（4.43 ms）和四投票者每次追加异步 WAL/持久化 p99 也仍高于门槛。现货/永续
`place_bound_all` 异步行包含每笔新建 `httpx.Client` 及 5 ms 轮询，不是服务端等待指标。当前 HEAD 的
release 订单簿/引擎重新基线见下表；更早的 per-hop/持久化/存储章节均为历史记录。

**架构加固（2026-12-31）。** 针对 20 项性能/架构评审发现，已修复 18 项并滚动到 OrbStack 实验环境
`0.5.0-perfarch1`；剩余两项在 [`TODO.md`](./TODO.md) 中跟踪（#69e 的持久化逐档网格子订单索引；
#38b 的 apply 路径外投影负载捕获）。本轮加入分块投影快照重同步、账本快照 copy-on-write、引擎增量
查找/清理索引、BFF 有界订单簿/历史读与 SQL keyset 分页、带 Lease fence 的 operator reconcile 和有界
探测、分页发现及终端图表增量更新；新增定向回归测试，不提出新的端到端容量声明。完整发现、证据与
后续项见 [评审报告](./reports/performance-architecture-review-2026-12-31.md)。

**小体积。** 完整 12 进程的现货 + 永续 Rust 路径——两个引擎、两个账本、BFF、行情服务和 worker——
在 release 且无终端时约 **153 MiB RSS**（debug demo、两个模拟器交易时约 **257 MiB**）。`top` 采样
繁忙的撮合和 ingestion 进程各 1–2% CPU。Vite dev server 是独立的约 130 MiB 开发进程；生产由 nginx
提供构建后的静态文件。

**永续服务。** 100k 方向 mass-crash drill 在 ~0.24–0.29 s 内接受 50,000 个 auction 决策加 50,000
个 engine-order ADL 决策（决策 p99 ~12–18 µs）；发布 SLO 为 **决策 p99 ≤ 50 µs、drain ≤ 2 s**
（`PERP_SLO_CHECK=1 cargo bench --bench positions -- --check`）。开发机上 fill apply p50 ~0.75 µs /
p99 ~1.6 µs，10,000 仓位 funding 块约 6 ms。1M 仓位 fixture 恢复派生索引并编码约 49.6 MiB 快照；
每用户仓位/状态读保持在微秒级。见 [`perp_ledger/README.md`](./perp_ledger/README.md#verify)。

**期权账本——128 个合约、100 万个仓位。** release bench 矩阵显示，基于 copy-on-write 和索引化读的
期权账本即使在 **1,000,000 个未平仓位**（50% 多头 / 50% 空头，504,001 个账户，61.1 MiB 快照）下，
热路径仍保持亚毫秒级：

| 期权账本规模（100 万仓位、128 合约） | 结果 |
|---|---:|
| 快照 / 恢复 | **213 ms** 快照（61.1 MiB），锁内 `Arc` clone **<1 µs**，编码/写盘在锁外；恢复、重建索引并校验共 **0.83 s** |
| 全 128 合约风险扫描（100 万仓位、50 万空头） | 总计 **314 ms** · 平均 **2.45 ms/合约** |
| 下单 apply p99 | 无竞争 **3.9 µs** · 4 读者竞争 **35.7 µs**（锁等待 p99 **28 µs**） |
| 热读 p99 | `positions_by_contract(128)` **9.92 µs** · 全合约 `contract_risks` **5.75 µs** · `contract_risk` **125 ns** · `user_state_view` **584 ns** |
| 与快照编码重叠时的 COW 复制 | **88–152 ms**（仅当 apply 与在进行中的快照编码竞争时发生） |

100k 仓位 fixture 按比例更快（快照 22.8 ms、无竞争下单 apply p99 3.8 µs、全量风险扫描 25.7 ms）。
完整方法、各读路径分位数和 live 检查见
[验收表](./docs/options/OPTIONS_LEDGER_ACCEPTANCE.md)；`/metrics` 暴露 `options_snapshot_*` 和
`options_apply_cow_*`。

**Ledger-only 下单。** 账本 API 把在途写入之后排队的 `Submit` 合并成一个 `Batch` Raft entry。
BFF 在持久预留后返回 `202`；执行（dispatcher 的引擎写入和 bind）是之后独立的一步。

| 工作负载 | 结果 |
|---|---:|
| gRPC 持久 `PlaceIntent`，C=1 / 8 / 32 / 64 / 256 | 61.6 / 1,889 / 5,047 / **8,010** / **16,258** intents/s |
| BFF 下单（IOC，集群内 HTTP），C=1 / 8 / 32 / 64 / 128 | 220 / 844 / 2,795 / 4,244 / **6,752** orders/s |
| BFF 下单，C=128，两个 BFF 副本 | **8,907** orders/s |
| Execution drain，每条记录一次引擎写入 + 一次 bind | 实验室引擎 every-append fsync 下约 20–25 orders/s |

这些是 OrbStack 实验室三投票、every-append fsync 的数字，不是 Apple M4 参考机；方法和每个并发度的
分位数见 [`docs/ORDER_SYSTEM_BENCH.md`](./docs/ORDER_SYSTEM_BENCH.md)。

**引擎与复制路径。**

| 工作负载 | 结果 |
|---|---:|
| 订单簿深层 sweep（100 档，2026-12-27 重新基线） | 8.94M fills/s |
| 订单簿深层撤单（2026-12-27 重新基线） | 14.87M cancels/s |
| BBO advance / BBO query（2026-12-27 重新基线） | 15.10M advances/s / 387.3M queries/s |
| 真实混合回放（add/cancel/amend/stop/iceberg/taker，2026-12-27 重新基线） | 3.08M ops/s |
| 订单簿占用矩阵最差场景（`static`，2026-12-27 重新基线） | 3.38M ops/s 中位数（范围 3.30–3.58） |
| 复制写，512 在途（预连接，2026-11-07 集群） | 114,484 writes/s，p99 5.76 ms |
| 复制顺序 128 订单 batch（2026-11-07 集群） | 227,319 orders/s |
| local-lease 线性一致读（1 / 64 读者，2026-11-07 集群） | 27,357 / 56,924 reads/s；p50 34.8 / 53.5 µs |
| 行情 feed（null sink，历史） | 495k fills/s，8,192 帧队列 0 drop |

仅订单簿行是当前 HEAD（2026-12-27，源码 `f1e2ade` 加未提交工作树）的单进程订单簿基准重新基线，
不是端到端容量。复制行是 2026-11-07 四节点无 fsync 集群的历史测量（loopback 3-of-4 quorum，所有节点
在同一进程），不建模跨主机延迟或独立磁盘竞争；包括 `/write_batch` 尺寸、fsync 模式、写入准入和推荐
配置在内的生产调优指南见
[`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md#production-configuration-decisions-2026-11-08)。

<a name="安全与部署边界"></a>
## 🔐 安全与部署边界

HTTP API 和 gRPC 监听器（HTTP 端口 + 1000、Raft、`MatchEngineApi` 和 events）按设计是**明文且
无鉴权**的。这是内部撮合平台，不是面向公网的网关：只绑定 loopback 或可信私网，防火墙封闭两个端口，
并在前面的 gateway 终止 TLS 和客户端认证。未内置面向用户的身份/登录系统，账户以数字 user ID
标识。TLS/mTLS 和服务 API 鉴权是 [`TODO.md`](./TODO.md) 中的生产门禁，故意不放进撮合进程——在那里
只会增加延迟，却保护不了公网面。

节点绑定非 loopback 地址时会打印警告。请求在进入 Raft 前于边缘受限：JSON body 上限 1 MiB，
`client_order_id` 与 `/read` key 有字节/长度限制，`/events` 页和等待有界，`/write_batch` 最多 128 个
非嵌套请求，gRPC Raft/快照消息有固定上限。非法 JSON/字段返回 `400`，超大 body 返回 `413`。精确边界见
[引擎 API 参考](./docs/API.md)。

## 🔭 可观测性界面

一个 Grafana dashboard 覆盖 Raft 和行情速率、scrape 健康、告警、operator reconcile/rollout 计数和
永续 worker 健康。`ledger-probe` Deployment 每 60 秒验证 BFF 202 handoff 和账本
`Σ user + clearing = 0` 不变量；`LedgerProbeDown`、`LedgerHandoffProbeFailed`、`LedgerClearingImbalance`
和 `LedgerProbeStale` 在失败时告警。实验室栈是
[`k8s_control_plane/deploy/prometheus/`](./k8s_control_plane/deploy/prometheus) 加上引擎/行情
`/metrics` 的 JSON→text bridge。安装、验证和其他视图见
[`docs/OBSERVABILITY.md`](./docs/OBSERVABILITY.md)。

![Grafana 实验室可观测性 dashboard](./docs/grafana-observability.png)

<a name="文档与测试"></a>
## 📚 文档与测试

**服务与产品**
- [交割合约设计与 V1 状态](./docs/delivery/DELIVERY_FUTURES_DESIGN.md) — COIN-M 风格反向季度合约：架构、决策 D1–D16、账本/状态机、worker、控制平面、BFF/API 和分阶段交付；另见 [交割合约文档索引](./docs/delivery/README.md)、[架构图](./docs/delivery-futures.html)、[调研](./docs/delivery/DELIVERY_FUTURES_SURVEY.md) 和 [复用映射](./docs/delivery/DELIVERY_FUTURES_REUSE_MAP.md)。
- [现货服务](./ledger/README.md) — 账户/冻结、order intent/outbox、dispatcher、ingestor、HA、对账和扩展。
- [现货文档](./docs/spot/README.md) — 手续费、账本设计、恢复矩阵和延迟。
- [永续服务](./perp_ledger/README.md) — 账本、保证金/风险、mark、funding、liquidation/ADL、router、bridge、API 和命令。
- [交割合约账本与 workers](./delivery_ledger/README.md) — 反向账本、wire v1 / snapshot v1、数学、生命周期、结算、dispatcher/ingestor/bridge/mark/expiry/liquidator/supervisor 二进制和 CLI。
- [永续文档](./docs/perp/README.md) — 版本化 V1 合约规范、容量预算、设计记录、MVP 流程、规模审计、行业笔记、mark price 和 liquidation/funding。
- [期权服务](./options_ledger/README.md) — 账本、合约/风险、权利金与压力保证金、dispatcher/ingestor/bridge、到期结算、API 和命令。
- [期权文档](./docs/options/README.md) — 调研、功能清单、设计原则、API/UI 文档和开放决策。
- [期权账本验收](./docs/options/OPTIONS_LEDGER_ACCEPTANCE.md) — 100k/1M 仓位规模、快照、读/apply、BFF 冷缓存和 worker 滚动证据。
- [期权系统设计](./docs/options/OPTIONS_SYSTEM_DESIGN.md) — V1 组件架构、contract-family supervisor、独立账本、定价/风险和到期结算。
- [期权调研](./docs/options/OPTIONS_SYSTEM_SURVEY.md) — 精简的市场/功能调研、设计原则、复用映射和决策 O1–O12。
- [网格交易——设计与实现中](./docs/grid/GRID_TRADING_IMPLEMENTATION_PLAN.md) — MVP 优先的实施计划与当前状态（账本/BFF/终端 MVP、成交补单钩子、准入控制、observer、专用 `GRID_*` 私有流与终端交互控制已上线；控制面接入与公共 API 保障仍在推进中）；另见 [功能规范](./docs/grid/GRID_TRADING_FUNCTIONAL_SPEC.md)、[架构设计](./docs/grid/GRID_TRADING_ARCHITECTURE.md) 和 [决策记录](./docs/grid/GRID_TRADING_DECISIONS.md)。

**共享平台**
- [引擎 README](./match_engine/README_CN.md) — 构建/运行、引擎配置和内部结构。
- [下单台](./order_system/README.md) — 共享现货/永续/期权/交割 BFF、钱包、反向交割经济学、REST 子集和 WebSocket 面。
- [行情](./market_data_system/README.md) — Aeron/NATS/JSONL feed、交易所风格流、历史和 `markPrice`。
- [交易终端](./trading_terminal/README.md) — 共享 React/TS 终端：现货/永续/交割/期权/网格/钱包、带到期日的交割合约、chain-first 期权 UX、Spot Grid 工作区和移动端布局。
- [Kubernetes 控制平面](./k8s_control_plane/README.md) — CRD（含 `DeliveryLedgerService`）、operator、渲染/滚动、manager GUI/API、cell 和签名备份。
- [产品 API 参考](./docs/API_REFERENCE.md) — Spot、Perpetual、Options、Delivery futures 和 Grid trading 的 BFF REST、共享公共行情 WebSocket、统一 desk 私有流和 options listen-key 私有流。
- [生成的客户端 API 文档](https://raymondshe.github.io/docs/api/index.html) · [Rust crate 文档](https://raymondshe.github.io/docs/rust/index.html) — 面向自动化交易客户端的 REST JSON、公共/私有 WebSocket 参考、路由目录和 rustdoc；在 `../docs` 中用 `python3 scripts/generate-rust-docs.py` 重新生成。
- [引擎 API](./docs/API.md) — HTTP 应用/管理路由、gRPC Raft 服务和 `MatchEngineApi`。
- [存储](./docs/zh-CN/STORAGE.md) — WAL、快照、恢复和导出工具。
- [撮合](./docs/zh-CN/MATCHING.md) — 订单类型和改单规则。
- [撮合结果](./docs/MATCH_RESULTS.md) — 事件、游标和幂等。
- [历史 K 线](./docs/HISTORICAL_BARS.md) — TDengine schema、精确 decimal 契约、HA 契约和测量。
- [测试](./docs/TESTING.md) — 集群套件、回放矩阵和故障测试。
- [性能](./docs/PERFORMANCE.md) — 测量基线、方法和生产调优。
- [性能与架构评审（2026-12-31）](./reports/performance-architecture-review-2026-12-31.md) — 发现、解决状态、剩余后续项和 OrbStack 实验环境滚动记录。
- [下单基准](./docs/ORDER_SYSTEM_BENCH.md) — ledger-only 下单吞吐、fsync 模式和 execution 延迟。
- [Queue-of-queues 合批](./docs/QUEUE_OF_QUEUES.md) — submit coalescer 和 dispatcher/ingestor 合批设计。
- [Kubernetes 行情](./docs/AERON_K8S_MESSAGE_BUS.md) — 消息总线、multicast 约束和 scale-out profile。
- [实验室可观测性](./docs/OBSERVABILITY.md) — HPA CPU 的 metrics-server、Prometheus bridge、operator 指标、告警、Grafana dashboard 和 Loki 日志。
- [备份与恢复](./docs/RAFT_BACKUP_RESTORE.md) — 共享演练契约和按服务的状态 digest。
- [Runbook](./docs/RUNBOOK.md) — 集群、升级、迁移和恢复流程。
- [供应链](./.github/workflows/security.yml) — SHA 固定的 Actions、digest 固定的基础镜像、`scripts/check-pins.py`、RustSec `cargo audit` 和 SPDX SBOM 产物。
- [TODO](./TODO.md) — 当前优先级和路线图。

```shell
cargo test --manifest-path match_engine/Cargo.toml --locked
cargo test --manifest-path k8s_control_plane/Cargo.toml --locked
cargo test --manifest-path market_data_system/Cargo.toml --locked
cargo test --manifest-path order_system/Cargo.toml --locked
cargo test --manifest-path ledger/Cargo.toml
cargo test --manifest-path perp_ledger/Cargo.toml --locked
cargo test --manifest-path options_ledger/Cargo.toml --locked
cargo test --manifest-path delivery_ledger/Cargo.toml --locked
```

<a name="scope-and-compliance"></a>
## ⚖️ 项目定位与合规

Matchengine Raft 仅用于合法研究、教育、技术讨论、性能评测以及持牌机构的技术评估。适用场景包括
券商/期货公司的订单路由或后台原型、持牌交易场所与清算参与机构对清算结算技术的评估、高校教学与
可复现研究，以及在隔离实验室中开展性能、故障注入、持久化与恢复测试。本项目不提供、不推广且不
背书虚拟货币交易、托管、支付或其他无牌金融服务。**严禁将本项目用于任何非法金融活动**，包括但不
限于未经许可的证券、期货、期权、外汇、大宗商品或虚拟货币交易、欺诈、洗钱、恐怖融资、非法集资、
赌博、市场操纵、规避制裁或协助任何违法犯罪行为。

详见 [`COMPLIANCE.md`](./COMPLIANCE.md)、[`USAGE_POLICY.md`](./USAGE_POLICY.md)、
[`ETHICS.md`](./ETHICS.md)、[`DISCLAIMER`](./DISCLAIMER) 和 [`SECURITY.md`](./SECURITY.md)。

当前参考模块包括现货式资产账本、连续远期保证金、欧式期权和有到期日的交割合约，均为实验性实验室/
参考实现。部分现有实验室配置仍使用加密风格符号作为技术夹具；这些符号**不构成**对虚拟货币交易的
支持或背书，并将按计划替换为中性的传统金融示例。交割参考账本
（[`delivery_ledger/`](./delivery_ledger/README.md)，wire **v1** / snapshot **v1**，`MRDLVSNAP`）
作为技术性清算/账本示例保留。当前设计与加固状态见
[`docs/delivery/README.md`](./docs/delivery/README.md)、
[`docs/delivery/DELIVERY_FUTURES_DESIGN.md`](./docs/delivery/DELIVERY_FUTURES_DESIGN.md) 和
[`TODO.md`](./TODO.md)。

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
