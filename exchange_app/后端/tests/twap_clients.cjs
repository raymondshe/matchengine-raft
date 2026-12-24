const assert=require('node:assert/strict')
module.exports=async function({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes}){
 let active,stage='customer login'
 const errors=[]
 const size=(p,width)=>p.setViewport({width,height:width<600?860:990,isMobile:width<600,hasTouch:width<600})
 async function client(width){
   const ctx=await browser.createBrowserContext(),p=await ctx.newPage()
   p.setDefaultTimeout(22000)
   p.on('pageerror',e=>errors.push({stage,error:String(e.stack||e).slice(0,620)}))
   await size(p,width)
   active=p
   return p
 }
 const wait=(p,s,t)=>p.waitForFunction((s,t)=>[...document.querySelectorAll(s)].some(el=>el.innerText.includes(t)),{},s,t)
 async function fit(p){
   for(const w of [320,360,430,390]){
     await size(p,w)
     await p.evaluate(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r))))
     const issues=await p.evaluate(()=>{
       const elements=[document.documentElement,...document.querySelectorAll('.twap,.tw-block,.tw-nav,.tw-row,.tw-pair,.tw-plan,.tw-event,.twap-link,.tw-confirm-body,.sheet-content,.support-receipt,.lot-actions,.tw-option')]
       return elements.filter(e=>e.scrollWidth>e.clientWidth+2||e.getBoundingClientRect().right>innerWidth+2).map(e=>[e.className,e.clientWidth,e.scrollWidth,e.getBoundingClientRect().right])
     })
     assert.deepEqual(issues,[],stage+' '+w+' '+JSON.stringify(issues))
   }
 }

 const trade=origin+'/#/pages/main/main?tab='
 const entry=origin+'/#/pages/platform/index?screen='
 const close=async p=>{await click(p,'.sheet-head [aria-label="关闭"]');await p.waitForSelector('.sheet-head',{hidden:true})}
 const put=(p,s,v)=>field(p,'.tw-'+s+' input,input.tw-'+s,v)
 async function make(p,qty,price,delay='0',drop=false,snap=''){
   await put(p,'price',price)
   await put(p,'qty',qty)
   await put(p,'parts','2')
   await click(p,'.tw-sec-10')
   if(delay!=='0')await put(p,'delay',delay)
   await fit(p)
   if(snap)await capture(p,'TWAP-'+snap+'计划')
   const [quote]=await Promise.all([reply(p,'/orders/twap/preview'),click(p,'.tw-preview')])
   const info=await quote.json()
   assert.equal(quote.status(),200,info.error)
   await p.waitForSelector('.tw-confirm[disabled]')
   await click(p,'.tw-consent')
   await fit(p)
   if(snap)await capture(p,'TWAP-'+snap+'确认')
   q.loseTwap=drop
   const [response]=await Promise.all([commandReply(p,'twap'),click(p,'.tw-confirm')])
   assert.equal(response.status(),drop?503:200)
   if(drop){
     await p.waitForSelector('.tw-resolve')
     await p.reload()
     await p.waitForSelector('.tw-resolve')
     await capture(p,'TWAP-断线核对')
     const [r]=await Promise.all([reply(p,'/orders/twap/resolve'),click(p,'.tw-resolve')])
     assert.equal((await r.json()).status,'posted')
   }
   await wait(p,'.tw-block',info.terms.id)
   return info.terms.id
 }
 try{
  const p=await client(390)
  await customerLogin(p,origin)
  stage='spot entry'
  await p.goto(trade+'trade&symbol=ETHUSDT')
  await wait(p,'.open-twap','TWAP')
  await fit(p)
  await click(p,'.open-twap')
  await wait(p,'.tw-coin','ETH/USDT')
  stage='spot preview'
  const id=await make(p,'0.0401','2000','0',q.drop,'现货')
  stage='spot orders'
  await wait(p,'.tw-state','执行中')
  await p.waitForSelector('.tw-event')
  await capture(p,'TWAP-分期进行中')
  await wait(p,'.tw-state','全部成交')
  await wait(p,'.tw-filled','0.0401')
  assert.equal((await p.$$('.tw-child')).length,2)
  await fit(p)
  await capture(p,'TWAP-现货成交')
  await click(p,'.tw-child')
  await wait(p,'.order-twap','第 2 期')
  await wait(p,'.ticket-detail','手续费')
  await capture(p,'TWAP-委托费用')
  await close(p)
  stage='controls'
  await click(p,'.tw-tab-new')
  await make(p,'0.02','2000','1')
  for(const [sel,label,state] of [['toggle','暂停','已暂停'],['toggle','恢复','执行中'],['end','结束','已取消']]){
   await click(p,'.tw-'+sel,label)
   await click(p,'.tw-approve')
   await wait(p,'.tw-state',state)
   if(label==='暂停')await capture(p,'TWAP-暂停')
  }
  stage='isolated preview'
  await click(p,'.tw-tab-new')
  await click(p,'.tw-market-margin')
  await click(p,'.tw-repay')
  await click(p,'.tw-carry')
  await fit(p)
  await capture(p,'TWAP-逐仓设置')
  stage='opening plan'
  await p.goto(trade+'futures&symbol=SOLUSDT')
  await p.waitForSelector('.lot-twap')
  await fit(p)
  await click(p,'.open-twap')
  await click(p,'.tw-lev-5')
  const open=await make(p,'1','100','5',false,'合约')
  stage='bulk cancel scope'
  await p.goto(entry+'cancelOrders&mode=futures&symbol=SOL')
  await wait(p,'.bulk-cancel','不会停止后续 TWAP')
  await click(p,'.twap-review')
  await wait(p,'.tw-plan','SOL/USDT')
  await p.goto(entry+'cooling')
  await click(p,'.preview-break')
  await wait(p,'.break-sheet',open)
  await capture(p,'TWAP-冷静期核对')
  await click(p,'.break-consent')
  await click(p,'.confirm-break')
  await wait(p,'.break-sheet','已结束 1 个')
  stage='reduce-only'
  await p.goto(trade+'futures&symbol=SOLUSDT')
  await click(p,'.lot-twap')
  await wait(p,'.tw-hint',q.lot)
  await make(p,'1','103','0',false,'平仓')
  await wait(p,'.tw-state','全部成交')
  await wait(p,'.tw-filled','1 / 1')
  await capture(p,'TWAP-合约平仓')
  await click(p,'.tw-tab-history')
  await wait(p,'.tw-plan','已取消')
  await fit(p)
  await capture(p,'TWAP-历史')
  await click(p,'.tw-filter-spot')
  await click(p,'.tw-plan','全部成交')
  await wait(p,'.tw-block',id)
  stage='support'
  await click(p,'.tw-help')
  await wait(p,'.support-receipt','分时委托凭证')
  await wait(p,'.support-receipt','0.0401')
  await field(p,'.support-note textarea,textarea.support-note','请核对这次分时委托的各期成交和手续费。')
  await fit(p)
  await capture(p,'TWAP-咨询')
  const [s]=await Promise.all([commandReply(p,'ticket'),click(p,'.submit-support-case')])
  assert.equal(s.status(),200)
   stage='support login'
   const a=await client(1420)
   await deskLogin(a,origin,q.support,q.mailbox)
   stage='agent'
   await click(a,'.thread','TWAP 分时委托咨询')
   await click(a,'button','接入会话')
   await click(a,'.support-case-card summary','分时委托凭证')
   await wait(a,'.support-case-card','0.0401')
   assert.ok(!(await a.$eval('.support-case-card',el=>el.innerText)).includes('可用余额'))
   await field(a,'.composer textarea','两期均已成交，共买入 0.0401 ETH。点开每期委托可分别查看实付手续费。')
   await click(a,'.composer button','发送')
   await wait(a,'.messages','两期均已成交')
   await capture(a,'TWAP-客服核对')
   await p.bringToFront()
   await wait(p,'body','两期均已成交')
   await capture(p,'TWAP-回复')
   stage='admin login'
   const d=await client(1440)
   await deskLogin(d,origin,q.admin,q.mailbox)
   stage='admin'
   await click(d,'[data-section=trading]')
   await click(d,'button','TWAP 分时委托')

   await wait(d,'.twap-records','0.0401')
   await field(d,'[aria-label="分时委托顾客 UID"]',q.uid)
   await click(d,'.twap-query button','查询')
   await wait(d,'.twap-records','0.0401')
   await capture(d,'TWAP-管理端')
   await field(d,'[aria-label="计划编号"]',id)
   await click(d,'.twap-query button','查询')
   await click(d,'.twap-records button','执行明细')
   await wait(d,'.twap-events','第 2 期')
   await wait(d,'.twap-info',id)
   assert.equal(await d.$eval('.twap-events .table-wrap',node=>node.scrollWidth<=node.clientWidth+1),true)
   await capture(d,'TWAP-管理端明细')
   await click(d,'.twap-info button','关闭')
   await click(d,'button','核对总账')
   await wait(d,'dialog','4 笔分时子单')
   await capture(d,'TWAP-对账')
   assert.deepEqual(errors,[])
   for(const path of ['/orders/twap','/orders/twap/preview','/orders/twap/events','/command','/staff/ledger/audit'])assert.ok(signedRoutes.has(path),path)
   assert.equal(signedRoutes.has('/orders/twap/resolve'),q.drop)
   console.log('TWAP: four mobile widths, signed orders, controls, emails, support and staff audit passed.',q.drop?'Recovered.':'Direct.')
 }catch(e){
   console.error('TWAP failed at',stage,errors)
   if(!stage.includes('login'))await capture(active,'twap-debug')
   throw e
 }
}
