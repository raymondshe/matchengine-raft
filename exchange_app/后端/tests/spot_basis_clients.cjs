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
      (s, t) =>
        [...document.querySelectorAll(s)].some(
          (el) => el.offsetWidth && el.textContent.replace(/\s/g, '').includes(t.replace(/\s/g, ''))
        ),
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
            '.spot-basis,.spot-basis .line,.spot-basis .numbers,.spot-basis .proof,.spot-basis .basis-toggle,.cost-path,.cost-path .hop,.support-receipt'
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

  async function frame(p, selector, name) {
    await p.$eval(selector, (e) => e.scrollIntoView({ block: 'center' }))
    await new Promise((r) => setTimeout(r, 380))
    await capture(p, '现货成本-' + name)
  }
  try {
    const p = await client(390)
    await customerLogin(p, origin)

    const url = origin + '/#/pages/platform/index?screen='
    stage = 'portfolio'
    await p.goto(url + 'portfolio')
    await click(p, '.open-spot-basis')
    await click(p, '.spot-basis .coin', 'ETH')
    await wait(p, '.spot-basis .numbers', '10.71285986')
    await wait(p, '.spot-basis .numbers', '79.75985986')
    await fit(p)
    await frame(p, '.spot-basis .main-qty', '概览')
    stage = 'privacy'
    await click(p, '.spot-basis .eye')
    await wait(p, '.masked', '已隐藏')
    assert.equal(await p.$eval('.spot-basis', (e) => e.innerText.includes('10.71285986')), false)
    await click(p, '.spot-basis .eye')
    await wait(p, '.spot-basis .numbers', '10.71285986')
    stage = 'incoming lots'
    await click(p, '.basis-toggle', '账户划入')
    await click(p, '.show-received', '2 批')
    await wait(p, '.sources-back', '返回成本变动')
    await click(p, '.basis-toggle', '0.0299')
    await wait(p, '.show-path', '3 次划转')
    assert.equal(await p.$$eval('.show-path', (els) => els.filter((el) => el.offsetWidth).length), 1)
    await frame(p, '.show-path', '划入')
    stage = 'path'
    await click(p, '.show-path')
    await wait(p, '.cost-path .hop', '逐仓 → 现货')
    await wait(p, '.cost-path .source', '120 USDT')
    await fit(p)
    await frame(p, '.cost-path', '路径')
    await click(p, '.cost-path .path-debit')
    await wait(p, '.journal-filter', '成本关联流水')
    await click(p, '.journal-entry')
    await wait(p, '.journal-detail', '账户划出')
    await wait(p, '.journal-detail', '0.035')
    await frame(p, '.journal-detail', '逐仓划出')
    await p.goto(url + 'spotBasis&asset=ETH')
    await wait(p, '.spot-basis .numbers', '79.75985986')
    stage = 'lots'
    await click(p, '.basis-lots')
    await wait(p, '.basis-toggle', '批次成本')
    await click(p, '.basis-toggle', '0.00489')
    await wait(p, '.spot-basis .proof', '原始成本')
    await fit(p)
    await frame(p, '.spot-basis .proof', '批次')
    stage = 'sources'
    await click(p, '.basis-sales')
    await wait(p, '.spot-basis .proof', '146.853')
    await click(p, '.basis-toggle', '现货卖出')
    await wait(p, '.basis-support', '咨询客服')
    await fit(p)
    await frame(p, '.spot-basis .show-sources', '卖出')
    await click(p, '.show-sources')
    await wait(p, '.sources-back', '返回卖出记录')
    await wait(p, '.basis-toggle', '76 USDT')
    await fit(p)
    await frame(p, '.sources-back', '来源')
    stage = 'ledger'
    await click(p, '.basis-toggle', '76 USDT')
    await click(p, '.basis-journal')
    await wait(p, '.journal-filter', '成本关联流水')
    await click(p, '.journal-entry')
    await wait(p, '.journal-detail', '买入成交交割')
    await frame(p, '.journal-detail', '流水')
    stage = 'delivery'
    await p.goto(url + 'spotBasis&asset=ETH')
    await wait(p, '.spot-basis .numbers', '10.71285986')
    await click(p, '.basis-sales')
    await wait(p, '.spot-basis .proof', '146.853')
    await click(p, '.basis-toggle', '现货卖出')
    await click(p, '.spot-basis .delivery .toggle')
    await wait(p, '.spot-basis .delivery-body', '卖出交割')
    await fit(p)
    stage = 'ticket'
    await click(p, '.basis-support')
    await wait(p, '.support-receipt', '交易委托')
    await field(p, '.support-note textarea,textarea.support-note', '请核对这笔 ETH 卖出的到账金额。')
    const [ticket] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(ticket.status(), 200)
    stage = 'support'
    const a = await client(1440)
    await deskLogin(a, origin, q.support, q.mailbox)
    await click(a, '.thread', '交易委托咨询')
    await click(a, 'button', '接入会话')
    await click(a, '.support-case-card summary', '交易委托')
    await wait(a, '.support-case-card', 'ETH')
    assert.equal(await a.$eval('.support-case-card', (e) => e.innerText.includes('10.71285986')), false)
    await field(a, '.composer textarea', '此笔卖出 0.07 ETH，扣除 0.147 USDT 手续费后到账 146.853 USDT。')
    await click(a, '.composer button', '发送')
    await wait(a, '.messages', '到账 146.853')
    await frame(a, '.support-case-card', '客服')
    await p.bringToFront()
    await wait(p, 'body', '到账 146.853')
    stage = 'admin'
    const d = await client(1460)
    await deskLogin(d, origin, q.admin, q.mailbox)
    await click(d, '[data-section=trading]')
    await click(d, 'button', '资产分析')
    await field(d, '[aria-label="资产顾客 UID"]', q.uid)
    await click(d, '.portfolio-query button', '查询')
    await click(d, '.desk-basis-open')
    await d.select('.desk-basis select', 'ETH')
    await wait(d, '.desk-basis-results', '10.71285986')
    await click(d, '.desk-basis button', '卖出记录')
    await wait(d, '.desk-basis-results', '146.853')
    await click(d, '.desk-basis summary', '核对明细')
    await wait(d, '.desk-basis details[open]', '0.147 USDT')
    await frame(d, '.desk-basis', '后台卖出')
    await click(d, '.desk-basis button', '查来源')
    await wait(d, '.desk-basis', '共 2 批')
    await frame(d, '.desk-basis', '后台来源')
    await click(d, '.desk-basis button', '返回卖出记录')
    await wait(d, '.desk-basis', '146.853')
    await click(d, '.desk-basis button', '成本变动')
    await click(d, '.desk-basis button', '划入批次')
    await wait(d, '.desk-basis', '共 2 批')
    await click(d, '.desk-basis button', '划转路径')
    await wait(d, '.desk-basis .origin-view', '买入成交交割')
    await wait(d, '.desk-basis', 'ETH 逐仓')
    await frame(d, '.desk-basis', '后台路径')
    await click(d, '.desk-basis button', '返回划入批次')
    await wait(d, '.desk-basis button', '返回成本变动')
    assert.deepEqual(errors, [])
    for (const route of ['/wallets/spot-basis', '/spot/settlements/receipt', '/command'])
      assert.ok(signedRoutes.has(route), route)
    console.log('Verified FIFO sources, privacy, ledger, order contact, staff and admin.')
  } catch (e) {
    if (!stage.includes('login')) {
      console.error(stage, errors, await active?.evaluate(() => document.body.innerText.slice(-520)))
      await capture(active, 'basis-debug').catch(() => {})
    }
    throw e
  }
}
