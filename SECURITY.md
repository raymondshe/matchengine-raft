# Security Policy / 安全政策

## English

### Scope and status

Matchengine Raft is an **experimental research and technical-evaluation codebase**, not a
production-certified or audited financial system. The repository includes lab/demo profiles with
plaintext local endpoints, numeric demo user IDs, and intentionally incomplete production gates;
see [`README.md`](./README.md), [`TODO.md`](./TODO.md) and [`AGENTS.md`](./AGENTS.md). Do not
expose the lab services to the public internet or use them with real funds or personal data.

### Reporting a vulnerability

- Report security issues **privately** through this repository's GitHub Security Advisory
  (“Report a vulnerability”) on the default branch; do not open a public issue with exploit
  details.
- Include the affected commit/version, component, impact, reproduction steps or proof-of-concept,
  and any suggested mitigation. Remove real credentials, personal data and production secrets.
- Maintainers will acknowledge reports on a best-effort basis, validate the impact, coordinate a
  fix and credit reporters where appropriate. No bug bounty, SLA or production support is offered.
- Do not test against systems, accounts or data you do not own or have explicit permission to
  test.

### Administrative and deployment safeguards

Any non-local or institutional deployment must independently provide:

- authentication, role-based authorization and least-privilege access (the demo BFF trusts
  `user_id`/API-key conventions and is not a public identity system);
- gateway TLS and service-to-service mTLS/authentication; no direct public exposure of engine,
  ledger, Raft, market-data or admin ports;
- external secret management, rotation and no committed credentials;
- dual-control or multi-party approval for sensitive actions such as changing risk/settlement
  parameters, leader transfer, snapshot/purge/rebind, quarantine actions, halts and upgrades;
- append-only audit logs with restricted access, retention and integrity verification; and
- independent threat modeling, penetration testing, monitoring, backup/restore drills and legal or
  regulatory review before handling real transactions or regulated data.

Requests for hidden price controls, blocking legitimate withdrawals or risk-reducing orders,
deleting audit logs, rigged matching or other deceptive features will be refused. See
[`COMPLIANCE.md`](./COMPLIANCE.md), [`USAGE_POLICY.md`](./USAGE_POLICY.md) and
[`ETHICS.md`](./ETHICS.md).

## 中文

### 范围与状态

Matchengine Raft 是**实验性研究与技术评估代码库**，不是经生产认证或审计的金融系统。仓库包含
明文本地端点、数字演示 user ID 以及有意未完成的生产门禁（见 [`README.md`](./README.md)、
[`TODO.md`](./TODO.md) 和 [`AGENTS.md`](./AGENTS.md)）。不得将实验室服务暴露到公网，也不得用于
真实资金或真实个人数据。

### 漏洞报告

- 请通过本仓库默认分支的 GitHub Security Advisory（“Report a vulnerability”）**私下**报告安全
  问题；不要在公开 issue 中披露利用细节。
- 请提供受影响的 commit/版本、组件、影响、复现步骤或概念验证，以及建议的缓解措施。不要在报告中
  包含真实凭证、个人数据或生产密钥。
- 维护者将尽合理努力确认报告、评估影响、协调修复并在适当时致谢报告者；本项目不提供漏洞赏金、
  SLA 或生产支持。
- 请勿测试不属于你或未经明确授权测试的系统、账户或数据。

### 管理与部署防护要求

任何非本地或机构部署都必须自行提供：

- 身份认证、基于角色的授权与最小权限访问（演示 BFF 的 `user_id`/API key 约定不是公网身份系统）；
- 网关 TLS 与服务间 mTLS/认证；不得将引擎、账本、Raft、行情或管理端口直接暴露到公网；
- 外部密钥管理、轮换机制，且不得提交真实凭证；
- 对风险/结算参数修改、leader 转移、快照/清理/重绑定、隔离、停机与升级等敏感操作实施双人复核
  或多方审批；
- 只追加、受限访问、可验证完整性的审计日志；以及
- 处理真实交易或受监管数据前的独立威胁建模、渗透测试、监控、备份恢复演练和法律/监管审查。

对于要求隐藏价格控制、阻止合法提现或风险减仓、删除审计日志、操控撮合等欺骗性功能的需求，维护者
将予以拒绝。另见 [`COMPLIANCE.md`](./COMPLIANCE.md)、[`USAGE_POLICY.md`](./USAGE_POLICY.md) 和
[`ETHICS.md`](./ETHICS.md)。
