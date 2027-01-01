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
            '.fee-costs,.fee-costs .line,.fee-costs .amounts,.fee-costs .cost-toggle,.fee-costs .proof,.support-receipt'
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
    await capture(p, '手续费账单-' + name)
  }
  try {
    const p = await client(390)
    await customerLogin(p, origin)

    stage = 'personal'
    await p.goto(origin + '/#/pages/platform/index?screen=xlan')
    await click(p, '.open-fee-costs')
    await wait(p, '.asset-USDT', '1.16')
    await wait(p, '.asset-ETH', '0.0001')
    await wait(p, '.credits', '0.05')
    await wait(p, '.credits', '0.04')
    await fit(p)
    await wait(p, '.cost-summary', '22 笔')
    await frame(p, '.cost-summary', '概览')
    stage = 'personal paging'
    await click(p, '.fee-costs .nav .chip', '下一页')
    await wait(p, '.fee-costs', '第 2 页')
    await wait(p, '.asset-USDT', '1.16')
    assert.equal(await p.$$eval('.cost-toggle', (items) => items.length), 2)
    await click(p, '.fee-costs .nav .chip', '上一页')
    await wait(p, '.fee-costs', '第 1 页')
    assert.equal(await p.$$eval('.cost-toggle', (items) => items.length), 20)
    stage = 'personal filters'
    await click(p, '.market-spot')
    await wait(p, '.cost-summary', '20 笔')
    assert.equal(await p.$('.asset-USDT'), null)
    await click(p, '.market-perp')
    await wait(p, '.cost-summary', '2 笔')
    await click(p, '.days-7')
    await wait(p, '.asset-USDT', '1.16')
    await click(p, '.asset-USDT')
    await wait(p, '.currency-proof', '0.04')
    await fit(p)
    await frame(p, '.currency-proof', '分币')
    stage = 'item'
    await click(p, '.cost-toggle', '0.16')
    await wait(p, '.line-proof', '0.04')
    await fit(p)
    const order = await p.$eval('.line-proof', (e) => e.innerText.match(/[0-9a-f]{8}-[0-9a-f-]{27}/)[0])
    await frame(p, '.line-proof', '明细')
    await click(p, '.cost-xlan')
    await wait(p, 'body', '指定凭证')
    await wait(p, 'body', '0.04')
    stage = 'order'
    await p.goto(origin + '/#/pages/platform/index?screen=orders&section=orders&order=' + order)
    await wait(p, 'body', 'SOL')
    if (!(await p.$('.ticket-detail'))) await click(p, '.open-order-receipt', '委托回报')
    await click(p, '.order-costs')
    await wait(p, '.asset-USDT', '0.16')
    await wait(p, '.cost-summary', '1 笔')
    await fit(p)
    await frame(p, '.cost-summary', '委托')
    await click(p, '.cost-toggle')
    stage = 'ticket'
    await click(p, '.cost-help')
    await wait(p, '.support-receipt', '交易委托')
    await wait(p, '.fee-support', '0.16 USDT')
    await wait(p, '.fee-support', '0.04 USDT')
    await fit(p)
    await frame(p, '.support-receipt', '咨询')
    await field(p, '.support-note textarea,textarea.support-note', '请帮我核对这笔委托的手续费和 XLAN 返还。')
    const [ticket] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(ticket.status(), 200)
    stage = 'support'
    const a = await client(1440)
    await deskLogin(a, origin, q.support, q.mailbox)
    await click(a, '.thread', '交易委托咨询')
    await click(a, 'button', '接入会话')
    await click(a, '.support-case-card summary', '交易委托')
    await wait(a, '.support-case-card', 'SOL')
    await wait(a, '.support-case-card', '0.16 USDT')
    await wait(a, '.support-case-card', 'XLAN 抵扣返还 0.04 USDT')
    assert.equal(await a.$eval('.support-case-card', (el) => el.innerText.includes('1.16 USDT')), false)
    await wait(a, 'body', '请帮我核对这笔委托')
    await field(
      a,
      '.composer textarea',
      '您这笔 SOL 委托实付 0.2 USDT，XLAN 抵扣返还 0.04 USDT，净支出 0.16 USDT。'
    )
    await click(a, '.composer button', '发送')
    await wait(a, '.messages', '您这笔 SOL 委托实付')
    await frame(a, '.support-case-card', '客服')
    await p.bringToFront()
    await wait(p, 'body', '您这笔 SOL 委托实付')
    stage = 'admin'
    const d = await client(1440)
    await deskLogin(d, origin, q.admin, q.mailbox)
    await click(d, '[data-section=fees]')
    await click(d, 'button', '顾客手续费账单')
    await field(d, '.fee-costs-dialog input[aria-label="账户 UID"]', q.uid)
    await click(d, '.fee-costs-dialog button', '查账单')
    await wait(d, '.fee-results', '1.16')
    await wait(d, '.fee-results', '0.0001')
    await click(d, '.fee-results button', '下一页')
    await wait(d, '.fee-results', '第 2 页')
    await wait(d, '.fee-results', '1.16')
    await click(d, '.fee-results button', '上一页')
    await wait(d, '.fee-results', '第 1 页')
    await click(d, '.fee-results summary', '费用凭证')
    await wait(d, '.fee-results details[open]', order)
    await frame(d, '.fee-costs-dialog', '管理端')
    await click(d, '.fee-results details[open] button', '仅查本单')
    await wait(d, '.fee-costs-dialog', '指定委托全部成交')
    await wait(d, '.fee-results', '0.16')
    assert.deepEqual(errors, [])
    for (const route of ['/fees/costs', '/orders/receipt', '/command'])
      assert.ok(signedRoutes.has(route), route)
    console.log('Signed fee statements, scoped XLAN receipt, order links and ticket flow passed.')
  } catch (e) {
    if (!stage.includes('login'))
      console.error(stage, errors, await active?.evaluate(() => document.body.innerText.slice(-730)))
    throw e
  }
}
