# API 参考

> 本文档描述**引擎内部**的 Actix/gRPC API。浏览器/合作方使用的产品 API（现货、永续、期权的 BFF REST、公共行情 WebSocket 以及期权私有用户数据流）见 [`API_REFERENCE.md`](../API_REFERENCE.md)。

## HTTP 与 gRPC 接口

HTTP 应用和管理端点使用 JSON。每个 handler 返回一个 `Result` 包装，因此成功调用形如
`{"Ok": ...}`，转发或失败调用形如 `{"Err": ...}`。Raft 节点间 RPC 使用 gRPC，不走 HTTP
JSON API。可信服务使用下方单独的 gRPC `MatchEngineApi`；order system 和 clearing worker
不调用 JSON 应用路由。

### Raft gRPC API

Raft 节点间 RPC 仅由 `--http-addr` 端口 + 1000 上的 gRPC 提供；HTTP JSON 监听器上不挂载任何
Raft RPC：

- `AppendEntries`、`Vote`（一元）
- `InstallSnapshot`（客户端流式分块）
- `AppendStream`（双向流水线追加）
- `TransferLeader`（控制台使用的优雅领导者交接）

定义见 `match_engine/proto/raft.proto`。一元 append/vote 使用 `RPCOption::soft_ttl`，快照按
OpenRaft 配置的分块大小传输（默认 3 MiB，上限 8 MiB），双向消息上限均为 64 MiB。`Unavailable`
映射为 `RPCError::Unreachable`，超时映射为 `RPCError::Timeout`，其他状态映射为
`RPCError::Network`。

### 撮合引擎 gRPC 应用 API

`matchengine.raft.v1.MatchEngineApi` 与 Raft 共用 gRPC 监听器。它是 order-system BFF 和
clearing worker 内部使用的订单读写 API：

- `Write(bytes request)` - postcard `MatchEngineRequest`，返回 `{ log_index, response }`，其中
  `response` 是 `MatchEngineResponse` 的 postcard 线格式镜像。
- `Read(string key, optional min_applied_index)` - 与 `POST /read` 相同的 key，返回 JSON
  视图字符串。读成员可以在应答前等待某个写日志索引。
- `ReadLinearizable(string key)` - follower 线性一致读：先锚定到领导者的 linearizer，等待本地
  状态机，再返回本地视图。
- `GetLinearizer` - leader-only linearizer，供 follower read 和 follower 事件流使用。
- `Events(EventsQuery)` - leader 一致的事件页，使用紧凑的 `EventsResponse` postcard 镜像。
- `EventsStatus` - 保留事件计数器。
- `NodeStatus` - 节点 id/地址、leader id/地址、term、Raft 状态和健康标记。
- `EventService.StreamEvents` 仍是流式形式；follower 可以把流锚定到领导者并读取本地已应用
  事件窗口来服务它。

该服务复用 JSON 写处理器的边缘校验、symbol guard、intake timestamp 和准入限制。写请求、
`Events` 和 `GetLinearizer` 需要领导者；follower 返回 `FailedPrecondition`，metadata 带
`leader-id`/`leader-addr`，客户端据此切换 leader。`Read` 服务本地状态（可选等待
`min_applied_index`）；`ReadLinearizable`/`StreamEvents` 可以在锚定领导者之后由 follower
服务。部署只允许 BFF/clearing 身份访问 gRPC 端口时，设置 `MATCHENGINE_HTTP_WRITES=0` 禁用
JSON `/write`/`/write_batch` 订单变更；`ConfigureSymbol` 仍供 operator 使用。默认保持启用，
供工具、测试和演示脚本使用。

### 管理 API

- `POST /init` - 初始化集群；请求体为 `[]` 时只初始化当前节点，也可传
  `[[1, "127.0.0.1:21001"], ...]` 显式指定成员
- `POST /add-learner` - 添加学习者节点；请求体为 `[id, "host:port"]`
- `POST /change-membership` - 变更投票成员集合；请求体为 `[1, 2, 3]`
- `RAFT_WAL_FSYNC_MS` 未设置时，二进制要求至少 4 个投票成员：`/init` 和
  `/change-membership` 会拒绝更小的集合，`/write`/`/write_batch` 在达到 4 个成员前返回 `503`。
- `GET /metrics` - Raft 指标，加 OpenRaft `data_metrics`、`server_metrics` 和进程本地
  `transport_metrics`（心跳/复制 `AppendStream` 流与请求、快照发送/接收计数、字节数、平均和
  最大微秒数）。启用 `--features profiling` 时，`runtime_stats` 携带紧凑的运行时直方图摘要；
  未启用时该字段为 `null`。现有 `RaftMetrics` 字段仍平铺在顶层，外层仍是通常的
  `{"Ok": ...}` 包装。
- `POST /get_linearizer` - 从领导者获取读 linearizer（供 `/follower_read` 使用）

### 运维 API

- `GET /health` - 存活检查：报告 gRPC 监听器、Raft 角色/领导者、WAL 与状态机前沿。监听器、
  Raft 核心和存储可用时返回 `200`，否则返回 `503`。
- `GET /ready` - 就绪检查：仅在节点健康且已知集群领导者时返回 `200`；启动、选举或分区期间返回
  `503`。知道领导者的 follower 可服务读请求，写请求仍需发送给领导者。
- `GET /pretrade/status` - 交易前诊断：始终返回 `200`，包含已应用的 `symbol_config`、
  `symbol_locked`、挂单/止损计数、`sequence`、健康/领导者/恢复标记以及阻止 `ready` 的
  `reasons`；它是客户端 provisioning helper 的探针（`/ready` 仍是运维门禁）。
- `GET /read-policy/status` - 当前 leader 读策略及各读路径的 lease/ReadIndex 计数
- `GET /admission/status` - 每节点写入请求/订单单位准入上限及当前在途/峰值/准入/拒绝计数
- `GET /console/` - 内置运维控制台（HTML/CSS/JS），无需构建步骤或外部资源
- `GET /console/api/node` - 稳定的节点快照：健康、Raft 角色、存储前沿、事件和 feed
- `GET /console/api/cluster` - 当前成员关系中的本节点与对端快照
- `POST /console/api/actions/transfer-leader` - 优雅领导者切换（仅领导者）
- `POST /console/api/actions/elect` - 尽力而为的本地 Pre-Vote 选举请求
- `POST /console/api/actions/snapshot` - 触发本地快照
- `POST /console/api/actions/purge-log` - 清理本节点截至快照覆盖索引的日志
- `POST /console/api/actions/runtime-config` - 切换节点本地 OpenRaft 运行时开关
- `GET /console/api/actions` - 最近的内存操作记录

控制台操作要求 `X-Console-Action: 1` 请求头，并在进程内串行执行。控制台继承内部 HTTP
契约；TLS 和运维认证仍由网关负责。

### 应用 API

- `POST /write` - 通过 Raft 提交 `Place`、`Cancel`、`Amend`、`PurgeExpired` 或 `ConfigureSymbol` 请求。
  订单/变更请求返回分配的 `market_seq`（`Place` 同时是订单序列号），并携带该条目的首批事件（上限 512）。
  `ConfigureSymbol` 返回状态字符串，拒绝时使用 `error` 字段，不消耗市场序列号。`Place` 支持可选的
  `client_order_id`，`Cancel`/`Amend` 支持可选的 `client_request_id`，用于幂等重试（共享同一命名空间）。
  `/write` 也接受 `Batch { requests }` 信封；`/write_batch` 则以裸 JSON 数组接收同样的请求。
- `POST /write_batch` - 将 1–128 个非嵌套请求放入一个 Raft entry；响应中的 `batch` 数组逐项返回结果，
  事件序号在整个 entry 内连续。
- `/write` 和 `/write_batch` 共享每节点在途准入上限：`--max-inflight-writes`（默认 **1,024**
  个请求）和 `--max-inflight-write-orders`（默认 **8,192** 个订单单位，环境变量
  `MATCHENGINE_MAX_INFLIGHT_WRITE_ORDERS`）。单个请求占一个请求名额和一个订单单位；一个
  `/write_batch` 占一个请求名额并按条目数占订单单位，避免 128 单批次在请求上限下把排队量放大
  128 倍。达到任一上限时返回 `429 Too Many Requests`（gRPC `RESOURCE_EXHAUSTED`），客户端应
  退避重试。`--max-inflight-writes 0` 关闭两项限制；`--max-inflight-write-orders 0` 只关闭订单
  单位预算。`GET /admission/status` 报告 `limit`、`order_limit`、`in_flight`、
  `in_flight_orders`、`peak`、`peak_orders`、`admitted` 和 `rejected`。约 1,024 个并发客户端且
  需要更紧尾延迟时可把请求上限降到 `512`。`MATCHENGINE_HTTP_WRITES=0` 拒绝两条 JSON 写路由上的
  订单变更，但保留 `ConfigureSymbol` 供 provisioning 使用；订单入口改走 gRPC
  `MatchEngineApi`。
- `POST /read` - 从本地状态机读取（可能读到旧值）
- `POST /linearizable_read` - 线性一致性读；请求必须到达领导者
- `POST /follower_read` - 先获取新的领导者 linearizer 再在本地完成的线性一致性读；follower
  不缓存 linearizer（旧值可能漏掉已完成的写），并在跨节点跳转中复用同一个进程级 HTTP client。
  gRPC `ReadLinearizable` 和 follower `StreamEvents` 通过 gRPC 使用同一个领导者锚点。
- `POST /events` - 分页读取复制的撮合事件日志（`after`、`limit`、`wait_ms`）；线性一致且仅限
  领导者，支持可选长轮询。`wait_ms > 0` 的请求占用一个 `--max-inflight-event-waits` 长轮询名额
  （默认 **1,024**，`0` 关闭限制）；满额返回 `429`，`wait_ms = 0` 的普通页不占名额。
- `GET /events/status` - 保留事件窗口、淘汰计数和保留上限
- `GET /events/admission` - 长轮询准入计数（上限、在途、峰值、准入、拒绝）
- gRPC `EventService.StreamEvents` - 在 gRPC 监听器上按同一游标流式推送 postcard 编码事件页，
  支持 `wait_ms` 和 `max_pages`；`POST /events` 仍使用 JSON

#### 读一致性与 lease read

`POST /read` 和 gRPC `Read` 是本地读，可能过期，不受读策略影响；`min_applied_index` 只增加
一个 apply 屏障。需要 leader 一致性的路径默认使用 `local_lease`：`/linearizable_read`、
`/events`、gRPC `StreamEvents` 锚点、gRPC `ReadLinearizable` 和 `/get_linearizer` 先使用
OpenRaft 的调用侧 lease 缓存，再走核心 `ReadPolicy::LeaseRead` 路径。在 follower 上，
`ReadLinearizable` 和 follower `StreamEvents` 通过 gRPC 获取该领导者 linearizer 并在本地等待。
lease 读在 leader lease 有效时复用最近的 quorum 确认，省去新的往返；lease 过期时自动回退到
`ReadIndex`，quorum 可用时在回退延迟后成功，否则返回 Raft 读错误。

启动参数 `--read-policy read_index`（环境变量 `MATCHENGINE_READ_POLICY=read_index`）可强制每次
读都使用新的 quorum 往返；`--read-policy lease` 保留不带调用侧缓存的核心路径。本地缓存路径在
4 节点基准中读吞吐提升 11-36%，64 读者 p50/p99 降低约 40%。

Lease 与 local-lease read 假设节点间**时钟漂移有界**。使用 NTP 或 PTP；除非部署能保证 leader
lease 不会超过实际领导权，否则设置 `--read-policy read_index`。local-lease 缓存命中可能越过尚未
完成的写请求；需要读到某次写结果的客户端应先等待写响应。客户端重试是 **at-least-once**：需要
去重的写请求应设置 `client_order_id`（`Place`）或 `client_request_id`（`Cancel`/`Amend`），复制的共享提交映射会返回原始 sequence 和事件。下游事件消费者
应保证幂等：从 `(log_index, ordinal)` 恢复并按 `event_id` 去重；local-lease read 不改变这两个
契约。状态端点按读路径报告 `lease_attempts`、`lease_hits`、`lease_fallbacks`、
`lease_failures`、`read_index_attempts` 和 `read_index_failures`。

`/write` 背后的 Rust 类型：

```rust
pub enum MatchEngineRequest {
    Place { order: Order, client_order_id: Option<String> },
    Cancel { order: Order, client_request_id: Option<String> },
    Amend { order: Order, price: Option<Fixed>, volume: Option<Fixed>,
            client_request_id: Option<String> },
    PurgeExpired { now_ms: u64, day_close_ms: Option<u64> },
    ConfigureSymbol { config: SymbolConfig },
    Batch { requests: Vec<MatchEngineRequest> },
}

pub struct MatchEngineResponse {
    pub value: Option<String>,        // 兼容旧调用的序列号字符串
    pub sequence: Option<u64>,        // 分配的 market_seq
    pub events: SmallVec<[MatchEvent; 1]>, // 前 512 个事件；一个内联，序列化为数组
    pub events_truncated: bool,       // 还有更多事件时为 true
    pub error: Option<String>,        // 非致命的应用层错误
    pub batch: Vec<MatchEngineResponse>, // /write_batch 的逐项响应
}
```

每个订单/变更请求消耗一个 `market_seq`；`Place` 同时把它作为订单序列号，`ConfigureSymbol` 不消耗。
响应最多携带 512 个事件，完整批次从 `/events` 读取。成交事件携带 `quote_volume`、`volume_unit`、
`taker_fee`/`taker_fee_asset` 和 `maker_fee`/`maker_fee_asset`；行情 `TRADE` 与成交 `LIFECYCLE`
记录也包含相同字段（wire v7）。`client_order_id`（`Place`）与 `client_request_id`（`Cancel`/`Amend`）
可选并共享同一幂等命名空间：同一 key 重试返回原 sequence 和事件，不会重复下单或变更。每个 key
必须为 1–128 字节，字符集为 `[A-Za-z0-9._:-]`；空值会被拒绝，不需要幂等时请省略该字段。

`/write_batch` 在一个 `apply` 调用中按顺序执行子请求，后一项能看到前一项的结果；每项保留自己的
序列号和事件，所有事件共享该 entry 的日志索引且序号连续。单项被拒绝不会中止整个批次。空批次、
嵌套批次、超大批次以及批次内跨 `Place`/`Cancel`/`Amend` 重复的幂等 key 会在进入 Raft 前被拒绝。

`/read`、`/linearizable_read` 和 `/follower_read` 接收 JSON 字符串键，用于读取订单簿的命名视图：

- `orderbook_orders` / `orderbook_stops` - 兼容旧接口的全量读取（所有挂单 / 挂起止损单）
- `orderbook_orders_page:<before>:<limit>` - 最新挂单在前的一页；`before` 是排他的序列号上界，
  `limit` 上限为 200。返回 `{orders, next_before, has_more, total}`。
- `orderbook_orders_by_owner:<owner>:<before>:<limit>` - 相同的分页视图，但按 `owner_id` 过滤
- `orderbook_stops_page:<before>:<limit>` /
  `orderbook_stops_by_owner:<owner>:<before>:<limit>` - 挂起止损单的对应分页
- `orderbook_bids:<limit>` / `orderbook_asks:<limit>` - 按最优价优先的一侧行，上限 200
- `orderbook_order:<sequence>` - 一个挂单或挂起止损单，不存在时为 `null`
- `orderbook_counts` - `{bids, asks, stops}`，不复制整个订单簿
- `orderbook_last_trade_price` - 最后成交价（首笔成交前为 `null`），用于触发止损
- `orderbook_depth` - 买卖两侧前 10 档的聚合可见深度（`orderbook_depth:N` 可指定档数，上限 200）
- `orderbook_spread` - 最优卖价减最优买价（任一侧为空时为 `null`）
- `marketdata_status` - 行情 feed 计数器与门控状态（feed 关闭时为 `{}`）
- `orderbook_sequence` - 订单序列号计数器（兼容旧拼写 `orderbook_sequance`）
- `state_hash` / `state_digest` - 规范状态摘要和持久化计数
- `symbol_config` - 当前进程/集群复制的标的与精度配置
- `symbol_id` - 当前进程/集群唯一支持的标的
- `submission:<client_order_id>` - 指定 keyed placement 的保留幂等记录，或 `null`。仍在订单簿或
  挂起的订单记录会被钉住；终态记录遵循有界提交窗口。ledger dispatcher 用它恢复过期的 Submit。

分页读取把单个响应限制在最多 **200 行**；旧的全量读取保留用于兼容和诊断，不应作为控制台轮询
接口。

价格和数量在内部使用精确的 18 位定点整数。JSON 接受十进制字符串或旧版数字；撮合事件、`/read`
和行情 feed 输出十进制字符串，以精确往返 18 位小数。一个进程/集群只交易一个标的：
`SymbolConfig` 随 Raft 复制并写入快照，包含 base/quote `AssetId`/`AssetClass`、价格 tick、
base lot 和扣费资产策略；超过精度或不符合最小变动单位的订单会被拒绝。在 leader 上，`/write`
和 `/write_batch` 会在进入 Raft 前以 `400` 拒绝 `symbol_id` 与已配置标的不匹配的订单；状态机
仍会再次校验作为纵深防御。扩展多标的方式是每个标的运行独立的进程/集群，从而隔离资源与故障；
内部统一归一化到 18 位。

`/write` 接受的订单示例（注意字段名是 `sequence`）：

```json
{"Place": {"order": {"live": "Limit", "side": "Buy", "volume_unit": "base", "price": "4000.25", "volume": "4.4", "maker_fee_rate": "0.001", "taker_fee_rate": "0.002", "id": 1, "sequence": 1}, "client_order_id": "order-123"}}
```

`client_order_id` 可选；省略时保持旧的非幂等行为。`volume_unit` 默认是 `base`；设为 `quote` 时
`volume` 是毛 quote 金额（限价单按限价归一化为 base，市价单使用 quote 预算/目标扫描）。

交易前设置当前进程的标的、资产和允许精度：

```json
{"ConfigureSymbol": {"config": {
  "symbol_id": 0,
  "base_asset": {"code": "QQQ", "class": "etf", "decimals": 4},
  "quote_asset": {"code": "USD", "class": "fiat", "decimals": 2},
  "price_decimals": 2,
  "price_tick": "0.01",
  "base_lot": "0.0001",
  "fee_asset_policy": "quote",
  "stp": "off"
}}}
```

配置会随 Raft 复制，并在首个订单被接受后锁定。有挂单或已经开始交易后修改配置会被拒绝。在正在
发布行情的节点上，成功修改还会为新标的排队一个重置快照。该非致命错误通过响应的可选 `error`
字段返回，写入本身仍会提交。`stp` 默认 `"off"`；启用时网关必须填充 `order.owner_id`。

### Provisioning helper 与交易前就绪

`MatchEngineClient` 提供标准的 provisioning 流程：

```rust
let config = SymbolConfig::new(7, 2, 2)?;
let status = client.provision_symbol(config.clone()).await??;
assert_eq!(config, status.symbol_config);

// 等待节点健康、已恢复、有 leader、未锁定且订单簿为空。
let ready = client
    .wait_for_pretrade_ready(&config, Duration::from_secs(15))
    .await??;
assert!(ready.ready);
```

`provision_symbol` 在本地校验配置，拒绝已锁定 symbol 或非空订单簿，仅当已应用配置不同时才写入
`ConfigureSymbol`，随后校验已应用配置。`wait_for_pretrade_ready` 轮询 `GET /pretrade/status`：
配置不匹配立即失败，传输错误和 `ready == false` 在超时前重试；两者与 `write`/`write_batch` 一样
返回外层传输错误和内层应用错误。`GET /pretrade/status` 只读服务节点本地；启用下单前请把客户端
指向 leader（或让写路径转发）。

费率字段（`maker_fee_rate`、`taker_fee_rate`）是网关按用户等级带入的有符号 `Fixed` 小数：
`"0.001"` 表示 10 bps，负值表示返佣，缺省为零。引擎按挂单价格 × 成交数量计算每笔成交的名义金额，
随后对吃单订单收取吃单费率、对挂单订单收取挂单费率。费用按 18 位小数向零截断；当依赖值超出支持的
定点范围时，成交携带有序的 `error` 集合（`notional_overflow`、`taker_fee_overflow`、
`maker_fee_overflow`）。存在错误码时对应数值字段为 `0`，因此只有错误码缺失时零才是权威值；Rust
消费方可使用 `MatchResult`/`MatchEvent` 的 `exact_*` 访问器。为保持 snapshot v11/wire v7 契约，
未改为可空字段。引擎只记录费用，不维护余额：订单系统冻结交易资产，清算系统从冻结资产中扣费。

法币、稳定币、加密货币、ETF 和股票等标的的 base/quote 数量语义与按资产扣费已实现。
ETF/股票 base 的费用始终以 quote 资产结算；加密货币和法币对法币（FX）默认使用收到资产，
加密货币也可显式选择 quote 或 base。quote 数量仅支持普通限价单和市价单；quote iceberg 和 FOK
在准入时被拒绝。完整模型见 [`docs/spot/FEE_DEDUCTION.md`](../spot/FEE_DEDUCTION.md)；第三资产
fee token 和衍生品不在引擎范围内，交易时段、结算、公司行为以及固定/监管/最低/税费由外部订单
系统负责。

其他订单类型字段（`tif`、`post_only`、`stop_price`、`display_volume`、`hidden_volume`、
`timestamp`）都是可选的，默认就是普通的 GTC 限价单：

```json
{"Place": {"order": {"live": "Limit", "side": "Sell", "price": 4000.0, "volume": 100.0, "tif": "IOC", "display_volume": 10.0}}}
```

撮合引擎在应用订单时会覆盖 `sequence`，接收请求的领导者还会在入口处覆盖 `timestamp`，因此客户端
发送的这两个值都会被忽略（约定填 `0`）。`sequence` 可选，默认值为 `0`。

订单身份分为三个独立字段：

- `id` 是客户端元数据，不是订单簿键，也不校验唯一性；允许重复 `id`。
- `sequence` 由引擎在应用时分配；后续撤单/改单必须使用返回的序列号。簿上订单键为
  `(方向, 当前价格, sequence)`，停在场外的止损单为 `(方向, sequence)`。`Place` 中客户端发送的
  `sequence` 会被忽略。
- `client_order_id` 与 `client_request_id` 分别是 `Place` 与 `Cancel`/`Amend` 的有界幂等 key，
  在同一个共享 map 中保留最近 262,144 次提交。窗口内重试返回原序列号和事件；被淘汰后重试会变成
  新请求。它们从不用于定位挂单。

`Cancel` 或 `Amend` 的键找不到挂单时，仍会消耗一个 `market_seq`，并产生原因为 `order_not_found`
的 `Rejected` 事件。`/write` 仍返回 `200`，因为请求已经提交；权威结果是事件而不是 HTTP 状态码。

收到 `/write` 或 `/write_batch` 的 follower 会返回 **`503 Service Unavailable`**，响应体为类型化
JSON 而非不透明错误：

```json
{"error":"not_leader","leader_id":1,"leader_addr":"127.0.0.1:21001","reason":"NotLeader"}
```

尚未知领导者时（初始化前或选举中），`leader_id`/`leader_addr` 为 `null`。Rust
`MatchEngineClient` 会通过 `/metrics` 重新发现领导者来跟随重定向；无法使用该方式的网关可读取
`leader_addr` 后重试。只对带幂等 key 的请求重试——不带 key 的 `Cancel`/`Amend` 重试可能重复变更。
响应体不是 JSON 的普通 503（例如四投票者下限）属于边缘拒绝，不是重定向。

### Schema v11 订单类型

Snapshot v11/wire v7 增加四种可选订单特性，默认关闭，省略新字段的订单行为与 v10 完全一致。
完整语义见 [`docs/ORDER_TYPES_V11.md`](../ORDER_TYPES_V11.md)；API 字段为：

- `market_to_limit`（`bool`）：`Market` 订单扫单后，把剩余量以最后成交价挂为普通限价单。入场时
  忽略 `price`；挂出的剩余量变成普通 `Limit`，该标志被清除。无成交则整单撤销。与该标志组合的
  IOC/FOK、post-only、止损、冰山和 quote 数量会被拒绝。
- `trail_offset`（`Fixed`）：止损单的正数移动距离。入场时 `stop_price` 必须为 `0`；
  `trail_reference` 由引擎管理（客户端值会被覆盖）并随快照持久化以支持重启。当前派生触发价在
  `stop_price` 中报告。
- `peg`（`"primary" | "midpoint" | "last_trade"`）和 `peg_offset`（有符号 `Fixed`）：价格由非 Peg
  流动性派生的挂单限价单。`price` 必须传 `0`。参考变化时订单以新序列号重新定价并产生 `amended`
  事件；目标价格会穿越时以 `peg_would_cross` 撤销；缺少参考时返回 `peg_reference_unavailable`。
- `owner_id`（`u64`，可选）：自成交防护使用的交易者身份。标的 `stp` 策略为 `off`（默认）、
  `cancel_resting`、`cancel_aggressor` 或 `cancel_both`。STP 只在两个非空 owner id 之间匹配；
  匿名订单永远不会触发自成交防护。

示例：

```json
{"Place": {"order": {"live": "Market", "side": "Buy", "volume": "5", "market_to_limit": true, "sequence": 0}}}
{"Place": {"order": {"live": "Limit", "side": "Sell", "price": "99", "volume": "1", "trail_offset": "1", "sequence": 0}}}
{"Place": {"order": {"live": "Limit", "side": "Buy", "price": "0", "volume": "2", "peg": "primary", "peg_offset": "0", "sequence": 0}}}
{"Place": {"order": {"live": "Limit", "side": "Sell", "price": "100", "volume": "1", "owner_id": 42, "sequence": 0}}}
```

Peg 订单的 `Amend` 不接受 `price`，因为价格是派生的。amend key 中非零的 `order.peg_offset` 表示新
偏移，`0` 表示保持当前偏移（要归零请撤单后重下）。移动止损的 `Amend` 用 `order.trail_offset`
表示新偏移；回传当前派生 `order.stop_price` 可接受，传入不同的非零触发价会被拒绝，因为触发价是
派生的。被拒绝的操作仍会消耗一个市场序列号并发布 `rejected` 事件。
