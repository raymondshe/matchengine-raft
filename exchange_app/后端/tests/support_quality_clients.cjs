const assert = require('node:assert/strict')
module.exports = async function ({
  q,
  browser,
  origin,
  click,
  field,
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
            '.quality-bar,.quality-form,.stars,.choices,.sheet-content,.ask-return,.quality-info'
          )
        ]
          .filter((e) => e.scrollWidth > e.clientWidth + 2)
          .map((e) => e.className)
      )
      assert.deepEqual(issues, [], stage + ' ' + w + ' ' + JSON.stringify(issues))
    }
  }
  async function command(p, k, sel, txt = '') {
    const [r] = await Promise.all([commandReply(p, k), click(p, sel, txt)])
    const data = await r.json()
    assert.equal(r.status(), 200, k + ': ' + (data.error || ''))
    return data
  }
  async function recovered(p, k, sel) {
    q.dropSupport = true
    const receipt = p.waitForResponse(
      (r) => new URL(r.url()).pathname === '/api/tickets/submission' && r.status() === 200
    )
    const [lost] = await Promise.all([commandReply(p, k), click(p, sel)])
    assert.equal(lost.status(), 503)
    const result = await (await receipt).json()
    assert.equal(result.item.operation, k)
    return result.item
  }
  try {
    const customer = await client(390)
    await customerLogin(customer, origin)
    stage = 'new ticket'
    await customer.goto(origin + '/#/pages/support/index')
    await click(customer, '.page-head .primary', '新建会话')
    await field(customer, '.description textarea', '想核对一次钱包划转，在哪里能看到资金去向？')
    const original = await command(customer, 'ticket', '.sheet .primary', '联系客服')
    await wait(customer, '.bubble', '资金去向')
    stage = 'agent login'
    const agent = await client(1280)
    await deskLogin(agent, origin, q.support, q.mailbox)
    assert.equal((await agent.$$('[data-section=quality]')).length, 0)
    stage = 'reply'
    await command(agent, 'claim_ticket', '.conversation button', '接入会话')
    await field(agent, '.composer textarea', '可以在钱包中查看历史记录。')
    await command(agent, 'message', '.composer button', '发送')
    active = customer
    await customer.bringToFront()
    await wait(customer, '.bubble', '查看历史记录')
    await click(customer, '.room-head .chip', '结束')
    await command(customer, 'end_ticket', '.sheet .primary', '确认结束')
    stage = 'rate'
    await click(customer, '.quality-open', '评价服务')
    await click(customer, '.stars [aria-label="2 星"]')
    await click(customer, '.choices .chip', '未解决')
    await click(customer, '.ask-return')
    await click(customer, '.tags .chip', '解答质量')
    const note = '没有找到资金账户的划转记录入口，希望能提供具体路径。'
    await field(customer, '.rating-note textarea', note)
    await fit(customer)
    await capture(customer, '客服回访-顾客评价')
    await recovered(customer, 'support_rate', '.submit-rating')
    await wait(customer, '.quality-info', '等待回访')
    await agent.bringToFront()
    await wait(agent, '.conversation', '查看历史记录')
    assert.ok(!(await agent.evaluate(() => document.body.innerText)).includes(note))
    stage = 'admin login'
    const admin = await client(1440)
    await deskLogin(admin, origin, q.admin, q.mailbox)
    stage = 'review'
    await click(admin, '[data-section=quality]')
    await wait(admin, '.quality-card', note)
    await click(admin, '.quality-filters button', '待回访')
    await admin.waitForSelector('.quality-filters button[aria-pressed=true]')
    await wait(admin, '.quality-filters .primary', '待回访')
    await capture(admin, '客服回访-管理队列')
    await click(admin, '.quality-card button', '原会话')
    await wait(admin, '.conversation', '查看历史记录')
    await click(admin, '[data-section=quality]')
    await click(admin, '.quality-card button', '发起回访')
    await field(admin, 'dialog textarea', '打开资产页，进入划转记录，点开对应的一笔即可查看转出和转入账户。')
    const answer = await recovered(admin, 'support_return', 'dialog button[type=submit]')
    assert.equal(answer.ticket, original.id)
    await wait(admin, '.conversation', '等待顾客确认结果')
    assert.ok(!(await admin.$eval('.conversation', (n) => n.innerText)).includes('结束会话'))
    await capture(admin, '客服回访-管理员会话')
    stage = 'customer replies'
    active = customer
    await customer.bringToFront()
    await click(customer, '.quality-bar .text-btn', '查看回访')
    await wait(customer, '.bubble', '转入账户')
    await field(customer, '.composer input', '我找到了，可以直接在记录上继续咨询吗？')
    await click(customer, '.quality-open', '确认结果')
    await customer.waitForFunction(() => document.body.innerText.includes('请先发送或清空回访草稿'))
    assert.equal((await customer.$$('.confirm-solved')).length, 0)
    await command(customer, 'message', '.composer .primary', '发送')
    await wait(customer, '.bubble', '继续咨询')
    await customer.waitForSelector('.quality-open:not([disabled])')
    await click(customer, '.quality-open', '确认结果')
    await customer.waitForSelector('.confirm-solved', { visible: true })
    stage = 'new message during confirmation'
    active = admin
    await admin.bringToFront()
    await wait(admin, '.conversation', '继续咨询')
    await field(admin, '.composer textarea', '可以，在客服中心新建会话时选择对应的业务回执即可。')
    await command(admin, 'message', '.composer button', '发送')
    active = customer
    await customer.bringToFront()
    await wait(customer, '.quality-form', '新进展')
    assert.equal((await customer.$$('.confirm-solved')).length, 0)
    await click(customer, '.quality-form .secondary', '返回会话')
    await wait(customer, '.bubble', '业务回执')
    await fit(customer)
    if (await customer.$('.support-new')) await click(customer, '.support-new')
    await capture(customer, '客服回访-顾客会话')
    await click(customer, '.quality-open', '确认结果')
    await customer.waitForSelector('.confirm-solved', { visible: true })
    await capture(customer, '客服回访-确认结果')
    const result = await recovered(customer, 'support_confirm', '.confirm-solved')
    assert.equal(result.room, answer.room)
    await wait(customer, '.quality-info', '顾客确认已解决')
    await click(customer, '.quality-bar .text-btn', '原会话')
    await wait(customer, '.bubble', '资金去向')
    stage = 'verified status'
    active = admin
    await click(admin, '[data-section=quality]')
    await wait(admin, '.quality-state', '顾客确认已解决')
    await click(admin, '.quality-body button')
    await wait(admin, '.quality-agent', '清除筛选')
    assert.ok(signedRoutes.has('/tickets/quality') && signedRoutes.has('/command'))
    assert.deepEqual(errors, [])
    console.log(
      'Signed customer, support, admin, 320-430 px, original link, privacy, message race and confirmation verified.'
    )
  } catch (e) {
    console.error('Service quality test failed at', stage, errors)
    if (!stage.includes('login')) {
      await capture(active, 'support-debug')
      console.error(await active.evaluate(() => document.body.innerText.slice(-580)))
    }
    throw e
  }
}
