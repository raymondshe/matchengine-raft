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
     const issues=await p.evaluate(()=>[document.documentElement,...document.querySelectorAll('.exit-desk,.columns,.exit-tabs,.exit-row,.exit-review,.exit-receipt,.exit-review .between,.exit-receipt .between,.support-types,.support-receipt,.credit-links')]
        .filter(e=>e.scrollWidth>e.clientWidth+2).map(e=>e.className))
     assert.deepEqual(issues,[],stage+' '+w+' '+JSON.stringify(issues))
   }
 }
 try{
   const p=await client(390)
   await customerLogin(p,origin)
   const url=(screen,extra='')=>origin+'/#/pages/platform/index?screen='+screen+extra
   stage='margin overview'
   await p.goto(url('margin','&symbol=ETH'))
   await wait(p,'.credit-grid','0.15')
   await fit(p)
   await capture(p,'逐仓结算-杠杆入口')
   await click(p,'.margin-close')
   stage='repayment estimate'
   await wait(p,'.exit-tabs','一键还清')
   await click(p,'.exit-repay')
   await click(p,'.exit-preview')
   await wait(p,'.exit-review','0.0501 ETH')
   await fit(p)
   await capture(p,'逐仓结算-只还本息')
   await click(p,'.exit-review .text-btn','返回修改')
   stage='sweep preview'
   await click(p,'.exit-close')
   await click(p,'.sweep')
   await fit(p)
   await capture(p,'逐仓结算-结算方式')
   const [preview]=await Promise.all([reply(p,'/margin/exits/preview'),click(p,'.exit-preview')])
   assert.equal(preview.status(),200)
   const {terms}=await preview.json()
   assert.equal(terms.trade.cash,'299.78')
   assert.equal(terms.request.sweep,true)
   await wait(p,'.exit-review','0.29978 USDT')
   await fit(p)
   await capture(p,'逐仓结算-确认成交')
   stage='lost response and reload'
   const [lost]=await Promise.all([commandReply(p,'margin_exit'),click(p,'.exit-confirm')])
   assert.equal(lost.status(),503)
   await wait(p,'.exit-desk','核对原申请')
   await p.reload()
   const [resolved]=await Promise.all([reply(p,'/margin/exits/resolve'),click(p,'.exit-resolve')])
   const rec=(await resolved.json()).item
   assert.equal(rec.id,terms.id)
   assert.equal(rec.trade.fills,2)
   await wait(p,'.exit-receipt',terms.id)
   await fit(p)
   await capture(p,'逐仓结算-回执')
   stage='fill details'
   await click(p,'.exit-trade')
   await p.waitForFunction(()=>document.querySelectorAll('.trade-record').length===2)
   await wait(p,'.scope-summary','指定委托')
   await capture(p,'逐仓结算-成交')
   stage='journal and loan links'
   await p.goto(url('orders','&section=flows'))
   await wait(p,'.list-row','逐仓结算转入')
   await click(p,'.journal-entry')
   await click(p,'.margin-journal')
   await wait(p,'.exit-row',rec.legs[0].paid)
   await p.goto(url('margin','&symbol=ETH'))
   await click(p,'.credit-links .text-btn','借还记录')
   await click(p,'.margin-from-loan')
   await wait(p,'.exit-row',rec.legs[0].paid)
   await fit(p)
   await capture(p,'逐仓结算-关联记录')
   stage='support case'
   await click(p,'.exit-support')
   await wait(p,'body','逐仓结算凭证')
   await field(p,'.support-note textarea,textarea.support-note','请核对逐仓还款、成交手续费和现货到账')
   const [t]=await Promise.all([commandReply(p,'ticket'),click(p,'.submit-support-case')])
   assert.equal(t.status(),200)
   await p.goto(origin+'/#/pages/support/index')
   await click(p,'.page-head .btn','新建会话')
   await click(p,'.pick-support-record')
   await click(p,'.support-groups .tab','交易')
   await click(p,'.support-types .chip','逐仓结算')
   await wait(p,'.support-record-option','ETH/USDT')
   await fit(p)
   await click(p,'.support-record-option')
   await click(p,'.resume-support')
   await wait(p,'body','请核对逐仓还款')
   const a=await client(1430)
   stage='agent login'
   await deskLogin(a,origin,q.support,q.mailbox)
   stage='agent proof'
   await click(a,'.thread','逐仓结算咨询')
   await click(a,'button','接入会话')
   await click(a,'.support-case-card summary','逐仓结算凭证')
   await wait(a,'.support-case-card',rec.legs[0].transferred)
   await wait(a,'.support-case-card',rec.trade.order)
   await field(a,'.composer textarea','已核对两笔成交，已还清本金和利息，结余已转至现货。')
   await click(a,'.composer button','发送')
   await wait(a,'.messages','已核对两笔成交')
   await p.bringToFront()
   await wait(p,'body','已核对两笔成交')
   await a.bringToFront()
   await capture(a,'逐仓结算-客服')
   const d=await client(1450)
   stage='admin login'
   await deskLogin(d,origin,q.admin,q.mailbox)
   stage='admin review'
   await click(d,'[data-section=trading]')
   await click(d,'button','逐仓结算')
   await wait(d,'.exit-records',rec.legs[0].paid)
   await field(d,'.exit-filters [aria-label="顾客 UID"]',q.uid)
   await field(d,'.exit-filters [aria-label="业务编号"]',rec.trade.order)
   await click(d,'.exit-filters button','查询')
   await wait(d,'.exit-records','299.78')
   await capture(d,'逐仓结算-管理列表')
   await click(d,'.exit-check')
   await wait(d,'.exit-facts',rec.legs[0].repayment)
   await wait(d,'.exit-facts',rec.legs[0].transferred)
   await capture(d,'逐仓结算-管理回执')
   await click(d,'.exit-facts button','关闭')
   await click(d,'button','核对总账')
   await wait(d,'dialog','1 笔逐仓结算')
   await wait(d,'dialog','对账差异 0 项')
   assert.deepEqual(errors,[])
   for(const route of ['/margin/exits','/margin/exits/preview','/margin/exits/resolve','/command'])assert.ok(signedRoutes.has(route),route)
   console.log('Customer, agent and staff verified the same margin exit after a dropped success response.')
 }catch(e){
   console.error('Margin exit verification failed at',stage,errors)
   if(!stage.includes('login'))await capture(active,'exit-debug')
   throw e
 }
}
