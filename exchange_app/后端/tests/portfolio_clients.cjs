const assert = require('node:assert/strict')
module.exports = async function ({
  q,
  browser,
  origin,
  field,
  click,
  reply,
  commandReply,
  customerLogin,
  deskLogin,
  capture,
  signedRoutes
}) {
  let active,
    stage = 'customer login'
  const errors = []
  const size = (p, width) =>
    p.setViewport({ width, height: width < 600 ? 860 : 990, isMobile: width < 600, hasTouch: width < 600 })
  async function client(width) {
    const ctx = await browser.createBrowserContext(),
      p = await ctx.newPage()
    p.setDefaultTimeout(15000)
    p.on('pageerror', (e) => errors.push({ stage, error: String(e.stack || e).slice(0, 620) }))
    await size(p, width)
    active = p
    return p
  }
  const wait = (p, s, t) =>
    p.waitForFunction(
      (s, t) => [...document.querySelectorAll(s)].some((el) => el.innerText.includes(t)),
      {},
      s,
      t
    )
  async function fit(p) {
    for (const w of [320, 360, 430, 390]) {
      await size(p, w)
      await p.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))))
      const issues = await p.evaluate(() => {
        const elements = [
          document.documentElement,
          ...document.querySelectorAll(
            '.balance-days,.daily-head,.daily-grid,.day-detail,.day-entry,.balance-days .pair,.portfolio-page,.reserve-entry,.portfolio-page .line,.equity-summary,.sheet-content,.support-receipt,.group-head,.prices,.chips,.pocket,.portfolio-page .group-name,.overview,.switches,.reserves,.basis,.reserve-stat'
          )
        ]
        return elements
          .filter(
            (e) => e.scrollWidth > e.clientWidth + 2 || e.getBoundingClientRect().right > innerWidth + 2
          )
          .map((e) => [e.className, e.clientWidth, e.scrollWidth, e.getBoundingClientRect().right])
      })
      assert.deepEqual(issues, [], stage + ' ' + w + ' ' + JSON.stringify(issues))
    }
  }

  const trade = origin + '/#/pages/main/main?tab='
  const entry = origin + '/#/pages/platform/index?screen='
  const close = async (p) => {
    await click(p, '.sheet-head [aria-label="关闭"]')
    await p.waitForSelector('.sheet-head', { hidden: true })
  }

  const top = (p) => p.evaluate(() => window.scrollTo(0, 0))
  try {
    const p = await client(390)
    await customerLogin(p, origin)
    stage = 'wallet summary'
    await p.goto(trade + 'assets')
    await wait(p, '.eq-total', '4,402.00')
    await fit(p)
    await capture(p, '资产-钱包')
    await click(p, '.equity-summary .visibility')
    await wait(p, '.eq-total', '••••••')
    await p.reload()
    await wait(p, '.eq-total', '••••••')
    assert.equal(await p.$('.open-reserves'), null)
    await click(p, '.equity-summary .visibility')
    await click(p, '.portfolio-open')
    stage = 'asset analysis'
    await wait(p, '.net-total', '4,402.00')
    await wait(p, '.formula', '60.00')
    await fit(p)
    await capture(p, '资产-总览')
    await click(p, '.pf-prices')
    await wait(p, '.basis', '永续标记价')
    await wait(p, '.basis', 'SOL · 1 笔持仓')
    await fit(p)
    await capture(p, '资产-依据')
    await close(p)
    await click(p, '.pocket-tab')
    await click(p, '.open-locks')
    await wait(p, '.wallet-margin-ETH', '逐仓')
    await click(p, '.wallet-margin-ETH .group-head')
    await wait(p, '.pocket', '借款本金')
    await fit(p)
    await p.$eval('.wallet-margin-ETH', (e) => e.scrollIntoView({ block: 'center' }))
    await capture(p, '资产-逐仓')
    await click(p, '.wallet-futures .group-head')
    await click(p, '.wallet-futures .lock-link')
    await wait(p, '.reserves', '合约保证金')
    await wait(p, '.reserves', '59.2 USDT')
    await fit(p)
    await capture(p, '资产-合约占用')
    await close(p)
    await click(p, '.wallet-spot .group-head')
    await click(p, '.wallet-spot .lock-link')
    await wait(p, '.reserves', '76 USDT')
    await capture(p, '资产-挂单占用')
    await click(p, '.reserve-origin')
    await wait(p, '.ticket-detail', '手续费')
    await capture(p, '资产-委托')
    await click(p, '.sheet-head [aria-label="关闭"]')
    await wait(p, '.reserves', '76 USDT')
    await close(p)
    await click(p, '.hide-toggle')
    await wait(p, '.net-total', '••••••')
    assert.equal(await p.$('.allocation-bar'), null)
    await capture(p, '资产-隐藏')
    await click(p, '.hide-toggle')
    await click(p, '.coin-tab')
    await field(p, '.search-input input,input.search-input', 'ETH')
    await click(p, '.asset-ETH .group-head')
    await wait(p, '.pocket', '借款本金')
    await fit(p)
    await top(p)
    await capture(p, '资产-币种筛选')
    stage = 'journal'
    await click(p, '.asset-ETH .pocket-journal')
    await wait(p, '.journal-filter', 'ETH')
    await capture(p, '资产-筛选流水')
    stage = 'transfer'
    await p.goto(entry + 'portfolio')
    await wait(p, '.net-total', '4,402.00')
    await click(p, '.pocket-tab')
    await click(p, '.wallet-futures .group-head')
    await click(p, '.wallet-futures .p-transfer')
    await wait(p, 'body', '可用 190.8 USDT')
    await field(p, '.form-row .field input', '2.5')
    await click(p, 'button,uni-button', '预览划转')
    await wait(p, '.sheet-content', '合约账户 → 现货账户')
    await capture(p, '资产-划转')
    const [transfer] = await Promise.all([
      commandReply(p, 'transfer'),
      click(p, '.sheet-content .primary', '确认划转')
    ])
    assert.equal(transfer.status(), 200)
    await wait(p, 'body', '可用 188.3 USDT')
    await p.goto(entry + 'portfolio')
    await wait(p, '.net-total', '4,402.00')
    await click(p, '.pocket-tab')
    await wait(p, '.wallet-spot', '302.50')
    await wait(p, '.wallet-futures', '249.50')
    await p.waitForFunction(() => !document.body.innerText.includes('划转已完成'))
    await capture(p, '资产-划转后')
    stage = 'daily all'
    await click(p, '.open-balance-days')
    await wait(p, '.day-amount', '1000')
    await p.waitForSelector('.balance-plot canvas')
    await fit(p)
    await click(p, '.wallet-select')
    await click(p, '.choice', '合约账户')
    await wait(p, '.day-amount', '247.5')
    await fit(p)
    await top(p)
    await capture(p, '资产-余额走势')
    stage = 'daily pointer'
    const rect = await p.$eval('.balance-plot canvas', (e) => {
      const b = e.getBoundingClientRect()
      return { x: b.left, y: b.top, w: b.width }
    })
    await p.mouse.move(rect.x + rect.w - 6, rect.y + 30)
    await p.mouse.down()
    await p.mouse.move(rect.x + 6, rect.y + 40, { steps: 9 })
    await p.mouse.up()
    await wait(p, '.readout', '250')
    await wait(p, '.title-row', '期初')
    await p.touchscreen.tap(rect.x + rect.w / 2, rect.y + 70)
    await p.waitForFunction(() => document.querySelector('.view-day')?.innerText.includes('1 笔流水'))
    await capture(p, '资产-拖动选日')
    await click(p, '.metric-held')
    await wait(p, '.day-amount', '0')
    await click(p, '.period-7d')
    await wait(p, '.day-amount', '59.2')
    await click(p, '.zone')
    await wait(p, '.zone', 'UTC')
    await wait(p, '.day-amount', '59.2')
    await click(p, '.period-90d')
    await wait(p, '.day-amount', '59.2')
    await click(p, '.period-custom')
    await wait(p, '.day-amount', '59.2')
    await fit(p)
    await click(p, '.privacy')
    await wait(p, '.daily-head', '已隐藏余额')
    assert.equal(await p.$('.balance-plot'), null)
    await click(p, '.privacy')
    await wait(p, '.day-amount', '59.2')
    stage = 'daily journal'
    await click(p, '.view-day')
    await wait(p, '.day-detail', '账户划出')
    await click(p, '.toggle-entry', '账户划出')
    await wait(p, '.entry-fields', '188.3')
    await fit(p)
    await capture(p, '资产-单日流水')
    stage = 'day export'
    await p.browserContext().setDownloadBehavior({ policy: 'allow', downloadPath: q.statementDir })
    for (const single of [true, false]) {
      await click(p, single ? '.export-day' : '.export-range')
      await wait(p, '.statement-zone .selected', 'UTC')
      await wait(p, '.export-pair', '合约账户')
      await wait(p, '.export-pair', 'USDT')
      await p.waitForFunction(
        () =>
          document.querySelector('.generate-statement') &&
          !document.querySelector('.generate-statement').disabled
      )
      await fit(p)
      await capture(p, single ? '资产-导出单日' : '资产-导出区间')
      const [res] = await Promise.all([reply(p, '/statements'), click(p, '.generate-statement')])
      assert.equal(res.status(), 200)
      const { item } = await res.json()
      assert.equal(item.terms.kind, 'ledger')
      assert.equal(item.terms.asset, 'USDT')
      assert.equal(item.terms.account, 'futures')
      assert.equal(item.terms.zone, 'UTC')
      assert.equal(
        (Date.parse(item.terms.endDate) - Date.parse(item.terms.startDate)) / 86400000,
        single ? 0 : 89
      )
      const record = '.export-record[data-report-id="' + item.id + '"]'
      await wait(p, record, '可下载')
      await wait(p, record, 'UTC')
      await click(p, record + ' .save-statement')
      await wait(p, '.export-feedback', '浏览器下载')
      if (!single) await capture(p, '资产-导出记录')
      await close(p)
    }
    await top(p)
    await click(p, '.asset-select')
    await click(p, '.choice', 'ETH')
    await wait(p, '.day-amount', '0.02')
    await click(p, '.metric-total')
    await wait(p, '.day-amount', '0.53')
    await click(p, '.asset-select')
    await click(p, '.choice', 'XLAN')
    await wait(p, '.day-list', '这个区间没有流水')
    await fit(p)
    stage = 'home'
    await p.goto(trade + 'home')
    await wait(p, '.eq-total', '4,402.00')
    await capture(p, '资产-首页')
    await p.goto(entry + 'portfolio&mode=spot&asset=USDT&section=reserve')
    await wait(p, '.reserves', '76 USDT')
    if (q.customerOnly) {
      console.log('Wallet, navigation, labels, privacy and mobile layout passed.')
      return
    }
    stage = 'customer receipt'
    await click(p, '.ask-reserve')
    await wait(p, '.support-receipt', '钱包冻结凭证')
    await wait(p, '.support-receipt', '76 USDT')
    await field(p, '.support-note textarea,textarea.support-note', '这笔挂单为什么还冻结着 76 USDT？')
    await fit(p)
    await capture(p, '资产-咨询')
    const [s] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(s.status(), 200)
    stage = 'agent login'
    const a = await client(1430)
    await deskLogin(a, origin, q.support, q.mailbox)
    stage = 'agent'
    await click(a, '.thread', '钱包冻结明细咨询')
    await click(a, 'button', '接入会话')
    await click(a, '.support-case-card summary', '钱包冻结凭证')
    await wait(a, '.support-case-card', '咨询时占用')
    assert.ok(!(await a.$eval('.support-case-card', (e) => e.innerText)).includes('4402'))
    await field(a, '.composer textarea', '这笔 ETH 买单仍在挂单，限价和数量可在委托回报中核对。')
    await click(a, '.composer button', '发送')
    await wait(a, '.messages', '仍在挂单')
    await capture(a, '资产-客服')
    await p.bringToFront()
    await wait(p, 'body', '仍在挂单')
    await capture(p, '资产-回复')
    stage = 'admin login'
    const d = await client(1460)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'admin'
    await click(d, '[data-section=trading]')
    await click(d, 'button', '资产分析')
    await field(d, '[aria-label="资产顾客 UID"]', q.uid)
    await click(d, '.portfolio-query button', '查询')
    await wait(d, '.portfolio-results', '4402')
    await wait(d, '.portfolio-results', '59.2')
    await capture(d, '资产-管理端')
    await click(d, '.portfolio-results button', '冻结明细')
    await wait(d, '.portfolio-reserves', '业务占用')
    await capture(d, '资产-后台明细')
    await click(d, '.portfolio-reserves button', '关闭')
    stage = 'admin daily balances'
    await click(d, '.portfolio-results button', '每日余额')
    await wait(d, '.day-history', '期末 1000 USDT')
    await d.select('.day-history [aria-label="历史账户"]', 'futures')
    await wait(d, '.day-history', '期末 247.5 USDT')
    await wait(d, '.day-history', '59.2')
    await capture(d, '资产-管理端每日余额')
    await click(d, '.day-history button', '单日流水')
    await wait(d, '.day-history', '188.3')
    await wait(d, '.day-history', '账户划出')
    await capture(d, '资产-管理端日流水')
    await click(d, '.day-history button', '返回每日余额')
    await wait(d, '.day-history', '期末 247.5 USDT')
    await click(d, '.day-history button', '关闭')
    await click(d, 'button', '核对总账')
    await wait(d, 'dialog', '0 项冻结差异')
    await wait(d, 'dialog', '对账差异 0 项')
    await capture(d, '资产-总账')
    assert.deepEqual(errors, [])
    for (const u of [
      '/wallets/portfolio',
      '/wallets/reserves',
      '/wallets/balance-days',
      '/wallets/balance-days/entries',
      '/staff/ledger/audit',
      '/command'
    ])
      assert.ok(signedRoutes.has(u), u)
    console.log(
      'Wallet, reserves, privacy, quote provenance, margin, contracts, support, staff and journal passed.'
    )
  } catch (e) {
    console.error('Portfolio failure at', stage, errors)
    if (!stage.includes('login')) await capture(active, 'portfolio-debug')
    throw e
  }
}
