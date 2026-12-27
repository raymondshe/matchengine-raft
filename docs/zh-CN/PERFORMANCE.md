> **当前实时 API 权威基线（2026-12-27）：** 见英文文档 [Canonical HFT gates and live order-API baseline](../PERFORMANCE.md#canonical-hft-gates-and-live-order-api-baseline-2026-12-27)。本文件其余表格为历史或子系统级基准。

# 性能细节

## 生产配置决策（2026-11-08）

测量支持两种生产配置；不要把有损 WAL 模式与单投票者部署混用。无 fsync 模式要求至少 4 个投票者。

### 方案 A：最大吞吐（性能优先，推荐）

| 配置 | 选择 |
|---|---|
| WAL 持久化 | 保持 `RAFT_WAL_FSYNC_MS` 未设置（不 fsync） |
| 投票者 | 至少 4 个；无 fsync 时二进制强制 |
| 读策略 | `local_lease`（默认）使用 OpenRaft 调用侧 lease 缓存；NTP/PTP 时钟漂移有界且 `/read-policy/status` 显示 lease 命中时保留，否则设置 `--read-policy read_index`；核心 `lease` 路径保留用于对比 |
| Raft 运行时 | `RAFT_CORE_WORKERS` 未设置或 0（共享运行时） |
| OpenRaft 批处理 | 默认 `max_payload_entries=300`、`purge_batch_size=1`、`api_batch_linger_ms=0` |
| 写入准入 | 每节点 1,024 个并发 `/write` 或 `/write_batch` 请求及 8,192 个在途订单单位（批次按条目数计）；超出返回 `429`；`512` 为更紧尾延迟选项，`--max-inflight-writes 0` 关闭两项限制 |
| 快照 | 默认每 100,000 条日志或 30 分钟 |
| 异步 WAL | 默认关闭；2026-12-27 起 quickstart 由 `SymbolShard.spec.raft.asyncWal: true` 显式启用（仍为每次追加 fsync，见英文 [PERFORMANCE.md](../PERFORMANCE.md#canonical-hft-gates-and-live-order-api-baseline-2026-12-27)） |
| 构建 | 默认 release profile，无需 LTO |
| 行情 | 8,192 帧队列、默认 leader-only、生产使用外部 sink |

二进制默认值已经实现该方案，包括默认 local-lease read；无法保证时钟漂移有界时设置
`--read-policy read_index`。

方案 A 在非正常崩溃时**会丢失数据**。四投票者保护的是单个节点丢失未 fsync 尾部的情况，不保护
同时多节点故障或整机断电。已确认写入必须在这种情况下存活时，使用方案 B。

实测范围：四节点无 fsync 集群 **5,039 串行 writes/s**、**512 预连接在途 114,484 writes/s**（p99 5.76ms）、
**1,024 在途 99,330 writes/s**（p99 8.74ms）、串行 128 单批次 **227,319 单/s**、100 x 32 并发批次
**216,163 单/s**。单节点无 fsync 串行更高（9,648/s），因为没有 3/4 quorum 往返；容量估算用集群行。

客户端：`/write_batch` 每批 32–128 单。128 单吞吐最高；32–64 延迟更低。服务端默认每节点最多
**1,024** 个并发 `/write` 或 `/write_batch` 请求和 **8,192** 个在途订单单位（批次按条目数计）；
超出返回 `429`，客户端应退避重试。约 1,024 个
并发客户端且需要更紧尾延迟时降到 `512`；`--max-inflight-writes 0` 可关闭拒绝。批量实测形状为
100 个并发 32 单批次，远低于该上限。`apply` 在整批期间持有状态机锁，不要超过 128 单上限。

### 方案 B：持久写入

设置 `RAFT_WAL_FSYNC_MS=0`，其余运行时、OpenRaft、快照、行情和构建选择不变，并用 `/write_batch`
摊薄 fsync。单节点实测：串行 262 writes/s、并发 17.9k writes/s、100 x 32 并发批次 180.2k 单/s，
串行 p50/p99 3.9/5.0ms。四节点每次追加模式尚未测量；quorum 往返和 follower fsync 会进一步降低。

### 不采用的选项

| 选项 | 测量 | 决策 |
|---|---|---|
| `max_payload_entries=1,024` | 256 在途 66.0k vs 90.6k | 保留 300 |
| `purge_batch_size=1,024` + 每 1,000 条快照 | 58.3k；快照密集对照 60.3k | 保留 1 和 100k 快照策略 |
| `api_batch_linger_ms=1` | 37.4k，p99 19.75ms | 保留 0 |
| `RAFT_CORE_WORKERS=2` | 65.7k vs 90.6k；配对 A/B 在噪声内；单 worker 再低约 7% | 共享；仅用于隔离 |
| Thin LTO + `codegen-units=1` | 77.8k vs 74.1k 对照，在主机波动内 | 保留默认 profile |
| 异步 WAL | 存储 6.6x，但 e2e 18.3k vs 17.3k（噪声） | 默认关闭；2026-12-27 quickstart 通过 `raft.asyncWal` 显式启用，以页缓存写入 + 后台 fsync 与 `broadcast_submitted_on_append` 压低尾延迟（每次追加持久性不变） |
| 10ms fsync | 7,374 writes/s，p99 2.2-3.0ms | 不采用：被两种方案同时压制 |
| 100ms fsync | 9,495 vs 9,648 writes/s；仍有损且无四投票者保护 | 不选；仅在接受 100ms 丢失窗口且有 4 投票者时使用 |
| 每价位 bucket | sweep 2.00x / deep cancel 3.27x / amend 2.28–2.74x / BBO query 6.09x；但稀疏 amend 0.88x、depth 0.94x | 保留当前订单簿；原型基准已移除，实测结论保留在英文性能文档 |
| Arena 分配器（`bumpalo`） | 外部评审中单操作延迟差 79-88% | 保留内联缓冲；不采用 |
| 高负载全量 `/read orderbook_orders` | p99 134ms，峰值 RSS 1.49GiB | 用 `orderbook_depth:N`，全量读不要放热路径 |
| 无界行情队列 | 2M fills/s 过载测试依赖丢弃 + GAP | 保留 8,192 有界队列 |

### 经验规则

- 本地 `/read` 是快路径但可能过期；`/linearizable_read` 和 `/events` 使用读策略。lease 在 1/64
  读者下把 `/linearizable_read` 提升 2.17x/1.71x，`/events` 提升 1.46x/1.18x；依赖前确认 fallback 计数。
- 不要把 `--match-event-log` 或 `--market-data-log` 当生产 feed；它们是节点本地调试 sink。使用
  复制 `/events` 游标或 Aeron 行情服务。
- 除非刻意调整事件窗口，保持 `--max-events` 默认 262,144；更大窗口增加内存和快照成本。
- 所有集群数字来自四节点同进程 loopback；上生产前在部署硬件重跑 `cluster_e2e`、`read_e2e` 和 `e2e`。

## 已实现的性能设计

- 每节点写入准入默认限制 1,024 个并发 `/write` 和 `/write_batch` 请求及 8,192 个在途订单单位（批次按条目数计），超出返回 `429`，并在 `/admission/status` 暴露请求/订单单位上限、在途、峰值、准入和拒绝计数；512 为更紧尾延迟选项，`--max-inflight-writes 0` 关闭两项限制。
- 每个复制追加批次按 `--max-wal-append-bytes`（默认 8 MiB）切成按字节有界的写入，但仍共用一次磁盘锁和一次 fsync；fsync 由 `RAFT_WAL_FSYNC_MS` 控制（未设置 = 不 fsync，`0` = 每次追加，`N` = 每 N ms 周期）。默认 8 MiB 不会切分 100 条的 storage 基准批次，追加速率保持在既有运行波动范围内（两次本机运行 1.26M–3.30M 条/s，既有基线 2.15M）。
- `pread` 读取配缓存文件句柄，追加与复制读取互不阻塞。
- 订单簿、事件窗口和去重表常驻内存，`apply` 不做磁盘 IO。
- gRPC 使用双向 `AppendStream` 流水线复制，并为每个对端维护独立的复制、心跳、快照连接和调优的
  HTTP/2 窗口/keepalive。
- 快照按 OpenRaft 配置的分块大小传输（默认 3 MiB，上限 8 MiB）；`log/state` 和
  `snapshot/current.snap` 都原子替换。
- 事件窗口由 `--max-events` 限制并通过 `/events` 分页；`/read orderbook_orders` 不会复制事件窗口。
- WAL 追加不再逐条 clone entry；恢复时顺序扫描 segment；连续日志读取合并为一次 `pread`；快照编码/写盘在状态机锁之外执行，快照 body 通过增量 CRC writer 直接流式写盘。
- gRPC 服务故障对 `run()` 是致命的：先停止 HTTP、回收后台任务并关闭 Raft，再返回错误；HTTP 请求只记录一次日志。

## 账本零拷贝编解码、缓冲池与专用运行时（#41c，2026-12-22）

2026-12-22 在 Apple Silicon 开发主机、Rust 1.100.1、release bench profile 上测量。共享
`matchengine-ledger-kit` 的 postcard 线格式保持不变（版本字节 + postcard 主体，wire/snapshot
版本不变）；gRPC API 的 protobuf `bytes` 字段改为 `bytes::Bytes`（`prost` `.bytes(".")`），
tonic 解码时直接切片而不是复制进 `Vec`。请求/响应使用 8 分片、受上限约束的 `BufferPool`
（默认 64 个空闲缓冲，每个最多 256 KiB），`Bytes` 的 owner 在 RPC 结束后把缓冲还回池。
`raft_grpc` 同样用 `Bytes` 传递 Raft/快照信封，并从共享 `Arc<[u8]>` 切片快照块而不是逐块复制。

- `ledger/benches/wire.rs`：postcard 命令编码 16.4 → 13.5 ns，解码 29.2 → 28.7 ns；响应编码
  19.0 → 17.2 ns，解码 33.0 → 28.6 ns（33 B 命令 / 29 B 响应，均为 2M 次迭代）。同一程序内
  prost `bytes = "vec"` 信封解码 44.9 ns，`bytes = "bytes"` 信封解码 11.0 ns（4.1x 提升）；
  pooled `Bytes` 编码 44.9 ns，对比 `Bytes::from(Vec)` 46.0 ns（2–3% 提升）。主机噪声下的
  `to_extend` 旧编码对照为 15.9–16.9 ns，直接写 `Vec` 的新 flavor 为 13.5–19.2 ns，主要收益
  来自去掉信封解码复制和客户端每次重试的 `Vec` clone/`to_vec`。
- `ledger/benches/grpc_accounts.rs`（100 万 `GetAccount`、10 万 `Submit(Deposit)`，100 万账户
  fixture，单投票者，无 WAL fsync，1 客户端）：基线 / 改动后共享运行时 / `RAFT_CORE_WORKERS=2`
  的 `GetAccount` p50 为 54.08 / 43.88 / 37.75 µs、p99 为 279.71 / 149.33 / 111.54 µs，RPS 为
  13,507 / 17,604 / 23,520；`Submit(Deposit)` p50 为 114.25 / 89.88 / 94.13 µs、p99 为
  391.67 / 367.75 / 306.75 µs，RPS 为 7,129 / 8,694 / 9,144。快照始终为 57,900,983 字节，
  最终 seq 为 2,100,000；均为同机单次样本而非置信区间。

改动后的共享运行时把读 p50/p99 降低 19%/47%，写 p50/p99 降低 21%/6%；专用 2 worker 运行时把读
p99 再降 25%（RPS +34%），顺序写 p50 略有回退，因此默认仍为共享运行时（未设置或 0），读密集
或需要隔离的单元可用 `RAFT_CORE_WORKERS=2`。8 客户端对照（100 万读、10 万写）中共享运行时
更优：`GetAccount` p50/p99 为 227.33 / 438.21 µs、34,040 RPS（专用运行时 252.92 / 493.42 µs、
30,529 RPS）；`Submit(Deposit)` p50/p99 为 87.46 / 306.42 µs、9,688 RPS（专用运行时
104.71 / 491.13 µs、7,354 RPS），与引擎的专用运行时结论一致，保留共享为默认。四个账本二进制
都通过 `matchengine-ledger-kit::runtime::build_raft` 支持该选项。完整表格见
[英文 PERFORMANCE.md](../PERFORMANCE.md#ledger-zero-copy-codec-buffer-pool-and-dedicated-runtime-41c-2026-12-22)。

## 期权账本 10 万/100 万持仓验收（#57）

2026-12-18 在 Apple M4 开发主机（10 核、25 GiB、Rust 1.93.1、release bench profile）上使用
`options_ledger/benches/positions.rs` 测得：128 个合约，50% 多头 / 50% 空头未平仓，100 万持仓
fixture 的规范快照为 61.1 MiB，包含 4,000 次下单写入、每种读 10,000 次以及四读者锁竞争。完整
方法以及 146 合约的实时 BFF 冷缓存 / worker 滚动检查见
[`options/OPTIONS_LEDGER_ACCEPTANCE.md`](../options/OPTIONS_LEDGER_ACCEPTANCE.md)。

| 检查项 | 10 万持仓 | 100 万持仓 |
|---|---:|---:|
| 快照编码 + 写盘 | 26.6 ms · 6.2 MiB | 206.9 ms · 61.1 MiB |
| 恢复 / 重建 / 校验 | 40.7 ms | 829.2 ms |
| 状态机快照总计 | 22.8 ms | 213.4 ms |
| 重叠 apply COW 复制 | 2.59 ms | 88–152 ms |
| `PlaceOptionIntent` apply p99，无竞争 | 3.8 µs | 3.9 µs |
| `PlaceOptionIntent` apply p99，四读者竞争 | 42.2 µs | 35.7 µs |
| apply 锁等待 p99，四读者竞争 | 32 µs | 28 µs |
| `positions_by_contract(128)` 读 p99 | 5.75 µs | 9.92 µs |
| `contract_risk` 读 p99 | 125 ns | 125 ns |
| 全量 128 合约风险扫描 | 25.7 ms | 313.9 ms |

## 四节点无 fsync 基线（2026-11-07）

`cargo bench --bench cluster_e2e -- --rounds 3` 在 loopback 上启动四个同进程投票节点
（HTTP 25101–25104，gRPC 26101–26104），一次 `/init` 初始化全部四个成员，关闭 WAL fsync，
每轮使用全新集群并排除 50 次预热写入。三轮中位数：

| 工作负载 | 结果 |
|---|---:|
| 串行 `/write` | 5,039 writes/s（范围 4,637–5,378） |
| 串行 `/write` p50 / p95 / p99 | 186.75 µs / 288.33 µs / 368.88 µs |
| 并发 `/write`（1,000 在途） | 35,152 writes/s（范围 32,851–36,055） |
| 串行 `/write_batch`（每批 128 单） | 227,319 单/s（p50 563.42 µs / p99 622.46 µs） |
| 并发 `/write_batch`（100 × 32 单） | 216,163 单/s |

同机单节点无 fsync 对照（`cargo bench --bench e2e` 三轮）：串行 10,165 writes/s（p50
87.46 µs / p99 166.96 µs）、并发 33,831 writes/s、128 单批次 310,338 单/s、并发批次
223,406 单/s。四节点串行路径每个写入多一次 3/4 quorum 往返，吞吐约为单节点一半、p50/p99
约为 2.2 倍；并发写入和批次通过流水线把差异缩小到几个百分点。四个节点在同一进程、
loopback 上运行，覆盖 Raft quorum 与 gRPC 传输成本，但不模拟跨主机网络、独立机器故障或
节点间磁盘竞争。

## 写并发与批处理 sweep（2026-11-08）

`cargo bench --bench cluster_e2e -- --rounds 2 --concurrency-only` 在服务端运行时启动四节点
无 fsync 集群，客户端在独立运行时按 1/8/64/256/1024/4096 个在途请求扫描。该 sweep 设置
`--max-inflight-writes 0`，测的是无上限路径；默认准入见[写入准入控制](#写入准入控制2026-11-09)。
两轮中位数：

| 发起 clients | writes/s | p50 | p95 | p99 |
|---:|---:|---:|---:|---:|
| 1 | 5,778 | 169.3 µs | 216.8 µs | 293.9 µs |
| 8 | 26,958 | 309.8 µs | 413.1 µs | 455.7 µs |
| 64 | 79,191 | 792.5 µs | 1.064 ms | 1.662 ms |
| 256 | **90,569** | 2.256 ms | 5.487 ms | 6.467 ms |
| 1,024 | 44,829 | 14.199 ms | 20.040 ms | 21.789 ms |
| 4,096 | 50,996 | 19.707 ms | 64.566 ms | 76.465 ms |

这些行在 TCP 建连前开始计时，因此 1,024/4,096 主要受连接建立限制，而不是纯在途测量。使用
`--preconnect` 后，引擎在 **512 在途 116.9k writes/s**、**1,024 在途 99.3k**（p99 5.9/8.7ms）；
见[写入准入控制](#写入准入控制2026-11-09)。1/8/64/256 行可作为连接风暴基线，容量和尾延迟用预连接行。

单因素 sweep（同一拓扑）结论：`max_payload_entries=1024`、`purge_batch_size=1024`（配合
`LogsSinceLast(1000)`）、`RAFT_CORE_WORKERS=2` 和薄 LTO + `codegen-units=1` 都没有稳定收益；
`api_batch_linger_ms=1` 明显退化。`api_batch_linger_ms` 字段单位是毫秒，100/500µs 无法表示；
最小的非零值 1ms 已经伤害吞吐和尾延迟，100ms 还会耗尽客户端临时端口。因此保留
`300 / 1 / 0 / shared` 和默认构建 profile。快照密集策略本身在 256 客户端下损失约三分之一吞吐，
单纯增大 purge batch 没有恢复。所有节点仍在同一进程/主机；本节的 1,024/4,096 行包含 TCP 建连，
预连接 sweep 把真实平台定在 512–1,024 在途。

## 异步 WAL 原型（2026-11-08）

异步 WAL 原型（feature-gated）写入 WAL 批次并更新可见日志，把 `sync_data` 交给 Tokio
`async-wal` worker；只有 fsync 后才触发 `IOFlushed`。存储基准会先入队全部 200 个批次再等待
回调，模拟 Raft 流水线。每种模式 5 轮，20,000 条真实订单、每批 100 条、512 KiB 分段：

| 模式 | 追加吞吐 | 范围 |
|---|---:|---:|
| 每次追加，同步 | 26,043 条/s | 25,839-26,314 |
| 每次追加，异步原型 | **172,374 条/s** | 65,176-192,160 |

异步中位数约为同步的 **6.6x**，但波动很大：一轮只有 65.2k，其余四轮为 168k-192k；worker 的
fsync 批处理和文件系统时序影响明显。读/重开数字接近。这是存储层结果；Raft 级 A/B 见下。

单节点 Raft 级 A/B 使用同一 `e2e` 套件、多线程运行时、每次追加模式，每种配置 3 轮。串行写入
两种模式都约 258-260 writes/s，因为每个请求仍需等待 `IOFlushed`。1,000 并发写入中位数为同步
18,344/s、异步 17,277/s；100 x 32 并发批次为同步 152,833、异步 157,414 orders/s。差异都在约
10% 的轮间噪声内：在这台单节点 macOS 主机上，异步路径**没有稳定的请求路径收益**。存储层收益
来自在等待回调前排队 200 个追加批次；而 Raft 并发请求本身已经重叠同步 fsync，操作系统级
group commit 已经获得了大部分可用批处理。

原型默认关闭，只支持每次追加模式。`tests/cluster/test_storage.rs` 证明回调等待 fsync、
flush 前可读、丢失尾部恢复和日志可继续追加；`tests/cluster/test_async_wal.rs` 证明 Raft 节点
可以提交并重开。生产化仍需 Linux 多节点 A/B、周期模式支持、更广的崩溃/故障转移覆盖，以及
比当前请求路径暴露更多追加流水线的设计。

## 写入准入控制（2026-11-09）

每个节点为 `/write` 和 `/write_batch` 增加了有界在途准入：`--max-inflight-writes`（环境变量
`MATCHENGINE_MAX_INFLIGHT_WRITES`）默认 **1,024**，`0` 关闭拒绝但仍统计计数。超出上限的请求立即
返回 `429 Too Many Requests`，不会堆积在 Raft/apply 之后。`GET /admission/status` 报告上限、
当前在途、峰值、准入和拒绝总数。上限按请求计数，不按订单计数：一个 128 单 `/write_batch`
只占一个名额。

### 预连接并发 sweep

早期 sweep 在 TCP 建连前开始计时，且所有客户端共享一个连接池，因此 1,024/4,096 行主要受连接
建立影响，真正的在途请求往往只有几百个。`--preconnect` 在 barrier 前为每个客户端建立一条
keep-alive 连接并消费响应体，延迟只反映请求排队和 apply 工作。

四节点无 fsync 集群，3–4 轮中位数，256–2,048 个预连接客户端。单元格为 **准入 writes/s / p99**，
括号内为拒绝数中位数，粗体为该行最高准入吞吐。被拒请求是快速 `429`，不计入准入延迟；这是
不重试的开环突发，生产客户端应退避重试。

| 预连接客户端 | 上限 0 | 上限 256 | 上限 512 | 上限 1,024 |
|---:|---:|---:|---:|---:|
| 256 | 97.9k / 3.65 ms | 91.9k / 3.89 ms | 97.5k / 4.00 ms | 96.3k / 3.79 ms |
| 512 | 116.9k / 5.92 ms | 85.6k / 5.99 ms (499) | **114.5k / 5.76 ms** | 111.2k / 5.96 ms |
| 1,024 | 96.5k / 9.42 ms | 73.2k / 5.66 ms (512) | 78.6k / 6.87 ms (452) | **99.3k / 8.74 ms** |
| 2,048 | **107.4k / 17.46 ms** | 80.8k / 14.36 ms (884) | 91.2k / 13.39 ms (704) | 83.3k / 14.12 ms (637) |

256 客户端时所有上限都在噪声内。512 客户端时 256 上限拒绝约三分之一，准入吞吐降到 85.6k；
512/1,024 上限全部准入，保持 111–117k、p99 约 6ms。1,024 客户端时 1,024 上限基本等同无上限
（99.3k、p99 8.74ms），而 512 上限拒绝约 44%，降到 78.6k。2,048 客户端时无上限最快（107.4k）
但尾延迟最差（17.46ms）；512 上限把 p99 降到 13.39ms、准入 91.2k，1,024 上限为 83.3k / 14.12ms。

**默认 1,024。** 它覆盖实测的 512–1,024 吞吐平台，同时仍能限制失控并发。约 1,024 个并发客户端
且愿意用开环吞吐换取约 7ms p99 时用 **512**；只有在客户端会退避重试且尾延迟目标宽松时才用
**0**。旧的 256 默认来自连接风暴 sweep，对 512+ 真实客户端过低。

4,096 个预连接客户端时客户端运行时（4 个 worker）成为瓶颈，这些尾延迟不能作为服务端容量依据：
单轮分别为无上限 108.3k/27.2ms、上限 1,024 96.9k/27.5ms、上限 512 87.9k/28.2ms、上限 256
78.7k/24.6ms。请使用上面的 256–2,048 行并在部署硬件重跑。

`/write_batch` 在 100 个并发 32 单批次（3,200 单）下低于上限：无上限 **309,180 单/s**、
p99 **10.31 ms**，上限 256 时 **303,609 单/s**、p99 **10.49 ms**。默认 1,024 下同一形状不会被拒。
上限按请求计数而非订单计数，批量较多的部署应按愿意在途的订单总量调整（1,024 x 128 单是很大的
上限）。被拒请求是快速 `429`，不是排队请求；客户端应退避重试（Rust 客户端把 429 视为可重试）。

## 单节点持续 CPU profile（2026-11-09）

上面的短套件预热后仅约 0.4 秒，瞬间 CPU 峰值很容易在监控面板或 `ps %cpu` 的生命周期平均中被
抹平；冷启动运行在 10 核主机上平均不到 3%。`--duration <seconds>` 会把短套件替换为闭环持续写入
负载，`--clients <n>` 设置客户端数（默认 64，必须配合 `--duration`）：

```text
cargo bench --bench e2e -- --duration 60 --clients 500
```

该模式先为每个客户端建立一条 keep-alive 连接，然后每个客户端一次只发一个 `/write`，直到截止时间。
输出接受/拒绝/失败数、吞吐、p50/p95/p99，以及 `getrusage` 的**进程** CPU（同进程内的节点 +
压测客户端），既有全程平均，也有每秒区间采样。负载向空盘口提交 IOC 买单，订单不会挂单或成交，
盘口保持为空；测的是 HTTP 解码、Raft propose/commit、WAL 追加、apply 和事件/响应路径，而不是
撮合扫描。WAL fsync 关闭、准入无上限、快照定时器关闭，但默认 `LogsSinceLast(100_000)` 策略仍会
大约每 10 万条做一次快照。

Apple M4（10 逻辑核：4 性能 + 6 能效）、25 GB RAM、macOS、bench profile，一次全新运行：

| 指标 | 结果 |
|---|---:|
| 客户端 | 500 条预连接 keep-alive |
| 持续时间 | 60.01 s |
| 接受 / 拒绝 / 失败 | 6,647,163 / 0 / 0 |
| 吞吐 | **110,760 writes/s** |
| p50 / p95 / p99 | 4.33 ms / 7.03 ms / 8.83 ms |
| 进程 CPU | **502.89 s = 8.38 核** |
| 占 10 逻辑核 | **83.8%** |

除第一秒外，每秒采样维持在 7.48–8.71 核；累计 CPU 稳定在 8.38 核，全程没有下降趋势。
t=1s、7s、48s、53s 的低点是调度噪声和快照/整理工作，不是吞吐崩塌；全程平均 110.8k writes/s。

另做了一次**独立进程服务端**对照（端口 24972，用 `ab -k -n 7000000 -c 500` 驱动）：**80,466
writes/s**、p50 6 ms / p99 11 ms，服务端进程本身 **3.99 核**（10 逻辑核的 39.9%）。`ab` 在另一个
进程中运行，不计入该数字，因此这是最接近“仅节点”的测量。该运行使用
`RAFT_WAL_FSYNC_MS=1000`，因为变量未设置时二进制要求 `min_voters = 4`，单节点 `/init` 需要
非默认 fsync 模式才能组成单投票者集群。上面的同进程运行还包含压测客户端，因此 8.38 核更高。

CPU 统计口径：

- 节点运行在**压测进程内部**（`127.0.0.1:24002`）。另外启动的 `matchengine-raft` 二进制不会收到
  任何请求，监控它只能看到空闲 CPU；应监控 `e2e-*` 压测进程（或另起服务端并用外部压测客户端）。
- `getrusage(RUSAGE_SELF)` 覆盖压测进程的所有线程，因此 8.38 核包含 HTTP 客户端和节点，不是
  节点独占数字；四节点 `cluster_e2e` 的 CPU 数字同样包含所有同进程节点和客户端。
- 百分比必须看分母：8.38 核是这台 10 核主机的 83.8%，但只是 64 核主机的 13%。确认监控工具报的是
  “单核百分比”还是“整机百分比”。
- `-- current` 仍选择单线程运行时，持续 CPU 受一个 worker 限制，不能与默认多线程运行时对比。

## 读路径基准：ReadIndex vs lease（2026-11-08）

`cargo bench --bench read_e2e -- --policy both` 在服务端运行时启动同样的四节点无 fsync 集群，
客户端运行在独立运行时。集群预置 2,000 个挂单；本地读为 `orderbook_depth:20`，`/events` 每页
100 条；混合场景以 2,000 writes/s 施加写入。每个场景每读者 2,000 次读，预热 100 次；下表为
两轮中位数（只读结果稳定，混合结果受实际写入节奏影响）。

| 读路径 | readers | ReadIndex reads/s | lease reads/s | 吞吐提升 | ReadIndex p50 / p99 | lease p50 / p99 |
|---|---:|---:|---:|---:|---:|---:|
| `/linearizable_read` | 1 | 8,092 | 17,559 | 2.17x | 119.7 / 243.6 µs | 54.9 / 83.9 µs |
| `/linearizable_read` | 64 | 30,232 | 51,777 | 1.71x | 317.2 µs / 3.847 ms | 91.5 µs / 1.155 ms |
| `/events` | 1 | 5,100 | 7,461 | 1.46x | 191.7 / 352.1 µs | 131.7 / 194.3 µs |
| `/events` | 64 | 32,979 | 38,856 | 1.18x | 1.768 / 4.366 ms | 1.584 / 3.552 ms |

本地 `/read` 基本不变（1 读者约 20k reads/s，64 读者约 50-59k），符合预期。混合场景方向一致但
波动更大：单读者 `/linearizable_read` 吞吐 7,469 → 17,973 reads/s（2.41x），p50 122.1 → 48.0 µs；
64 读者 p50 338.6 → 91.1 µs（3.72x），吞吐提升 1.55-2.28x。`/events` 混合场景分别提升 1.52x
（1 读者）和 1.17x（64 读者）。

两轮 lease 命中率均为 **100%**：1 读者每路径 2,000/2,000，64 读者 128,000/128,000，无回退。
四个节点在同一主机，lease 一直新鲜，回退分支未被触发；计数器已实现并有单元测试，真实跨主机
时钟漂移部署应观察 `/read-policy/status` 的 fallback 计数。收益小于上游 90.4x/3.9x 的本地
lease 结果，因为原始 alpha.37 `ReadPolicy::LeaseRead` 基线仍经过 RaftCore；稳定版 0.10.0 已提供
`enable_local_lease_read`/`get_local_read_linearizer`，下方 `local_lease` 实验测得线性一致读吞吐
提升 11-36%，64 读者 p50/p99 降低约 40%。local-lease 现在是默认；设置 `--read-policy read_index`
可强制新的 quorum 往返。

## 上游 OpenRaft minimal 基准对比（2026-11-08）

上游 `openraft/benchmarks/minimal` 用单进程三节点、内存日志/空状态机、函数调用网络和空请求
隔离 OpenRaft：1 客户端 33k put/s，4,096 客户端 3.5M put/s，batch 4 5.6M put/s；lease read
单读者 90.4x、64 读者 3.9x。我们的 4 节点无 fsync 集群为 5,039 串行 / 114,484（512 预连接
在途）/ 99,330（1,024 在途）writes/s。Raft 不是当前瓶颈，HTTP/JSON、WAL、apply 和基准运行时竞争占主导。

执行结果与后续项（详见英文 [PERFORMANCE.md](../PERFORMANCE.md)）：

- 读取路径：`/linearizable_read`、`/events` 和 gRPC `StreamEvents` 默认使用
  `local_lease`（OpenRaft 0.10 的调用侧 lease 缓存，回退到核心 lease 与 `ReadIndex`）；实测
  线性一致读吞吐提升 11-36%，64 读者 p50/p99 降低约 40%。核心 `lease` 路径保留用于对比；
  时钟漂移无界时用 `--read-policy read_index` 强制新的 quorum 往返。
- 写入/批处理：预连接 sweep 在 512 在途达到 114,484 writes/s、1,024 在途 99,330 writes/s；
  旧的 256 在途峰值和 1,024/4,096 下降是 TCP 建连造成的假象。默认准入上限提高到 1,024，
  512 为更紧尾延迟选项。`max_payload_entries=1024`、`purge_batch_size=1024`、
  `api_batch_linger_ms=1`、`RAFT_CORE_WORKERS=2` 和薄 LTO 均无稳定收益；保留
  300/1/0/shared 和默认构建 profile。
- 观测/存储：启用 `runtime-stats`、暴露 data/server metrics、加入 flamegraph/tokio-console；
  异步 WAL 原型已完成（存储 6.6x，但 Raft 请求路径无稳定收益，默认关闭）。
  薄 LTO + `codegen-units=1` A/B 无稳定收益，保留默认 profile。

## 当前限制与已知差距

- TLS/mTLS 与 API 认证由前置网关负责；本进程是内部服务。
- 快照安装不再在内存中缓冲整个接收体：chunk 写入快照目录下的 `snapshot-staging-*`，受 256 MiB 的 `MAX_SNAPSHOT_BYTES` 限制，并在安装前校验长度/CRC。postcard 解码仍需要一块连续体和内存中的状态机。
- 一个进程/集群只交易一个标的；多标的需要横向部署多个实例。

## 数据格式`Order` 的价格/数量、`last_trade_price`、撮合事件、深度/BBO/spread、JSONL 行情和 wire v7 均使用精确的 18 位定点整数。快照 **v11** 和 wire **v7** 是相对旧版本的破坏性变更，升级时请重建数据目录。每个进程/集群只支持一个标的，`SymbolConfig` 已复制并在交易开始后锁定。18 位 BTC 分析、微基准和迁移记录见
[`docs/DECIMAL.md`](../DECIMAL.md)。

已知差距与路线图统一记录在 [`TODO.md`](../../TODO.md)。
