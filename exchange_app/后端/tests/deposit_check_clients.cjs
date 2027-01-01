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
            '.deposit-tx,.verify-tools,.deposit-check,.support-note,.check-actions,.check-hash,.sheet-content,.support-record-option,.support-types,.support-results,.check-entry'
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

  async function frame(p, selector, name, margin = 90) {
    await p.$eval(selector, (el, dy) => window.scrollBy(0, el.getBoundingClientRect().top - dy), margin)
    await new Promise((r) => setTimeout(r, 320))
    await capture(p, name)
  }

  try {
    const p = await client(390)
    await customerLogin(p, origin)
    stage = 'wallet'
    await click(p, '.deposit-coins uni-button', 'ETH')
    await click(p, '.deposit-coins uni-button', 'USDT')
    await field(p, '.deposit-tx input', 'invalid')
    await click(p, '.deposit-check-open')
    await wait(p, '.verify-error', '64')
    await field(p, '.deposit-tx input', q.order)
    await fit(p)
    await frame(p, '.deposit-coins', '充值查询-入口', 120)
    stage = 'preview'
    const [preview] = await Promise.all([reply(p, '/tickets/receipt'), click(p, '.deposit-check-open')])
    assert.equal(preview.status(), 200)
    const data = await preview.json()
    assert.equal(data.ticket, null)
    assert.equal(data.current.state, 'unmatched')
    await wait(p, '.deposit-check', '暂未查到')
    await wait(p, '.check-hash', q.order)
    await field(p, '.support-note textarea,textarea.support-note', '请帮我核对这笔以太坊网络的 USDT 充值。')
    await fit(p)
    await capture(p, '充值查询-待核对')
    const [ticket] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(ticket.status(), 200)
    await wait(p, '.case-card-open', '充值未到账查询')
    stage = 'support login'
    const d = await client(1440)
    await deskLogin(d, origin, q.support, q.mailbox)
    stage = 'claim'
    await click(d, '.thread', '充值未到账查询')
    await wait(d, 'button', '接入会话')
    assert.equal(await d.$('.support-case-card'), null)
    assert.equal(await d.evaluate((tx) => document.body.innerText.includes(tx), q.order), false)
    await click(d, 'button', '接入会话')
    await click(d, '.support-case-card summary')
    await wait(d, '.support-case-card', '暂未查到')
    await wait(d, '.support-case-card', q.order)
    await capture(d, '充值查询-客服待查')
    active = p
    stage = 'verify'
    await click(p, '.case-card-open')
    await wait(p, '.check-initial', '暂未查到')
    const [verify] = await Promise.all([reply(p, '/deposits/verify'), click(p, '.retry-deposit')])
    assert.equal(verify.status(), 200)
    await wait(p, '.check-result', '25 USDT')
    await click(p, '.check-lines')
    await wait(p, '.check-entry', '区块')
    await fit(p)
    await capture(p, '充值查询-入账')
    const [repeated] = await Promise.all([reply(p, '/deposits/verify'), click(p, '.retry-deposit')])
    assert.equal((await repeated.json()).new, 0)
    await wait(p, '.check-note', '已核对')
    await click(p, '.sheet-head .icon-btn')
    active = d
    stage = 'live desk'
    await d.bringToFront()
    await wait(d, '.support-case-card[open]', '25 USDT')
    await wait(d, '.support-case-card[open]', '暂未查到')
    await field(d, '.composer textarea', '这笔充值已到账 25 USDT，请在资金账户中查看。')
    await click(d, '.composer button', '发送')
    await wait(d, '.messages', '请在资金账户中查看')
    await capture(d, '充值查询-客服核对')
    stage = 'history'
    active = p
    await p.bringToFront()
    await wait(p, 'body', '请在资金账户中查看')
    await capture(p, '充值查询-会话')
    await click(p, '.page-head .btn', '新建会话')
    await click(p, '.pick-support-record')
    await click(p, '.support-types uni-button', '未到账查询')
    await wait(p, '.support-record-option', '25 USDT')
    await field(p, '.support-reference input', q.order)
    await click(p, '.support-search .chip', '查询')
    await wait(p, '.support-search', '清除')
    await wait(p, '.support-record-option', '25 USDT')
    await fit(p)
    await capture(p, '充值查询-历史')
    await click(p, '.support-record-option')
    await wait(p, '.resume-support', '进入已有会话')
    await wait(p, '.check-result', '25 USDT')
    await click(p, '.resume-support')
    await wait(p, '.case-card-open', '充值未到账查询')
    assert.deepEqual(errors, [])
    for (const path of ['/command', '/tickets/receipt', '/deposits/verify'])
      assert.ok(signedRoutes.has(path), path)
    console.log(
      'Deposit lookup, claim, updates without chat traffic, duplicate check and searchable history passed.'
    )
  } catch (e) {
    if (!stage.includes('login')) {
      console.error(stage, errors, await active?.evaluate(() => document.body.innerText.slice(-540)))
      await capture(active, 'check-debug').catch(() => {})
    }
    throw e
  }
}
