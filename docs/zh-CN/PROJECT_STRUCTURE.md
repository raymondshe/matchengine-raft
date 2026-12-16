# 项目结构

仓库由八个同级项目组成：其中七个是 Rust crate，各自带 `Cargo.toml`、锁文件和 README；`trading_terminal/` 是独立的 React/TS 前端，使用自己的 Vite 构建，不依赖 Rust。跨项目的文档、脚本和 Dockerfile 保留在仓库根目录。

```text
.
├── match_engine/                 # Raft 复制撮合引擎
│   ├── Cargo.toml
│   ├── src/                      # 引擎、订单簿、存储、网络、行情
│   ├── proto/raft.proto          # gRPC Raft 服务
│   ├── examples/                 # 转储与回放工具
│   ├── benches/                  # 订单簿、apply、存储和 e2e 基准
│   ├── tests/cluster/            # 集群、恢复、快照和故障测试
│   ├── tests/replay/             # 已检入的订单类型回放矩阵
│   ├── fuzz/                     # cargo-fuzz crate（独立于主 package）
│   ├── docker/                   # 引擎镜像定义
│   └── web/console/              # 内置运维控制台资源
├── k8s_control_plane/            # CRD 管理器、operator、渲染器和 GUI
│   ├── Cargo.toml
│   ├── src/
│   ├── static/
│   ├── deploy/                   # CRD、RBAC 和 operator manifest
│   └── examples/                 # 示例 shard 目录
├── market_data_system/           # Aeron/NATS/JSONL 消费端、WebSocket 行情与 TDengine 历史 K 线
│   ├── Cargo.toml
│   ├── src/history/              # TDengine REST 客户端、K 线 builder、查询和写入任务
│   ├── src/discovery.rs          # 运行时注册：校验、file/NATS 传输、reconcile loop
│   ├── src/discovery_k8s.rs      # 通过 Kubernetes API（etcd）读取 MarketDataRegistration CR
│   ├── src/bin/market-data-register.rs # supervisor register -> ready -> enable-target 门禁
│   ├── src/config.rs             # --history、--tdengine-* 和 --discovery-* 参数
│   ├── tests/discovery.rs        # 实时 add/ready/stream/retire 和 quarantine 覆盖
│   ├── tests/history.rs          # 由 TDENGINE_URL 控制的端到端测试
│   ├── docker/k8s-history.Dockerfile
│   ├── tests/
│   ├── benches/
│   └── web/
├── ledger/                       # 现货账本：账户/冻结、intent/outbox、dispatcher 和 ingestor
│   ├── Cargo.toml
│   ├── src/
│   ├── proto/                    # ledger gRPC 服务
│   └── docker/
├── perp_ledger/                  # 永续账本：抵押、仓位、保证金/风险、funding、ADL
│   ├── Cargo.toml
│   ├── src/
│   ├── proto/                    # 永续账本 gRPC 服务
│   ├── benches/
│   └── docker/
├── options_ledger/               # 期权账本 + 账本外 pricer/risk 服务
│   ├── Cargo.toml
│   ├── src/
│   ├── src/pricing.rs             # Black-Scholes、IV solver 和 Greeks
│   ├── src/risk.rs                # 压力 checkpoint、chain/surface 模型和来源门禁
│   ├── src/expiry.rs              # 到期阶段、来源 quorum、halt/cancel 和结算
│   ├── src/risk_close.rs          # 健康扫描和强制平仓瀑布
│   ├── src/bin/options-pricer.rs  # mark/checkpoint、NATS view 和 HTTP chain
│   ├── src/bin/options-expiry.rs  # 到期/现金结算 worker
│   ├── src/bin/options-risk.rs    # margin-call/risk-close worker
│   ├── proto/                    # 期权账本 gRPC 服务
│   └── docker/
├── order_system/                 # 独立下单 BFF（现货/永续/期权）
│   ├── Cargo.toml
│   ├── src/
│   │   ├── options_flow.rs       # 期权账本/pricer 客户端、权利金/IM intent
│   │   ├── options_api.rs        # 原生 /options/v1 读/变更接口
│   │   └── eapi.rs               # 带签名的 Binance 兼容 /eapi/v1 REST
│   └── web/
├── trading_terminal/             # React/TS 现货 + 永续 + 期权终端（独立 Vite 构建）
│   ├── src/
│   │   ├── components/options/   # chain 页面、ticket、payoff、底部标签页
│   │   ├── lib/options.ts        # 原生 /options/v1 BFF 客户端
│   │   └── hooks/useOption*.ts   # chain/account/orders/portfolio/mark 轮询
│   ├── nginx/                    # 同源 /md、/demo/api 和 /options/v1 代理
│   └── Dockerfile
├── docs/                         # 公共设计、API、runbook 和性能文档
│   ├── spot/                     # 现货手续费、账本和流水线文档
│   ├── perp/                     # 永续设计、MVP、规模、mark 和 liquidation 文档
│   └── options/                  # 期权账本指引、调研、API/架构设计和图表
├── scripts/                      # 集群、实验环境和 demo 编排
├── .github/workflows/            # CI、fuzz 和 benchmark workflow
├── README.md
├── README_CN.md
├── AGENTS.md
├── TODO.md
└── LICENSE
```

## 引擎目录（`match_engine/`）

```text
src/
├── main.rs                  # 服务器入口（参数、环境变量、存储配置）
├── client.rs                # 领导者感知客户端（重试、超时）
├── lib.rs                   # 节点组装、服务与关闭
├── app.rs                   # 应用状态
├── order_book/              # 撮合引擎、定点数和一致性测试
├── market_data/             # tap、影子订单簿、wire 格式和 Aeron 出口
├── match_result/            # 事件 id、sink 和复制事件日志
├── network/                 # HTTP API、管理接口、控制台和 gRPC Raft
└── store/                   # 分段 WAL、状态机、快照和配置
```

引擎命令在 `match_engine/` 下执行（或在仓库根目录使用 `--manifest-path match_engine/Cargo.toml`）。其他独立项目同理，使用各自的 manifest。

## 共享组件

这些 crate 已共享通用的 `LogStore<C>`、`StorageConfig`、领域类型和行情 wire 格式，但 Raft gRPC 传输、控制台 schema、Kubernetes `Lease` 客户端和领导者感知客户端仍有拷贝。`docs/SHARED_COMPONENTS.md` 盘点重复、衡量构建成本并提出抽取顺序（`matchengine-types`、service kit、client kit、Raft kit、test kit）。
