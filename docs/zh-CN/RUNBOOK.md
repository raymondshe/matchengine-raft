# 运行手册

> 下方的引擎命令在 `match_engine/` 下执行，或在仓库根目录使用
> `--manifest-path match_engine/Cargo.toml`。编排脚本在仓库根目录运行；独立项目使用各自的 manifest。

如果只需要一个笔记本大小的单节点演示，且不需要 Kubernetes、Docker、NATS 或 TDengine，请从下面的
裸机章节开始。它使用单 voter 账本和引擎各跑一个现货 symbol 和一个永续 symbol，包含现货/永续
模拟器和实测资源占用；后面的 OrbStack recipe 才是完整复制/控制平面路径。

## 裸机单节点演示（无需 OrbStack）

`scripts/demo-local-mvp.sh` 在一台主机上以最小可用拓扑运行真实的现货和永续服务：每个产品一个
引擎进程和一个账本进程，各一个 symbol，没有 Raft peer，也没有 Kubernetes。它用于 UI 演练、API
实验和快速功能检查；**不是**生产或 HA 配置。

**启动内容**

| 组件 | 默认地址 | 说明 |
|---|---|---|
| 现货账本 | `127.0.0.1:27800`（Raft `27801`） | 单 voter，`--wal-sync false` |
| 永续账本 | `127.0.0.1:27900`（Raft `27901`） | 单 voter，`--wal-sync false` |
| 现货引擎 | `127.0.0.1:24901`（gRPC `25901`） | BTC/USDT 现货，symbol 1 |
| 永续引擎 | `127.0.0.1:24902`（gRPC `25902`） | BTC/USDT 永续，symbol 2 |
| 永续 mark | `127.0.0.1:27950` | 确定性 mock，固定 60000 |
| 订单 BFF | `127.0.0.1:24900` | REST/WS API（`/api/v1/*`） |
| 行情数据 | `127.0.0.1:24980` | 可选；两个 symbol |
| 终端 | `127.0.0.1:24990` | 可选 Vite 开发服务器 |

脚本还会启动现货 dispatcher/ingestor、永续 dispatcher/ingestor、collateral bridge 和 mark 触发
worker。永续 funding 与 liquidator worker 默认关闭（`--risk-workers` 启用）。现货账本 target
**11** 承载现货 target；永续 target **1**、instrument **1** 和 symbol **2** 承载永续 target。
用户 **1** 和 **2** 在现货账本上各种子 **10 BTC** 和 **1,000,000 USDT**。

**前置条件**

- Rust 1.95+，且 `cargo` 在 `PATH` 中。
- `curl`、`python3` 和 POSIX shell。
- 只有使用 `--terminal` 时才需要 Node/npm（先在 `trading_terminal/` 中运行一次 `npm install`）。
- 不需要 Docker、OrbStack、Kubernetes、NATS 或 TDengine。
- 端口 24900-24990、25901-25902 和 27800-27950 必须空闲；脚本遇到被占用端口会拒绝启动。

**快速开始**

```sh
./scripts/demo-local-mvp.sh
```

BFF API 监听于 `http://127.0.0.1:24900`（`/api/v1/*`）。使用
`./scripts/demo-local-mvp.sh --terminal` 启动浏览器界面并打开 <http://127.0.0.1:24990/>。
脚本就绪时会打印确切的 URL 和日志路径。

**冒烟模式**

```sh
./scripts/demo-local-mvp.sh --smoke
```

该模式启动整套栈，运行 [`scripts/local-stack-smoke.py`](../../scripts/local-stack-smoke.py)，打印
每一步结果，成功时退出码为 0。覆盖：

1. 现货限价买卖成交、引擎分发和两边账本余额；
2. 永续 collateral bridge 存入；
3. 永续限价和市价成交形成多/空持仓；
4. 一个 funding epoch 结算；
5. reduce-only 平仓回到空仓；
6. collateral 提现回现货。

`--smoke` 会跳过行情数据和终端，除非同时加 `--market-data` 或 `--terminal`。冒烟测试读取当前
余额而不是假定全新种子，因此也可以在停止后的栈上配合 `--keep-data` 运行。

同一个检查脚本也可以针对已经在运行的栈执行：

```sh
python3 scripts/local-stack-smoke.py \
  --bff http://127.0.0.1:24900 \
  --perp-cli ./perp_ledger/target/debug/perp-cli \
  --perp-ledger 127.0.0.1:27900
```

**最低资源模式**

```sh
./scripts/demo-local-mvp.sh --no-market-data
```

这会运行两个引擎、两个单 voter 账本、四个 worker、bridge、mark 服务和 BFF——不启动行情服务和
UI 进程。`/api/v1/*` 下的 BFF REST API 和下单仍可使用；只有 WebSocket 订单簿/图表和 React 终端
需要行情数据。`--terminal` 默认关闭。实测 RSS 见[笔记本上的资源占用](#笔记本上的资源占用)。

**Release 二进制**

```sh
./scripts/demo-local-mvp.sh --release
```

Release 构建编译时间更长，但运行时 CPU 和内存占用更低。默认使用 debug 构建，因为开发期间
重建更快。

**交易终端**

```sh
./scripts/demo-local-mvp.sh --terminal
# open http://127.0.0.1:24990/
```

脚本会等待 BFF 和行情数据报告 `/ready`，然后用指向本栈的 `TERMINAL_MD_UPSTREAM` 和
`TERMINAL_DESK_UPSTREAM` 启动 Vite。要求 Node.js 18+（在 `PATH` 中，或位于 Homebrew、volta、
asdf、nvm 的常见路径），并且不会自动运行 `npm install`；依赖必须已经存在。缺少 Node 或 Vite
依赖时，脚本会在栈启动前失败并给出修复路径；如果 Vite 之后退出，脚本会打印 `logs/terminal.log`
尾部。终端的 `/md/info` 会列出 `btcusdt` 和 `btcusdt-perp`，永续市场带有实时 mock mark。这个
裸机栈没有 TDengine，因此 `/md/klines` 返回 404；终端把图表标记为 `history 404` 并改用实时
成交生成 K 线，这是预期行为。

### 现货、永续与期权模拟器

三个实验客户端可以让订单簿和成交带持续动起来，无需手动下单。它们走与 UI 相同的
BFF → ledger → dispatcher → engine → ingestor 路径。现货和永续示例针对裸机栈运行
（`./scripts/demo-local-mvp.sh --terminal`）；期权示例针对 OrbStack QQQ cell 运行。先启动目标
栈（若尚未运行），然后在不同终端中运行模拟器。这里的仓库内 Python 模拟器是裸机实验客户端，
通过 `--maker-user`/`--taker-user` 显式指定账户。quickstart 的外部 `liquidity-rs` 机器人改用专用
账户：`9001` 用于现货/永续/交割做市，`9002` 用于成交流水模拟器，`9003` 用于期权做市；成交流水
模拟器的陈旧订单清理只撤销 `trade-sim-` 客户端订单。手动交易者保留 **1–4** 号账户，终端默认使用
干净的 demo 用户 **1**；用户 **2** 配置了更高余额用于深度手动/期权测试（100,000,000 USD 和
USDT、10,000,000 GBP、1,000 BTC、10,000 ETH）。quickstart 种子会同时给用户 `0–9` 和机器人账户
`9001–9003` 入金。

现货（固定参考价；现货没有 mark feed）：

```sh
python3 scripts/spot-sim.py \
  --bff http://127.0.0.1:24900 \
  --target btcusdt --price 60000 \
  --maker-user 1 --taker-user 2 \
  --levels 6 --spread 10 --step 10 --size 0.001 --trade-every 3
```

永续（阶梯跟随实时 mock mark；taker 开仓、加仓并减仓）：

```sh
python3 scripts/perp-sim.py \
  --bff http://127.0.0.1:24900 \
  --mark-url http://127.0.0.1:24980/ready \
  --symbol btcusdt-perp --target btcusdt-perp --spot-target btcusdt \
  --levels 6 --spread 10 --step 10 --size 0.001 \
  --max-position 0.006 --trade-every 3
```

打开 <http://127.0.0.1:24990/> 并选择 **BTC/USDT Spot** 或 **BTC/USDT Perp**。现货脚本交替
市价买卖，因为现货不能做空；永续脚本循环多/空持仓，并在 `--min-collateral` 不足时从现货存入
collateral。两者启动时都会撤销 maker 用户在目标上的现有订单，因此重启会重置阶梯。可用
`--dry-run --once` 预览，或用 `--once` 只执行一笔交易。Ctrl-C 只停止模拟器，交易所继续运行。

期权（实时 OrbStack QQQ cell；阶梯跟随 pricer mark，taker 交替买入与 reduce-only 平仓）：

```sh
python3 scripts/options-sim.py \
  --bff http://orders.match-eu-1.example \
  --target QQQ-261225-630-C \
  --maker-user 1 --taker-user 2 \
  --levels 2 --size 1 --spread 0.20 --step 0.10 \
  --trade-every 2 --requote 3 --burst 2 --max-position 3
```

另外，最小的 `match-quickstart` 实验室提供只读的每日期权链预览；它不需要模拟器或正在运行的
引擎。它从该 cell 的 `spec.listing` 块解析后续日期/行权价/id，并报告冲突。quickstart 现在以
live 方式运行期权链（20 个静态合约，加上三个每日日期、每个围绕实时指数中心的 21 个行权价、
每日期 42 个合约；含静态链共 146 个合约/4 个到期日，位于 `maxProcessesPerPod: 64` 之下，
每个日期一个 shard），因此该预览是对 planner 的检查，而不是部署后的状态：

```sh
curl -s 'http://127.0.0.1:8099/api/v1/option-ledger-services/quick-options-ledger/plan?anchor=630.35' | jq
./scripts/options-daily-rotation.sh plan   # T/T+1/T+2 预览
./scripts/options-daily-rotation.sh live   # 增加一个日期并证明零重启
```

该端点接受 `?nowMs=`、`?anchor=` 和 `?underlying=` 用于预览，且从不写入。Materialization、
readiness/projections、zero-restart pickup 以及 settlement/retirement（D1–D3）均已落地，D4 的
live rotation 演练是 `scripts/options-daily-rotation.sh`（#56 的 D4 章节包含 40 合约/11 到期日
的验收运行）。

`--target` 接受已配置的 BFF target id（`qqq-630c`）、合约 symbol（`QQQ-261225-630-C`），
或行权价别名如 `qqq-500c`；symbol 和别名形式会通过 `/api/v1/backends` 和期权链解析。Maker
会在 mark 周围加入小幅随机抖动和有界随机游走（`--jitter`/`--drift`），taker 先把库存累积到
`--max-position` 再卖出，因此成交带会出现连续的买入和卖出。打开
<http://terminal.match-eu-1.example/?underlying=QQQ&expiry=1798156800000&view=options&contract=47&tab=chart>
并选择 **Chart & book** 查看实时阶梯和成交带。当 `--min-collateral` 或下一笔买入的权利金不足时，
期权模拟器会通过 BFF 钱包转账从用户的现货 USD 补足期权 collateral；`--fund 0` 关闭该行为。
Ctrl-C 时它会撤销自己的 maker 阶梯并把 taker 仓位拉平。可用 `--dry-run --once` 预览，或用
`--once` 跑一个完整买卖周期。

### 笔记本上的资源占用

该演示也是观察运行时资源包络的最快方式。在 Apple silicon macOS 主机上使用 debug 构建，同时
运行行情数据、终端和两个模拟器时（2026-12-07）：

| 进程组 | 进程数 | RSS |
|---|---:|---:|
| Rust 引擎、账本、BFF、行情数据和 worker | 12 | ~257 MiB |
| 现货 + 永续 Python 模拟器 | 2 | ~40 MiB |
| Vite 开发服务器 + esbuild | 2 | ~130 MiB |

RSS 按进程组内各进程求和；共享库页面会在每个进程中重复计入，因此真实物理内存更低。`top`
在模拟器每三秒交易时采样到的撮合和摄取进程各约 1–2% CPU；其余服务基本空闲。这 12 个 Rust
进程构成完整的交易所路径。此配置中没有 JVM、数据库或容器运行时；交易所是原生二进制。Vite
进程只属于开发工具：部署后的终端是 nginx 后的静态文件。

复现该快照：

```sh
# macOS
ps -axo pid=,rss=,pcpu=,command= | \
  grep -E 'matchengine-raft|matchengine-marketdata|ledger|perp-|vite.js|spot-sim|perp-sim' | \
  grep -v grep
top -l 2 -s 1 -n 20 -stats pid,command,cpu,mem

# Linux
top -b -n 2 -d 1 | tail -40
```

使用 `--release` 构建可获得更小的类生产资源占用。同样的栈（带行情数据、不带终端）在 debug
下实测约 **244 MiB** RSS，release 下约 **153 MiB**。这些数字只应视为特定主机和工作负载下的
合理性检查，不是 SLO。

**永续风险 worker**

```sh
./scripts/demo-local-mvp.sh --risk-workers
```

该选项增加 `perp-funding`（60 秒间隔，`--settle-on-start`）和 `perp-liquidator`（1 秒间隔，
每页 16 个决策）。它们是可选的，因为冒烟测试会显式驱动 funding，且演示持仓在 60000 mock
下保持健康。mark worker 始终启动。

**清算拍卖与 100k 演练**

`perp-liquidator` 提交 `StartLiquidationAuction`。当持仓跌破清算价时，账本会在清算 IOC 之前
为盈利对手方按破产价创建 reduce-only 引擎 ADL 订单，并为任何剩余部分创建保险库兜底订单。
匹配成功的拍卖按当前权益结算，不会耗尽保险池。可用以下命令检查拍卖订单和保险库：

```sh
./perp_ledger/target/debug/perp-cli --perp-addr 127.0.0.1:27900 \
  risk-orders --instrument 1 --limit 32
./perp_ledger/target/debug/perp-cli --perp-addr 127.0.0.1:27900 \
  backstop --asset USDT
./perp_ledger/target/debug/perp-cli --perp-addr 127.0.0.1:27900 \
  liquidations --instrument 1 --mark 45000
```

liquidator 会在 `--risk-order-ttl-ms`（默认 60000）后取消未成交的拍卖订单；本地栈可调整
`--risk-sweep-ms`。要运行 100k 持仓大崩盘演练并强制执行已公布 SLO：

```sh
cd perp_ledger
cargo bench --bench positions                     # 100k 持仓，默认混合方向
PERP_MASS_LONG=1 cargo bench --bench positions    # 100k 清算，无对手方
PERP_SLO_CHECK=1 cargo bench --bench positions -- --check
```

已公布的上限是决策 p99 ≤ 20 µs 且 100k 持仓排空 ≤ 2 s；可通过 `PERP_SLO_DECISION_P99_US` 和
`PERP_SLO_DRAIN_MS` 覆盖。

**端口、数据和日志**

所有监听地址都可用 `LOCAL_*` 环境变量覆盖；运行 `./scripts/demo-local-mvp.sh --help` 查看
完整列表。数据目录默认是 `/tmp/matchengine-local-mvp`，每次启动都会删除，除非传入 `--keep-data`。
日志位于 `<data-dir>/logs/`。`--data-dir DIR` 同时改变两者。

```sh
LOCAL_BFF_ADDR=127.0.0.1:25900 \
LOCAL_DATA_DIR=/tmp/matchengine-local-mvp-2 \
  ./scripts/demo-local-mvp.sh
```

`--keep-data` 会复用上次停止时的账本和引擎。它适合手动 UI 会话，但 symbol 配置、快照版本或
wire 版本改变后需要全新的数据目录。默认行为（启动时删除）可避免过期的 Raft 成员关系和
locked-symbol 错误。

**手动现货流程**

1. 使用 `--terminal` 启动，打开终端 <http://127.0.0.1:24990/>，选择 **BTC/USDT Spot**、用户 `1`，下 `Buy 0.1 BTC @ 60000`（GTC）。
2. 把用户切换到 `2`，下 `Sell 0.1 BTC @ 60000`。
3. 成交通过现货账本结算；钱包和
   `GET /api/v1/assets?target=btcusdt&user_id=1` 会显示 BTC/USDT 变化。

```sh
# 下现货买单；响应为 202，带有 intent_id 和 status_url。
curl -sS -X POST http://127.0.0.1:24900/api/v1/orders \
  -H 'Content-Type: application/json' -H 'X-Demo-Action: submit' \
  -d '{"side":"Buy","user_id":1,"target":"btcusdt","type":"Limit","tif":"GTC",
       "price":"60000","volume":"0.1","volume_unit":"base",
       "client_order_id":"manual-spot-buy"}'

# 轮询 intent 直到 open/filled。
curl -sS 'http://127.0.0.1:24900/api/v1/orders/<intent_id>?target=btcusdt'

# 用户账本余额。
./ledger/target/debug/ledger-cli --addr 127.0.0.1:27800 account --user 1 --asset USDT
```

现货 target 强制执行账本 holds。使用 base 数量下单并遵循配置的 `Received`/`Quote` 费用策略；
quote 数量的现货单和 `Base` 费用策略会被 intent 路径拒绝。脚本把 BTC/USDT 现货配置为
`fee_asset_policy: received`。

**手动永续流程**

1. 在终端中选择 **BTC/USDT Perp**，使用钱包的 collateral 面板从现货存入（例如 1000 USDT）。
   等待转账状态变为 `complete`。
2. 以用户 `1` 使用 10x 杠杆下 `Buy 0.1 BTC @ 60000`，再以用户 `2` 下
   `Sell 0.1 BTC @ 60000`。positions 页会显示多头和空头。
3. mark 头部、funding 倒计时和风险卡片来自 mock mark 服务。对反向使用 **Reduce-only** 平仓；
   持仓回到空仓。
4. 提现部分 collateral，并确认 bridge 转账完成。

```sh
# 从现货把 USDT 存入永续 collateral。
curl -sS -X POST http://127.0.0.1:24900/api/v1/wallet/transfer \
  -H 'Content-Type: application/json' -H 'X-Demo-Action: submit' \
  -d '{"user_id":1,"target":"btcusdt-perp","direction":"deposit",
       "amount":"1000","client_transfer_id":"manual-perp-deposit"}'

# 持仓和永续账户。
curl -sS 'http://127.0.0.1:24900/api/v1/perp/positions?target=btcusdt-perp&user_id=1'
./perp_ledger/target/debug/perp-cli --perp-addr 127.0.0.1:27900 positions --user 1
```

永续下单会在账本预留前读取 mark 服务。如果 mark 尚未发布，BFF 返回 `503 perp_mark_unavailable`；
等待 `GET http://127.0.0.1:27950/v1/mark/1` 报告 `healthy: true`。

**停止与清理**

在脚本所在终端按 `Ctrl-C`。trap 会停止它启动的所有子进程并释放端口。如果上一次运行被强杀，
检查配置端口上的监听者并在重启前停止该进程：

```sh
lsof -nP -iTCP:24900 -sTCP:LISTEN
```

脚本在端口被占用时会拒绝启动，因此不会静默连接到残留栈。

**该配置刻意不覆盖的内容**

- **持久性与故障切换。** 账本使用单 voter 和 `--wal-sync false`；引擎使用
  `RAFT_WAL_FSYNC_MS=0`。进程被杀可能丢失 WAL 尾部，且没有 leader 选举。崩溃、分区和
  leader 击杀演练请使用 OrbStack/Kubernetes 路径。
- **HA worker 和控制平面。** 每个产品只有一个 dispatcher/ingestor，没有 Kubernetes Lease、
  没有 HPA、没有 `PerpLedgerService`、没有 CRD，也没有 operator 滚动。
- **多 symbol 路由。** 现货和永续是各自独立的引擎和账本，各一个 symbol。第二个 symbol 需要
  另一对引擎/账本，或使用 OrbStack 部署。
- **行情基础设施。** 没有 NATS、Aeron、TDengine 或历史 K 线。可选的行情数据服务读取引擎的
  JSONL feed；永续 mark 是确定性 mock。
- **生产级认证/TLS。** 按设计所有监听器都是明文且无认证。

用该栈快速验证一个改动，然后通过 `./scripts/operator-acceptance.sh` 和 OrbStack recipe 跑相同
流程（复制路径）。

## OrbStack：从零搭建完整系统

本 recipe 在一个全新的 OrbStack Kubernetes 集群上拉起全部五个项目：四投票引擎 shard、CRD
管理器/operator、NATS + 行情分发、TDengine 历史 K 线，以及 React 交易终端。它会重建
`match-eu-1` / `match-control` 参考环境，因此只应在可重置的实验集群上执行。下面的详细章节
解释每个子系统；本节是通向可用终端的最短路径。

**前置条件。** 已启用 Kubernetes 的 OrbStack、指向 OrbStack 的 Docker CLI 和 `kubectl`、Rust
1.95+（下面的 CRD/管理器 CLI 命令）、`curl` 和 `python3`（仅可选的 K 线种子数据）。不需要镜像
仓库：OrbStack 与节点共享本机 Docker 镜像库，manifest 使用 `imagePullPolicy: IfNotPresent`。
预留数 GB 磁盘空间——触发 `DiskPressure` 后 kubelet 会清理仅存在于本机的镜像 tag，Pod 随即进入
`ImagePullBackOff`。`./scripts/publish-images.sh --save` 会把带版本的 `docker save` tar 包写入
`dist/images/`；发生镜像 GC 后可用 `./scripts/publish-images.sh --load` 恢复。若要让镜像供应
挺过节点重建，使用 `--registry <host> --push --pin` 推送到镜像仓库——`--pin` 会根据真实仓库
digest 渲染 `k8s_control_plane/overlays/production/images.patch.yaml`。

### 1. 构建本地镜像

```sh
# 引擎 + supervisor，同时打开两种行情出口 feature。
docker build --platform linux/arm64 -f match_engine/docker/k8s.Dockerfile \
  --build-arg CARGO_FEATURES="market-data-nats market-data-aeron" \
  -t matchengine-raft:k8s-nats-arm64-v2 .

# 管理 API 和 operator 共用一个镜像；已检入的 manifest 使用此 tag。
docker build -f k8s_control_plane/Dockerfile \
  -t matchengine-k8s-control-plane:local k8s_control_plane

# 带 TDengine 历史层的行情服务。
docker build --platform linux/arm64 \
  -f market_data_system/docker/k8s-history.Dockerfile \
  -t matchengine-marketdata:history-arm64-v25 .

# 纯前端终端（独立 Vite 构建，无 Rust）。
docker build --platform linux/arm64 -f trading_terminal/Dockerfile \
  -t matchengine-trading-terminal:arm64-v40 trading_terminal
```

### 2. Namespace、CRD 与期望状态

```sh
kubectl create namespace match-eu-1 --dry-run=client -o yaml | kubectl apply -f -
kubectl create namespace match-control --dry-run=client -o yaml | kubectl apply -f -
kubectl label namespace match-control matching.io/role=control-plane --overwrite

cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- crds \
  | kubectl apply -f -
kubectl apply -f k8s_control_plane/deploy/rbac.yaml

# 把内置 demo catalog 写入 CRD。若已恢复自己的 catalog 则跳过。
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- seed \
  > /tmp/match-catalog.json
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  crd-restore --input /tmp/match-catalog.json --namespace match-eu-1
```

### 3. 管理器与 operator

打包安装会通过一次 Kustomize 构建应用 CRD、RBAC、管理器 Deployment/Service/NetworkPolicy、
operator、Ingress 以及计划备份路径。实验 overlay 增加三 Pod NATS 集群、单 dnode TDengine 和
终端；生产 overlay 换入三 dnode TDengine 与 digest 固定的镜像：

```sh
kubectl kustomize --load-restrictor=LoadRestrictionsNone k8s_control_plane/overlays/lab > /tmp/lab.yaml   # inspect
./scripts/install-control-plane.sh --lab                 # apply + wire backup Secrets when env files are given
kubectl -n match-control rollout status deploy/match-manager deploy/match-operator --timeout=180s
kubectl -n match-control get lease match-engine-operator -o jsonpath='{.spec.holderIdentity}{"\n"}'
```

Kustomize 不可用时，下面是用命令式序列实现的等价回退：

```sh
kubectl -n match-control create deployment match-manager \
  --image=matchengine-k8s-control-plane:local \
  -- /usr/local/bin/k8s-control-plane serve --addr 0.0.0.0:8099
kubectl -n match-control set env deploy/match-manager RUST_LOG=info
kubectl -n match-control expose deployment match-manager --port=8099 --target-port=8099
kubectl -n match-control patch deploy match-manager --type=merge \
  -p '{"spec":{"template":{"spec":{"serviceAccountName":"match-manager","automountServiceAccountToken":true}}}}'
kubectl -n match-control set args deploy/match-manager -- \
  serve --addr 0.0.0.0:8099 --crd --crd-namespace match-eu-1 --no-seed

kubectl apply -f k8s_control_plane/deploy/operator.yaml
kubectl -n match-control rollout status deploy/match-manager deploy/match-operator --timeout=180s
kubectl -n match-control get lease match-engine-operator -o jsonpath='{.spec.holderIdentity}{"\n"}'
```

`GET /api/v1/health` 应返回 `"store":"crd"`。只有持有 Lease 的 operator 执行 reconcile；
可用 `kubectl -n match-control logs deploy/match-operator -f` 观察 shard 出现。

### 4. 渲染 shard 并引导 Raft

operator 负责 apply 渲染出的工作负载，但每个 Raft 组仍需通过 `/init` 精确引导一次。按照
[创建目录并 apply shard](#创建目录并-apply-shard)执行 `manifests`、逐进程 `/init` 和
`ConfigureSymbol`。渲染 `GET /api/v1/shards` 列出的每个 shard，并确认每个 shard 有配置的
Ready Pod 数后再继续。OrbStack 实验室使用 `spec.replicas: 3` 和
`raft.walFsync.mode: every` 以节省资源；生产 profile 默认使用四 voter 和无 fsync/周期 fsync。
引擎和账本的 voter 规模、quorum 以及手动成员变更命令见
[`VOTER_SIZING.md`](../VOTER_SIZING.md)。

### 5. Ingress 与本地 front door

OrbStack 没有云负载均衡器，Ingress 需要一个 class-less nginx controller 和 Mac 端口 80 上的
Docker front door：

```sh
kubectl apply -f k8s_control_plane/deploy/ingress-nginx.yaml
kubectl -n ingress-nginx rollout status deploy/ingress-nginx-controller --timeout=180s
kubectl apply -f k8s_control_plane/deploy/web-ingress.yaml
./scripts/ingress-frontdoor.sh start
curl -s -o /dev/null -w '%{http_code}\n' http://console.match-eu-1.example/
```

主机名和注意事项见[访问演示 Ingress 主机](#访问演示-ingress-主机)。

### 6. 消息总线与历史存储

```sh
# 集群模式使用 StatefulSet；旧的单节点 Deployment 需删除一次（kubectl apply 不会接管它）。
kubectl -n match-eu-1 delete deployment/nats --ignore-not-found
kubectl apply -f k8s_control_plane/deploy/nats.yaml
kubectl -n match-eu-1 rollout status statefulset/nats
kubectl -n match-eu-1 get pods -l app.kubernetes.io/name=nats

# 验证 Core 故障切换与 R3 JetStream 保留（会删除承载 drill stream leader 的 Pod；
# StatefulSet 会从它的 PVC 重建）。
./scripts/nats-ha-drill.sh

kubectl apply -f k8s_control_plane/deploy/tdengine.yaml
kubectl -n match-eu-1 rollout status deploy/tdengine

# 工作站通过同一套 OrbStack ingress/front door 访问 REST API，无需 port-forward
kubectl apply -f k8s_control_plane/deploy/tdengine-ingress.yaml
curl -s -u root:taosdata -X POST http://tdengine.match-eu-1.example/rest/sql \
  -d 'SELECT SERVER_VERSION()'
```

TDengine manifest 是单 dnode 实验配置：一个 8 Gi 的 `local-path` PVC，
`taosadapter` 直接在 6041 提供 REST（文档中的 Service/NetworkPolicy 端口）。它不是
[HISTORICAL_BARS.md](../HISTORICAL_BARS.md) 中的三节点 `REPLICA 3` 生产拓扑。
`k8s_control_plane/deploy/tdengine-ha.yaml` 才是该生产 profile：三副本 StatefulSet、稳定
FQDN、每个 dnode 独立的 `data`/`logs` PVC、PodDisruptionBudget、仅限行情数据的 NetworkPolicy
和资源 requests。该 manifest 为每个 dnode 导出 `TAOS_FQDN` 和 `TAOS_FIRST_EP`，在 headless
Service 上设置 `publishNotReadyAddresses` 以便第一个节点在其他节点加入前可解析，
并使用一次性 `tdengine-ha-bootstrap` Job 创建两个 follower mnode。镜像 entrypoint 需要 root
写 `/etc/hosts` 和 `/etc/timezone`；容器会丢弃 Linux
capabilities。将 `tdengine-credentials.yaml.example` 复制为真实 Secret，与生产 overlay 一起
apply，并用 `--tdengine-replica 3` 配置 `MarketDataService.spec.history`，使 K 线数据库本身以
`REPLICA 3` 创建。

StatefulSet 和 bootstrap Job 就绪后，通过本地 port-forward 验证拓扑并运行 live 验收测试：

```sh
kubectl -n match-eu-1 rollout status statefulset/tdengine-ha
kubectl -n match-eu-1 wait --for=condition=complete job/tdengine-ha-bootstrap --timeout=20m
kubectl -n match-eu-1 exec tdengine-ha-0 -c tdengine -- taos -s 'show dnodes; show mnodes;'
kubectl -n match-eu-1 port-forward svc/tdengine 16063:6041 &
TDENGINE_HA_URL=http://127.0.0.1:16063 \
  cargo test --manifest-path market_data_system/Cargo.toml --test history \
  tdengine_replica_three_schema_spans_three_dnodes
```

该测试会创建一个临时 `REPLICA 3`/`VGROUPS 3` 数据库，断言每个 vgroup 在三个不同 dnode 上有
三个副本，写入并读取一根 K 线，然后删除数据库。对同一端口运行常规 `TDENGINE_URL` 测试套件，
并对非 UTC 的 dnode 设置 `TDENGINE_TZ_URL`，以覆盖短 `KEEP` 的 `410` 和 UTC
`INTERVAL(24h)` 检查。

`tdengine-ingress.yaml` 只把 HTTP REST（6041）以 `tdengine.match-eu-1.example` 暴露出去，
复用第 5 步安装的 class-less ingress-nginx 和 80 端口 front door，工作站工具不再需要
`kubectl port-forward`。注意这是**明文 HTTP + 默认凭据**，仅限实验环境。原生 6030 协议是 TCP，
Ingress 无法承载；集群内客户端仍使用 ClusterIP。

### 7. 带历史能力的全局行情服务

创建面向终端的服务：每个 symbol 一个 feed group，并带上 `history` 配置。按第 2 步实际写入的
catalog 调整 symbol 列表。

```sh
kubectl -n match-eu-1 apply -f - <<'YAML'
apiVersion: matching.io/v1
kind: MarketDataService
metadata:
  name: global-marketdata
  namespace: match-eu-1
spec:
  cell: eu-1
  image: matchengine-marketdata:history-arm64-v24
  replicas: 1
  feedGroups:
    - {name: lab-gbpusd, symbols: [gbpusd], streamBase: 2001}
    - {name: lab-audusd, symbols: [audusd], streamBase: 2001}
    - {name: lab-usdjpy, symbols: [usdjpy], streamBase: 2011}
    - {name: lab-eurgbp, symbols: [eurgbp], streamBase: 2001}
    - {name: lab-nzdusd, symbols: [nzdusd], streamBase: 2011}
    - {name: lab-btcusdt, symbols: [btcusdt], streamBase: 2001}
  transport:
    mode: nats
    natsUrl: nats://nats.match-eu-1.svc.cluster.local:4222
  websocket:
    port: 24804
    ingress: ws-fx-eu-02.match-eu-1.example
    maxConnections: 4096
    maxStreamsPerConnection: 1024
  history:
    url: http://tdengine.match-eu-1.svc.cluster.local:6041
    database: market_bars
    sealLagMs: 1500
    readOnly: true
  release:
    wireVersion: 7
    snapshotVersion: 11
    mixedVersionSafe: false
YAML
kubectl -n match-eu-1 rollout status deploy/global-marketdata --timeout=240s
kubectl -n match-eu-1 get marketdataservice global-marketdata \
  -o jsonpath='{.status.phase} {.status.readyReplicas}/{.status.replicas}{"\n"}'
```

operator 会加入 `6041` egress 规则和 `--history --history-read-only` 参数；可用
`kubectl -n match-eu-1 get deploy global-marketdata -o jsonpath='{.spec.template.spec.containers[0].args}'`
验证。全局服务是**只读查询器**：它不读取成交流也不写 K 线，因此重复客户端永远不会产生重复
writer。每个 symbol 的 fast 服务拥有自己的 K 线序列；使用同一 `history` 块并设置
`readOnly: false`（默认）即可在该服务开启 writer。由于每个 symbol 恰好属于一个 fast feed
group，每个 `bars_*_<symbol>` 子表只有一个 writer：

对于永续 symbol，添加一个 `perp` feed group，并把 `markSources` 指向 publisher 写入的 NATS
subject，保留 HTTP `url` 作为回退。只读全局服务随后会从该 subject 提供实时 `markPrice` 流和
`premiumIndex`，而该永续 symbol 的 fast 服务（`readOnly: false`）记录持久的 `price_ticks` 行：

```yaml
  feedGroups:
    # ... one group per symbol ...
    - {name: perp, symbols: [btcusdt-perp], streamBase: 2001}
  markSources:
    - symbol: btcusdt-perp
      instrument: 1
      url: http://perp-btcusdt-mark-1.match-eu-1.svc.cluster.local:7300
      natsSubject: md.eu-1.perp.mark.1
      pollMs: 1000
```

生产 writer 应显式设置 HA schema：

```yaml
history:
  url: http://tdengine.match-eu-1.svc.cluster.local:6041
  database: market_bars
  replica: 3
  vgroups: 3
  keepDays: 3650
  autoCreate: false
  sealLagMs: 1500
  readOnly: false
  leasePrefix: historical-bars
  leaseApiCidr: 10.0.0.0/8
  leaseApiPorts: [443, 6443]
```

`autoCreate: false` 会校验由 operator 管理的数据库、stable、子表、精度、`KEEP`、副本/vgroups
和 schema 版本，但不发出 DDL。TDengine HA NetworkPolicy 只允许带有
`matching.io/role: market-data` 标签的 Pod；渲染器会给启用历史功能的 service 加上该标签。

```sh
kubectl -n match-eu-1 patch marketdataservice fx-eu-01-marketdata --type merge -p '{
  "spec": {
    "history": {
      "url": "http://tdengine.match-eu-1.svc.cluster.local:6041",
      "database": "market_bars",
      "sealLagMs": 1500,
      "readOnly": false
    }
  }
}'
```

对其他 fast 服务重复。验证 writer Pod 的参数包含 `--history` 但**不包含**
`--history-read-only`，并确认全局 Pod 的 `/metrics` 中 `history_dropped_rows` 没有增长。

### 8. 交易终端

```sh
kubectl apply -f k8s_control_plane/deploy/terminal.yaml
# manifest 中的 DNS_UPSTREAM 是特定实验环境的值；改成当前集群的 kube-dns IP。
KUBEDNS=$(kubectl -n kube-system get svc kube-dns -o jsonpath='{.spec.clusterIP}')
kubectl -n match-eu-1 set env deployment/match-terminal DNS_UPSTREAM="$KUBEDNS"
kubectl -n match-eu-1 rollout status deploy/match-terminal --timeout=180s
```

nginx 在请求时解析两个上游，因此终端可以先于 BFF 启动。

### 8b. 期权 cell（QQQ/USD）

参考期权族需要现货 `ledger-ha`、专用的 `me-qqq-options` 引擎 shard、仅做 discovery 的
`qqq-options-marketdata` 服务以及 `options-qqq` 账本：

```sh
kubectl apply -f k8s_control_plane/deploy/options-qqq.yaml
./scripts/options-orbstack-smoke.sh
kubectl -n match-eu-1 get option-ledgerservices options-qqq -o yaml
kubectl -n match-eu-1 get marketdataregistrations \
  -l matching.io/option-ledger-service=options-qqq
kubectl -n match-eu-1 get optionexpiries,optionseries
```

除非该 cell 报告 `Ready`、每个合约都已注册、行情数据 `/ready` 门禁通过且仅做 discovery 的
行情数据服务自身报告 `Ready`，否则冒烟脚本会失败。

在进行破坏性维护前，用
`POST /api/v1/option-ledger-services/options-qqq/pause` 暂停期权 cell（会把 voter 和 worker
缩到零）；用 `POST .../resume` 恢复。通过
`DELETE /api/v1/option-ledger-services/options-qqq?confirm=options-qqq&acknowledgeBackup=true`
删除该 cell 要求：cell 已暂停、没有 order-system target 引用它，并且要么存在新的已发布备份
状态，要么显式给出 `acknowledgeBackup=true` 风险确认。GUI 的 **options** 视图通过共享的受保护
操作对话框（输入名称、target/影响/diff，可选理由/审批 ID）提供暂停/恢复/删除/升级/扩缩容/
回滚；现货/永续账本和交易终端也支持回滚到上一个镜像。operator 状态还带有
`DiscoveryRegistered`/`DiscoveryReady`、逐合约的
`Trading`/`CloseOnly`/`Expired`/`Settling`/`Settled`/`Delisted` 列表和
`options_contracts_*` 计数器；Prometheus 除账本告警外还有 `OptionsContractCloseOnly` 和
`OptionsContractUnsettled`。

要演练终端，按 [`order_system/README.md`](../../order_system/README.md#options-bff-and-binance-eapiv1-surface)
添加 BFF target（`optionsLedgerAddr` = `options-qqq.<namespace>.svc.cluster.local:7400`，engine =
`me-qqq-options-leader.<namespace>.svc.cluster.local:21501`，可选
`marketDataAddr` = `qqq-options-marketdata.<namespace>.svc.cluster.local:24820` 和
`marketDataSymbol` = `qqq-options`），然后打开
`http://terminal.match-eu-1.example/?view=options`。终端镜像通过 `/mdopt/*` 代理专用期权 feed；
不存在时页面改为轮询公开的 `/eapi/v1/depth|trades` 读接口。在交易票据的 **Add margin** 面板
（或通过现货 escrow 和期权 bridge）为用户注入 collateral，并在卖出前发布 risk checkpoint
（参考买入票据只需权利金 hold）。chart/book 页显示所选合约的 K 线和实时订单簿/成交带；
underlying 页采样 pricer mark 或复制的 risk checkpoint。低于 768 px 时票据以 **Trade** 底部
抽屉打开。

一次 crd-only 期权备份：

```sh
cd k8s_control_plane
cargo run --bin k8s-control-plane -- backup options-qqq --kind option-ledger \
  --crd-only --namespace match-eu-1 --out /tmp/options-backup --overwrite
```

### 9. 端到端验证

```sh
curl -s http://console.match-eu-1.example/api/v1/health
curl -s -o /dev/null -w '%{http_code}\n' http://orders.match-eu-1.example/health
curl -s -o /dev/null -w '%{http_code}\n' http://terminal.match-eu-1.example/
curl -s -D - 'http://terminal.match-eu-1.example/md/klines?symbol=gbpusd&interval=1s&limit=5' \
  | head -20
kubectl -n match-eu-1 get pods -o wide
```

打开 <http://terminal.match-eu-1.example/>。在 writer 看到成交（或按下一步写入种子数据）之前，
图表标题显示 `HISTORY 0`；之后实时成交会用同一批行绘制 K 线。

### 10. 可选：为空图表写入演示 K 线

通过第 6 步的 ingress 运行种子脚本。**该操作会删除并重建 `market_bars`。** 这也会删除附加的
`price_ticks` mark/index 历史；行情 writer 会重建该表，并在下一个健康 mark tick 时恢复记录。

```sh
TDENGINE_URL=http://tdengine.match-eu-1.example ./scripts/seed-history-lab.py
```

如果没有安装 ingress/front door，等价的本地隧道是
`kubectl -n match-eu-1 port-forward svc/tdengine 16042:6041`，再设置
`TDENGINE_URL=http://127.0.0.1:16042`。

种子脚本为每个 symbol 使用不同的实验价格量级（GBPUSD ~1.10、AUDUSD ~0.65、USDJPY ~150、
BTCUSDT ~50000），因此切换交易对时图表会明显不同。刷新终端：即使没有新成交，标题也会显示
`HISTORY 500` 并从保留（或新写入）的 TDengine K 线加载图表，效果见
[截图](../trading-terminal-history.png)。交互式架构可打开
[导出的 Archify 图](../historical-bars-tdengine.html)。

### 11. 清理

```sh
./scripts/ingress-frontdoor.sh stop
kubectl delete namespace match-eu-1 match-control ingress-nginx --ignore-not-found
```

删除 `match-eu-1` 会删除引擎 PVC 和 TDengine 的 `emptyDir`，此操作不可恢复；如果实验环境中有
需要保留的数据，请先备份。

## 启动集群

### 使用测试脚本快速启动

查看集群运行的最简单方式是运行提供的测试脚本：

```shell
./scripts/test-cluster.sh
```

该脚本会构建一个四节点集群（`127.0.0.1:21001-21004`，gRPC Raft 位于 `22001-22004`），完成
初始化、添加学习者、变更成员、写入挂单，并从每个节点读回订单簿。脚本只用 `curl` 访问 HTTP
API，便于观察请求/应答流程。状态保存在 `/tmp/matchengine-raft-test-cluster`，每次启动前会清空
该目录，因此可以重复运行；如需保留状态，请设置 `RAFT_DATA_DIR` 或 `--data-dir`（显式目录默认
不删除，可用 `--fresh` 强制清空）。

常用选项：

```shell
./scripts/test-cluster.sh --nodes 3              # 更小的集群
./scripts/test-cluster.sh --no-fsync              # 生产 no-fsync 配置（至少 4 个 voter）
./scripts/test-cluster.sh --orders 100            # 写入更多挂单
./scripts/test-cluster.sh --release                # 构建并运行 target/release/matchengine-raft
./scripts/test-cluster.sh --keep                  # 启动后保留集群
./scripts/test-cluster.sh status                  # 查看健康/就绪状态和领导者
./scripts/test-cluster.sh stop                    # 停止保留运行的集群
```

`--no-fsync` 会取消 `RAFT_WAL_FSYNC_MS`，此时二进制要求至少 4 个 voter，脚本会用一次 `/init`
初始化全部节点。未指定时脚本使用 `RAFT_WAL_FSYNC_MS=0`（每次追加都 fsync），因此少于四个节点
的集群仍然有效。`--base-port` 整体移动端口范围，`--wait` 控制每一步的就绪超时。

### 使用 Rust 测试

`cargo test` 运行集群集成测试；测试矩阵见[测试](./TESTING.md)。

### 手动设置集群

#### 1. 启动节点

启动第一个节点：

```shell
./target/debug/matchengine-raft --id 1 --http-addr 127.0.0.1:21001
```

启动其他节点（在不同的终端中）：

```shell
./target/debug/matchengine-raft --id 2 --http-addr 127.0.0.1:21002
./target/debug/matchengine-raft --id 3 --http-addr 127.0.0.1:21003
./target/debug/matchengine-raft --id 4 --http-addr 127.0.0.1:21004
```

每个节点在 `httpPort + 1000`（这里是 `22001-22004`）上监听 gRPC Raft RPC；HTTP 监听器只提供应用和
管理 API。

所有状态写入 `<data-dir>/<instance-prefix>-<id>/`，详见[每节点数据目录](./STORAGE.md#每节点数据目录)。

#### 2. 初始化集群

```shell
curl -X POST -H "Content-Type: application/json" \
  -d '[]' \
  http://127.0.0.1:21001/init
```

`/init` 接收 JSON 数组。空数组（`[]`）会把接收请求的节点初始化为单节点集群；非空数组
（元素为 `[id, "host:port"]`）可一次性初始化整个集群。直接 POST 或发送 `{}` 会被反序列化器
拒绝。这一步会将节点 1 初始化为领导者。

#### 3. 添加学习者（Learner）

```shell
curl -X POST -H "Content-Type: application/json" \
  -d '[2, "127.0.0.1:21002"]' \
  http://127.0.0.1:21001/add-learner

curl -X POST -H "Content-Type: application/json" \
  -d '[3, "127.0.0.1:21003"]' \
  http://127.0.0.1:21001/add-learner

curl -X POST -H "Content-Type: application/json" \
  -d '[4, "127.0.0.1:21004"]' \
  http://127.0.0.1:21001/add-learner
```

#### 4. 变更成员

```shell
curl -X POST -H "Content-Type: application/json" \
  -d '[1, 2, 3, 4]' \
  http://127.0.0.1:21001/change-membership
```

#### 5. 写入和读取订单

下单：

```shell
curl -X POST -H "Content-Type: application/json" \
  -d '{"Place":{"order":{"live":"Limit","side":"Buy","price":4000.0,"volume":4.4,"id":1,"sequence":0}}}' \
  http://127.0.0.1:21001/write
```

从任意节点读取订单簿：

```shell
curl -X POST -H "Content-Type: application/json" \
  -d '"orderbook_orders"' \
  http://127.0.0.1:21002/read
```

您应该能够从任何节点读取到数据！

### 使用辅助脚本

项目还包含 `scripts/test.sh`，可以更方便地管理集群：

```shell
# 启动节点
./scripts/test.sh start-node 1

# 初始化节点 1，并把另外两个节点添加为学习者
./scripts/test.sh build-cluster 1

# 将学习者提升为投票成员
./scripts/test.sh change-membership

# 查看指标
./scripts/test.sh metrics 1

# 下单
./scripts/test.sh place-order 1

# 读取序列号
./scripts/test.sh get-seq 1

# 清理（数据目录会被重命名，不会被删除）
./scripts/test.sh clean
```

`scripts/test.sh` 把所有状态保存在 `RAFT_DATA_DIR`（默认 `/tmp/matchengine-raft`）下，因此
`place-order` 的结果在 `start-node`/`kill` 循环后仍然存在。

## 成员与领导权

向集群添加节点包含 3 个步骤：

1. **通过 Raft 协议写入节点信息** 到存储
2. **添加为学习者（Learner）** 让其开始从领导者接收复制数据
3. **变更成员** 将学习者提升为正式的投票成员

> **注意**: Raft 本身不存储节点地址。本实现将节点信息存储在存储层，网络层引用存储来查找目标节点地址。

## Kubernetes 控制平面（OrbStack 演示）

Kubernetes 控制平面由 `k8s_control_plane` 中的独立管理器，以及引擎镜像中的 supervisor
组成。它是一个**期望状态写入器**，不是 Kubernetes 控制器：负责校验/放置 symbol、渲染
manifests，并返回运维步骤。ConfigMap/工作负载的 apply 和 PVC 操作仍由运维人员完成。

设计见 [KUBERNETES_CONTROL_PLANE.md](../KUBERNETES_CONTROL_PLANE.md)，测试层级见
[KUBERNETES_LOCAL_TESTING.md](../KUBERNETES_LOCAL_TESTING.md)，参考实现见
[`k8s_control_plane/README.md`](../../k8s_control_plane/README.md)。

> 这里描述的是本地 OrbStack 参考环境。管理器只写期望状态并返回操作步骤，**不是** Kubernetes
> 控制器。`delete-storage` 步骤不可逆。

### 控制平面速查

| 任务 | 管理器操作 | 说明 |
|---|---|---|
| 查看 shard | `GET /api/v1/shards` 或左侧栏 | 返回 `processes`、`disabledProcesses`、`freeSlots`、phase |
| 查看 shard 详情 | `GET /api/v1/shards/{shard}` 或点击卡片 | deployments、routes、控制台链接、模拟观测 |
| 渲染 manifests | `GET /api/v1/shards/{shard}/manifests?profile=local` | 删除前先保存 List，便于 `kubectl delete -f` |
| 添加 symbol | `POST /api/v1/symbols` 或 **+ symbol** | supervisor 零影响；containers 可能返回 `409 restart_required` |
| 停止引擎 | `POST /api/v1/symbols/{symbol}/shutdown` 或 **stop** | 保留 deployment 记录、slot/端口和 PVC |
| 启动引擎 | `POST /api/v1/symbols/{symbol}/start` 或 **start** | 复用记录/slot/PVC；不要重新执行 `/init` |
| 删除 shard | `POST /api/v1/shards/{shard}/drop` 或 **drop shard** | 仅删除目录记录；要求所有引擎已停止；会询问 `retainStorage`；由 operator prune 工作负载/PVC |
| 审计 | `GET /api/v1/audit` 或 GUI **audit** 视图 | 持久 append-only JSONL（`--audit-log`）；可按 actor/action/target/request/operation/approval/time 过滤，用 `limit`/`offset` 分页，通过 `GET /api/v1/audit/export` 导出 CSV/JSONL/JSON；每次变更和控制台操作都会记录 |
| 备份状态 | `GET /api/v1/backup-status?kind=...&name=...` 或 GUI **Backup** 列/详情弹窗 | shard/spot/perp/options 目标；显示 bundle/drill 时长、校验和、过期原因、runbook 链接和 CLI 片段；quickstart 没有计划备份并显示明确的未配置警告 |

GUI 位于 `/`（也支持 `/console`）。在 OrbStack 演示中通过 ingress front door 发布：

```sh
open http://console.match-eu-1.example/
```

未安装 ingress 时，port-forward 管理器并使用 `http://localhost:8099/`。

### 安全模型和数据位置

- 一个引擎进程只交易一个 symbol；一个 shard 是共享同一个 StatefulSet 的四个 Pod。
- **Supervisor** shard 启停单个子进程时不修改 Pod 模板。**Containers** shard 无法在不重建
  每个 Pod 的情况下增删容器，因此管理器默认返回 `409 restart_required`，除非传入
  `allowRestart: true`。Containers shard 中最后一个活跃引擎的停止/启动是零影响的。
- 已停止的 deployment 保留为 `Disabled`，slot 和端口继续占用，`freeSlots` 不会增加；这是为了
  防止新 symbol 复用旧数据。
- 引擎数据位于 PVC `data-<shard>-<pod>` 内的 `/data/<symbol>-<pod>`。删除 shard 时
  `retainStorage: true` 会保留这些 PVC；`false` 会删除它们。
- 管理器从不 apply 工作负载，也不直接删除 PVC。如果在 apply 返回步骤前目录丢失，请按名称
  检查集群并手动 prune。

### 各组件位置

| 组件 | 命名空间 | 地址/镜像 | 说明 |
|---|---|---|---|
| Manager API + GUI | `match-control` | `matchengine-k8s-control-plane:local`, 端口 `8099` | GUI 在 `/`；JSON 演示目录位于 `/data/catalog.json`，生产可使用 CRD 模式 |
| Cell operator | `match-control` | 同一镜像，`/usr/local/bin/match-operator` | Lease 选举；监听 CRD、apply/prune 工作负载、bootstrap/配置 Raft、逐 Pod 滚动 containers、标记 leader 并写入状态 |
| 引擎 shard | `match-eu-1` | `matchengine-raft:k8s-nonroot` | 四个 voter；每个 symbol 一个引擎进程 |
| Supervisor Pod | 引擎 shard Pod | `9090` 上的 `/health`、`/ready`、`/processes` | 每个 Pod 一个容器；子进程是单 symbol 引擎 |
| 引擎控制台 | 各引擎 HTTP 端口 | `/console/` | 管理器反向代理；symbol 是页面标题 |

Raft 端口始终是 `httpPort + 1000`。一个 `SymbolShard` 是四个 Pod。Supervisor shard 每个 Pod
运行多个子进程；containers 模式每个 symbol 一个引擎容器。

2026-11-14 验证时使用的 OrbStack 参考部署：

| Shard | 模式 | Symbol / 用途 |
|---|---|---|
| `fx-eu-01` | packed containers | `eurusd`、`gbpusd` |
| `fx-eu-02` | packed containers | `usdjpy`、`audusd` |
| `fx-eu-03` | reserved packed | 无工作负载；可用于安全测试 reserved shard 删除 |
| `fx-sup-01` | packed supervisor | `eurgbp`、`nzdusd`；两个子进程都在每个 Pod 中运行 |
| `me-btcusdt` | dedicated containers | `btcusdt` |

### 构建镜像

```sh
# 引擎 + supervisor（修改 match_engine/web/console/ 后必须重建）
docker build -f match_engine/docker/k8s.Dockerfile -t matchengine-raft:k8s-nonroot .

# Manager API + 内嵌 GUI
docker build -f k8s_control_plane/Dockerfile \
  -t matchengine-k8s-control-plane:local k8s_control_plane

docker images | grep -E 'matchengine-raft|matchengine-k8s-control-plane'
```

OrbStack 与 Kubernetes 节点共享本地 Docker 镜像库。使用 `imagePullPolicy: IfNotPresent`；
重建 `:local` 标签后，重新创建 Pod 即可生效。

### 部署管理器

```sh
kubectl create namespace match-eu-1 --dry-run=client -o yaml | kubectl apply -f -
kubectl create namespace match-control --dry-run=client -o yaml | kubectl apply -f -
kubectl label namespace match-control matching.io/role=control-plane --overwrite

kubectl -n match-control create deployment match-manager \
  --image=matchengine-k8s-control-plane:local \
  -- /usr/local/bin/k8s-control-plane serve --addr 0.0.0.0:8099
kubectl -n match-control set env deploy/match-manager \
  RUST_LOG=info
kubectl -n match-control expose deployment match-manager --port=8099 --target-port=8099
kubectl -n match-control rollout status deploy/match-manager --timeout=120s
```

如需 JSON 演示目录持久化，给 `/data` 挂载可写卷并传 `--state /data/catalog.json`；实时演示
使用 `emptyDir`，因此管理器滚动更新会重新播种 3 个 shard 的演示目录。生产期望状态应使用下面
的 CRD 模式。

#### CRD 模式（生产推荐）

期望状态存放在 `matching.io` CRD 中，由 Kubernetes API server 持久化；管理器不会直接连接
etcd。具体键布局、对象清单和容量/备份边界见 [`docs/ETCD_STORAGE.md`](../ETCD_STORAGE.md)。
先安装 CRD 和 RBAC：

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml -- crds \
  | kubectl apply -f -
kubectl apply -f k8s_control_plane/deploy/rbac.yaml
```

管理器 Pod 必须使用 `match-manager` ServiceAccount 并挂载 token。演示 manifest 当前设置
`automountServiceAccountToken: false`，需要 patch：

```sh
kubectl -n match-control patch deploy match-manager --type=merge \
  -p '{"spec":{"template":{"spec":{"serviceAccountName":"match-manager","automountServiceAccountToken":true}}}}'
```

真实集群使用 `--crd --no-seed` 启动管理器。缓存先通过 list CRD 构建，再由每种 CRD 的 informer
刷新：

```sh
kubectl -n match-control set args deploy/match-manager -- \
  serve --addr 0.0.0.0:8099 --crd --crd-namespace match-eu-1 --no-seed
kubectl -n match-control rollout status deploy/match-manager --timeout=120s
```

该模式下 `GET /api/v1/health` 返回 `"store":"crd"`。状态通过 `/status` 子资源写入，并按对象
限速。参考 manifest 传入 `--audit-log /data/audit.jsonl`，并把 `1Gi` 的 `match-manager-audit`
PVC 挂载到 `/data`，因此审计行在管理器重启/重新调度后仍然保留；审计日志按每次变更 fsync，且
从不存放在 CRD/etcd 中。未传 `--audit-log`（CLI 演示/测试）时审计仅存在于进程内存。引擎
WAL/snapshot、订单簿、撮合事件和行情数据负载永远不会进入 CRD/etcd。

#### 部署 cell operator

Operator 是真正执行 apply/prune、状态写入、引擎 bootstrap/配置和 containers 模式滚动的组件。
先安装 CRD、RBAC，再部署两个副本的 operator Deployment（Lease 交接）：

```sh
kubectl apply -f k8s_control_plane/deploy/crds.yaml
kubectl apply -f k8s_control_plane/deploy/rbac.yaml
kubectl apply -f k8s_control_plane/deploy/operator.yaml
kubectl -n match-control rollout status deploy/match-operator --timeout=120s

# 只有 Lease 持有者执行 reconcile。
kubectl -n match-control get lease match-engine-operator \
  -o jsonpath='{.spec.holderIdentity} {.spec.renewTime}{"\n"}'
kubectl -n match-control logs deploy/match-operator --tail=20
```

本地运行二进制时，用 `--namespace` 把 watch/prune 限制在一个命名空间，并使用本地 Lease：

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin match-operator -- \
  --namespace match-eu-1 \
  --lease-namespace match-control --lease-name match-engine-operator \
  --profile local --resync-seconds 10
```

它 reconcile 的内容：

- **Apply/prune** 渲染出的 ConfigMap、Services、PDB、NetworkPolicy 和 StatefulSet。Prune 只处理
  带 `app.kubernetes.io/managed-by=match-engine-operator` 标签的对象；渲染失败的 shard 不会被
  prune。Shard PVC 默认保留，只有孤儿 PVC 超过保留窗口才会被删除。
- **Dedicated shard 的 Leader Service 标签**：由引擎报告为 leader 的 Pod 获得
  `matching.io/role=leader`，其他 Pod 移除该标签；`<shard>-leader` Service 选择该 Pod。
- **状态/条件**：从每个 Pod 的 `/health` 读取 `SymbolShard`、`SymbolDeployment`、
  `TradingSymbol` 和 `SymbolRoute` 的 phase、readiness、leader Pod/地址、applied index/lag 和
  `observedGeneration`。只有 deployment Ready 时才发布 `SymbolRoute.status.leaderAddr`。
- **Bootstrap/配置/成员**：deployment 的所有 Pod 健康后，对空 Raft 组执行 `/init`，补加
  learner、切换 voter，并在 leader 上应用 `ConfigureSymbol`；只有实际配置与期望一致才发布路由。
- **Containers 滚动**：先替换非运行中的 Pod；删除运行中 Pod 前检查其承载的每个进程仍保有健康
  多数；只有删除后仍满足 quorum 才转移 leader。Operator 的 ServiceAccount 除 list/watch/patch
  外还需要 `pods/delete` 权限。
- **保留窗口**：孤儿 shard PVC 会获得 `matching.io/retain-until`（Unix 截止时间或 `manual`）；
  到期后 operator 删除 PVC，shard 重新出现则清除标记。用 `--retention-seconds` 配置（`0` 表示
  保留 `manual` 标记）。
- **迁移**：带非重叠 `raftIdOffset` 且 `desiredState: Shadow` 的 `SymbolDeployment` 会作为
  learner 加入源 leader，追平后 operator 切换 membership 和路由，激活目标并把源置为
  `Draining`；把路由 `state` 设为 `Rollback` 可反向恢复。Operator 需要 CR 的
  `patch`/`update` 权限。

`--dry-run` 只记录期望数量，不 apply、不写状态、不 bootstrap、不滚动、不执行保留操作。

管理器需要能访问引擎 Pod 以提供控制台代理。渲染出的 NetworkPolicy 允许来自带
`matching.io/role=control-plane` 标签命名空间的 HTTP；如果 GUI 部署在其他命名空间，请保留该
标签。同一 cell 内的引擎 Pod 也允许跨 shard 访问全部端口，用于跨 shard 迁移。

打开管理器 <http://console.match-eu-1.example/>；front door 见[访问演示 Ingress 主机](#访问演示-ingress-主机)。
当 ingress 不可用时，port-forward `deploy/match-manager` 并使用 `http://localhost:8099/`。

如果管理器运行在工作站而不是集群内，可用
`cargo run --manifest-path k8s_control_plane/Cargo.toml -- serve --engine-console-host 127.0.0.1`
把控制台代理指向回环地址；端口仍来自每个 deployment 在目录中的 placement。

#### 接管已有集群（brownfield）

当引擎和 PVC 已经存在、但管理器还没切换到 CRD 模式时，使用本流程。目标是先精确还原现有
placement，接管对象，确认无误后才让 operator 改动任何东西。接管完成前保持
`--retention-seconds 0`。先构建一次 demo 二进制，确保下面的命令可用：

```sh
cargo build --manifest-path k8s_control_plane/Cargo.toml \
  --bin k8s-control-plane --bin match-operator
```

1. **备份现状。** 不要在 CR 目录为空或不完整时启动 operator：现有 StatefulSet 带有
   `app.kubernetes.io/managed-by=match-engine-operator`，空目录会触发 prune。

   ```sh
   mkdir -p /tmp/match-adopt
   kubectl -n match-eu-1 get sts,deploy,svc,cm,pdb,networkpolicy,pvc -o yaml \
     > /tmp/match-adopt/fleet.yaml
   kubectl -n match-eu-1 get pvc -o wide > /tmp/match-adopt/pvc.txt
   kubectl -n match-eu-1 get pods -o wide > /tmp/match-adopt/pods-before.txt
   ```

   记录每个 symbol 的数据基线（leader 上或通过管理器控制台代理获取的 `orderbook_sequence` 和
   `orderbook_orders`）。同时保存管理器当前目录：
   `curl -s http://console.match-eu-1.example/api/v1/catalog > /tmp/match-adopt/catalog.json`。

2. **重建并校验目录。** 旧管理器目录与 live placement 一致时可直接复用；否则从
   StatefulSet、ConfigMap 和 symbol 配置重建。现有 deployment 的 `raftIdOffset: 0`，
   清空 `status`，然后校验并恢复：

   ```sh
   k8s-control-plane validate --data /tmp/match-adopt/catalog.json
   k8s-control-plane crd-restore --input /tmp/match-adopt/catalog.json --namespace match-eu-1
   ```

3. **先 diff 再接管。** 渲染完整期望对象并与 live 对象对比：

   ```sh
   k8s-control-plane render --data /tmp/match-adopt/catalog.json --all --profile local \
     > /tmp/match-adopt/rendered.json
   kubectl apply --server-side --dry-run=server -f /tmp/match-adopt/rendered.json
   ```

   旧集群的预期差异只有 operator 自有字段（`--id-offset`、supervisor 的 `--max-processes`）、
   同 cell NetworkPolicy 规则和 PVC 标签。已有 StatefulSet 无法修改 `volumeClaimTemplates` 的
   标签；operator 会在 PVC 创建后补标签，因此不要把标签加回模板。operator 使用 force-apply，
   会接管原先由 `kubectl-client-side-apply` 管理的字段。

4. **谨慎启动 operator。** 第一次使用独立 Lease 名和 `--retention-seconds 0`，可先 dry-run：

   ```sh
   match-operator --namespace match-eu-1 --lease-namespace match-control \
     --lease-name match-engine-operator-adopt --profile local --resync-seconds 10 --dry-run
   ```

   确认期望对象数量和没有待 prune 的工作负载后，去掉 `--dry-run` 启动。观察
   `reconcile complete` 以及 `SymbolShard`/`SymbolDeployment` 的 phase。第一次 apply 只更新
   StatefulSet 模板，已有 Pod 不会自动重启，直到触发滚动。如果被接管的 StatefulSet 仍带有
   client-side list 所有权，删除容器时 server-side apply 可能校验失败；operator 会自动改用
   merge patch 重试该 StatefulSet，完整替换容器数组。

5. **有计划地升级镜像。** 新模板带有 `--id-offset`，旧引擎二进制不认识该参数。先构建并发布
   包含 `--id-offset` 和 SIGTERM 处理的镜像，修改 CR 的 `shard.spec.image`，让 operator 对
   containers 模式 shard 逐个 Pod 滚动。supervisor shard 的滚动控制器会跳过；先转移其中每个
   symbol 的 leader，再逐 Pod 删除。

6. **验证接管结果。** 确认所有 `SymbolShard`、`SymbolDeployment`、`SymbolRoute` 都是 `Ready`，
   PVC 仍为 `Bound` 且带有 `matching.io/shard`，保存的 `orderbook_sequence`/`orderbook_orders`
   未变化。然后把管理器切到 CRD 模式（`--crd --no-seed --crd-namespace match-eu-1`），并确认
   `/api/v1/health` 返回 `"store":"crd"`。

7. **安全回滚。** 修改目录前先把 operator 缩到 0，避免删除或编辑 CR 时 prune 工作负载。用
   `kubectl apply --server-side --force-conflicts` 恢复备份的管理器目录和工作负载 YAML，或把
   `shard.spec.image` 改回旧镜像让 operator 滚动回去。接管和回滚都不会删除 PVC；只有保留窗口
   到期后才会删除孤儿 PVC。

### 创建目录并 apply shard

内置演示目录包含 `fx-eu-01`（packed containers，`eurusd`/`gbpusd`）、`fx-eu-02`
（reserved packed，4 个 slot）和 `me-btcusdt`（dedicated）。可以通过 GUI 的 **+ shard** 表单或
API 创建额外的 supervisor/reserved shard。

通过管理器渲染一个 shard（API 返回 `v1/List`，可直接被 `kubectl apply -f -` 接收）：

```sh
curl -s 'http://console.match-eu-1.example/api/v1/shards/fx-eu-01/manifests?profile=local' \
  | kubectl apply -f -
```

对每个 shard 重复。Reserved shard（containers 或 supervisor）只渲染 ConfigMap、PDB 和
NetworkPolicy；在第一个 symbol 被绑定之前不会创建 Service、StatefulSet、Pod 或 PVC。所有进程
都已停止的 shard 也会渲染同样的最小集合，同时保留其 PVC。

等待 Pod 就绪后，每个进程只 bootstrap 一次。管理器 Pod 内有 `curl`，且从控制命名空间可以解析
Pod FQDN：

```sh
for shard in fx-eu-01 fx-eu-02 fx-sup-01 me-btcusdt; do
  kubectl -n match-eu-1 get pods -l matching.io/shard="$shard"
done

# 示例：初始化 fx-eu-01 上端口 21001 的 eurusd（每个进程/端口重复一次）。
kubectl -n match-control exec deploy/match-manager -- \
  curl -s -X POST -H 'content-type: application/json' \
  -d '[[0,"fx-eu-01-0.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001"],[1,"fx-eu-01-1.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001"],[2,"fx-eu-01-2.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001"],[3,"fx-eu-01-3.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001"]]' \
  http://fx-eu-01-0.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001/init
```

每个进程只能执行一次 `/init`。Supervisor shard 的每个子进程有自己的端口，是独立的四 voter
Raft 组。然后通过 leader 写入复制的 symbol 配置：

```sh
# 查看某个进程的 leader。
kubectl -n match-control exec deploy/match-manager -- \
  curl -s http://fx-eu-01-0.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001/metrics

# 向 leader 写入 ConfigureSymbol。
kubectl -n match-control exec deploy/match-manager -- \
  curl -s -X POST -H 'content-type: application/json' \
  -d '{"ConfigureSymbol":{"config":{"symbol_id":1,"base_asset":{"code":"EUR","class":"fiat","decimals":2},"quote_asset":{"code":"USD","class":"fiat","decimals":2},"price_decimals":5,"price_tick":"0.00001","base_lot":"0.01","fee_asset_policy":"received","stp":"off"}}}' \
  http://fx-eu-01-0.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001/write
```

`ConfigureSymbol` 的准确结构就是引擎 `/write` 的 payload；生产工具建议使用
`src/client.rs` 中的类型化 `provision_symbol` 客户端 helper。仅 JSON/离线演示模式下，
`POST /api/v1/shards/{shard}/simulate?scenario=ready` 只用于让演示 GUI 的合成路由状态更真实，
不会读取真实集群，也不会改变引擎状态。CRD 模式返回 `409 simulate_live_mode`，GUI 会隐藏
**Apply simulated status**。

### 验证

```sh
curl -s http://console.match-eu-1.example/api/v1/health
curl -s http://console.match-eu-1.example/api/v1/shards | python3 -m json.tool | head
kubectl -n match-eu-1 get pods -o wide
kubectl -n match-eu-1 get pvc
kubectl -n match-eu-1 get statefulsets

# Supervisor 子进程（只展示一个 Pod；应检查全部四个）
kubectl -n match-eu-1 exec fx-sup-01-0 -- curl -s http://127.0.0.1:9090/processes

# 通过管理器代理打开引擎控制台（symbol 是醒目标题）
open 'http://console.match-eu-1.example/api/v1/shards/fx-sup-01/processes/eurgbp/pods/0/console/'
```

控制台的 cluster 页必须显示四个可达 peer。已停止的引擎在管理器中不再有控制台链接，其代理返回
`409 process_disabled`。

### 访问演示 Ingress 主机

渲染器会为每个订单系统 shard 和每个行情数据服务生成一个 class-less `Ingress`，主机名包括
`users-0.orders.match-eu-1.example`、`ws-fx-eu-02.match-eu-1.example` 等。
`k8s_control_plane/deploy/web-ingress.yaml` 增加控制平面控制台、引擎控制台代理和订单系统选择器
主机。OrbStack 没有云提供商，这些 Ingress 自身不会获得地址，而且 macOS 绑定 80 端口需要
root。因此本地演示安装一个 ingress-nginx controller，并通过一个小型 Docker front door 发布
它的 ClusterIP：

```sh
# 为所有 Ingress 提供一个 class-less controller（含演示命名空间）
kubectl apply -f k8s_control_plane/deploy/ingress-nginx.yaml
kubectl -n ingress-nginx rollout status deploy/ingress-nginx-controller --timeout=180s

# 控制平面控制台、引擎控制台 origin 和订单系统选择器
kubectl apply -f k8s_control_plane/deploy/web-ingress.yaml

# 把 controller 发布到 Mac 的 127.0.0.1:80（Docker 无需 root 即可绑定 80 端口）。
# 脚本会给 ingress-nginx 打上 matching.io/role=gateway 标签，以便渲染出的行情数据和引擎
# NetworkPolicy 接纳该 controller。
./scripts/ingress-frontdoor.sh start

# 控制台、shard 链接和行情数据主机现在通过 OrbStack DNS + front door 解析
curl -s -o /dev/null -w '%{http_code}\n' http://console.match-eu-1.example/
curl -s -o /dev/null -w '%{http_code}\n' http://orders.match-eu-1.example/health
curl -s -o /dev/null -w '%{http_code}\n' http://ws-fx-eu-02.match-eu-1.example/
```

静态 Web 主机：

| 主机 | 提供内容 |
|---|---|
| `console.match-eu-1.example` | 控制平面 GUI、管理器 API 和逐 Pod 引擎控制台代理。 |
| `engine.match-eu-1.example` | 稳定的引擎控制台 origin。根路径重定向到 `console.match-eu-1.example/?view=engine`；在 `http://engine.match-eu-1.example/api/v1/shards/<shard>/processes/<symbol>/pods/<pod>/console/` 打开控制台。 |
| `orders.match-eu-1.example` | 单个无状态订单 BFF API（`/api/v1/*`），在所有订单系统副本间负载均衡。 |
| `users-<n>.orders.match-eu-1.example` | 原 per-shard 主机的迁移别名；指向同一个订单 BFF。 |
| `fast-ws-*.match-eu-1.example`、`ws-fx-eu-02.match-eu-1.example` | 行情数据 fast/终端 WebSocket 主机。 |

演示中管理器和订单主机仍然是明文且无认证。`orders` 主机不需要 user-ID 路由：每个订单系统
实例服务所有用户。基于 `SymbolRoute` leader 路由的公共引擎网关按
`docs/GATEWAY_ROUTING.md` §9 推迟实现。

滚动完成后，每个 Ingress 的 `ADDRESS` 都显示 controller 的 ClusterIP：

```sh
kubectl get ingress -A
```

Front door 保留 `Host` 头、转发 WebSocket upgrade，并向 controller Service 的 ClusterIP 转发，
因此能挺过 controller Pod 重启。controller Service 被重建后（ClusterIP 会变化）需要重新运行
`start`；`status` 检查容器和监听端口，`stop` 删除容器。如果 80 端口已被占用，可传入其他端口：
`./scripts/ingress-frontdoor.sh start 8080`。

最小的 `match-quickstart` 实验室复用同一个 controller，但运行自己的多端口 Docker front door
（`match-quickstart-frontdoor`），监听本机回环端口 8080（终端）、8099（控制平面）和 18081
（订单 BFF）；`scripts/quickstart-orbstack.sh` 根据 `deploy/quickstart/ingress.yaml` 管理它，
并按监听端口重写 `Host`/`Origin`。

Front door 只发布明文 HTTP。本地演示中请保持行情数据服务的 `spec.websocket.tlsSecret` 为空；
否则 ingress-nginx 会把 HTTP 重定向到 HTTPS，而 front door 不发布 443。管理器的 **web ui**
链接使用 `spec.websocket.ingress`（例如 `http://fast-ws-fx-eu-01.match-eu-1.example/`），仅在
未配置 ingress 时退回行情数据 Service 地址。

这只是演示基础设施，不是生产网关：它提供明文 HTTP，没有认证、TLS 终止、速率限制，也没有
针对公共主机的 NetworkPolicy。生产请使用平台 ingress 或网关，并参见 `TODO.md` 中的 P1
公共边缘项目。

### 添加 symbol

通过 GUI 或以下命令向 **supervisor** shard 添加 symbol：

```sh
curl -s -X POST http://console.match-eu-1.example/api/v1/symbols \
  -H 'content-type: application/json' -d '{
  "shard": "fx-sup-01",
  "symbol": {
    "name": "chfusd", "namespace": "",
    "spec": {
      "symbolId": 8,
      "base": { "code": "CHF", "class": "fiat", "decimals": 2 },
      "quote": { "code": "USD", "class": "fiat", "decimals": 2 },
      "priceDecimals": 5, "priceTick": "0.00001", "baseLot": "0.01",
      "feeAssetPolicy": "received", "stp": "off",
      "owner": "fx-team", "generation": 1
    }
  }
}'
```

向非空 **containers** shard 添加会返回 `409 restart_required`；只有在可以接受逐 Pod 滚动时才传
`"allowRestart": true`。管理器分配最小空闲 slot 和 `httpBasePort + slot`；如需不同放置，请
重命名或迁移 symbol。新添加的 symbol 在每个 Pod 都带有其容器之前没有 leader 或就绪副本，因此
operator 在这次添加滚动期间将其排除在 Ready/quorum 门禁之外，并在所有副本健康后 bootstrap
该组。新容器若持续 crash-loop 仍会中止滚动；重试前检查其日志和 shard 的 `Progressing`
condition。

### 停止和启动引擎

```sh
# 优雅停止：保留记录、slot 和 PVC。
curl -s -X POST http://console.match-eu-1.example/api/v1/symbols/chfusd/shutdown \
  -H 'content-type: application/json' -d '{}'

# 从保留数据重新启用；不需要 /init 或 ConfigureSymbol。
curl -s -X POST http://console.match-eu-1.example/api/v1/symbols/chfusd/start \
  -H 'content-type: application/json' -d '{}'
```

管理器把 `SymbolDeployment.spec.desiredState` 和 `SymbolRoute.spec.state` 设置为
`Disabled`/`Active`，并返回运维步骤。Supervisor 模式下只 apply 更新后的 ConfigMap，让
supervisor 启停该子进程而不影响其他 PID：

```sh
SHARD=fx-sup-01
curl -s "http://console.match-eu-1.example/api/v1/shards/$SHARD/manifests?profile=local" > "/tmp/$SHARD-manifests.json"
python3 - "$SHARD" <<'PY'
import json, sys
shard = sys.argv[1]
items = json.load(open(f"/tmp/{shard}-manifests.json"))["items"]
items = [item for item in items if item["kind"] == "ConfigMap"]
json.dump({"apiVersion": "v1", "kind": "List", "items": items},
          open(f"/tmp/{shard}-configmap.json", "w"))
PY
kubectl apply -f "/tmp/$SHARD-configmap.json"
```

等待 supervisor 读取挂载文件（kubelet 传播可能需要约一分钟），并确认只有目标子进程变化：

```sh
for pod in 0 1 2 3; do
  echo "fx-sup-01-$pod"
  kubectl -n match-eu-1 exec "fx-sup-01-$pod" -- curl -s http://127.0.0.1:9090/processes
done
```

`desired` 应只列出活跃子进程；未受影响的子进程保持 PID 不变，`restarts` 保持 `0`。启动后等待
`/ready`、`GET /read symbol_id` 和控制台 cluster 页（4/4 peer）再发布路由。如果数据目录已被
删除，引擎必须重新初始化和配置。

Containers 模式下，其他引擎仍活跃时 `shutdown`/`start` 会返回 `409 restart_required`，除非设置
`allowRestart`。Operator apply 渲染出的 StatefulSet 变更后会逐个滚动 Pod：先替换非运行中的
Pod；删除运行中 Pod 前确认其承载的每个进程仍保有健康多数；只有删除后仍满足 quorum 时才转移
leader。观察 revision 和 operator 动作：

```sh
kubectl -n match-eu-1 get statefulset fx-eu-01 \
  -o jsonpath='{.status.updateRevision} {.status.currentRevision} ready={.status.readyReplicas}{"\n"}'
kubectl -n match-eu-1 get pods -l matching.io/cluster=fx-eu-01 \
  -o custom-columns='NAME:.metadata.name,REV:.metadata.labels.controller-revision-hash,READY:.status.containerStatuses[*].ready'
kubectl -n match-control logs deploy/match-operator --tail=100 | grep -E 'deleted|holding|leadership'
```

即使现有进程低于完整强度，Pending 的新 revision Pod 也会被删除，因为它不承载运行中的引擎，
否则会阻塞 StatefulSet。不要为了腾出容量手动删除健康的旧 Pod；quorum 门禁会等待 Pending Pod
调度成功。引擎作为 PID 1 已处理 SIGTERM，因此终止很快；没有该处理的旧镜像会等满 grace
period。所有 Pod 都是新 revision 且两个容器都 `Ready` 后，operator 只对空 Raft 组执行 `/init`，
否则进程从 PVC 恢复；只有观测配置与期望不同才应用 `ConfigureSymbol`。

Containers shard 中最后一个活跃引擎的停止/启动是零影响的。

### 迁移 symbol 并回滚

`POST /api/v1/symbols/{name}/migrate` 在目标 shard 创建带非重叠 `raftIdOffset` 的 shadow
`SymbolDeployment`，不会立即移动路由。Operator 随后把 shadow 的 Raft ID 作为 learner 加入源
leader，等待追平，切换 membership 和路由，激活目标并将源置为 `Draining`。观察：

```sh
kubectl -n match-eu-1 get symboldeployment -o custom-columns='NAME:.metadata.name,STATE:.spec.desiredState,OFFSET:.spec.raftIdOffset,PHASE:.status.phase,LEADER:.status.leaderPod'
kubectl -n match-eu-1 get symbolroute <symbol> -o jsonpath='{.status.phase} {.spec.activeDeploymentRef} {.status.leaderAddr}{"\n"}'
kubectl -n match-control logs deploy/match-operator --tail=100 | grep -E 'migration|learner|membership|cutover|rollback'
```

在删除源 PVC 之前回滚：

```sh
kubectl -n match-eu-1 patch symbolroute <symbol> --type=merge -p '{"spec":{"state":"Rollback"}}'
```

Operator 会把源 voter 重新作为 learner 加入目标 leader，追平后切回路由、重新激活源并禁用目标。
源 PVC 是回滚路径保留的数据副本。

### 兼容版本镜像升级

在管理器 **upgrade** 页使用 **Upgrade**，或直接调用 API，把新镜像和 release 写入单个
`SymbolShard`。滚动由 operator 执行，不要直接 patch StatefulSet。**preview plan** 页是只读的，
默认展示实时观测：Pod/leader、运行中的镜像、引擎探测 ready/config/voters 状态、行情数据 `/ready`
symbol feed 和最新备份时间戳。合成场景是次级模拟器，会标记为 `simulated`。**Dry-run change
diff** 显示候选 CR 与 manifest diff 以及变更后的 live plan，但不应用任何内容；对应 API 为
`POST /api/v1/dry-run`（`kind`、`name`、`action`、候选 spec/patch/image 或 replicas）。

**Target image** 下拉框列出 Kubernetes 节点已缓存（`Node.status.images`）以及正在运行的引擎
Pod 使用的引擎镜像，显示 tag、短 digest、`● running here` 和 `◆ configured` 标记；选择后自动
填入 digest 固定的引用。未缓存的镜像仍可在折叠的 **Custom image reference** 中手动输入。
`GET /api/v1/images?shard=<name>` 返回同一份清单；管理器无法 list 节点或 Pod 时退回目录中的
镜像引用并返回 `warning`。管理器只读节点和带引擎标签的 Pod（`deploy/rbac.yaml`），不会修改
工作负载。

```sh
curl -s -X POST http://console.match-eu-1.example/api/v1/shards/fx-eu-01/upgrade \
  -H 'content-type: application/json' \
  -d '{"image":"matchengine-raft@sha256:<digest>",
       "release":{"wireVersion":7,"snapshotVersion":11,"mixedVersionSafe":false}}'
```

镜像必须使用 digest 固定。若 shard 已经是该镜像和 release，返回 `changed:false`。以下情况不会
写入：

- 目标 release 与当前 `spec.release` 不兼容（`409 release_incompatible`）；
- shard 内有 `SymbolDeployment` 单独固定了 `spec.image`（`409 deployment_image_override`）；
- shard 处于 paused（`409 shard_paused`），或修改后的目录校验失败（`422`）。

写入成功后观察进度和安全门：

```sh
kubectl -n match-eu-1 get symbolshard fx-eu-01 \
  -o jsonpath='{.status.phase}{" "}{.status.rollout}{"\n"}'
kubectl -n match-eu-1 get symbolshard fx-eu-01 \
  -o jsonpath='{.status.releaseBlock}{" | "}{.status.capacityBlock}{"\n"}'
kubectl -n match-eu-1 get pods -l matching.io/cluster=fx-eu-01 \
  -o custom-columns='NAME:.metadata.name,IMAGE:.spec.containers[0].image,READY:.status.containerStatuses[*].ready'
```

Operator 先 apply 新模板，再逐个替换 Pod；只有删除后仍满足 quorum 时才转移 leader，并等待替换
Pod 上所有活跃引擎。它还会等待正在终止的 Pod 完成终止且其替换 Pod 变为 `Ready` 后才删除下一个
过期 Pod，因此终止中的 Pod 不会被算作备用 quorum。滚动触发条件是 Pod revision/镜像比较，而
不是 `status.currentRevision`：在 `updateStrategy: OnDelete` 下，StatefulSet controller 可能
短暂报告 `currentRevision` 等于 `updateRevision`，而所有 Pod 仍运行旧模板。替换期间 shard
报告 `phase: Progressing`；所有 Pod 更新且就绪后回到 `Ready` 和 `Progressing=False/Settled`。
被阻止的滚动不会触碰 Pod：`ReleaseCompatible=False` 表示 live Pod 上报的 wire/snapshot release
与目标不同，`CapacityAvailable=False` 表示渲染后的 requests 放不下节点。修正元数据或释放容量
后，下一次 reconcile 自动重试。同版本滚动和同版本镜像变更不会被阻止。

### 不兼容镜像升级（stop-the-world）

当镜像变更跨越 wire 或 snapshot 版本时，operator **不会**滚动 Pod，而是写入
`SymbolShard.status.releaseBlock`（`reason: stop_the_world_required`，或
`release_metadata_missing`/`mixed_release`）并保持 `ReleaseCompatible=False`。不要在旧/新版本
混合时手动删除 Pod。对于在 release 注解出现前接管的集群，应先用相同镜像和新模板做一次
metadata-only 滚动，让 Pod 记录其 wire/snapshot 版本，然后再修改镜像/release。

1. 备份 CR 目录，并对该 shard 的四个 PVC 做 volume-group 快照。
2. 在网关禁用受影响的 `SymbolRoute`。停止 shard 内所有 symbol，或在禁用路由后把
   StatefulSet 缩到 0，确保没有旧版本进程继续运行。Containers 模式 shard 会随最后一个活跃
   symbol 被 prune；supervisor 模式 shard 会保留 supervisor Pod，因此需要显式把该 StatefulSet
   缩到 0。在切换窗口把 operator 缩到 0 可避免它 reconcile 半停止的集群；启动 symbol 前恢复。
3. 同时 patch `SymbolShard` 上的 `spec.image` 和 `spec.release`：
   ```sh
   kubectl -n match-eu-1 patch symbolshard <shard> --type=merge \
     -p '{"spec":{"image":"<new-image>@sha256:<digest>","release":{"wireVersion":8,"snapshotVersion":12,"mixedVersionSafe":false}}}'
   ```
4. 重新创建 StatefulSet（或启动 symbol），让所有 Pod 直接以新 release 启动。引擎会从自己的
   WAL/snapshot 恢复并重新加入同一个四 voter 组。
5. 验证 `/ready`、leader、applied index 和订单簿，然后重新启用路由。

当下一次 reconcile 看到一致的 release 且没有待处理镜像变更时，阻断会自动清除。
`mixedVersionSafe` 只能在目标镜像明确支持混合版本时使用，不能用它绕过真实的格式变更。

### Operator 验收脚本

`scripts/operator-acceptance.sh` 是可重复的控制平面端到端检查。它在 `match-eu-1` 中创建自己的
`acc-*` shard，驱动管理器 API 并验证真实 Kubernetes 对象和引擎 API；它从不信任管理器的模拟
观测，也从不触碰演示集群。除非传入 `--keep`，退出时会删除它创建的所有内容。

```sh
# 完整矩阵（在单节点 OrbStack 集群上约 15 分钟）。
./scripts/operator-acceptance.sh

# 一个或多个 phase。
./scripts/operator-acceptance.sh run --phases containers,leader,roll
./scripts/operator-acceptance.sh run --phases supervisor --keep
# 直接 NATS 行情数据（约 5 分钟；需要三 Pod 的 deploy/nats.yaml）。
./scripts/operator-acceptance.sh run --phases containers,nats

# 针对现有 shard（containers、supervisor、reserved）的只读模板检查，
# 外加订单系统 Deployment/HPA。
./scripts/operator-acceptance.sh render

# 清理验收 CR、工作负载和保留的 PVC。
./scripts/operator-acceptance.sh cleanup
```

验收脚本把验收进程限制为 32Mi/25m，使矩阵能放进单节点实验集群并位于演示集群旁边；上限保持
512Mi/500m。清理还会删除管理器为每个现有 MarketDataService 添加的验收 feed group。NATS
phase 通过 Service port-forward 做 HTTP 检查，因此可用于不含 `curl` 的 distroless/历史镜像。
`.github/workflows/operator-acceptance.yml` 每晚在自托管 OrbStack runner 上运行 `render` 和
完整矩阵。

各 phase 及证明内容：

| Phase | 证明内容 |
|---|---|
| `containers` | Reserved 与 containers 渲染出的对象形状（StatefulSet、headless service、PDB、NetworkPolicy、ConfigMap）、Pod FQDN 绑定/端口/ID offset、readiness、`/health`、`/read` 和首次 `/write`。 |
| `leader` | 控制台转移动作把 leadership 移到指定 voter；每个节点都报告新 leader；新 leader 上序列号和订单簿一致。 |
| `roll` | 来自 `/api/v1/images?shard=` 的 digest 固定引用会滚动每个 Pod；替换逐个进行，就绪 Pod 从不低于 quorum，管理器报告 0/33/66/100，operator 每个 Pod 记录一次删除并在需要时转移 leadership；回滚到 tag 重复检查。订单簿在两次滚动中都保留。 |
| `stopstart` | Shutdown 禁用路由，移除 StatefulSet 和 Pod 但保留 PVC（UID 不变）；start 从相同 PVC 重建 StatefulSet，序列号/订单簿保留。 |
| `supervisor` | Supervisor ConfigMap/`--max-processes` 模板；添加第二个 symbol 更新 `processes.json` 并启动子进程而不重启第一个（PID 连续）；停止/重启第二个子进程时第一个继续服务；第二个子进程恢复其保留订单。 |
| `reserved` | Reserved supervisor shard 只渲染 ConfigMap/PDB/NetworkPolicy，报告 `Reserved`，不创建 StatefulSet/Service/Pod/PVC，drop 时 `mode: reserved`、无 `pvcs`、无存储保留步骤。 |
| `migration` | Shadow deployment 使用 `raftIdOffset = source offset + replicas`；路由依次经过 `Shadow → Cutover → Active`，源进入 Draining，目标服务相同序列号/订单簿并接受新写入；patch `state: Rollback` 恢复源 voter、两笔订单和 cutover 后写入，并禁用目标。 |
| `adoption` | Operator 缩到 0 时手动 apply 渲染出的 manifests；把 operator 扩容后，它会 bootstrap 该组而不重建 StatefulSet、PVC 或 Pod（比较 UID），且引擎可用。 |
| `nats` | 需要三 Pod NATS StatefulSet；创建仅用于验收的 `MarketDataService`（`transport.mode: nats`），证明 shard 滚动到 `--market-data-nats-*`、规范 subject `md.<cell>.<feed-group>` 且 sink=`nats`、服务 FeedReady 且 `/ready` 200，重启行情 Pod，然后逐个使原始 NATS Pod 故障一次，证明源 generation/snapshot/readiness 恢复。 |

`render` 还会断言订单系统渲染结果：整个 `OrderSystem` 对应一个 Deployment/Service/PDB/HPA，
一个 base-host Ingress 加逐 shard 别名 Ingress，HPA 最小值 1 且 CPU 目标 70%，`maxUnavailable: 0`
加一个 surge Pod，并且渲染出的 Deployment 中没有 `spec.replicas`（由 HPA 拥有）。它也会检查
live HPA 保持 1 副本下限。

如果管理器尚不可达，脚本会在 `18099` 启动管理器 port-forward；可用 `--manager URL`、
`--namespace`、`--control-namespace`、`--operator`、`--prefix`、`--base-port`、`--image`、
`--marketdata-image`、`--nats-url`、`--timeout` 和 `--roll-timeout` 指向其他环境。`--phases`
接受 `containers,leader,roll,stopstart,supervisor,reserved,migration,adoption,nats`。默认 symbol
ID 为 91-95，默认端口从 26201 开始，避免与演示集群冲突；`nats` 服务的 WebSocket 端口使用
`<base-port>+500`。默认引擎镜像是 `matchengine-raft:k8s-nats-arm64-v1`，默认行情数据镜像是
`matchengine-marketdata:aeron-arm64-v7`。

`cleanup` 删除所有 `acc-*` shard、deployment、route、symbol、`MarketDataService`、工作负载和
保留 PVC。本地 operator 以 `--retention-seconds 0` 运行，因此孤儿 PVC 会被标记为 `manual` 而
不会自动删除；脚本会显式删除带验收标签的 PVC。

Supervisor phase 依赖 kubelet ConfigMap 传播（每次投影卷更新约一分钟），每次镜像滚动还要等待
终止 Pod 的 grace period，因此完整运行约 15 分钟。脚本不依赖 metrics-server；HPA CPU 扩缩容在
安装 `deploy/metrics-server.yaml` 后通过 `kubectl get hpa -n match-eu-1` 单独验证（见
[`docs/OBSERVABILITY.md`](../OBSERVABILITY.md)），CSI volume snapshot 仍是单独的验证项。

OrbStack 演示上的最新运行：原有 8 个 phase 在 `operator-v78` 上 889 秒通过（2026-11-17），
两个滚动方向都包含 0→1→2→3 Pod 替换进度和 0/33/66/100 管理器百分比，adoption 期间
StatefulSet/PVC/Pod UID 不变。新的 `containers,nats` 组合在 `operator-v82` 上 248 秒通过
（2026-11-18），包含行情 Pod 重启和重新订阅。

### 行情数据服务

`MarketDataService` 是独立的期望状态 CRD，用于独立的 WebSocket 分发层。Operator 渲染
Deployment/Service/PDB/NetworkPolicy/ConfigMap，在设置 `websocket.ingress` 时渲染 Ingress，
并渲染最小 1 副本的 HPA。Profile A（直接 Aeron 组播）和 Profile N（直接 NATS）均已渲染。
shard 本地服务设置 `websocket.fastOnly: true`，只提供 `/ws/<symbol>@<stream>`；全局服务为每个
shard 声明一个带独立 `channel` 的 `feedGroup`，并保留终端 `/ws` 和 `/stream?streams=...` 路由。

`MarketDataService` 跟随每个 symbol 的生命周期。通过管理器停止 symbol
（`POST /api/v1/symbols/{name}/shutdown`）会把它从每个声明它的服务中移除，包括渲染后的 args、
ConfigMap 和逐 symbol 状态；其余 feed 保持 Ready，所有 symbol 都停止的服务会缩到 0。
`POST /api/v1/symbols/{name}/start` 会重新添加 symbol 并把服务重新拉起。

```sh
curl -s -X POST http://console.match-eu-1.example/api/v1/market-data-services \
  -H 'content-type: application/json' -d '{
    "name": "me-btcusdt-marketdata",
    "spec": {
      "cell": "eu-1",
      "image": "registry.example.com/matchengine-marketdata@sha256:...",
      "replicas": 2,
      "feedGroups": [{"name": "btc", "symbols": ["btcusdt"], "streamBase": 2001}],
      "transport": {
        "mode": "multicast",
        "channel": "aeron:udp?endpoint=239.1.2.51:24001|interface={pod_ip}|ttl=1"
      },
      "websocket": {"port": 24800, "fastOnly": true,
        "ingress": "fast-ws-me-btcusdt.match-eu-1.example"}
    }
  }'
kubectl -n match-eu-1 get deploy,svc,pdb,networkpolicy | grep marketdata
kubectl -n match-eu-1 get marketdataservice me-btcusdt-marketdata \
  -o jsonpath='{.status.phase} {.status.readyReplicas}/{.status.replicas}{"\n"}'
curl -s http://console.match-eu-1.example/api/v1/market-data-services/me-btcusdt-marketdata/manifests

# 无状态镜像更新：写入期望状态，随后由 operator 滚动 Deployment。
curl -s -X POST http://console.match-eu-1.example/api/v1/market-data-services/me-btcusdt-marketdata/upgrade \
  -H 'content-type: application/json' -d '{
    "image": "registry.example.com/matchengine-marketdata@sha256:...",
    "release": {"wireVersion": 7, "snapshotVersion": 11, "mixedVersionSafe": false}
  }'
curl -s 'http://console.match-eu-1.example/api/v1/images?marketDataService=me-btcusdt-marketdata'
```

升级端点会拒绝 paused 服务以及与源 shard wire 版本不同的 release。`release` 可选；省略时保留
当前 release，只改镜像。GUI 的 **market data** 视图在其 terminal 和 fast 子页中提供相同操作。

状态 conditions：`Available`、`FeedReady`、`ImagePinned` 和 `ReleaseCompatible`。处于
`Degraded` 且 `FeedNotReady` 的服务正在运行，但还没有看到某个 symbol 的 snapshot/heartbeat；
检查引擎的 `--market-data-aeron-*` 参数、组播地址是否正确、`|ttl=1` 以及 CNI 的组播转发。对于
containers 模式 shard，当 `MarketDataService` 引用该 symbol 时渲染器会自动添加这些参数；镜像
需要使用 `--build-arg CARGO_FEATURES=market-data-aeron` 构建，并挂载可写的 `/dev/shm`（渲染器
会添加 memory emptyDir）。Supervisor 子进程通过 `processes.json` 获得相同参数。渲染器保留引擎
发布端 `interface={pod_ip}`，并在行情订阅端参数中去掉它，使同一节点上的多个 Pod 可以订阅同一
组。`Failed` 表示渲染器拒绝了期望状态（未知 symbol/deployment、wire 版本不匹配或尚未实现的
逐 Pod 桥接）——查看 operator 日志。

#### Profile N：在 OrbStack 上使用直接 NATS

当 Pod 组播不可用或实验室切换 Aeron 订阅端镜像时，把 `MarketDataService` 切换为直接 NATS 而
非 Aeron。NATS 是带逐 Pod PVC 的三 Pod StatefulSet（Core + 复制 JetStream）；`nats` ClusterIP
属于共享基础设施，不属于该服务：

```sh
kubectl -n match-eu-1 delete deployment/nats --ignore-not-found
kubectl apply -f k8s_control_plane/deploy/nats.yaml
kubectl -n match-eu-1 rollout status statefulset/nats
```

用 NATS feature 构建引擎（如果其他服务仍使用组播，保留 `market-data-aeron`），行情镜像照常构建：

```sh
docker build --platform linux/arm64 -f match_engine/docker/k8s.Dockerfile \
  --build-arg CARGO_FEATURES="market-data-nats market-data-aeron" \
  -t matchengine-raft:k8s-nats-arm64-v1 .
docker build --platform linux/arm64 -f market_data_system/docker/k8s.Dockerfile \
  -t matchengine-marketdata:aeron-arm64-v7 .
```

OrbStack 实验室使用本地镜像 tag。如果节点触发 `DiskPressure`，kubelet 的镜像 GC 可能删除当前
未被容器使用的 tag；由于没有可拉取的镜像仓库，Pod 随后会进入 `ImagePullBackOff`。请保持
`docker system df` 和节点 ephemeral-storage 余量健康（清理构建缓存和旧 tag），或在大规模滚动
前把镜像推送到本地镜像仓库。

切换 CR（NATS 模式下渲染器忽略每组 `channel`）：

```sh
kubectl -n match-eu-1 patch marketdataservice global-marketdata --type merge -p '{
  "spec": {
    "image": "matchengine-marketdata:aeron-arm64-v7",
    "transport": {
      "mode": "nats",
      "natsUrl": "nats://nats.match-eu-1.svc.cluster.local:4222"
    }
  }
}'
```

引擎发布 `md.<cell>.<feed-group>.<stream_id>`；渲染器从覆盖该 symbol 的最小服务推导规范
`feed-group`，因此 fast 服务和全局服务即使本地组名不同也会订阅同一 subject。
`transport.subjectPrefix` 可覆盖默认的 `md` 根。Snapshot 请求使用
`<prefix>.snapshot.request`；reset snapshot 仍能覆盖晚到或重连的订阅者，因此 Core NATS 的
at-most-once 足够。实验服务器是明文且无认证的：生产前请添加 TLS、凭据、多节点 NATS 集群和
（可选的）JetStream 保留。

不要把行情层指向引擎的 WAL/snapshot PVC，也不要把 feed 负载放进 CRD。

### 订单系统

`OrderSystem` 是用于无状态订单录入 BFF 的独立 CRD。`spec.shards` 以容量/部署元数据的形式记录
闭区间数字用户范围；`spec.targets` 列出引擎 symbol，渲染出的单个 BFF 服务所有用户和所有
target。渲染器生成一个 ConfigMap 加一个 Deployment/Service/PDB/HPA，以及一个 base-host
Ingress 和逐 shard 别名 Ingress；引擎 HTTP 地址由 symbol deployment 的 pod-0 headless DNS
推导。

```sh
curl -s -X POST http://console.match-eu-1.example/api/v1/order-systems   -H 'content-type: application/json' -d '{
    "name": "orders",
    "spec": {
      "cell": "eu-1",
      "image": "matchengine-order-system:arm64-v37",
      "replicas": 1,
      "autoscaling": {"minReplicas": 1, "maxReplicas": 2, "targetCpuUtilization": 70},
      "port": 24300,
      "targets": [
        {"symbol": "gbpusd", "label": "GBP/USD"},
        {"symbol": "btcusdt", "label": "BTC/USDT"}
      ],
      "shards": [
        {"name": "users-0", "userIdMin": 0, "userIdMax": 499},
        {"name": "users-1", "userIdMin": 500, "userIdMax": 999}
      ],
      "ingress": "orders.match-eu-1.example"
    }
  }'
kubectl -n match-eu-1 get deploy,svc,pdb,hpa,ingress -l matching.io/order-system=orders
```

HPA 下限始终是 1 副本；`maxReplicas: 0` 时会根据 `spec.replicas` 推导上限。运行中的
Deployment 省略 `spec.replicas`，由 HPA 拥有副本数；paused 系统会缩到 0 并删除其 HPA。CPU
目标由 `deploy/metrics-server.yaml` 解析；应用后 HPA 会显示 `cpu: N%/70%` 而不是 `<unknown>`
并开始扩缩容。metrics-server、Prometheus、Grafana 和 Loki 的安装与验证步骤见
[`docs/OBSERVABILITY.md`](../OBSERVABILITY.md)。

滚动新的无状态镜像，不触碰 Raft：

```sh
curl -s 'http://console.match-eu-1.example/api/v1/images?orderSystem=orders'
curl -s -X POST http://console.match-eu-1.example/api/v1/order-systems/orders/upgrade \
  -H 'content-type: application/json' -d '{"image":"matchengine-order-system:arm64-v37"}'
kubectl -n match-eu-1 rollout status deploy/orders
```

GUI 的 **upgrade** 动作会打开由 `GET /api/v1/images?orderSystem={name}` 支持的镜像选择器：列出
节点缓存镜像、订单系统 Pod 中运行的镜像、订单系统仓库的目录引用，并提供自定义 digest 固定
字段。

单个无状态 Deployment 以 `maxUnavailable: 0` 和 `maxSurge: 1` 滚动，没有 quorum 或 leader
转移门禁。每个实例都服务所有用户——BFF 不再强制用户范围——并在新订单上设置 `owner_id`。
base host `http://<spec.ingress>` 提供唯一的订单 BFF API（配置 `tlsSecret` 时为 `https`；原
`users-<n>.<ingress>` 主机保留为别名）。管理器的 **order systems** 页列出容量范围、target、
HPA 边界、readiness 和 BFF base URL，并提供 **upgrade** 动作。订单录入在交易终端中完成；
管理器既不渲染交易票据也不代理订单，也不需要 user-ID 路由网关。要让这些主机在本地演示中加载，
请安装[访问演示 Ingress 主机](#访问演示-ingress-主机)中描述的 ingress controller 和 front
door；例如请求 `http://orders.match-eu-1.example/api/v1/backends`。如果未安装 ingress，
port-forward `orders` Service 并使用 `/api/v1/*`。

要获得 Binance 风格的全屏体验，可部署 React 交易终端（`trading_terminal/`，见其 README）：
`kubectl apply -f k8s_control_plane/deploy/terminal.yaml`，然后打开
`http://terminal.match-eu-1.example/`。它提供带累计深度柱的订单簿、成交带、K 线图、下单票据
（限价/市价、TIF、post-only、冰山、止损触发、冻结估算）、可撤单/改单的当前委托以及成交记录。
它是纯前端项目，同源代理全局行情 feed 和订单系统 BFF，从不直接访问引擎。

### 账本与现货强制执行

v1 账本是由 `LedgerService` CRD 管理的一个 Raft cell。OrbStack 实验室 CR 是
`k8s_control_plane/deploy/ledger-service.yaml`：三个 `ledger-ha` voter，API 7100 / Raft 7101 /
status 7102；每个 `spec.targets` 条目一个 ingestor，通过 `<shard>-leader` 的
`EventService.StreamEvents` 以 `--start-at-tail` 读取；另有一个 dispatcher。Operator 渲染
StatefulSet、Service、PDB、NetworkPolicy 和 worker，并逐个滚动过期 voter（先 follower）。
Dispatcher 用短期 leader-only lease 认领记录（`--worker-id`、`--lease-ms`）；副本可扩缩，过期
或失败的认领会用相同的确定性引擎 id 重试。每个 ingestor target 受 Lease 保护：operator 为每个
target 渲染一个 `coordination.k8s.io/v1` Lease（`<cell>-ingestor-<target>`）、每 cell 一套
ServiceAccount/Role/RoleBinding，以及每个 target Deployment 一个 HPA。HPA 拥有 Deployment 的
副本数（`minReplicas: 1`，`maxReplicas` 来自 `workers.ingestorMaxReplicas`，默认 3；CPU 目标
`workers.ingestorCpuPercent`，默认 70）。Lease 持有者读取页并推进游标；备用副本记录
`lease held by another worker; paused`，在 lease 过期或释放后接管。检查持有者和 HPA：

```sh
kubectl -n match-eu-1 get leases | grep ledger-ha-ingestor
kubectl -n match-eu-1 get hpa | grep ledger-ha-ingestor
```

CPU 驱动的扩缩容演练会提高 HPA 上限，在持有者中制造 CPU 负载，运行结算 workload/cross，检查
lease 持有者/游标/零和，并恢复原始 max。渲染器为每个 ingestor 设置
`--status-addr 0.0.0.0:<apiPort+3>`（实验中为 7103），带 `prometheus.io/scrape` 注解和可观测性
NetworkPolicy 规则，使 `match-ledger` Prometheus job 同时抓取 voter 和 worker。Ingestor
`/metrics` 暴露 `ledger_ingest_*`（重试/宽限、close-only latch、停顿/日志抑制/恢复、备用轮询、
游标滞后和 lease 持有）。重复的 `ledger ingest stalled` 警告会按
`--stall-log-interval-ms`（默认 30 秒）去重为一条，并附带被抑制的数量。对 quickstart 现货
cell：

```sh
NAMESPACE=match-quickstart LEDGER_SERVICE=quick-spot-ledger TARGET=1 \
TARGET_NAME=gbpusd BFF_SERVICE=quick-orders ENGINE_POD=quick-spot-2 \
PRICE=1.25 SPREAD=0.01 STEP=0.01 SIZE=1 ./scripts/ledger-hpa-drill.sh
```

OrbStack 实验室还会为节点/Pod CIDR 应用 `ledger-ha-lab.yaml`；基础策略没有宽泛的节点 CIDR。
`ledger-ha.yaml` 仍作为静态 bootstrap/回退保留，绝不能在已由 `LedgerService` CR 管理的 cell 上
应用。原来的单 voter `ledger.yaml` cell 已移除。从仓库根目录构建镜像（该 crate 通过 path 依赖
`match_engine`）；每次重建都要提升 tag，因为 Pod 使用 `imagePullPolicy: IfNotPresent`：

```sh
docker build --platform linux/arm64 -f ledger/docker/k8s.Dockerfile -t matchengine-ledger:arm64-v44 .
kubectl apply -f k8s_control_plane/deploy/ledger-ha-lab.yaml
kubectl apply -f k8s_control_plane/deploy/ledger-service.yaml
kubectl -n match-eu-1 get ledgerservice ledger-ha
# Operator 会 apply manifests，并一次删除一个过期 voter。
```

强制执行按 `OrderSystem` target 逐个 opt-in。`ledgerAddr` 是账本 Service DNS 名，`ledgerTarget`
是 BFF、ingestor 和 dispatcher 使用的稳定 target id：

```sh
kubectl -n match-eu-1 get ordersystem orders -o jsonpath='{.spec.targets}' | jq .
kubectl -n match-eu-1 patch ordersystem orders --type=json -p '[
  {"op":"replace","path":"/spec/targets","value":[
    {"symbol":"eurusd","label":"EUR/USD","product":"spot"},
    {"symbol":"btcusdt","label":"BTC/USDT","product":"spot",
     "ledgerAddr":"ledger-ha.match-eu-1.svc.cluster.local:7100","ledgerTarget":11}
  ]}]'
```

渲染器会把两个字段复制进 `targets.json`，并拒绝只设置一半的组合、重复的
`(ledgerAddr, ledgerTarget)` 或非 spot product。没有 `ledgerAddr` 的 target 保持仅引擎路径，因此
可以逐个 symbol 推出强制执行。被强制的 target 必须位于 **dedicated** shard 上：只有 dedicated
shard 会渲染 `<shard>-leader` Service，而该 Service 现在还暴露 ingestor 和 dispatcher 使用的
gRPC 监听端口（`httpPort + 1000`）。在 BFF/dispatcher 迁移完成后，对这些 shard 设置
`spec.httpWrites: false`；operator 会渲染 `MATCHENGINE_HTTP_WRITES=0`，使引擎 JSON `/write`
路径返回 `403`，但 `ConfigureSymbol` 仍可用。Ingestor 启动时的 gRPC `EventsStatus` 查询会以
100 ms → 2 s 退避重试（`--events-status-timeout-ms`，默认 10000），因此选举期间重启的 worker
不会直接退出。

交易前先写入余额种子。资产 id 是 `blake3(code)[..4]` 小端序，由 BFF 和 CLI 共享，因此
`--asset BTC` 与 BFF 的 `asset_ids` 一致：

```sh
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 \
  seed --users 0-2 --fund BTC=10 --fund USDT=1000000 \
  --fund GBP=1000000 --fund USD=1000000 --fund EUR=1000000 \
  --fund NZD=1000000 --fund CHF=1000000
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 account --user 0 --asset USDT
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 cursor --target 13 --engine-id 0
```

实验为每个 desk symbol 分配一个 target：11 btcusdt、12 eurusd、13 gbpusd、14 eurgbp、15 nzdusd
和 16 eurchf。六个 target 都启用账本强制执行（`OrderSystem.spec.requireLedger: true`），共享
用户/资产余额。在 pre-intent 订单簿上启用 target 前，需要先清除旧订单：

```sh
python3 scripts/cancel-engine-orders.py \
  --kube-exec fx-eu-01-1:eurusd:192.168.194.16:21001 \
  --kube-exec fx-eu-01-1:gbpusd:192.168.194.16:21002 \
  --kube-exec fx-sup-01-1:supervisor:192.168.194.22:21101
```

请使用 `--kube-exec`（或把 ingestor 指向 leader Service），因为引擎容器把 HTTP 绑定到 Pod IP，
直接 `kubectl port-forward pod/...` 会到达回环地址并被拒绝。

### 账本控制台

账本的可选状态监听器在 OrbStack 实验室中提供
`http://ledger.match-eu-1.example/console/`（Ingress -> 固定的 `ledger-ha-console` Service ->
pod 0，状态端口 7102）。没有 Ingress 时，把本地端口固定到同一个 Service：

```sh
kubectl -n match-eu-1 port-forward svc/ledger-ha-console 7102:7102
# open http://127.0.0.1:7102/console/
```

除刻意执行的动作外，控制台是只读的：转移 leadership（转发给当前 leader）、本地快照、本地日志
清理、订单序列 rebind、释放账本 hold 以及关闭/打开 target。Rebind 只用于修复丢失/迁移的引擎
序列，release 只在引擎订单已经不存在时使用；两者都记录在进程内存审计日志中且不复制。账本
CRD 由 `spec.consoleHost` 渲染 Ingress；把它指向任何能解析到 ingress controller 的主机即可。

### 游标过期、close-only 与隔离 outbox

当 ingestor 遇到致命分页错误（游标过期、溢出、无效事件或意外账本响应）时，它会停止推进，并
为该 target 写入一个复制的 close-only 门禁。未知的 fill 序列会先重试 5 秒 bind 宽限期，因为
dispatcher（或 inline 迁移路径）会在引擎写入后立即以独立的账本条目绑定引擎序列；只有宽限期
后仍为未绑定的 fill 才是致命的。Dispatcher 会每隔 `--retention-interval-ms`（默认 5 秒）独立
检查每个游标是否仍在引擎窗口内，因此停止的 ingestor 不会让 target 一直开放。此后新的
`PlaceIntent`/`AmendIntent` 调用会以 `ledger_rejected: target_closed` 失败；撤单仍可工作。
未绑定的生命周期事件（`Rested`、`Triggered`、`Rejected`、`Cancelled`、`Expired`、`Amended`）
会被忽略；只有未绑定序列的 fill 会阻塞。检查门禁和缺口：

```sh
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 cursor --target 13 --engine-id 0
kubectl -n match-eu-1 exec ledger-ha-0 -- curl -s localhost:7102/metrics | \
  grep -E 'ledger_outbox_(pending|quarantined|oldest_lag_seqs)'
kubectl -n match-eu-1 get pods -l app.kubernetes.io/name=ledger -o wide
```

在缺失范围对账完成前，**不要**重置游标或重新打开 target。引擎事件窗口（`--max-events`，
262,144）已经驱逐了那些事件，因此从最老的保留事件重放会静默漏掉 fill。应先停止 writer，对比
引擎订单簿与账本 intent/hold，用控制台 `rebind` 动作修复缺失序列，并释放或拒绝引擎上不存在的
intent。然后重新打开并确认游标推进：

```sh
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 open-target --target 13
```

快速连续的 amend 会被安全排序（#45g）：`ConfirmAmend` 是幂等的，只有当引擎的 `Amended` 事件
与其条款匹配时 ingestor 才确认待处理 amend。当 dispatcher/BFF 已确认该 amend 或更晚的 amend
时，ingestor 把事件视为已应用，并且仍会绑定引擎身份变化；它不再发出 `amend_mismatch` 或关闭
target。replay driver 每次 amend 后的 0.6 秒暂停不再是必需的（保留也无害）。

Dispatcher 的 Pending Submit 若落后超过 `--quarantine-after-seqs`（默认 100,000）个序列，
会先向引擎查询其保留的 `submission:<intent-key>` 记录。如果引擎仍有该记录，dispatcher 会自动
绑定原始序列。只有明确缺失才会被 quarantine；此时订单显示 `state: unknown`，outbox 状态为
`quarantined`，并保留 hold。检查引擎订单簿后，可以 `rebind` 该 intent 到引擎序列，或
`cancel-intent` 释放 hold。Quarantine 是针对超出引擎有界提交窗口的终态记录的 fail-closed
边界，不是自动 resync。

对于积压的 **unbound Submit** quarantine，在确认引擎确实没有这些记录后，可使用 leader 控制台
动作；它会按 128 条命令一批拒绝最多 `maxOrders`（1..=10,000）条记录，释放 hold，并让终态
保留上限清理被拒绝的 intent：

```sh
status=http://ledger-ha-0.ledger-ha-headless.match-eu-1.svc.cluster.local:7102
while true; do
  out=$(curl -sS -X POST "$status/console/api/ledger/prune-quarantined" \
    -H 'Content-Type: application/json' -H 'X-Console-Action: 1' \
    -d '{"engineAbsent":true,"maxOrders":10000}')
  echo "$out"
  echo "$out" | grep -q '"remainingUnbound":0' && break
done
```

`ledger_outbox_quarantined_unbound`/`_bound` 追踪进度。Bound Submit/Cancel/Amend quarantine 会被
刻意保留：引擎可能仍持有订单，因此它们仍需要逐单 `rebind`/`cancel-intent` 对账后才能重新
打开 target。

`seed` 会先读取每个账户，只存入差额，因此重复运行会收敛。第一笔强制订单成交后，游标必须推进
到 ingestor 启动时的尾部之后。`POST /api/v1/orders` 返回 `202` 表示 intent 已提交，但引擎
结果未知；轮询 `Location` 头（`GET /api/v1/orders/{intent_id}?target=<target>`），直到报告
`open`、`partially_filled`、`filled` 或 `cancelled`。

BFF 对所有带 `ledgerAddr` 的 target 使用 ledger-only 入口：它绝不亲自向引擎提交订单，
dispatcher 是唯一的引擎写入者。`--order-entry inline` 是迁移回退。通过借用的、无签名的
Binance 风格 `/api/v3/*` 子集（`order`、`openOrders`、`account`、`exchangeInfo`、`time`）也可
执行相同变更；演示账户通过 `userId` 选择，不检查 HMAC 签名。它不调用 Binance，也不使用
Binance 凭据。按 `origClientOrderId` 查询和撤单会用同一 client key 推导账本 intent：

```sh
curl -s -X POST http://127.0.0.1:24300/api/v3/order \
  -d 'symbol=BTCUSDT&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=100&newClientOrderId=demo-1&userId=7'
curl -s 'http://127.0.0.1:24300/api/v3/order?symbol=BTCUSDT&origClientOrderId=demo-1&userId=7'
curl -s -X DELETE 'http://127.0.0.1:24300/api/v3/order?symbol=BTCUSDT&origClientOrderId=demo-1&userId=7'
```

### 事件归档与账本 resync

`events_bridge` 归档是游标超出引擎保留事件窗口时的带外修复来源。Manifest 为每个引擎 target
（11–16）部署一个归档实例，各自拥有 PVC、游标和 append-only JSONL 文件：

```sh
docker build --platform linux/arm64 \
  -f match_engine/docker/events_bridge.Dockerfile \
  -t matchengine-events-bridge:arm64-v2 .
kubectl apply -f k8s_control_plane/deploy/event-archives.yaml
kubectl -n match-eu-1 get pods -l app.kubernetes.io/name=match-events-archive -o wide
kubectl -n match-eu-1 exec event-archive-gbpusd-<pod> -- \
  curl -s localhost:9300/metrics
```

Bridge 跟随引擎 leader，对 JSONL 执行 fsync，然后原子推进 `--cursor`。请保留 PVC。每个引擎
target 一个进程是刻意设计；归档是 at-least-once 并通过 `event_id` 去重，因此崩溃可能重放一页。
每个 Pod 在 `9300` 端口暴露 `/metrics`、`/health` 和 `/ready`；Prometheus 抓取
`match-events-archive` job，并对 `up == 0`、`events_bridge_retention_gap`、游标滞后超过 100k
个日志索引以及引擎尾部推进但归档文件停止增长发出告警。重启会从保存的游标继续；retention-gap
退出（退出码 2）需要执行下面的 resync 流程。

在 `CursorExpired`/close-only 事件后，把归档复制到账本 Pod，先 dry-run，再应用，并在重新打开
target 前验证游标：

```sh
kubectl -n match-eu-1 cp event-archive-eurusd-<pod>:/archive/eurusd.jsonl /tmp/eurusd.jsonl
kubectl -n match-eu-1 cp /tmp/eurusd.jsonl ledger-ha-0:/tmp/eurusd.jsonl
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli --addr 127.0.0.1:7100 \
  resync --archive /tmp/eurusd.jsonl --target 12 --engine-id 0 --dry-run
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli --addr 127.0.0.1:7100 \
  resync --archive /tmp/eurusd.jsonl --target 12 --engine-id 0
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli --addr 127.0.0.1:7100 \
  cursor --target 12 --engine-id 0
```

Resync 默认从账本游标开始，跳过重复项以及位于游标处/之前的事件，并像 live ingestor 一样校验
每个事件。它在第一个被拒绝的页停止。在游标、账户和引擎订单簿对账前不要打开 target。如果归档
本身存在缺口（bridge 停止时间超过引擎窗口），该归档无法修复；请使用另一个仍存活的归档或人工
对账。

### 从 OOM 恢复账本 cell

账本启动时会解码 snapshot 并重放保留的 WAL 尾部。持续写入洪峰可能耗尽 512 MiB voter 的内存，
所有 voter 随后进入 `CrashLoopBackOff`/`OOMKilled`，控制台因固定的 console Service 没有就绪
endpoint 而显示 `503`。Voter 带有 10 分钟的 `/health` startup probe，使 1 秒 liveness probe
不会杀死缓慢重放的进程；`Raft::new` 在状态监听器绑定前完成重放。

**Operator 级恢复（2026-12-16）。** 账本 voter（`LedgerService`、`PerpLedgerService`、
`OptionLedgerService`）即使 CR 仍携带旧的 96Mi/384Mi 配置，也会以安全内存下限渲染：
`requests.memory: 256Mi`、`limits.memory: 1Gi`。当 voter 容器报告 `OOMKilled` 时，operator 会把
更高预算持久化到 CR 的 `spec.resources`（将 limit 翻倍，最高 8Gi，request 至少为 limit 的
1/4），使后续 reconcile 无法回退，然后即使副本集尚未完全就绪也会删除失败/过期 Pod，使替换
Pod 以新模板启动。过期的 `CrashLoopBackOff`/failed Pod 在重启两次后也会被重建；shard 滚动同样
会重建失败的 target-revision Pod，而不是一直等待 `/ready`。请 patch CR 而不是 StatefulSet：
operator 有意拥有 `OnDelete` Pod 替换。只有当供给的内存达到 8Gi 上限或重放确实需要更多内存时
才需要人工干预。

1. 停止写入方：暂停 `OrderSystem` 并把账本 worker 缩掉（`spec.workers.ingestor: false`、
   `dispatcher: false`），或把 BFF 缩到 0。
2. 在 CR 上提高 voter 预算（`resources.requests.memory`/`limits.memory`；对于大 snapshot，显式
   设置高于失败时的 limit），让 operator 重建 voter。worker 重放期间不要让它们添加条目。
3. 如果保留日志在预算内仍无法重放，重置这个可丢弃的 cell：暂停 `LedgerService` 和两个
   worker，把 operator 缩到 0（防止它在清理中途重建 StatefulSet），删除 StatefulSet 及其逐
   voter 的 `data-<name>-N` PVC，然后把 operator 扩容回来。只有 ordinal 0 执行 `--init`；其他
   两个以空存储加入。等待 `3/3` 且每个 voter `/ready`，重启所有订单 BFF（否则其缓存的
   `last_seq` 会让读取以 `ledger seq N is below min_seq M` 失败），写入用户余额种子，然后用
   `startAtTail` 重新启用 worker。除非在停止摄取期间清除，引擎订单簿会保留旧订单；无论如何
   新游标都从引擎尾部开始。只对实验/演示 cell 执行此操作；它会丢弃已提交的账本状态。

   ```sh
   kubectl -n match-eu-1 patch ledgerservice ledger-ha --type merge \
     -p '{"spec":{"workers":{"dispatcher":false,"ingestor":false}}}'
   kubectl -n match-control scale deploy/match-operator --replicas=0
   kubectl -n match-eu-1 delete sts ledger-ha --cascade=foreground
   kubectl -n match-eu-1 delete pvc data-ledger-ha-0 data-ledger-ha-1 data-ledger-ha-2
   kubectl -n match-control scale deploy/match-operator --replicas=2
   # wait for 3/3, then seed:
   kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
     --addr ledger-ha.match-eu-1.svc.cluster.local:7100 \
     seed --users 0-2 --fund BTC=10 --fund USDT=1000000 --fund GBP=1000000 \
     --fund USD=1000000 --fund EUR=1000000 --fund NZD=1000000 --fund CHF=1000000
   kubectl -n match-eu-1 rollout restart deploy/orders
   kubectl -n match-eu-1 patch ledgerservice ledger-ha --type merge \
     -p '{"spec":{"workers":{"dispatcher":true,"ingestor":true}}}'
   ```
4. 检查 `http://ledger.match-eu-1.example/console/` 和 `/console/api/node`，直到 `ready` 为 true
   且 `lastAppliedIndex` 追上 `lastLogIndex`。

`ledger-cli`/控制台无法修复启动期间 OOM 的 cell；进程必须先把 snapshot 加 WAL 尾部装进内存。

### 账本 HA cell（3 或 5 voter）

`LedgerService` CRD 默认在端口 7100/7101/7102 上使用三个 voter，是 OrbStack 实验室中唯一的
账本 cell。渲染器会为每个 voter 添加一个 PVC、`minAvailable: 2` 的 PDB、preferred
anti-affinity/topology spread、带 `publishNotReadyAddresses` 的 headless Service、选择所有
voter 的 API Service 以及 NetworkPolicy。只有 ordinal 0 执行 bootstrap；follower 的
`ForwardToLeader` 响应携带 leader 的 API 地址，`LedgerClient` 会重新连接该地址。仅当需要容忍
两次同时 voter 故障时才设置 `spec.replicas: 5`（或使用 7200/7201/7202、PDB `minAvailable: 3`
的静态 `ledger-ha5.yaml` profile）；不要在 OrbStack 实验室部署五 voter cell，实验室只保留
3-voter cell 以节省资源。HPA 只适用于无状态 API/BFF/clearing 层；绝不要直接扩缩账本
StatefulSet，因为成员变更必须通过显式 Raft 操作完成。管理器暴露
`GET/POST /api/v1/ledger-services`、detail/manifests/scale/upgrade 端点和 **ledger** GUI 视图；
`spec.replicas` 在创建 cell 时固定为 1/3/5，对于不同 voter 数量的 scale 端点是一个受保护的
no-op，因为增删 voter 需要通过 `ledger-cli` 执行显式 `add-learner`/`change-membership`。

`--status-addr 0.0.0.0:7102`（五 voter cell 为 7202）提供 `/health`、`/ready` 和 `/metrics`；
kubelet probe 使用 HTTP，因此不需要 sidecar。`/ready` 要求已知 leader，且已应用日志至少与持久
尾部一样新。

StatefulSet 使用 `OnDelete`，因此 `kubectl rollout status` 不适用。Pod 使用
`imagePullPolicy: IfNotPresent`，所以重建时必须使用**新 tag**（v7、v8……）而不是复用 tag；
否则重建的 Pod 会继续使用缓存镜像。应用 manifest 后一次删除一个 voter 并等待替换完成：

```sh
docker build --platform linux/arm64 -f ledger/docker/k8s.Dockerfile -t matchengine-ledger:arm64-v44 .
kubectl apply -f k8s_control_plane/deploy/ledger-ha-lab.yaml
kubectl apply -f k8s_control_plane/deploy/ledger-ha.yaml
kubectl -n match-eu-1 delete pod ledger-ha-2
kubectl -n match-eu-1 wait --for=condition=Ready pod/ledger-ha-2 --timeout=120s
# repeat for -1 and the leader last; check /ready on 7102 after each pod
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 \
  seed --users 0-2 --fund BTC=10 --fund USDT=1000000
```

基础 NetworkPolicy 没有宽泛的节点 CIDR。实验室 overlay（`ledger-ha-lab.yaml`）允许 OrbStack
节点/Pod CIDR（`192.168.194.0/24`）以支持 kubelet probe 和同节点 voter 流量；生产集群只有在
其 CNI 会把 kubelet probe 按 NetworkPolicy 评估时才添加自己的节点/CNI CIDR。基础策略还允许
`match-observability` 访问 7102 以抓取指标。已在 live 环境验证：在带 PVC 的 leader Pod 上
delete/recreate，直接向 follower 存款会重定向到 leader 并复制到全部三个 voter，逐次
`OnDelete` 滚动保留了账户。五 voter cell 已 bootstrap 5/5，并通过
`ledger-cli transfer-leader` 转移 leadership；隔离 leader 的选举/重新加入由确定性的 3-voter
分区测试覆盖。在把 `OrderSystem` target 的 `ledgerAddr` 指向该 cell 之前，请重新构建带
leader-aware 账本客户端的订单系统 BFF 镜像。

### 保留窗口

渲染器会标记孤儿 shard PVC，并写入 `matching.io/retain-until`（Unix 秒）或 `manual`。Operator
在配置的窗口后删除它；在截止时间前重新出现的 shard 会清除标记。可用以下命令检查和调整：

```sh
kubectl -n match-eu-1 get pvc -l matching.io/shard=<shard> \
  -o custom-columns='NAME:.metadata.name,UNTIL:.metadata.annotations.matching\\.io/retain-until'
# Operator deployment: --retention-seconds N (0 means mark manual, never auto-delete).
kubectl -n match-control logs deploy/match-operator --tail=100 | grep -E 'retention|deleted PVC'
```

只有同时带 `app.kubernetes.io/managed-by=match-engine-operator` 和 `matching.io/shard` 标签的
PVC 会参与保留/删除。

### 删除 shard

删除只会从**管理器目录**移除 shard、其 deployments，以及指向这些 deployments 的 routes。
仍被其他 shard 的 deployment 引用的 symbol 会保留。删除前必须停止 shard 中的每个引擎；否则 API
返回 `409 shard_not_idle` 并列出活跃 symbol。

> **重要：管理器不会直接删除 Kubernetes 资源。**
> `drop` 成功只删除目录记录。StatefulSet、Pod、Service、ConfigMap、PDB 和 NetworkPolicy 会一直
> 保留，直到 operator prune。`retainStorage: true` 时，operator 会给孤儿 PVC 写入保留标记，并在
> `--retention-seconds` 到期后删除（为 `0` 时保留 `manual` 标记）。`retainStorage: false` 时请
> 立即执行返回的 `delete-storage` 步骤。**Reserved** shard 从未真正创建过工作负载时，没有任何
> Kubernetes 对象需要清理；目录返回 404 后即可结束。

删除后的预期状态取决于 shard 内容：

| 删除时的 shard | 运维执行步骤后的状态 |
|---|---|
| Reserved（`0` 个 deployment，从未物化） | 从未存在 StatefulSet/Pod/Service/ConfigMap/PDB/NetworkPolicy/PVC；只有目录记录消失。 |
| 已物化，`retainStorage: true` | 工作负载和 shard 对象消失；四个 `data-<shard>-0..3` PVC 保留并带保留截止时间。 |
| 已物化，`retainStorage: false` | 工作负载和 shard 对象消失；执行 `delete-storage` 步骤后 PVC/PV 也消失。此操作不可逆。 |

#### 1. 保存目录和 manifests

在修改目录前保存；删除后管理器无法再渲染该 shard：

```sh
SHARD=fx-eu-03

curl -s http://console.match-eu-1.example/api/v1/catalog > /tmp/catalog-before-drop.json
curl -s "http://console.match-eu-1.example/api/v1/shards/$SHARD" > "/tmp/$SHARD-detail.json"
curl -s "http://console.match-eu-1.example/api/v1/shards/$SHARD/manifests?profile=local" \
  > "/tmp/$SHARD-manifests.json"
```

#### 2. 停止所有 symbol 并 apply ConfigMap

```sh
curl -s "http://console.match-eu-1.example/api/v1/shards/$SHARD" \
  | python3 -c 'import json,sys; print("\n".join(d["spec"]["symbolRef"] for d in json.load(sys.stdin)["deployments"]))' \
  | while read -r symbol; do
      echo "stopping $symbol"
      curl -s -X POST "http://console.match-eu-1.example/api/v1/symbols/$symbol/shutdown" \
        -H 'content-type: application/json' -d '{}'
    done
```

按[停止和启动引擎](#停止和启动引擎)中的方法 apply 更新后的 ConfigMap，然后确认 shard 已空闲：

```sh
curl -s "http://console.match-eu-1.example/api/v1/shards/$SHARD" | python3 -c '
import json, sys
d = json.load(sys.stdin)
print("active", d["activeProcesses"], "disabled", d["disabledProcesses"])
print([(x["spec"]["symbolRef"], x["spec"]["desiredState"]) for x in d["deployments"]])
'
```

#### 3. 选择是否保留存储

GUI 对话框和 API 都会询问；**默认且推荐保留存储**：

```sh
# 安全默认：prune 工作负载但保留 PVC，使 shard 可以再次启动。
curl -s -X POST "http://console.match-eu-1.example/api/v1/shards/$SHARD/drop" \
  -H 'content-type: application/json' \
  -d '{"retainStorage": true}' | tee "/tmp/$SHARD-drop.json"

# 破坏性：同时删除 PVC。集群内将无法恢复。
curl -s -X POST "http://console.match-eu-1.example/api/v1/shards/$SHARD/drop" \
  -H 'content-type: application/json' \
  -d '{"retainStorage": false}'
```

响应包含 `removedDeployments`、`removedRoutes`、`removedSymbols`、预测的 `pvcs`
（`data-<shard>-0..N-1`），以及 `keep-storage`/`delete-storage` 步骤。执行破坏性步骤前先查看：

```sh
python3 -m json.tool "/tmp/$SHARD-drop.json"
```

#### 4. Prune Kubernetes 工作负载

使用删除前保存的 manifests；这会删除 StatefulSet、Service、PDB、NetworkPolicy 和 ConfigMap，
但不会删除 PVC：

```sh
kubectl -n match-eu-1 delete -f "/tmp/$SHARD-manifests.json" --ignore-not-found
kubectl -n match-eu-1 get pods,statefulset,service,pdb,networkpolicy,configmap \
  | grep "$SHARD" || true
```

如果选择 `retainStorage: false`，在确认 shard 名称和备份情况后单独删除 PVC：

```sh
for pod in 0 1 2 3; do
  kubectl -n match-eu-1 delete pvc "data-$SHARD-$pod"
done
```

删除命名空间或所有 PVC 会绕过管理器的保留选择，并且不可逆。

#### 5. 验证

删除并执行运维 prune 后，使用以下检查表：

- [ ] 管理器目录对该 shard 返回 `404`。
- [ ] 没有残留的 StatefulSet、Pod、Service、ConfigMap、PDB 或 NetworkPolicy。
- [ ] `retainStorage: true`：`data-<shard>-0..N-1` PVC 仍然存在（PV 处于 Bound）。
- [ ] `retainStorage: false`：没有该 shard 的 PVC 或 PV。
- [ ] 剩余的 StatefulSet/Pod/PVC 数量与目录中剩余的 shard 一致。

```sh
SHARD=fx-eu-03

# 目录已删除。
curl -s -o /dev/null -w 'catalog HTTP %{http_code}\n' \
  "http://console.match-eu-1.example/api/v1/shards/$SHARD"   # 404
curl -s http://console.match-eu-1.example/api/v1/shards | python3 -m json.tool | head

# 工作负载对象已 prune。
kubectl -n match-eu-1 get statefulsets,deployments,pods,services,configmaps,pdb,networkpolicy \
  -o name | grep "$SHARD" || echo "no workload objects"

# 存储状态与 retainStorage 选择一致。
kubectl -n match-eu-1 get pvc -o name | grep "$SHARD" || echo "no PVCs"
kubectl get pv -o name | grep "$SHARD" || echo "no PVs"

# 剩余资源与目录中剩余的 shard 对齐。
kubectl -n match-eu-1 get statefulsets --no-headers | wc -l
kubectl -n match-eu-1 get pods --no-headers | wc -l
kubectl -n match-eu-1 get pvc --no-headers | wc -l
```

参考示例：删除 reserved `fx-eu-03` 且 `retainStorage: false` 时，审计记录为

```text
drop-shard | fx-eu-03 | removed 0 deployment(s), 0 route(s), 0 symbol(s); retainStorage=false
```

并且没有留下任何 `fx-eu-03` 对象。剩余四个 shard 正好对应 4 个 StatefulSet、16 个 Pod、9 个
Service、4 个 shard ConfigMap、4 个 PDB、4 个 NetworkPolicy 和 16 个 Bound PVC。因为该 shard 是
reserved，本来就没有工作负载需要 prune；目录返回 `404` 就是全部清理工作。对于已物化的 shard，
同样的检查必须显示工作负载对象已消失，且 PVC 状态与存储选择一致。

### 使用保留存储恢复 shard

`retainStorage: true` 会保留 `data-<shard>-<pod>`。要重新启动 shard，必须以**相同的 shard 形状**
重建，使新 Pod 绑定现有 PVC：

1. 确认 PVC 存在，且没有旧 Pod 仍占用它们。
2. 使用相同的名称、命名空间、副本数、storage class 和 HTTP 基础端口重建 shard。最安全的输入是
   创建时使用的原始 `ShardBundle`，或 `/tmp/catalog-before-drop.json` 中的 `shards.<name>` 对象：

   ```sh
   # Bundle 会按精确的 slot/端口恢复 shard 及其 symbol、deployment 和 route。
   curl -s -X POST http://console.match-eu-1.example/api/v1/bundles \
     -H 'content-type: application/json' --data-binary @fx-eu-03.json
   ```

3. 渲染并 apply manifests；StatefulSet 会复用 `data` claim 模板及其 PVC 名称：

   ```sh
   curl -s "http://console.match-eu-1.example/api/v1/shards/$SHARD/manifests?profile=local" \
     | kubectl apply -f -
   ```

4. 等待所有 Pod 就绪。如果保留数据完好，**不要执行 `/init`，也不要重新 apply
   `ConfigureSymbol`**：每个引擎会打开自己的 WAL/snapshot，重新加入同一个四 voter 组，并恢复
   已应用的 symbol 配置。
5. 验证 `GET /ready`、`POST /read` 的 `"symbol_id"`、`POST /read` 的 `"symbol_config"`，以及
   管理器控制台的 cluster 页（4/4 peer）。之后才发布路由。

必须复用原来的 slot、HTTP 端口和副本数。Raft 成员关系保存 peer 地址；用不同端口重建的 shard
无法重新加入旧组。如果某个 PVC 丢失，该引擎的数据就不存在了，必须重新初始化和配置。

### 期望状态持久化和管理器重启

**CRD 模式（推荐）。** 期望状态存放在 `matching.io` CRD 中，因此管理器滚动或 Pod 替换不会
丢失目录：新 Pod 会 list CRD 并从 informer 重建缓存。期望状态不需要 PVC。

在升级或破坏性操作前使用备份 CLI。它会写入一个自校验 bundle：`catalog.json`（CRD 期望
状态）、`backup.json`（snapshot 名称、索引和校验和）、`SHA256SUMS`（bundle 中每个文件），
以及可选的 `etcd.snapshot.db`（由外部生成的 `etcdctl snapshot save` 文件）。该工具从不直接
连接 etcd。

前置条件：CSI snapshot controller 和一个 `VolumeSnapshotClass`；group 模式还需要
`VolumeGroupSnapshot` CRD/controller。应用 `deploy/rbac.yaml` 以获得 `match-backup`
ServiceAccount（或使用具备等价权限的 kubeconfig 运行）。

```sh
# 每个 shard 一个 group snapshot，外加完整 CRD 目录和可选 etcd snapshot。
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  backup fx-eu-01 \
  --namespace match-eu-1 \
  --mode volume-group \
  --volume-group-snapshot-class fast-ssd-vg \
  --etcd-snapshot /var/backups/etcd-20261117.db \
  --out /var/backups/fx-eu-01-20261117T120000Z

# 不支持 group snapshot 的驱动：每个 PVC 一个 VolumeSnapshot。
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  backup fx-eu-01 --namespace match-eu-1 --mode volume \
  --volume-snapshot-class csi-snap \
  --out /var/backups/fx-eu-01-20261117T120000Z
```

默认开启校验：每个 snapshot 会恢复到临时 PVC，每个文件通过短生命周期校验 Pod 计算哈希，哈希
记录在 `backup.json` 中。只有在紧急情况下才使用 `--no-verify`；它不会记录内容校验和。
`--verify-image` 选择校验镜像（默认 `busybox:1.36`）。在没有 CSI snapshot 支持的集群中，
`--crd-only` 仍会写入带校验和的 CRD/etcd bundle，因此期望状态恢复和演练仍可工作。

不触碰集群即可校验现有 bundle：

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  backup-verify --input /var/backups/fx-eu-01-20261117T120000Z
```

运行 restore 演练。它把每个 snapshot 恢复到临时 PVC，比较记录的文件哈希，然后删除临时
claim；它从不写入 CRD，也不触碰 live PVC：

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  restore --input /var/backups/fx-eu-01-20261117T120000Z --drill
```

选择性 CRD 恢复会展开直接依赖（cell、shard、symbol、deployment、route、market-data 和
order-system 引用），并把选中的对象合并到当前目录；它从不删除备份中不存在的对象。状态字段不会
被恢复。

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  restore --input /var/backups/fx-eu-01-20261117T120000Z \
  --shard fx-eu-01 --apply-crds
```

`--cell`、`--symbol`、`--market-data-service` 和 `--order-system` 可选择更窄的范围。先恢复
CRD，让 operator 物化工作负载，再恢复引擎 PVC。Volume restore 会创建带 `restore-` 前缀的新
PVC（绝不覆盖 live `data-*` claim），校验记录的哈希，并保留它们供 operator 切换：

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  restore --input /var/backups/fx-eu-01-20261117T120000Z \
  --restore-volumes --target-namespace match-eu-1
```

完整集群恢复仍要求来自同一 snapshot 集合的全部四个 PVC、相同的节点 ID 以及受控的
StatefulSet 切换；用更新的已提交状态去恢复 voter 子集是不支持的。etcd snapshot 会经过校验和
验证并保留在 bundle 中，但恢复 etcd 属于提供商的控制平面流程，不由本工具执行。Snapshot 是
崩溃一致的；参考 CLI 不会暂停写入，因此需要静默备份时请先禁用网关路由。输出目录是暂存路径，
不是保留系统；请使用下面的计划备份路径进行上传、清理和告警。对象存储保存带校验和的 bundle
和已签名演练记录，不保存 CSI snapshot 数据；在出现逻辑导出器之前，请保留存储后端的 snapshot
复制以支持跨集群恢复。

**JSON 演示回退。** `serve --state /data/catalog.json` 仍可用于本地演示。参考 manifest 把
`/data` 挂载到 `match-manager-audit` PVC，因此持久化的 JSON 演示状态和审计日志能在 Pod 重启
后保留；如果运行 `serve --state` 但不传 `--audit-log`，审计历史只保留在 `catalog.json` 中。
quickstart 管理器使用自己的 `quickstart-manager-audit` PVC 存放 `/data/audit.jsonl`。如果给旧
manifest 补挂 `emptyDir`，Deployment 滚动会重新播种 3-shard 演示目录，并丢失 symbols、routes、
disabled 状态和审计历史。请使用 PVC：

```yaml
apiVersion: v1
kind: PersistentVolumeClaim
metadata:
  name: match-manager-state
  namespace: match-control
spec:
  accessModes: [ReadWriteOnce]
  storageClassName: local-path
  resources:
    requests:
      storage: 1Gi
```

```sh
kubectl apply -f manager-state-pvc.yaml
# 先保存当前目录；这个 patch 会滚动管理器。
curl -s http://console.match-eu-1.example/api/v1/catalog > /tmp/manager-catalog.json
kubectl -n match-control patch deploy match-manager --type=json \
  -p='[{"op":"replace","path":"/spec/template/spec/volumes/0","value":{"name":"data","persistentVolumeClaim":{"claimName":"match-manager-state"}}}]'
kubectl -n match-control rollout status deploy/match-manager --timeout=120s
```

JSON 模式下，任何管理器滚动前先导出目录；如果文件丢失，通过 `POST /api/v1/bundles`、
`POST /api/v1/shards` 和 `POST /api/v1/symbols` 重建期望状态。这不会重启引擎，只重建管理器
视图。仅在 JSON/离线演示模式下，
`POST /api/v1/shards/{shard}/simulate?scenario=ready` 只让演示 GUI 的合成路由状态更真实，
不会改变引擎状态；CRD 模式会以 `409 simulate_live_mode` 拒绝该请求。

### 计划备份、保留与签名演练

`deploy/backup.yaml` 使用 `match-backup` ServiceAccount 运行两个 CronJob：

- `match-backup`（每日）创建 bundle、校验它、运行 `restore --drill`、对演练签名，并通过
  `rclone` 上传 bundle 和演练记录，清理超过 `BACKUP_RETENTION` 的对象，并在最新 bundle 或
  演练超过年龄上限时失败。
- `match-backup-status`（每小时）下载最新 bundle 和已签名演练并重复新鲜度检查，因此即使每日
  Job 没有运行，暂停或损坏的计划也会失败。

启用计划前先创建对象存储配置和签名密钥：

```sh
kubectl -n match-control create secret generic match-backup-rclone \
  --from-file=rclone.conf="$HOME/.config/rclone/rclone.conf"
openssl rand -out /tmp/match-backup.key 32
kubectl -n match-control create secret generic match-backup-signing-key \
  --from-file=signing.key=/tmp/match-backup.key
kubectl apply -f k8s_control_plane/deploy/rbac.yaml
kubectl apply -f k8s_control_plane/deploy/backup.yaml
kubectl apply -f k8s_control_plane/deploy/backup-alerts.yaml   # 仅 Prometheus Operator
```

在本地实验中，`scripts/backup-local-lab.sh` 会改为把相同 CronJob 接到共享 PVC：rclone 把普通
文件系统路径当作本地 remote，因此创建/校验/演练/签名/发布/保留路径可端到端运行，无需对象
存储。它在缺失时创建两个 Secret，并原地 patch 两个 CronJob（`--uninstall` 可撤销）。该 PVC
与数据位于同一节点和集群，因此只是演示便利，不是备份目的地。

```sh
scripts/backup-local-lab.sh
kubectl -n match-control create job --from=cronjob/match-backup match-backup-bootstrap
kubectl -n match-control logs job/match-backup-bootstrap -f
```

实验室脚本还会把每日计划移到 `17 6 * * *`，并把 `startingDeadlineSeconds` 延长到 24h。
生产 `02:17 UTC` 窗口落在笔记本休眠期间，而在默认 600 秒 deadline 下 controller 会完全跳过
错过的那次运行——随后每个每小时状态 Job 都会以 `newest backup ... is stale` 失败（每个 Job
两个 Pod，因为 `backoffLimit: 1` 会重试一次）。可通过
`kubectl -n match-control delete job <name>` 或 `scripts/cleanup-orbstack.sh --apply` 清理这些
已完成的 Job；它们只是历史记录，不占活容量。

把 rclone 凭据的作用域限制在备份 bucket/prefix；Job 只需要该前缀下的 create、read、delete
权限。编辑 `match-backup-config` 设置目标（`BACKUP_SHARD` = shard/ledger/perp-ledger/
option-ledger/delivery-ledger 名称，`BACKUP_KIND` = `shard`、`ledger`、`perp-ledger`、`option-ledger` 或 `delivery-ledger`）、
namespace、`RCLONE_REMOTE`（`s3:<bucket>/<prefix>`；脚本会追加 `/<BACKUP_SHARD>`）、保留窗口
（默认 `720h`）和年龄上限。保持 `BACKUP_RETENTION` 长于两个年龄上限，避免清理删掉状态 Job
即将检查的对象。Manifest 默认 `BACKUP_MODE: crd-only`，因为本地实验没有 CSI snapshot 驱动；
有驱动时设置为 `volume` 或 `volume-group` 并配置匹配的 snapshot class。拉取此变更后需要重新
构建管理器镜像：运行时镜像现在包含用于上传步骤的 `rclone`。`ETCD_SNAPSHOT_FILE` 是可选的；
设置它之前先把生产者的文件挂载到两个 Job 中。

签名密钥是 32 字节 HMAC-SHA256 密钥。每次演练写入 `<bundle-id>.drill.json` 和
`<bundle-id>.drill.sig`；签名覆盖确切的 JSON 字节。已签名的 volume 演练要求记录了校验，因此
用 `--no-verify` 创建的 bundle 会被拒绝。`backup-status` 会校验签名、shard/namespace、bundle
校验和以及两个年龄上限：

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  backup-status \
  --bundle-dir /var/backups --drill-dir /var/backups/drills \
  --key /tmp/match-backup.key
```

轮换密钥时替换 Secret 并立即运行备份 Job；在出现新的已签名演练之前，用旧密钥签名的演练会被
拒绝。

两个 Job 都会把已校验状态发布到 `match-control` 中的 `match-backup-status` ConfigMap
（`data[<target>]`）。管理器通过
`GET /api/v1/backup-status?kind=<shard|ledger|perp-ledger|option-ledger|delivery-ledger>&name=<target>` 提供该
状态（旧的 `?shard=<name>` 仍可用）。Shard 的 **backup** 页和 spot/perpetual/options 的
**Backup** 列显示最新 bundle 年龄/校验和、已签名演练类型/年龄/签名者、年龄上限和确切的过期
原因；**details** 打开共享弹窗，显示相同数据、指向 `/api/v1/backup/runbook`
（`?doc=recovery` 为 Raft 恢复指南）的只读链接，以及可复制的 CLI 备份/校验/演练/状态命令。
管理器对备份执行是只读的，从不触发 Job。`not configured` 表示该 target 尚未发布任何记录。

`match-quickstart` overlay 刻意不包含备份 CronJob 或 `match-backup-status` ConfigMap，因此
quickstart 的 shard/账本备份视图会显示明确的 **no verified backup** 警告；在依赖它做 DR 之前，
请针对 `--namespace match-quickstart` 运行 CLI，或调整 `deploy/backup.yaml` 的
`BACKUP_KIND`/`BACKUP_SHARD` 和 `--configmap-namespace match-quickstart`。无状态的
market-data/order-system/terminal 服务没有逐 PVC 备份目标；它们的期望状态 CRD 会包含在每个
目录 bundle 中（TDengine 历史另行备份）。Shard 详情的备份门禁也使用该记录，因此 stop-the-world
升级需要 24 小时内真实且已校验的 bundle，而不是演示模拟。

过期的 bundle 或演练会以非零码退出；这就是告警信号。`deploy/backup-alerts.yaml` 添加
Prometheus 规则，覆盖失败 Job、26 小时前的最新 bundle、两小时前的状态检查以及从未成功过的
CronJob。没有 Prometheus Operator 时，直接对失败的 `match-backup*` Job 告警。手动 bootstrap
第一次备份和演练，使每小时状态 Job 有数据：

```sh
kubectl -n match-control create job --from=cronjob/match-backup match-backup-bootstrap
kubectl -n match-control logs job/match-backup-bootstrap -f
```

CRD-only 演练会校验目录和校验和，不需要 volume snapshot；这是当前的要求。CSI volume 演练仍
受限于具备 snapshot 能力的集群。

### 审计日志

审计/操作历史不属于 CRD：它位于由 `--audit-log`（`CONTROL_PLANE_AUDIT_LOG`）指定的
append-only JSONL 文件中。管理器和 quickstart manifest 在 `/data` 挂载专用 `1Gi` PVC
（`match-manager-audit` / `quickstart-manager-audit`）并使用 `/data/audit.jsonl`；请保持只有一个
管理器副本写该文件，保护该 PVC，并为保留而备份或将其发送到外部系统。启动时会重放完整行，
只截断撕裂的尾行；如果文件中间存在损坏行则拒绝启动。无需 kubectl 即可检查或导出：

```sh
curl -s 'http://console.match-eu-1.example/api/v1/audit?limit=100&actor=alice'
curl -s 'http://console.match-eu-1.example/api/v1/audit?action=upgrade-shard&from=1798070400'
curl -sS -o audit.csv 'http://console.match-eu-1.example/api/v1/audit/export?format=csv&actor=alice'
```

归属信息来自受信任的网关/operator 头（`X-Actor`/`X-Forwarded-User`、`X-Audit-Reason`、
`X-Operation-ID`、`X-Approval-ID`）；在 #61a 加入 OIDC 之前它们不是经过验证的身份，因此请把
管理器放在仅运维人员可访问的网络中。

### 故障排查

| 现象 | 检查 |
|---|---|
| 管理器 Pod 重启后目录变成 3-shard 演示 | 仅 JSON 模式：`/data` 是 `emptyDir` 或未传 `--state`。改用 CRD 模式，或用保存的目录/bundle 重建；CRD 模式会从 CRD 重建。 |
| CRD 模式返回 `kubernetes_api` 403 | 管理器 ServiceAccount 缺少 RBAC 或 token 未挂载。应用 `deploy/rbac.yaml`，设置 `serviceAccountName: match-manager` 和 `automountServiceAccountToken: true`。 |
| CRD 模式返回 `kubernetes_api` 404 | 十八个 `matching.io` CRD（十七个控制平面类型加辅助 `MarketDataRegistration` CRD）未安装。运行 `cargo run -- crds \| kubectl apply -f -`。 |
| CRD 管理器启动后目录为空 | 所列命名空间中没有 CR，或缺少 list/watch RBAC。用 `crd-restore` 恢复，或通过 API 创建 shard/symbol。 |
| Operator 没有 Lease 持有者 | 检查 `kubectl -n match-control get lease match-engine-operator`；确认 `match-operator` ServiceAccount 有 `coordination.k8s.io/leases` 权限且 token 已挂载。 |
| Operator 无法 apply 工作负载 | 检查 `match-operator` ClusterRole 是否有 StatefulSet/Service/ConfigMap/PDB/NetworkPolicy 的 create/update/delete、Pod 的 list/watch/patch/delete，以及用于迁移的 CR `patch`/`update`。 |
| Route 状态一直是 Pending | Operator 无法访问 `<pod>.<shard>-headless.<ns>.svc:httpPort/health`，或没有引擎报告 leader。检查就绪状态、NetworkPolicy 和控制台 cluster 页。 |
| Leader Service 没有 endpoint | 只有 dedicated shard 才有 leader Service。检查 `SymbolDeployment.status.leaderPod`；没有 leader 时 operator 会移除 `matching.io/role=leader`。 |
| Operator 意外 prune 对象 | 检查 `--namespace` 作用域和 shard CR 是否仍存在。没有 managed-by 标签的对象永远不会被 prune；operator 永远不删除 PVC。 |
| `ImagePullBackOff` / 引擎控制台没有 symbol 标题 | 镜像已重建但 Pod 未重建。使用 `imagePullPolicy: IfNotPresent`，然后 `kubectl -n match-eu-1 rollout restart statefulset/<shard>` 并等待 `/ready`。 |
| 添加/停止/启动返回 `409 restart_required` | shard 是 containers 模式且还有其他活跃引擎；改用 supervisor shard、空 shard，或显式允许 `allowRestart`。 |
| 镜像更新被 `ReleaseCompatible=False` 阻止 | 目标 wire/snapshot 版本与 Pod 上记录的已应用版本不兼容，或 Pod 缺少版本注解。检查 `SymbolShard.status.releaseBlock`；规划 stop-the-world 升级，或仅在目标镜像能容忍混合版本时设置 `spec.release.mixedVersionSafe: true`。 |
| 停止后显示 `Disabled`，但 symbol 容器仍在运行 | 管理器只写期望状态。检查 `kubectl -n match-control logs deploy/match-operator` 是否有 StatefulSet apply 错误。被接管的 StatefulSet 可能保留 `kubectl-client-side-apply` 的 list 所有权，删除容器时 SSA 校验会失败（`containers[0].image: Required value`）。Operator v6+ 会自动对该 StatefulSet 改用 merge patch 重试。用 `kubectl -n match-eu-1 get sts <shard> -o jsonpath='{.status.updatedReplicas}'` 和 operator 的 `deleted one outdated pod` 日志确认滚动。 |
| 删除返回 `409 shard_not_idle` | 先停止 shard 中所有 symbol；错误会列出活跃项。Apply 更新后的 ConfigMap 后重试。 |
| `drop` 返回 `200` 但 Pod/StatefulSet 仍存在 | 管理器只写期望状态。用删除前保存的 manifests 执行 `kubectl -n match-eu-1 delete -f /tmp/<shard>-manifests.json --ignore-not-found`。 |
| Reserved shard 删除后没有 PVC 或工作负载 | 正常：reserved shard 从未物化。确认目录返回 `404` 且没有同名对象即可。 |
| 选择 `retainStorage: true` 但 PVC 不见了 | 运维或命名空间清理删除了它们；管理器无法重建数据。从备份恢复或重新初始化 shard。 |
| 恢复后的 shard Pod 一直 `Pending` 或看不到旧数据 | 必须以相同 shard 名称、副本数、slot/端口和 storage class 重建；PVC 名是 `data-<shard>-<pod>`。不同端口或名称不会重新绑定旧 claim，也无法重新加入旧组。 |
| `start` 标记 `Active` 但子进程不存在 | ConfigMap 尚未 apply，或 kubelet 尚未传播。只 apply ConfigMap 并检查 `/processes`；传播可能需要一分钟。 |
| `start` 返回 `409 restart_required` | Containers 模式还有其他活跃引擎。只有在可接受逐 Pod 滚动时才传 `{"allowRestart": true}`。 |
| 管理器显示 symbol `Active` 但引擎已停止 | 管理器重启后重建了目录；用 `/start`（或 GUI **start**）让期望状态与引擎一致，然后检查 `/ready`。 |
| 停止后 `freeSlots` 没有增加 | 符合预期：Disabled deployment 保留 slot，直到 shard 被删除或 symbol 被删除。 |
| 选择 `delete-storage` 后 PVC 仍在 | 管理器不删除 PVC。执行返回的步骤：`kubectl delete pvc data-<shard>-0 ...`。 |
| ConfigMap 变更后 supervisor 没有启停子进程 | kubelet 传播可能需要一分钟；supervisor 每秒轮询。检查 `kubectl exec <pod> -- curl -s :9090/processes` 和挂载的 `processes.json`。 |
| 引擎控制台代理返回 `502` | 管理器无法解析/连接 `<pod>.<shard>-headless.<namespace>.svc:httpPort`；检查 NetworkPolicy、DNS 和 Pod 是否 Ready。 |
| 引擎控制台代理返回 `409 process_disabled` | deployment 是 `Disabled`；先执行 **start**。 |
| `/init` 报 “already initialized” | 不要重复执行 `/init`；重启的引擎会从 PVC 恢复。恢复保留的 shard 时不要重新初始化完好的数据。 |

### 清理

完整删除演示环境（包括所有引擎数据、保留的 PVC 和 CRD）：

```sh
# 如果使用 CRD 模式且以后可能需要恢复，先导出期望状态。
cargo run --manifest-path k8s_control_plane/Cargo.toml -- \
  crd-backup --out /tmp/crd-catalog.json || true
kubectl delete namespace match-control
kubectl delete namespace match-eu-1
kubectl delete -f k8s_control_plane/deploy/crds.yaml --ignore-not-found
```

保留数据的安全清理：

1. 保存 `/api/v1/catalog` 和每个 shard 的 manifests（见[删除 shard](#删除-shard)）。
2. 停止所有 symbol 并 apply 更新后的 ConfigMap。
3. 对每个 shard 执行 `{"retainStorage": true}` 的 drop。
4. 用保存的 manifests 删除工作负载，但保留 `match-eu-1` 命名空间及其
   `data-<shard>-<pod>` PVC。
5. 如果不再需要 GUI，可以删除 manager Deployment/Service；以后用 `--state` 或保存的 bundle
   重建不会影响引擎或 PVC。

如果打算保留存储，**不要**删除 `match-eu-1` 命名空间：命名空间删除会级联删除 PVC。删除命名
空间或 PVC 会绕过管理器的保留选择，并且不可逆。
