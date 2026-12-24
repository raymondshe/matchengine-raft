const assert = require('node:assert/strict')
module.exports = async function ({
  q,
  browser,
  origin,
  click,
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
            '.reference-detail,.ref-detail-row,.dual-entry,.dual-open,.dual-proof,.dual-line,.dual-prices,.dual-item,.source-block,.sheet-content,.fine-print'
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
    stage = 'public quote access'
    await p.goto(origin + '/#/pages/main/main?tab=futures&symbol=SOLUSDT')
    await wait(p, '.dual-open', '查看报价')
    await click(p, '.dual-open')
    await wait(p, '.dual-proof', '指数价偏差')
    await fit(p)
    await click(p, '.sheet-head [aria-label="关闭"]')
    await p.waitForSelector('.dual-proof', { hidden: true })
    stage = 'customer login'
    await customerLogin(p, origin)

    stage = 'dual trade'
    await p.goto(origin + '/#/pages/main/main?tab=futures&symbol=SOLUSDT')
    await wait(p, '.dual-open', '双源计价')
    await fit(p)
    await capture(p, '双源报价-合约')
    await click(p, '.reference-prices')
    await wait(p, '.reference-detail', '当前采样在有效期内')
    await wait(p, '.reference-detail', 'Bitget / MEXC 等权')
    await fit(p)
    await capture(p, '合约来源-有效期')
    await click(p, '.sheet-head [aria-label="关闭"]')
    await p.waitForSelector('.reference-detail', { hidden: true })
    await click(p, '.dual-open')
    stage = 'quote proof'
    await wait(p, '.dual-proof', 'MEXC')
    await wait(p, '.dual-proof', '指数价偏差')
    await fit(p)
    await capture(p, '双源报价-明细')
    await click(p, '.dual-rules')
    await wait(p, '.fine-print', '0.5%')
    await fit(p)
    await capture(p, '双源报价-规则')
    await click(p, '.dual-rules')
    const count = (await p.$$('.dual-item')).length
    assert.ok(count >= 2)
    await p.$$eval('.dual-item', (items) => items[1].click())
    await p.waitForFunction(() => document.querySelectorAll('.dual-item')[1]?.classList.contains('selected'))
    const stamp = await p.$eval('.price-tile .strong', (el) => el.innerText)
    await click(p, '.dual-refresh')
    await p.waitForFunction(
      (prev) =>
        document.querySelector('.price-tile .strong') &&
        document.querySelector('.price-tile .strong').innerText !== prev,
      {},
      stamp
    )
    await click(p, '.sheet-head [aria-label="关闭"]')
    await p.waitForSelector('.dual-proof', { hidden: true })
    stage = 'funding observation'
    await click(p, '.funding-open')
    await click(p, '.funding-details .chip', '查看本期采样')
    await wait(p, '.funding-row', '参考价')
    await click(p, '.funding-row .dual-open')
    await wait(p, '.dual-proof', '原始采样')
    await wait(p, '.dual-proof', '指数价偏差')
    await fit(p)
    await capture(p, '双源报价-资金费')
    stage = 'admin login'
    const d = await client(1440)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'reference health'
    await click(d, '[data-section=trading]')
    await click(d, 'button', '合约参考行情')
    await wait(d, '.reference-health', '有效合约 4 / 4')
    assert.equal((await d.$$('.quote-proof')).length, 4)
    await capture(d, '双源报价-管理')
    stage = 'source preflight'
    await wait(d, '.reference-review-body', '已绑定双源')
    await click(d, '.ref-check')
    await wait(d, '.reference-review-body', '候选行情')
    await d.$eval('.source-review', (el) => el.scrollIntoView({ block: 'start' }))
    await capture(d, '合约来源-预检')
    await click(d, '.ref-state')
    await click(d, '.ref-proof summary')
    await wait(d, '.ref-proof', '四市核对通过')
    await click(d, '.ref-legacy summary')
    await d.$eval('.source-review', (el) => el.scrollIntoView({ block: 'start' }))
    await capture(d, '合约来源-绑定凭证')
    assert.ok(signedRoutes.has('/staff/perp-reference/check'))
    await click(d, '.quote-proof')
    stage = 'audit original'
    await wait(d, '.dual-readout', '核对一致')
    await wait(d, '.dual-readout', 'Bitget')
    await wait(d, '.dual-readout', 'MEXC')
    await capture(d, '双源报价-管理核对')
    await click(d, '.quote-all')
    await wait(d, '.dual-history', '标记偏差')
    await click(d, '.inspect-sample')
    await wait(d, '.dual-readout', '核对一致')
    await capture(d, '双源报价-历史')
    assert.ok(signedRoutes.has('/market/references'))
    assert.deepEqual(errors, [])
    console.log(
      'Customer and admin separately recomputed the original quotes, 320 to 430px layout and live history verified.'
    )
  } catch (e) {
    console.error('Reference pricing test failed at', stage, errors)
    if (!stage.includes('login')) {
      await capture(active, 'ref-debug')
      console.error(await active.evaluate(() => document.body.innerText.slice(-600)))
    }
    throw e
  }
}
