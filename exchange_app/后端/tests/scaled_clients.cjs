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
            '.scaled-screen,.scaled-screen .line,.scaled-screen .pile,.duo,.segments,.coin-line,.choices,.review-table,.price-row,.support-receipt,.working-actions,.personal-order,.order-actions,.sheet-content'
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

  const put = (p, s, v) => field(p, '.scaled-' + s + ' input,input.scaled-' + s, v)
  const top = (p) => p.evaluate(() => window.scrollTo(0, 0))
  const base = '/orders/scaled'
  async function fill(p, l, h, qty, n = '3') {
    await put(p, 'upper', h)
    await put(p, 'lower', l)
    await put(p, 'quantity', qty)
    await put(p, 'parts', n)
  }
  async function preview(p) {
    const [r] = await Promise.all([reply(p, base + '/preview'), click(p, '.submit-draft')])
    const data = await r.json()
    assert.equal(r.status(), 200, data.error)
    await wait(p, '.review', '限价加权均价')
    await fit(p)
    await p.waitForFunction(
      (n) => document.querySelectorAll('.signed-leg').length === n,
      {},
      data.terms.spec.parts
    )
    return data.terms
  }
  async function accept(p, drop = false) {
    await click(p, '.agree')
    q.loseScaled = drop
    const [r] = await Promise.all([commandReply(p, 'scaled_order'), click(p, '.confirm-scaled')])
    assert.equal(r.status(), drop ? 503 : 200)
    if (drop) {
      await p.waitForSelector('.resolve-request')
      await p.reload()
      await p.waitForSelector('.resolve-request')
      await capture(p, '分批-回执恢复')
      const [res] = await Promise.all([reply(p, base + '/resolve'), click(p, '.resolve-request')])
      assert.equal((await res.json()).status, 'posted')
    }
    await wait(p, '.leg', '委托回报')
    await fit(p)
  }
  async function cancel(p) {
    await click(p, '.cancel-batch')
    const [r] = await Promise.all([commandReply(p, 'scaled_cancel'), click(p, '.confirm-cancel')])
    assert.equal(r.status(), 200)
    await wait(p, '.well', '批量撤销')
  }
  try {
    const p = await client(390)
    await customerLogin(p, origin)
    stage = 'spot entry'
    await p.goto(trade + 'trade&symbol=ETHUSDT')
    await wait(p, '.open-scaled', '分批委托')
    await click(p, '.open-scaled')
    await wait(p, '.mark', '2000')
    await fill(p, '1800', '2000', '0.03')
    await click(p, '.shape-random')
    await fit(p)
    await top(p)
    await capture(p, '分批-随机设置')
    const random = await preview(p)
    assert.equal(random.spec.distribution, 'random')
    await capture(p, '分批-随机预览')
    await close(p)
    stage = 'spot confirmation'
    await click(p, '.shape-flat')
    await top(p)
    await capture(p, '分批-现货设置')
    const spot = await preview(p)
    assert.equal(spot.snapshot.layout.total, '57')
    await capture(p, '分批-提交确认')
    await accept(p, q.drop)
    stage = 'actual spot fills'
    await wait(p, '.well', '0.012')
    await top(p)
    await capture(p, '分批-部分成交')
    await p.$eval('.leg', (e) => e.scrollIntoView({ block: 'start' }))
    await capture(p, '分批-成交明细')
    await p.$$eval('.leg-detail', (els) => els[1].click())
    await wait(p, '.order-scaled', '第 2 档')
    await wait(p, '.ticket-detail', '手续费')
    await capture(p, '分批-手续费')
    await close(p)
    stage = 'K line origin'
    await p.goto(trade + 'trade&symbol=ETHUSDT')
    await p.waitForFunction(() => document.querySelectorAll('.working-actions .scaled-link').length === 2)
    await top(p)
    await click(p, '.live-chart-toggle', '展开 K 线')
    await wait(p, '.live-chart-toggle', '收起 K 线')
    await click(p, '.more-chart-tools')
    await click(p, '.personal-toggle', '我的交易')
    await click(p, '.personal-strip .chart-link', '当前委托')
    await p.waitForFunction(() => document.querySelectorAll('.personal-order .scaled-link').length === 2)
    await fit(p)
    await capture(p, '分批-K线')
    await click(p, '.personal-order .scaled-link')
    await wait(p, '.well', '0.012')
    stage = 'cancellation'
    await click(p, '.cancel-level')
    const [one] = await Promise.all([commandReply(p, 'cancel_order'), click(p, '.confirm-cancel')])
    assert.equal(one.status(), 200)
    await wait(p, '.well', '剩余挂单 · 1 笔')
    await cancel(p)
    await wait(p, '.state', '部分成交后结束')
    await top(p)
    await capture(p, '分批-已撤余单')
    stage = 'isolated margin'
    await click(p, '.nav-new')
    await click(p, '.market-margin')
    await click(p, '.symbol-ETH')
    await click(p, '.side-sell')
    await click(p, '.effect-AUTO_BORROW_REPAY')
    await fill(p, '2000', '2080', '0.03')
    await click(p, '.shape-ascending')
    const margin = await preview(p)
    assert.equal(margin.snapshot.borrow, '0.03')
    await capture(p, '分批-逐仓借款')
    await accept(p)
    await wait(p, '.well', '累计借入')
    await cancel(p)
    stage = 'perp entry'
    await p.goto(trade + 'futures&symbol=SOLUSDT')
    await wait(p, '.open-scaled', '分批委托')
    await click(p, '.open-scaled')
    await wait(p, '.mark', '100')
    await click(p, '.lev-5')
    await click(p, '.side-buy')
    await fill(p, '98', '102', '3')
    await fit(p)
    await top(p)
    await capture(p, '分批-合约开仓')
    const fut = await preview(p)
    assert.equal(fut.snapshot.layout.required, '60')
    await accept(p)
    await wait(p, '.well', '1 / 3')
    await top(p)
    await capture(p, '分批-合约执行')
    await cancel(p)
    stage = 'reduce only'
    await p.goto(trade + 'futures&symbol=SOLUSDT')
    await click(p, '.lot-scaled')
    await wait(p, '.well', '持仓 1 SOL')
    await wait(p, '.well', '已占用 0 SOL')
    await fill(p, '102', '104', '1.1', '2')
    await wait(p, '.well', '超过当前可平数量')
    await click(p, '.fill-close', '填入可平 1 SOL')
    await fit(p)
    await click(p, '.shape-descending')
    await top(p)
    await capture(p, '分批-指定仓位')
    const closeout = await preview(p)
    assert.ok(closeout.spec.contract)
    assert.equal(closeout.spec.side, 'sell')
    await capture(p, '分批-只减仓')
    await accept(p)
    await cancel(p)
    await click(p, '.nav-history')
    await p.waitForFunction(() => document.querySelectorAll('.batch-row').length === 4)
    await fit(p)
    await capture(p, '分批-历史')
    await click(p, '.batch-row', '现货')
    stage = 'support'
    await click(p, '.scaled-help')
    await wait(p, '.support-receipt', '分批委托凭证')
    await wait(p, '.support-receipt', '0.012')
    await field(
      p,
      '.support-note textarea,textarea.support-note',
      '想核对本批实际成交数量，剩下的挂单还在吗？'
    )
    await fit(p)
    await capture(p, '分批-咨询')
    const [s] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(s.status(), 200)
    stage = 'support login'
    const a = await client(1420)
    await deskLogin(a, origin, q.support, q.mailbox)
    stage = 'agent'
    await click(a, '.thread', '分批委托咨询')
    await click(a, 'button', '接入会话')
    await click(a, '.support-case-card summary', '分批委托凭证')
    await wait(a, '.support-case-card', '0.012')
    assert.ok(!(await a.$eval('.support-case-card', (el) => el.innerText)).includes('借入上限'))
    await field(
      a,
      '.composer textarea',
      '共成交 0.012 ETH，余单已撤销。点击凭证可核对各档实际成交价格和手续费。'
    )
    await click(a, '.composer button', '发送')
    await wait(a, '.messages', '余单已撤销')
    await capture(a, '分批-客服')
    await p.bringToFront()
    await wait(p, 'body', '余单已撤销')
    await capture(p, '分批-回复')
    stage = 'admin login'
    const d = await client(1440)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'admin'
    await click(d, '[data-section=trading]')
    await click(d, 'button', '分批委托')
    await wait(d, '.scaled-records', '部分成交后结束')
    await field(d, '[aria-label="分批顾客 UID"]', q.uid)
    await click(d, '.scaled-query button', '查询')
    await wait(d, '.scaled-records', '部分成交后结束')
    await capture(d, '分批-管理端')
    await field(d, '[aria-label="分批编号"]', spot.id)
    await click(d, '.scaled-query button', '查询')
    await click(d, '.scaled-records button', '逐档明细')
    await wait(d, '.scaled-info', spot.id)
    await wait(d, '.scaled-events', '1890')
    await wait(d, '.scaled-info dd', '1900 USDT')
    await wait(d, '.scaled-info dd', '1890 USDT')
    assert.ok(!(await d.$eval('.scaled-info', (e) => e.innerText)).includes('[object '))
    await capture(d, '分批-管理明细')
    await click(d, '.scaled-info button', '关闭')
    await click(d, 'button', '核对总账')
    await wait(d, 'dialog', '11 笔分档限价单')
    await wait(d, 'dialog', '对账差异 0 项')
    await capture(d, '分批-总账')
    assert.deepEqual(errors, [])
    for (const uri of [base, base + '/preview', base + '/detail', '/command', '/staff/ledger/audit'])
      assert.ok(signedRoutes.has(uri), uri)
    assert.equal(signedRoutes.has(base + '/resolve'), q.drop)
    console.log(
      'Scaled: four batches, 11 orders, three markets and reduced position reservations. All widths, roles, signed recovery and ledger passed.',
      q.drop ? 'Recovered' : 'Direct'
    )
  } catch (e) {
    console.error('Scaled failure at', stage, errors)
    if (!stage.includes('login')) await capture(active, 'scaled-debug')
    throw e
  }
}
