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
      (s, t) =>
        [...document.querySelectorAll(s)].some(
          (el) => el.offsetWidth && el.textContent.replace(/\s/g, '').includes(t.replace(/\s/g, ''))
        ),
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
            '.exposure,.exposure .line,.exposure .facts,.exposure .figures,.exposure .row,.exposure .picks,.exposure .risk-lot'
          )
        ]
        for (const box of document.querySelectorAll('.exposure .compact.figures')) {
          if (!box.offsetWidth) continue
          const cells = [...box.querySelectorAll('.row')].filter((e) => e.offsetWidth)
          if (
            cells.length !== 6 ||
            new Set(cells.map((e) => e.offsetTop)).size !== 2 ||
            new Set(cells.map((e) => e.offsetLeft)).size !== 3
          )
            return [['compact grid', cells.length]]
        }
        return elements
          .filter(
            (e) => e.scrollWidth > e.clientWidth + 2 || e.getBoundingClientRect().right > innerWidth + 2
          )
          .map((e) => [e.className, e.clientWidth, e.scrollWidth, e.getBoundingClientRect().right])
      })
      assert.deepEqual(issues, [], stage + ' ' + w + ' ' + JSON.stringify(issues))
    }
  }

  async function frame(p, selector, name) {
    await p.$eval(selector, (e) => e.scrollIntoView({ block: 'center' }))
    await new Promise((r) => setTimeout(r, 380))
    await capture(p, '合约风险-' + name)
  }
  try {
    const p = await client(390)
    await customerLogin(p, origin)

    const url = origin + '/#/pages/platform/index?screen='

    stage = 'futures'
    await p.goto(origin + '/#/pages/main/main?tab=futures&symbol=SOLUSDT')
    await wait(p, '.position-tools', '风险总览')
    await frame(p, '.position-tools', '入口')
    await click(p, '.open-exposure')
    stage = 'current'
    await wait(p, '.exposure .top-value', '-2')
    await wait(p, '.position', '1.8 / 0.2')
    await fit(p)
    await frame(p, '.exposure .top-value', '概览')
    await click(p, '.risk-rules')
    await wait(p, 'body', '逐仓合约分别计算')
    await p.goto(url + 'pnl')
    await click(p, '.profit-page .links uni-button', '风险总览')
    await wait(p, '.exposure .top-value', '-2')
    stage = 'masking'
    await click(p, '.exposure .eye')
    await wait(p, '.exposure', '已隐藏')
    assert.equal(await p.$eval('.exposure', (e) => e.innerText.includes('1.8')), false)
    await click(p, '.exposure .eye')
    await wait(p, '.exposure .top-value', '-2')
    stage = 'move'
    await click(p, '.pick-move')
    await click(p, '.shock', '-10%')
    await wait(p, '.exposure .top-value', '-12')
    await wait(p, '.exposure .measure-critical', '本人触线01')
    await fit(p)
    await frame(p, '.exposure .top-value', '跌幅')
    stage = 'lots'
    await click(p, '.position .drill')
    await wait(p, '.risk-lot', '触及维持线')
    await click(p, '.filter-critical')
    await wait(p, '.exposure', '试算筛选 · 1 笔')
    await wait(p, '.risk-lot', '权益非正')
    await fit(p)
    await frame(p, '.risk-lot', '逐笔')
    await click(p, '.filter-locked')
    await wait(p, '.filter-locked.preset', '挂单占用')
    await wait(p, '.risk-lot', '1 / 0.2')
    await click(p, '.to-main')
    await wait(p, '.top-value', '-12')
    stage = 'custom mark'
    await click(p, '.pick-price')
    await click(p, '.market-SOL')
    await field(p, '.assumed-input input', '90.8')
    await wait(p, '.small-note', '条件已编辑')
    await click(p, '.exposure .apply')
    await wait(p, '.applied', 'SOL 假设 90.8')
    await wait(p, '.measure-warning', '预警笔数01')
    await fit(p)
    await frame(p, '.exposure .top-value', '标记价')
    stage = 'protection'
    await click(p, '.position .drill')
    await click(p, '.filter-watch')
    await wait(p, '.exposure', '试算筛选 · 1 笔')
    await click(p, '.risk-lot .guard')
    await wait(p, '.guard .stats', '5.00%')
    stage = 'ladder'
    await p.goto(url + 'exposure&symbol=SOL')
    await click(p, '.position .drill')
    await click(p, '.filter-locked')
    await wait(p, '.exposure', '当前筛选 · 1 笔')
    await click(p, '.risk-lot .ladder')
    await wait(p, '.ladder.stack', '0.8')
    await p.goto(url + 'exposure&symbol=SOL')
    await wait(p, '.position', '1.8 / 0.2')
    stage = 'adjust'
    await click(p, '.position .adjust')
    await wait(p, '.lv-sides .selected', '多仓')
    await frame(p, '.lv-sides', '杠杆')
    stage = 'admin login'
    const d = await client(1460)
    await deskLogin(d, origin, q.admin, q.mailbox)
    stage = 'admin'
    await click(d, '[data-section=trading]')
    await click(d, 'button', '资产分析')
    await field(d, '[aria-label="资产顾客 UID"]', q.uid)
    await click(d, '.portfolio-query button', '查询')
    await click(d, '.desk-exposure-open')
    await wait(d, '.risk-results', '1.8 / 0.2')
    await d.select('[aria-label="试算方式"]', 'move')
    await field(d, '[aria-label="假设值"]', '-10')
    await click(d, '.desk-exposure button', '试算')
    await wait(d, '.risk-results', '试算浮动盈亏-12')
    await frame(d, '.desk-exposure', '后台')
    await click(d, '.risk-results button', '逐笔风险')
    await click(d, '.risk-results button', '本人触线')
    await wait(d, '.risk-results', '试算筛选 · 1 笔')
    await click(d, '.risk-results td summary')
    await wait(d, '.risk-results details[open]', '风险权益10→0')
    await frame(d, '.desk-exposure', '后台明细')
    await click(d, '.desk-exposure button', '关闭')
    stage = 'review'
    active = p
    await p.bringToFront()
    await p.goto(url + 'exposure&symbol=SOL')
    await wait(p, '.position', '1.8 / 0.2')
    await click(p, '.pick-move')
    await click(p, '.shock', '-10%')
    await wait(p, '.top-value', '-12')
    await click(p, '.position .reduce')
    await wait(p, '.group.chosen', '可平 1.8')
    await click(p, '.percentages uni-button', '50%')
    const [preview] = await Promise.all([reply(p, '/positions/reduce/preview'), click(p, '.preview-reduce')])
    const t = (await preview.json()).terms
    assert.equal(t.quantity, '0.9')
    assert.equal(t.request.direction, 'long')
    await wait(p, '.review-reduce', '0.9')
    stage = 'execution'
    const [sent] = await Promise.all([commandReply(p, 'position_reduce'), click(p, '.confirm-reduce')])
    assert.equal(sent.status(), 200)
    await wait(p, '.review-reduce', t.id)
    await frame(p, '.review-reduce', '减仓回执')
    await p.goto(url + 'exposure&symbol=SOL')
    await wait(p, '.position', '0.9 / 0.2')
    await fit(p)
    await frame(p, '.position', '减仓后')
    assert.deepEqual(errors, [])
    for (const path of ['/positions/exposure', '/positions/reduce/preview', '/command'])
      assert.ok(signedRoutes.has(path), path)
    console.log(
      'Signed scenario, staff review, hedge filters, margin and reserved quantity after reduction verified.'
    )
  } catch (e) {
    if (!stage.includes('login')) {
      console.error(stage, errors, await active?.evaluate(() => document.body.innerText.slice(-830)))
      await capture(active, 'exposure-debug').catch(() => {})
    }
    throw e
  }
}
