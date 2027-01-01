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
            '.limit-launch,.above-limit,.steps,.limit-body,.limit-grid,.limit-record,.loan-effect,.interest-page,.interest-detail,.day-report,.day-report .d-cols,.day-report .d-row,.day-proof,.day-event,.interest-page .line,.interest-detail .line,.repay-page,.debt,.repay-amount,.pick-debt,.repay-page .line,.repay-entry,.repay-review,.repay-receipt,.sources,.repay-pending,.support-types,.support-receipt,.credit-links'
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
    stage = 'margin overview'
    await p.goto(url('margin', '&symbol=ETH'))
    await wait(p, '.credit-grid', '0.15')
    await fit(p)
    if(q.limits) return await require('./margin_limit_clients.cjs')({
      q,p,origin,client,wait,fit,click,field,commandReply,capture,deskLogin,reply,signedRoutes,errors,
      at(s,page=p){stage=s;active=page}
    })
    if(q.interest) return await require('./interest_clients.cjs')({
      q,p,origin,client,wait,fit,click,field,commandReply,capture,deskLogin,reply,signedRoutes,errors,
      at(s,page=p){stage=s;active=page}
    })
    await capture(p, '多账户还款-入口')
    await click(p, '.wallet-repay-open')
    stage = 'source selection'
    await wait(p, '.repay-page', '选择负债 · 1 / 2')
    await fit(p)
    await click(p, '.repay-preview')
    await wait(p, '.repay-review', '尚缺')
    await capture(p, '多账户还款-可用不足')
    assert.equal(await p.$('.repay-confirm'), null)
    await click(p, '.repay-review .text-btn', '返回调整')
    await p.waitForSelector('.repay-review',{hidden:true})
    await click(p, '.pick-debt', 'SOL 逐仓')
    await wait(p,'.repay-page','选择负债 · 2 / 2')
    await field(p, 'input[aria-label="SOL逐仓还款 USDT"],.debt.marked + .debt.marked input', '60')
    await wait(p, '.repay-page', '请输入大于零')
    assert.equal(await p.$eval('.repay-preview', (b) => b.disabled||b.hasAttribute('disabled')), true)
    await field(p, 'input[aria-label="SOL逐仓还款 USDT"],.debt.marked + .debt.marked input', '20')
    await click(p, '.source-spot')
    await click(p, '.source-funding')
    await wait(p, '.funds', '70 USDT')
    await fit(p)
    await capture(p, '多账户还款-账户顺序')
    stage = 'review'
    const [res] = await Promise.all([reply(p, '/margin/repayments/preview'), click(p, '.repay-preview')])
    assert.equal(res.status(), 200)
    const q0 = await res.json(),
      id = q0.terms.id
    assert.equal(q0.terms.covered, true)
    assert.deepEqual(q0.terms.spec.sources, ['margin', 'spot', 'funding'])
    assert.equal(q0.terms.rows[1].limit, '20')
    await wait(p, '.repay-review', '各账户扣款上限')
    await fit(p)
    await capture(p, '多账户还款-确认')
    stage = 'submit and recover'
    q.dropNextRepay = !q.direct
    const [sent] = await Promise.all([commandReply(p, 'wallet_repay'), click(p, '.repay-confirm')])
    assert.equal(sent.status(), q.direct ? 200 : 503)
    let rec
    if (!q.direct) {
      await wait(p, '.repay-pending', '核对原申请')
      await p.reload()
      await wait(p, '.repay-pending', '核对原申请')
      await capture(p, '多账户还款-断线恢复')
      const [resolve] = await Promise.all([
        reply(p, '/margin/repayments/resolve'),
        click(p, '.repay-resolve')
      ])
      rec = (await resolve.json()).item
    } else rec = await sent.json()
    assert.equal(rec.id, id)
    await wait(p, '.repay-receipt', id)
    await wait(p, '.repay-receipt', '还清 1 笔')
    await fit(p)
    await capture(p, '多账户还款-回执')
    stage = 'funding journal'
    await click(p, '.repay-debit')
    await wait(p, '.list-row', '多账户还款划出')
    await wait(p, '.journal-entry', '#' + rec.items[0].parts.find((part) => part.debit).debit)
    await wait(p, '.journal-all', '查看该账户全部流水')
    assert.equal((await p.$$('.journal-entry')).length, 1)
    await fit(p)
    await click(p, '.journal-entry')
    await wait(p, '.journal-detail', '多账户还款划出')
    await capture(p, '多账户还款-付款流水')
    await click(p, '.repay-journal')
    await wait(p, '.repay-entry', rec.items[0].paid)
    await click(p, '.repay-entry')
    stage = 'isolated journal'
    await click(p, '.repay-movement')
    await wait(p, '.list-row', '逐仓还款')
    await wait(p, '.journal-entry', '#' + rec.items[0].movement)
    await wait(p, '.journal-filter', 'ETH 逐仓')
    await wait(p, '.journal-all', '查看该账户全部流水')
    await fit(p)
    await capture(p, '多账户还款-定位流水')
    if (q.direct) {
      await click(p, '.journal-all')
      await p.waitForFunction(() => document.querySelectorAll('.journal-entry').length > 1)
      await wait(p, '.journal-filter', 'ETH 逐仓')
    }
    await p.reload()
    await wait(p, '.journal-entry', '#' + rec.items[0].movement)
    await wait(p, '.journal-all', '查看该账户全部流水')
    assert.equal((await p.$$('.journal-entry')).length, 1)
    await click(p, '.journal-entry')
    await wait(p, '.journal-detail', '查看多账户还款回执')
    await click(p, '.repay-journal')
    await wait(p, '.repay-entry', rec.items[0].paid)
    stage = 'loan link'
    await p.goto(url('margin', '&symbol=ETH'))
    await click(p, '.credit-links .text-btn', '借还记录')
    await click(p, '.repayment-receipt')
    await wait(p, '.repay-entry', rec.items[0].paid)
    await fit(p)
    await capture(p, '多账户还款-关联记录')
    await click(p, '.repay-entry')
    stage = 'support'
    await click(p, '.repay-support')
    await wait(p, '.support-receipt', '多账户还款凭证')
    await field(p, '.support-note textarea,textarea.support-note', '请核对这批两笔逐仓还款和利息')
    await fit(p)
    await capture(p, '多账户还款-咨询')
    const [ticket] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(ticket.status(), 200)
    await p.goto(origin + '/#/pages/support/index')
    await click(p, '.page-head .btn', '新建会话')
    await click(p, '.pick-support-record')
    await click(p, '.support-groups .tab', '交易')
    await click(p, '.support-types .chip', '多账户还款')
    await wait(p, '.support-record-option', '2 笔还款')
    await fit(p)
    await click(p, '.support-record-option')
    await click(p, '.resume-support')
    await wait(p, 'body', '请核对这批两笔')
    stage = 'agent login'
    const a = await client(1400)
    await deskLogin(a, origin, q.support, q.mailbox)
    stage = 'agent receipt'
    await click(a, '.thread', '多账户还款咨询')
    await click(a, 'button', '接入会话')
    await click(a, '.support-case-card summary', '多账户还款凭证')
    await wait(a, '.support-case-card', rec.items[0].repayment)
    await wait(a, '.support-case-card', rec.items[1].repayment)
    assert.equal(
      await a.$eval('.support-case-card', (el) => /可用余额|剩余本金|账户顺序|MULTI/.test(el.innerText)),
      false
    )
    await field(a, '.composer textarea', '已核对。ETH 逐仓的 USDT 已还清，SOL 逐仓本次偿还 20 USDT。')
    await click(a, '.composer button', '发送')
    await wait(a, '.messages', '已核对。')
    await capture(a, '多账户还款-客服')
    await p.bringToFront()
    await wait(p, 'body', '已核对。')
    stage = 'admin login'
    const d = await client(1450)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'admin review'
    await click(d, '[data-section=trading]')
    await click(d, 'button', '多账户还款')
    await wait(d, '.repay-records', '1 / 2 笔')
    await field(d, '.repay-desk [name=uid]', q.uid)
    await field(d, '.repay-desk [name=reference]', rec.items[1].repayment)
    await click(d, '.repay-desk button', '查询')
    await wait(d, '.repay-records', '1 / 2 笔')
    await capture(d, '多账户还款-管理列表')
    await click(d, '.repay-detail')
    await wait(d, '.repay-facts', id)
    await wait(d, '.repay-facts', rec.items[0].paid)
    await capture(d, '多账户还款-管理回执')
    await click(d, '.repay-origin')
    await wait(d, '.ledger-history', '多账户还款划出')
    await capture(d, '多账户还款-管理流水')
    await click(d, '.ledger-history button', '关闭')
    await click(d, '.repay-facts button', '关闭')
    await click(d, '.repay-desk button', '核对总账')
    await wait(d, '.ledger-audit', '1 批多账户还款 · 2 笔还款明细')
    await wait(d, '.ledger-audit', '对账差异 0 项')
    await capture(d, '多账户还款-总账')
    assert.deepEqual(errors, [])
    for (const route of [
      '/margin/repayments',
      '/margin/repayments/preview',
      ...(q.direct ? [] : ['/margin/repayments/resolve']),
      '/command'
    ])
      assert.ok(signedRoutes.has(route), route)
    console.log(
      'Signed multi-account repayment, wallet, loan history, customer receipt, support and staff ledger passed'
    )
  } catch (e) {
    console.error('Wallet repayment test failed at', stage, errors)
    if (!stage.includes('login')) {
      await capture(active, 'repay-debug')
      console.error(await active.evaluate(() => document.body.innerText.slice(-600)))
    }
    throw e
  }
}
