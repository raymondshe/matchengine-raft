// Launched by run_browser_devices.py with only disposable ledger credentials.
const assert = require('node:assert/strict')
const crypto = require('node:crypto')
const fs = require('node:fs')
const http = require('node:http')
const https = require('node:https')
const path = require('node:path')
const puppeteer = require(process.env.EXCHANGE_BROWSER_DRIVER || 'puppeteer-core')
const q = JSON.parse(fs.readFileSync(0, 'utf8'))
const customerSlot = 'exchange.platform.session.webcrypto.v1./api'
const staffSlot = 'exchange.staff.session.webcrypto.v1'
const signedRoutes = new Set()
let stage = '初始化安全浏览器'
let expireNextTransfer = false, expired, retriedTransfer = false
let redirectRead = false, redirectFollowed = false
const delay = ms => new Promise(resolve => setTimeout(resolve, ms))

function tlsBridge() {
  const server = https.createServer({ key: fs.readFileSync(q.key), cert: fs.readFileSync(q.cert) }, async (req, res) => {
    if (q.holdCandles && req.url.startsWith('/api/klines?')) await q.holdCandles()
    if (req.url === '/qa-redirect-target') {
      redirectFollowed = true
      res.writeHead(204).end()
      return
    }
    if (redirectRead && req.url === '/api/auth/security') {
      redirectRead = false
      res.writeHead(307, { Location: '/qa-redirect-target' }).end()
      return
    }
    if (process.env.EXCHANGE_BROWSER_TRACE && req.url.startsWith('/api/') && ['POST','PUT'].includes(req.method))
      console.log(req.method, req.url.split('?')[0], req.headers['x-device-signature'] ? 'signed' : 'public')
    if (req.headers['x-device-signature'] && !req.headers['x-device-key']) signedRoutes.add(req.url.split('?')[0].replace(/^\/api/, ''))
    if (req.url === '/api/command' && expireNextTransfer) {
      expireNextTransfer = false
      expired = { nonce: req.headers['x-device-challenge'], id: req.headers['idempotency-key'] }
      req.resume()
      res.writeHead(428, { 'Content-Type': 'application/json' })
      res.end(JSON.stringify({ code: 'DEVICE_CHALLENGE_EXPIRED' }))
      return
    }
    if (expired && req.url === '/api/command' && req.headers['idempotency-key'] === expired.id) {
      retriedTransfer = !!expired.id && req.headers['x-device-challenge'] !== expired.nonce
      expired = null
    }
    const target = http.request(new URL(req.url, q.base), { method: req.method, headers: req.headers }, upstream => {
      if(q.flow==='leverage-batch' && q.dropLeverage && req.url==='/api/command' && req.headers['idempotency-key']?.startsWith('lv-') && upstream.statusCode===200){
        q.dropLeverage=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'模拟调整回执中断'}))
        return
      }
      if(q.flow==='transfer-batch' && q.dropBatch && req.url==='/api/command' && upstream.statusCode===200){
        q.dropBatch=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调模拟批量划转回执中断'}))
        return
      }
      if(q.flow==='support-quality' && q.dropSupport && req.url==='/api/command' && upstream.statusCode===200){
        q.dropSupport=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调模拟客服回执中断'}))
        return
      }
      if(q.flow==='disconnect' && q.dropGuard && req.url==='/api/command' && upstream.statusCode===200){
        q.dropGuard=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调模拟保护回报中断'}))
        return
      }
      if(q.flow==='xlan' && q.dropNextLimits && req.url==='/api/command' && upstream.statusCode===200){
        q.dropNextLimits=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调模拟规则回报中断'}))
        return
      }
      if(q.flow==='exit-ladder' && q.dropNextLadder && req.url==='/api/command' && upstream.statusCode===200){
        q.dropNextLadder=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调模拟分档回报中断'}))
        return
      }
      if(['wallet-repay','funding-cover'].includes(q.flow) && q.dropNextRepay && req.url==='/api/command' && upstream.statusCode===200){
        q.dropNextRepay=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调模拟指令回报中断'}))
        return
      }
      if(q.flow==='launchpool' && q.dropNextPool && req.url==='/api/command' && upstream.statusCode===200){
        q.dropNextPool=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调模拟奖励池回报中断'}))
        return
      }
      if(q.flow==='group_reduce' && q.dropNextReduce && req.url==='/api/command' && upstream.statusCode===200){
        q.dropNextReduce=false
        q.lostReduce=true
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调中断减仓回报'}))
        return
      }
      if(q.flow==='iceberg' && q.dropNextIce && req.url==='/api/command' && upstream.statusCode===200){
        q.dropNextIce=false
        q.lostIce=true
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调中断冰山委托回报'}))
        return
      }
      if(q.drop && !q.lostOutbound && q.flow==='outbound' && req.url==='/api/wallets/outbound/confirm' && upstream.statusCode===200){
        q.lostOutbound=true
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'保护设置成功响应中断'}))
        return
      }
      if(q.flow==='photos' && q.losePhoto && req.url==='/api/tickets/'+q.ticket+'/images' && upstream.statusCode===200){
        q.losePhoto=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'测试图片应答中断'}))
        return
      }
      if(q.loseInvite && q.flow==='invite' && req.url==='/api/command' && upstream.statusCode===200){
        q.loseInvite=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'邀请设置响应中断'}))
        return
      }
      if(q.loseTarget && q.flow==='target' && req.url==='/api/command' && upstream.statusCode===200){
        q.loseTarget=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'盈亏全平响应中断'}))
        return
      }
      if(q.loseScaled && q.flow==='scaled' && req.url==='/api/command' && upstream.statusCode===200){
        q.loseScaled=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'分批委托响应中断'}))
        return
      }
      if(q.loseGrid && q.flow==='grid' && req.url==='/api/command' && upstream.statusCode===200){
        q.loseGrid=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'网格响应中断'}))
        return
      }
      if(q.loseTwap && q.flow==='twap' && req.url==='/api/command' && upstream.statusCode===200){
        q.loseTwap=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'分时委托成功响应中断'}))
        return
      }
      if(q.loseCooling && q.flow==='cooling' && req.url==='/api/command' && upstream.statusCode===200){
        q.loseCooling=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调中断冷静期确认响应'}))
        return
      }
      if(q.loseSmall && q.flow==='small' && req.url==='/api/command' && upstream.statusCode===200){
        q.loseSmall=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调中断小额兑换成功响应'}))
        return
      }
      if(q.loseReverse && q.flow==='reversal' && req.url==='/api/command' && upstream.statusCode===200){
        q.loseReverse=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调中断反手确认响应'}))
        return
      }
      if(q.loseExit && q.flow==='margin-exit' && req.url==='/api/command' && upstream.statusCode===200){
        q.loseExit=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调中断逐仓结算响应'}))
        return
      }
      if(q.loseDistribution && q.flow==='xlan-drop' && req.url==='/api/command' && upstream.statusCode===200){
        q.loseDistribution=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调中断空投确认响应'}))
        return
      }
      if(q.dropEarnReply && q.flow==='earn' && req.url==='/api/command' && upstream.statusCode===200){
        q.dropEarnReply=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调时中断申购回执'}))
        return
      }
      if(q.dropRefundReply && req.url==='/api/wallets/pay/refund/confirm' && upstream.statusCode===200){
        q.dropRefundReply=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调时中断退款回执'}))
        return
      }
      if(q.dropPaymentReply && req.url==='/api/wallets/pay/confirm' && upstream.statusCode===200){
        q.dropPaymentReply=false
        upstream.resume()
        res.writeHead(503,{'Content-Type':'application/json'}).end(JSON.stringify({error:'联调时中断付款回执'}))
        return
      }
      res.writeHead(upstream.statusCode, upstream.headers)
      upstream.pipe(res)
    })
    target.on('error', () => res.destroy())
    req.pipe(target)
  })
  server.on('upgrade', async (req, socket, head) => {
    if (q.holdCandles && req.url.startsWith('/api/klines/stream?')) await q.holdCandles()
    const request = http.request(new URL(req.url, q.base), { headers: req.headers })
    request.on('upgrade', (result, peer, first) => {
      socket.write('HTTP/1.1 101 Switching Protocols\r\n' +
        Object.entries(result.headers).map(([name, value]) => name + ': ' + value).join('\r\n') + '\r\n\r\n')
      if (head.length) peer.write(head)
      if (first.length) socket.write(first)
      socket.on('error', () => peer.destroy())
      peer.on('error', () => socket.destroy())
      socket.pipe(peer).pipe(socket)
    })
    request.on('error', () => socket.destroy())
    request.end()
  })
  return server
}

async function field(page, selector, value) {
  await page.bringToFront()
  const input = await page.waitForSelector(selector, { visible: true })
  await input.evaluate(el => { el.focus(); el.select() })
  await page.keyboard.press('Backspace')
  await page.keyboard.sendCharacter(value)
  await input.evaluate(el => el.blur())
  await delay(100)
}
async function click(page, selector, text = '') {
  await page.bringToFront()
  const handle = await page.waitForFunction((selector, text) => [...document.querySelectorAll(selector)]
    .find(el => el.getBoundingClientRect().width && !el.disabled && el.innerText.includes(text)), {}, selector, text)
  await handle.asElement().click()
  await handle.dispose()
}
function reply(page, route, accept = () => true) {
  return page.waitForResponse(response => new URL(response.url()).pathname === '/api' + route &&
    response.request().method() === 'POST' && response.status() !== 428 && accept(response.request()))
}
const commandReply = (page, kind) => reply(page, '/command', req => JSON.parse(req.postData() || '{}').kind === kind)

async function codeFor(page, send, mailbox, fileOnly=false) {
  async function issue() {
    const [response] = await Promise.all([reply(page, '/auth/challenge'), send()])
    return { status: response.status(), data: await response.json() }
  }
  let result = await issue()
  if (result.status === 429 && result.data.code === 'AUTH_RETRY_LATER') {
    assert.ok(result.data.retryAfterMs > 0 && result.data.retryAfterMs <= 60000)
    await delay(result.data.retryAfterMs + 1100)
    result = await issue()
  }
  assert.equal(result.status, 200)
  const { challenge } = result.data
  assert.match(challenge, /^[a-zA-Z0-9-]+$/)
  const file = path.join(mailbox, challenge + '.eml')
  for (let i = 0; !fs.existsSync(file) && i < 50; i++) await delay(100)
  if (fileOnly) return file
  return fs.readFileSync(file, 'utf8').match(/验证码 (\d{8})/)[1]
}
async function customerLogin(page, origin, person=q.customer) {
  await page.goto(origin + '/#/pages/platform/index?screen=funds')
  await field(page, '.auth-panel .field input', person.email)
  await field(page, '.auth-panel input[type=password]', person.password)
  stage = '顾客邮箱密码登录'
  const [first] = await Promise.all([reply(page, '/login'), click(page, '.auth-panel .primary', '登录')])
  assert.equal((await first.json()).step, 'verify_device')
  stage = '顾客邮箱换机确认'
  const code = await codeFor(page, () => click(page, '.auth-panel .email-code'), q.mailbox)
  await field(page, '.auth-panel .code-field input', code)
  await click(page, '.auth-panel .primary')
  await page.waitForSelector('.deposit-coins,.sandbox-wallet')
}
async function deskLogin(page, origin, person, mailbox) {
  stage = '工作人员邮箱登录'
  await page.goto(origin + '/staff/')
  await field(page, 'input[name=email]', person.email)
  await field(page, 'input[name=password]', person.password)
  await click(page, 'button[type=submit]')
  await page.waitForSelector('input[name=code]')
  if(q.flow==='cooling'){
    const letter=()=>codeFor(page, () => click(page, 'button', '发送验证码'), mailbox, true)
    const choose=async file=>{
      const picker=page.waitForFileChooser()
      await click(page,'.login-letter button','选择验证邮件')
      await (await picker).accept([file])
    }
    const status=msg=>page.waitForFunction(msg=>
      document.querySelector('.login-letter [role=status]')?.innerText.includes(msg),{},msg)
    const first=await letter()
    await status('仅在本机')
    assert.equal(await page.$eval('input[name=code]',el=>el.value.length),0)
    const admin=person===q.admin
    const reqs=[]
    const record=req=>{if(req.method()==='POST')reqs.push(new URL(req.url()).pathname)}
    if(admin){
      const original=page.viewport()
      for(const width of [320,390,original.width]){
        await page.setViewport({...original,width})
        assert.equal(await page.evaluate(()=>[document.documentElement,...document.querySelectorAll('.login-card,.login-code,.login-letter,.login-actions')].every(el=>el.scrollWidth<=el.clientWidth+1)),true)
      }
      await capture(page,'工作台-选择本机验证邮件')
      const old=fs.readdirSync(mailbox).find(name=>name.endsWith('.eml') && name!==path.basename(first))
      assert.ok(old)
      await choose(path.join(mailbox,old))
      await status('与本次申请不符')
      assert.equal(await page.$eval('input[name=code]',el=>el.value.length),0)
      page.on('request',record)
      await choose(first)
    }else{
      page.on('request',record)
      await page.$eval('.login-letter',(node,name,text)=>{
        const files=new DataTransfer()
        files.items.add(new File([text],name,{type:'message/rfc822'}))
        node.dispatchEvent(new DragEvent('drop',{dataTransfer:files,cancelable:true}))
      },path.basename(first),fs.readFileSync(first,'utf8'))
    }
    await status('验证码已填入')
    page.off('request',record)
    assert.deepEqual(reqs,[])
    if(q.resend&&admin){
      await page.waitForFunction(()=>[...document.querySelectorAll('.login-card form button')].some(b=>b.innerText==='发送验证码'&&!b.disabled),{timeout:57000})
      const next=await letter()
      assert.notEqual(next,first)
      await status('仅在本机')
      assert.equal(await page.$eval('input[name=code]',el=>el.value.length),0)
      await choose(first)
      await status('与本次申请不符')
      assert.equal(await page.$eval('input[name=code]',el=>el.value.length),0)
      await choose(next)
      await status('验证码已填入')
    }
    assert.equal(await page.$eval('input[name=code]',el=>el.value.length),8)
    assert.equal(await page.$eval('.login-letter input[type=file]',el=>el.files.length),0)
  }else{
    const code = await codeFor(page, () => click(page, 'button', '发送验证码'), mailbox)
    await field(page, 'input[name=code]', code)
  }
  await click(page, 'button[type=submit]')
  await page.waitForSelector('.staff-user')
}
async function registerCustomer(page, origin, ready='.deposit-coins') {
  stage = '新顾客邮箱注册'
  await page.goto(origin + '/#/pages/platform/index?screen=funds')
  await click(page, '.auth-panel .text-btn', '注册新账户')
  const email = 'new-' + crypto.randomUUID() + '@browser.test'
  await field(page, '.auth-panel .field input', email)
  await field(page, '.auth-panel input[type=password]', crypto.randomBytes(20).toString('hex'))
  const code = await codeFor(page, () => click(page, '.auth-panel .email-code'), q.mailbox)
  await field(page, '.auth-panel .code-field input', code)
  const [response] = await Promise.all([reply(page, '/register'), click(page, '.auth-panel .primary')])
  assert.equal(response.status(), 200)
  await page.waitForSelector(ready)
  await page.reload()
  await page.waitForSelector(ready)
  assert.ok(signedRoutes.has('/register'))
}
const desk = (page, path) => page.evaluate(async path => (await import('/staff/api.js')).api(path), path)
const act = (page, data) => page.evaluate(async body => (await import('/staff/api.js')).act(body), data)
const control = (page, field, value) => act(page, { kind: 'user_control', target: q.uid, field, value, reason: '浏览器设备签名联调' })

async function publicKey(page, scope) {
  return page.evaluate(async scope => (await import('/shared/security/browser-device.js')).browserDevice(scope).publicKey(), scope)
}
async function capture(page, name) {
  if (!process.env.EXCHANGE_BROWSER_SCREENSHOTS) return
  fs.mkdirSync(process.env.EXCHANGE_BROWSER_SCREENSHOTS, { recursive: true })
  await page.screenshot({ path: path.join(process.env.EXCHANGE_BROWSER_SCREENSHOTS, name + '.png') })
}
async function verifyTradeChart(page, origin) {
  stage = '本站 ETH 成交与 K 线'
  await page.bringToFront()
  const network = await page.createCDPSession()
  await network.send('Network.enable')
  const snapshot = Promise.withResolvers()
  const timeout = setTimeout(() => snapshot.reject(Error('未收到本站 ETH 成交对应的 K 线快照')), 20000)
  network.on('Network.webSocketFrameReceived', ({ response }) => {
    if (response.opcode !== 1) return
    let message
    try { message = JSON.parse(response.payloadData) } catch { return }
    if (message.source === 'venue-spot' && message.symbol === 'ETHUSDT' && Array.isArray(message.rows) &&
        message.rows.some(row => Number(row[4]) === 2000 && Number(row[5]) > 0)) snapshot.resolve()
  })
  try {
    await Promise.all([snapshot.promise, page.goto(origin + '/#/pages/market/detail?symbol=ETHUSDT&source=venue-spot')])
    await page.waitForFunction(() => [...document.querySelectorAll('.chart-panel canvas')].some(canvas =>
      canvas.width > 0 && canvas.height > 0))
  } finally {
    clearTimeout(timeout)
    await network.detach()
  }
}
async function transfer(page, origin) {
  stage = '资金账户划转'
  await page.bringToFront()
  await page.goto(origin + '/#/pages/platform/index?screen=funds')
  // Let the active wallet finish mounting and ensure the tap lands on the
  // requested asset. A transient background tab can still report stale bounds.
  const coin = '.deposit-coins uni-button'
  const selected = () => page.evaluate(() => document.querySelector('.deposit-coins .on')?.innerText.trim() === 'ETH')
  await page.waitForSelector(coin, {visible:true})
  for(let i=0; i<3 && !await selected(); i++){
    await page.locator(coin + '::-p-text(ETH)').click()
    await page.evaluate(()=>new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(done))))
  }
  assert.ok(await selected(),'ETH was not selected in the wallet')
  await page.waitForSelector('.to-spot',{visible:true})
  await click(page, '.to-spot')
  await field(page, '.field input', '0.025')
  await click(page, '.btn.primary', '预览划转')
  const [response] = await Promise.all([commandReply(page, 'transfer'), click(page, '.sheet .primary', '确认划转')])
  return response
}

async function verifyHistory(page, origin) {
  stage = '交易历史筛选与逐笔交割'
  await page.goto(origin + '/#/pages/orders/index?section=spot')
  await page.waitForFunction(() => document.querySelector('.trade-record')?.innerText.includes('部分成交后撤单'))
  assert.ok(page.url().includes('screen=orders'))
  await click(page, '.open-order-receipt')
  await page.waitForFunction(id => document.querySelector('.receipt-order-id')?.innerText.includes(id), {}, q.history.partial)
  await click(page, '.sheet .chip', '查看本单成交记录')
  await page.waitForFunction(() => document.querySelector('.scope-summary')?.innerText.includes('指定委托') && document.querySelectorAll('.trade-fill-detail').length===2)
  await click(page, '.history-tabs .tab', '委托记录')
  await click(page, '.filter-button')
  await click(page, '.filter-choice', '有实际成交')
  await click(page, '.filter-choice', '今天')
  await field(page, '.ref-input input,input.ref-input', q.history.partial)
  await click(page, '.apply-actions .primary')
  await page.waitForFunction(() => document.querySelector('.scope-summary')?.innerText.includes('指定委托') &&
    document.querySelector('.trade-record')?.innerText.includes('部分成交后撤单'))
  await click(page, '.history-tabs .tab', '成交记录')
  await page.waitForFunction(() => document.querySelectorAll('.trade-record').length === 2 &&
    [...document.querySelectorAll('.trade-record')].every(r => r.innerText.includes('挂单成交')))
  assert.ok((await page.$eval('.trade-record', el => el.innerText)).includes('0.007 USDT'))
  await page.reload()
  await page.waitForFunction(() => document.querySelector('.history-tabs .on')?.innerText === '成交记录' &&
    document.querySelector('.scope-summary')?.innerText.includes('指定委托') && document.querySelectorAll('.trade-record').length === 2)
  for (const width of [320, 393, 768]) {
    await page.setViewport({width,height:840,isMobile:true,hasTouch:true})
    await page.waitForFunction(() => document.querySelectorAll('.trade-fill-detail').length === 2)
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth &&
      [...document.querySelectorAll('.record-numbers')].every(el => el.scrollWidth <= el.clientWidth+1)))
    if (width === 393) await capture(page,'账户逐笔成交与手续费')
  }
  await click(page, '.trade-fill-detail')
  await click(page, '.order-chart-review .delivery .toggle')
  await page.waitForFunction(() => document.querySelector('.delivery-body')?.innerText.includes('13.993') &&
    [...document.querySelectorAll('.chart-panel canvas')].some(c => c.width && c.height))
  await page.goBack()
  await page.waitForFunction(() => document.querySelector('.scope-summary')?.innerText.includes('指定委托') &&
    document.querySelectorAll('.trade-fill-detail').length===2)
  await page.goto(origin + '/#/pages/platform/index?screen=orders&section=executions&mode=futures&symbol=SOL')
  await page.waitForFunction(() => document.querySelector('.trade-record')?.innerText.includes('平仓盈亏 +1 USDT'))
  await click(page, '.trade-fill-detail')
  await page.waitForFunction(() => document.querySelector('.fill-settlement')?.innerText.includes('本笔平仓盈亏 1 USDT'))
  assert.ok(page.url().includes(q.history.settlement))
  await click(page,'.order-chart-review .fund-support','咨询这笔委托')
  await page.waitForFunction(id=>document.querySelector('.sheet .support-receipt')?.innerText.includes(id),{},q.history.settlement)
  for (const [route, screen] of [['funds','funds'],['margin','margin'],['p2p','p2p'],['earn','earn'],
    ['account','account'],['services','services'],['convert','convert'],['square','practice']]) {
    stage = '旧入口指向平台账户 · '+route
    await page.goto(origin + '/#/pages/' + route + '/index')
    await page.waitForFunction(screen => location.hash.includes('/pages/platform/index?') &&
      new URLSearchParams(location.hash.split('?')[1]).get('screen') === screen, {}, screen)
    if(screen==='earn')await page.waitForSelector('.earn-stack .earn-tabs')
  }
  stage = '切换练习与平台账户'
  await click(page,'.btn.primary','进入练习账户')
  await page.waitForFunction(()=>document.querySelector('.profile-btn')?.textContent.includes('模拟盘'))
  await page.goto(origin+'/#/pages/orders/index?section=futures')
  await page.waitForFunction(()=>document.querySelector('.top-tabs .on')?.innerText==='合约订单')
  await page.goto(origin+'/#/pages/account/index')
  await click(page,'.btn.primary','返回平台账户')
  await page.waitForFunction(()=>document.querySelector('.profile-btn')?.textContent.includes('平台账户'))
  console.log('Private trade filters, partial cancellation, per-fill fees, wallet delivery, close PnL and nine legacy links passed')
}
async function statements(page, origin, marker) {
  await page.browserContext().setDownloadBehavior({ policy:'allow', downloadPath:q.statementDir })
  for (const [section, kind] of [['flows','ledger'],['executions','trades']]) {
    await page.goto(origin+'/#/pages/platform/index?screen=orders&section='+section)
    await click(page,'.statement-open','导出账单')
    await page.waitForFunction(()=>document.querySelector('.generate-statement') && !document.querySelector('.generate-statement').disabled)
    if (kind==='ledger') await click(page,'.export-mail','完成后通知绑定邮箱')
    const [response]=await Promise.all([reply(page,'/statements'),click(page,'.generate-statement')])
    assert.equal(response.status(),200)
    const {item}=await response.json()
    assert.equal(item.terms.kind,kind)
    assert.equal(item.terms.notifyEmail,kind==='ledger')
    await page.waitForFunction(id=>[...document.querySelectorAll('.export-record')].some(e=>e.innerText.includes(id) && e.querySelector('.save-statement')),{},item.id)
    await click(page,'.export-record[data-report-id="'+item.id+'"] .save-statement','保存 CSV')
    await page.waitForFunction(()=>document.querySelector('.export-feedback')?.innerText.includes('浏览器下载'))
    const file=path.join(q.statementDir,item.filename)
    for(let i=0;!fs.existsSync(file)&&i<80;i++)await delay(100)
    assert.ok(fs.existsSync(file),'browser wrote the statement')
    if (kind==='ledger') {
      let body
      for(let i=0;i<60 && !body;i++){
        for(const name of fs.readdirSync(q.mailbox).filter(n=>n.endsWith('.eml'))){
          const letter=fs.readFileSync(path.join(q.mailbox,name),'utf8')
          if(letter.includes('Subject: Account statement ready') && letter.includes(item.id)){
            body=letter.split(/\r?\n\r?\n/)[1];break
          }
        }
        if(!body)await delay(120)
      }
      assert.equal(body?.split(/\r?\n/)[0],'交易所 Pro · 邮件防钓鱼码 '+marker)
    }
    if(kind==='trades')await capture(page,'导出账单记录')
    await click(page,'.sheet .icon-btn[aria-label="关闭"]')
  }
}

async function supportFlow(page, agent) {
  stage = '划转凭证与客服往返'
  await click(page, '.fund-support', '咨询刚完成的划转')
  await field(page, '.support-note textarea,textarea.support-note', '请核对我刚完成的 ETH 划转')
  const [response] = await Promise.all([commandReply(page, 'ticket'), click(page, '.submit-support-case')])
  assert.equal(response.status(), 200)
  const { id } = await response.json()
  await act(agent, { kind: 'claim_ticket', id })
  const thread = await desk(agent, '/tickets/' + id + '/messages')
  assert.equal(thread.caseReceipt.current.amount, '0.025')
  assert.equal(thread.agentName, '客服坐席')
  await act(agent, { kind: 'message', id, body: '已核对本次划转及现货到账记录' })
  await page.waitForFunction(() => document.body.innerText.includes('已核对本次划转及现货到账记录'))
  assert.ok((await page.$eval('.room-head', e => e.innerText)).includes(thread.agentName))
  await field(page, '.composer input,.composer textarea', '我已看到账本回执')
  const [sent] = await Promise.all([commandReply(page, 'message'), click(page, '.composer .primary', '发送')])
  assert.equal(sent.status(), 200)
  assert.ok((await desk(agent, '/tickets/' + id + '/messages')).messages.some(m => m.body === '我已看到账本回执'))
  await page.waitForFunction(() =>
    !document.querySelector('.composer input')?.value &&
    ![...document.querySelectorAll('.uni-toast,.toast-msg')].some(el => el.getBoundingClientRect().width))
  await capture(page, '浏览器签名客服回执')
}

async function staffStatementHistory(page) {
  stage = '管理员核对顾客导出记录'
  await click(page, '[data-section="users"]')
  await field(page, 'input[type=search]', q.uid)
  const results = page.waitForResponse(response => {
    const url = new URL(response.url())
    return url.pathname === '/api/staff/users' && url.searchParams.get('q') === q.uid
  })
  await click(page, '.toolbar button[type=submit]', '搜索')
  assert.deepEqual((await (await results).json()).map(row => row.id), [q.uid])
  await click(page, 'tbody button', '导出账单')
  await page.waitForFunction(() => document.querySelectorAll('dialog[open] .statement-detail').length === 2)
  const summaries = await page.$$eval('dialog[open] .statement-detail', items => items.map(row => {
    row.open = true
    return row.textContent
  }))
  assert.ok(summaries.some(text => text.includes('成交明细') && text.includes('4 条')))
  assert.ok(summaries.some(text => text.includes('资产流水') && text.includes('17 条')))
  assert.equal(await page.$('dialog[open] a[download],dialog[open] .save-statement'), null)
  await capture(page, '工作台顾客账单导出记录')
  await click(page, 'dialog[open] button', '关闭')
}

async function proceedsEscrow(browser,admin,origin) {
  const context=await browser.createBrowserContext()
  try {
    const page=await context.newPage()
    await page.setViewport({width:394,height:850,isMobile:true,hasTouch:true})
    await customerLogin(page,origin,q.proceeds)
    stage='H5 现货买单锁定成交所得'
    await page.goto(origin+'/#/pages/main/main')
    await click(page,'.bottomitem','交易')
    await field(page,'.primary-order-price input','2000')
    await field(page,'.primary-order-quantity input','0.1')
    await click(page,'.follow-switch')
    await field(page,'.input-takeProfit-price input','2200')
    await field(page,'.input-stopLoss-trigger input','1900')
    await field(page,'.input-stopLoss-price input','1850')
    await click(page,'.btn.buy','买入 ETH')
    const [ack]=await Promise.all([commandReply(page,'spot_order_list'),click(page,'.sheet .btn.primary','确认提交')])
    const data=await ack.json()
    assert.equal(data.followUp.proceeds.held,'0.03996')
    await click(page,'.follow-status .chip','查看本组委托')
    await page.waitForFunction(()=>document.querySelector('.proceeds')?.innerText.includes('0.03996 ETH'))
    stage='H5 按币种批量撤单'
    await page.goto(origin+'/#/pages/platform/index?screen=cancelOrders&mode=spot&symbol=ETH')
    await page.waitForFunction(()=>document.querySelector('.bulk-review')?.innerText.includes('0.03996 ETH') &&
      document.querySelector('.bulk-review')?.innerText.includes('120 USDT'))
    await click(page,'.confirm-bulk','确认批量撤单')
    await page.waitForFunction(()=>document.querySelector('.bulk-item')?.innerText.includes('成交所得退回 0.03996 ETH'))
    stage='管理端核对组合委托'
    await click(admin,'nav button, nav a','交易与资金')
    await click(admin,'button','成交后止盈止损')
    await admin.waitForFunction(()=>[...document.querySelectorAll('tbody tr')].some(el=>el.innerText.includes('锁定成交所得') &&
      el.innerText.includes('退回 0.03996 ETH')))
    await capture(admin,'工作台-OPOCO成交所得退回')
    await click(admin,'.spot-list-table button','查看明细')
    await admin.waitForFunction(()=>document.querySelector('.list-receipt dl')?.innerText.includes('主单号') &&
      document.querySelector('.list-receipt dl')?.innerText.includes('退回 0.03996 ETH'))
    await click(admin,'.list-receipt button','关闭')
    console.log('Signed H5 entry reserved 0.03996 ETH, bulk cancellation returned both assets, and staff verified the OPOCO receipt')
    stage='H5 两侧独立减量'
    await page.goto(origin+'/#/pages/main/main');await click(page,'.bottomitem','交易')
    await field(page,'.primary-order-price input','1980');await field(page,'.primary-order-quantity input','.08')
    if(!await page.$('.follow-editor'))await click(page,'.follow-switch')
    await field(page,'.input-takeProfit-price input','2200');await field(page,'.input-stopLoss-trigger input','1900');await field(page,'.input-stopLoss-price input','1850')
    await click(page,'.follow-editor .chip','指定数量');await field(page,'.follow-quantity input','.04')
    await click(page,'.btn.buy','买入 ETH')
    const [fixed]=await Promise.all([commandReply(page,'spot_order_list'),click(page,'.sheet .btn.primary','确认提交')])
    const working=(await fixed.json()).id;assert(working);fs.writeFileSync(path.join(q.listMatches,'fixed-placed'),'')
    await click(page,'.follow-status .chip','查看本组委托')
    await page.waitForFunction(()=>document.querySelector('.order-lists .list-record')?.innerText.includes('主单成交 0.02 / 0.08'))
    await click(page,'.list-resize-entry','调整组合数量');await click(page,'.list-resize .chip','后续数量')
    async function reduce(amount){
      await field(page,'.list-size-input input',amount);await click(page,'.list-size-review','核对减量')
      const [reply]=await Promise.all([commandReply(page,'reduce_spot_list'),click(page,'.list-size-confirm','确认减量')]);return reply.json()
    }
    const pending=await reduce('.025');assert.equal(pending.released,'0');assert.equal(pending.before.pendingQuantity,'0.04')
    await click(page,'.list-resize .chip','继续调整');await click(page,'.list-resize .chip','主单余量')
    const size=await reduce('.03');assert.equal(size.released,'59.4');assert.equal(size.before.filled,'0.02')
    await page.waitForFunction(()=>document.querySelector('.list-resize')?.innerText.includes('数量调整已受理'))
    await capture(page,'H5-组合主单及后续独立减量')
    await page.click('.sheet[aria-label="组合委托数量"] > .sheet-head [aria-label="关闭"]');fs.writeFileSync(path.join(q.listMatches,'fixed-resized'),'')
    await page.waitForFunction(()=>document.querySelector('.order-lists .list-record')?.innerText.includes('启用时核算 0.025'))
    fs.writeFileSync(path.join(q.listMatches,'fixed-armed'),'')
    await page.waitForFunction(()=>document.querySelector('.order-lists .list-record')?.innerText.includes('后续成交 0.025 ETH'))
    await click(admin,'button','刷新');await admin.waitForFunction(()=>document.querySelector('.spot-list-table tbody tr')?.innerText.includes('指定 0.025'))
    await click(admin,'.spot-list-table button','查看明细');await click(admin,'.list-receipt button','数量调整记录')
    await admin.waitForFunction(()=>document.querySelector('.list-receipt')?.innerText.includes('59.4 USDT') && document.querySelector('.list-receipt')?.innerText.includes('0.04 → 0.025 ETH'))
    await capture(admin,'工作台-组合减量与解冻流水');await click(admin,'.list-receipt button','关闭')
    stage='从钱包流水核对单笔组合减量'
    await page.goto(origin+'/#/pages/platform/index?screen=orders&section=flows')
    await click(page,'.journal-entry','流水 #'+size.movement+' ·')
    await click(page,'.list-flow-proof','查看组合减量回执')
    await page.waitForFunction(()=>document.querySelector('.list-flow')?.innerText.includes('0.06 → 0.03 ETH') && document.querySelector('.list-flow')?.innerText.includes('59.4 USDT'))
    await capture(page,'H5-钱包解冻与组合回执')
    await click(page,'.list-flow .text-btn','查看本组委托')
    await page.waitForFunction(id=>document.querySelector('.order-lists .list-record')?.innerText.includes(id),{},working)
    console.log('Signed H5 reduced a fixed pending OCO from 0.04 to 0.025 ETH, refunded 59.4 USDT on a working cut, and staff reconciled both revisions after a genuine 0.025 ETH sale.')
  } finally {await context.close()}
}

async function setMailCode(page, origin, staff) {
  stage = staff ? '工作人员设置邮件防钓鱼码' : '顾客设置邮件防钓鱼码'
  if (staff) await click(page,'.topbar button','邮件防钓鱼码')
  else {
    await page.goto(origin + '/#/pages/platform/index?screen=security')
    await click(page,'.open-mail-code','设置邮件防钓鱼码')
  }
  const form = staff ? 'dialog[open]' : '.mail-code-panel'
  const candidate = (staff ? 'Op_' : 'Ui_') + crypto.randomBytes(2).toString('hex') + '4'
  const valueField = staff ? '[name=mailMarker]' : '.mail-code-value input'
  const emailField = staff ? '[name=mailProof]' : '.mail-code-otp input'
  const send = staff ? 'button' : '.mail-code-send'
  const confirm = staff ? 'button' : '.mail-code-confirm'
  await field(page,form+' '+valueField,candidate)
  const [issued] = await Promise.all([reply(page,'/auth/mail-code/challenge'),click(page,form+' '+send,'发送验证码')])
  assert.equal(issued.status(),200)
  const {challenge}=await issued.json()
  const text=fs.readFileSync(path.join(q.mailbox,challenge+'.eml'),'utf8')
  assert.ok(!text.includes(candidate))
  await field(page,form+' '+emailField,text.match(/验证码 (\d{8})/)[1])
  const [accepted]=await Promise.all([reply(page,'/auth/mail-code/confirm'),click(page,form+' '+confirm,'确认启用')])
  const result=await accepted.json()
  assert.equal(accepted.status(),200)
  assert.equal(result.mailCode.revision,1)
  assert.ok(!JSON.stringify(result).includes(candidate))
  await page.waitForFunction(selector=>!document.querySelector(selector),{},form)
  if (!staff) {
    await page.waitForFunction(()=>document.querySelector('.open-mail-code')?.innerText.includes('管理邮件防钓鱼码'))
    await capture(page,'顾客账户邮件防钓鱼码')
  }
  assert.equal(await page.evaluate(marker=>[localStorage,sessionStorage].some(
    storage=>Object.values(storage).some(value=>String(value).includes(marker))),candidate),false)
  return candidate
}
async function photo(page, origin) {
  stage = 'C2C 相册原图'
  await page.goto(origin + '/#/pages/platform/index?screen=p2p&mode=paymentMethods')
  await click(page, '.add-payee')
  await click(page, '.sheet .chip', '微信')
  const picker = page.waitForFileChooser(), scanned = reply(page, '/c2c/payment-methods/scan/wechat')
  await click(page, '.upload-payee-qr')
  await (await picker).accept([q.picture])
  const response = await scanned
  assert.equal(response.status(), 200)
  assert.equal((await response.json()).qr, 'wxp://BrowserDeviceQA')
  await page.waitForSelector('.sheet .qr img')
}

async function run() {
  const server = tlsBridge()
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const origin = 'https://127.0.0.1:' + server.address().port
  const certificate = new crypto.X509Certificate(fs.readFileSync(q.cert))
  const pin = crypto.createHash('sha256').update(certificate.publicKey.export({ type: 'spki', format: 'der' })).digest('base64')
  let browser
  try {
    browser = await puppeteer.launch({
      headless: true, executablePath: process.env.EXCHANGE_CHROME_BIN || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
      args: ['--no-proxy-server', '--ignore-certificate-errors-spki-list=' + pin, '--host-resolver-rules=MAP exchange-lan.test 127.0.0.1']
    })
    if(q.flow==='outbound')
      return await require('./outbound_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='photos')
      return await require('./photo_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='invite')
      return await require('./invite_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes,codeFor})
    if(q.flow==='target')
      return await require('./target_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='portfolio')
      return await require('./portfolio_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='deposit-check')
      return await require('./deposit_check_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='spot-gtd')
      return await require('./spot_deadline_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='exposure')
      return await require('./exposure_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='spot-basis')
      return await require('./spot_basis_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='fee-costs')
      return await require('./fee_cost_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='exit-review')
      return await require('./exit_review_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='exit-targets')
      return await require('./exit_target_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='exit-ladder')
      return await require('./exit_ladder_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='transfer-batch')
      return await require('./transfer_batch_clients.cjs')({q,browser,origin,field,click,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='support-quality')
      return await require('./support_quality_clients.cjs')({q,browser,origin,field,click,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='source-review')
      return await require('./source_review_clients.cjs')({q,browser,origin,field,click,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='dual-reference')
      return await require('./dual_reference_clients.cjs')({q,browser,origin,click,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='funding-cover')
      return await require('./funding_cover_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='calculator')
      return await require('./calculator_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,capture,signedRoutes})
    if(q.flow==='wallet-repay')
      return await require('./wallet_repay_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='launchpool')
      return await require('./launchpool_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,codeFor,capture,signedRoutes})
    if(q.flow==='group_reduce')
      return await require('./group_reduce_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='iceberg')
      return await require('./iceberg_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='scaled')
      return await require('./scaled_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='grid')
      return await require('./grid_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='twap')
      return await require('./twap_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='cooling')
      return await require('./cooling_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='pnl')
      return await require('./pnl_clients.cjs')({q,browser,origin,field,click,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='small')
      return await require('./small_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='reversal')
      return await require('./reversal_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='vip')
      return await require('./vip_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='margin-exit')
      return await require('./exit_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='earn')
      return await require('./earn_clients.cjs')({q,browser,origin,field,click,reply,commandReply,registerCustomer,deskLogin,capture,signedRoutes})
    if(q.flow==='account-notices')
      return await require('./notices_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if (q.flow === 'wallet-pay')
      return await require('./wallet_pay_clients.cjs')({q,browser,origin,field,click,reply,commandReply,registerCustomer,deskLogin,capture,signedRoutes})
    if(q.flow==='xlan-drop')
      return await require('./drop_clients.cjs')({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,codeFor,capture,signedRoutes})
    if(q.flow==='position-guard')
      return await require('./guard_clients.cjs')({q,browser,origin,field,click,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='leverage-batch')
      return await require('./leverage_batch_clients.cjs')({q,browser,origin,field,click,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if(q.flow==='position-leverage')
      return await require('./leverage_clients.cjs')({q,browser,origin,field,click,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if (q.flow === 'sandbox-perp') {
      const page=await browser.newPage()
      await page.setViewport({width:390,height:850,isMobile:true,hasTouch:true})
      page.setDefaultTimeout(16500)
      await customerLogin(page,origin)
      stage='隔离交易币领取与现货划转'
      const [bundle]=await Promise.all([commandReply(page,'sandbox_trade_assets'),click(page,'.bundle-grant')])
      assert.equal(bundle.status(),200)
      const assets=await bundle.json()
      assert.deepEqual(assets.assets.map(x=>x.amount),['0.01','0.5','2','10'])
      await page.waitForFunction(()=>document.querySelectorAll('.bundle-move').length===4)
      await page.waitForFunction(()=>![...document.querySelectorAll('.uni-toast,.toast-msg')].some(n=>n.getBoundingClientRect().width))
      for(const width of [320,360,430,390]){
        await page.setViewport({width,height:895,isMobile:true,hasTouch:true})
        await page.evaluate(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r))))
        assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1 &&
            [...document.querySelectorAll('.bundle-coin')].every(e=>e.scrollWidth<=e.clientWidth+1)))
      }
      await capture(page,'逐仓结算-四币联调钱包')
      await click(page,'.bundle-move')
      await page.waitForFunction(()=>document.body.innerText.includes('可用 0.01 BTC'))
      await field(page,'.form-row .field input','0.002')
      await click(page,'.btn.primary','预览划转')
      const [moved]=await Promise.all([commandReply(page,'transfer'),click(page,'.sheet .primary','确认划转')])
      assert.equal(moved.status(),200)
      await page.waitForFunction(()=>document.body.innerText.includes('可用 0.008 BTC'))
      await click(page,'.tabs .tab','联调余额')
      await page.waitForFunction(()=>document.querySelector('.bundle-coin')?.innerText.includes('0.008'))
      stage='领取隔离余额和合约划转'
      const [claimed]=await Promise.all([commandReply(page,'sandbox_fund'),click(page,'.sandbox-wallet .btn','领取测试余额')])
      assert.equal(claimed.status(),200)
      await click(page,'.sandbox-transfer')
      await field(page,'.field input','200')
      await click(page,'.btn.primary','预览划转')
      const [sent]=await Promise.all([commandReply(page,'transfer'),click(page,'.sheet .primary','确认划转')])
      assert.equal(sent.status(),200)
      await click(page,'.open-futures')
      stage='隔离合约行情'
      await page.waitForFunction(()=>document.querySelector('.sandbox-quote')?.innerText.includes('Bitget') && document.querySelector('.sandbox-quote')?.innerText.includes('同一采样'))
      assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1),true)
      await page.waitForFunction(()=>![...document.querySelectorAll('.uni-toast,.toast-msg')].some(el=>el.getBoundingClientRect().width))
      await page.waitForFunction(()=>{
        const numbers=[...document.querySelectorAll('.reference-prices.dual .reference-number')]
        return numbers.length===2 && Math.abs(numbers[0].getBoundingClientRect().top-numbers[1].getBoundingClientRect().top)<1
      })
      await capture(page,'H5-隔离合约行情')
      stage='管理员独立领取测试币'
      const staff=await browser.newPage()
      await staff.setViewport({width:1460,height:970})
      await deskLogin(staff,origin,q.admin,q.mailbox)
      await click(staff,'.bundle-grant')
      const [approved]=await Promise.all([commandReply(staff,'sandbox_trade_assets'),click(staff,'dialog button','确认领取')])
      assert.equal(approved.status(),200)
      await staff.waitForSelector('.bundle-issued')
      await click(staff,'button','从管理员资金账户注资')
      await staff.select('dialog select[name=asset]','ETH')
      await field(staff,'dialog input[name=quantity]','0.2')
      const [pooled]=await Promise.all([commandReply(staff,'fund_pool'),click(staff,'dialog button','确认注资')])
      assert.equal(pooled.status(),200)
      await staff.waitForFunction(()=>document.body.innerText.includes('0.2 ETH 可出借'))
      console.log('Sandbox BTC transfer, USDT perpetual feed and staff ETH lending inventory verified')
      return
    }
    if(q.flow==='disconnect')
      return await require('./disconnect_clients.cjs')({q,browser,origin,field,click,commandReply,customerLogin,deskLogin,capture,signedRoutes})
    if (q.flow === 'xlan')
      return await require('./xlan_clients.cjs')({q, browser, origin, field, click, commandReply, customerLogin, deskLogin, capture, signedRoutes})
    if (q.flow === 'c2c-ad-notes')
      return await require('./c2c_ad_notes_clients.cjs')({q, browser, origin, field, click, commandReply, customerLogin, deskLogin})
    const customerContext = await browser.createBrowserContext(), otherContext = await browser.createBrowserContext()
    const page = await customerContext.newPage(), sibling = await customerContext.newPage()
    await page.setViewport({ width: 394, height: 850, isMobile: true, hasTouch: true })
    await Promise.all([page, sibling].map(p => p.goto(origin + '/api/health')))
    const keys = await Promise.all([page, sibling].map(p => publicKey(p, 'customer:/api')))
    assert.equal(keys[0], keys[1])
    await customerLogin(page, origin)
    const envelope = await page.evaluate(slot => localStorage.getItem(slot), customerSlot)
    assert.equal(envelope.length, 137)
    assert.equal(await page.evaluate(() => localStorage.getItem('exchange.platform.session.v2./api')), null)
    await sibling.goto(origin + '/#/pages/platform/index?screen=funds')
    await sibling.waitForSelector('.deposit-coins')
    assert.ok(signedRoutes.has('/me'))
    assert.ok(await sibling.evaluate(() => document.querySelector('meta[http-equiv="Content-Security-Policy"]')
      ?.content.includes("script-src 'self'")))
    await verifyTradeChart(sibling, origin)
    await verifyHistory(sibling, origin)
    const marker=await setMailCode(sibling,origin,false)
    await statements(sibling,origin,marker)
    console.log('Customer email binding, encrypted reload, concurrent tabs and a chart of a settled 0.01 ETH trade passed')

    const admin = await customerContext.newPage(), agent = await otherContext.newPage()
    await deskLogin(admin, origin, q.admin, q.mailbox)
    await click(admin,'[data-section=convert]')
    await admin.waitForFunction(()=>document.body.innerText.includes('本账户兑换库存'))
    assert.equal(await admin.$('.stock-test-assets,.stock-test-funds,.stock-claimed'),null)
    assert.ok(await admin.evaluate(()=>document.body.innerText.includes('核对链上入金')))
    await click(admin,'button','小额兑换')
    await admin.waitForSelector('.small-records',{visible:true})
    console.log('Main inventory page and receipt filter verified without sandbox controls')
    assert.notEqual(await setMailCode(admin,origin,true),marker)
    assert.notEqual(await publicKey(admin, 'staff:/api'), keys[0])
    assert.equal(await admin.evaluate(async box =>
      (await import('/shared/security/browser-device.js')).browserDevice('staff:/api').open(box), envelope), '')
    await deskLogin(agent, origin, q.support, q.mailbox)
    assert.equal((await desk(admin, '/auth/security')).deviceSignature, true)
    assert.equal((await desk(agent, '/auth/security')).deviceSignature, true)
    redirectRead = true
    await assert.rejects(desk(admin, '/auth/security'), /未能连接平台服务/)
    assert.equal(redirectFollowed, false)
    assert.equal(await admin.evaluate(slot => sessionStorage.getItem(slot).length, staffSlot), 137)
    assert.equal(await admin.evaluate(() => sessionStorage.getItem('exchange.staff.token')), null)
    await admin.reload()
    await admin.waitForSelector('.staff-user')
    assert.ok((await desk(admin, '/staff/overview')).totals)
    await staffStatementHistory(admin)
    await proceedsEscrow(browser,admin,origin)
    await assert.rejects(control(agent, 'frozen', true))
    await control(admin, 'frozen', true)
    assert.equal((await transfer(page, origin)).status(), 403)
    await control(admin, 'frozen', false)
    await page.reload()
    expireNextTransfer = true
    assert.equal((await transfer(page, origin)).status(), 200)
    assert.ok(retriedTransfer)
    console.log('Administrator freeze/unfreeze, refused transfer and 0.025 ETH transfer with renewed proof and original request ID passed')
    await supportFlow(page, agent)
    await photo(page, origin)
    assert.ok(signedRoutes.has('/c2c/payment-methods/scan/wechat'))
    assert.ok(signedRoutes.has('/account/stream/authorize'))
    console.log('Signed C2C image, private WebSocket authorization and two-way receipt support passed')

    const replacement = await otherContext.newPage()
    await replacement.goto(origin + '/api/health')
    await replacement.evaluate(([slot, value]) => localStorage.setItem(slot, value), [customerSlot, envelope])
    await replacement.goto(origin + '/#/pages/platform/index?screen=funds')
    await replacement.waitForSelector('.auth-panel input[type=password]')
    assert.equal(await replacement.evaluate(slot => localStorage.getItem(slot), customerSlot), null)
    assert.notEqual(await publicKey(replacement, 'customer:/api'), keys[0])
    await customerLogin(replacement, origin)
    await page.goto(origin + '/#/pages/platform/index?screen=funds')
    await page.reload()
    await page.waitForSelector('.auth-panel input[type=password]')
    await control(admin, 'banned', true)
    await replacement.reload()
    await replacement.waitForSelector('.auth-panel input[type=password]')
    await control(admin, 'banned', false)
    console.log('Copied ciphertext, second-profile email approval, original-session revocation and admin ban passed')
    stage='工作台验证器绑定、动态码登录与解除'
    await require('./authenticator_staff_flow.cjs')(admin,q.admin,q.mailbox,{field,click,codeFor})

    const restricted = await (await browser.createBrowserContext()).newPage()
    await restricted.evaluateOnNewDocument(() => Object.defineProperty(window, 'indexedDB', { value: undefined }))
    let passwordRequests = 0
    restricted.on('request', req => { if (new URL(req.url()).pathname === '/api/login') passwordRequests++ })
    await restricted.goto(origin + '/#/pages/platform/index?screen=account')
    await field(restricted, '.auth-panel .field input', q.customer.email)
    await field(restricted, '.auth-panel input[type=password]', q.customer.password)
    await click(restricted, '.auth-panel .primary', '登录')
    await restricted.waitForFunction(() => document.body.innerText.includes('IndexedDB'))
    assert.equal(passwordRequests, 0)
    const newCustomer = await (await browser.createBrowserContext()).newPage()
    await registerCustomer(newCustomer, origin)
    console.log('Browser email registration, encrypted first session and storage-denied sign-in passed')

    const plain = await browser.newPage()
    const submitted = []
    plain.on('request', r => {
      if (r.method() === 'POST' && new URL(r.url()).pathname.startsWith('/api/')) submitted.push(r.url())
    })
    await plain.goto(q.base.replace('127.0.0.1','exchange-lan.test') + '/#/pages/platform/index?screen=funds')
    await plain.waitForFunction(() => document.body.innerText.includes('此服务要求设备签名'))
    assert.equal(await plain.$('input[type=password]'), null)
    await plain.goto(q.base + '/staff/')
    await plain.waitForFunction(() => document.body.innerText.includes('HTTPS'))
    assert.equal(await plain.$('input[type=password]'), null)
    assert.equal(submitted.length, 0)
    const lan = q.lan.replace('127.0.0.1', 'exchange-lan.test')
    await deskLogin(plain, lan, q.lanSupport, q.lanMailbox)
    assert.equal(await plain.evaluate(() => isSecureContext), false)
    assert.equal((await desk(plain, '/auth/security')).deviceSignature, false)
    console.log('Release HTTP customer and staff pages withheld credentials, with zero API submissions; explicit LAN sign-in passed')
  } catch (error) {
    console.error('Browser verification stage', stage)
    if (browser && process.env.EXCHANGE_BROWSER_TRACE) {
      for (const p of await browser.pages()) {
        const state = await p.evaluate(() => ({
          path: location.pathname + location.hash.split('&')[0], title: document.title,
          fields: [...document.querySelectorAll('.auth-panel input')].map(el => [el.type, el.value.length]),
          status: [...document.querySelectorAll('.auth-message,.form-error,.warning-text,[role="alert"]')].map(el => el.innerText).join(' ').slice(0,160)
        })).catch(() => null)
        console.log(state)
      }
    }
    throw error
  } finally {
    // Some Chrome helpers inherit the child pipes. Release our test-side
    // descriptors once the browser has closed, before the Python ledger checks.
    const child = browser?.process()
    if (browser) await browser.close()
    if (['deposit-check','spot-gtd','exposure','spot-basis','fee-costs','exit-review','exit-targets','exit-ladder','xlan','disconnect','wallet-repay','calculator','funding-cover','dual-reference','support-quality','transfer-batch','source-review','leverage-batch'].includes(q.flow)) {
      for (const stream of child?.stdio || []) stream?.destroy()
    }
    await new Promise(resolve => server.close(resolve))
  }
}
run().catch(error => { console.error(error); process.exitCode = 1 })
