# Usage Policy / 使用政策

## English

This policy describes permitted and prohibited uses of Matchengine Raft. It applies to the source
code, documentation, examples, scripts, container images, diagrams and derived derivatives in this
repository. It does not change the MIT license; violations may still result in refusal of support,
rejection of contributions, or reporting to competent authorities.

### Permitted uses

- Education, teaching, academic research and technical discussion/debate.
- Personal study, architecture experiments, replay and deterministic-systems research.
- Performance, failure-injection, durability and recovery testing in isolated lab environments
  with synthetic data and test accounts.
- Evaluation, prototyping and integration work by **licensed** financial institutions and their
  qualified technology teams, subject to their own legal, compliance, security and risk approvals.
- Contributions that improve correctness, safety, observability, documentation or neutral
  infrastructure quality.

### Prohibited uses

- Operating, marketing or providing a virtual-currency exchange, trading venue, custody service,
  wallet, payment service, token issuance platform, tokenized-asset platform or market-making
  operation for virtual currencies or related products.
- Operating an unlicensed securities, futures, options, derivatives, foreign-exchange, commodity,
  credit, clearing, settlement or investment service.
- Fraud, scams, money laundering, terrorist financing, sanctions evasion, illegal fundraising,
  pyramid/Ponzi schemes, gambling, bucket shops or facilitating any criminal offense.
- Market manipulation, spoofing, layering, wash trading, front-running, fabricated prices or
  volumes, hidden price controls, manipulating marks/settlements, or blocking legitimate
  withdrawals or risk-reducing orders.
- Creating, helping or requesting “house-vs-user” betting features, rigged matching, hidden spreads,
  malicious admin overrides, selective freeze/seizure, fabricated chart data, deletion of audit
  logs, or other unfair or deceptive functionality.
- Violating applicable laws, including, where applicable, **PRC financial regulatory requirements
  such as 银发〔2026〕42号** and related virtual-currency risk prevention rules.

### Engineering and operational expectations

- Production or regulated use requires independent deployment hardening, authentication and
  authorization, gateway TLS/mTLS, secrets management, AML/KYC/sanctions screening, surveillance,
  customer protection, business continuity and independent audit. The repository does not supply
  these as certified production controls.
- Operators must keep append-only audit records for sensitive administrative actions and must not
  alter prices, settlement results, risk parameters, account balances or logs outside documented,
  auditable governance.
- Do not represent this project as certified, regulated, audited, endorsed by any exchange or
  licensed for any financial activity.

The maintainers may refuse support, issue requests, contributions or collaboration where this
policy is violated, and may report suspected unlawful activity where required by law.

## 中文

本政策说明 Matchengine Raft 的允许用途与禁止用途，适用于本仓库中的源代码、文档、示例、脚本、
容器镜像、架构图及衍生作品。本政策不改变 MIT 许可证；违反本政策可能导致维护者拒绝支持、拒绝
贡献或依法向主管机关报告。

### 允许用途

- 教育、教学、学术研究与技术讨论/辩论；
- 个人学习、架构实验、回放与确定性系统研究；
- 在隔离实验室环境、使用合成数据和测试账户开展性能、故障注入、持久化与恢复测试；
- **持牌**金融机构及其合格技术团队在完成自身法律、合规、安全与风险审批后开展评估、原型验证与
  集成工作；
- 改进正确性、安全性、可观测性、文档或中性基础设施质量的贡献。

### 禁止用途

- 运营、推广或提供虚拟货币交易所、交易场所、托管服务、钱包、支付服务、代币发行平台、代币化资产
  平台，或为虚拟货币及相关产品提供做市服务；
- 未经许可经营证券、期货、期权、衍生品、外汇、大宗商品、信贷、清算、结算或投资服务；
- 欺诈、诈骗、洗钱、恐怖融资、规避制裁、非法集资、传销、赌博、对赌盘或协助任何违法犯罪行为；
- 市场操纵、幌骗、分层挂单、对倒、抢跑、伪造价格或成交量、隐藏价格控制、操纵标记价/结算价、阻碍
  合法提现或风险减仓；
- 创建、协助或要求“平台与用户对赌”、操控撮合、隐藏点差、恶意管理员覆盖、选择性冻结/划扣、伪造
  K 线数据、删除审计日志或其他不公平、欺骗性功能；
- 违反适用法律法规，包括在适用情况下违反**银发〔2026〕42号**等防范虚拟货币风险相关监管规定。

### 工程与运营要求

- 生产或受监管场景需要独立完成部署加固、身份认证与授权、网关 TLS/mTLS、密钥管理、反洗钱/客户
  身份识别/制裁筛查、市场监控、投资者保护、业务连续性与独立审计。本仓库不提供上述经认证的生产级
  控制措施。
- 运营者必须对敏感管理操作保留只追加审计记录，不得绕过公开、可审计的治理流程修改价格、结算结果、
  风险参数、账户余额或日志。
- 不得将本项目宣称为经认证、受监管、经审计、获得任何交易所背书或获得任何金融业务许可的产品。

如发现违反本政策的行为，维护者可拒绝提供支持、处理请求、接受贡献或合作，并在法律要求时向主管机关
报告涉嫌违法行为。
