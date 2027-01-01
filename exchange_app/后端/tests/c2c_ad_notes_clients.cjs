const assert = require('node:assert/strict')
const fs = require('node:fs')
const path = require('node:path')
const {openApp} = require('./android_app_client.cjs')

module.exports = async function ({q, browser, origin, field, click, commandReply, customerLogin, deskLogin}) {
  const sellerContext = await browser.createBrowserContext()
  const merchant = await sellerContext.newPage()
  await merchant.setViewport({width: 410, height: 844, isMobile: true, hasTouch: true})
  await customerLogin(merchant, origin, q.merchant)
  await merchant.goto(origin + '/#/pages/platform/index?screen=p2p')
  await click(merchant, '.tab', 'U 商中心')
  await click(merchant, '.merchant-ads .primary', '发布广告')
  const adInput = label => '.ad-editor [aria-label="' + label + '"] input,.ad-editor input[aria-label="' + label + '"]'
  const adTextarea = label => '.ad-notes [aria-label="' + label + '"] textarea,.ad-notes textarea[aria-label="' + label + '"]'
  for (const [label, value] of [['单价 CNY', '7'], ['可用数量 USDT', '20'], ['单笔最少 USDT', '1'], ['单笔最多 USDT', '10'], ['银行卡收款说明', '隔离收款资料']])
    await field(merchant, adInput(label), value)
  await click(merchant, '.ad-notes .text-btn')
  await field(merchant, adTextarea('公开交易条款'), q.remarks)
  await field(merchant, adTextarea('下单自动回复'), q.greeting)
  const published = commandReply(merchant, 'c2c_publish_ad')
  await click(merchant, '.ad-editor .primary', '确认发布')
  assert.equal((await published).status(), 200)
  await merchant.waitForSelector('.merchant-ads .ad-card')
  console.log('商家在 HTTPS 顾客端发布了带条款和自动回复的卖单')

  async function webTaker() {
    const ctx=await browser.createBrowserContext()
    const page=await ctx.newPage()
    await page.setViewport({width:380,height:840,isMobile:true,hasTouch:true})
    page.setDefaultTimeout(15000)
    return {
      page,
      login:async()=>{
        await customerLogin(page,origin,q.credentials)
        await page.goto(origin+'/#/pages/platform/index?screen=services')
      },
      tap:(s,t)=>click(page,s,t),
      wait:(fn,...args)=>page.waitForFunction(fn,{},...args),
      select:s=>page.waitForSelector(s,{visible:true}),
      input:(s,v)=>field(page,s,v),
      shot:name=>q.screens?page.screenshot({path:path.join(q.screens,name.replace('2206123SC','H5')+'.png')}):null,
      close:()=>ctx.close()
    }
  }
  const phone = q.serial ? await openApp(q) : await webTaker()
  const {tap, wait, select, input, shot} = phone
  let stage = '买方登录', order
  try {
    await phone.login()
    if(q.serial) await tap('.secondary-bar [aria-label="返回"]')
    await select('.service-grid,.shortcuts')
    if (!await phone.page.$('.service-grid')) {
      await tap('.section-head .text-btn', '全部服务')
      await select('.service-grid')
    }
    stage = '打开大厅交易条款'
    await tap('.service-grid :is(uni-button,button)', '买币')
    await tap('.tab', '买入')
    await select('.c2c-offer .merchant-remarks')
    await tap('.c2c-offer .disclosure')
    await wait(t => document.querySelector('.c2c-offer .remarks-text')?.innerText === t, q.remarks)
    stage = '核对并提交自选广告报价'
    await tap('.c2c-offer .buy', '买入')
    await select('.offer-ticket')
    await tap('.offer-ticket .chip', '按数量')
    await input('.offer-ticket .offer-amount input,.offer-ticket input.offer-amount', '2')
    await wait(t => document.querySelector('.offer-ticket .remarks-text')?.innerText === t, q.remarks)
    assert(!await phone.page.$eval('.offer-ticket', (el, text) => el.innerText.includes(text), q.greeting))
    await shot('2206123SC-C2C下单前交易条款')
    await tap('.offer-ticket .primary', '确认下单')
    await wait(() => !document.querySelector('.offer-ticket'))
    stage = '打开订单聊天和回复'
    await tap('.open-order-inbox', '订单消息')
    await select('.inbox-item')
    await tap('.inbox-item')
    await select('.order-chat')
    await wait(t => document.querySelector('.order-chat .bubble')?.innerText === t, q.greeting)
    assert((await phone.page.$eval('.order-chat', el => el.innerText)).includes('商家自动回复'))
    order = (await phone.page.$eval('.order-chat', el => el.innerText)).match(/[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}/)[0]
    await input('.order-chat textarea', 'OK')
    await tap('.order-chat .compose .btn', '发送')
    await wait(() => Array.from(document.querySelectorAll('.order-chat .bubble')).some(el => el.innerText === 'OK'))
    await shot('2206123SC-C2C订单自动回复')
  } catch (error) {
    if (phone.page) {
      await shot('notes-device-diagnostic')
      console.error('买方阶段', stage, String(await phone.page.title()))
    }
    throw error
  } finally {
    await phone.close()
  }
  await click(merchant, '.open-order-inbox', '订单消息')
  await click(merchant, '.inbox-item', 'OK')
  await merchant.waitForFunction(t => [...document.querySelectorAll('.order-chat .bubble')].map(el => el.innerText).join('|') === t + '|OK', {}, q.greeting)
  await click(merchant, '.sheet[aria-label="订单聊天"] .sheet-head [aria-label="关闭"]')
  await click(merchant, '.tab', 'U 商中心')
  await click(merchant, '.merchant-ads .ad-card .chip', '编辑')
  await field(merchant, adTextarea('公开交易条款'), '第二版公开条款')
  const edited = commandReply(merchant, 'c2c_edit_ad')
  await click(merchant, '.ad-editor .primary', '保存修改')
  assert.equal((await edited).status(), 200)
  const adminContext = await browser.createBrowserContext()
  const admin = await adminContext.newPage()
  await deskLogin(admin, origin, q.admin, q.mailbox)
  await click(admin, 'button', 'C2C 订单')
  await field(admin, 'input[placeholder="输入完整 C2C 订单号"]', order)
  await click(admin, 'button', '查订单号')
  await admin.waitForFunction(t => document.querySelector('dialog[open]')?.innerText.includes(t), {}, q.remarks.split('\n')[0])
  const visible = await admin.$eval('dialog[open]', el => el.innerText)
  assert(!visible.includes('第二版公开条款') && !visible.includes(q.greeting))
  if (q.screens) await admin.screenshot({path:path.join(q.screens,'管理端-C2C成交原版交易条款.png')})
  fs.writeFileSync(q.result, JSON.stringify({order}))
  console.log('买方核对下单和双向聊天，商家改版后，管理员查看了成交时的原文')
}
