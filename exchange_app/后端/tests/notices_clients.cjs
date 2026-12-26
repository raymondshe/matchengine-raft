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
  const page = await (await browser.createBrowserContext()).newPage()
  const errors = []
  page.on('pageerror', (e) => errors.push(e.message.slice(0, 100)))
  let stage = 'login'
  const resize = (width) => page.setViewport({ width, height: 844, isMobile: true, hasTouch: true })
  const wait = (s, t) =>
    page.waitForFunction((s, t) => document.querySelector(s)?.innerText.includes(t), {}, s, t)
  const pause = (ms) => new Promise((done) => setTimeout(done, ms))
  const shot = async (name) => {
    await pause(320)
    await capture(page, '账户通知-' + name)
  }
  const fit = async () => {
    for (const w of [320, 360, 430, 390]) {
      await resize(w)
      await pause(100)
      const bad = await page.evaluate(() =>
        [
          document.documentElement,
          ...document.querySelectorAll(
            '.main-alert-tabs,.account-notices,.notice-info,.notice-tools,.notice-line,.notice-detail,.notice-detail .kv,.notice-detail .changes'
          )
        ]
          .filter((e) => e.scrollWidth > e.clientWidth + 1)
          .map((e) => e.className)
      )
      assert.deepEqual(bad, [])
    }
  }
  const open = async (section) => {
    await page.goto(origin + '/#/pages/platform/index?screen=alerts&section=' + section)
    await page.waitForSelector('.activity-row')
  }
  const post = async (path, selector) => {
    const [res] = await Promise.all([reply(page, '/notices/' + path), click(page, selector)])
    assert.equal(res.status(), 200)
    await page.waitForFunction(() => !document.querySelector('.toggle-dot')?.disabled)
    return res.json()
  }
  const close = async () => {
    await click(page, '.sheet [aria-label="关闭"]')
    await page.waitForSelector('.notice-detail', { hidden: true })
  }
  const readAll = async (lane) => {
    const result = await post('read', '.read-lane')
    assert.equal(result.lane, lane)
    assert.equal(result.summary[lane].unread, false)
    await wait('.notice-summary', '无未读')
  }
  try {
    page.setDefaultTimeout(16000)
    await resize(390)
    await customerLogin(page, origin)
    stage = 'open bell'
    await page.waitForSelector('.open-notices .unread-dot')
    await click(page, '.open-notices')
    await wait('.account-notices', '退款到账')
    await fit()
    await shot('资金')
    stage = 'read one'
    const one = await post('read', '.activity-row')
    assert.ok(!one.through && one.summary.funds.unread)
    await wait('.notice-detail', '+2.3456789 USDT')
    await fit()
    await resize(320)
    await shot('退款明细')
    await resize(390)
    await click(page, '.notice-source')
    await wait('.payments .proof', '12.3456789 USDT')
    stage = 'journal'
    await open('funds')
    await click(page, '.activity-row', '退款到账')
    await click(page, '.open-record')
    await wait('.journal-filter.row-between', '通知关联流水')
    await wait('.journal-entry', '#' + one.key)
    await click(page, '.journal-entry')
    await wait('.journal-detail', '站内收款')
    await wait('.journal-detail', '退款到账')
    await shot('定位流水')
    stage = 'preference'
    await open('funds')
    await click(page, '.notice-tools .chip', '未读')
    await page.waitForFunction(
      () =>
        document.querySelector('.activity-row') &&
        !document.querySelector('.account-notices').innerText.includes('退款到账')
    )
    assert.ok((await post('preference', '.toggle-dot')).summary.funds.muted)
    await wait('.toggle-dot', '开启红点')
    await shot('未读')
    await page.reload()
    await wait('.toggle-dot', '开启红点')
    assert.equal(await page.$('.alerts-funds .notice-pin'), null)
    assert.ok(await page.$('.alerts-trades .notice-pin'))
    assert.ok(!(await post('preference', '.toggle-dot')).summary.funds.muted)
    await readAll('funds')
    stage = 'trades'
    await click(page, '.alerts-trades')
    await wait('.account-notices', '卖出平多')
    await wait('.account-notices', 'ETH 逐仓')
    await page.waitForFunction(() => document.querySelectorAll('.activity-row').length === 4)
    await fit()
    await shot('成交')
    await post('read', '.activity-row')
    await wait('.notice-detail', '平仓盈亏')
    await wait('.notice-detail', '+2 USDT')
    await fit()
    await shot('平仓')
    await click(page, '.notice-chart')
    await wait('.order-chart-review', '实际成交价 102')
    await wait('.fill-settlement', '2 USDT')
    await shot('成交复盘')
    stage = 'isolated'
    await open('trades')
    await click(page, '.activity-row', 'ETH 逐仓')
    await wait('.notice-detail', '手续费')
    await wait('.notice-detail', '0.00002 ETH')
    await shot('逐仓')
    await click(page, '.open-record')
    await wait('.trade-record', 'ETH/USDT')
    assert.equal((await page.$$('.trade-record')).length, 1)
    stage = 'clear and support'
    await open('trades')
    await readAll('trades')
    await page.waitForSelector('.open-notices .unread-dot', { hidden: true })
    await click(page, '.notice-tools .chip', '未读')
    await wait('.notice-empty', '没有未读通知')
    await click(page, '.notice-tools .chip', '全部')
    await click(page, '.activity-row', 'ETH 逐仓')
    await click(page, '.notice-help')
    await field(page, '.support-note textarea,textarea.support-note', '请核对这笔逐仓成交数量和手续费。')
    const [sent] = await Promise.all([commandReply(page, 'ticket'), click(page, '.submit-support-case')])
    assert.equal(sent.status(), 200)
    const agent = await (await browser.createBrowserContext()).newPage()
    await agent.setViewport({ width: 1400, height: 900 })
    await deskLogin(agent, origin, q.support, q.mailbox)
    await click(agent, '.thread', '交易委托')
    await click(agent, 'button', '接入会话')
    await click(agent, '.support-case-card summary', '交易委托')
    await agent.waitForFunction(() => document.querySelector('.support-case-card')?.innerText.includes('ETH'))
    await capture(agent, '账户通知-客服凭证')
    await field(agent, '.composer textarea', '已核对，成交 0.02 ETH，手续费 0.00002 ETH。')
    await click(agent, '.composer button', '发送')
    await page.bringToFront()
    await wait('body', '已核对，成交')
    assert.ok(
      signedRoutes.has('/notices/read') &&
        signedRoutes.has('/notices/preference') &&
        signedRoutes.has('/notices')
    )
    assert.deepEqual(errors, [])
    console.log(
      'Signed personal notifications and journal, execution chart, muted badges and customer service passed.'
    )
  } catch (e) {
    console.error('Notice QA stopped at', stage, errors)
    if (stage !== 'login') await capture(page, 'notices-debug')
    throw e
  }
}
