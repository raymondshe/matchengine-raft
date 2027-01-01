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
            '.target-page,.plan-card,.target-row,.target-page .pair,.pnl-frame,.pnl-line,.row-between,.target-confirm,.sheet-content,.target-field,.duration,.support-receipt,.entry,.close-all-panel,.batch-body,.batch-line'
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

  const trade = origin + '/#/pages/main/main?tab='
  const entry = origin + '/#/pages/platform/index?screen='
  const close = async (p) => {
    await click(p, '.sheet-head [aria-label="关闭"]')
    await p.waitForSelector('.sheet-head', { hidden: true })
  }

  const top = (p) => p.evaluate(() => window.scrollTo(0, 0))
  try {
    const p = await client(390)
    await customerLogin(p, origin)

    const input = (name, v) => field(p, '.target-' + name + ' input,input.target-' + name, v)
    async function review() {
      const [req] = await Promise.all([
        reply(p, '/positions/pnl-targets/preview'),
        click(p, '.target-preview')
      ])
      assert.equal(req.status(), 200)
      await wait(p, '.target-confirm', '确认')
    }
    async function commit(kind, selector, status = 200) {
      const [res] = await Promise.all([commandReply(p, kind), click(p, selector)])
      assert.equal(res.status(), status)
      return res.json()
    }
    stage = 'futures shortcut'
    await p.goto(trade + 'futures')
    await wait(p, '.open-pnl-target', '盈亏全平')
    await click(p, '.open-pnl-target')
    await wait(p, '.target-page', '总浮动盈亏')
    stage = 'quote and last price'
    await click(p, '.source-contract')
    await wait(p, '.target-page', '本站最新成交价')
    await input('profit', '2.2')
    await input('loss', '1')
    await click(p, '.days-1')
    await click(p, '.target-more')
    await wait(p, '.pnl-frame', '成交价')
    await fit(p)
    await top(p)
    await capture(p, '盈亏全平-成交价')
    await review()
    await wait(p, '.target-confirm', '止盈 +2.2')
    await fit(p)
    await capture(p, '盈亏全平-试算')
    stage = 'interrupted reply'
    q.loseTarget = true
    await commit('pnl_target', '.confirm-target', 503)
    await wait(p, '.target-resolve', '核对原申请')
    await p.reload()
    await wait(p, '.target-resolve', '核对原申请')
    await capture(p, '盈亏全平-断线核对')
    const [resolution] = await Promise.all([
      reply(p, '/positions/pnl-targets/resolve'),
      click(p, '.target-resolve')
    ])
    assert.equal((await resolution.json()).status, 'posted')
    await wait(p, '.plan-card', '监控中')
    stage = 'cancel'
    await click(p, '.target-cancel')
    await wait(p, '.sheet-content', '确认取消')
    await capture(p, '盈亏全平-取消')
    await commit('pnl_target_cancel', '.confirm-cancel')
    await wait(p, '.plan-card', '已取消')
    await click(p, '.top-tabs uni-button', '当前计划')
    stage = 'create mark plan'
    await input('profit', '7')
    await input('loss', '2')
    await click(p, '.days-30')
    await fit(p)
    await top(p)
    await capture(p, '盈亏全平-设置')
    await review()
    const first = await commit('pnl_target', '.confirm-target')
    await wait(p, '.plan-card', '监控中')
    await top(p)
    await fit(p)
    await capture(p, '盈亏全平-监控')
    stage = 'manual protection'
    await p.goto(trade + 'futures')
    await wait(p, '.open-pnl-target', '已有计划')
    await click(p, '.section-head .chip', '市价全平')
    await wait(p, '.close-all-panel', '盈亏全平计划也将停止')
    await capture(p, '盈亏全平-手动提示')
    await close(p)
    await click(p, '.open-pnl-target')
    await wait(p, '.plan-card', '监控中')
    stage = 'edit'
    await click(p, '.target-edit')
    await input('profit', '3')
    await click(p, '.days-7')
    await review()
    await wait(p, '.target-confirm', '替换原计划')
    await capture(p, '盈亏全平-修改')
    const second = await commit('pnl_target', '.confirm-target')
    assert.notEqual(first.id, second.id)
    await wait(p, '.plan-card', '监控中')
    await wait(p, '.plan-card', '相差 3')
    stage = 'price trigger'
    require('node:fs').writeFileSync(q.advance, 'ready')
    await wait(p, '.plan-card', '止盈触发')
    await wait(p, '.batch-result', '执行结束')
    await wait(p, '.batch-result', '1 笔有未平余量')
    await wait(p, '.target-page', '触发时总盈亏')
    await top(p)
    await fit(p)
    await capture(p, '盈亏全平-触发')
    stage = 'batch'
    await click(p, '.target-batch')
    await wait(p, '.close-all-panel', '余量 0.35')
    await fit(p)
    await capture(p, '盈亏全平-回执')
    await click(p, '.batch-actions .chip', '未平余量')
    await wait(p, '.close-all-panel', '0.65')
    await wait(p, '.protect-remainder', '保护')
    await capture(p, '盈亏全平-余仓')
    await close(p)
    stage = 'history'
    await click(p, '.top-tabs uni-button', '历史记录')
    await wait(p, '.records', '已修改')
    await wait(p, '.records', '已取消')
    await fit(p)
    await top(p)
    await capture(p, '盈亏全平-历史')
    await click(p, '.target-row', '止盈触发')
    await wait(p, '.plan-card', '止盈触发')
    stage = 'customer receipt'
    await click(p, '.target-help')
    await wait(p, '.support-receipt', '盈亏全平凭证')
    await wait(p, '.support-receipt', '4 USDT')
    await field(p, '.support-note textarea,textarea.support-note', '触发了止盈，为什么还有 SOL 余仓？')
    await fit(p)
    await capture(p, '盈亏全平-咨询')
    await commit('ticket', '.submit-support-case')
    stage = 'agent login'
    const a = await client(1430)
    await deskLogin(a, origin, q.support, q.mailbox)
    stage = 'agent'
    await click(a, '.thread', '合约盈亏全平咨询')
    await click(a, 'button', '接入会话')
    await click(a, '.support-case-card summary', '盈亏全平凭证')
    await wait(a, '.support-case-card', '1 笔有余仓')
    assert.ok(!(await a.$eval('.support-case-card', (e) => e.innerText)).includes('0.35'))
    await field(
      a,
      '.composer textarea',
      '这次执行后还有一笔余仓。请从计划详情点“查看成交与余仓”，核对成交价和剩余数量。'
    )
    await click(a, '.composer button', '发送')
    await wait(a, '.messages', '这次执行后')
    await capture(a, '盈亏全平-客服')
    await p.bringToFront()
    active = p
    await wait(p, 'body', '这次执行后')
    await capture(p, '盈亏全平-答复')
    stage = 'customer follows receipt'
    await click(p, '.case-card-open')
    await wait(p, '.support-receipt', '1 笔有余仓')
    await capture(p, '盈亏全平-凭证')
    await click(p, '.support-receipt .text-btn', '查看计划')
    await wait(p, '.plan-card', '止盈触发')
    stage = 'admin login'
    const d = await client(1460)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'admin'
    await click(d, '[data-section=trading]')
    await click(d, 'button', '盈亏全平')
    await wait(d, '.target-records', '已修改')
    await field(d, '[aria-label="盈亏全平顾客 UID"]', q.uid)
    await click(d, '.target-query button', '查询')
    await wait(d, '.target-records', '止盈触发')
    await capture(d, '盈亏全平-管理端')
    await d.select('.target-query select', 'true')
    await click(d, '.target-query button', '查询')
    await wait(d, '.target-records', '当前没有记录')
    await d.select('.target-query select', 'false')
    await field(d, '.target-query [aria-label="计划编号"]', second.id)
    await click(d, '.target-query button', '查询')
    await wait(d, '.target-records', '止盈触发')
    assert.equal(await d.$$eval('.target-records tbody tr', (x) => x.length), 1)
    await click(d, '.target-records button', '计划明细')
    await wait(d, '.target-info', '触发时总盈亏 · 4 USDT')
    await capture(d, '盈亏全平-触发明细')
    await click(d, '.target-info button', '上一版条件')
    await wait(d, '.target-info', '已修改')
    await click(d, '.target-info button', '下一版条件')
    await click(d, '.target-info button', '查看平仓批次')
    await wait(d, '.close-batch-detail', '0.35')
    await capture(d, '盈亏全平-后台批次')
    await click(d, '.close-batch-detail button', '关闭')
    await click(d, '.target-info button', '关闭')
    await click(d, 'button', '核对总账')
    await wait(d, 'dialog', '3 份盈亏全平计划 · 1 次条件触发')
    await wait(d, 'dialog', '对账差异 0 项')
    await capture(d, '盈亏全平-总账')
    assert.deepEqual(errors, [])
    for (const route of [
      '/positions/pnl-targets',
      '/positions/pnl-targets/preview',
      '/positions/pnl-targets/resolve',
      '/command',
      '/staff/ledger/audit'
    ])
      assert.ok(signedRoutes.has(route), route)
    console.log(
      'Signed H5, recovery, edit, trigger, partial fills, receipt, customer, agent, admin and reconciliation passed.'
    )
  } catch (e) {
    console.error('Targets failure at', stage, errors)
    if (!stage.includes('login')) await capture(active, 'target-debug')
    throw e
  }
}
