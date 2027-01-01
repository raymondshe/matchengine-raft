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
  let stage = 'login',
    active
  const errors = []
  async function size(p, width) {
    await p.setViewport({
      width,
      height: width < 600 ? 870 : 975,
      isMobile: width < 600,
      hasTouch: width < 600
    })
  }
  async function client(width) {
    const ctx = await browser.createBrowserContext(),
      p = await ctx.newPage()
    p.setDefaultTimeout(12500)
    p.on('pageerror', (e) => errors.push({ stage, stack: String(e.stack || e).slice(0, 1050) }))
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
      const issues = await p.evaluate(() =>
        [
          document.documentElement,
          ...document.querySelectorAll(
            '.fc,.fc .line,.fc-review,.fc-receipt,.fc-receipt .line,.fc-record,.support-receipt'
          )
        ]
          .filter((e) => e.scrollWidth > e.clientWidth + 2)
          .map((e) => e.className)
      )
      assert.deepEqual(issues, [], stage + ' ' + w + ' ' + JSON.stringify(issues))
    }
  }
  try {
    const p = await client(390)
    await customerLogin(p, origin)
    const url = (screen, extra = '') => origin + '/#/pages/platform/index?screen=' + screen + extra

    if (!q.after) {
      if (Date.now() % 28800000 > 3000000) {
        stage = 'unreachable sampling threshold'
        await p.goto(url('fundingCover', '&symbol=ETH'))
        await wait(p, '.fc-unavailable', '无需授权')
        assert.equal(await p.$('.fc-preview'), null)
        await fit(p)
      }
      stage = 'activation'
      await p.goto(origin + '/#/pages/main/main?tab=futures&symbol=SOLUSDT')
      await click(p, '.open-cover')
      await wait(p, '.fc', 'SOL 永续')
      await wait(p, '.fc', '预计应付 0.01')
      await field(p, '.fc-cap input', '1')
      await field(p, '.fc-keep input', '100')
      await fit(p)
      await capture(p, '资金费补足-授权')
      const [preview] = await Promise.all([reply(p, '/funding/cover/preview'), click(p, '.fc-preview')])
      const { terms } = await preview.json()
      assert.equal(terms.spec.symbol, 'SOL')
      assert.equal(terms.spec.cap, '1')
      await wait(p, '.fc-review', '最低保留')
      await fit(p)
      await capture(p, '资金费补足-确认')
      stage = 'interrupt'
      q.dropNextRepay = true
      const [lost] = await Promise.all([commandReply(p, 'funding_cover'), click(p, '.fc-confirm')])
      assert.equal(lost.status(), 503)
      await wait(p, '.fc-resolve', '核对原申请')
      await p.reload()
      await wait(p, '.fc-resolve', '核对原申请')
      stage = 'recover'
      const [res] = await Promise.all([reply(p, '/funding/cover/resolve'), click(p, '.fc-resolve')])
      assert.equal((await res.json()).item.cover, terms.id)
      await wait(p, '.fc-stop', '撤销授权')
      await fit(p)
      await capture(p, '资金费补足-待结算')
      await click(p, '.fc-view')
      await wait(p, '.fc-receipt', terms.id)
      for (const k of ['/funding/cover', '/funding/cover/preview', '/funding/cover/resolve', '/command'])
        assert.ok(signedRoutes.has(k), k)
      assert.deepEqual(errors, [])
      console.log('Funding cover original authorization recovered once after interrupted reply.')
      return
    }
    stage = 'income and balance history'
    await p.goto(url('pnl', '&asset=USDT'))
    await click(p, '.day-cell.today.hasentry')
    await click(p, '.entry-transfer')
    await wait(p, '.income-line', '资金费补足划入')
    await capture(p, '资金费补足-盈亏')
    await click(p, '.cover-income-contact')
    await wait(p, '.support-receipt', q.reference)
    await p.goto(url('balanceDays', '&mode=funding&asset=USDT'))
    await click(p, '.view-day')
    await click(p, '.toggle-entry', '资金费补足划出')
    await wait(p, '.entry-fields', q.reference)
    await capture(p, '资金费补足-日账单')
    await click(p, '.ask-cover')
    await wait(p, '.support-receipt', q.reference)
    stage = 'receipts'
    await p.goto(url('fundingCover', '&symbol=SOL&section=history'))
    await wait(p, '.fc-record', '已足额补足')
    await fit(p)
    await click(p, '.fc-record')
    await wait(p, '.fc-receipt', q.reference)
    await wait(p, '.fc-receipt', '0.01')
    await fit(p)
    await capture(p, '资金费补足-回执')
    for (const [side, reason] of [
      ['credit', '划入'],
      ['debit', '划出']
    ]) {
      stage = side
      await click(p, '.fc-' + side)
      await wait(p, '.journal-entry', '#' + q[side])
      assert.equal((await p.$$('.journal-entry')).length, 1)
      await click(p, '.journal-entry')
      await wait(p, '.journal-detail', '资金费补足' + reason)
      await fit(p)
      if (side === 'credit') await capture(p, '资金费补足-流水')
      await click(p, '.cover-journal')
      await wait(p, '.fc-record', '已足额补足')
      await click(p, '.fc-record')
      await wait(p, '.fc-receipt', q.reference)
    }
    stage = 'customer'
    await click(p, '.fc-help')
    await wait(p, '.support-receipt', '资金费补足凭证')
    await field(p, '.support-note textarea,textarea.support-note', '请核对本期资金费补足金额')
    await fit(p)
    await capture(p, '资金费补足-咨询')
    const [ticket] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(ticket.status(), 200)
    await wait(p, 'body', '请核对本期')
    stage = 'agent login'
    const a = await client(1400)
    await deskLogin(a, origin, q.support, q.mailbox)
    stage = 'agent receipt'
    await click(a, '.thread', '资金费补足咨询')
    await click(a, 'button', '接入会话')
    await click(a, '.support-case-card summary', '资金费补足凭证')
    await wait(a, '.support-case-card', q.reference)
    await wait(a, '.support-case-card', '0.01 USDT')
    assert.equal(
      await a.$eval('.support-case-card', (e) => /可用余额|至少保留|最低保留/.test(e.innerText)),
      false
    )
    await field(a, '.composer textarea', '本次从资金账户补足了 0.01 USDT，授权已结束。')
    await click(a, '.composer button', '发送')
    await wait(a, '.messages', '授权已结束')
    await capture(a, '资金费补足-客服')
    await p.bringToFront()
    await wait(p, 'body', '授权已结束')
    stage = 'admin login'
    const d = await client(1410)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'admin audit'
    await click(d, '[data-section=trading]')
    await click(d, 'button', '资金费补足')
    await wait(d, '.cover-records', '已足额补足')
    await field(d, '.cover-desk [name=reference]', q.reference)
    await click(d, '.cover-desk button', '查询')
    await click(d, '.cover-show')
    await wait(d, '.cover-detail', q.uid)
    await wait(d, '.cover-detail', '#' + q.credit)
    await capture(d, '资金费补足-管理')
    await click(d, '.cover-detail button', '周期对账')
    await wait(d, '[aria-label=永续资金费对账]', '对账差异 0 项')
    await click(d, '[aria-label=永续资金费对账] button', '关闭')
    await click(d, '.cover-detail button', '关闭')
    await click(d, '.cover-desk button', '核对总账')
    await wait(d, '.ledger-audit', '1 份资金费补足授权')
    await wait(d, '.ledger-audit', '对账差异 0 项')
    assert.ok(signedRoutes.has('/funding/cover/history'))
    assert.deepEqual(errors, [])
    console.log(
      'Funding cover settled, checked both journal entries, customer ticket, agent reply and admin reconciliations.'
    )
  } catch (e) {
    console.error('Funding cover test failed at', stage, errors)
    if (!stage.includes('login')) {
      await capture(active, 'cover-debug')
      console.error(await active.evaluate(() => document.body.innerText.slice(-600)))
    }
    throw e
  }
}
