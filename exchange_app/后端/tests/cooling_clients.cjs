const assert=require('node:assert/strict')
module.exports=async function({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes}){
 let active,stage='customer login'
 const errors=[]
 const size=(p,width)=>p.setViewport({width,height:width<600?860:990,isMobile:width<600,hasTouch:width<600})
 async function client(width){
   const ctx=await browser.createBrowserContext(),p=await ctx.newPage()
   p.setDefaultTimeout(14000)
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
       const elements=[document.documentElement,...document.querySelectorAll('.cooling-page,.break-overview,.break-head,.break-live,.sheet-content,.support-receipt,.break-tabs,.break-length,.break-sheet,.affected-list,.break-futures-link,.borrow-break,.break-consent,.open-cooling,.credit-actions,.break-log')]
       return elements.filter(e=>e.scrollWidth>e.clientWidth+2||e.getBoundingClientRect().right>innerWidth+2).map(e=>[e.className,e.clientWidth,e.scrollWidth,e.getBoundingClientRect().right])
     })
     assert.deepEqual(issues,[],stage+' '+w+' '+JSON.stringify(issues))
   }
 }
 const close=async p=>{await click(p,'.sheet-head [aria-label="关闭"]');await p.waitForSelector('.break-sheet',{hidden:true})}
 const trade=origin+'/#/pages/main/main?tab=futures&symbol=SOLUSDT'
 try{
   const p=await client(390)
   await customerLogin(p,origin)
   stage='futures entry'
   await p.goto(trade)
   await wait(p,'.open-cooling','开仓冷静期')
   await fit(p)
   await capture(p,'冷静期-合约入口')
   await click(p,'.open-cooling')
   stage='settings'
   await click(p,'.duration-7')
   await wait(p,'.picked','7 天')
   await fit(p)
   await capture(p,'冷静期-设置')
   stage='preview'
   const [resp]=await Promise.all([reply(p,'/trading/cooling/preview'),click(p,'.preview-break')])
   assert.equal(resp.status(),200)
   const review=await resp.json()
   assert.equal(review.terms.impact.release,'41.8')
   await wait(p,'.break-sheet','41.8 USDT')
   assert.equal(await p.$eval('.confirm-break',el=>el.hasAttribute('disabled')),true)
   for(const v of [q.parent,q.waiting,q.sell])await wait(p,'.affected-entry',v)
   await click(p,'.break-consent')
   await fit(p)
   await capture(p,'冷静期-确认')
   q.loseCooling=q.drop
   stage='confirm'
   const [submitted]=await Promise.all([commandReply(p,'trade_cooling'),click(p,'.confirm-break')])
   assert.equal(submitted.status(),q.drop?503:200)
   if(q.drop){
     stage='lost response'
     await wait(p,'.break-note','核对原申请')
     await p.reload()
     await wait(p,'.break-note','核对原申请')
     await capture(p,'冷静期-断线恢复')
     const [resolved]=await Promise.all([reply(p,'/trading/cooling/resolve'),click(p,'.resolve-break')])
     assert.equal((await resolved.json()).status,'posted')
   }
   stage='receipt'
   await wait(p,'.break-sheet','已解冻')
   await wait(p,'.affected-entry',q.parent)
   await fit(p)
   await capture(p,'冷静期-合约回执')
   await close(p)
   await wait(p,'.break-live','合约开仓冷静期生效中')
   await fit(p)
   await capture(p,'冷静期-合约生效')
   await p.goto(trade)
   await wait(p,'.break-futures-link','仅可减仓')
   await wait(p,'.btn','冷静期内暂停开仓')
   await p.waitForSelector('.lot-reverse[disabled]')
   await fit(p)
   await capture(p,'冷静期-开仓受限')
   await click(p,'.edit-leverage')
   await wait(p,'.leverage-cooling','仅可降低杠杆')
   await p.waitForSelector('.level-10[disabled]')
   assert.equal(await p.$eval('.level-3',el=>el.hasAttribute('disabled')),false)
   await capture(p,'冷静期-降低杠杆')
   await close(p)
   await click(p,'.lot-actions .chip','调整保证金')
   await wait(p,'.margin-cooling','追加保证金')
   await p.waitForSelector('.position-margin .tab[disabled]')
   await capture(p,'冷静期-追加保证金')
   await close(p)
   await click(p,'.lot-actions .chip','平仓')
   await wait(p,'.btn','平仓 SOL')
   await capture(p,'冷静期-保留平仓')
   stage='margin'
   await p.goto(origin+'/#/pages/platform/index?screen=margin&symbol=ETH')
   await click(p,'.open-cooling','借款冷静期')
   await wait(p,'.break-margin.picked','杠杆借款')
   await click(p,'.duration-3')
   await click(p,'.preview-break')
   await wait(p,'.break-sheet','暂停全部逐仓账户')
   await click(p,'.break-consent')
   await fit(p)
   await capture(p,'冷静期-借款确认')
   const [mr]=await Promise.all([commandReply(p,'trade_cooling'),click(p,'.confirm-break')])
   assert.equal(mr.status(),200)
   await wait(p,'.break-sheet','凭此回执')
   await close(p)
   await wait(p,'.break-live','杠杆借款冷静期生效中')
   await wait(p,'.break-log','合约开仓')
   await capture(p,'冷静期-同时生效')
   await click(p,'.break-links .text-btn','查看负债与还款')
   await wait(p,'.borrow-break','暂停借款')
   await p.waitForSelector('.credit-actions .btn[disabled]')
   await fit(p)
   await p.waitForFunction(()=>[...document.querySelectorAll('.policy-choices .chip[disabled]')].some(el=>el.innerText==='自动借款'))
   await capture(p,'冷静期-借还页面')
   await click(p,'.borrow-break .open-cooling')
   await click(p,'.break-log','合约开仓')
   await wait(p,'.affected-entry',q.waiting)
   stage='support'
   await click(p,'.ask-break')
   await wait(p,'.support-receipt','交易冷静期凭证')
   await wait(p,'.support-receipt','暂停 7 天')
   await field(p,'.support-note textarea,textarea.support-note','请核对这次合约冷静期哪些委托被撤回，什么时候结束？')
   await fit(p)
   await capture(p,'冷静期-咨询')
   const [s]=await Promise.all([commandReply(p,'ticket'),click(p,'.submit-support-case')])
   assert.equal(s.status(),200)
   stage='support login'
   const a=await client(1420)
   await deskLogin(a,origin,q.support,q.mailbox)
   stage='agent'
   await click(a,'.thread','交易冷静期咨询')
   await click(a,'button','接入会话')
   await click(a,'.support-case-card summary','交易冷静期凭证')
   await wait(a,'.support-case-card','2 笔')
   assert.ok(!(await a.$eval('.support-case-card',el=>el.innerText)).includes('41.8'))
   await field(a,'.composer textarea','已撤回 2 笔开仓委托和 1 笔条件开仓。冷静期持续 7 天，凭证上有具体结束时间，原有仓位可以平仓。')
   await click(a,'.composer button','发送')
   await wait(a,'.messages','已撤回 2 笔')
   await capture(a,'冷静期-客服核对')
   await p.bringToFront()
   await wait(p,'body','已撤回 2 笔')
   await capture(p,'冷静期-回复')
   stage='admin login'
   const d=await client(1440)
   await deskLogin(d,origin,q.admin,q.mailbox)
   stage='admin'
   await click(d,'[data-section=trading]')
   await click(d,'button','交易冷静期')
   await wait(d,'.cooling-records','41.8')
   await field(d,'[aria-label="冷静期顾客 UID"]',q.uid)
   await click(d,'.cooling-query label','只看生效中')
   await click(d,'.cooling-query button','查询')
   await wait(d,'.cooling-records','41.8')
   await capture(d,'冷静期-管理端')
   await d.select('.cooling-query select','futures')
   await click(d,'.cooling-query button','查询')
   await click(d,'.cooling-records button','查看回执')
   await wait(d,'.cooling-orders',q.parent)
   await wait(d,'.cooling-orders',q.waiting)
   await capture(d,'冷静期-撤单明细')
   await click(d,'.cooling-info button','关闭')
   await click(d,'button','核对总账')
   await wait(d,'dialog','2 笔交易冷静期')
   await capture(d,'冷静期-对账')
   assert.deepEqual(errors,[])
   for(const path of ['/trading/cooling','/trading/cooling/preview','/trading/cooling/items','/command','/staff/ledger/audit'])assert.ok(signedRoutes.has(path),path)
   assert.equal(signedRoutes.has('/trading/cooling/resolve'),q.drop)
   console.log('Four mobile widths, signed activation, restrictions, support and staff ledger passed.',q.drop?'Recovered.':'Direct.')
 }catch(e){
   console.error('Cooling failed at',stage,errors)
   if(!stage.includes('login'))await capture(active,'cooling-debug')
   throw e
 }
}
