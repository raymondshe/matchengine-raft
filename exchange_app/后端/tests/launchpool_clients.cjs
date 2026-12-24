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
  codeFor,
  capture,
  signedRoutes
}) {
  const errors = []
  let stage = 'login',
    active
  async function size(p, width) {
    await p.setViewport({
      width,
      height: width < 600 ? 856 : 960,
      isMobile: width < 600,
      hasTouch: width < 600
    })
  }
  async function client(width) {
    const ctx = await browser.createBrowserContext(),
      p = await ctx.newPage()
    p.on('pageerror', (e) => errors.push(e.message.slice(0, 120)))
    p.setDefaultTimeout(14300)
    await size(p, width)
    active = p
    return p
  }
  const wait = (p, s, t) =>
    p.waitForFunction((s, t) => document.querySelector(s)?.innerText.includes(t), {}, s, t)
  async function fit(p) {
    for (const width of [320, 360, 430, 390]) {
      await size(p, width)
      await p.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))))
      const overflow = await p.evaluate(() =>
        [
          document.documentElement,
          ...document.querySelectorAll(
            '.launch-page,.launch-row,.launch-edit,.pool-item,.launch-receipt,.launch-page .line,.launch-page .coins,.launch-page .split,.sheet-content,.support-types,.support-groups,.support-search,.support-receipt,.xlan-page'
          )
        ]
          .filter((e) => e.scrollWidth > e.clientWidth + 2)
          .map((e) => e.className)
      )
      assert.deepEqual(overflow, [], stage + ' ' + width + ' ' + JSON.stringify(overflow))
    }
  }
  try {
    const d = await client(1450)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'login factor'
    const code = process.env.EXCHANGE_POOL_NO_FACTOR
      ? null
      : await require('./authenticator_staff_flow.cjs').enroll(d, q.admin, q.mailbox, {
          field,
          click,
          codeFor
        })
    stage = 'publish preview'
    await click(d, '[data-section="launchpool"]')
    await wait(d, '.drop-balances', '100')
    await click(d, '.launch-create')
    for (const [key, value] of Object.entries({ budget: '10', cap: '0.0025', minutes: '1' }))
      await field(d, '.drop-dialog input[name=' + key + ']', value)
    const [preview] = await Promise.all([reply(d, '/launchpool/preview'), click(d, '.launch-preview')])
    assert.equal(preview.status(), 200)
    const { terms, authenticatorRequired } = await preview.json()
    assert.equal(authenticatorRequired, !!code)
    await wait(d, '.drop-dialog', '确认发布奖励池')
    await capture(d, '奖励池-确认拨款')
    if (code) {
      await click(d, '.drop-submit')
      await wait(d, '.drop-dialog', '请输入六位验证器动态码')
      await field(d, '.drop-dialog input[name=authenticatorCode]', code())
    }
    stage = 'publish'
    q.dropNextPool = !q.direct
    const [sent] = await Promise.all([commandReply(d, 'launch_publish'), click(d, '.drop-submit')])
    assert.equal(sent.status(), q.direct ? 200 : 503)
    if (!q.direct) {
      await wait(d, '.drop-feedback', '核对原申请')
      assert.equal(
        await d.evaluate(() => {
          const key = Object.keys(sessionStorage).find((k) => k.startsWith('exchange.staff.launch.'))
          return !!key && !/verification|authenticatorCode/.test(sessionStorage.getItem(key))
        }),
        true
      )
      await d.reload({ waitUntil: 'domcontentloaded' })
      await click(d, '[data-section=launchpool]')
      await click(d, '.drop-resolve')
    }
    await wait(d, '.drop-feedback', '已确认')
    await wait(d, '.launch-records', '进行中')
    await capture(d, '奖励池-管理列表')
    if (q.direct && !code) {
      stage = 'policy'
      for (const [kind, label, state] of [
        ['pause', '暂停投入', '暂停投入'],
        ['resume', '恢复投入', '进行中']
      ]) {
        await click(d, '.launch-detail')
        await click(d, '.launch-policy', label)
        await wait(d, '.drop-dialog', '确认' + label)
        const [ack] = await Promise.all([commandReply(d, 'launch_' + kind), click(d, '.drop-submit')])
        assert.equal(ack.status(), 200)
        await wait(d, '.drop-feedback', label + '已确认')
        await wait(d, '.launch-records', state)
      }
    }
    stage = 'customer login'
    const p = await client(390)
    const entry = origin + '/#/pages/platform/index?screen='
    await customerLogin(p, origin)
    stage = 'stake input'
    await p.goto(entry + 'xlan')
    await click(p, '.xlan-launch')
    await wait(p, '.pool-item', '进行中')
    await fit(p)
    await capture(p, '奖励池-参与')
    await click(p, '.launch-stake')
    await field(p, '.field-qty input', '0.003')
    await wait(p, '.launch-edit', '请核对数量')
    await click(p, '.field-qty .text-btn')
    await click(p, '.launch-preview')
    await wait(p, '.launch-edit', '操作后投入')
    await fit(p)
    await capture(p, '奖励池-投入确认')
    stage = 'stake'
    q.dropNextPool = !q.direct
    const [stake] = await Promise.all([commandReply(p, 'launch_stake'), click(p, '.launch-confirm')])
    assert.equal(stake.status(), q.direct ? 200 : 503)
    if (!q.direct) {
      await wait(p, '.launch-pending', '核对原申请')
      await p.reload()
      await wait(p, '.launch-pending', '核对原申请')
      await capture(p, '奖励池-断线恢复')
      await click(p, '.launch-resolve')
    }
    await wait(p, '.launch-receipt', '0.0025')
    await fit(p)
    await click(p, '.sheet .icon-btn')
    await wait(p, '.launch-balance', '冻结明细')
    await capture(p, '奖励池-持有')
    stage = 'reserves'
    await click(p, '.launch-held')
    await wait(p, '.sheet', 'XLAN 奖励池')
    await capture(p, '奖励池-资金冻结')
    await click(p, '.reserve-origin')
    await wait(p, '.launch-row', '投入')
    await click(p, '.launch-row')
    await wait(p, '.launch-receipt', terms.pool)
    await click(p, '.launch-receipt .text-btn', '查看本期活动')
    stage = 'redeem'
    await click(p, '.launch-redeem')
    await field(p, '.field-qty input', '0.001')
    await click(p, '.launch-preview')
    await wait(p, '.launch-edit', '0.0015')
    await capture(p, '奖励池-部分赎回')
    const [redeem] = await Promise.all([commandReply(p, 'launch_redeem'), click(p, '.launch-confirm')])
    assert.equal(redeem.status(), 200)
    await wait(p, '.launch-receipt', '0.0015')
    await click(p, '.sheet .icon-btn')
    await wait(p, '.launch-balance', '0.0015')
    stage = 'return to XLAN balance'
    await p.goto(entry + 'xlan')
    await wait(p, '.xlan-page', '奖励池冻结 0.0015')
    await p.waitForFunction(() => document.querySelector('.xlan-balance')?.innerText === '0.001')
    await fit(p)
    await capture(p, '奖励池-平台币权益')
    stage = 'settlement'
    await p.goto(entry + 'launch')
    await p.waitForFunction(() => document.querySelector('.pool-item')?.innerText.includes('已结算'), {
      timeout: 86000
    })
    await wait(p, '.launch-balance', '0.0025')
    await wait(p, '.pool-item', '现货已到账')
    await fit(p)
    await capture(p, '奖励池-结算')
    await click(p, '.launch-trace')
    await wait(p, '.launch-row', '到期结算')
    await capture(p, '奖励池-个人记录')
    await click(p, '.launch-row', '到期结算')
    await wait(p, '.launch-receipt', '10 USDT')
    await fit(p)
    await capture(p, '奖励池-发奖回执')
    stage = 'spot ledger'
    await click(p, '.launch-reward')
    await wait(p, '.list-row', '奖励池发奖')
    await click(p, '.journal-entry')
    await wait(p, '.journal-detail', '奖励池发奖')
    await capture(p, '奖励池-现货到账')
    await click(p, '.launch-journal')
    await wait(p, '.launch-row', '到期结算')
    await click(p, '.launch-row')
    stage = 'support'
    await click(p, '.launch-support')
    await wait(p, '.support-receipt', 'XLAN 奖励池凭证')
    await field(p, '.support-note textarea,textarea.support-note', '请核对奖励池解锁和发奖数量')
    await fit(p)
    await capture(p, '奖励池-咨询')
    const [ticket] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
    assert.equal(ticket.status(), 200)
    stage = 'agent login'
    const agent = await client(1380)
    await deskLogin(agent, origin, q.support, q.mailbox)
    stage = 'support reply'
    await click(agent, '.thread', 'XLAN 奖励池咨询')
    await click(agent, 'button', '接入会话')
    await click(agent, '.support-case-card summary', '奖励池凭证')
    await wait(agent, '.support-case-card', '10 USDT')
    await wait(agent, '.support-case-card', '0.0015 XLAN')
    assert.equal(
      await agent.$eval('.support-case-card', (e) => /投入总额|个人权重|可用余额|0\.0025/.test(e.innerText)),
      false
    )
    await field(agent, '.composer textarea', '本次到期解锁 0.0015 XLAN，奖励 10 USDT 已计入现货账户。')
    await click(agent, '.composer button', '发送')
    await wait(agent, '.messages', '已计入现货账户')
    await capture(agent, '奖励池-客服')
    await p.bringToFront()
    await wait(p, 'body', '已计入现货账户')
    active = d
    await d.bringToFront()
    stage = 'admin audit'
    await click(d, '.launch-records button', '刷新')
    await wait(d, '.launch-records[aria-busy=false]', '已结算')
    await click(d, '.launch-detail')
    await wait(d, '.drop-dialog', terms.pool)
    await capture(d, '奖励池-活动核对')
    await click(d, '.drop-dialog button', '奖励专户')
    const movementDialog = 'dialog[open]:not(.drop-dialog)'
    await wait(d, movementDialog, '奖励池备付')
    await wait(d, movementDialog, '奖励池发奖')
    const ledgerFit = async (selector) => {
      for (const width of [1440, 900, 390, 1450]) {
        await d.setViewport({ width, height: 960 })
        const layout = await d.$eval(selector, (dlg) => {
          const wrap = dlg.querySelector('.table-wrap')
          return {
            contained: dlg.scrollWidth <= dlg.clientWidth + 1,
            columns: [...dlg.querySelectorAll('td:not(:last-child)')].every(
              (c) => getComputedStyle(c).whiteSpace === 'nowrap'
            ),
            tableFits: wrap.scrollWidth <= wrap.clientWidth + 1
          }
        })
        assert.ok(
          layout.contained && layout.columns && (width < 1400 || layout.tableFits),
          selector + width + JSON.stringify(layout)
        )
      }
    }
    await ledgerFit('.ledger-history')
    await capture(d, '奖励池-专户流水')
    await click(d, movementDialog + ' button', '关闭')
    await click(d, '.launch-trace')
    await field(d, '.drop-filters [aria-label="顾客 UID"]', q.uid)
    await click(d, '.drop-filters button', '查询')
    await d.waitForFunction(() => document.querySelectorAll('.launch-records tbody tr').length === 3)
    await capture(d, '奖励池-管理记录')
    await click(d, '.launch-detail')
    await wait(d, '.drop-dialog', '到期结算')
    await capture(d, '奖励池-管理回执')
    await click(d, '.drop-dialog button', '关闭')
    await click(d, 'button', '核对总账')
    await wait(d, 'dialog', (q.direct && !code ? 7 : 5) + ' 条奖励池记录')
    await wait(d, 'dialog', '对账差异 0 项')
    await ledgerFit('.ledger-audit')
    await click(d, '.ledger-summary button', '显示零记录项')
    await wait(d, '.ledger-summary', '0 份盈亏全平计划 · 0 次条件触发')
    await click(d, '.ledger-summary button', '收起零记录项')
    await capture(d, '奖励池-总账')
    assert.deepEqual(errors, [])
    for (const uri of [
      '/launchpool',
      '/launchpool/events',
      '/launchpool/preview',
      ...(!q.direct ? ['/launchpool/resolve'] : [])
    ])
      assert.ok(signedRoutes.has(uri), uri)
    console.log(
      'Signed administrator, principal, early redemption, recovery, maturity, spot wallet, support and audit passed'
    )
  } catch (e) {
    console.error('Launchpool failure at', stage, errors)
    if (!stage.includes('login') && !stage.includes('factor')) {
      await capture(active, 'launch-debug')
      console.error(await active.evaluate(() => document.body.innerText.slice(-760)))
    }
    throw e
  }
}
