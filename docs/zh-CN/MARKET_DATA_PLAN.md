# 行情数据出口 — 实施计划

> 下方引擎命令在 `match_engine/` 下执行，或使用 `--manifest-path match_engine/Cargo.toml`；
> 行情数据系统命令在仓库根目录使用 `market_data_system/Cargo.toml`。

状态：**U1–U6、U8、U11–U14 已实现；U16 已实现 D0–D4；U7、U9、U10、U15 部分完成。** U7 的
归档录制/回放与 2010 流快照请求已实现（多标的属于部署层面）；U9 只差 K 线 quote volume
（推迟到 wire v8，TODO #34）；U10/U15 有已记录的未完成项；U14 已完成；U16 动态发现已实现
文件、NATS 与 Kubernetes 注册传输，D4（持久化/HA 注册表、大规模标的 soak）与 supervisor
`ready` 门禁仍待完成。设计依据见 [`AERON_SOLUTION.md`](../AERON_SOLUTION.md) 第二部分
（§11–26）。本文件把该设计拆成有序、可测试的工作单元。U7 的消费端——一个订阅 Aeron 组播
feed 并提供 Binance 风格 WebSocket 流的**独立行情数据系统**——设计见
[`MARKET_DATA_WEBSOCKET.md`](../MARKET_DATA_WEBSOCKET.md)，其实现计划如下，即 **U9–U15**。

本实现范围：确定性的 **feed 流水线**——tap、深度日志、影子订单簿、消息模型、确定性发布器、
JSONL sink、领导者门控、快照、`/read` 状态以及端到端测试。**Aeron 传输**被有意留到后续阶段：
它是本计划生成的消息字节之上的适配器，加入 media driver 是独立的运维决策。该阶段以及消费它的
**独立行情数据系统**现已作为下文 U9–U15 规划，依据
[`MARKET_DATA_WEBSOCKET.md`](../MARKET_DATA_WEBSOCKET.md)。

## 已确定的决策（来自 AERON_SOLUTION 第二部分）

- 时间戳：接收端 leader 在 intake 时为 `Order.timestamp` 打时间戳（覆盖客户端值），每条行情
  记录都使用它。绝不使用发布时间时钟。有三类帧例外，因为它们没有 taker：空闲 STATUS 心跳和
  重置深度快照使用 leader 时钟，`PurgeExpired` 帧使用调用方提供的 `now_ms`（由请求驱动，
  因此到期保持确定性）。它们都不携带成交；回放的 K 线使用 `bar.last_ts_ms` 打时间戳，
  而不是服务见过的最新帧。`tests/cluster/test_market_data.rs` 约束成交与 K 线时间戳落在
  taker 的 intake 窗口内。
- 标识与去重：`(symbol_id, stream_id, market_seq, sub_seq)`，锚定在复制的订单/变更序列上
  （`Place` 使用 taker 订单序列号），并带有确定性的每条目 `sub_seq`。`(log_index, ordinal)`
  仍是审计键。已在 U8 实现。
- 撮合不受影响：tap 只记录每个订单簿操作本来就有的值；所有推导、编码与 IO 都在独立的 tokio
  任务上运行。
- 投递：默认仅 leader 发布；快照 + 增量；每个已应用的 entry 产生 BBO 与深度总量；每个 taker
  一条不设上限的 `TRADE`；只有硬失败才发 `GAP`。成交从不采样。
- 多标的就绪 schema（每条消息都带 `symbol_id`）。一个进程/集群只交易一个标的，因此该值就是
  配置的进程标的；多标的是指多个独立部署。

## 工作单元

### U1 — `OrderBook` 中的深度日志（撮合路径）

记录每次订单簿变更带来的可见数量/订单数净变化，不增加额外的树遍历：

- `rest` → `+visible, +1 order`
- 部分成交 → `-matched, 0`
- 可见档位全部成交 → `-consumed, 0`，冰山补单时再加 `+refill`，移除时 `-1 order`
- 撤单/`purge_expired` 挂单 → `-visible, -1 order`（挂起止损不属于深度）
- `amend`：原地减量 → `new - old, 0`；重新插入 → `-old at old price`、`+new at new price`

日志是可选的（`enable_depth_journal`）、瞬态的（`#[serde(skip)]`，不进快照），
`take_depth_journal` 在每个 apply 批次后将其排空。隐藏的冰山储备量从不记录。

**完成条件：** 单元测试覆盖每一种变更，且禁用日志时日志保持为空。

### U2 — 事件携带方向；intake 时间戳为权威值

- 给 `MatchEvent` 增加 `side: OrderSide`（事件所针对订单的方向；成交时 maker 方向相反）。
  成交 feed 需要它。
- 在请求进入 Raft 前，于 `/write` 处理器中为 `Order.timestamp` 打时间戳：`Place`、`Cancel`
  和 `Amend` 使用 leader 的墙上时钟（毫秒）；`PurgeExpired` 已携带 `now_ms`。`apply` 仍然
  从不读取时钟。
- 更新 GTD 到期测试，从打戳后的 intake 时间推导截止时间。

**完成条件：** 事件 JSON/状态机测试通过，集群测试套件在引入新时间戳机制后保持全绿。

### U3 — `src/market_data` 核心（脱离撮合路径）

新模块，不引入新依赖：

- **配置**：日志路径、深度档位数、`status_every`（默认 100）、生命周期记录上限、K 线周期
  （默认 `1s`、`1m`）、队列容量、仅 leader 发布标志。
- **消息模型**：`TRADE`（每个 taker 一条，包含全部成交）、`BBO`、`DEPTH_SNAPSHOT`、
  `DEPTH_DELTA`（entry 后的总量）、`LIFECYCLE`（每个 entry 一条）、`STATUS`、`GAP`、
  `BAR`（已收盘 + 实时）——即 §12/§16 的消息目录。
- **线格式编解码**（`wire.rs`）：64 字节头（magic `AMKT`，当前 wire 版本 `7`，type、flags、
  `market_seq`、日志位置、epoch、leader、ts、symbol、`sub_seq`）加消息体，小端序，与 §16
  一致。v5 起每个价格/数量/quote volume/费用都编码为 scale-18 的 `i128`，并按方向携带
  fee asset。`encode` 配有严格的参考 `decode`，拒绝畸形帧；golden 往返测试覆盖每种消息体。
- **影子订单簿**：买卖两侧按 `Fixed`（scale 18）索引价格档位；应用日志增量，跟踪订单数、
  BBO 与最近成交。
- **处理器**：排空帧、更新影子订单簿，并为每个 entry 发出一条确定性批次：全部成交合并为一条
  `TRADE`、每个变化的订单簿一条 BBO、entry 后的深度总量、一条生命周期消息（超过上限时先丢弃
  `rested`）、OHLC K 线（已收盘 + 实时）、每 `status_every` 个序列号一条 STATUS、GAP 标记。
  非 leader 时不发任何消息；快照会重置影子订单簿，设置排他边界，并回放重置期间捕获的帧。
- **Sink**：`MarketDataSink` trait、`JsonlSink`（调试用，节点本地）和一个空 sink。该 trait
  是 Aeron 适配器将要实现的接缝。
- **Tap**：有界的 `std::sync::mpsc::SyncSender<Ingest>`；`try_send` 绝不阻塞 `apply`；
  队列溢出时递增计数器并请求一个 `GAP`。

**完成条件：** 单元测试覆盖影子增量、BBO、K 线窗口、生命周期裁剪、GAP、快照，并且每条 wire
消息的头/体字段都能往返编解码。

### U4 — 状态机 tap、快照与读状态

- `StateMachineStore` 接受可选的 `MarketDataTap`；每个已应用的 entry 之后，它用 `try_send`
  发布 `TapFrame { log_index, ts_ms, symbol_id, events, journal }`。
- `capture_snapshot(depth_levels)` 在状态机锁内构建 `SnapshotFrame`：最后应用索引、时间戳、
  每侧前 N 档、最近成交、订单簿序列号、挂起止损。
- `install_content` 清空日志；tap 保持不变（副本继续 apply）。
- `/read marketdata_status` 返回 feed 计数器与门控状态。

**完成条件：** apply 层测试通过通道 tap 看到帧（事件 + 增量、正确时间戳），并且状态 JSON
与计数器一致。

### U5 — 节点接线、领导者门控、集成测试

- `StorageConfig` 增加 `market_data: Option<MarketDataConfig>`（builder +
  `MARKET_DATA_LOG`）；CLI 标志：`--market-data-log`、`--market-data-depth`、
  `--market-data-status-every`、`--market-data-bar-intervals-ms`、
  `--market-data-leader-only`。
- `build_match_engine_node` 启动处理器任务、安装 tap，并派生一个监听 `raft.metrics()` 的任务：
  获得领导权时，先推入一份新快照，再开启发布；失去领导权时关闭发布。
  `MatchEngineNode::shutdown` 停止两者。
- 新增 `tests/cluster/test_market_data.rs`：单节点带 JSONL sink；执行下单、成交、撤单和改单；
  断言 trade/BBO/depth/bar/status 行以及状态端点。

**完成条件：** 集成测试通过，集群测试套件保持在约 15 秒以内。

### U6 — 文档、基准、门禁

- README/README_CN、`AGENTS.md`、`TODO.md`；更新 AERON 第二部分的阶段状态横幅。
- 基准：`market-data tap off/on` 以及每次变更的日志开销（即“撮合不得回退”门禁）。

**完成条件：** `cargo test`/`cargo bench` 全绿，文档描述实际行为。

### U8 — 确定性排序（已完成）

每条消息都必须携带在 leader 与 follower 上完全一致、单调、且在重启和故障切换后保持稳定的
标识：`(symbol_id, stream_id, market_seq, sub_seq)`。

- **`market_seq`** 是 `apply` 中分配的序列号。对 `Place` 它是 taker 订单序列号
  （`OrderBook::sequence`），本就已经被复制和快照。把同一个计数器扩展到每个变更请求：
  `Place` 继续把它作为订单序列号，`Cancel`/`PurgeExpired` 消耗一个作为事件 id，`Amend`
  消耗一个作为事件（在丢失优先级时用作重新插入订单的序列号）。止损级联锚定到触发它的
  taker。
- **`sub_seq`** 是锚点内从 0 开始的消息索引，由确定性的 entry 驱动边界产生：**一个 taker
  的全部成交合并为一条 TRADE 消息（不设上限）**，每个 entry 一条深度消息，每个变化的 entry
  一条 BBO，在成交滚动 K 线窗口的那个 entry 上收盘 K 线。复制路径中不存在墙上时钟刷新。
- **所有变更请求**（`Place`、`Cancel`、`Amend`、`PurgeExpired`）都消耗一个序列号，并在其
  intake 时间戳执行自动 GTD 清理；`Day` 仍需显式收单。
- **仅 leader 的键由帧推导**，因此 follower 无需为键相等而推导；新 leader 从快照重置
  （边界 = 下一个 `market_seq`）并继续使用相同的键。
- **Wire**：`market_seq` 取代 `stream_seq`，`sub_seq` 占用两个保留字节，当时 `version = 5`。
  `STATUS` 每 `status_every` 个序列号确定性产生；`GAP` 是诊断性的。`wire::decode` 是参考
  消费者，会拒绝损坏或被截断的帧。
- **验收**：两个处理器输入相同帧时发出完全相同的消息；接管快照延续相同的键；一条 TRADE 携带
  全部成交；数据路径中没有 `Instant`；wire golden 测试与集成断言覆盖这些键。
- **状态：已完成。**

### U7 — 推迟（已记录，不在本次变更中）

- **Aeron 适配器**：现按下文 **U10** 规划，依据
  [`MARKET_DATA_WEBSOCKET.md`](../MARKET_DATA_WEBSOCKET.md) §4.2（feature
  `market-data-aeron`，每流一个独占 publication，测试中使用嵌入式 driver）。
- **归档**录制/回放与快照请求流。
- **多标的部署**：每个标的对应一个进程/集群；消息 schema 已携带 `symbol_id`，便于跨部署路由
  与去重。
- **Aeron Cluster / Raft 传输**：本次工作不触碰（Part I 门禁）。

## 工作单元 — 基于 Aeron + WebSocket 的行情数据系统（U9–U15）

这些单元实现 [`MARKET_DATA_WEBSOCKET.md`](../MARKET_DATA_WEBSOCKET.md)：引擎把 feed 发布到
Aeron 组播（U9–U10），一个独立的 `market_data_system/` crate 消费它并提供 Binance 风格
WebSocket 流（U11–U15）。功能点 ID（FP-…）是规划时约定好的拆分；每个单元列出它交付的
功能点。

| 单元 | 范围 | 功能点 |
|---|---|---|
| U9 | 引擎 feed 前置条件 | FP-E1, FP-E2, FP-E3 |
| U10 | Aeron 发布适配器（feature `market-data-aeron`） | FP-E4–E8, FP-T1 |
| U11 | 服务 crate、摄取、装配 | FP-S1–S5 |
| U12 | WS hub：流、合并、订阅时快照 | FP-H1–H4, FP-P4 |
| U13 | 客户端协议与会话生命周期 | FP-P1–P3, FP-P5–P7 |
| U14 | 韧性、运维、横向扩展 | FP-R1–R4, FP-O1–O3, FP-X1 |
| U15 | 端到端集成、基准、文档 | FP-T3, FP-T4 |

顺序与并行：**先做 U9**（工作量小，可同时解锁两侧）。U9 之后，**U10**（引擎）与
**U11–U13**（服务，由无 media driver 的通道源驱动）可以并行；U14 基于 U11–U13；只有
**U15** 需要 U10 与 U14 同时就绪。推迟的 P2/P3 工作列在各单元之后。

**参考实现：** `market_data_system/` 实现了 U11–U14（JSONL 与 Aeron 源、assembler、
100/1000 ms 合并、Binance 风格 WS、限流、健康/指标）。它是多标的的：一个实例按 `--symbol`
运行各自的 feed/state，并共享一个 WebSocket hub，因此单个连接可以承载多个标的的流，并在同一
socket 上通过实时 `UNSUBSCRIBE`/`SUBSCRIBE` 切换标的。引擎侧已具备 `start_with_sink`、
`market-data-aeron` 的 `AeronSink`（嵌入式或外部 driver、每流一个独占 publication、周期重置
快照、空闲心跳以及 2010 流快照请求）和周期重置快照。U9 的每 entry 空深度增量与首笔成交立即
出 K 线已实现（2026-12-01）；K 线 `q` 因需要 wire v8 仍未完成（TODO #34），U15 的 Linux
固定核 `ws_fanout` 运行仍待完成。服务在空深度增量上会推进深度窗口的 `U`/`u` 范围，但不发布
空 WS 帧，并且仍从成交推导 K 线 quote volume。

### U9 — 面向分发的引擎 feed 前置条件（P0）

让 Binance 风格客户端可以消费 feed，而不触碰撮合。

- **每 entry 深度连续性（FP-E1）— 已完成（2026-12-01）：** 每个变更 entry 产生一条
  `DEPTH_DELTA`，当没有可见深度变化时档位列表为空（拒绝、挂起止损活动、对止损执行 `Day`
  清理）。挂起止损与无操作清理现在也会产生帧。下文的目录表语义为“每个 entry 一条消息，可为
  空”；golden 与处理器测试覆盖空情况。
- **首笔成交 K 线发射 — 已完成（2026-12-01）：** `BarAgg` 不再用成交时间戳初始化
  `last_live_ms`，因此窗口的第一笔成交会立即发布一条实时 BAR，单笔成交的窗口在下一笔成交
  收盘前即可见。feed 仍然没有定时器，所以冷清市场在下一次成交到来前不会发布 K 线。
- **自定义 sink 接缝（FP-E2）：** `MarketDataHandle::start_with_sink(config, sink)`；
  `log_path` 仍选择 `JsonlSink`，调用方可以同时安装自定义 sink（U10 的 Aeron、测试中的测试
  sink）。
- **K 线 quote volume（FP-E3）— 推迟：** `BarRecord` 增加汇总 quote notional，用于 K 线
  `q` 字段。这是 wire 消息体变更，因此 wire 版本从 v7 升到 v8，同时更新 golden 帧，并让严格
  解码器拒绝 v7；JSONL serde 输出以增量方式增加该字段。推迟到有原生消费者需要 `q` 或下一次
  计划中的 wire 中断（TODO #34）。

**完成条件：** 每个变更 entry 恰好产生一条深度消息（允许为空，包含拒绝和挂起止损）；两个
处理器输入相同帧仍发出相同消息；稀疏窗口的第一笔成交发出实时 K 线；`start_with_sink` 可安装
测试 sink；K 线 golden 携带 `q`；wire v8 拒绝 v7；撮合路径无变化（`cargo bench --bench
matchengine` 门禁）。连续性与首笔成交已完成；K 线 `q`/v8 部分推迟。

### U10 — Aeron 发布适配器（P1a，feature `market-data-aeron`）

行情数据系统的引擎侧：把确定性 feed 发布到 Aeron 组播。

- Feature `market-data-aeron`：可选的 `rusteron-client` + `rusteron-media-driver` 依赖，
  默认关闭——默认构建与 `cargo test` 仍不需要 driver。
- `src/market_data/aeron.rs`：实现 `MarketDataSink` 的 `AeronSink`——对每条消息调用
  `wire::encode`，每个流一个**独占 publication**（2001–2007），使深度快照不会队头阻塞成交；
  publication 在获得领导权时惰性创建，在失去领导权时关闭。
- 专用发布线程持有 `!Send` 句柄，处理器任务通过有界移交向其投递；背压时使用带重试的
  `try_offer` 与 gap 计数器。发布停滞会拖慢处理器，并让 feed 退化为 `GAP`——绝不阻塞
  `apply`（AERON §17）。
- **周期性快照重播（FP-E6）：** 每隔 `--market-data-aeron-snapshot-every-ms`（默认 30 000，
  0 关闭）重发重置 `DEPTH_SNAPSHOT`，使消费者无需等待选举即可（重新）加入。
- **空闲心跳（FP-E7）：** 在没有任何 apply 时，每隔 `--market-data-aeron-heartbeat-ms`
  （默认 1000）发布一条带保留 `sub_seq` 的诊断 `STATUS`，携带 epoch/leader/watermark。
- **快照请求（U7）：** 2010 流承载固定的 24 字节订阅者请求；节点捕获一份新快照（限制在其
  配置深度内），并通过与周期重播相同的处理器路径排队。
- CLI 标志（FP-E8）：`--market-data-aeron-channel`、
  `--market-data-aeron-stream-base`（2001）、`--market-data-aeron-dir`、
  `--market-data-aeron-embedded-driver`、`--market-data-aeron-snapshot-every-ms` 和
  `--market-data-aeron-heartbeat-ms`。
- 测试（FP-T1）：嵌入式 driver 按流发布/接收（golden 字节往返）；背压 → `GAP` 且不阻塞
  `apply`；获得/失去领导权时打开/关闭 publication；周期快照与心跳节奏。

**完成条件：** 订阅者逐字节解码每个 golden 帧；关闭 feature 时集群测试套件通过；
开启 feature 时 `cargo bench --bench matchengine` 无回退。

### U11 — 行情数据服务：crate、摄取、装配（P1b-1）

消费端开始：一个新 crate 把 Aeron 帧转换为装配后的状态。

- 新 crate `market_data_system/`（与 `order_system/` 同级，独立 `Cargo.toml`），二进制
  `matchengine-marketdata`，CLI 见 `MARKET_DATA_WEBSOCKET.md` §13.2，CI 的 fmt/Clippy/test
  任务与 `order_system/` 一致（FP-S1）。
- `FrameSource` trait（`Sourced::{Message, Loss}`），带一个基于通道的 source 用于无 driver
  测试，以及 `AeronSource`：每个 stream id 一个订阅、fragment 重组、`wire::decode`、持有
  `!Send` 句柄的专用订阅线程、有界移交队列（溢出即产生 gap）（FP-S2）。
- Assembler：按 `(symbol_id, stream_id, market_seq, sub_seq)` 去重；应用
  快照/增量/BBO/K 线/状态；维护连续性 watermark；gap 策略——使深度失效、保留 latest-value
  流、在下一个周期快照时重新同步（FP-S3、FP-S4）。
- 缓存使用 `watch<Arc<…>>`：深度映射、前 N 档、BBO、当前 K 线、watermark（FP-S5）。

**完成条件：** 通道驱动的单元测试覆盖去重（重复帧、两个 Aeron 会话）、快照重置、增量总量、
watermark 与 gap→re-sync；嵌入式 driver 测试通过 `AeronSource` 接收引擎帧；该 crate 的 CI
任务全绿。

### U12 — 行情数据服务：WS hub 与流（P1b-2）

把装配后的状态转换为 Binance 形状的流内容。

- 序列化一次后扇出：每个流键（名称 + 速度）对应一个 `broadcast<Bytes>` 通道，惰性创建并
  定期清理；注册表置于一个 `std::sync::Mutex` 之后，绝不在 `.await` 期间持有（FP-H1）。
- 合并：通过 `tokio::time::interval` 实现 `@depth@100ms`/`@1000ms` 窗口，合并 `U..u`
  范围，档位采用 last-write-wins，空窗口不发送任何内容；每个窗口刷新 partial-depth 缓存
  （FP-H2）。
- 实时流按 entry 发布：`@trade`、`@sweep`、`@bookTicker`、`@kline_<interval>`、`@status`、
  `@lifecycle`（FP-H4）。
- 载荷编码器与 golden JSON fixture：`Fixed` 十进制字符串、费用字段、扩展字段
  （`L`、`S`、`ts`、`ms`、`qv`）（FP-P4）。
- 订阅时快照：在订阅时从缓存推送 `depthSnapshot`、前 N 档、`bookTicker`、当前 K 线
  （FP-H3）。

**完成条件：** 每个流的 golden 载荷与 fixture 匹配；合并与订阅时快照的单元测试通过；通道
驱动的实例能提供全部 P1 流。

### U13 — 行情数据服务：客户端协议与会话（P1b-3）

Binance 对等的客户端接口。

- 端点 `GET /ws`、`/ws/<stream>`、`/stream?streams=…`，以及包裹共享字节的组合流信封
  （FP-P1、FP-P5）。
- 流名称解析器：目录、速度、K 线周期、`depth5/10/20`；可重复的
  `--symbol name:id:base:quote` 规格并针对每一帧校验（FP-P2）。
- 控制协议：`SUBSCRIBE`/`UNSUBSCRIBE`/`LIST_SUBSCRIPTIONS`，回显 id，错误码 0–4，
  每秒 10 条入站消息、1024 条流上限、4 KiB 帧上限，`SET_PROPERTY` 被拒绝（FP-P3）。
- 会话通过捕获的 `Handle` 派生到主 runtime（绝不在 actix worker 线程上）；每 180 秒 ping，
  600 秒 pong 超时，24 小时轮换，关闭码 1000/1008/1011/1013（FP-P6）。
- 背压分级：`LatestValue` 排空到最新值，`Sequenced` FIFO（1024 条）；`Lagged` → 重新同步
  （深度）或关闭 1013（FP-P7）。

**完成条件：** `MARKET_DATA_WEBSOCKET.md` §14 的协议/限制测试通过；一个
`tokio-tungstenite` 客户端在通道驱动实例上，按照 Binance 规则 3–6 在 place/fill/amend/cancel
过程中维护正确的本地订单簿。

### U14 — 行情数据服务：韧性、运维、横向扩展（P1b-4）

在设计列出的每一种故障下存活，并保持可运维。

- 引擎故障切换：epoch 变化 + `RESET` 快照 → 重建缓存，推送 `resync` + `depthSnapshot`，
  **保持客户端连接**；对被罢免 leader 的滞后帧去重（FP-R1）。
- 服务重启：从周期快照 + 增量重建状态；`/ready` 控制负载均衡路由（FP-R2）。
- 优雅关闭：停止 watch → 会话以 1001 关闭 → assembler 排空 → Aeron 线程释放 → HTTP 停止
  （FP-R3）。
- 慢实例恢复：Aeron 丢失或移交队列溢出 → gap → 自我重新同步；假设组播采用 Max flow
  control，将 Min 记录为禁止（FP-R4）。
- `/health`、`/ready`（快照当前 + 心跳新鲜）、指标（连接数、发送消息数、慢消费者关闭数、
  重新同步数、assembler gap、watermark 滞后）、配置校验（标的/id 对比帧、K 线周期对比引擎、
  channel/stream-base 匹配）（FP-O1–O3）。
- 一个负载均衡器后的两个实例提供完全相同的流内容（FP-X1）。

**完成条件：** §14 的韧性场景通过；领导权变更后客户端连接保持在线，重新同步后订单簿正确；
两个实例对相同帧产生相同载荷。
**已实现：** `tests/parity.rs` 在相同的通道帧上启动两个实例，对比 `trade`、`bookTicker`、
`depthSnapshot`、`depthUpdate`、`kline` 以及稳定的按标的 `/metrics` 字段；
`market_data_system/README.md` 记录了副本验证步骤。

### U15 — 端到端集成、基准、文档（P1b-5）

证明整条链路并记录数字。

- 端到端测试（FP-T3）：嵌入式 Aeron driver，一个引擎节点发布（U10），一个服务实例，一个
  `tokio-tungstenite` 客户端在 place/fill/amend/cancel 过程中按顺序断言
  trade/bookTicker/depth/kline 帧、一次强制 gap 以及一次领导权变更——客户端连接在故障切换
  期间保持在线。双标的场景在同一个 socket 上切换 `UNSUBSCRIBE`/`SUBSCRIBE`，并断言
  `LIST_SUBSCRIPTIONS` 与 `/metrics` 中只有一条连接（已在
  `market_data_system/tests/ws.rs` 中实现）。
- 基准（FP-T4）：引擎在 feed 开/关时的 tap/发布开销（“撮合不得回退”门禁），以及服务
  `ws_fanout` 基准（N 个连接 × `bookTicker`/`depth@100ms`、序列化一次复用、每连接发送
  开销、assembler 内存）。结果记录在 [`PERFORMANCE.md`](../PERFORMANCE.md)。
- 文档：README/README_CN/AGENTS/TODO 更新新 crate、标志与 runbook（media driver、channel、
  flow-control 策略、保留量估算）。

**完成条件：** 端到端测试与两个基准合入；文档描述实际行为；CI 全绿（包含新 crate）。

### U16 — 新引擎/合约的动态标的发现（P1，期权前置条件）

服务当前要求 `--symbol`，并在启动时为每个标的固化一个 feed/source/runtime。期权为每个合约
创建一个独立不变的引擎，因此新合约必须无需重启行情数据服务即可出现。

- 注册文档、校验、NATS `announce`/`probe`/`status` 主题以及可选的文件适配器。
- 可变的标的映射与 runtime 创建；为发现的标的创建 feed source、WS 目录与快照请求器。
- 动态 `HistoryRuntime::AddSymbol/RemoveSymbol`、TDengine 子表、按标的 Lease，以及保留已下线
  标的但仍可查询的历史目录。
- Supervisor register → `ready` → enable-target 门禁；retire 排空 feed 并保留历史。
- 测试：无需重启即可新增/下线、首笔成交/K 线捕获、服务重启后重新发现、重复/线格式不匹配
  隔离、两副本 writer 选举。

**状态：** D0–D3 已实现（文件/NATS/Kubernetes 注册、动态运行时、历史 add/remove、
`market-data-register` 就绪门禁、operator 的 `DiscoveryRegistered`/`DiscoveryReady` 条件
以及 options cell 的 `Ready` 门禁）。**剩余：** D4（持久化/HA 注册表、多副本就绪 quorum
与 100–1,000 符号 soak）。**完成条件：**
[`MARKET_DATA_DISCOVERY.md`](../MARKET_DATA_DISCOVERY.md#11-acceptance-gates) 中的验收门禁
通过。完整设计见该文档。

### 推迟项（P2/P3，来自 MARKET_DATA_WEBSOCKET.md §16）

- `@aggTrade` 按价格分组的 sweep；`@miniTicker`/`@ticker` 24 小时滚动窗口（服务本地）。
- `GET /marketdata/depth` REST 快照端点（REST+WS 同步对等）。
- 进程内按 IP 的连接限流（可选）；fleet 自动扩缩容 runbook。
- 按 `symbol_id` 的多标的路由；按 DC 的中继；Kafka/NATS bridge 变体。
- 来自 U7：快照请求流 2010。参考服务已用 `--archive-dir`/`--replay-dir` 与
  `tests/archive.rs` 实现归档录制/回放。

### 测试矩阵新增项（U9–U16）

| 层 | 测试 |
|---|---|
| 引擎处理器（U9） | 每 entry 深度连续性（含空增量）；首笔成交实时 K 线；两个处理器输出一致；K 线 `q` golden 与 wire v8 golden + 拒绝 v7（推迟） |
| 引擎 Aeron 适配器（U10） | 每流 golden 字节；嵌入式 driver 往返；背压 → `GAP`、不阻塞 `apply`；领导权生命周期；快照/心跳节奏；2010 流请求往返 |
| 服务摄取（U11） | `FrameSource` 通道 driver；去重（重复、双会话）；快照重置；增量总量；watermark；gap→re-sync；心跳超时 |
| 服务 hub（U12） | 合并窗口；序列化一次；订阅时快照；每流 golden 载荷 |
| 服务协议（U13） | 流名称解析；控制协议与错误码；限制（ping/pong、24 小时、上限）；背压分级；Binance 规则 3–6 的字面用例 |
| 服务韧性（U14） | 故障切换保持连接；重启重建；优雅关闭；两个实例内容一致（`tests/parity.rs`） |
| 端到端（U15） | 引擎 + 服务 + WS 客户端穿过成交、gap 与领导权变更 |

## 消息目录与流（参考）

| 流 | 消息体 | 说明 |
|---|---|---|
| 2001 | `TRADE` | 每个 taker 一条，包含全部成交，从不采样 |
| 2002 | `BBO` | 每个改变订单簿的 entry 一条 |
| 2003 | `DEPTH_SNAPSHOT` | 接管/启动重置 + 恢复路径 |
| 2004 | `DEPTH_DELTA` | 每个触及档位的 entry 后总量；无变化时为空 |
| 2005 | `LIFECYCLE` | 每个 entry 一条；超过上限时先丢弃 `rested` |
| 2006 | `STATUS` | 每 `status_every`（默认 100）个序列号一条；gap 标志 |
| 2007 | `BAR` | 成交 OHLCV，已收盘 + 实时（`partial`） |
| 2010 | `SNAPSHOT_REQUEST` | subscriber → engine，固定 24 字节请求（`MSRQ`，v1） |

头部（64 B）：magic `AMKT`、当前版本 `7`、type、flags
（`SNAPSHOT|RESET|GAP|END_OF_BATCH|PARTIAL_BAR|BAR_CLOSE`；bit 4 保留）、`market_seq`、
`log_index`、`ordinal`、body length、epoch（Raft term）、leader id、`ts_ms`、`symbol_id`、
`sub_seq`、reserved。

## 测试矩阵

| 层 | 测试 |
|---|---|
| 订单簿 | 每种变更的日志；关闭日志零开销；改单增量 |
| 事件 | 每种事件类型的方向；amended/fill JSON 字段 |
| Wire | 每种消息头 + 体的编码、flags、长度；参考解码器往返每种消息体；固定的 v7 golden 帧；畸形帧拒绝 |
| 处理器 | 影子/BBO、每 entry 深度总量、K 线窗口（收盘/实时）、生命周期裁剪、gap、快照重置、跨副本相同键 |
| Apply | tap 帧携带事件/增量/时间戳；状态计数器 |
| 端到端 | JSONL 节点：trade、BBO、depth、bar、status；仅 leader 门控 |

## 工作规则

- 每个单元合入时都带有测试；若行为对用户可见，还要更新文档。
- U1–U6 没有增加 crate。后来的精确性工作为价格 × 数量增加了 `i256`。U10 在引擎上增加
  feature 门控的 `rusteron-client`/`rusteron-media-driver` 对（默认关闭）；U11 增加独立的
  `market_data_system/` crate（`rusteron-client`、`actix-ws`，`tokio-tungstenite` 为
  dev-dependency），它绝不触碰引擎二进制。
- feed 状态（日志、影子订单簿、K 线）是瞬态的，不进快照。U1–U6 保持 `SNAPSHOT_VERSION` 为
  3；后来的精确性/标的/费用工作把它升到 11，原因是复制的订单/事件字段、单标的精度配置、费用
  数据以及 schema v11 订单类型，而不是因为 feed 状态。

## 进度

| 单元 | 状态 | 说明 |
|---|---|---|
| U1 | **完成** | `OrderBook::depth_journal`、`DepthChange`、可选记录、每种变更的测试 |
| U2 | **完成** | `MatchEvent.side`；leader 在 intake 为 `Order.timestamp` 打戳；GTD 测试改为时钟相对 |
| U3 | **完成** | `src/market_data/{mod,wire}.rs`：影子订单簿、处理器、sink、tap、确定性消息键，26 个模块单元测试 |
| U4 | **完成** | `open_with_sinks`、tap 帧、`capture_market_data_snapshot`、`marketdata_status`、状态断言 |
| U5 | **完成** | `StorageConfig` 上的 `MarketDataConfig`、全部 CLI 标志（含 `--market-data-leader-only`）、leader watcher、source 门控 tap、21303 上的端到端测试 |
| U6 | **完成** | README/README_CN/AGENTS/TODO/AERON 更新；基准 `rest 1k bids + journal` |
| U8 | **完成** | 跨副本确定性 `(market_seq, sub_seq)`；所有变更排序；自动 GTD 清理；每个 taker 一条 TRADE；wire v7 encoder + reference decoder |
| U9 | **部分完成** | `start_with_sink` 接缝、每 entry 空深度增量与首笔成交立即出 K 线已完成（2026-12-01）；K 线 quote volume（`q`）推迟到 wire v8（TODO #34） |
| U10 | **部分完成** | `AeronSink`（rusteron 0.2.13、嵌入式/外部 driver、每流一个 publication、阻塞式发布任务、周期重置快照、空闲心跳、2010 流请求订阅）与外部 driver runbook 已完成；Linux 外部 driver IPC 与 loopback 组播扇出已由 `scripts/aeron-linux-lab.sh` 验证（2026-11-11），真实多主机 fabric 与领导权作用域的 publication 生命周期仍未完成 |
| U11 | **完成（demo）** | `market_data_system/`：`FrameSource`（JSONL + Aeron + channel）、按标的 feed、assembler、去重/watermark/gap 策略、缓存 |
| U12 | **完成（demo）** | 共享 WS hub：序列化一次广播、100/1000 ms 合并、订阅时快照、Binance 载荷、多标的键 |
| U13 | **完成（demo）** | Binance 客户端协议：raw/combined 端点、单连接跨标的实时 `SUBSCRIBE`/`UNSUBSCRIBE`、1024 流上限、ping/pong、24 小时轮换 |
| U14 | **完成** | 健康/就绪、指标、优雅关闭、无状态多实例设计；`tests/parity.rs` 证明两个实例发出相同载荷与稳定的按标的指标；`/metrics` 副本 runbook 见 `market_data_system/README.md` |
| U15 | **部分完成** | 引擎→Aeron→服务→WS 端到端测试与 crate README 已完成；`ws_fanout` 基准与数字已发布（16/64 客户端，macOS loopback 上 110-158k 帧/秒投递）；Linux 固定核运行仍待完成 |
| U16 | **完成（D0–D3）** | 通过文件、NATS 与 Kubernetes `MarketDataRegistration` CR 实现注册/心跳/下线；可变标的 runtime 无需重启即可创建 feed、WS 目录与动态历史子表；按标的清理会排空已下线 feed；supervisor `ready` 门禁已实现。D4（持久化/HA 注册表、100–1,000 符号 soak）仍待完成；见 [`MARKET_DATA_DISCOVERY.md`](../MARKET_DATA_DISCOVERY.md) |
| U7 | **部分完成** | 参考服务已实现归档录制/回放（`--archive-dir`/`--replay-dir`、`tests/archive.rs`）；快照请求流 2010 在引擎与服务两侧均已实现，并带有嵌入式 driver 往返测试。多标的属于部署层面。Aeron 适配器已移至 U10 |

## 验证（2026-10-28）

| 检查 | 结果 |
|---|---|
| `cargo test` | **155 个单元测试 + 52 个集成测试**通过（2026-11-04；包含精确性、标的配置、费用、quote volume、fee asset 与周期快照测试） |
| `cargo check --all-targets` | **0 警告** |
| `cargo test --test cluster test_market_data` | 通过；检查 place/amend/cancel 的 `market_seq` 锚点以及不设上限的 trade 消息 |
| U8 确定性 | 两个处理器输入相同帧时发出相同消息；接管快照延续相同的键；wire v7 golden 测试（scale-18 `i128`） |
| 自动清理 | `Place`/`Cancel`/`Amend` 在 intake 时间清理到期的 GTD；`Day` 只通过 `PurgeExpired`；由最早到期索引保护（没有 GTD 时不扫描） |
| `matchengine-raft --help` | 所有 feed 标志都存在，包括 `--market-data-status-every`、`--market-data-leader-only` 和 `--market-data-aeron-heartbeat-ms` |
| 快照/日志格式 | U8 本身保持 `SNAPSHOT_VERSION` 为 3；后续工作把它升到 4（事件窗口 + 去重表）、5（定点订单价格/数量）、6（最近成交 + 撮合事件定点）、7（单标的精度配置）、8（maker/taker 费率与成交费用）、9（资产元数据、tick/lot、数量单位与 fee asset）、10（用 `MatchErrors` 取代布尔费用溢出标志）和 11（owner identity、market-to-limit、trailing stop、peg 与 STP）。`market_seq` 存在于既有的 `OrderBook::sequence` 中 |
| 依赖 | 为精确 notional 乘法增加 `i256 0.2.5`；没有其他依赖 |

基准（每轮取 5 次最优，在加入最早到期保护之后）：rest 1k bids **40.1 µs**，rest 1k +
journal **42.8 µs**（开 tap 约 7%），sweep 1k/100 levels 49.1 µs，deep 20k sweep 929.5 µs，
partial 36.7 µs，IOC 69.6 µs，iceberg 36.9 µs，amend 69.2 µs，cancel 69.4 µs。同一套基准在
`23a3f71`（U8 之前）测得 37.3 / 39.5 / 46.9 / 913.4 / 34.0 / 64.6 / 35.2 / 67.0 / 67.8 µs；
差异在本机约 10% 的运行间波动范围内。没有 GTD 订单时自动 GTD 清理为 O(1)，仅在截止时间到期时
扫描；只有当订单簿确实持有 GTD 订单时，sweep 才检查 maker TIF。

### 排序（已由 U8 解决）

消息由 `(symbol_id, stream_id, market_seq, sub_seq)` 标识：

- `market_seq` 是复制的变更序列号；`Place` 使用 taker 订单序列号，`Cancel`/`Amend`/
  `PurgeExpired` 各消耗一个。止损级联锚定到触发它的 taker。
- 一个 taker 的全部成交放在一条 `TRADE` 消息中；其他产品每个 entry 发一次。
- 当 `market_seq % status_every == 0` 时发送状态；gap 是诊断性的，使用保留的
  `sub_seq = u16::MAX`。
- 接管快照是下一个序列号处的排他边界；它的重置 BBO 使用 `sub_seq = 1`，这样快照后的第一个
  帧在 `sub_seq = 0` 的 BBO 不会被去重掉。
- 测试对比两个输入相同帧的处理器以及一次快照接管；wire 当前为版本 7。


### 验证期间发现的缺口（已修复）

1. **`--market-data-leader-only` 在 U5 中但未实现。** 已补上（裸标志表示 true；
   `--market-data-leader-only=false` 让每个副本都发布）。
2. **U3 的“每条 wire 消息”缺少 `STATUS` 消息体测试。** 已补 golden 测试。
3. **U4 的“状态 JSON 与计数器一致”未被测试。** apply 层测试现在断言 tap 的
   `frames`/`dropped_frames` JSON。
4. **U5 的集成测试没有断言 status 行或快照顺序。** 现在要求出现 `status` 消息，并检查在
   重置快照之前没有 trade/BBO/depth 增量。
5. **领导权交接可能在重置快照之前发布增量，或丢失在捕获与开门之间已经 apply 的帧。** 修复
   方式是：在状态机锁内捕获并入队快照，之后才打开门控，并在 source 处对 tap 做门控，使
   follower 的帧绝不会排在接管快照之前。

U1–U6 的验收标准已满足。U7 的归档录制/回放已实现；快照请求流与多标的部署仍待完成。
头部 epoch 是当前 Raft term，`leader_id` 是已知 leader（没有时为 0）；leader watcher 在每次
指标变化时更新两者，因此重置快照与后续帧都携带当前领导权代次。
