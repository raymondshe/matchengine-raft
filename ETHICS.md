# Ethics / 工程伦理

## English

Matchengine Raft is developed as neutral technical infrastructure. Contributors and users are
expected to preserve the following engineering ethics:

- **Real matching only.** The matching core matches genuine buy and sell orders by price-time
  priority. Do not add “platform vs. user” betting, rigged fills, hidden slippage, fake liquidity
  or house accounts designed to profit from customer losses.
- **No hidden price or risk controls.** Do not add undocumented price injection, mark/settlement
  manipulation, selective liquidation rules, punitive slippage, hidden freezes, blocked
  risk-reducing orders, or any mechanism that lets an operator change outcomes without public,
  auditable rules.
- **Transparent and reproducible calculations.** Documented formulas, inputs and reference data
  must be reproducible. Administrative price/risk changes must be explicit, authorized, audited
  and outside the matching hot path.
- **Auditability and least privilege.** Sensitive operations require strong authorization, dual
  control or multi-party approval where appropriate, immutable audit logs and least-privilege
  access.
- **User and public safety.** Do not request, build, market or operate features for fraud, market
  abuse, unlicensed financial services, virtual-currency trading, gambling, money laundering or
  evasion of law or sanctions.
- **Honest limitations.** State clearly that this is experimental reference software, not
  audited production or investment advice; do not misrepresent certifications, affiliations or
  regulatory status.
- **Refuse unlawful requests.** Requests to add price manipulation, withdrawal blocking, rigged
  matching, illegal virtual-currency services or other deceptive features should be refused and,
  where appropriate, documented.

See [`COMPLIANCE.md`](./COMPLIANCE.md) and [`USAGE_POLICY.md`](./USAGE_POLICY.md) for the binding
project policy.

## 中文

Matchengine Raft 以中性技术基础设施为目标进行开发。贡献者与使用者应遵守以下工程伦理：

- **真实撮合。** 撮合核心仅按价格—时间优先原则撮合真实买卖订单；不得加入“平台与用户对赌”、操控
  成交、隐藏滑点、虚假流动性或旨在从客户亏损中获利的平台账户。
- **不得隐藏价格或风险控制。** 不得加入未公开的插针、篡改标记价/结算价、选择性强平规则、惩罚性
  滑点、隐性冻结、阻碍风险减仓，或任何允许运营者绕过公开、可审计规则改变结果的机制。
- **计算透明可复现。** 文档化公式、输入与参考数据应可复现；管理员调整价格/风险参数必须明确授权、
  全程审计，并位于撮合热路径之外。
- **可审计与最小权限。** 敏感操作必须具备严格授权、必要的双人复核或多方审批、不可删除的审计日志
  与最小权限访问。
- **用户与公共安全。** 不得要求、实现、推广或运营用于欺诈、市场操纵、无牌金融服务、虚拟货币交易、
  赌博、洗钱或规避法律与制裁的功能。
- **诚实说明局限。** 明确说明本项目是实验性参考软件，不是经过审计的生产系统或投资建议；不得虚假
  宣传认证、关联关系或监管状态。
- **拒绝违法需求。** 对于要求增加控价、阻止提现、操控撮合、非法虚拟货币业务或其他欺骗性功能的
  需求，应明确拒绝，并在适当时留痕记录。

具有约束力的项目政策见 [`COMPLIANCE.md`](./COMPLIANCE.md) 与 [`USAGE_POLICY.md`](./USAGE_POLICY.md)。
