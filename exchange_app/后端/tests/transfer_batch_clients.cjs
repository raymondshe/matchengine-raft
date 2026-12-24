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
            '.batch-page,.batch-row,.route,.batch-sheet,.quantity,.batch-line,.batch-balance,.sheet-content'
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
    await customerLogin(p, origin)
    stage = 'funding'
    await click(p, '.tabs .tab', '账户划转')
    await click(p, '.batch-open')
    await click(p, '.batch-all')
    await p.waitForFunction(() => document.querySelectorAll('.batch-row').length === 5)
    await fit(p)
    await capture(p, '批量划转-全部币种')
    for (let n = 5; n > 2; n--) {
      const rows = await p.$$('.batch-row .row-between .text-btn')
      await rows[n - 1].click()
      await p.waitForFunction((n) => document.querySelectorAll('.batch-row').length === n - 1, {}, n)
    }
    stage = 'amounts'
    await field(p, '.batch-row .quantity input', '25')
    await field(p, '.batch-row + .batch-row .quantity input', '0.04')
    await fit(p)
    await capture(p, '批量划转-编辑')
    stage = 'preview'
    await click(p, '.batch-preview')
    await wait(p, '.batch-sheet', '预计可用余额')
    await wait(p, '.batch-sheet', '975')
    await wait(p, '.batch-sheet', '0.46')
    await fit(p)
    await capture(p, '批量划转-预览')
    stage = 'dropped response'
    q.dropBatch = true
    const [lost] = await Promise.all([commandReply(p, 'transfer_batch'), click(p, '.batch-confirm')])
    assert.equal(lost.status(), 503)
    await wait(p, '.warning-text', '核对原申请')
    await p.reload({ waitUntil: 'domcontentloaded' })
    await wait(p, '.batch-pending', '核对原申请')
    await capture(p, '批量划转-待核对')
    stage = 'recover'
    const [response] = await Promise.all([
      p.waitForResponse((r) => r.url().endsWith('/wallets/transfers/resolve') && r.status() === 200),
      click(p, '.batch-resolve')
    ])
    const result = await response.json()
    assert.equal(result.status, 'posted')
    const r = result.item
    assert.equal(r.postings.length, 2)
    await wait(p, '.batch-done', '2 笔已入账')
    await fit(p)
    await capture(p, '批量划转-回执')
    stage = 'journal'
    await click(p, '.batch-credit')
    await click(p, '.journal-entry')
    await wait(p, '.journal-detail', '账户划入')
    await capture(p, '批量划转-流水')
    await click(p, '.batch-journal')
    await wait(p, '.batch-done', '2 笔已入账')
    await wait(p, '.batch-debit', r.postings[0].debit)
    stage = 'history'
    await click(p, '.batch-sheet .secondary', '完成')
    await click(p, '.batch-page .coin-filter .chip', 'ETH')
    await wait(p, '.batch-record', 'ETH')
    await click(p, '.batch-record')
    await wait(p, '.batch-done', '已入账')
    stage = 'support'
    await click(p, '.batch-support')
    await wait(p, '.support-receipt', '划转回执')
    await field(p, '.support-note textarea', '请核对本次 25 USDT 的划转流水。')
    await click(p, '.submit-support-case')
    await wait(p, '.bubble', '划转流水')
    stage = 'agent login'
    const a = await client(1270)
    await deskLogin(a, origin, q.support, q.mailbox)
    stage = 'support privacy'
    await click(a, '.conversation button', '接入会话')
    await click(a, '.support-case-card summary', '划转回执')
    await wait(a, '.support-case-card', '25')
    const text = await a.$eval('.support-case-card', (n) => n.innerText)
    assert.ok(!text.includes(r.id) && !text.includes('0.04 ETH') && !text.includes('975 USDT'))
    await capture(a, '批量划转-客服核对')
    stage = 'admin login'
    const d = await client(1440)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'admin'
    await click(d, '[data-section=trading]')
    await click(d, 'button', '批量划转')
    await field(d, '.transfer-query [aria-label="批次或单笔编号"]', r.postings[1].reference)
    await click(d, '.transfer-query button', '查询')
    await click(d, '.transfer-detail')
    await wait(d, '.transfer-review', r.id)
    await wait(d, '.transfer-review', '0.04 ETH')
    await capture(d, '批量划转-管理核对')
    await click(d, '.transfer-review button', '关闭')
    await click(d, 'button', '核对资金总账')
    await wait(d, '.ledger-audit', '1 批账户划转 · 2 笔划转明细')
    await wait(d, '.ledger-audit', '对账差异 0 项')
    assert.ok(
      signedRoutes.has('/wallets/transfers/preview') && signedRoutes.has('/wallets/transfers/resolve')
    )
    assert.deepEqual(errors, [])
    console.log(
      'Signed customer, 320-430px, dropped receipt, reload, exact transfer and journal, redacted support and admin verified.'
    )
  } catch (e) {
    console.error('Batch failed at', stage, errors)
    if (!stage.includes('login')) {
      await capture(active, 'batch-debug')
      console.error(await active.evaluate(() => document.body.innerText.slice(-620)))
    }
    throw e
  }
}
