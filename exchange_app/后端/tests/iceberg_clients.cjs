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
            '.ice-editor,.ice-body,.ice-receipt,.ice-line,.iceberg-confirm,.ice-track,.support-receipt,.working-actions,.personal-order,.order-actions,.sheet-content'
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
  async function form(p, qty, peak) {
    await field(p, '.primary-order-price input', '2000')
    await field(p, '.primary-order-quantity input', qty)
    await click(p, '.ice-toggle')
    if (peak) await field(p, '.ice-display input', peak)
    else await click(p, '.ice-options .chip', '5 段')
    await wait(p, '.ice-preview', '5 段')
    await fit(p)
  }
  async function submit(p, drop = false) {
    await click(p, '.btn.buy', '买入 ETH')
    await wait(p, '.iceberg-confirm', '整笔冻结')
    await fit(p)
    await capture(p, drop ? '冰山-现货确认' : '冰山-逐仓确认')
    q.dropNextIce = drop && q.drop
    const [reply] = await Promise.all([
      commandReply(p, 'iceberg_order'),
      click(p, '.sheet .btn.primary', '确认提交')
    ])
    assert.equal(reply.status(), drop && q.drop ? 503 : 200)
    await wait(p, '.ice-receipt', '冰山委托')
    await wait(p, '.ice-record', '冰山明细')
    await fit(p)
  }
  async function cancel(p) {
    await wait(p, '.ice-record', '冰山明细')
    const [r] = await Promise.all([
      commandReply(p, 'cancel_order'),
      click(p, '.working-actions button,.working-actions uni-button', '撤单')
    ])
    assert.equal(r.status(), 200)
    await p.waitForSelector('.ice-record', { hidden: true })
  }
  try {
    const p = await client(390)
    p.setDefaultTimeout(24000)
    await customerLogin(p, origin)
    stage = 'spot input'
    await p.goto(trade + 'trade&symbol=ETHUSDT')
    await form(p, '0.235', '0.05')
    await frame(p, '.ice-editor', '冰山-设置', 352)
    stage = 'signed spot order'
    await submit(p, true)
    assert.equal(!!q.lostIce, q.drop)
    await wait(p, '.ice-receipt', '隐藏 0.085')
    await wait(p, '.ice-receipt', '展示 0.025')
    await click(p, '.ice-expand')
    await wait(p, '.ice-event', '成交 #2')
    await fit(p)
    await new Promise((r) => setTimeout(r, 2000))
    await frame(p, '.ice-receipt', '冰山-补量记录', 112)
    const fullId = (await p.$eval('.receipt-order-id', (el) => el.innerText)).match(/[a-f0-9-]{36}/)[0]
    stage = 'history'
    await click(p, '.ice-record')
    await wait(p, '.trade-record', '冰山')
    await fit(p)
    await capture(p, '冰山-委托记录')
    await click(p, '.open-order-receipt')
    await wait(p, '.sheet .ice-receipt', '0.025')
    await click(p, '.sheet .fund-support')
    stage = 'customer case'
    await wait(p, '.support-receipt', '冰山委托')
    await field(
      p,
      '.support-note textarea,textarea.support-note',
      '为什么还剩 0.11 ETH，盘口只显示 0.025 ETH？'
    )
    await fit(p)
    await capture(p, '冰山-客服咨询')
    const [s] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(s.status(), 200)
    stage = 'support login'
    const a = await client(1420)
    await deskLogin(a, origin, q.support, q.mailbox)
    stage = 'support'
    await click(a, '.thread', '交易委托咨询')
    await click(a, 'button', '接入会话')
    await click(a, '.support-case-card summary')
    await wait(a, '.support-case-card', '0.025 / 0.085')
    await wait(a, '.support-case-card', '成交 #2')
    await field(
      a,
      '.composer textarea',
      '这笔委托已成交 0.125 ETH。第三段剩余 0.025 ETH，另有 0.085 ETH 等待后续展示。'
    )
    await click(a, '.composer button', '发送')
    await wait(a, '.messages', '第三段剩余')
    await capture(a, '冰山-客服核对')
    await p.bringToFront()
    active = p
    await wait(p, 'body', '第三段剩余')
    stage = 'cancel spot'
    await p.goto(trade + 'trade&symbol=ETHUSDT')
    await cancel(p)
    stage = 'margin entry'
    await p.goto(entry + 'margin&symbol=ETH')
    await form(p, '0.096')
    await frame(p, '.ice-editor', '冰山-逐仓设置', 366)
    stage = 'margin order'
    await submit(p)
    await wait(p, '.ice-receipt', '0.0192')
    stage = 'admin login'
    const d = await client(1480)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'admin'
    await click(d, '[data-section=trading]')
    await click(d, 'button', '冰山委托')
    await wait(d, '.iceberg-records', '已撤单')
    await field(d, '[aria-label="冰山顾客 UID"]', q.uid)
    await click(d, '.scaled-query button', '查询')
    await wait(d, '.iceberg-records', '挂单中')
    await wait(d, '.iceberg-records', '隐藏 0.0768')
    await capture(d, '冰山-管理端')
    await field(d, '[aria-label="冰山委托编号"]', fullId)
    await click(d, '.scaled-query button', '查询')
    await wait(d, '.iceberg-records', '已撤单')
    await click(d, '.ice-detail-open')
    await wait(d, '.ice-detail', fullId)
    await wait(d, '.ice-detail', '成交 #2')
    assert.ok(await d.$eval('.ice-detail .table-wrap', (e) => e.scrollWidth <= e.clientWidth + 1))
    await capture(d, '冰山-管理明细')
    await click(d, '.ice-detail button', '关闭')
    await click(d, 'button', '核对总账')
    await wait(d, 'dialog', '2 笔冰山委托')
    await wait(d, 'dialog', '对账差异 0 项')
    await capture(d, '冰山-管理对账')
    stage = 'margin cancellation'
    active = p
    await cancel(p)
    assert.deepEqual(errors, [])
    for (const uri of ['/command', '/orders/receipt', '/orders/iceberg', '/staff/ledger/audit'])
      assert.ok(signedRoutes.has(uri), uri)
    console.log(
      'Iceberg widths, three signed users, two venues, customer history, support, admin and reconciliation passed. Lost reply:',
      !!q.lostIce
    )
  } catch (e) {
    console.error('Iceberg failure at', stage, errors)
    if (!stage.includes('login')) {
      await capture(active, 'ice-debug')
      console.error(await active.evaluate(() => document.body.innerText.slice(-700)))
    }
    throw e
  }
}
