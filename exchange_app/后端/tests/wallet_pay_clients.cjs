const fs=require('node:fs')
const path=require('node:path')
const assert=require('node:assert/strict')

module.exports=async function({q,browser,origin,field,click,reply,commandReply,registerCustomer,deskLogin,capture,signedRoutes}){
  let stage='开户',active
  const errors=[]
  const view=(page,width=390)=>page.setViewport({width,height:width<600?844:920,isMobile:width<600,hasTouch:width<600})
  const client=async(width)=>{
    const ctx=await browser.createBrowserContext(),p=await ctx.newPage()
    await view(p,width)
    p.on('pageerror',e=>errors.push(e.message.slice(0,130)))
    p.setDefaultTimeout(20000)
    return p
  }
  const wait=(p,s,t)=>p.waitForFunction((s,t)=>document.querySelector(s)?.innerText.includes(t),{},s,t)
  const settled=async p=>{
    await new Promise(done=>setTimeout(done,420))
    await p.waitForFunction(()=>![...document.querySelectorAll('.uni-toast,.toast-msg,uni-toast')].some(e=>e.getBoundingClientRect().width))
  }
  async function layout(p){
    for(const width of [320,360,430,390]){
      await view(p,width)
      await new Promise(done=>setTimeout(done,120))
      assert.ok(await p.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1 &&
        Array.from(document.querySelectorAll('.pay .panel,.pay .line,.pay .field')).every(el=>el.scrollWidth<=el.clientWidth+1)),stage+' '+width)
    }
  }
  const seller=await client(),buyer=await client()
  try {
    active=seller
    await registerCustomer(seller,origin,'.sandbox-wallet')
    await click(seller,'.wallet-pay')
    await field(seller,'.receive-amount input','12.3456789')
    stage='收款码'
    const [picture]=await Promise.all([seller.waitForResponse(r=>r.url().includes('/api/wallets/pay/qr?')),click(seller,'.create-code')])
    assert.equal(picture.status(),200)
    const qr=await picture.json(),id=qr.terms.id
    fs.writeFileSync(q.png,Buffer.from(qr.base64,'base64'))
    await seller.waitForSelector('.pay-qr')
    await layout(seller)
    await capture(seller,'站内收付-收款码')
    stage='付款注册'
    active=buyer
    await registerCustomer(buyer,origin,'.sandbox-wallet')
    const [granted]=await Promise.all([commandReply(buyer,'sandbox_fund'),click(buyer,'.sandbox-wallet .btn','领取测试余额')])
    assert.equal(granted.status(),200)
    await settled(buyer)
    await click(buyer,'.wallet-pay')
    await click(buyer,'.pay-send')
    stage='相册识别'
    const [file]=await Promise.all([buyer.waitForFileChooser(),click(buyer,'.scan-code')])
    const [checked]=await Promise.all([reply(buyer,'/wallets/pay/preview'),file.accept([q.png])])
    assert.deepEqual((await checked.json()).terms,qr.terms)
    await wait(buyer,'.pay-preview',qr.owner)
    await layout(buyer)
    await capture(buyer,'站内收付-核对付款')
    stage='单笔确认'
    const [mail]=await Promise.all([reply(buyer,'/wallets/pay/challenge'),click(buyer,'.request-proof')])
    const ref=(await mail.json()).challenge
    assert.match(ref,/^[a-f0-9-]{36}$/)
    await wait(buyer,'.delivery',ref.slice(0,8))
    const body=fs.readFileSync(path.join(q.mailbox,ref+'.eml'),'utf8')
    assert.ok(body.includes(qr.owner) && body.includes('12.3456789 USDT'))
    await field(buyer,'.pay-email input',body.match(/验证码 (\d{8})/)[1])
    const [lost]=await Promise.all([reply(buyer,'/wallets/pay/confirm'),click(buyer,'.execute-pay')])
    assert.equal(lost.status(),503)
    stage='重新打开并核对原回执'
    await buyer.waitForSelector('.check-receipt')
    await buyer.reload()
    await click(buyer,'.check-receipt')
    await wait(buyer,'.payments .proof',id)
    await wait(buyer,'.pay-detail','已付款')
    await settled(buyer)
    await layout(buyer)
    await capture(buyer,'站内收付-付款回执')
    stage='自动显示收款'
    active=seller
    await seller.bringToFront()
    await wait(seller,'.payments .proof',id)
    await wait(seller,'.pay-detail','已收款')
    assert.equal(await seller.$('.pay-qr'),null)
    await settled(seller)
    await capture(seller,'站内收付-到账')
    if(q.refund){
      stage='原单退款'
      await require('./pay_refunds_clients.cjs')({q,origin,id,seller,buyer,layout,view,client,click,reply,
        commandReply,field,wait,settled,deskLogin,capture,signedRoutes})
      assert.deepEqual(errors,[])
      return
    }
    stage='从收款单取数并确认划转'
    await click(seller,'.pay-transfer')
    await click(seller,'.fill-payment')
    await click(seller,'.btn.primary','预览划转')
    await wait(seller,'.sheet','12.3456789 USDT')
    const [transfer]=await Promise.all([commandReply(seller,'transfer'),click(seller,'.sheet .primary','确认划转')])
    assert.equal(transfer.status(),200)
    await seller.waitForSelector('.open-spot-buy')
    await seller.goto(origin+'/#/pages/platform/index?screen=pay&order='+id)
    await wait(seller,'.payments .proof',id)
    await settled(seller)
    stage='客服会话'
    await click(seller,'.pay-help')
    await field(seller,'.support-note textarea,textarea.support-note','帮我确认这笔站内收款已经到账')
    const [sent]=await Promise.all([commandReply(seller,'ticket'),click(seller,'.submit-support-case')])
    assert.equal(sent.status(),200)
    const agent=await client(1390)
    active=agent
    await deskLogin(agent,origin,q.support,q.mailbox)
    assert.equal(await agent.$('[data-section="walletPay"]'),null)
    await click(agent,'.thread','站内收付')
    await click(agent,'button','接入会话')
    await click(agent,'.support-case-card summary','站内收付')
    await wait(agent,'.support-case-card',id)
    await wait(agent,'.support-case-card','已收款')
    await field(agent,'.composer textarea','已核对，12.3456789 USDT 已入账。')
    await click(agent,'.composer button','发送')
    await seller.bringToFront()
    await wait(seller,'body','已核对，12.3456789')
    stage='在新会话中查找同一收付单'
    await seller.goto(origin+'/#/pages/support/index')
    active=seller
    await click(seller,'.page-head .btn','新建会话')
    await click(seller,'.pick-support-record')
    await click(seller,'.support-types .chip','站内收付')
    await wait(seller,'.support-record-option',id)
    await capture(seller,'站内收付-客服选择回执')
    await click(seller,'.support-record-option')
    await click(seller,'.resume-support')
    await wait(seller,'body','已核对，12.3456789')
    await agent.bringToFront()
    await capture(agent,'站内收付-客服核对')
    stage='管理对账'
    const admin=await client(1460)
    active=admin
    await deskLogin(admin,origin,q.admin,q.mailbox)
    await click(admin,'[data-section="walletPay"]')
    await field(admin,'input[aria-label="收付方 UID"]',qr.owner)
    await field(admin,'input[aria-label="收付单号"]',id)
    await click(admin,'.pay-filters button','查询')
    await wait(admin,'.pay-records','12.3456789 USDT')
    await click(admin,'.pay-records button','查看凭证')
    await wait(admin,'.pay-facts',id)
    await capture(admin,'站内收付-管理凭证')
    await click(admin,'.pay-facts button','关闭')
    await click(admin,'button','核对资金总账')
    await wait(admin,'dialog','1 笔站内收付')
    await wait(admin,'dialog','对账差异 0 项')
    for(const endpoint of ['qr','scan','preview','challenge','confirm','receipt'])assert.ok(signedRoutes.has('/wallets/pay/'+endpoint))
    assert.deepEqual(errors,[])
    console.log('Signed browser QA passed for payment, response loss, wallet recovery, support and staff.')
  }catch(e){
    console.error('Wallet pay QA failed at',stage,errors)
    if(active && !['单笔确认','开户','付款注册'].includes(stage))await capture(active,'pay-debug')
    throw e
  }
}
