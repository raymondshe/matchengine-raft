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
            '.gtd-editor,.policy-choices,.gtd-date-fields,.gtd-detail,.gtd-confirm,.trade-record,.order-chart-review,.support-receipt,.working-actions,.personal-order,.order-actions,.sheet-content'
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
  async function frame(p, selector, name, margin = 90) {
    await p.$eval(selector, (el, dy) => window.scrollBy(0, el.getBoundingClientRect().top - dy), margin)
    await new Promise((r) => setTimeout(r, 320))
    await capture(p, name)
  }

  async function place(p, qty, title) {
    await field(p, '.primary-order-price input', '2000')
    await field(p, '.primary-order-quantity input', qty)
    await click(p, '.policy-choices uni-button', 'GTD')
    await click(p, '.gtd-editor uni-button', '1 小时')
    await wait(p, '.gtd-editor', '北京时间')
    await fit(p)
    await frame(p, '.gtd-editor', '现货到期-' + title, 295)
    await click(p, '.btn.buy', '买入 ETH')
    await wait(p, '.gtd-confirm', '自动撤单时间')
    await fit(p)
    await capture(p, '现货到期-' + title + '确认')
    const [r] = await Promise.all([commandReply(p, 'order'), click(p, '.sheet .btn.primary', '确认提交')])
    assert.equal(r.status(), 200)
    const ack = await r.json()
    assert.equal(ack.timeInForce, 'GTD')
    assert.equal(ack.goodTillDate % 1000, 0)
    await wait(p, '.gtd-detail', '自动撤单时间')
    await wait(p, '.working-actions', '撤单')
    return ack
  }
  try {
    const p = await client(390)
    await customerLogin(p, origin)
    stage = 'spot'
    await p.goto(trade + 'trade&symbol=ETHUSDT')
    const order = await place(p, '0.1', '买入')
    assert.equal(order.filled, '0.04')
    await new Promise((r) => setTimeout(r, 2350))
    await frame(p, '.gtd-detail', '现货到期-部分成交', 355)
    stage = 'amend'
    await click(p, '.working-actions uni-button', '改单')
    await wait(p, '.amend-info', '改单沿用原到期时间')
    await field(p, '.amend-price input', '1985')
    await click(p, '.amend-submit', '核对改单')
    await wait(p, '.amend-submit', '确认修改')
    await fit(p)
    await capture(p, '现货到期-改价')
    const [replacement] = await Promise.all([
      commandReply(p, 'amend_order'),
      click(p, '.amend-submit', '确认修改')
    ])
    assert.equal(replacement.status(), 200)
    const edit = await replacement.json()
    assert.equal(edit.goodTillDate, order.goodTillDate)
    assert.equal(edit.method, 'replace')
    assert.notEqual(edit.id, order.id)
    await wait(p, 'body', '改单已受理')
    await wait(p, 'body', '原定到期时间')
    await fit(p)
    await capture(p, '现货到期-改单回执')
    await click(p, '.sheet[aria-label="修改限价委托"] .sheet-head [aria-label="关闭"]')
    await p.waitForSelector('.amend-receipt', { hidden: true })
    await wait(p, '.working-order', '价格 1985')
    await fit(p)
    await wait(p, '.working-actions', '撤单')
    stage = 'cancel'
    const [r] = await Promise.all([
      commandReply(p, 'cancel_order'),
      click(p, '.working-actions uni-button', '撤单')
    ])
    assert.equal(r.status(), 200)
    await p.waitForSelector('.working-order', { hidden: true })
    await p.goto(entry + 'orders&section=orders&order=' + edit.id)
    await wait(p, '.trade-record', 'GTD 至')
    await new Promise((r) => setTimeout(r, 2200))
    stage = 'margin'
    await p.goto(entry + 'margin&symbol=ETH')
    const m = await place(p, '0.05', '逐仓')
    assert.equal(m.remaining, '0.05')
    stage = 'expired'
    await new Promise((r) => setTimeout(r, 2500))
    const history = entry + 'orders&section=orders&order=' + q.order
    await p.goto(history)
    await wait(p, '.trade-record', 'GTD 至')
    await click(p, '.open-order-receipt')
    await wait(p, '.sheet', '其中自动还款 0.1 ETH')
    await fit(p)
    await frame(p, '.gtd-replay', '现货到期-解冻', 414)
    stage = 'chart'
    await click(p, '.gtd-replay')
    await wait(p, '.order-chart-review', '解冻 0.1 ETH')
    await wait(p, '.order-chart-review', '到期限价')
    await fit(p)
    await frame(p, '.order-chart-review', '现货到期-回看')
    stage = 'support'
    await p.goto(history)
    await click(p, '.open-order-receipt')
    await wait(p, '.sheet', '其中自动还款 0.1 ETH')
    await click(p, '.sheet .fund-support')
    await wait(p, '.support-receipt', '其中自动还款 0.1 ETH')
    await field(p, '.support-note textarea,textarea.support-note', '请核对本笔卖单到期解冻和自动还款。')
    await fit(p)
    await capture(p, '现货到期-咨询')
    const [s] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(s.status(), 200)
    stage = 'support login'
    const a = await client(1420)
    await deskLogin(a, origin, q.support, q.mailbox)
    stage = 'staff'
    await click(a, '.thread', '交易委托咨询')
    await click(a, 'button', '接入会话')
    await click(a, '.support-case-card summary')
    await wait(a, '.support-case-card', '其中自动还款')
    await wait(a, '.support-case-card', '0.1 ETH')
    await capture(a, '现货到期-客服')
    stage = 'admin login'
    const d = await client(1460)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'admin'
    await click(d, '[data-section=trading]')
    await d.waitForFunction(() =>
      [...document.querySelectorAll('button')].some((b) => b.offsetWidth && b.textContent.trim() === '委托')
    )
    await d.evaluate(() =>
      [...document.querySelectorAll('button')]
        .find((b) => b.offsetWidth && b.textContent.trim() === '委托')
        .click()
    )
    await wait(d, 'td', '解冻 0.1 ETH')
    await wait(d, 'td', '其中还款 0.1 ETH')
    await wait(d, 'td', 'GTD 至')
    await capture(d, '现货到期-后台')
    assert.deepEqual(errors, [])
    for (const path of ['/command', '/orders/receipt', '/orders/history'])
      assert.ok(signedRoutes.has(path), path)
    console.log('GTD, expiry review, private support and trading desk verified.')
  } catch (e) {
    if (!stage.includes('login')) {
      console.error(stage, errors, await active?.evaluate(() => document.body.innerText.slice(-850)))
      await capture(active, 'gtd-debug').catch(() => {})
    }
    throw e
  }
}
