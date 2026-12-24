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
            '.exit-editor,.target,.target .row,.applied-target,.target-review,.target-actions,.exit-review,.target-history'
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
    await capture(p, '合约目标价-' + name)
  }
  try {
    const p = await client(390)
    await customerLogin(p, origin)
    stage = 'chart'
    await p.goto(origin + '/#/pages/main/main?tab=futures&symbol=SOLUSDT')
    await wait(p, '.live-chart-toggle', 'K 线')
    if (!(await p.$('.chart-panel'))) await click(p, '.live-chart-toggle')
    await click(p, '.more-chart-tools')
    await click(p, '.risk-toggle')
    await wait(p, '.risk-open', '多仓')
    await click(p, '.exit-open')
    stage = 'stop'
    await wait(p, '.exit-editor', '平仓数量')
    await click(p, '.exit-editor .options uni-button', '标记价')
    const sl = '[data-leg="stopLoss"] ',
      tp = '[data-leg="takeProfit"] '
    await click(p, sl + '.target-toggle')
    await click(p, '.target .zero')
    await fit(p)
    const preview = async () => {
      const [r] = await Promise.all([reply(p, '/positions/calculator'), click(p, '.preview-target')])
      assert.equal(r.status(), 200)
      return (await r.json()).triggerEstimate.terms
    }
    const a = await preview()
    assert.equal(a.trigger, '100.06')
    await wait(p, '.target .estimate', '100.06')
    await fit(p)
    await frame(p, '.target', '平衡价')
    await click(p, '.use-target')
    await wait(p, sl + '.applied-target', '100.06')
    stage = 'ROI'
    await click(p, tp + '.target-toggle')
    await click(p, '.mode-roi')
    await field(p, '.target-value input,input.target-value', '40')
    const b = await preview()
    assert.equal(b.trigger, '104.06')
    await wait(p, '.target .estimate', '104.06')
    await fit(p)
    await frame(p, '.target', '收益率')
    await click(p, '.use-target')
    stage = 'size change review'
    await click(p, '.exit-editor .options uni-button', '固定数量')
    await wait(p, '.applied-target', '请重新试算')
    await click(p, '.exit-submit')
    await wait(p, '.exit-error', '数量')
    await click(p, '.exit-editor .options uni-button', '全部可平')
    await click(p, '.exit-submit')
    await wait(p, '.target-review', '4.00797')
    await wait(p, '.target-review', '0.00997')
    await fit(p)
    await frame(p, '.exit-review', '确认')
    stage = 'signed command'
    const [sent] = await Promise.all([commandReply(p, 'position_exit'), click(p, '.exit-submit')])
    assert.equal(sent.status(), 200)
    const receipt = await sent.json()
    assert.deepEqual(receipt.triggerEstimates, { takeProfit: b, stopLoss: a })
    await wait(p, '.target-history', '4.00797')
    await wait(p, '.target-history', '0.00997')
    await fit(p)
    await frame(p, '.target-history', '持仓')
    stage = 'edit'
    await click(p, '.edit-exit')
    await wait(p, '.prior-target', '原目标收益率 40%')
    await wait(p, '.prior-target', '原目标净盈亏 0 USDT')
    await fit(p)
    await frame(p, '.prior-target', '修改')
    await click(p, tp + '.keep-target-price')
    await click(p, '.exit-submit')
    await wait(p, '.exit-error', '请为止损重新试算')
    await click(p, sl + '.target-toggle')
    assert.equal((await preview()).trigger, '100.06')
    await click(p, '.use-target')
    await click(p, '.exit-submit')
    await wait(p, '.target-review', '0.00997')
    assert.equal((await p.$$('.target-review')).length, 1)
    stage = 'admin'
    const desk = await client(1500)
    await deskLogin(desk, origin, q.admin, q.mailbox)
    await click(desk, '[data-section=trading]')
    await click(desk, 'button', '合约条件单')
    await click(desk, 'button', '查看执行')
    await wait(desk, '.position-exit-detail', '止损设单试算')
    await wait(desk, '.position-exit-detail', '4.00797')
    await capture(desk, '合约目标价-管理端')
    await click(desk, '.position-exit-detail button', '关闭')
    await click(desk, 'button', '核对换手保护')
    await wait(desk, '.position-exit-detail', '账本差异 0 项')
    await wait(desk, '.position-exit-detail', '目标试算差异')
    await capture(desk, '合约目标价-对账')
    for (const s of ['/positions/risk', '/positions/calculator', '/command'])
      assert.ok(signedRoutes.has(s), s)
    assert.deepEqual(errors, [])
    console.log('Both estimates recorded and displayed at four viewport sizes.')
  } catch (e) {
    console.log(
      stage,
      errors,
      await active?.evaluate(
        () =>
          document.querySelector('.exit-editor,.position-exit-detail')?.innerText?.slice(-560) ||
          document.body.innerText.slice(-340)
      )
    )
    throw e
  }
}
