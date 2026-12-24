const assert = require('node:assert/strict')
const fs = require('node:fs')
module.exports = async ({
  q,
  browser,
  origin,
  field,
  click,
  reply,
  commandReply,
  customerLogin,
  capture,
  signedRoutes
}) => {
  let stage = 'customer login'
  const ctx = await browser.createBrowserContext(),
    p = await ctx.newPage()
  const errors = [],
    trades = []
  p.on('pageerror', (e) => errors.push([stage, String(e.stack || e).slice(0, 460)]))
  p.on('request', (r) => {
    if (new URL(r.url()).pathname.endsWith('/api/command') && r.method() === 'POST') {
      const data = JSON.parse(r.postData() || '{}')
      if (data.kind === 'order') trades.push(data.kind)
    }
  })
  p.setDefaultTimeout(11000)
  const size = (width) => p.setViewport({ width, height: 860, hasTouch: true, isMobile: true })
  const tap = (selector, label = '') => click(p, selector, label)
  const see = (s, t) =>
    p.waitForFunction(
      (s, t) =>
        [...document.querySelectorAll(s)].some(
          (e) => e.getBoundingClientRect().width && e.innerText.includes(t)
        ),
      {},
      s,
      t
    )
  async function shot(name) {
    stage = name
    for (const width of [320, 360, 430, 390]) {
      await size(width)
      await p.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))))
      const bad = await p.evaluate(() =>
        [
          document.documentElement,
          ...document.querySelectorAll(
            '.calc,.calc .grid,.calc .input-row,.calc .pills,.calc .summary,.calc .line,.calc .headline,.lot-pnl,.sheet-content'
          )
        ]
          .filter((el) => el.scrollWidth > el.clientWidth + 2)
          .map((el) => el.className)
      )
      assert.deepEqual(bad, [], name + ' ' + width + ' ' + bad)
    }
    await p.evaluate(() => {
      const el = document.querySelector('.calc')?.closest('.sheet-content')
      if (el) el.scrollTop = 0
    })
    await capture(p, '合约计算器-' + name)
  }
  async function run() {
    const [response] = await Promise.all([reply(p, '/positions/calculator'), tap('.calc-run')])
    assert.equal(response.status(), 200)
    const quote = await response.json()
    await see('.calc-result', '净收益率')
    return quote
  }
  async function apply(q, count) {
    const [refresh] = await Promise.all([reply(p, '/positions/calculator'), tap('.calc-apply')])
    assert.deepEqual((await refresh.json()).draft, q.draft)
    await p.waitForSelector('.calc', { hidden: true })
    await p.waitForFunction(
      (price, qty) =>
        document.querySelector('.primary-order-price input')?.value === price &&
        document.querySelector('.primary-order-quantity input')?.value === qty,
      {},
      q.draft.price,
      q.draft.quantity
    )
    assert.equal(trades.length, count)
    await new Promise((r) => setTimeout(r, 420))
  }
  async function submit(side) {
    stage = 'order ticket ' + side
    await p.$eval('.live-terminal .btn.' + side, (el) => el.scrollIntoView({ block: 'center' }))
    await new Promise((r) => setTimeout(r, 250))
    await tap('.live-terminal .btn.' + side, side === 'buy' ? '买入 / 多 SOL' : '平仓')
    await see('.sheet', '确认交易委托')
    if (side === 'buy') {
      await see('.fee-preview','挂单 0.03%')
      await see('.opening-exposure', '开多 10×')
      await see('.opening-exposure', '10.05 USDT')
    }
    await shot(side === 'buy' ? '确认开仓' : '确认平仓')
    const [response] = await Promise.all([commandReply(p, 'order'), tap('.sheet .btn.primary', '确认提交')])
    assert.equal(response.status(), 200)
    assert.equal((await response.json()).filled, '1')
    await p.waitForSelector('.sheet', { hidden: true })
  }
  try {
    await size(390)
    await customerLogin(p, origin)
    stage = 'opening'
    await p.goto(origin + '/#/pages/main/main?tab=futures&symbol=SOLUSDT')
    await see('.reference-prices', '100')
    await shot('入口')
    await tap('.open-calculator')
    await tap('.lev uni-button', '10×')
    await tap('.size uni-button', '按预算')
    await field(p, '.calc-entry input', '100')
    await field(p, '.calc-budget input', '10.05')
    await field(p, '.calc-target input', '105')
    await shot('参数')
    const open = await run()
    assert.equal(open.net, '4.8975')
    assert.equal(open.quantity, '1')
    await shot('开仓结果')
    await tap('.compare-tab')
    await see('.compare-table', '10×')
    assert.ok(await p.$eval('.calc-caption', (el) => parseFloat(getComputedStyle(el).fontSize) < 14))
    await shot('杠杆对比')
    await tap('.calc-edit')
    await tap('.calc-short')
    await tap('.goal uni-button', '目标收益率')
    await field(p, '.calc-target input', '20')
    const short = await run()
    assert.equal(short.draft.side, 'sell')
    assert.ok(+short.exit < 100 && +short.roi >= 20)
    await shot('做空目标价')
    await tap('.calc-edit')
    await tap('.calc-long')
    await tap('.goal uni-button', '盈亏')
    await field(p, '.calc-entry input', '120')
    const blocked = await run()
    assert.equal(blocked.draft, null)
    await see('.calc .blocked', '当前标记价')
    assert.equal(await p.$('.calc-apply'), null)
    await shot('价格保护')
    await tap('.calc-edit')
    await field(p, '.calc-entry input', '100')
    const snap = await run()
    fs.writeFileSync(q.flag, 'change')
    for (let i = 0; i < 200 && !fs.existsSync(q.flag + '.ready'); i++)
      await new Promise((r) => setTimeout(r, 50))
    assert.ok(fs.existsSync(q.flag + '.ready'))
    await tap('.calc-apply')
    await see('.calc', '请核对新结果')
    assert.equal(trades.length, 0)
    await shot('费率变化')
    await apply(snap, 0)
    await submit('buy')
    stage = 'lot'
    await see('.lot-card', '开仓 100')
    await p.$eval('.calc-lot', (el) => el.scrollIntoView({ block: 'center' }))
    await tap('.calc-lot')
    await tap('.goal uni-button', '目标净盈亏')
    await tap('.calc-sign')
    await field(p, '.calc-target input', '2.049')
    const close = await run()
    assert.equal(close.net, '-2.049')
    assert.equal(close.exit, '98')
    assert.equal(close.draft.intent, 'close')
    await new Promise((r) => setTimeout(r, 2200))
    await shot('持仓试算')
    await apply(close, 1)
    await submit('sell')
    await see('body', '暂无持仓')
    assert.equal(trades.length, 2)
    assert.deepEqual(errors, [])
    for (const path of ['/positions/calculator', '/positions/close-quote', '/command'])
      assert.ok(signedRoutes.has(path), path)
    console.log(
      'Signed calculator, sizing, short goal, stale-price guard, review, opening and closing passed.'
    )
  } catch (e) {
    console.error('Stage', stage, errors)
    if (!stage.includes('login')) {
      await capture(p, 'calc-debug')
      console.error(await p.evaluate(() => document.body.innerText.slice(-580)))
    }
    throw e
  }
}
