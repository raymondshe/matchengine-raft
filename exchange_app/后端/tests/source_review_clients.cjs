const assert = require('node:assert/strict')
module.exports = async function ({
  q,
  browser,
  origin,
  field,
  click,
  customerLogin,
  deskLogin,
  capture,
  signedRoutes
}) {
  const make = async (width) => {
    const ctx = await browser.createBrowserContext(),
      p = await ctx.newPage()
    p.setDefaultTimeout(18000)
    await p.setViewport({
      width,
      height: width < 600 ? 880 : 1000,
      isMobile: width < 600,
      hasTouch: width < 600
    })
    return p
  }
  const wait = (p, s, t, timeout = 18000) =>
    p.waitForFunction((s, t) => document.querySelector(s)?.innerText.includes(t), { timeout }, s, t)
  let active,
    stage = 'login'
  try {
    const p = (active = await make(390))
    await customerLogin(p, origin)
    stage = 'price state'
    await p.goto(origin + '/#/pages/main/main?tab=futures&symbol=SOLUSDT')
    await click(p, '.reference-prices')
    await wait(p, '.reference-detail', q.restricted ? '行情源受区域限制' : '当前采样在有效期内')
    if (q.restricted) await capture(p, '合约来源-受限')
    else {
      stage = 'disconnected'
      const before = await p.$eval('.reference-detail', (n) => n.innerText)
      assert.ok(before.includes('有效至'))
      await p.setOfflineMode(true)
      const start = Date.now()
      await wait(p, '.reference-detail', '报价已过期', 102000)
      assert.ok(Date.now() - start > 50000, 'unexpectedly short price window')
      await new Promise((r) => setTimeout(r, Math.max(0, 91500 - (Date.now() - start))))
      await wait(p, '.reference-detail', '报价已过期')
      await capture(p, '合约来源-断网')
      stage = 'restore'
      await p.setOfflineMode(false)
      await click(p, '.ref-detail-row')
      await click(p, '.reference-detail .text-btn', '重新核对')
      await wait(p, '.reference-detail', '当前采样在有效期内')
      assert.notEqual(await p.$eval('.reference-detail', (n) => n.innerText), before)
      // Account, funding and price requests have independent polling intervals.
      // Success on the price route alone should never clear the others' errors.
      await p.waitForFunction(() => !document.body.innerText.includes('未能连接平台服务'), {
        timeout: 25000
      })
      await wait(p, '.reference-detail', '当前采样在有效期内')
      await capture(p, '合约来源-重连')
    }
    stage = 'admin login'
    const d = (active = await make(1440))
    await deskLogin(d, origin, q.admin, q.mailbox)
    if (q.restricted) {
      stage = 'trusted browser login'
      await click(d, '.topbar button', '退出登录')
      const challenges = []
      const detect = (req) => {
        if (new URL(req.url()).pathname === '/api/auth/challenge') challenges.push(req.method())
      }
      d.on('request', detect)
      await field(d, 'input[name=email]', q.admin.email)
      await field(d, 'input[name=password]', q.admin.password)
      await click(d, 'button[type=submit]')
      await d.waitForSelector('.staff-user')
      d.off('request', detect)
      assert.deepEqual(challenges, [])
      console.log('Trusted browser signed back in with email and password, no second email needed.')
    }
    stage = 'eligibility'
    await click(d, '[data-section=trading]')
    await click(d, 'button', '合约参考行情')
    const title = q.restricted ? '可申请首次绑定' : '当前无法绑定'
    await wait(d, '.source-review', title)
    if (!q.restricted) await wait(d, '.ref-blockers', '已有永续')
    await click(d, '.ref-check')
    await wait(d, '.source-review', '候选行情')
    await wait(d, '.source-review', title)
    await wait(d, '.reference-health', q.restricted ? '有效合约 0 / 4' : '有效合约 4 / 4')
    assert.ok(signedRoutes.has('/staff/perp-reference/check'))
    await d.$eval('.source-review', (el) => el.scrollIntoView({ block: 'start' }))
    await capture(d, q.restricted ? '合约来源-首次核对' : '合约来源-已有记录')
    console.log(
      q.restricted
        ? 'Restricted feed remains unpublished after successful read-only preflight.'
        : 'Browser disconnected over 90s, retired price, restored valid price, and verified history blocks source selection.'
    )
  } catch (e) {
    console.error('Reference dashboard test failed at', stage)
    if (!stage.includes('login') && active) {
      await capture(active, 'review-debug')
      console.error(await active.evaluate(() => document.body.innerText.slice(-690)))
    }
    throw e
  }
}
