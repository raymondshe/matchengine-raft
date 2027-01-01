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
            '.execution-review,.execution-review .line,.execution-review .path,.effects,.support-receipt,.exit-child'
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
    await capture(p, '合约成交复盘-' + name)
  }
  try {
    const p = await client(390)
    await customerLogin(p, origin)

    stage = 'read exit'
    await p.goto(origin + '/#/pages/platform/index?screen=orders&section=exits')
    await wait(p, '.exit-child', '0.6')
    await click(p, '.show-exit-fills')
    await wait(p, '.execution-review', '-0.435782')
    await wait(p, '.execution-review', '1.969')
    const receipt = await p.$eval('.exit-child .id', (e) => e.innerText.split(' ').pop())
    await fit(p)
    await frame(p, '.execution-review', '概览')
    await click(p, '.review-toggle')
    await wait(p, '.effects', '2.404782')
    await wait(p, '.effects', '0.000218')
    await fit(p)
    await frame(p, '.execution-review', '差额')
    stage = 'receipt'
    await p.goto(origin + '/#/pages/platform/index?screen=orders&section=orders&order=' + receipt)
    await wait(p, 'body', 'SOL')
    if (!(await p.$('.ticket-detail'))) await click(p, '.open-order-receipt', '委托回报')
    await wait(p, '.ticket-detail .execution-review', '-0.435782')
    await frame(p, '.ticket-detail .execution-review', '委托')
    await p.goto(origin + '/#/pages/platform/index?screen=orders&section=exits')
    await wait(p, '.exit-child', '0.6')
    if (!(await p.$('.review-contact'))) await click(p, '.show-exit-fills')
    stage = 'support'
    await click(p, '.review-contact')
    await wait(p, '.support-receipt', '交易委托')
    await wait(p, '.support-receipt', '-0.435782')
    await wait(p, '.support-receipt', '部分成交，余量已撤')
    await field(p, '.support-note textarea,textarea.support-note', '请帮我核对本次已成交部分与试算的差额。')
    await fit(p)
    await frame(p, '.support-receipt .execution-review', '咨询')
    const [ticket] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(ticket.status(), 200)
    stage = 'staff'
    const agent = await client(1440)
    await deskLogin(agent, origin, q.support, q.mailbox)
    await click(agent, '.thread', '交易委托咨询')
    await click(agent, 'button', '接入会话')
    await click(agent, '.support-case-card summary', '交易委托')
    await wait(agent, '.support-case-card', '-0.435782')
    await wait(agent, '.support-case-card', '部分成交，余量已撤')
    await wait(agent, '.support-case-card', '0.000218')
    await field(
      agent,
      '.composer textarea',
      '本单成交 0.6 SOL，两笔合计净盈亏 1.969 USDT。与同量预估相比少了 0.435782 USDT。'
    )
    await click(agent, '.composer button', '发送')
    await wait(agent, '.messages', '两笔合计净盈亏')
    await frame(agent, '.support-case-card', '客服')
    await p.bringToFront()
    await wait(p, 'body', '两笔合计净盈亏')
    stage = 'admin'
    const d = await client(1440)
    await deskLogin(d, origin, q.admin, q.mailbox)
    await click(d, '[data-section=trading]')
    await click(d, 'button', '合约条件单')
    await click(d, 'button', '查看执行')
    await wait(d, '.exit-review-block', '-0.435782')
    await wait(d, '.exit-review-block', '0.000218')
    await frame(d, '.exit-review-block', '管理端')
    assert.deepEqual(errors, [])
    for (const s of ['/positions/exits/fills', '/orders/receipt', '/command'])
      assert.ok(signedRoutes.has(s), s)
    console.log('Signed chart, order, support and admin clients agree on partial fill.')
  } catch (e) {
    if (!stage.includes('login'))
      console.error(stage, errors, await active?.evaluate(() => document.body.innerText.slice(-730)))
    throw e
  }
}
