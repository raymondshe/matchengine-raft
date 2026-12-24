const fs = require('node:fs')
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
            '.ladder,.ladder .line,.ladder .choices,.ladder .grid,.ladder .numbers,.tier-record,.ladder-review,.execution,.support-receipt,.sheet-content'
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

    await wait(p, '.lot-card', '分档止盈止损')
    await frame(p, '.lot-card', '合约分档-入口', 160)
    await click(p, '.lot-ladder')
    stage = 'ladder fields'
    await wait(p, '.editor', '核对 2 档条件')
    if (q.direct) {
      stage = 'five levels at 320 px'
      await click(p, '.tier-count-5')
      await field(p, '.step input,input.step', '1')
      await click(p, '.fill-prices')
      await click(p, '.ladder-preview')
      await wait(p, '.ladder-review', '第 5 档')
      await fit(p)
      const [ack] = await Promise.all([commandReply(p, 'position_exit'), click(p, '.ladder-confirm')])
      assert.equal(ack.status(), 200)
      assert.equal((await ack.json()).exitLevels.length, 5)
      await wait(p, '.tier-record', '第 5 档')
      await size(p, 320)
      await p.goto(trade + 'futures&symbol=SOLUSDT')
      await wait(p, '.live-chart-toggle', 'K 线')
      if (!(await p.$('.chart-panel'))) await click(p, '.live-chart-toggle')
      await click(p, '.more-chart-tools')
      await click(p, '.risk-toggle')
      await wait(p, '.risk-open', '多仓')
      await click(p, '.exit-fit')
      await p.waitForSelector('.exit-fit.chosen')
      await p.waitForFunction(() => document.querySelector('.chart-panel .plot-area')?.clientHeight >= 293)
      await frame(p, '.chart-panel', '合约分档-五档K线')
      await click(p, '.risk-open')
      await wait(p, '.edit-ladder', '5 档待触发')
      await click(p, '.edit-ladder')
      await wait(p, '.ladder-active', '5 档待触发')
      await size(p, 390)
      stage = 'replace five with three'
    }
    await click(p, '.tier-count-3')
    await field(p, '.step input,input.step', '3')
    await click(p, '.fill-prices')
    await wait(p, '.editor', '3 / 3 SOL')
    await fit(p)
    await capture(p, '合约分档-设置')
    await click(p, '.tier-edit')
    await click(p, '.takeProfit-limit')
    await field(p, '.execution input', '102')
    await click(p, '.execution .pick', 'IOC')
    await fit(p)
    await capture(p, '合约分档-限价')
    await click(p, '.execution-done')
    await wait(p, '.tier-edit', '102 · IOC')
    stage = 'preview'
    await click(p, '.ladder-preview')
    await wait(p, '.ladder-review', '第 3 档')
    await wait(p, '.ladder-review', '止盈 ≥ 109')
    await fit(p)
    await capture(p, '合约分档-确认')
    stage = 'submit'
    q.dropNextLadder = !q.direct
    const [reply0] = await Promise.all([commandReply(p, 'position_exit'), click(p, '.ladder-confirm')])
    assert.equal(reply0.status(), q.direct ? 200 : 503)
    let r
    if (!q.direct) {
      await wait(p, '.ladder-pending', '核对原申请')
      await p.reload()
      await wait(p, '.ladder-pending', '核对原申请')
      await capture(p, '合约分档-断线恢复')
      await p.goto(entry + 'orders&section=exits')
      await wait(p, '.pending-ladder', 'SOL 分档保护')
      await wait(p, '.open-ladder', '查看整组')
      await capture(p, '合约分档-历史记录')
      await click(p, '.pending-ladder')
      await wait(p, '.ladder-pending', '核对原申请')
      const [found] = await Promise.all([
        reply(p, '/positions/exits/resolve'),
        click(p, '.ladder-pending .btn')
      ])
      r = (await found.json()).item
    } else r = await reply0.json()
    assert.equal(r.contract, q.lot)
    assert.equal(r.exitLevels.length, 3)
    assert.equal(r.replaced.length, q.direct ? 5 : 0)
    stage = 'receipts and two triggers'
    await wait(p, '.ladder-note', '已设置 3 档')
    await wait(p, '.tier-record', '第 3 档')
    await fit(p)
    await capture(p, '合约分档-委托')
    stage = 'K line and risk controls'
    await p.goto(trade + 'futures&symbol=SOLUSDT')
    await wait(p, '.live-chart-toggle', 'K 线')
    if (!(await p.$('.chart-panel'))) await click(p, '.live-chart-toggle')
    if (!(await p.$('.risk-open'))) {
      await click(p, '.more-chart-tools')
      await click(p, '.risk-toggle')
    }
    await wait(p, '.risk-open', '多仓')
    if (!(await p.$('.exit-fit.chosen'))) await click(p, '.exit-fit')
    await p.waitForSelector('.exit-fit.chosen')
    await frame(p, '.chart-panel', '合约分档-K线')
    await click(p, '.risk-open')
    await wait(p, '.edit-ladder', '3 档待触发')
    await click(p, '.edit-ladder')
    await wait(p, '.ladder-active', '3 档待触发')
    await click(p, '.ladder-active')
    await wait(p, '.tier-record', '第 3 档')
    stage = 'two triggers'
    fs.writeFileSync(q.flag, 'confirmed')
    for (let i = 0; i < 400 && !fs.existsSync(q.flag + '.done'); i++)
      await new Promise((ok) => setTimeout(ok, 150))
    assert.ok(fs.existsSync(q.flag + '.done'))
    await click(p, '.ladder-report .text-btn', '刷新')
    await p.waitForFunction(
      () =>
        document.querySelectorAll('.tier-record .exit-state').length === 3 &&
        [...document.querySelectorAll('.tier-record .exit-state')].filter((e) =>
          e.innerText.includes('已触发')
        ).length === 2
    )
    await fit(p)
    await wait(p, '.group-totals', '2 SOL')
    await wait(p, '.group-totals', '1 档')
    await capture(p, '合约分档-两档成交')
    stage = 'support'
    await click(p, '.group-contact')
    await wait(p, '.support-receipt', '分档止盈止损凭证')
    await field(p, '.support-note textarea,textarea.support-note', '请核对已成交的前两档和剩余的保护。')
    await fit(p)
    await capture(p, '合约分档-咨询')
    const [ticket] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(ticket.status(), 200)
    await p.goto(origin + '/#/pages/support/index')
    await click(p, '.page-head .btn', '新建会话')
    await click(p, '.pick-support-record')
    await click(p, '.support-groups .tab', '交易')
    await click(p, '.support-types .chip', '分档止盈止损')
    await wait(p, '.support-record-option', 'SOL')
    await click(p, '.support-record-option')
    await click(p, '.resume-support')
    await wait(p, 'body', '请核对已成交')
    stage = 'agent login'
    const agent = await client(1400)
    await deskLogin(agent, origin, q.support, q.mailbox)
    stage = 'agent receipt'
    await click(agent, '.thread', '分档止盈止损咨询')
    await click(agent, 'button', '接入会话')
    await click(agent, '.support-case-card summary', '分档止盈止损凭证')
    await wait(agent, '.support-case-card', '已成交 1')
    await wait(agent, '.support-case-card', '1 笔待触发')
    await field(agent, '.composer textarea', '前两档各成交 1 SOL，第三档仍待触发。')
    await click(agent, '.composer button', '发送')
    await wait(agent, '.messages', '各成交 1 SOL')
    await capture(agent, '合约分档-客服')
    await p.bringToFront()
    await wait(p, 'body', '各成交 1 SOL')
    stage = 'group cancel'
    active = p
    await p.goto(entry + 'exitLadder&symbol=SOL&section=group&order=' + r.id)
    await wait(p, '.tier-record', '第 3 档')
    await click(p, '.group-cancel')
    await wait(p, '.ladder-review', '整组待触发条件')
    await capture(p, '合约分档-撤销确认')
    await click(p, '.ladder-confirm')
    await wait(p, '.ladder-note', '已撤销 1 条')
    await wait(p, '.tier-record', '已撤销')
    await wait(p, '.group-totals', '0 档')
    assert.equal(await p.$('.group-cancel'), null)
    await capture(p, '合约分档-撤销结果')
    stage = 'admin login'
    const d = await client(1500)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'admin review'
    await click(d, '[data-section=trading]')
    await click(d, 'button', '合约条件单')
    await wait(d, 'body', '分档止盈止损 · 第 3 档')
    await capture(d, '合约分档-管理列表')
    await click(d, 'button', '查看执行')
    await wait(d, '.position-exit-detail', r.id)
    await click(d, '.ladder-history button', '查看本组分档')
    await wait(d, '.ladder-history', '本组各档与接续仓位')
    await capture(d, '合约分档-管理明细')
    await click(d, '.position-exit-detail button', '关闭')
    await click(d, 'button', '核对换手保护')
    await wait(d, '.position-exit-detail', '账本差异 0 项')
    await wait(d, '.position-exit-detail', '分档保护组数')
    await capture(d, '合约分档-对账')
    assert.deepEqual(errors, [])
    for (const name of [
      '/positions/risk',
      '/positions/exits',
      '/command',
      '/orders/limits',
      ...(q.direct ? [] : ['/positions/exits/resolve'])
    ])
      assert.ok(signedRoutes.has(name), name)
    console.log(
      'Signed H5, ledger, stepped exits, support case, staff reply, group cancellation and audit passed'
    )
  } catch (e) {
    console.error('Exit ladder test failed at', stage, errors)
    if (!stage.includes('login')) {
      await capture(active, 'ladder-debug')
      console.error(await active.evaluate(() => document.body.innerText.slice(-730)))
    }
    throw e
  }
}
