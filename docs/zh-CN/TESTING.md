# 测试

> 下方的引擎命令在 `match_engine/` 下执行，或在仓库根目录使用
> `--manifest-path match_engine/Cargo.toml`。独立项目使用各自的 manifest
> （`order_system/`、`market_data_system/`、`k8s_control_plane/`）。

## 测试套件

`cargo test` 会构建一个集成测试目标（`tests/cluster`）以及库内单元测试。

| 测试 | 验证内容 |
|---|---|
| `src/order_book/property_tests.rs` | 针对参考模型的随机差分测试，并混合覆盖 GTC/IOC/FOK/GTD/Day、市价、Post-Only、冰山和止损单，以及正费率、零费率和返佣费率下的全部扣费资产策略：可见订单簿、成交、优先级、无交叉盘、数量守恒、序列号/最后成交价状态和确定性重放 |
| `src/order_book/conformance_tests.rs` | 市价 FOK、无流动性市价单、冰山隐藏量与撤单/过期、挂起止损的 GTD/Day 过期，以及市价/IOC/止损子单成交的费用报告 |
| `tests/cluster/test_cluster.rs` | 3 节点 gRPC 集群：初始化、学习者、成员变更、读写、线性一致性读、领导者转发、缩容；测试持有并在成功或 panic 时关闭所有节点 |
| `tests/cluster/test_snapshot.rs` | 快照生成、日志 purge、学习者通过 gRPC 快照流安装已 purge 的状态，以及关闭日志计数策略时的周期快照定时器 |
| `tests/cluster/test_storage.rs` | WAL 帧格式、撕裂尾部截断、分段轮转、按字节切分的追加与批次内轮转及失败回滚、暂存快照校验/清理、2 万条跨段日志重开、跨段 truncate/purge、vote/committed 持久化、快照构建/安装/重开、损坏文件拒绝 |
| `tests/cluster/test_restart.rs` | 完整节点重启后通过日志重放恢复，以及通过快照 + 更新的 WAL 尾部恢复订单簿、序列号、事件窗口和幂等表；另含 2000 单大日志重放和多分块（约 120 KB）快照启动 |
| `tests/cluster/test_match_results.rs` | 以 `--match-event-log` 启动的节点按日志顺序记录 rest/fill/cancel 事件，同时 `/write` 响应保持不变；第二个节点验证止损触发、GTD 过期和新增的 `/read` 键 |
| `tests/cluster/test_market_data.rs` | 以 `--market-data-log` 启动的节点发布重置快照、每个 taker 一条成交消息、BBO、批后深度总量和一根已收盘 K 线；断言同时检查 `market_seq` 锚点与 `/read marketdata_status` 计数器 |
| `market_data_system` | 流名称解析与载荷、WebSocket 快照/合并/组合流/控制错误、单连接承载多个 symbol 并用实时 `UNSUBSCRIBE`/`SUBSCRIBE` 切换，以及嵌入式 Aeron 引擎→服务→WebSocket 测试（`aeron` feature） |
| `tests/cluster/test_events.rs` | `/write` 返回事件、`/events` 游标分页、`client_order_id` 重试不重复下单、`--max-events` 淘汰与 `/events/status` 计数、长轮询在并发写入时唤醒或在超时后返回空页、gRPC `StreamEvents` 推送成交与空闲心跳、bridge sidecar 发布事件并记录游标 |
| `tests/cluster/test_membership.rs` | 杀掉当前领导者：存活的投票节点接管已提交订单簿并接受新写入；写入后加入的学习者通过普通日志复制追赶、晋升成员并从自己的节点写入。被中断的成员变更收敛到两种合法最终投票集合之一，学习者重试幂等，follower 上的变更不会在本地应用 |
| `tests/cluster/test_min_voters.rs` | 在线的四投票无 fsync 集群在写入持续提交时拒绝缩到三个投票者，并且仍可写即使只有 3 个存活 Pod（下限约束的是已配置投票者） |
| `tests/cluster/test_leadership.rs` | 通过控制台操作和 `Raft::trigger()` 在持续写批次负载下转移领导权；序列号唯一、每次提交一个事件、带 key 重试返回原响应、最终状态一致 |
| `tests/cluster/test_read_policy.rs` | debug 时钟偏移使 `local_lease` 走真正的 `ReadIndex` 回退，并校验计数器以及能读到最新提交 |
| `tests/cluster/test_concurrent.rs` | 四个任务在领导者被杀期间执行 800 个带 key 的写入：序列号连续唯一、无重复、事件磁带一致、超时 key 重试返回原序列号 |
| `tests/cluster/test_failure.rs` | 在提交标记处注入 fsync 失败会产生无虚假确认、节点 fail-stop，并让 `/ready` 保持 503 直到重启后恢复覆盖持久尾部 |
| `tests/cluster/test_snapshot.rs` | follower 的事件游标在快照安装前后要么从边界继续，要么报告显式淘汰缺口；被取消的快照流不留下已提交或暂存快照，重试可安装有效快照 |
| `tests/cluster/test_quorum.rs` | 五个投票者先失去两个再失去 quorum 并精确恢复；四个无 fsync 节点在停在不同尾部后收敛到同一历史且没有丢失确认 |
| `tests/cluster/test_determinism.rs` | 同一订单流跨故障切换和快照/截断产生完全相同的事件磁带、订单簿和最后成交价；跨转移的 Day 收盘让相同订单各处只过期一次 |
| `tests/cluster/test_transport.rs` | 在某个 follower 的 append 流上注入 tonic `Unavailable`/`DeadlineExceeded`/`Unknown`，映射为 Raft 错误且不 panic；quorum 存活，清除故障后目标节点追平 |
| `tests/cluster/test_client.rs` | 领导者发现耗尽时返回类型化错误而不是挂起；follower 的自动转发线性一致读能观察领导者的提交且不改变状态 |
| `tests/cluster/test_membership.rs` | 两个还没追赶完成的学习者同时加入时都安装快照，然后一次晋升一个到五个投票者，不产生 joint config |
| `tests/cluster/test_async_wal.rs` | 延迟 fsync worker 在重开时丢弃未刷新的 pending 尾部；`truncate_after`/`purge` 在结构变更前刷新 pending append（`--features async-wal`） |
| `tests/cluster/test_late_join.rs` | 带过期快照/WAL 的节点被移出集群、错过 40 次写入（期间领导者生成快照并 purge），再以学习者身份重新加入并从活动集群追赶；第二种情形保持其在成员内，证明持有滞后持久化 WAL 的重启投票者能补齐差距并仍作为 quorum 成员提交 |
| `tests/cluster/test_quorum.rs` | 三个投票者减到一个后失去 quorum：写入和批次被拒绝、applied index 与序列号冻结，随后重启一个投票者恢复 quorum，订单簿和事件磁带无分歧 |
| `tests/cluster/test_partition.rs` | 停止后重启的旧领导者携带过期日志，不能强迫更高 term 或赶走健康多数派；重新加入后四个投票者收敛到一份已提交历史 |
| `tests/cluster/test_log_reversion.rs` | 端到端 `allow_next_revert` 观察器：follower 停止期间 WAL 尾部被截断，领导者检测到回退尾部并授予一次 reset，OpenRaft 修复它且不会对健康 peer 产生虚假 reset |
| `tests/cluster/test_exactness.rs` | 18 位小数的价格/数量经 `/write`、`/read`、`/events`、JSONL 行情 feed、快照 v11 和重启后仍然精确，全程不经过 `f64` |
| `tests/cluster/test_symbols.rs` | HTTP 入口在进入 Raft 前以 `400` 拒绝错误标的的 `Place`/`Cancel`/`Amend` 和整个批次，并校验序列号/订单簿未变化；同一 entry 中先 `ConfigureSymbol` 再下单的批次仍可工作。另覆盖精度拒绝、配置锁定和快照重启，以及 `provision_symbol`/`wait_for_pretrade_ready` 与 `/pretrade/status` |
| `tests/cluster/test_health.rs` | `/health` 报告 gRPC 监听器、领导者和 WAL/状态机状态；`/ready` 在初始化前返回 `503`，选出领导者后返回 `200`；`/pretrade/status` 报告符号化就绪原因 |
| `tests/cluster/test_fee_assets.rs` | QQQ/USD ETF/法币与 BTC/USDT 加密/稳定币元数据、tick/lot 校验、quote 数量限价单归一化，以及 quote 资产和 received 资产扣费 |
| `tests/cluster/test_request_limits.rs` | 超大 JSON 请求体、畸形输入、非法/超长 `client_order_id`、超长 read key 和越界事件分页在进入 Raft 改变订单簿前以 `400`/`413` 拒绝 |
| `tests/cluster/test_fees.rs` | 吃单/挂单费率产生精确的成交费用，经 `/write`、`/events`、文件 sink 和行情 feed 输出，并在快照重启后保留 |
| `tests/cluster/test_console.rs` | 三节点集群：内置控制台资源、节点/集群 API、危险操作拒绝，以及通过 `/console/api/actions/transfer-leader` 切换领导者 |
| `tests/cluster/test_batch_write.rs` | 多个请求在单个 Raft entry 中应用，逐项序列号、连续事件序号，以及空/嵌套/超大/重复 id 批次校验 |
| `tests/cluster/test_feature_matrix.rs` | 通过 `/write` 发送每种已宣传的订单类型并断言返回的事件类型；覆盖挂单 → 改单 → 部分成交 → 撤单以及到期/止损生命周期，证明正常操作使用显式事件而非拒绝；同时校验畸形请求体和未知 read key |
| `tests/cluster/test_client.rs` | 类型化的无领导者/HTTP 边缘错误、连接被丢弃后的重试/退避，以及领导者故障切换后向新领导者的转发 |
| `tests/cluster/test_failure.rs` | Raft 核心停止、注入的 WAL `ENOSPC`/`EIO`、写流期间 SIGKILL 和学习者快照安装期间 SIGKILL 时 fail-stop；两个 SIGKILL 用例启动真实二进制 |
| `match_engine/tests/replay/*/run.sh` | Shell 驱动的回放矩阵，覆盖 GTC、IOC、FOK、GTD、Day、市价、Post-Only、冰山单、止损市价单、止损限价单、改单、撤单、撮合/吃单扣费、quote 扣费和费用溢出场景；每个用例对比生成的事件序列与已检入的 `expected-events.jsonl` |
| `match_engine/fuzz/` | `cargo-fuzz` 目标：`OrderBook::execute_order`、WAL 字节解码、快照字节/内容解码和行情 wire 解码；每夜的定时工作流构建四个目标并做一次冒烟运行 |

回放用例不属于 `cargo test`；用 `./match_engine/tests/replay/run-all.sh` 运行全部，或用
`./match_engine/tests/replay/<case>/run.sh` 运行单个用例。它们使用 HTTP 端口 `24211-24226`（gRPC
`25211-25226`），每个用例一个端口，并把生成的撮合事件 JSONL 与仓库中的参考文件对比。
用例矩阵和重新生成步骤见 `match_engine/tests/replay/README.md`。

模糊测试目标是独立的 nightly crate，见 `match_engine/fuzz/README.md` 和 `.github/workflows/fuzz.yml`。

所有集成测试都使用唯一的临时数据目录和唯一的已检入基础端口。集群测试使用
`21001-21003`（gRPC `+1000`），快照 `21101-21103`，重启 `21201-21207`，
撮合结果/行情数据/事件 `21301-21307`，成员测试 `21401-21403` 和 `21501-21502`，
晚加入 `21601-21603`，精度往返 `21701`，标的 `21801-21803`，其余套件
`21901-21937`。端口集中在 `tests/cluster/common.rs`；设置
`MATCHENGINE_TEST_PORT_OFFSET=N` 会把每个 HTTP 端口和派生 gRPC 端口都偏移 `N`，让第二个
`cargo test` 进程可以并发运行。重跑前请先停止残留进程
（`pkill -f matchengine-raft`）。

`test_cluster.rs` 和其他所有集成套件使用同一 helper，因此该偏移一致地作用于进程内节点、
启动的二进制、代理和成员地址。

## 回放订单

`replay_orders` 会启动一个启用 `--match-event-log` 的进程内节点，按 `/write_batch` 批次回放
订单 JSONL，然后把生成的撮合事件与参考文件对比：

```shell
cargo run --release --example replay_orders --   --orders orders.jsonl   --expected expected-events.jsonl
```

订单文件每行是一个 `MatchEngineRequest` 或裸 `Order`（自动包装为 `Place`）；空行和 `#` 注释会被
忽略。`Batch` 行作为一个 entry 提交，普通请求按 `--batch-size`（默认 128）分组。默认比较会忽略
`node_id` 和 `event_id.log_index`；需要精确事件 id 时使用 `--strict-log-index`。`--actual` 可保留
生成的 JSONL，`--keep` 保留临时节点数据，其余选项见 `--help`。

`replay_orders_events` 是读取 API 的伴生工具：它不启用节点本地事件 sink，回放同样的输入，然后
分页读取复制的 `POST /events` 日志并比较。它验证 feed 消费者实际读到的内容，包括保留策略和
事件 id：

```shell
cargo run --release --example replay_orders_events -- \
  --orders orders.jsonl \
  --expected expected-events.jsonl \
  --events-limit 100
```

通过 API 源运行全部回放矩阵：`./match_engine/tests/replay/run-all.sh events`。

已检入用例位于 `match_engine/tests/replay/`：每种订单类型或生命周期操作一个目录，包含
`orders.jsonl`、`expected-events.jsonl`、`run.sh` 和场景 README。矩阵覆盖 GTC、IOC、FOK、
GTD、Day、市价、Post-Only、冰山单、止损市价单、止损限价单、改单、撤单、撮合/吃单扣费、
quote 资产扣费和费用溢出。用 `./match_engine/tests/replay/run-all.sh` 运行全部，或用
`./match_engine/tests/replay/<case>/run.sh` 运行单个用例。

## 共识边界用例路线图

上表是现有测试的清单。剩余多节点 Raft 场景——quorum 丧失、分区/恢复、自动日志回退恢复、
被中断的成员变更、过期 lease 回退、快照取消以及跨节点事件确定性——的设计在
[`docs/RAFT_EDGE_CASE_TEST_MATRIX.md`](../RAFT_EDGE_CASE_TEST_MATRIX.md)。其中包含优先级、
故障注入 hook、不变量和建议端口范围。它所基于的晚加入用例在
`tests/cluster/test_late_join.rs`。
