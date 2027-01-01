# 交易所 Pro 前端

中文版白色移动客户端。本项目使用 uni-app、Vue 3、Vite、HBuilderX 和 App-Plus 技术栈。默认进入 Rust 后端驱动的平台账户。练习账户可从账户中心进入。顾客端的资金、交易、客服和内网配置见[项目运行说明](../README.md)。

登录后，顶部铃铛可打开[资金与成交通知](../README.md#资金与成交通知)。查看退款到账、平仓盈亏和手续费，按单号回查流水或带委托凭证联系平台客服。

「资金账户 → 站内收付」支持[原单退款](../README.md#站内原单退款)。展开原收款后输入部分数量或全部退回，核对原付款人 UID 和本次扣款。提交后断网时，重开页面点核对原退款。双方都能按原单查看分笔记录，也可从退款回执咨询客服。

在「账户中心 → BNB 手续费抵扣」可开启现货与逐仓 25% 手续费优惠，查看每笔实付、逐仓返还、原币结算原因和对应的账本流水。默认关闭。[平台扣费与折算规则](../README.md#现货和逐仓的-bnb-手续费抵扣)

平台首页和交易页的「闪兑」支持即时、限价和定期兑换。可选择资金或现货账户，按支付量或到账量询价，在「兑换记录」核对流水、取消限价或恢复定投，或带成交编号联系客服。管理员在工作台「闪兑与库存」从已入账的余额补充库存。[本机闪兑](http://127.0.0.1:9386/#/pages/platform/index?screen=convert) · [平台兑换与结算规则](../README.md#平台闪兑)

合约开仓时可从 K 线取价并同时设置止盈、止损。首次成交后，在「委托回报 → 查看开仓保护 → K 线复盘」核对首笔开仓和触发行情，或按事件前后独立时长回看。[开仓保护与只减仓执行规则](../README.md#合约开仓附带止盈止损)

现货买单选择「成交后止盈止损 → 锁定成交所得」，每笔买入先为后续卖单锁定。组合委托记录可查分配给止盈止损的数量和退回的尾数。[OPO 与 OPOCO 资金规则](../README.md#锁定现货买入所得)

组合单等待全成时可单独调低主单余量或后续固定数量。钱包解冻流水和工作台可回查同一笔修改。[组合单部分成交后减量](../README.md#组合单部分成交后减量)

「订单与流水 → 导出账单」可按北京时间、账户和币种或交易对保存资产流水、逐笔成交 CSV。生成后从「导出记录」下载或咨询客服。安卓手机可选下载目录，浏览器使用自身的下载功能。[账单规则](../README.md#导出资产流水与成交账单) · 小米真机

「账户中心 → 邮箱与登录设备 → 设置邮件防钓鱼码」可为绑定邮箱的邮件设置识别标记。更换时用原标记核对验证邮件，确认后可在安全记录查看生效时间。[设置与邮件核对](../README.md#邮件防钓鱼码)

## 运行

```sh
npm ci
npm run set-ip
npm run dev:h5
```

在同一局域网启动 Rust 服务（后端目录执行 `cargo run -- serve-lan`）。浏览器预览地址为 [本机 5188 端口](http://127.0.0.1:5188/)。在 HBuilderX 中打开本目录，使用“运行到手机或模拟器”可启动 Android 或 iOS 调试基座。

npm 构建使用 Node.js 22 或更新版本。锁文件使用 Vue 3.5.46、Vue I18n 11.4.24 和 Vite 6.4.6。DCloud 5.07 插件原先声明 Vite 5.2.8，项目已验证 H5 开发服务、H5 及 App-Plus 发行构建。HBuilderX 的全局插件由 IDE 管理。使用 `npm audit --registry=https://registry.npmjs.org` 可核对项目的完整依赖，添加 `--omit=dev` 可查看生产依赖。[原生翻译组件回归](tests/i18nRuntime.test.js) · [Vite 支持版本](https://vite.dev/releases)

2026 年 11 月 29 日按当前锁文件向 npm 官方注册表复查，完整依赖和仅生产依赖两次查询均返回 0 条已知公告。此前记录的 21 个受影响节点属于旧依赖树。现在锁定的 `@intlify/message-resolver` 为 9.1.11、`@intlify/core-base` 为 11.4.24、`@vue/server-renderer` 为 3.5.46。此结果覆盖 npm 已收录的依赖公告，原生基座、系统 WebView、设备签名桥和服务端资金授权需要单独验证。[npm audit](https://docs.npmjs.com/cli/v11/commands/npm-audit/) · [翻译组件公告](https://github.com/advisories/GHSA-p2ph-7g93-hw3m) · [Vue 渲染器公告](https://github.com/vuejs/core/security/advisories/GHSA-g2v6-rqmx-r4w6)

Android 使用 Keystore 设备签名并加密保存会话。iOS App 的 `exchange-apple-device` 原生插件使用系统密钥签名并将会话存入本机钥匙串。HTTPS 顾客 H5 和工作台使用浏览器密钥签名和 AES-GCM 会话加密，普通 HTTP 内网页面使用安装凭据。账户页可查看当前保护方式，换机需通过邮箱验证。正式 H5 使用 HTTPS 和 WSS，专用内网预览可通过 HTTP 调试。[设备与发行配置](../README.md#邮箱和单设备保护) · Android 真机截图 · iOS 模拟器截图

「账户中心 → 邮箱与登录设备 → 绑定验证器」支持扫码或手动设置六位动态码。请将恢复凭据单独保存在设备以外。启用后，登录、改密、变更提币地址与白名单、确认提币、C2C 放币与 U 商快速结算都需要当次动态码。在登录页选择「验证器遗失」可以使用绑定邮箱与恢复凭据处理。解除后会退出所有设备，并暂停提币和 C2C 交易 48 小时。[验证器与离线恢复](../README.md#验证器动态码与离线恢复) · 真机设备状态 · 真机放币核对

「资产 → 链上充币 → USDT → TRON」的到账记录可展开查看固化区块和链上时间，并从原凭证联系平台客服。旧充值的复核状态与新入账一起展示。[TRC20 充值凭证说明](../README.md#trc20-充值的固化区块与历史复核) · 真机区块凭证 · 真机客服回复

平台首页「买币」打开快捷买卖。选择方向、CNY 或 USDT 及支付方式后，可在 60 秒报价内核对商家、保证金及金额。订单回执保留输入条件和结算进度。账户中心「邮箱与登录设备 → 更换密码」使用当前密码与本次会话的邮箱码，更换后需重新登录。真机报价 · 真机回执

「账户中心 → U 商中心 → 我的广告」可按状态翻页，发布、暂停、恢复、编辑和关闭固定价广告。确认页列出本次将冻结或解冻的 USDT。每笔订单可查成交版本和付款截止时间，商家改价后仍会按原单履约。卖方在「变更记录」可逐版核对数量和库存流水，提交后掉线可查回原操作。[打开局域网 U 商中心](http://192.168.1.100:9386/#/pages/platform/index?screen=p2p&mode=merchant) · 真机编辑广告 · 真机广告变更记录

「退出 U 商」显示本次保证金和平台配置的售后保障期。受理后，「最近退保记录」会更新关闭广告数量、已退库存、最早退款时间和待处理事项。实退保证金到账后可在「退保记录」查看原因、完成时间及资金流水关联号。断线可按「查询原退保申请」找回原结果。真机复核状态 · 真机退保回执

| 命令 | 用途 |
| --- | --- |
| `npm run dev:android` | 经 HBuilderX 运行到型号以 22 开头的无线 Android 真机。连接多台符合条件的设备时，在 `--` 后指定其中一台的 adb 序列号 |
| `npm run build:h5` | 生成 `dist/build/h5` 静态站点 |
| `npm run setup:test-login` | 通过本机 Rust 服务的开发信箱注册专用普通顾客，重复执行可核对已有测试账号 |
| `npm run build:h5:lan` | 为内网调试生成 `dist/lan/h5`，使用已准备的测试登录表单 |
| `npm run build:app` | 从 `.env.production.local` 或环境变量读取 `VITE_PLATFORM_API` 的 HTTPS 地址并生成 `unpackage/dist/build/app-plus` 发行资源 |
| `npm test` | 验证订单状态、冻结与解冻、手续费、保证金、兑换、定投和资金流水 |
| `python3 scripts/update-snapshot.py` | 从公开接口更新随包提供的行情快照，需要 Python 3 和 curl |

「当前委托 → 批量撤单」支持现货、ETH 逐仓和 U 本位合约。确认前可选交易对、方向和委托类型，查看预计解冻额与逐仓还款上限。核对后发生的部分成交可从批次回执回看 K 线。真机回执 · 已成交部分 K 线

「K 线 → 日期 → 定位到时间 → 粘贴时间戳」支持 Unix 秒、毫秒、微秒、纳秒和带时区的 ISO 日期时间。粘贴后可以预览换算结果，指定目标蜡烛距左侧的百分比。精度高于毫秒的输入取所在毫秒。切换 UTC、北京时间或 K 线周期后仍可按原始成交时间复盘。真机时间输入 · 真机毫秒定位

手机普通 K 线默认使用右侧价格轴。周期、行情来源、更多和全屏位于同一行。点底部日期区间可定位历史，指标和画线在「⋯」中，全屏也可直接打开。行情详情图下的「盘口」和「资料」按需展开。回拨日的重复时刻可按 UTC 偏移分别定位。小米普通图 · 小米全屏图

行情大厅可以在本站现货、本站永续和币安现货间切换。同一交易对在不同市场使用各自的成交、K 线和盘口。点本站行情的「最近成交」可回到该笔成交所在蜡烛，再将实际成交价带入现货限价单或永续委托。

「K 线 → 日期 → 按日历周期」可选任一天定位到其自然日、周、旬、月、季、半年或年。图下方可连续翻页。「坐标与缩放 → 自定比例」可按 1% 调整左右锚点，适用于横向缩放和每屏根数。真机历史日历 · 真机缩放比例

买方可从「我的订单 → 取消订单」核对未付款金额与取消原因。卖方从首页待办或「我的订单 → 待确认取消」处理。双方可从订单回执查本单托管款和各自的邮件记录。真机 C2C 取消回执

「日期 → 固定」可以按相同 K 线周期逐月、逐周复盘。查看完整日期区间时可用「区间首根」和「区间末根」快速定位，保留当前缩放比例。真机固定小时线

「C2C 交易大厅 → 订单消息」提供订单回执、对方最近留言和未读聊天。付款时限按照最新服务端回执显示，待付款订单过期后会收起收款资料。真机订单消息 · 真机付款期限

「C2C 交易大厅 → 我的订单 → 待我回应」汇总与当前账户有关的托管申诉。交易对方可回复协商结果，发起人可核对后撤回，也可请求客服介入。已付款订单撤回申诉后恢复待放币，卖方核实到账并完成本单邮箱验证后，买方可在「订单回执」查看 USDT 入账。[局域网联调大厅](http://192.168.1.100:9387/#/pages/platform/index?screen=p2p&mode=orders)

在「客服中心 → 新建会话 → 选择业务回执」可选择本人历史充值、提币、划转和交易委托，再就这笔账本记录联系平台。会话里可查看当前凭证和首次咨询时的记录，委托回执也可以进入逐笔成交 K 线。原业务页面提供直接咨询入口。[资金客服使用说明](../README.md#从资金凭证联系平台客服)

在「我的订单 → 查看复核进度」可登记原路退款、对到账提出异议及核对本人的入账凭证。「待我回应」会展示当前账户需要处理的退款。[人民币原路退款核对](../README.md#人民币原路退款核对) · 小米真机退款回执

### 批量划转

在资金账户选择「账户划转 → 批量划转与记录」，或从全部服务进入[批量划转](components/platform/TransferBatch.vue)。可逐笔填写或一次填入多个币种。整批预览后 60 秒内确认，按合计核对可用余额。网络中断时点核对原申请，收到整批回执后可以核对任一笔流水或咨询客服。详见[金额校验](utils/transferBatch.js)与[测试](tests/transferBatch.test.js)。

### 客服服务评价

结束有工作人员答复的普通客服会话后，可在[服务评价](components/platform/SupportQuality.vue)选择星级和解决状态。选择「未解决」并勾选站内回访后，管理员可发来独立回访消息。从「原会话」与「查看回访」可互相切换。等待回访时可以在原会话撤回，收到回复后请进入回访会话查看最新消息再确认。仅本人及管理员可见评价。参见顾客评价页、回访聊天和确认结果。

## 顾客端架构

| 入口 | 职责 |
| --- | --- |
| `main.js`、`App.vue`、`manifest.json` | 创建 Vue 应用，管理前后台生命周期和平台配置 |
| `pages.json`、`pages/main/main.vue` | 声明路由，在主页面壳中组织首页、行情、交易、合约和资产五栏 |
| `pages/`、`components/` | 二级业务页，共用导航、盘口、K 线图、订单表单和确认弹窗 |
| [转出保护](components/platform/OutboundGuard.vue)、[用量核验](utils/outbound.js) | 从账户中心、提币、付款或 C2C 卖出进入。滚动 24 小时限额按币种计量，支持 1 至 7 天锁定和断线回执核对。参见[规则](../README.md#转出保护)和[三端联调](../README.md#转出保护联调)。 |
| [充值未到账查询](components/platform/DepositCheck.vue) | 从充币页查本人入账，支持查看入账明细、历史查询和客服核对。见[查询校验测试](tests/depositCheck.test.js)。 |
| [定时限价委托](utils/orderTicket.js) | 现货与逐仓支持定时下单、到期解冻和还款、截止时刻 K 线和客服凭证。见[专项测试](tests/spotDeadlines.test.js)。 |
| [合约风险总览](components/platform/ExposureView.vue)、[双端金额校验](../shared/security/exposure.js) | 从合约当前仓位或合约盈亏进入，按方向查看风险分布，支持涨跌幅、指定标记价与逐笔筛选。减仓和调杠杆重新读取真实持仓。见[规则](../README.md#合约风险总览)与[校验测试](tests/exposure.test.js)。 |
| [现货成本与盈亏](components/platform/SpotBasis.vue)、[金额与范围校验](../shared/security/spot-basis.js) | 从资产分析或下单区进入，对照卖出记录、成本来源与原始流水。跨钱包转回后可查[原始批次和划转路径](components/platform/CostPath.vue)，从每一步进入对应钱包流水。见[计算规则](../README.md#现货成本与盈亏)。 |
| [余额走势](components/platform/BalanceDays.vue)、[互动曲线](components/platform/BalanceLine.vue)、[数据核对](utils/balanceDays.js) | 可从[资金流水](components/platform/OrderHistory.vue)进入或指定账户查看，按日和区间[导出账单](components/platform/AccountStatements.vue)。查询与导出可用北京时间、UTC。参见[使用说明](../README.md#原币余额走势)。 |
| [客服会话](pages/support/index.vue)、[图片预览](components/platform/SupportPhotos.vue)、[本机遮挡](components/platform/ChatPhotoMask.vue) | 在当前工单发送截图、查看大图、核对发送结果。参见[查看期和权限](../README.md#客服图片与隐私遮挡)。 |
| [邀请返佣](components/platform/InviteView.vue)、[校验与结算精度](utils/invite.js) | 注册绑定、设置现货与逐仓及永续的好友比例、核对到账与原始成交、划转和客服凭证。参见[活动规则](../README.md#邀请返佣) |
| [盈亏全平](components/platform/PnlTarget.vue)、[逐仓汇总](components/platform/PnlFrame.vue)、[试算校验](utils/pnlTarget.js) | 按账户总浮动盈亏设置止盈或止损，核对触发金额、成交与余仓。参见[使用说明](../README.md#按总盈亏全部平仓)和[联调](../README.md#盈亏全平联调)。 |
| [资产分析](components/platform/PortfolioView.vue)、[冻结明细](components/platform/ReserveSheet.vue)、[估值复算](utils/portfolio.js) | [首页和钱包](components/platform/EquitySummary.vue)共享隐藏偏好，按账户和币种查净资产、负债和浮盈亏。从逐笔冻结进入委托、流水或客服。参见[规则](../README.md#资产分析与冻结明细)和[联调](../README.md#资产分析联调)。 |
| [冰山委托](components/platform/IcebergInput.vue)、[分段校验](utils/iceberg.js) | 现货和逐仓固定限价可选择展示量，核对整笔冻结、补量队列和客服回执。参见[规则](../README.md#冰山委托)和[联调](../README.md#冰山委托联调)。 |
| [分批委托](components/platform/ScaledOrders.vue)、[逐档复算](utils/scaled.js) | 一次提交现货、逐仓或永续限价单。支持按价格分配数量、指定仓位只减仓、逐档撤销和断线后核对回执。参见[规则](../README.md#分批委托)和[联调](../README.md#分批委托联调)。 |
| [现货网格](components/platform/SpotGrid.vue)、[价格与费用复算](utils/spotGrid.js) | 支持等差、等比、逐格配对和触价停止。从现货与 K 线定位计划，单独撤销一格或停止整个计划。参见[规则](../README.md#现货网格)和[联调](../README.md#现货网格联调) |
| [TWAP 分时委托](components/platform/TwapView.vue)、[拆单与费用核对](utils/twap.js) | 现货、逐仓、永续开仓与指定持仓减仓。支持延迟、顺延、断线核对、暂停恢复和客服凭证。参见[规则](../README.md#twap-分时委托)和[联调](../README.md#twap-分时委托联调) |
| [断线撤单保护](components/platform/DisconnectView.vue)、[前台心跳](services/disconnect.js)、[截止和回执核验](utils/disconnect.js) | 勾选现货、逐仓与永续开仓挂单。支持核对申请、关闭保护、断线重连和逐笔解冻凭证。详见[规则与验证](../README.md#断线撤单保护)。 |
| [交易冷静期](components/platform/TradingCooling.vue)、[确认与明细核对](utils/tradeCooling.js) | 合约开仓与杠杆借款分别设置，支持撤单预览、断线核对和客服凭证。参见[规则](../README.md#交易冷静期)和[联调](../README.md#交易冷静期联调) |
| [参考价状态](utils/referenceWindow.js)、[计价来源预检](../客服管理端/reference-review.js) | 交易页点价格查看采样有效期、断网到期与恢复行情。管理员可预检双源及核对首次绑定凭证。 |
| [双源永续合约计价](components/platform/DualPrice.vue)、[双端报价校验](../shared/security/dual-reference.js) | 从游客页、合约页、资金费采样与强平回执查询原始报价。[9393 联调与报价规则](../README.md#双源永续合约计价) |
| [单期资金费自动补足](components/platform/FundingCover.vue)、[金额与回执校验](utils/fundingCover.js) | 查看当前缺口，按单个合约和一期结算设置 USDT 上限、最低保留额，核对划转及剩余缺口，从流水或盈亏明细联系在线客服。[结算与测试说明](../README.md#单期资金费自动补足) |
| [合约计算器](components/platform/PerpCalculator.vue)、[参数与金额核对](utils/perpCalculator.js) | 按数量或预算试算开仓、对比五档杠杆，支持持仓平仓试算。带入前复核费率、余额和持仓，用户单独确认委托。 |
| [逐仓杠杆上限](components/platform/MarginLimit.vue)、[额度复算](utils/marginLimits.js)、[设置版本核对](../shared/security/margin-limits.js) | 按交易对选择五档上限，核对可借额、借后杠杆和超限缺口。额度选择 · 自动借款 · [规则和联调](../README.md#逐仓杠杆上限) |
| [逐仓利息日账单](components/platform/InterestDays.vue)、[金额校验](../shared/security/interest-days.js)、[测试](tests/interestDays.test.js) | 每日产生和实付按计息时点区分，可切换北京时间与 UTC，查看跨日期间并核对还款凭证。 |
| [逐仓利息账单](components/platform/MarginInterest.vue)、[逐笔核验](utils/marginInterest.js) | 按交易对和币种查看期初欠息、付息、应计利息和未来 24 小时估算。可仅还利息，从明细核对原流水或咨询客服。 |
| [多账户还款](components/platform/WalletRepay.vue)、[试算与回执校验](utils/walletRepay.js) | 从资产和逐仓选择负债及扣款顺序，核对逐笔本息、定位原流水、断线取回回执或咨询客服。见[规则和联调](../README.md#逐仓多账户还款)。 |
| [手续费账单](components/platform/FeeCosts.vue)、[金额校验](../shared/security/fee-costs.js)、[测试](tests/feeCosts.test.js) | 按市场、日期和扣费币种查看净支出，从明细追溯 XLAN、VIP 和好友返费，支持按委托查账和客服咨询。 |
| [XLAN 持币保护](components/platform/XlanLimits.vue)、[校验](../shared/security/xlan-holding.js)、[测试](tests/xlanHolding.test.js) | 自动跟随已达到的持币门槛或选定固定档。锁仓计入持有量，手动保留额和每日额度继续生效。设置 · 试算 · [持币保护说明](../README.md#xlan-持币保护) |
| [XLAN 手续费设置](components/platform/XlanLimits.vue)、[试算](components/platform/XlanFeeHint.vue)、[额度校验](utils/xlanRules.js) | 现货、逐仓、永续分别选择关闭、累积或抵扣。支持保留余额、每日共享额度、历史版本复用和逐笔核对。详见[规则与联调](../README.md#xlan-分市场设置与每日限额)。 |
| [活期奖励复投](components/platform/EarnRollSheet.vue)、[授权记录](components/platform/EarnRules.vue)、[凭证校验](../shared/security/earn-reinvest.js) | 在持仓页选择本次复投或授权累计上限，从结算凭证逐笔核对奖励、现货扣款和活期入账。见[规则和联调](../README.md#活期奖励复投)。 |
| [XLAN 奖励池](components/platform/LaunchPool.vue)、[金额与回执校验](utils/launchpool.js) | 从资金账户或平台币权益投入、赎回、核对原申请，到期后从发奖回执转到现货流水或咨询客服。见[规则和联调](../README.md#xlan-奖励池)。 |
| [条件单成交复盘](components/platform/ExitReview.vue)、[三端金额校验](../shared/security/exit-review.js) | 按实际成交量查看差额，区分行情、成交价、换手和手续费影响。支持带单咨询。[计算规则](../README.md#合约条件单成交复盘) |
| [目标触发价](components/chart/ExitTarget.vue)、[试算与回执核对](utils/exitTargets.js) | 从 K 线为单笔仓位按净盈亏或收益率分别试算止盈、止损。可核对两侧估算、修改时重算或沿用原价。[试算口径和执行限制](../README.md#按净盈亏或收益率设置触发价) |
| [合约分档止盈止损](components/platform/ExitLadder.vue)、[档位及回执校验](utils/exitLadder.js) | 按可平数量分 2 至 5 档，分别设置触发与执行方式。支持 K 线标注、换手、断线核对、整组记录和客服咨询。见[交易规则及联调](../README.md#合约分档止盈止损)。 |
| [批量调杠杆](components/platform/LeverageBatch.vue)、[试算与回执核对](../shared/security/leverage-batch.js) | 同一合约可按多空方向、全部匹配或跨页指定仓位调整杠杆。查看试算、回执及断线核对。 |
| [同向减仓](components/platform/PositionReduce.vue)、[回执校验](utils/groupReduce.js) | 合约页按币种和方向汇总可平量，按数量或比例试算。支持先开先平、后开先平、等比例，逐笔追溯成交、断线恢复和携带客服凭证。见[规则与联调](../README.md#同向减仓)。 |
| [合约盈亏](components/platform/FuturesPnl.vue)、[账单校验](utils/futuresPnl.js) | 平台账户按日核对合约钱包的结算、费用、赔付和划转，查看区间盈亏及向客服提供单笔凭证。参见[计算方式和联调](../README.md#合约盈亏分析) |
| `api/market.js` | 通过 `uni.request` 读取公开现货与合约数据 |
| `services/market.js`、`services/detail.js` | 刷新、缓存、数据时效和历史快照回退 |
| `services/account.js`、`services/ledger/` | 持久化本机账户，分别处理现货、合约、杠杆、C2C、闪兑和赚币 |
| `data/`、`static/`、`styles/`、`utils/` | 带时间的本地行情、币种图标、白色主题、导航和格式化 |

## 本地练习账户的业务

| 模块 | 可操作的路径 |
| --- | --- |
| 首页、行情 | 总资产估值及隐藏、七日持仓参考走势、搜索、自选收藏、涨跌幅和成交额排行、USDT／USDC／BTC 计价筛选 |
| 行情详情 | 秒线至月线、日期区间与定位、画线、技术指标、成交量、深度、逐笔成交和一次性价格提醒 |
| 现货 | 市价、限价、止损限价、按余额比例填单、确认、冻结、成交、撤单、手续费及订单历史 |
| U 本位永续 | 逐仓多空、市价与限价、杠杆倍数、标记价格图、挂单、撤单、持仓盈亏、平仓和模拟强平 |
| 逐仓杠杆 | 划入划出 USDT，借款、计息、还款、现货模拟买卖和清算 |
| 资产 | 分账户余额、冻结和负债、资产分布、模拟充提、跨账户划转与流水 |
| 闪兑、定投、赚币 | 即时报价与过期刷新、限价兑换与取消、定投周期与余额不足恢复、活期申购计息及赎回 |
| C2C | 练习报价、方向与方式筛选、模拟资金冻结、付款确认、放币、取消及超时退回 |
| 广场、学院、账户 | 本机笔记、回复、点赞收藏、入门课程、通知、昵称和资产可见性偏好 |

现货初始可用余额含 10,000 USDT 和四种样例持仓。资金、合约及 C2C 法币账户另有演练余额。C2C 法币单独展示。总资产中的七日折线以当前持仓数量和历史币价回算。

现货每 15 秒尝试刷新，成功连接的盘口每 12 秒更新。项目随包提供 31 个现货交易对和 6 个永续合约的历史数据。公开接口无法连接时，界面显示快照状态。资产价格均引用市场数据，钱包与交易结果只写入本机。

模拟现货按观察到的最新价格成交，手续费为收到资产的 0.10%。永续合约按标记价模拟成交，开平仓费率为 0.04%，维持保证金率固定为 0.5%。委托检查、强平、到价提醒和定投在客户端前台收到行情时执行。

## 专业 K 线

平台账户在普通委托、止盈止损和 OCO 确认前可选择自成交保护方式。打开一笔保护回执即可查看新单和原挂单的处理量、实际解冻额和相遇时刻的 K 线。回执与图表随 UTC 或北京时间一起切换。[规则与接口](../README.md#自成交保护与-k-线复盘) · 真机复盘

在「逐笔成交」点「回看成交 K 线」，可以按本人委托中的任意一笔实际成交定位。切换秒、分、周、月线或 UTC 与北京时间，价格标记仍对应同一次撮合。「下单至成交」显示这笔成交的等待区间。真机秒线与成交价

打开「合约 → 展开 K 线 → ⋯ → 持仓线 → 持仓 → 市价全平」，可以同时核对账户的多、空仓、待撤委托和止盈止损。「平仓记录 → 未平余量」支持逐笔查成交，并可给指定的剩余仓位重新设置限价或市价止盈止损。真机全部平仓 · 余仓止损确认

从「行情」打开交易对即可看图。BTC、ETH、BNB、SOL 各有独立的 USDT 现货成交图，ETH 逐仓与同交易对的现货共用成交簿。合约和逐仓页面可同时查阅本站风控标记价与成交图，合约另提供币安实时标记价及公开历史归档。图中的日期按当前显示时区解读，默认北京时间，点右下角时区可快速切换 UTC 和上次使用的当地时区，也可按城市、地区、时区名或 UTC 偏移查找。

- 点图表右上角「⋯ → 坐标与缩放」打开坐标设置。时间轴可以围绕左端、中心、右端或点选的 K 线缩放。选中后会显示竖虚线。「＋」「−」和拖动底部刻度沿用该锚点，横向比例显示当前每屏约容纳的根数，可点 30、60、120、240 根，也可在提示范围内输入整数后点「应用」。这个范围按当前绘图区宽度更新。双指和滚轮围绕手势位置缩放。价格轴支持左右切换、拖动、自动适配、线性、百分比和对数刻度。真机自定义横向比例
- 「日期」提供 23 个快捷范围。最近区间包含近 1 分钟至近 1 年及全部历史，日历区间可看今天、昨天、本周、上周、本月、上月、本季、上季、本半年度、上一半年度、今年和去年。周一为一周的起点。选定区间后在图下点「上一天」「下个月」等按钮可以连续翻页。日历及整日区间按当地日历翻页，精确到时刻的自定义区间按实际时长移动。自定义区间可选整日，也可分别输入起止日期和时分秒。结束时间含输入的整分钟或整秒。切换显示时区会重新格式化标签，历史定位后更换周期会保留正在查看的时间。公开合约标记价的最小粒度为 1 分钟。真机日期面板 · 真机相邻日历区间
- 点「⋯ → 区间统计」可核对屏内 K 线的最高、最低、涨跌幅和基础币成交量。涨跌幅从第一根开盘算到最后一根收盘，边缘部分可见的蜡烛也计入统计。平移和缩放会同步更新读数。真机秒级区间
- 在「精确到时间」或秒线的「定位到时间」点时间框右侧箭头可滚动选择时、分、秒。已有输入会成为初始选项，点「完成」才应用。真机时分秒选择
- 「指标」可切换 MA、EMA、BOLL、BBI，另有成交量、MACD、RSI、KDJ、WR、DMI、OBV。「画线」含十种工具，可选自由、弱吸附或强吸附。「管理本图画线」可逐条锁定或隐藏，也能从锚点定位日期、设价格提醒或填入委托。图形按行情来源和交易对保存在当前设备，交易回执在服务端保留已确认的原始锚点。[操作说明](../README.md#k-线画线锚点提醒与取价委托)
- 选择「画线 → 区间量尺」，依次点两个时间与价位，可查看价差、涨跌幅、经过时间和相隔的实际根数。切换 UTC、北京时间或价格刻度后仍可查看相同的时间和报价。真机区间量尺
- Rust 的 `GET /api/klines` 接受 `source`、`symbol`、`interval`、`startTime`、`endTime` 和 `limit`。时间参数使用毫秒，响应中的六列依次为开盘时间、开、高、低、收和成交量。站内行情按成交顺序汇总，未成交的时段留空。秒线最新视图约每秒拉取增量，其余周期每 10 秒刷新，历史按需分页。公开源离线时，图表显示有来源的历史快照及其日期。
- 本站标记价来自风控实际采纳的价格，每次采样保留上游毫秒时间。公开合约标记价及归档提供从 1 分到 1 月的 15 种周期，成交量选项仅显示在交易行情上。归档页面显示已发布数据的截止时间。切换实时源与归档会保留所选历史区间。[公开历史文件与校验](https://github.com/binance/binance-public-data)
- 登录后在「合约 → 展开 K 线 → ⋯ → 持仓线」查看所选仓位。点图上价格标签可核对开仓价、标记价、本仓强平触发价、配对结算触发价和当前可平数量。「适配持仓价」将这些价格纳入纵轴。明细中的「填写只减仓委托」进入下单页，由用户核对数量和价格后确认。
- 点「⋯ → 取价下单」可从所选蜡烛的开、高、低、收或主图落点填入限价。支持 GTC、IOC、FOK 和只挂单。[现货与逐仓独立限价](../README.md#现货和逐仓指定时间到期)、合约开仓和只减仓限价单还可选择 GTD，按北京时间指定截止点，到期从原委托回报复盘。[合约到期与资金释放](../README.md#合约限价单按指定时间到期)确认后可看逐笔回报，点「回看取价 K 线」可按原来源和周期定位到取价标记。真机两档成交 · 原价复盘
- 交易页点「展开 K 线 → ⋯ → 我的交易」，可在最新图上拖动委托标签改价，再核对剩余数量和冻结额后提交。「适配委托价」将挂单纳入纵轴，「回最新看委托」从历史区间返回。同价多笔挂单可以单选。点「改单记录」可核对原单、接续委托和本次逐笔成交。真机拖动委托 · 真机逐笔成交
- 「⋯ → 市场深度」显示所选市场的当前累计买卖盘和价差。可触摸或拖动到具体价位，选择累计数量或累计金额，按数量估算跨档成交均价。点「档距」可按价格合并买卖盘，再核对组内的实际挂单价。选择本站挂单档位后可将价格填入同一交易市场的委托表单。历史 K 线中打开深度面板也会显示盘口自身的时间。真机深度曲线 · 跨档成交后盘口
- 「持仓线 → 止盈止损」可在主图取价，为所选合约仓位设置标记价或成交价条件。待触发期间点「聚焦止盈止损」可拉开触发线，点「适配持仓价」可同时看到维持保证金边界。点价格标签可查看条件与委托，通过条件记录可以逐笔核对成交、撤回挂单余量。真机聚焦视图 · 成交详情
- Rust 的 `/api/klines` 默认返回原有六列数组。添加 `details=true` 可同时读取 `source`、`status`、`asOf`（毫秒）及 `rows`。合约历史归档使用 `source=mark-archive`，合约风控标记价使用 `source=venue-mark`，同次采纳的永续指数价使用 `source=venue-index`，逐仓现货参考价使用 `source=venue-margin-mark`。合约标记价历史保留原风控样本，行情来源切换时间随 HTTP 和 WebSocket 行情一起返回。设备上的本站行情快照按后端地址、行情来源、交易对和周期保存。

## 练习账户验证记录

Android 无线调试真机为 Xiaomi 2206123SC。已实际点击五栏导航、自选交易对、K 线周期，完成限价挂单和撤单，核对等额模拟充提的正负流水，并展开合约标记价格图。验收截图保存在 artifacts。

真机还验证了前台刷新行情时保留未提交的委托，以及点选 K 线读取 OHLC。H5 交互覆盖现货、合约、资金、闪兑、赚币、C2C、杠杆、定投、限价闪兑、广场笔记和学院收藏，同时检查了 320、390、768 和 1280 像素宽度。发布资源分别通过 H5 和 App-Plus 构建，当前 Android 通过 HBuilder 标准调试基座运行。

「链上充币」按币种和网络显示本人地址、可保存的收款二维码与逐笔充值记录。Ethereum 原生 ETH 直接转入会在区块最终确认后自动到账。回执列出链上原始数量、实际入账额和尚余的尾数。从回执可进入客服会话，也可将资金划入现货。小米真机 ETH 收款 · 从原始凭证联系坐席

平台账户现已接入邮箱与单设备登录保护、四个现货市场的站内撮合、双链 USDT 和原生 BTC/ETH/BNB/SOL 到账核验、Ethereum USDT/ETH、TRON USDT、BNB Smart Chain BNB 与 Bitcoin BTC 的链上提币、U 商真实订单、客服与后台。内网调试和主网接入条件见[项目运行说明](../README.md)。本项目以币安 Pro 的公开导航和业务流程为参考，尚未完成与指定币安客户端版本的全量一致性验收。

从「订单与流水 → 合约止盈止损」点「回看触发 K 线」，可核对实际触发价、设定触发线、来源和毫秒时间，并按同一时刻换周期复盘。跟踪单还可查看原始参考与激活行情。小米真机触发价

新设止盈、止损或跟踪止损时，可选择「继续保护持仓」。对手平仓并换手后，点「查看整组保护」核对原授权和接续的数量、跟踪高低点、时间及时区。从持仓风险页点「在 K 线查看」可以聚焦所选接续仓位的触发线。整组撤销后，若网络中断，可在原记录中查回同一操作结果。[合约保护规则](../README.md#对手换手后的合约保护) · 真机换手记录

在合约 K 线上点「持仓线 → 跟踪止损」可从图上选激活价。回调率支持 0.1% 至 20%。激活前主图显示激活线，激活后显示动态高点或低点及回调触发线。点击价格标签可查看当前仓位条件，成交后可展开逐笔价格、数量与时间。提交时断线可在该仓位的设置中查询原回执。真机跟踪线 · 部分成交回执

## 参考与素材

- 产品结构参考 [币安官方 App 首页导航](https://www.binance.com/en/support/faq/detail/d46e24e2bd204adda8a0537118ec80b8)。
- 闪兑与 C2C 操作参考 [币安闪兑说明](https://www.binance.com/en/support/faq/detail/e8c7579382ea403aa4a4a6eec469659d) 和 [币安 C2C 客户端说明](https://www.binance.com/en/support/faq/detail/360039384951)。
- 数据来源为 [币安公开行情接口说明](https://github.com/binance/binance-spot-api-docs/blob/master/faqs/market_data_only.md) 和 [币安公开历史数据](https://data.binance.vision/)。
- 币种图标的出处与许可证见 [图标说明](static/coins/NOTICE.txt)。[学院配图](static/academy.webp) 由内置 ImageGen 生成。

<details>
<summary>白色学院配图的生成提示词</summary>

Wide editorial product photograph / 3D still life for a white-mode Binance Academy learning card. A miniature open ivory book with metallic gold page edges, and one gold coin with a stamped geometric BNB diamond emblem tilted on the book at the right, a second rim in background. Iconic sculptural collectible, clean satin gold bevels, immaculate white matte surfaces and very soft warm gray contact shadows. High key natural studio light, all-white seamless backdrop and floor, high detail. Objects grouped tightly on the right half in a dynamic diagonal, wide negative space on the left, seamless white edge. 2.5:1 landscape; no text, letters, labels, UI, watermarks, backgrounds of any dark color.

</details>
