const assert=require('node:assert/strict')
module.exports=async function({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes}){
 let stage='login',active
 const errors=[]
 async function size(p,width){
   await p.setViewport({width,height:width<600?870:975,isMobile:width<600,hasTouch:width<600})
 }
 async function client(width){
   const ctx=await browser.createBrowserContext(),p=await ctx.newPage()
   p.setDefaultTimeout(11700)
   p.on('pageerror',e=>errors.push({stage,stack:String(e.stack||e).slice(0,1050)}))
   await size(p,width)
   active=p
   return p
 }
 const wait=(p,s,t)=>p.waitForFunction((s,t)=>[...document.querySelectorAll(s)].some(el=>el.innerText.includes(t)),{},s,t)
 async function fit(p){
   for(const w of [320,360,430,390]){
     await size(p,w)
     await p.evaluate(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r))))
     const issues=await p.evaluate(()=>[document.documentElement,...document.querySelectorAll('.source-pay,.source-pay .row-between,.vip-view,.vip-view .line,.vip-rules,.tiers,.vip-row,.vip-receipt,.track,.support-types,.support-results,.support-record-option,.support-receipt')]
        .filter(e=>e.scrollWidth>e.clientWidth+2).map(e=>e.className))
     assert.deepEqual(issues,[],stage+' '+w+' '+JSON.stringify(issues))
   }
 }
try{
  const p=await client(390)
  await customerLogin(p,origin)
  const url=(screen,extra='')=>origin+'/#/pages/platform/index?screen='+screen+extra
  const rec=q.record
  stage='fee preview'
  await p.goto(origin+'/#/pages/main/main')
  await click(p,'.bottomitem','交易')
  await field(p,'.primary-order-price input','2000')
  await field(p,'.primary-order-quantity input','0.1')
  await click(p,'.btn.buy','买入 ETH')
  await wait(p,'.vip-hint','VIP 1')
  await wait(p,'.vip-hint','吃单 0.000005 ETH')
  await capture(p,'VIP-下单试算')
  stage='progress'
  await p.goto(url('xlan'))
  await click(p,'.xlan-vip')
  await wait(p,'.vip-row','0.000005 ETH')
  await wait(p,'.vip-level','VIP 1')
  await fit(p)
  await capture(p,'VIP-等级进度')
  stage='rules'
  await click(p,'.summary .rules')
  await wait(p,'.vip-rules','25000000')
  await fit(p)
  await capture(p,'VIP-等级规则')
  stage='filter'
  await p.goto(url('vip'))
  await click(p,'.vip-tab','逐仓')
  await wait(p,'.history','暂无符合条件')
  await click(p,'.vip-tab','现货')
  await wait(p,'.vip-row','已计成交额')
  await click(p,'.vip-credits')
  await wait(p,'.vip-row','0.000005 ETH')
  await p.waitForFunction(()=>document.querySelectorAll('.vip-row').length===1)
  await click(p,'.vip-row')
  await wait(p,'.vip-receipt',rec.id)
  await fit(p)
  await capture(p,'VIP-返费回执')
  stage='execution'
  await click(p,'.vip-fill')
  await wait(p,'.trade-record','0.000005 ETH')
  await capture(p,'VIP-原成交')
  await click(p,'.vip-link','返 0.000005')
  await wait(p,'.vip-row','0.000005 ETH')
  stage='journal'
  await p.goto(url('orders','&section=flows'))
  await wait(p,'.list-row','VIP成交返费')
  const target=await p.waitForFunction(()=>[...document.querySelectorAll('.list-row')].find(r=>r.innerText.includes('VIP成交返费'))?.querySelector('.journal-entry'))
  await target.asElement().click()
  await click(p,'.vip-journal')
  await wait(p,'.vip-row','0.000005 ETH')
  await click(p,'.vip-row')
  await wait(p,'.vip-receipt',rec.id)
  stage='transfer actual rebate'
  await click(p,'.vip-transfer')
  await wait(p,'.source-pay','VIP 返费 0.000005 ETH')
  await wait(p,'.source-pay','#'+rec.movement)
  await fit(p)
  await click(p,'.fill-payment')
  await click(p,'.btn.primary','预览划转')
  await wait(p,'.sheet','0.000005 ETH')
  await capture(p,'VIP-返费划转')
  const [moved]=await Promise.all([commandReply(p,'transfer'),click(p,'.sheet .primary','确认划转')])
  assert.equal(moved.status(),200)
  await wait(p,'.fund-support','咨询刚完成的划转')
  await p.goto(url('vip','&order='+rec.id))
  await click(p,'.vip-row')
  await wait(p,'.vip-receipt',rec.id)
  stage='support'
  await click(p,'.vip-support')
  await wait(p,'body','VIP 返费凭证')
  await field(p,'.support-note textarea,textarea.support-note','请核对等级和资金账户的 ETH 返费')
  const [ticket]=await Promise.all([commandReply(p,'ticket'),click(p,'.submit-support-case')])
  assert.equal(ticket.status(),200)
  await p.goto(origin+'/#/pages/support/index')
  await click(p,'.page-head .btn','新建会话')
  await click(p,'.pick-support-record')
  const tabHeight=()=>p.$eval('.support-groups',el=>el.getBoundingClientRect().top)
  await wait(p,'.support-record-option','1500 USDT')
  const tabTop=await tabHeight()
  await click(p,'.support-groups .tab','账户')
  await wait(p,'.support-groups .tab.on','账户')
  await wait(p,'.sheet-content','暂无这类业务记录')
  assert.equal(await tabHeight(),tabTop)
  await click(p,'.support-types .chip','VIP 返费')
  await wait(p,'.support-types .chip.on','VIP 返费')
  await wait(p,'.support-record-option','0.000005 ETH')
  assert.equal(await tabHeight(),tabTop)
  await fit(p)
  await p.waitForFunction(()=>!document.body.innerText.includes('划转已完成'))
  await capture(p,'VIP-客服选单')
  await p.setViewport({width:320,height:560,isMobile:true,hasTouch:true})
  await p.waitForFunction(()=>document.querySelector('.picker-panel').scrollWidth<=document.querySelector('.sheet-content').clientWidth)
  await size(p,390)
  await click(p,'.support-record-option','0.000005 ETH')
  await click(p,'.resume-support')
  await wait(p,'body','请核对等级')
  stage='agent login'
  const a=await client(1430)
  await deskLogin(a,origin,q.support,q.mailbox)
  stage='agent'
  await click(a,'.thread','VIP 返费咨询')
  await click(a,'button','接入会话')
  await click(a,'.support-case-card summary','VIP 返费凭证')
  await wait(a,'.support-case-card',rec.order)
  await wait(a,'.support-case-card','0.000005 ETH')
  assert.ok(!await a.evaluate(()=>document.querySelector('.support-case-card').innerText.includes('XLAN 持有量')))
  await field(a,'.composer textarea','已核对返费金额，按 VIP 1 的 5% 入账。')
  await click(a,'.composer button','发送')
  await wait(a,'.messages','已核对返费金额')
  await p.bringToFront()
  await wait(p,'body','已核对返费金额')
  await a.bringToFront()
  await capture(a,'VIP-客服核对')
  const d=await client(1450)
  stage='admin login'
  await deskLogin(d,origin,q.admin,q.mailbox)
  stage='admin audit'
  await click(d,'[data-section=vip]')
  await wait(d,'.exit-records','0.000005 ETH')
  await field(d,'.vip-filter [aria-label="顾客 UID"]',q.uid)
  await field(d,'.vip-filter [aria-label="业务编号"]',rec.order)
  await click(d,'.vip-filter button','查询')
  await wait(d,'.exit-records','1200 USDT')
  await click(d,'.vip-audit')
  await wait(d,'.vip-check','手续费对账差异 0 项')
  await capture(d,'VIP-运营核对')
  await click(d,'.vip-proof')
  await wait(d,'.exit-facts',rec.id)
  await capture(d,'VIP-运营凭证')
  await click(d,'.exit-facts button','关闭')
  stage='policy controls'
  for(const active of [false,true]){
    await click(d,'.vip-toggle',active?'开启':'暂停')
    await wait(d,'dialog','VIP 5')
    const [changed]=await Promise.all([commandReply(d,'set_vip_program'),click(d,'dialog .primary')])
    assert.equal(changed.status(),200)
    assert.equal((await changed.json()).active,active)
    await wait(d,'.vip-admin',active?'已开启':'已暂停')
  }
  await click(d,'.vip-admin button','核对总账')
  await wait(d,'dialog','1 笔 VIP 返费')
  await wait(d,'dialog','对账差异 0 项')
  await click(d,'dialog button','关闭')
  stage='staff fee and refund link'
  await click(d,'[data-section=fees]')
  await click(d,'button','查看凭证')
  await wait(d,'dialog',rec.id)
  await click(d,'.vip-from-fee')
  await wait(d,'.exit-facts','#'+rec.movement)
  await wait(d,'.exit-facts',rec.order)
  await click(d,'.exit-facts button','关闭')
  await wait(d,'dialog','VIP 返费编号')
  await capture(d,'VIP-手续费关联')
  assert.deepEqual(errors,[])
  for(const route of ['/fees/vip','/fees/vip/level','/fees/audit','/command'])assert.ok(signedRoutes.has(route),route)
  console.log('Signed customer VIP, market filters, receipt, journal, private support and admin controls passed.')
 }catch(e){
   console.error('VIP flow failed at',stage,errors)
   if(!stage.includes('login'))await capture(active,'vip-debug')
   throw e
 }
}
