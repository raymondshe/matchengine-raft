const assert = require('node:assert/strict')
module.exports = async function ({
  q,
  browser,
  origin,
  field,
  click,
  commandReply,
  customerLogin,
  deskLogin,
  capture,
  signedRoutes
}) {
  let stage = 'login',
    current
  const errors = []
  const resize = (p, width) =>
    p.setViewport({ width, height: width < 600 ? 880 : 1000, isMobile: width < 600, hasTouch: width < 600 })
  async function tab(w) {
    const context = await browser.createBrowserContext()
    const p = await context.newPage()
    p.setDefaultTimeout(15500)
    p.on('pageerror', (e) => errors.push(e.message.slice(0, 140)))
    await resize(p, w)
    return p
  }
  const wait = (p, selector, t) =>
    p.waitForFunction((s, t) => document.querySelector(s)?.innerText.includes(t), {}, selector, t)
  const fit = async (p) => {
    for (const w of [320, 360, 430, 390]) {
      await resize(p, w)
      const bad = await p.evaluate(() =>
        [
          document.documentElement,
          ...document.querySelectorAll(
            '.lv-batch,.lv-grid,.lv-segment,.lv-line,.lv-summary,.lv-lot,.lv-levels,.lv-actions'
          )
        ]
          .filter((el) => el.scrollWidth > el.clientWidth + 1)
          .map((el) => el.className)
      )
      assert.deepEqual(bad, [])
    }
    await p.evaluate(() => window.scrollTo(0, 0))
  }
  try {
    const p = (current = await tab(390))
    await customerLogin(p, origin)
    stage = 'open'
    await p.goto(origin + '/#/pages/main/main?tab=futures&symbol=SOLUSDT')
    await click(p, '.open-leverage-batch')
    await p.waitForFunction(() => document.querySelectorAll('.lv-lot').length === 3)
    stage = 'plan'
    await click(p, '.lv-levels uni-button', '5×')
    await click(p, '.lv-release')
    await fit(p)
    await capture(p, '批量调杠杆-仓位')
    await click(p, '.lv-preview')
    await wait(p, '.lv-summary', '120 → 140')
    await wait(p, '.lv-summary', '1 笔不变')
    await fit(p)
    await capture(p, '批量调杠杆-确认')
    stage = 'lost receipt'
    q.dropLeverage = true
    const [ack] = await Promise.all([commandReply(p, 'leverage_batch'), click(p, '.lv-confirm')])
    assert.equal(ack.status(), 503)
    await wait(p, '.lv-message', '核对原申请')
    await p.reload()
    await wait(p, '.lv-recovery', '有一批调整待核对')
    await capture(p, '批量调杠杆-断线')
    stage = 'recover'
    await click(p, '.lv-resolve')
    await wait(p, '.lv-summary', '已调整')
    await wait(p, '.lv-summary', '120 → 140')
    await fit(p)
    await capture(p, '批量调杠杆-回执')
    await click(p, '.lv-actions uni-button', '返回')
    await p.waitForFunction(() => document.querySelectorAll('.lv-lot').length === 3)
    stage = 'choose'
    await click(p, '.lv-choice uni-button', '指定仓位')
    await click(p, '.lv-lot', '空仓')
    await click(p, '.lv-levels uni-button', '10×')
    await wait(p, '.lv-choice', '1')
    await fit(p)
    await capture(p, '批量调杠杆-指定')
    await click(p, '.lv-preview')
    await wait(p, '.lv-summary', '140 → 140')
    const [ack2] = await Promise.all([commandReply(p, 'leverage_batch'), click(p, '.lv-confirm')])
    assert.equal(ack2.status(), 200)
    const receipt = await ack2.json()
    assert.equal(receipt.lines.length, 1)
    assert.equal(receipt.lines[0].movement, null)
    await wait(p, '.lv-summary', '已调整')
    stage = 'history'
    await click(p, '.lv-actions uni-button', '查看批次记录')
    await p.waitForFunction(() => document.querySelectorAll('.lv-receipt').length === 2)
    await fit(p)
    await capture(p, '批量调杠杆-记录')
    await click(p, '.lv-receipt', '已调 2 笔')
    await wait(p, '.lv-summary', '120 → 140')
    stage = 'consult'
    await click(p, '.lv-contact')
    await field(p, '.support-note textarea,textarea.support-note', '请核对这笔杠杆取回的保证金')
    const [ticket] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(ticket.status(), 200)
    await wait(p, 'body', '请核对这笔')
    stage = 'agent login'
    const s = (current = await tab(1380))
    await deskLogin(s, origin, q.support, q.mailbox)
    stage = 'agent'
    await click(s, '.thread', '合约杠杆调整')
    await click(s, 'button', '接入会话')
    await click(s, '.support-case-card summary', '持仓杠杆')
    await wait(s, '.support-case-card', '50 → 20 USDT')
    assert.ok(!(await s.$eval('.support-case-card', (e) => e.innerText)).includes('120 → 140'))
    await capture(s, '批量调杠杆-客服')
    stage = 'admin login'
    const d = (current = await tab(1500))
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'admin'
    await click(d, '[data-section=trading]')
    await click(d, '.toolbar button', '批量调杠杆')
    await wait(d, '.lv-records', '120 → 140')
    await capture(d, '批量调杠杆-管理')
    await click(d, '.lv-inspect')
    await wait(d, '.lv-detail', receipt.id)
    await click(d, '.lv-detail button', '关闭')
    await field(d, '.lv-search input[aria-label^=批次]', receipt.lines[0].contract)
    await click(d, '.lv-search button', '查询')
    await wait(d, '.lv-records', '120 → 140')
    const buttons = await d.$$('.lv-inspect')
    await buttons[1].click()
    await wait(d, '.lv-detail', '50 → 20')
    assert.equal(await d.$eval('.lv-detail .table-wrap', el=>el.clientWidth+1>=el.scrollWidth),true)
    await capture(d, '批量调杠杆-管理明细')
    await click(d, '.lv-detail button', '单笔回执')
    await wait(d, '.leverage-facts', '50 → 20')
    for (const path of ['', '/preview', '/lots', '/resolve'])
      assert.ok(signedRoutes.has('/positions/leverage/batches' + path))
    assert.deepEqual(errors, [])
    console.log(
      'Three clients verified both directions, selected lot, lost response, restart, signed routes, receipt and support scope at 320-430px.'
    )
  } catch (e) {
    console.error('Leverage UI failed at', stage, errors)
    if (current && !stage.includes('login')) {
      await capture(current, 'lv-debug')
      console.error(await current.evaluate(() => document.body.innerText.slice(-540)))
    }
    throw e
  }
}
