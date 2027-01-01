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
      const issues = await p.evaluate(() =>
        [
          document.documentElement,
          ...document.querySelectorAll(
            '.composer,.chat-page,.room-head,.bubble-wrap,.sheet-content,.photo-zoom,.toolbar,.photo-title,.two-buttons,.await-ack,.chat-image'
          )
        ]
          .filter(
            (e) =>
              e.getBoundingClientRect().width &&
              (e.scrollWidth > e.clientWidth + 2 || e.getBoundingClientRect().right > innerWidth + 2)
          )
          .map((e) => [e.className, e.clientWidth, e.scrollWidth])
      )
      assert.deepEqual(issues, [], stage + ' ' + w + ' ' + JSON.stringify(issues))
    }
  }
  const route = '/tickets/' + q.ticket + '/images'
  const focus = async (p) => {
    active = p
    await p.bringToFront()
  }
  const choose = async (p, s, file) => {
    const [picker] = await Promise.all([p.waitForFileChooser(), click(p, s)])
    await picker.accept([file])
  }
  const count = (p, sel, n) =>
    p.waitForFunction((s, n) => document.querySelectorAll(s).length === n, {}, sel, n)
  const privacy = async (p) =>
    assert.equal(
      await p.evaluate(() =>
        [...Object.values(sessionStorage), ...Object.values(localStorage)].some((x) =>
          /data:image|\.png|\.jpeg|blob:https|\/9j\/4AA/.test(x)
        )
      ),
      false
    )
  async function redact(p, staff) {
    await click(p, staff ? '.staff-photo-edit' : '.photo-edit')
    const canvas = await p.waitForSelector('.mask-canvas[data-ready="true"]', { visible: true })
    const { x, y, width, height } = await canvas.boundingBox()
    assert.ok(width > 90 && height > 200)
    const drag = async (a, b, c, d) => {
      await p.mouse.move(x + width * a, y + height * b)
      await p.mouse.down()
      await p.mouse.move(x + width * c, y + height * d, { steps: 4 })
      await p.mouse.up()
    }
    await drag(0.1, 0.74, 0.5, 0.89)
    await wait(p, '.mask-editor', '已遮挡 1 处')
    await click(p, '.mask-undo')
    await wait(p, '.mask-editor', '拖动框选')
    await drag(0.87, 0.44, 0.13, 0.32)
    await wait(p, '.mask-editor', '已遮挡 1 处')
    if (!staff) await capture(p, '客服图片-隐私遮挡')
    await click(p, '.mask-apply')
    await wait(p, staff ? '.staff-image-send' : '.outgoing', '继续遮挡')
  }
  async function inspectMask(p) {
    const pixels = await p.$eval('.staff-image-canvas img', async (el) => {
      await el.decode()
      const canvas = document.createElement('canvas')
      canvas.width = el.naturalWidth
      canvas.height = el.naturalHeight
      const ctx = canvas.getContext('2d')
      ctx.drawImage(el, 0, 0)
      return [0.38, 0.85].map((y) =>
        Array.from(ctx.getImageData(canvas.width * 0.35, canvas.height * y, 1, 1).data)
      )
    })
    assert.ok(
      pixels[0].slice(0, 3).every((x) => x < 42),
      JSON.stringify(pixels)
    )
    assert.ok(
      pixels[1].slice(0, 3).some((x) => x > 95),
      JSON.stringify(pixels)
    )
  }
  const entry = origin + '/#/pages/support/index?id=' + q.ticket
  try {
    const p = await client(390)
    await customerLogin(p, origin)
    stage = 'customer preview'
    await p.goto(entry)
    await wait(p, '.room', '请核对我的交易')
    await field(p, '.composer input', '请核对我收到的 ETH 返费。')
    await choose(p, '.chat-attach', q.mobile)
    await wait(p, '.outgoing', '30 天')
    await fit(p)
    await capture(p, '客服图片-发送确认')
    assert.ok(!signedRoutes.has(route))
    await click(p, '.sheet-head [aria-label="关闭"]')
    await count(p, '.sheet', 0)
    await choose(p, '.chat-attach', q.mobile)
    stage = 'customer private redaction'
    await redact(p, false)
    assert.ok(!signedRoutes.has(route))
    q.losePhoto = true
    const [response] = await Promise.all([reply(p, route), click(p, '.photo-send')])
    assert.equal(response.status(), 503)
    stage = 'customer catch-up'
    await p.waitForSelector('.photo-resolve')
    await p.waitForFunction(() => document.querySelector('.composer input').value.includes('ETH'))
    await privacy(p)
    await p.reload()
    await count(p, '.chat-image', 1)
    await fit(p)
    await capture(p, '客服图片-核对原请求')
    await click(p, '.photo-resolve')
    await count(p, '.photo-resolve', 0)
    await field(p, '.composer input', '这笔返费应当在哪里查询？')
    await click(p, '.composer .primary')
    await wait(p, '.bubble', '这笔返费')
    stage = 'agent login'
    const a = await client(1420)
    await deskLogin(a, origin, q.support, q.mailbox)
    stage = 'agent visibility'
    await click(a, '.thread', '交易支持')
    await wait(a, '.messages', '接待此会话后')
    assert.equal(await a.$('.staff-chat-image'), null)
    await click(a, 'button', '接入会话')
    await click(a, '.staff-chat-image')
    await a.waitForSelector('.staff-image-canvas img')
    await inspectMask(a)
    await click(a, '.staff-photo-zoom')
    await wait(a, '.staff-image-view', '2×')
    await click(a, '.staff-image-view button', '关闭')
    await choose(a, '.chat-attach', q.answer)
    await wait(a, '.staff-image-send', '30 天')
    await redact(a, true)
    await capture(a, '客服图片-坐席确认')
    q.losePhoto = true
    const [staffReply] = await Promise.all([reply(a, route), click(a, '.staff-photo-send')])
    assert.equal(staffReply.status(), 503)
    await click(a, '.staff-photo-resolve')
    await count(a, '.staff-chat-image', 2)
    await privacy(a)
    await field(a, '.composer textarea', '打开邀请返佣，选择「我的返费」，点凭证就能看到账流水。')
    await click(a, '.composer button', '发送')
    await wait(a, '.messages', '打开邀请返佣')
    await a.waitForFunction(() => !document.querySelector('#feedback')?.innerText.trim())
    await capture(a, '客服图片-工作台')
    stage = 'customer zoom'
    await focus(p)
    await wait(p, '.bubble', '打开邀请返佣')
    await count(p, '.chat-image', 2)
    await fit(p)
    await capture(p, '客服图片-对话')
    await click(p, '.chat-image')
    await p.waitForSelector('.photo-full')
    await click(p, '.photo-next')
    await wait(p, '.photo-title', '2 / 2')
    await p.waitForSelector('.photo-full')
    await capture(p, '客服图片-大图')
    await click(p, '.photo-in')
    await wait(p, '.photo-fit', '2×')
    await click(p, '.photo-close')
    await count(p, '.photo-zoom', 0)
    stage = 'admin login'
    const d = await client(1440)
    await deskLogin(d, origin, q.admin, q.mailbox)
    await click(d, '[data-section=chat]')
    await click(d, '.thread', '交易支持')
    await count(d, '.staff-chat-image', 2)
    stage = 'agent loses assignment while viewing'
    await focus(a)
    await click(a, '.staff-chat-image')
    await a.waitForSelector('.staff-image-canvas img')
    await click(a, '.staff-photo-next')
    await a.waitForSelector('.staff-image-canvas img')
    await inspectMask(a)
    await capture(a, '客服图片-工作台查看')
    await focus(d)
    await click(d, 'button', '交回待接入')
    await wait(d, 'button', '接入会话')
    await focus(a)
    await wait(a, '.messages', '接待此会话后')
    await count(a, '.staff-image-view', 0)
    await count(a, '.staff-chat-image', 0)
    stage = 'LAN customer login'
    const customer = await client(390),
      lan = q.lan.replace('127.0.0.1', 'exchange-lan.test')
    q.mailbox = q.lanMailbox
    await customerLogin(customer, lan, q.lanCustomer)
    stage = 'LAN file upload'
    await customer.goto(lan + '/#/pages/support/index?id=' + q.lanTicket)
    await wait(customer, '.room', '请核对我的交易')
    assert.equal(await customer.evaluate(() => isSecureContext), false)
    const post = async (p, sel) => {
      const [res] = await Promise.all([reply(p, '/tickets/' + q.lanTicket + '/images'), click(p, sel)])
      assert.equal(res.status(), 200)
    }
    await choose(customer, '.chat-attach', q.mobile)
    await post(customer, '.photo-send')
    await count(customer, '.chat-image', 1)
    const staff = await client(1440)
    stage = 'LAN agent login'
    await deskLogin(staff, lan, q.lanSupport, q.lanMailbox)
    stage = 'LAN paste'
    await click(staff, '.thread', '交易支持')
    await click(staff, 'button', '接入会话')
    await count(staff, '.staff-chat-image', 1)
    const image = require('node:fs').readFileSync(q.answer).toString('base64')
    await staff.evaluate((s) => {
      const dt = new DataTransfer()
      dt.items.add(
        new File([Uint8Array.from(atob(s), (c) => c.charCodeAt(0))], 'test.png', { type: 'image/png' })
      )
      document
        .querySelector('.composer textarea')
        .dispatchEvent(new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: dt }))
    }, image)
    await post(staff, '.staff-photo-send')
    await focus(customer)
    await count(customer, '.chat-image', 2)
    await click(customer, '.chat-image')
    await customer.waitForSelector('.photo-full')
    console.log('Explicit LAN customer multipart upload, agent clipboard confirmation and readback passed.')
    assert.deepEqual(errors, [])
    for (const url of [route, route + '/resolve', route.replace('/images', '/messages')])
      assert.ok(signedRoutes.has(url), url)
    assert.ok([...signedRoutes].some((x) => x.startsWith(route + '/') && !x.endsWith('resolve')))
    console.log(
      'Signed client, preview, lost responses, draft, reload, staff reply, zoom, readback and unclaim passed.'
    )
  } catch (e) {
    console.error('Chat photos failed at', stage, errors)
    if (!stage.includes('login')) await capture(active, 'photo-debug')
    throw e
  }
}
