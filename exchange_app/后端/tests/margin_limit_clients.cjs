const assert = require('node:assert/strict')
module.exports = async ({
  q,
  p,
  origin,
  client,
  wait,
  fit,
  click,
  field,
  commandReply,
  capture,
  deskLogin,
  reply,
  signedRoutes,
  errors,
  at
}) => {
  const shot = async (page, title) => {
    if (page === p)
      await p.waitForFunction(
        () =>
          ![...document.querySelectorAll('uni-toast,.uni-toast,.toast-msg')].some(
            (el) => el.getBoundingClientRect().height > 0
          )
      )
    await capture(page, '逐仓杠杆上限-' + title)
  }
  at('initial leverage')
  await wait(p, '.limit-launch .opener', '3×')
  await shot(p, '入口')
  await click(p, '.limit-launch .opener')
  await wait(p, '.limit-body', '实际杠杆')
  await click(p, '.step-2')
  await wait(p, '.limit-grid', '选定 2×')
  await fit(p)
  await shot(p, '选择')
  await click(p, '.limit-review')
  await wait(p, '.limit-body', '3× → 2×')
  await fit(p)
  await shot(p, '确认')
  at('lost limit receipt')
  q.dropNextRepay = true
  const [lost] = await Promise.all([commandReply(p, 'margin_limit'), click(p, '.limit-save')])
  assert.equal(lost.status(), 503)
  await wait(p, '.limit-launch .opener', '2×')
  await wait(p, 'body', '已从调整记录核实')
  await p.waitForFunction(() => !document.querySelector('.limit-save'))
  await p.reload()
  await wait(p, '.limit-launch .opener', '2×')
  at('borrow and estimate')
  await click(p, '.credit-actions uni-button', '借款')
  await field(p, '.loan-quantity input', '60')
  await wait(p, '.loan-effect', '超过当前可借额度')
  await field(p, '.loan-quantity input', '20')
  await wait(p, '.loan-effect', '新增 24 小时利息')
  await fit(p)
  await shot(p, '借款')
  const [borrow] = await Promise.all([commandReply(p, 'borrow'), click(p, '.sheet .primary', '确认借款')])
  assert.equal(borrow.status(), 200)
  await wait(p, '.credit-grid', '170')
  at('automatic order draw')
  await click(p, '.margin-effects .chip', '自动借款')
  await field(p, '.primary-order-price input', '1950')
  await field(p, '.primary-order-quantity input', '0.04')
  await click(p, '.btn.buy', '买入 ETH')
  await wait(p, '.margin-review', '8 USDT')
  await wait(p, '.review-leverage', '1.8900× / 2×')
  await fit(p)
  await p.$eval('.review-leverage', (el) => el.scrollIntoView({ block: 'center' }))
  await shot(p, '自动借款')
  const [trade] = await Promise.all([commandReply(p, 'order'), click(p, '.sheet uni-button', '确认提交')])
  assert.equal(trade.status(), 200)
  await wait(p, '.credit-grid', '178')
  await p.reload()
  await wait(p, '.limit-launch .opener', '2×')
  await click(p, '.limit-launch .opener')
  await click(p, '.step-1')
  await wait(p, '.limit-body', '超过所选上限')
  await wait(p, '.notice', '划入 156')
  assert.doesNotMatch(await p.$eval('.notice', (el) => el.innerText), /用逐仓余额偿还/)
  await fit(p)
  await shot(p, '调低')
  await click(p, '.limit-review')
  const [save] = await Promise.all([commandReply(p, 'margin_limit'), click(p, '.limit-save')])
  const data = await save.json()
  assert.equal(save.status(), 200)
  assert.equal(data.marginLimit.factor, '1.5')
  await wait(p, '.limit-launch .opener', '1.5×')
  await wait(p, '.above-limit', '暂停新增借款')
  await fit(p)
  await shot(p, '超限')
  await p.waitForFunction(() => !document.querySelector('.limit-save'))
  await click(p, '.credit-actions uni-button', '借款')
  await wait(p, '.sheet', '0 USDT')
  await field(p, '.loan-quantity input', '1')
  await wait(p, '.loan-effect', '超过当前可借额度')
  assert.ok(
    await p.$eval(
      '.sheet .primary',
      (e) => e.hasAttribute('disabled') || e.getAttribute('aria-disabled') === 'true'
    )
  )
  await click(p, '.sheet [aria-label="关闭"]')
  at('history')
  await click(p, '.limit-launch .opener')
  await click(p, '.limit-log')
  await wait(p, '.limit-record', '2× → 1.5×')
  assert.equal((await p.$$('.limit-record')).length, 2)
  await fit(p)
  await shot(p, '记录')
  await click(p, '.limit-help')
  at('support form')
  await wait(p, '.support-receipt', '逐仓杠杆设置')
  await wait(p, '.support-receipt', '2× → 1.5×')
  await field(p, '.support-note textarea,textarea.support-note', '调低上限后是否会自动卖出？')
  await fit(p)
  await shot(p, '咨询')
  const [ticket] = await Promise.all([commandReply(p, 'ticket'), click(p, '.submit-support-case')])
  assert.equal(ticket.status(), 200)
  at('agent login')
  const a = await client(1400)
  await deskLogin(a, origin, q.support, q.mailbox)
  at('agent card', a)
  await click(a, '.thread', '逐仓杠杆设置咨询')
  await click(a, 'button', '接入会话')
  await click(a, '.support-case-card summary', '逐仓杠杆设置')
  await wait(a, '.support-case-card', data.marginLimit.id)
  await wait(a, '.support-case-card', '2× → 1.5×')
  assert.doesNotMatch(
    await a.$eval('.support-case-card', (el) => el.innerText),
    /可用余额|累计计息|账户顺序|受限借款|1.5 ETH/
  )
  await field(a, '.composer textarea', '调低上限不会自动卖币。借款仍会计息，超限期间可还款或转入保证金。')
  await click(a, '.composer button', '发送')
  await wait(a, '.messages', '调低上限不会')
  await shot(a, '客服')
  await p.bringToFront()
  await wait(p, 'body', '调低上限不会')
  at('admin login')
  const d = await client(1460)
  await deskLogin(d, origin, q.admin, q.mailbox)
  at('admin ledger', d)
  await click(d, '[data-section=trading]')
  await click(d, 'button', '逐仓负债')
  await click(d, '.lookup-margin-limit')
  await field(d, '.margin-limit-sheet input', q.uid)
  await click(d, '.margin-limit-sheet button', '查询')
  await wait(d, '.margin-limit-results', '当前上限 1.5×')
  await wait(d, '.margin-limit-results', data.marginLimit.id)
  assert.equal((await d.$$('.margin-limit-results tbody tr')).length, 2)
  assert.ok(await d.$eval('.margin-limit-results .table-wrap', (el) => el.scrollWidth <= el.clientWidth + 1))
  await shot(d, '管理')
  await click(d, '.margin-limit-sheet button', '关闭')
  await click(d, 'button', '借还流水')
  await click(d, '.inspect-margin-limit')
  await wait(d, '.margin-limit-results', data.marginLimit.id)
  await click(d, '.margin-limit-sheet button', '关闭')
  await click(d, 'button', '核对逐仓借贷')
  await wait(d, 'dialog', '对账差异 0 项')
  await wait(d, 'dialog', '逐仓杠杆调整 2 次')
  await shot(d, '对账')
  for (const path of ['/margin/limits', '/margin/risk', '/command', '/margin/reconciliation'])
    assert.ok(signedRoutes.has(path), path)
  assert.deepEqual(errors, [])
  console.log(
    'Both limits, interrupted acknowledgement, actual borrowing, disabled over-limit loan, agent reply and administrator reconciliation passed.'
  )
}
