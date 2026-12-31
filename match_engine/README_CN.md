# ⚡ match_engine

**共享基础**：同时服务 [现货](../README_CN.md#现货服务)、[永续](../README_CN.md#永续服务) 和
[期权](../README_CN.md#期权服务)。它是三套服务共用的 Raft 复制、确定性撮合核心，负责复制
订单簿、WAL/快照、gRPC Raft 传输、事件日志和行情 feed。引擎刻意不持有余额：[现货账本](../ledger/README.md) 与
[永续账本](../perp_ledger/README.md) 分别负责余额、冻结或保证金与结算。

| 服务 | 引擎职责 |
|---|---|
| ♾️ **永续** | 执行永续限价/市价/reduce-only 订单；成交进入永续 ingestor 和仓位/保证金核心 |
| 💱 **现货** | 执行现货订单；成交进入现货 ingestor 和冻结/手续费结算 |
| 📈 **期权** | 每个合约一个引擎进程/Raft group；成交进入期权 ingestor 和仓位/保证金核心 |

三套服务总览、演示、Kubernetes 控制平面、安全边界和性能总表见 [根 README](../README_CN.md)。

**期权（Options）V1 已实现。** 每个合约保持一个不变的单 symbol engine 进程/Raft group，由
contract-family supervisor 管理。实盘 QQQ 链复用现有 supervisor 模式，将 82 个合约打包进一个
**3-pod 合约族 shard**（每个 pod 每个合约一个引擎进程；每个合约 group 在每个 pod 一个 voter），
引擎本身不需要期权字段或多合约订单簿；热/单合约仍可用 dedicated shard。更密集的 multi-book
engine group 是延后的备选方案。设计见
[期权设计](../docs/options/OPTIONS_SYSTEM_DESIGN.md) §2.2、
[分组说明](../docs/options/OPTIONS_ENGINE_GROUPING.md) 与
[期权调研](../docs/options/OPTIONS_SYSTEM_SURVEY.md)。

## 🏗️ 架构

<p align="center">
  <a href="../docs/matchengine-raft-architecture.html"><img src="../docs/matchengine-raft-architecture.png" alt="matchengine-raft 总体架构" width="1000"></a>
</p>

总体架构：订单入口只写 ledger，**Outbox dispatcher** 是唯一的引擎写入者；**Symbol engine** 是右侧的
Raft group，每个 symbol 一个进程。可交互、带源码引用的
[架构图](../docs/matchengine-raft-architecture.html) 还展示了 ledger、订单系统和行情数据平面。

## 🚀 构建与运行

需要 Rust 1.95+（edition 2024）。构建脚本自带 `protoc`，无需系统安装。

```shell
cargo build --release
cargo run --release --bin matchengine-raft -- --id 1 --http-addr 127.0.0.1:21001
```

HTTP API 监听 `--http-addr`；Raft 节点间 RPC 与可信服务 `MatchEngineApi` 使用 gRPC，端口为
HTTP 端口 + 1000。下单 BFF/clearing worker 使用 gRPC；设置 `MATCHENGINE_HTTP_WRITES=0` 可拒绝
JSON `/write` 的订单变更（`ConfigureSymbol` 仍供 operator 使用）。没有
`--transport` 开关。二进制处理 SIGTERM/SIGINT，并通过 `MatchEngineNode::run_until` 优雅退出；
在容器中作为 PID 1 时这一点很重要。

单节点必须用空 JSON 数组初始化：

```shell
curl -s -X POST http://127.0.0.1:21001/init -H 'content-type: application/json' -d '[]'
```

启动四节点本地集群并保留以便检查：

```shell
../scripts/open-cluster.sh
../scripts/test-cluster.sh status
../scripts/test-cluster.sh stop
```

手动启动、成员变更、故障演练和恢复见 [`docs/zh-CN/RUNBOOK.md`](../docs/zh-CN/RUNBOOK.md)。
OrbStack Linux 实验环境见 [`docs/ORBSTACK_LAB.md`](../docs/ORBSTACK_LAB.md)。

## ⚙️ 引擎配置

| 设置 | 作用 |
|---|---|
| `--id`、`--http-addr` | Raft 节点 ID 和 HTTP 监听地址；gRPC 为 HTTP 端口 + 1000 |
| `--data-dir`、`--instance-prefix` | 持久化根目录和节点目录前缀（默认 `/tmp/matchengine-raft`、`matchengine`） |
| `--id-offset` | 同时加到 Raft 节点 ID 和数据目录后缀；迁移 shadow 使用不重叠范围 |
| `--read-policy local_lease\|lease\|read_index` | leader 一致读路径；默认 `local_lease`，`read_index` 强制新 quorum 往返 |
| `--max-inflight-writes N` | 每节点 `/write` 和 `/write_batch` 准入上限（默认 1024，`0` 关闭） |
| `--max-inflight-write-orders N` | 每节点在途订单单位预算；每个批量请求按订单数计费（默认 8192，`0` 关闭订单上限） |
| `--max-wal-append-bytes N` | 把一次 apply 批次切成字节有界 WAL 写入（默认 8 MiB，`0` 关闭） |
| `--snapshot-interval-ms N` | 快照定时器；`0` 只关闭定时器，不关闭日志条数策略 |
| `--max-snapshot-bytes N` | 编码后快照的最大字节数，由构建器、gRPC 发送方和接收方共同执行；所有投票者须使用相同值（默认 256 MiB） |
| `--match-event-log FILE` | 节点本地 JSONL 调试 sink，不复制 |
| `--market-data-log FILE` | 确定性行情 JSONL sink |
| `--async-wal` | 异步 WAL：页缓存写入 + 后台 fsync，并通过 `broadcast_submitted_on_append` 与复制重叠；需要 `--features async-wal` 和 `RAFT_WAL_FSYNC_MS=0` |

关键环境变量：

- `RAFT_WAL_FSYNC_MS` — 未设置 = 不 fsync（默认；要求至少 4 个投票成员），`0` = 每次追加，
  `N > 0` = 每 N ms 周期。
- `RAFT_CORE_WORKERS` — 正数时 OpenRaft 运行在独立 `raft-worker` runtime（quickstart 分片模板
  设置 `raft.coreWorkers: 2` 以压低尾延迟）。
- `MATCHENGINE_READ_POLICY`、`MATCHENGINE_MAX_INFLIGHT_WRITES`、`MATCHENGINE_MAX_INFLIGHT_WRITE_ORDERS` — 对应 flag 的默认值。
- `MATCHENGINE_MAX_SNAPSHOT_BYTES` — `--max-snapshot-bytes` 的默认值（256 MiB）。
- `MATCHENGINE_ASYNC_WAL` — 启用异步 WAL（`--async-wal`）。
- `MATCHENGINE_HTTP_WRITES=0` — 拒绝 JSON `/write`/`/write_batch` 的订单变更，保留
  `ConfigureSymbol`；gRPC `MatchEngineApi.Write` 仍是内部下单路径。

Cargo features：`async-wal`、`market-data-aeron`（Aeron 出口）和 `profiling`（OpenRaft 运行时直方图）。

## 🧱 引擎内部

1. **Raft 存储** ([`src/store/`](./src/store))
   - `log/*.wal` 分段校验 WAL，支持撕裂尾部恢复。
   - `log/state` 原子重写 vote/purge 状态。
   - 内存状态机由原子 `snapshot/current.snap` 持久化；快照构建、gRPC 发送和安装都在所有投票者上
     执行 `--max-snapshot-bytes` 上限。

2. **网络层** ([`src/network/`](./src/network))
   - gRPC Raft RPC：append、vote、pre-vote、快照安装和 stream append。
   - 每个对端独立的复制、心跳和快照通道。
   - 可信服务 gRPC `MatchEngineApi`（`Write`、`Read`、`Events`、`EventsStatus`、`NodeStatus`）。
   - 应用/管理 HTTP API、内置控制台、健康与就绪探针。

3. **撮合引擎** ([`src/order_book/`](./src/order_book))
   - 价格-时间优先订单簿，支持 GTC/IOC/FOK/GTD/Day、市价、市价转限价、Post-Only、冰山单、
     止损市价/限价、移动止损、Peg 和 STP。
   - 确定性 `apply`；撮合路径不读墙上时钟。
   - `OrderBook::execute_order` 是完整生命周期；`place_order` 只返回成交。
   - 增量活单 sequence 索引让 client-id submission 清理保持有界；移动止损与 Peg 维护只更新
     受影响的引用；`apply_path --submission` 对 30 万活单幂等订单的分配增长设门槛。

4. **行情出口** ([`src/market_data/`](./src/market_data))
   - `apply` 把撮合事件和深度日志交给有界 `try_send` tap。
   - leader-gated tokio 任务维护影子订单簿、BBO/OHLC 和 wire v7 编码。
   - JSONL 调试 sink 和 feature 门控的 Aeron publisher（2001–2007 流）。

## 🧪 测试与文档

```shell
cargo test --locked
cargo test --features async-wal --test cluster async_wal --locked
cargo test --features market-data-aeron --lib market_data::aeron --locked
cargo bench --bench apply_path -- --submission --check
```

- [API 参考](../docs/zh-CN/API.md)
- [存储、WAL 与恢复](../docs/zh-CN/STORAGE.md)
- [撮合与改单](../docs/MATCHING.md)
- [事件交付](../docs/MATCH_RESULTS.md)
- [行情计划](../docs/MARKET_DATA_PLAN.md)
- [测试](../docs/zh-CN/TESTING.md)
- [性能方法与基线](../docs/PERFORMANCE.md)
- [项目结构](../docs/zh-CN/PROJECT_STRUCTURE.md)
- [路线图](../TODO.md)

引擎 crate 是自包含的；独立演示和控制平面位于上一级，各自有 manifest 和 README。

## 📄 License

MIT，见 [`LICENSE`](./LICENSE)。项目最初 fork 自
[example-raft-kv](https://github.com/datafuselabs/openraft/tree/main/example-raft-kv)
（[OpenRaft](https://github.com/datafuselabs/openraft) 项目），原始声明继续适用于派生代码。
