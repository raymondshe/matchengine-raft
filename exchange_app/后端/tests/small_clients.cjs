const assert=require('node:assert/strict')
module.exports=async function({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes}){
 let active,stage='staff login'
 const errors=[]
 async function size(p,width){
   await p.setViewport({width,height:width<600?884:990,isMobile:width<600,hasTouch:width<600})
 }
 async function client(width){
   const ctx=await browser.createBrowserContext(),p=await ctx.newPage()
   p.setDefaultTimeout(15000)
   p.on('pageerror',e=>errors.push({stage,stack:String(e.stack||e).slice(0,950)}))
   await size(p,width)
   active=p
   return p
 }
 const wait=(p,s,t)=>p.waitForFunction((s,t)=>[...document.querySelectorAll(s)].some(el=>el.innerText.includes(t)),{},s,t)
 const url=(screen,extra='')=>origin+'/#/pages/platform/index?screen='+screen+extra
 async function fit(p){
   for(const w of [320,360,430,390]){
     await size(p,w)
     await p.evaluate(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r))))
     const issues=await p.evaluate(()=>[document.documentElement,...document.querySelectorAll('.small-exchange,.small-detail,.sheet-content,.support-receipt,.target-list,.asset-row,.batch-row,.support-types,.small-pair,.source-pay,.small-detail .check-row')]
      .filter(e=>e.scrollWidth>e.clientWidth+2).map(e=>[e.className,e.clientWidth,e.scrollWidth]))
     assert.deepEqual(issues,[],stage+' '+w+' '+JSON.stringify(issues))
     assert.ok(await p.evaluate(()=>[...document.querySelectorAll('.small-pair')].every(el=>{
       if(!el.getBoundingClientRect().width||el.children.length!==2)return true
       const [a,b]=[...el.children].map(e=>e.getBoundingClientRect())
       return a.right<=b.left && Math.min(a.bottom,b.bottom)>Math.max(a.top,b.top)
     })),stage+' horizontal rows '+w)
   }
 }
 try{
   const d=await client(1460)
   await deskLogin(d,origin,q.admin,q.mailbox)
   stage='inventory'
   await click(d,'[data-section=convert]')
   for(const [cls,kind] of [['.stock-test-assets','sandbox_trade_assets'],['.stock-test-funds','sandbox_admin_fund']]){
     await click(d,cls)
     await wait(d,'dialog','同一隔离库')
     const [grant]=await Promise.all([commandReply(d,kind),click(d,'dialog button','确认领取')])
     assert.equal(grant.status(),200)
     assert.equal((await grant.json()).claimed,true)
     await d.waitForSelector(cls,{hidden:true})
   }
   await wait(d,'.stock-claimed','测试资产已领取')
   await capture(d,'小额兑换-联调余额')
   await click(d,'button','划入库存')
   await d.waitForSelector('dialog select[name=asset]')
   await d.select('dialog select[name=asset]','BNB')
   await field(d,'dialog input[name=quantity]','1')
   const [stock]=await Promise.all([commandReply(d,'convert_inventory'),click(d,'dialog button','确认划转')])
   assert.equal(stock.status(),200)
   await wait(d,'body','库存划转回执')
   const p=await client(390)
   stage='customer login'
   await customerLogin(p,origin)
   stage='wallet'
   await click(p,'.small-wallet-link')
   await wait(p,'.asset-row','BTC')
   await click(p,'.small-cap','5')
   await wait(p,'.all','0/2')
   await click(p,'.unavailable')
   await wait(p,'.small-exchange','总余额折合达到筛选上限')
   await fit(p)
   await capture(p,'小额兑换-筛选')
   await click(p,'.small-wallet','资金账户')
   await wait(p,'.small-exchange','暂无符合条件')
   await click(p,'.small-wallet','现货账户')
   await wait(p,'.all','0/2')
   await click(p,'.small-cap','20')
   await wait(p,'.all','0/4')
   await click(p,'.all')
   await wait(p,'.estimate','0.0441 BNB')
   await fit(p)
   await capture(p,'小额兑换-资产')
   stage='preview'
   const [pr]=await Promise.all([reply(p,'/convert/small/quote'),click(p,'.preview-small')])
   assert.equal(pr.status(),200)
   const quote=await pr.json()
   assert.equal(quote.receive,'0.0441')
   assert.equal(quote.fee,'0.0009')
   await wait(p,'.small-detail','确认兑换')
   await fit(p)
   await capture(p,'小额兑换-确认')
   if(q.drop){
     stage='expiry'
     await p.waitForSelector('.requote-small',{visible:true,timeout:19000})
     await click(p,'.requote-small')
     await wait(p,'.small-detail','确认兑换')
   }
   stage='submit'
   q.loseSmall=q.drop
   const [res]=await Promise.all([commandReply(p,'convert_small'),click(p,'.submit-small')])
   let r
   if(q.drop){
     assert.equal(res.status(),503)
     await wait(p,'.small-pending','核对原请求')
     await p.reload()
     await wait(p,'.small-pending','核对原请求')
     await capture(p,'小额兑换-断线核对')
     stage='recovery'
     const [resolved]=await Promise.all([reply(p,'/convert/requests/abandon'),click(p,'.resolve-small')])
     assert.equal(resolved.status(),200)
     r=(await resolved.json()).item
   }else{
     assert.equal(res.status(),200)
     r=await res.json()
     assert.equal(r.id,quote.id)
   }
   assert.equal(r.items.length,4)
   await wait(p,'.small-detail',r.id)
   await fit(p)
   await capture(p,'小额兑换-回执')
   stage='child receipt'
   await click(p,'.fill-link')
   await wait(p,'.convert-proof',r.items[0].fill)
   await wait(p,'.convert-proof','闪兑到账')
   await capture(p,'小额兑换-单笔流水')
   await click(p,'.batch-link')
   await wait(p,'.batch-row','0.0441 BNB')
   await wait(p,'.cool','下次可兑换')
   await capture(p,'小额兑换-记录')
   await click(p,'.batch-row')
   await wait(p,'.small-detail',r.id)
   stage='transfer'
   await click(p,'.small-transfer')
   await wait(p,'.source-pay','小额兑换到账 0.0441 BNB')
   await click(p,'.fill-payment')
   await click(p,'.btn.primary','预览划转')
   await wait(p,'.sheet','0.0441 BNB')
   await wait(p,'.sheet','现货账户 → 合约账户')
   await fit(p)
   await capture(p,'小额兑换-划转')
   const [moved]=await Promise.all([commandReply(p,'transfer'),click(p,'.sheet .primary','确认划转')])
   assert.equal(moved.status(),200)
   await wait(p,'.fund-support','咨询刚完成的划转')
   stage='filters'
   await p.goto(url('small'))
   await wait(p,'.cool','下次可兑换')
   await wait(p,'.batch-row','0.0441 BNB')
   await click(p,'.small-history .chip','BTC')
   await wait(p,'.small-history .chip.active','BTC')
   await wait(p,'.small-history','暂无兑换记录')
   await click(p,'.small-history .chip','BNB')
   await wait(p,'.batch-row','0.0441 BNB')
   await click(p,'.batch-row')
   stage='fee settings'
   await click(p,'.small-detail .text-btn','BNB 手续费抵扣')
   await wait(p,'.futures-setting','0.0441')
   await click(p,'.bnb-small')
   await click(p,'.batch-row')
   await wait(p,'.small-detail',r.id)
   stage='support'
   await click(p,'.small-support')
   await wait(p,'body','小额兑换凭证')
   await field(p,'.support-note textarea,textarea.support-note','请核对这批兑换的四笔成交和手续费')
   const [t]=await Promise.all([commandReply(p,'ticket'),click(p,'.submit-support-case')])
   assert.equal(t.status(),200)
   await p.goto(origin+'/#/pages/support/index')
   await click(p,'.page-head .btn','新建会话')
   await click(p,'.pick-support-record')
   await click(p,'.support-groups .tab','资金')
   await click(p,'.support-types .chip','小额兑换')
   await wait(p,'.support-record-option','0.0441 BNB')
   await fit(p)
   await p.waitForFunction(()=>!document.body.innerText.includes('划转已完成'))
   await capture(p,'小额兑换-客服选单')
   await click(p,'.support-record-option','0.0441 BNB')
   await click(p,'.resume-support')
   await wait(p,'body','请核对这批兑换')
   const a=await client(1420)
   stage='agent login'
   await deskLogin(a,origin,q.support,q.mailbox)
   stage='agent verification'
   await click(a,'.thread','小额兑换咨询')
   await click(a,'button','接入会话')
   await click(a,'.support-case-card summary','小额兑换凭证')
   for(const x of r.items)await wait(a,'.support-case-card',x.fill)
   await field(a,'.composer textarea','核对完成，服务费共 0.0009 BNB，四笔实收共 0.0441 BNB。')
   await click(a,'.composer button','发送')
   await wait(a,'.messages','核对完成')
   await p.bringToFront()
   await wait(p,'body','核对完成')
   await a.bringToFront()
   await capture(a,'小额兑换-客服')
   stage='staff verification'
   active=d
   await d.bringToFront()
   await click(d,'button','小额兑换')
   await wait(d,'.small-records','0.0441 BNB')
   await field(d,'.small-filters [aria-label="顾客 UID"]',q.uid)
   await field(d,'.small-filters [aria-label="批次或成交编号"]',r.items[1].fill)
   await d.select('.small-filters select','BNB')
   await click(d,'.small-filters button','查询')
   await wait(d,'.small-records','0.0009 BNB')
   await capture(d,'小额兑换-管理列表')
   await click(d,'.show-small')
   await wait(d,'.small-facts',r.id)
   await capture(d,'小额兑换-管理回执')
   await click(d,'.show-small-fill')
   await wait(d,'.convert-receipt',r.items[0].fill)
   await wait(d,'.convert-receipt','闪兑库存支出')
   await capture(d,'小额兑换-库存流水')
   await click(d,'dialog button','关闭')
   await click(d,'button','核对闪兑账本')
   await wait(d,'body','小额兑换 1 批 · 批次差异 0')
   assert.deepEqual(errors,[])
   for(const route of ['/convert/small','/convert/small/history','/convert/small/quote','/command','/staff/convert/audit'])assert.ok(signedRoutes.has(route),route)
   assert.equal(signedRoutes.has('/convert/requests/abandon'),q.drop)
   console.log('Signed wallet, exchange, transfer, agent and admin checked.',q.drop?'Expired and recovered.':'Direct reply.')
 }catch(e){
   console.error('Small balance exchange failed at',stage,errors)
   if(!stage.includes('login'))await capture(active,'small-debug')
   throw e
 }
}
