const assert = require('node:assert/strict')
const fs = require('node:fs')
module.exports = async ({
  q,
  p,
  desk,
  client,
  origin,
  field,
  click,
  wait,
  commit,
  commandReply,
  reply,
  layout,
  capture,
  deskLogin,
  signedRoutes,
  errors
}) => {
  let stage = 'authorization',
    active = p
  const shot = async (page, label) => capture(page, '奖励复投-' + label)
  try {
    await click(p, '.roll-auto')
    await field(p, '.roll-amount input', '0.001')
    await click(p, '.roll-review')
    await wait(p, '.roll-body', '确认开启')
    await layout(p)
    await shot(p, '授权')
    q.dropEarnReply = true
    const [lost] = await Promise.all([commandReply(p, 'earn_auto'), click(p, '.roll-confirm')])
    assert.equal(lost.status(), 503)
    await p.waitForSelector('.earn-check')
    await p.reload()
    const [answer] = await Promise.all([reply(p, '/earn/requests/resolve'), click(p, '.earn-check')])
    const original = await answer.json()
    assert.equal(original.item.limit, '0.001')
    assert.equal(original.status, 'posted')
    await wait(p, '.roll-panel', '已开启')
    await wait(p, '.roll-panel', '0.001')
    await layout(p)
    await shot(p, '持仓')
    stage = 'manual'
    await click(p, '.roll-once')
    await field(p, '.roll-amount input', '0.00000001')
    await click(p, '.roll-review')
    await wait(p, '.roll-body', '525.12345679')
    await layout(p)
    await shot(p, '单次确认')
    const single = await commit(p, 'earn_reinvest', '.roll-confirm')
    assert.equal(single.roll.amount, '0.00000001')
    assert.equal(single.roll.reason, 'manual')
    await wait(p, '.roll-proof', '留在现货')
    await layout(p)
    await shot(p, '单次回执')
    stage = 'scheduled'
    fs.writeFileSync(q.flags + '/roll-time', '')
    for (let n = 0; n < 180 && !fs.existsSync(q.flags + '/roll-ready'); n++)
      await new Promise((ok) => setTimeout(ok, 100))
    assert.ok(fs.existsSync(q.flags + '/roll-ready'))
    await click(p, '.earn-tab-mine')
    await wait(p, '.roll-panel', '额度已用完')
    await wait(p, '.earn-offer', '525.12445679')
    await click(p, '.roll-auto')
    await field(p, '.roll-amount input', '0.01')
    await click(p, '.roll-review')
    await commit(p, 'earn_auto', '.roll-confirm')
    await wait(p, '.roll-panel', '已开启')
    await click(p, '.roll-auto')
    await wait(p, '.roll-body', '确认关闭')
    await commit(p, 'earn_auto', '.roll-confirm')
    await wait(p, '.roll-panel', '未开启')
    await click(p, '.roll-history')
    await wait(p, '.authorizations', '0.001 / 0.001')
    await wait(p, '.authorizations', '关闭自动复投')
    await layout(p)
    await shot(p, '历史')
    await click(p, '.sheet-head .icon-btn')
    await click(p, '.earn-tab-history')
    await click(p, '.earn-entry', '自动发奖')
    await wait(p, '.roll-proof', '授权额度用完')
    await layout(p)
    await shot(p, '自动结算')
    stage = 'journal'
    await click(p, '.roll-flow')
    await p.waitForFunction(()=>[...document.querySelectorAll('.journal-filter')].some(e=>e.getBoundingClientRect().width&&e.textContent.replace(/\s/g,'').includes('活期流水#')))
    await click(p, '.journal-entry')
    assert.equal(await p.$$eval('.journal-entry',rows=>rows.filter(e=>e.offsetWidth>0).length),1)
    await wait(p, '.journal-detail', '活期奖励复投')
    await layout(p)
    await shot(p, '流水')
    await click(p, '.earn-journal')
    await wait(p, '.roll-proof', '0.001 USDT')
    for (const [selector, title] of [
      ['.roll-debit', '活期奖励复投'],
      ['.roll-reward', '活期奖励到账']
    ]) {
      await click(p, selector)
      await p.waitForFunction(()=>[...document.querySelectorAll('.journal-filter')].some(e=>e.getBoundingClientRect().width&&e.textContent.replace(/\s/g,'').includes('活期流水#')))
      await click(p, '.journal-entry')
      await p.waitForFunction(t=>[...document.querySelectorAll('.journal-detail')].some(e=>e.offsetWidth&&e.textContent.includes(t)),{},title)
      await click(p, '.earn-journal')
      await wait(p, '.roll-proof', '0.001 USDT')
    }
    stage = 'support'
    await click(p, '.earn-contact')
    await wait(p, '.support-receipt', '复投 0.001 USDT')
    await field(p, '.support-note textarea,textarea.support-note', '请核对本次自动复投和留在现货的奖励。')
    await commit(p, 'ticket', '.submit-support-case')
    const agent = await client(1390)
    active = agent
    await deskLogin(agent, origin, q.support, q.mailbox)
    await click(agent, '.thread', '活期赚币')
    await click(agent, 'button', '接入会话')
    await click(agent, '.support-case-card summary', '活期赚币')
    await wait(agent, '.support-case-card', '留在现货')
    await wait(agent, '.support-case-card', '0.001 USDT')
    assert.equal(await agent.$eval('.support-case-card', (e) => e.innerText.includes('525.12445679')), false)
    await field(agent, '.composer textarea', '已核对，本次复投 0.001 USDT，其余奖励留在现货。')
    await click(agent, '.composer button', '发送')
    await wait(agent, '.messages', '本次复投 0.001')
    await shot(agent, '客服')
    await p.bringToFront()
    await wait(p, 'body', '其余奖励留在现货')
    stage = 'desk'
    active = desk
    await click(desk, '.earn-auto-history')
    await wait(desk, '.earn-authorizations', '0.001')
    await click(desk, '.earn-authorizations summary')
    await shot(desk, '后台授权')
    await click(desk, '.earn-authorizations button', '关闭')
    await click(desk, '.earn-filter [type=submit]')
    await wait(desk, '.earn-records', '自动复投结算')
    await click(desk, '.earn-detail')
    await wait(desk, '.earn-dialog', '525.12445679')
    await wait(desk, '.earn-dialog', '0.001 USDT')
    await shot(desk, '后台凭证')
    for (const route of ['/earn', '/earn/auto', '/earn/history', '/earn/requests/resolve', '/command'])
      assert.ok(signedRoutes.has(route), route)
    assert.deepEqual(errors, [])
    console.log(
      'Authorization recovery, bounded purchase, periodic settlement, stop, support and administration verified.'
    )
  } catch (e) {
    console.error('reinvestment stage', stage, errors, await active.evaluate(()=>document.body.innerText.slice(-420)))
    await capture(active, 'roll-debug').catch(() => {})
    throw e
  }
}
