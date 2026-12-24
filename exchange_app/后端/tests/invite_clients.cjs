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
  signedRoutes,
  codeFor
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
            '.invite-page,.hero,.income,.invite-page .line,.invite-page .entry,.detail,.tier,.sheet-content,.adjust,.split,.support-receipt,.auth-panel,.invite-register,.binding,.invite-page .filters'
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

  const entry = origin + '/#/pages/platform/index?screen=invite'
  async function post(p, kind, button, status = 200) {
    const [response] = await Promise.all([commandReply(p, kind), click(p, button)])
    assert.equal(response.status(), status)
    return response.json()
  }
  const focus = async (p) => {
    active = p
    await p.bringToFront()
  }
  try {
    const h = await client(390)
    await customerLogin(h, origin, q.inviter)
    stage = 'host summary'
    await h.goto(entry)
    await wait(h, '.invite-row', '0.00003 ETH')
    await click(h, '.invite-expand')
    await wait(h, '.detail', '6%')
    assert.ok(!(await h.$eval('.invite-page', (e) => e.innerText)).includes(q.order))
    await fit(h)
    await capture(h, '邀请-邀请人')
    await click(h, '.invite-new')
    await click(h, '.less-spot')
    await click(h, '.more-perp')
    await wait(h, '.sheet', '好友 4%')
    await wait(h, '.sheet', '好友 6%')
    await fit(h)
    await capture(h, '邀请-设置比例')
    stage = 'lost response and reload'
    q.loseInvite = true
    await post(h, 'invite_create', '.invite-confirm', 503)
    await h.waitForSelector('.invite-resolve')
    await h.reload()
    await click(h, '.invite-resolve')
    await wait(h, '.invite-page', '已创建 XL')
    await wait(h, '.invite-code', '永续 6%')
    const code = await h.$eval('.invite-code .numeric', (e) => e.innerText)
    assert.match(code, /^XL[A-F0-9]{12}$/)
    await fit(h)
    await capture(h, '邀请-我的邀请码')
    await h.browserContext().overridePermissions(origin, ['clipboard-read', 'clipboard-write'])
    await click(h, '.invite-url')
    const target = entry + '&code=' + code
    await h.waitForFunction(async (x) => (await navigator.clipboard.readText()) === x, {}, target)
    stage = 'register by link'
    const n = await client(390)
    await n.goto(target)
    await n.waitForSelector('.invite-register input')
    assert.equal(await n.$eval('.invite-register input', (x) => x.value), code)
    await field(n, '.auth-panel .field input', q.newcomer.email)
    await field(n, '.auth-panel input[type=password]', q.newcomer.password)
    const proof = await codeFor(n, () => click(n, '.auth-panel .email-code'), q.mailbox)
    await wait(n, '.invite-rates', '4%')
    await wait(n, '.invite-rates', '6%')
    await fit(n)
    await field(n, '.auth-panel .code-field input', proof)
    const [response] = await Promise.all([
      reply(n, '/register'),
      click(n, '.auth-panel .primary', '绑定邀请')
    ])
    assert.equal(response.status(), 200)
    await wait(n, '.binding', code)
    await fit(n)
    await capture(n, '邀请-好友绑定')
    stage = 'retire'
    await focus(h)
    await click(h, '.invite-refresh')
    await wait(h, '.invite-code', '1 人注册')
    await click(h, '.retire')
    await wait(h, '.sheet', code)
    await post(h, 'invite_retire', '.invite-confirm')
    await click(h, '.invite-filter-retired')
    await wait(h, '.invite-code', code)
    assert.equal(await h.$('.invite-url'), null)
    await click(h, '.invite-results')
    await wait(h, '.invite-page', '暂无符合条件')
    stage = 'guest login'
    const p = await client(390)
    await customerLogin(p, origin, q.customer)
    stage = 'existing account cannot rebind'
    await p.goto(target)
    await wait(p, '.invite-page', '当前账户未作更改')
    await wait(p, '.binding', q.rec.code)
    await click(p, '.invite-filter-inviter')
    await wait(p, '.invite-page', '暂无符合条件')
    await click(p, '.invite-filter-friend')
    await wait(p, '.invite-row', '0.00002 ETH')
    await click(p, '.invite-more')
    await click(p, '.options .filter', '永续')
    await wait(p, '.invite-page', '暂无符合条件')
    await click(p, '.options .filter', '现货')
    await click(p, '.options .filter', 'ETH')
    await click(p, '.sheet .btn', '完成')
    await wait(p, '.invite-row', '0.00002 ETH')
    stage = 'guest proof'
    await p.goto(entry + '&order=' + q.rec.id)
    await wait(p, '.invite-row', '0.00002 ETH')
    await wait(p, '.detail', '0.0005 ETH')
    await fit(p)
    await capture(p, '邀请-好友返费')
    await click(p, '.invite-trade')
    await wait(p, '.trade-record .invite-link', '0.00002 ETH')
    await capture(p, '邀请-原成交')
    await click(p, '.trade-record .invite-link')
    await wait(p, '.detail', q.rec.id)
    await click(p, '.invite-wallet')
    await wait(p, '.list-row', '好友交易返费')
    const t = await p.waitForFunction(() =>
      [...document.querySelectorAll('.list-row')]
        .find((x) => x.innerText.includes('好友交易返费'))
        ?.querySelector('.journal-entry')
    )
    await t.asElement().click()
    await click(p, '.invite-journal')
    await wait(p, '.detail', q.rec.id)
    stage = 'credit to spot'
    await click(p, '.invite-transfer')
    await wait(p, '.source-pay', '好友返费 0.00002 ETH')
    await wait(p, '.source-pay', '#' + q.rec.movement)
    await click(p, '.fill-payment')
    await click(p, '.btn.primary', '预览划转')
    await wait(p, '.sheet', '0.00002 ETH')
    await fit(p)
    await capture(p, '邀请-划转')
    await post(p, 'transfer', '.sheet .primary')
    await wait(p, '.fund-support', '咨询刚完成的划转')
    await p.goto(entry + '&order=' + q.rec.id)
    await wait(p, '.detail', q.rec.id)
    stage = 'consult'
    await click(p, '.invite-help')
    await wait(p, '.support-receipt', '邀请返佣凭证')
    await wait(p, '.support-receipt', '0.00002 ETH')
    await field(p, '.support-note textarea,textarea.support-note', '请核对这笔 ETH 返费的比例和流水。')
    await fit(p)
    await capture(p, '邀请-咨询')
    await post(p, 'ticket', '.submit-support-case')
    stage = 'support receipt picker'
    await p.goto(origin + '/#/pages/support/index')
    await click(p, '.page-head .btn', '新建会话')
    await click(p, '.pick-support-record')
    await click(p, '.support-groups .tab', '账户')
    await click(p, '.support-types .chip', '邀请返佣')
    await wait(p, '.support-record-option', '0.00002 ETH')
    await fit(p)
    await p.waitForFunction(() => !document.body.innerText.includes('划转已完成'))
    await capture(p, '邀请-客服选单')
    await click(p, '.support-record-option', '0.00002 ETH')
    await click(p, '.resume-support')
    await wait(p, 'body', '请核对这笔')
    stage = 'agent login'
    const a = await client(1430)
    await deskLogin(a, origin, q.support, q.mailbox)
    assert.equal(await a.$('[data-section=invites]'), null)
    stage = 'scoped receipt'
    await click(a, '.thread', '邀请返佣咨询')
    await click(a, 'button', '接入会话')
    await click(a, '.support-case-card summary', '邀请返佣凭证')
    await wait(a, '.support-case-card', '0.00002 ETH')
    const text = await a.$eval('.support-case-card', (e) => e.innerText)
    for (const item of [q.hid, q.order, q.rec.code, '0.00003 ETH']) assert.ok(!text.includes(item))
    await field(a, '.composer textarea', '本笔按 4% 返还至资金账户，可在资金流水中复核。')
    await click(a, '.composer button', '发送')
    await wait(a, '.messages', '本笔按 4%')
    await capture(a, '邀请-客服')
    await focus(p)
    await wait(p, 'body', '本笔按 4%')
    await click(p, '.case-card-open')
    await wait(p, '.support-receipt', '0.00002 ETH')
    await click(p, '.support-receipt .text-btn', '查看我的凭证')
    await wait(p, '.detail', q.rec.id)
    stage = 'admin login'
    const d = await client(1460)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'admin audit'
    await click(d, '[data-section=invites]')
    await wait(d, '.invite-list', '0.00003')
    await field(d, '.invite-query [aria-label="账户 UID"]', q.uid)
    await field(d, '.invite-query [aria-label="结算编号"]', q.rec.id)
    await click(d, '.invite-query button', '查询')
    await wait(d, '.invite-list', '注册邀请码')
    await click(d, '.invite-detail')
    await wait(d, '.invite-facts', q.hid)
    await wait(d, '.invite-facts', q.order)
    await capture(d, '邀请-结算凭证')
    await click(d, '.invite-facts button', '关闭')
    await click(d, '.invite-query button', '重置')
    await d.select('.invite-query [aria-label="记录类型"]', 'links')
    await wait(d, '.invite-list', code)
    await click(d, '.invite-by-code')
    await wait(d, '.invite-list', '当前没有记录')
    await click(d, '.invite-query button', '重置')
    await wait(d, '.invite-list', '0.00003')
    await click(d, '.invite-audit')
    await wait(d, '.invite-check', '手续费对账差异 0 项')
    await capture(d, '邀请-后台')
    await click(d, '.invite-top button', '钱包对账')
    await wait(d, 'dialog', '1 笔邀请结算')
    await wait(d, 'dialog', '对账差异 0 项')
    await click(d, 'dialog button', '关闭')
    stage = 'policy recovery'
    await click(d, '.invite-switch')
    q.loseInvite = true
    await post(d, 'set_invite_program', 'dialog button.primary', 503)
    await click(d, '.invite-resolve')
    await wait(d, '.invite-top', '已暂停')
    await focus(p)
    await p.goto(entry)
    await wait(p, '.hero', '已暂停')
    await wait(p, '.invite-row', '0.00002 ETH')
    assert.equal(await p.$('.invite-new'), null)
    await focus(d)
    await click(d, '.invite-switch')
    await post(d, 'set_invite_program', 'dialog button.primary')
    await wait(d, '.invite-top', '进行中')
    assert.deepEqual(errors, [])
    for (const route of [
      '/invites',
      '/invites/resolve',
      '/register',
      '/command',
      '/fees/audit',
      '/staff/ledger/audit'
    ])
      assert.ok(signedRoutes.has(route), route)
    console.log('Signed H5 invitation, two roles, agent, admin and lost-reply reconciliation passed.')
  } catch (e) {
    console.error('Invitation failure at', stage, errors)
    if (!stage.includes('login') && !stage.includes('register')) await capture(active, 'invite-debug')
    throw e
  }
}
