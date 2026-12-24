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
            '.reduce-root,.review-reduce,.leg,.line,.facts,.group,.choices,.history-row,.support-receipt,.sheet-content'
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
  try {
    const p = await client(390)
    await customerLogin(p, origin)
    stage = 'futures'
    await p.goto(trade + 'futures&symbol=SOLUSDT')
    await wait(p, '.position-tools', '同向减仓')
    await frame(p, '.position-tools', '减仓-合约入口', 140)
    await click(p, '.open-reduce')
    stage = 'selection'
    await wait(p, '.group', '可平 3')
    await click(p, '.group', '空仓')
    await wait(p, '.reduce-form', '预计减仓')
    await click(p, '.group', '多仓')
    await click(p, '.switch uni-button', '按数量')
    await field(p, '.qty-input input', '3.01')
    await wait(p, '.reduce-form', '超过当前可平量')
    await field(p, '.qty-input input', '1.25')
    await click(p, '.allocation uni-button', '后开先平')
    await click(p, '.preview-reduce')
    await wait(p, '.review-reduce', '1.25')
    assert.equal((await p.$$('.review-reduce .leg')).length, 1)
    await click(p, '.sheet .icon-btn')
    await click(p, '.switch uni-button', '按比例')
    await click(p, '.percentages uni-button', '自定义')
    await field(p, '.custom-pct input', '101')
    await wait(p, '.reduce-form', '请输入 1 至 100 的整数比例')
    await field(p, '.custom-pct input', '33')
    await wait(p, '.reduce-form', '0.99 SOL')
    await click(p, '.percentages uni-button', '50%')
    await click(p, '.allocation uni-button', '等比例')
    await fit(p)
    await frame(p, '.reduce-form', '减仓-选择仓位', 76)
    stage = 'preview'
    const [preview] = await Promise.all([reply(p, '/positions/reduce/preview'), click(p, '.preview-reduce')])
    assert.equal(preview.status(), 200)
    const t = (await preview.json()).terms
    assert.deepEqual(
      t.lines.map((l) => l.quantity),
      ['0.4', '1.1']
    )
    await wait(p, '.review-reduce', '3 笔成交')
    await fit(p)
    await capture(p, '减仓-确认')
    stage = 'submit'
    q.dropNextReduce = q.drop
    const [sent] = await Promise.all([commandReply(p, 'position_reduce'), click(p, '.confirm-reduce')])
    assert.equal(sent.status(), q.drop ? 503 : 200)
    if (q.drop) {
      assert.ok(q.lostReduce)
      await wait(p, '.pending-reduce', '核对原申请')
      stage = 'recover after reload'
      await p.reload()
      await wait(p, '.pending-reduce', '核对原申请')
      await capture(p, '减仓-中断恢复')
      const [verified] = await Promise.all([
        reply(p, '/positions/reduce/resolve'),
        click(p, '.resolve-reduce')
      ])
      assert.equal((await verified.json()).status, 'posted')
    }
    stage = 'receipt'
    await wait(p, '.review-reduce', t.id)
    await fit(p)
    await capture(p, '减仓-回执')
    await click(p, '.reduce-order')
    await click(p, '.open-order-receipt', '原委托')
    await wait(p, '.order-reduction', '同向减仓回执')
    await frame(p, '.order-reduction', '减仓-成交明细', 180)
    await click(p, '.order-reduction')
    await wait(p, '.history-row', '1.5 SOL')
    await fit(p)
    await click(p, '.history-row')
    await wait(p, '.review-reduce', t.id)
    await click(p, '.support-reduce')
    stage = 'ticket'
    await wait(p, '.support-receipt', '同向减仓凭证')
    await field(
      p,
      '.support-note textarea,textarea.support-note',
      '为什么可平量为 3 SOL，减了一半之后还剩 1.7 SOL？'
    )
    await fit(p)
    const customerCard = await p.$eval('.support-receipt', (e) => e.innerText)
    assert.ok(customerCard.includes('0.1503 USDT') && !customerCard.includes('0.1503 SOL'))
    await capture(p, '减仓-客服咨询')
    const [s] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(s.status(), 200)
    stage = 'support login'
    const a = await client(1420)
    await deskLogin(a, origin, q.support, q.mailbox)
    stage = 'support'
    await click(a, '.thread', '合约同向减仓咨询')
    await click(a, 'button', '接入会话')
    await click(a, '.support-case-card summary')
    await wait(a, '.support-case-card', '等比例')
    await wait(a, '.support-case-card', '3 笔成交')
    assert.ok(!(await a.$eval('.support-case-card', (e) => e.innerText.includes('可用余额'))))
    await field(a, '.composer textarea', '本次按可平量减了 1.5 SOL。平仓挂单占用的 0.2 SOL 仍保留在仓位内。')
    await click(a, '.composer button', '发送')
    await wait(a, '.messages', '仍保留在仓位内')
    const staffCard = await a.$eval('.support-case-card', (e) => e.innerText)
    assert.ok(staffCard.includes('0.1503 USDT') && !staffCard.includes('0.1503 SOL'))
    assert.ok(!staffCard.includes(' · long · '))
    await capture(a, '减仓-客服核对')
    active = p
    await p.bringToFront()
    await wait(p, 'body', '仍保留在仓位内')
    await p.goto(entry + 'reduce')
    await wait(p, '.group', '可平 1.5')
    await wait(p, '.history-row', '1.5 SOL')
    await frame(p, '.reduce-history', '减仓-持仓及记录', 516)
    stage = 'admin login'
    const d = await client(1480)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'admin'
    await click(d, '[data-section=trading]')
    await click(d, 'button', '同向减仓')
    await wait(d, '.exit-records', '减多仓')
    await field(d, '.exit-filters [aria-label="顾客 UID"]', q.uid)
    await field(d, '.exit-filters [aria-label="业务编号"]', t.lines[1].contract)
    await click(d, '.exit-filters button', '查询')
    await wait(d, '.exit-records', '1.5 SOL')
    await capture(d, '减仓-管理端')
    await click(d, '.exit-records button', '核对回执')
    await wait(d, 'dialog', t.id)
    await wait(d, 'dialog', '仓位 2')
    await capture(d, '减仓-管理明细')
    await click(d, 'dialog button', '关闭')
    await click(d, 'button', '核对总账')
    await wait(d, 'dialog', '1 组同向减仓')
    await wait(d, 'dialog', '对账差异 0 项')
    await capture(d, '减仓-管理对账')
    assert.deepEqual(errors, [])
    for (const uri of [
      '/command',
      '/positions/reduce/groups',
      '/positions/reduce/preview',
      '/positions/reduce',
      '/orders/receipt',
      '/staff/ledger/audit',
      ...(q.drop ? ['/positions/reduce/resolve'] : [])
    ])
      assert.ok(signedRoutes.has(uri), uri)
    console.log('Group reduction, signed clients, support and accounting passed. Lost reply:', !!q.lostReduce)
  } catch (e) {
    console.error('Group reduction failure at', stage, errors)
    if (!stage.includes('login')) {
      await capture(active, 'reduce-debug')
      console.error(await active.evaluate(() => document.body.innerText.slice(-640)))
    }
    throw e
  }
}
