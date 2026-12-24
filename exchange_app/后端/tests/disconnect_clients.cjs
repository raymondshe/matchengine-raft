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
  const errors = []
  let stage = 'login',
    current
  async function client(width, height) {
    const ctx = await browser.createBrowserContext()
    const p = await ctx.newPage()
    p.setDefaultTimeout(15000)
    p.on('pageerror', (e) => errors.push(e.message.slice(0, 180)))
    await p.setViewport({ width, height, isMobile: width < 600, hasTouch: width < 600 })
    current = p
    return p
  }
  const wait = (p, s, t, timeout = 15000) =>
    p.waitForFunction((s, t) => document.querySelector(s)?.innerText.includes(t), { timeout }, s, t)
  const shot = (p, t) => capture(p, '断线保护-' + t)
  const customer = await client(390, 844)
  const fit = async (p) => {
    for (const width of [320, 360, 430, 390]) {
      await p.setViewport({ width, height: 844, isMobile: true, hasTouch: true })
      await p.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))))
      const invalid = await p.evaluate(() =>
        [
          document.documentElement,
          ...document.querySelectorAll(
            '.disconnect-page,.disconnect-page .panel,.dg-candidate,.duration,.filters,.dg-detail,.sheet,.dialog-body,.mini,.dg-log,.details,.dg-active'
          )
        ]
          .filter((el) => el.scrollWidth > el.clientWidth + 2)
          .map((el) => [el.className, el.scrollWidth, el.clientWidth])
      )
      assert.deepEqual(invalid, [], stage + ' ' + width + ' ' + JSON.stringify(invalid))
    }
  }
  try {
    await customerLogin(customer, origin)
    stage = 'select'
    const url = origin + '/#/pages/platform/index?screen=disconnect'
    await customer.goto(url)
    await customer.waitForFunction(() => document.querySelectorAll('.dg-candidate').length === 3)
    await click(customer, '.dg-time-15')
    await click(customer, '.dg-all')
    await wait(customer, '.dg-preview', '3 笔')
    await fit(customer)
    await shot(customer, '选择挂单')
    stage = 'preview'
    await click(customer, '.dg-preview')
    await wait(customer, '.dialog-body', '3 笔')
    await fit(customer)
    await shot(customer, '确认保护')
    stage = 'response loss'
    q.dropGuard = true
    const [lost] = await Promise.all([
      commandReply(customer, 'disconnect_arm'),
      click(customer, '.dg-confirm')
    ])
    assert.equal(lost.status(), 503)
    await wait(customer, '.dg-active', '心跳正常')
    await wait(customer, '.dg-active', '第 1 次心跳')
    await new Promise((done) => setTimeout(done, 400))
    assert.ok(await customer.$eval('.dg-active .count', (el) => parseInt(el.innerText) <= 15))
    await shot(customer, '心跳')
    stage = 'reconnect after reload'
    let silent = 0
    const sentBeat = (r) => {
      if (r.url().endsWith('/orders/disconnect/beat')) silent++
    }
    customer.on('request', sentBeat)
    await customer.reload()
    await wait(customer, '.dg-active', '本页面未续期')
    await customer.waitForFunction(
      () => parseInt(document.querySelector('.dg-active .count')?.innerText) <= 9
    )
    customer.off('request', sentBeat)
    assert.equal(silent, 0)
    await shot(customer, '重新接续')
    await click(customer, '.dg-resume')
    await wait(customer, '.dg-active', '第 2 次心跳')
    stage = 'stop'
    await click(customer, '.dg-stop')
    await wait(customer, '.sheet', '保留')
    await shot(customer, '关闭确认')
    await click(customer, '.dg-stop-confirm')
    await customer.waitForFunction(() => document.querySelectorAll('.dg-candidate').length === 3)
    await click(customer, '.dg-time-15')
    await click(customer, '.dg-all')
    await click(customer, '.dg-preview')
    await click(customer, '.dg-confirm')
    await wait(customer, '.dg-active', '心跳正常')
    stage = 'foreground another page'
    await customer.goto(origin + '/#/pages/platform/index?screen=cancelOrders')
    await customer.waitForSelector('.dg-link')
    await customer.waitForResponse((r) => r.url().endsWith('/orders/disconnect/beat') && r.status() === 200, {
      timeout: 10000
    })
    await customer.goto(url)
    await wait(customer, '.dg-active', '心跳正常')
    stage = 'offline'
    await customer.setOfflineMode(true)
    await wait(customer, '.dg-active', '等待心跳确认', 12000)
    await wait(customer, '.dg-active', '截止时间，核对结果中', 25000)
    await customer.setOfflineMode(false)
    stage = 'receipt'
    await wait(customer, '.dg-detail', '已撤 3 / 3', 22000)
    await fit(customer)
    await shot(customer, '撤单凭证')
    assert.equal(await customer.$$eval('.dg-result', (a) => a.length), 3)
    await click(customer, '.sheet [aria-label="关闭"]')
    await wait(customer, '.disconnect-page', '主动关闭')
    await shot(customer, '历史')
    await click(customer, '.dg-log', '超时已撤单')
    await click(customer, '.dg-help')
    stage = 'support'
    await field(customer, '.support-note textarea,textarea.support-note', '请帮我核对断线保护的解冻明细')
    const [sent] = await Promise.all([
      commandReply(customer, 'ticket'),
      click(customer, '.submit-support-case')
    ])
    assert.equal(sent.status(), 200)
    const agent = await client(1370, 920)
    await deskLogin(agent, origin, q.support, q.mailbox)
    await click(agent, '.thread', '断线')
    await click(agent, 'button', '接入会话')
    await click(agent, '.support-case-card summary', '断线')
    await wait(agent, '.support-case-card', '3 / 3')
    await wait(agent, '.support-case-card', '190 USDT')
    await shot(agent, '客服')
    await field(agent, '.composer textarea', '三笔余单已按保护设置撤销，资金解冻记录可在凭证核对。')
    await click(agent, '.composer button', '发送')
    await customer.bringToFront()
    await wait(customer, 'body', '三笔余单')
    stage = 'admin'
    const admin = await client(1480, 990)
    await deskLogin(admin, origin, q.admin, q.mailbox)
    await click(admin, '[data-section=trading]')
    await click(admin, 'button', '断线撤单保护')
    await field(admin, 'input[aria-label="保护账户 UID"]', q.uid)
    await click(admin, '.dg-search')
    await wait(admin, '.dg-records', '超时已撤单')
    await click(admin, '.dg-records button', '查看凭证')
    await wait(admin, '.dg-receipt', q.order)
    await click(admin, 'button', '核对断线保护')
    await wait(admin, '.dg-audit', '核对通过')
    await admin.$eval('.dg-desk', (e) => e.scrollIntoView({ block: 'center' }))
    await shot(admin, '管理核对')
    assert.deepEqual(errors, [])
    assert.ok(signedRoutes.has('/orders/disconnect/beat'))
    console.log('Guard UI: 4 widths, signed heartbeat, stop, response loss, offline, staff audit and help OK')
  } catch (e) {
    console.error('Disconnect UI stage', stage, errors)
    await shot(current, '调试')
    throw e
  }
}
