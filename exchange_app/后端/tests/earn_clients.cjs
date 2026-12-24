const assert = require('node:assert/strict')

module.exports = async function ({
  q,
  browser,
  origin,
  field,
  click,
  reply,
  commandReply,
  registerCustomer,
  deskLogin,
  capture,
  signedRoutes
}) {
  const errors = []
  let stage = 'admin',
    active
  const viewport = (p, width) =>
    p.setViewport({ width, height: width < 600 ? 854 : 970, isMobile: width < 600, hasTouch: width < 600 })
  async function client(width) {
    const ctx = await browser.createBrowserContext(),
      p = await ctx.newPage()
    p.on('pageerror', (e) => errors.push(e.message.slice(0, 100)))
    p.setDefaultTimeout(14000)
    await viewport(p, width)
    active = p
    return p
  }
  const wait = (p, s, t) =>
    p.waitForFunction((s, t) => document.querySelector(s)?.innerText.includes(t), {}, s, t)
  async function commit(p, kind, selector, text = '') {
    const [ack] = await Promise.all([commandReply(p, kind), click(p, selector, text)])
    assert.equal(ack.status(), 200, stage)
    return ack.json()
  }
  async function layout(p) {
    for (const width of [320, 360, 430, 390]) {
      await viewport(p, width)
      await p.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))))
      const issues = await p.evaluate(() =>
        [
          document.documentElement,
          ...document.querySelectorAll(
            '.roll-body,.roll-panel,.roll-proof,.authorizations,.roll-body .pair,.earn-stack,.earn-stack .line,.earn-tabs,.earn-sheet,.earn-stack .panel,.support-types,.support-search,.earn-sheet .field'
          )
        ]
          .filter((el) => el.scrollWidth > el.clientWidth + 1)
          .map((el) => [el.className, el.scrollWidth, el.clientWidth])
      )
      assert.deepEqual(issues, [], stage + ' ' + width + ' ' + JSON.stringify(issues))
    }
  }
  try {
    const desk = await client(1460)
    await deskLogin(desk, origin, q.admin, q.mailbox)
    await click(desk, '[data-section="earn"]')
    await click(desk, '.earn-grant')
    await commit(desk, 'sandbox_admin_fund', '.earn-submit')
    await wait(desk, 'body', '管理员联调余额已领取')
    await desk.waitForFunction(() => !document.querySelector('.earn-grant'))
    stage = 'publish'
    await click(desk, '.earn-publish')
    for (const [name, value] of [
      ['cap', '2500'],
      ['personal', '800'],
      ['percent', '3.65']
    ])
      await field(desk, '.earn-dialog input[name=' + name + ']', value)
    await wait(desk, '.earn-reserve', '7.5 USDT')
    await click(desk, '.earn-preview')
    await wait(desk, '.earn-dialog', '确认发布')
    await capture(desk, '活期赚币-预算确认')
    const launch = await commit(desk, 'earn_publish', '.earn-submit')
    assert.equal(launch.budget, '7.5')
    await wait(desk, '.earn-list', '申购中')
    const p = await client(390)
    stage = 'signup'
    await registerCustomer(p, origin, '.sandbox-wallet')
    await commit(p, 'sandbox_fund', '.sandbox-wallet .btn', '领取测试余额')
    await p.goto(origin + '/#/pages/platform/index?screen=services')
    await click(p, '.service-grid .panel', '活期赚币')
    stage = 'subscribe'
    await wait(p, '.earn-offer', '3.65%')
    await layout(p)
    await click(p, '.earn-buy')
    await field(p, '.earn-amount input', '525.12345678')
    await click(p, '.earn-preview')
    await wait(p, '.earn-sheet', '525.12345678')
    await wait(p, '.earn-confirm-account', '资金账户')
    await p.waitForFunction(() => !document.querySelector('.toast-msg'))
    await layout(p)
    await capture(p, '活期赚币-确认申购')
    stage = 'recover dropped acknowledgement'
    q.dropEarnReply = true
    const [lost] = await Promise.all([commandReply(p, 'earn_subscribe'), click(p, '.earn-confirm')])
    assert.equal(lost.status(), 503)
    await p.waitForSelector('.earn-check')
    await p.reload()
    await p.waitForSelector('.earn-check')
    const [resolved] = await Promise.all([reply(p, '/earn/requests/resolve'), click(p, '.earn-check')])
    const receipt = await resolved.json()
    assert.equal(receipt.status, 'posted')
    await wait(p, '.details', receipt.item.id)
    await capture(p, '活期赚币-断线找回')
    await click(p, '.earn-tab-mine')
    await wait(p, '.earn-offer', '525.12345678')
    await new Promise((ok) => setTimeout(ok, 1100))
    await click(p, '.earn-reload')
    await p.waitForSelector('.earn-collect')
    await layout(p)
    await capture(p, '活期赚币-我的持仓')
    if(q.roll) return await require('./reinvest_clients.cjs')({q,p,desk,client,origin,field,click,wait,commit,commandReply,reply,layout,capture,deskLogin,signedRoutes,errors})
    stage = 'collect'
    await click(p, '.earn-collect')
    const claim = await commit(p, 'earn_collect', '.earn-confirm')
    assert.ok(Number(claim.reward) > 0)
    await wait(p, '.details', claim.id)
    active = desk
    stage = 'pause'
    await click(desk, '.earn-gate', '暂停')
    await commit(desk, 'earn_pause', '.earn-submit')
    await wait(desk, '.earn-list', '暂停申购')
    await capture(desk, '活期赚币-运营管理')
    active = p
    stage = 'partial redemption'
    await click(p, '.earn-tab-mine')
    await wait(p, '.earn-offer', '暂停申购')
    assert.equal(await p.$('.earn-buy'), null)
    await click(p, '.earn-redeem')
    await field(p, '.earn-amount input', '125.12345678')
    await click(p, '.earn-preview')
    await wait(p, '.earn-confirm-account', '现货账户')
    await layout(p)
    const first = await commit(p, 'earn_redeem', '.earn-confirm')
    assert.equal(first.principalAfter, '400')
    assert.equal(first.account, 'spot')
    await wait(p, '.details', first.id)
    await layout(p)
    await capture(p, '活期赚币-赎回凭证')
    stage = 'support'
    await click(p, '.earn-contact')
    await field(p, '.support-note textarea,textarea.support-note', '请帮我核对活期赎回和这笔现货奖励')
    await commit(p, 'ticket', '.submit-support-case')
    await wait(p, 'body', '请帮我核对')
    await p.goto(origin + '/#/pages/support/index')
    await click(p, '.page-head .btn', '新建会话')
    await click(p, '.pick-support-record')
    await click(p, '.support-types .chip', '赚币')
    await wait(p, '.support-record-option', first.id)
    await layout(p)
    await click(p, '.support-record-option')
    await click(p, '.resume-support')
    await wait(p, 'body', '请帮我核对')
    const agent = await client(1360)
    stage = 'agent'
    await deskLogin(agent, origin, q.support, q.mailbox)
    await click(agent, '.thread', '活期赚币')
    await click(agent, 'button', '接入会话')
    await click(agent, '.support-case-card summary', '活期赚币')
    await wait(agent, '.support-case-card', '125.12345678')
    await wait(agent, '.support-case-card', first.id)
    await wait(agent, '.support-case-card', launch.product)
    await capture(agent, '活期赚币-客服核对')
    stage = 'resume'
    active = desk
    await click(desk, '.earn-gate', '恢复')
    await commit(desk, 'earn_resume', '.earn-submit')
    await wait(desk, '.earn-list', '申购中')
    active = p
    stage = 'redeem remaining to funding'
    await p.goto(origin + '/#/pages/platform/index?screen=earn')
    await wait(p, '.earn-offer', '可申购')
    await click(p, '.earn-redeem')
    await click(p, '.earn-funding')
    await click(p, '.field-action', '全部')
    await click(p, '.earn-preview')
    const last = await commit(p, 'earn_redeem', '.earn-confirm')
    assert.equal(last.amount, '400')
    assert.equal(last.account, 'funding')
    assert.equal(last.principalAfter, '0')
    await wait(p, '.details', last.id)
    await click(p, '.earn-all')
    await p.waitForFunction(() => document.querySelectorAll('.earn-entry').length === 4)
    await capture(p, '活期赚币-全部记录')
    stage = 'journal and receipt'
    await p.goto(origin + '/#/pages/platform/index?screen=orders&section=flows')
    await click(p, '.journal-entry', '#'+last.credit+' ')
    await wait(p, '.journal-reference', last.id)
    await click(p, '.earn-journal')
    await wait(p, '.details', last.id)
    await wait(p, '.details', '资金账户')
    await capture(p, '活期赚币-资金流水回查')
    stage = 'reconciliation'
    active = desk
    await field(desk, '.earn-filter input[placeholder="完整凭证编号"]', first.id)
    await click(desk, '.earn-filter [type=submit]')
    await desk.waitForFunction(() => document.querySelectorAll('.earn-detail').length === 1)
    await click(desk, '.earn-detail')
    await wait(desk, '.earn-dialog', first.id)
    await wait(desk, '.earn-dialog', '400 USDT')
    await capture(desk, '活期赚币-后台流水')
    await click(desk, '.earn-dialog button', '关闭')
    await click(desk, 'button', '核对资金总账')
    await wait(desk, 'dialog', '7 条活期记录')
    await wait(desk, 'dialog', '对账差异 0 项')
    for (const route of ['/earn', '/earn/history', '/command', '/earn/requests/resolve'])
      assert.ok(signedRoutes.has(route), route)
    assert.deepEqual(errors, [])
    console.log(
      'Signed admin publish, dropped response, manual reward, pause, two redemption wallets, support and reconciliation passed.'
    )
  } catch (e) {
    console.error('earn stage', stage, errors)
    if (active && stage !== 'signup' && stage !== 'admin') await capture(active, 'earn-debug').catch(() => {})
    throw e
  }
}
