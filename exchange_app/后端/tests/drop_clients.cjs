const assert=require('node:assert/strict')
module.exports=async function({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,codeFor,capture,signedRoutes}){
 const errors=[]
 let stage='login',active
 async function size(p,width){await p.setViewport({width,height:width<600?856:960,isMobile:width<600,hasTouch:width<600})}
 async function client(width){
   const ctx=await browser.createBrowserContext(),p=await ctx.newPage()
   p.on('pageerror',e=>errors.push(e.message.slice(0,120)))
   p.setDefaultTimeout(14300)
   await size(p,width)
   active=p
   return p
 }
 const wait=(p,s,t)=>p.waitForFunction((s,t)=>document.querySelector(s)?.innerText.includes(t),{},s,t)
 async function fit(p){
   for(const width of [320,360,430,390]){
     await size(p,width)
     await p.evaluate(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r))))
     const overflow=await p.evaluate(()=>[document.documentElement,...document.querySelectorAll('.drop-page,.drop-detail,.drop-row,.drop-filters,.drop-proof,.drop-proof .line,.interval,.support-types,.support-groups,.support-search,.support-receipt,.xlan-page')]
      .filter(e=>e.scrollWidth>e.clientWidth+2).map(e=>e.className))
     assert.deepEqual(overflow,[],stage+' '+width+' '+JSON.stringify(overflow))
   }
 }
 try{
   const d=await client(1450)
   await deskLogin(d,origin,q.admin,q.mailbox)
   stage='login factor'
   const code=process.env.EXCHANGE_DROP_NO_FACTOR ? null :
     await require('./authenticator_staff_flow.cjs').enroll(d,q.admin,q.mailbox,{field,click,codeFor})
   stage='preview'
   await click(d,'[data-section="xlan"]')
   await click(d,'button','管理持币空投')
   await wait(d,'.drop-balances','100')
   await click(d,'.drop-create')
   await field(d,'.drop-dialog input[name="budget"]','10.00000001')
   await field(d,'.drop-dialog input[name="cap"]','0.5')
   await d.select('.drop-dialog select[name="hours"]','1')
   const [review]=await Promise.all([reply(d,'/xlan/drops/preview'),click(d,'.drop-preview')])
   assert.equal(review.status(),200)
   const {terms,authenticatorRequired}=await review.json()
   assert.equal(authenticatorRequired,!!code)
   assert.equal(terms.refund,'0.00000001')
   await wait(d,'.drop-dialog','6.66666667 USDT')
   await capture(d,'持币空投-确认拨款')
   if(code) {
     const otp='.drop-dialog input[name=authenticatorCode]'
     await click(d,'.drop-submit')
     await wait(d,'.drop-dialog','请输入六位验证器动态码')
     await field(d,otp,code())
   }
   stage='lost response'
   const [lost]=await Promise.all([commandReply(d,'xlan_drop_publish'),click(d,'.drop-submit')])
   assert.equal(lost.status(),503)
   await wait(d,'.drop-feedback','核对原申请')
   assert.equal(await d.evaluate(()=>{
     const key=Object.keys(sessionStorage).find(k=>k.startsWith('exchange.staff.xlan.drop.'))
     return !!key && !/verification|authenticatorCode/.test(sessionStorage.getItem(key))
   }),true,'the pending snapshot excludes approval codes')
   await d.reload({waitUntil:'domcontentloaded'})
   await click(d,'[data-section="xlanDrop"]')
   await click(d,'.drop-resolve')
   await wait(d,'.drop-feedback','已确认空投')
   await wait(d,'.drop-records','已结算')
   await capture(d,'持币空投-管理列表')
   stage='distribution receipts'
   await click(d,'.drop-records button','活动详情')
   await wait(d,'.drop-dialog',terms.commitment)
   await click(d,'.drop-dialog button','查看发放清单')
   await wait(d,'.drop-records','3.33333333 USDT')
   await field(d,'.drop-filters input[aria-label="顾客 UID"]',q.uid)
   await click(d,'.drop-filters button','查询')
   await d.waitForFunction(()=>document.querySelectorAll('.drop-records tbody tr').length===1)
   await click(d,'.drop-records button','核对回执')
   await wait(d,'.drop-dialog',q.uid)
   await wait(d,'.drop-dialog',terms.commitment)
   await capture(d,'持币空投-发放清单')
   await click(d,'.drop-dialog button','关闭')
   await click(d,'button','核对总账')
   await wait(d,'dialog','2 条持币空投回执')
   await wait(d,'dialog','对账差异 0 项')
   stage='customer login'
   const p=await client(390)
   await customerLogin(p,origin)
   stage='my distribution'
   await p.goto(origin+'/#/pages/platform/index?screen=xlan')
   await click(p,'.xlan-drops')
   await wait(p,'.drop-row','3.33333333 USDT')
   await fit(p)
   await capture(p,'持币空投-活动')
   await click(p,'.drop-mine')
   await wait(p,'.drop-row','USDT 奖励')
   await click(p,'.drop-detail')
   await wait(p,'.drop-proof','持币区间与到账金额已核对')
   await wait(p,'.drop-proof',terms.commitment)
   await fit(p)
   await capture(p,'持币空投-持有明细')
   stage='fee origin'
   await click(p,'.drop-source')
   await wait(p,'.xlan-entry','0.0025 XLAN')
   await wait(p,'.xlan-entry',q.source)
   await capture(p,'持币空投-原始成交')
   stage='spot journal'
   await p.goto(origin+'/#/pages/platform/index?screen=orders&section=flows')
   await wait(p,'.list-row','持币空投奖励')
   await click(p,'.journal-entry')
   await wait(p,'.journal-detail','3.33333333')
   await capture(p,'持币空投-资金流水')
   await click(p,'.drop-journal')
   await wait(p,'.drop-page','关联流水')
   await click(p,'.drop-detail')
   await wait(p,'.drop-proof',terms.commitment)
   stage='transfer'
   await click(p,'.drop-proof .text-btn','划转到资金账户')
   await wait(p,'body','可用 3.33333333 USDT')
   await field(p,'.form-row .field input','1')
   await click(p,'.btn.primary','预览划转')
   const [moved]=await Promise.all([commandReply(p,'transfer'),click(p,'.sheet .primary','确认划转')])
   assert.equal(moved.status(),200)
   await wait(p,'body','可用 2.33333333 USDT')
   stage='support'
   await p.goto(origin+'/#/pages/platform/index?screen=drops')
   await click(p,'.drop-support')
   await wait(p,'body','持币空投凭证')
   await field(p,'.support-note textarea,textarea.support-note','请帮我核对这笔持币空投的现货到账金额')
   const [ticket]=await Promise.all([commandReply(p,'ticket'),click(p,'.submit-support-case')])
   assert.equal(ticket.status(),200)
   await wait(p,'body','请帮我核对')
   await p.goto(origin+'/#/pages/support/index')
   await click(p,'.page-head .btn','新建会话')
   await click(p,'.pick-support-record')
   await click(p,'.support-groups .tab','账户')
   await click(p,'.support-types .chip','持币空投')
   await wait(p,'.support-record-option','现货到账 3.33333333 USDT')
   await fit(p)
   await click(p,'.support-record-option')
   await click(p,'.resume-support')
   await wait(p,'body','请帮我核对')
   stage='agent'
   const agent=await client(1380)
   await deskLogin(agent,origin,q.support,q.mailbox)
   await click(agent,'.thread','持币空投咨询')
   await click(agent,'button','接入会话')
   await click(agent,'.support-case-card summary','持币空投凭证')
   await wait(agent,'.support-case-card','3.33333333 USDT')
   await wait(agent,'.support-case-card',terms.commitment)
   assert.equal(await agent.$eval('.support-case-card',e=>/期末 XLAN|0\.0025|个人权重|可用余额/.test(e.innerText)),false)
   await field(agent,'.composer textarea','已核对，3.33333333 USDT 已发放到现货账户。')
   await click(agent,'.composer button','发送')
   await wait(agent,'.messages','已核对')
   await p.bringToFront()
   await wait(p,'body','已发放到现货账户')
   await agent.bringToFront()
   await capture(agent,'持币空投-客服')
   assert.deepEqual(errors,[])
   for(const route of ['/xlan/drops','/xlan/drops/preview','/xlan/drops/receipts','/xlan/drops/basis','/xlan/drops/resolve'])assert.ok(signedRoutes.has(route),route)
   console.log('Admin recovered actual posting, both credits, original fee receipt, wallet transfer and private support verified.')
 }catch(e){
   console.error('XLAN drop failed at',stage,errors)
   if(!stage.includes('login'))await capture(active,'drop-debug')
   throw e
 }
}
