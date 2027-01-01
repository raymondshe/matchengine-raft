const assert=require('node:assert/strict')
module.exports=async function({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes}){
 let stage='login',active
 const dropResponse=q.loseReverse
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
     const issues=await p.evaluate(()=>[document.documentElement,...document.querySelectorAll('.risk-grid,.risk-actions,.risk-sheet,.lot-actions,.lot-card,.reverse-panel,.row-line,.switching,.compare,.choices,.reverse-detail,.support-types,.support-receipt,.history-row')]
        .filter(e=>e.scrollWidth>e.clientWidth+2).map(e=>e.className))
     assert.deepEqual(issues,[],stage+' '+w+' '+JSON.stringify(issues))
   }
 }
 try{
   const p=await client(390)
   await customerLogin(p,origin)
   const url=(screen,extra='')=>origin+'/#/pages/platform/index?screen='+screen+extra

   stage='chart'
   const trading=origin+'/#/pages/main/main?tab=futures&symbol=SOLUSDT'
   await p.goto(trading)
   // Hold the initial candle request. The pointer target must not move
   // when the tool panel receives its first priced candle.
   let release,held=false
   if(dropResponse){
     const gate=new Promise(resolve=>{release=resolve})
     q.holdCandles=()=>{held=true;return gate}
   }
   await click(p,'.live-chart-toggle','展开 K 线')
   await click(p,'.more-chart-tools')
   if(dropResponse){
     const rect=()=>p.$eval('.risk-toggle',el=>{
       const r=el.getBoundingClientRect()
       return [r.x,r.y,r.width,r.height]
     })
     await p.waitForSelector('.risk-toggle',{visible:true})
     const old=await rect()
     assert.ok(held)
     assert.equal(await p.$('.chart-panel .quote-line'),null)
     delete q.holdCandles
     release()
     await p.waitForSelector('.chart-panel .quote-line',{visible:true})
     assert.deepEqual(await rect(),old)
   }
   await click(p,'.risk-toggle')
   await wait(p,'.risk-open','多仓')
   await click(p,'.risk-open')
   await p.waitForSelector('.chart-reverse:not([disabled])',{visible:true})
   await fit(p)
   await p.$eval('.chart-reverse',el=>el.scrollIntoView({block:'center'}))
   await capture(p,'合约反手-K线持仓')
   await click(p,'.chart-reverse')
   await wait(p,'.reversal-entry','SOL/USDT 永续')
   assert.ok(p.url().includes(q.lot))
   stage='position'
   await p.goto(trading)
   await p.waitForSelector('.lot-reverse',{visible:true})
   await fit(p)
   await p.$eval('.lot-card',el=>el.scrollIntoView({block:'center'}))
   await capture(p,'合约反手-持仓')
   await click(p,'.lot-reverse')
   stage='settings'
   await wait(p,'.reversal-entry','SOL/USDT 永续')
   await click(p,'.rev-lev','5×')
   await wait(p,'.rev-lev.on','5×')
   await wait(p,'.rev-band.on','1%')
   await fit(p)
   await capture(p,'合约反手-设置')
   stage='preview'
   const [preview]=await Promise.all([reply(p,'/positions/reversals/preview'),click(p,'.preview-reverse')])
   assert.equal(preview.status(),200)
   const {terms}=await preview.json()
   assert.equal(terms.request.contract,q.lot)
   assert.equal(terms.open.average,'99.2')
   assert.equal(terms.close.average,'100.4')
   assert.equal(terms.freeAfter,'180.3604')
   await wait(p,'.reverse-detail','原仓 1 项')
   await fit(p)
   await capture(p,'合约反手-确认')
   stage=dropResponse?'lost response':'direct response'
   const [submitted]=await Promise.all([commandReply(p,'position_reverse'),click(p,'.submit-reverse')])
   let rec
   if(dropResponse){
     assert.equal(submitted.status(),503)
     await wait(p,'.pending-reverse','核对原请求')
     await p.reload()
     await wait(p,'.pending-reverse','核对原请求')
     await fit(p)
     await capture(p,'合约反手-断线核对')
     stage='recover'
     const [resolved]=await Promise.all([reply(p,'/positions/reversals/resolve'),click(p,'.resolve-reverse')])
     rec=(await resolved.json()).item
   }else{
     assert.equal(submitted.status(),200)
     rec=await submitted.json()
   }
   assert.equal(rec.id,terms.id)
   assert.equal(rec.lots.length,2)
   await wait(p,'.reverse-detail',terms.id)
   await fit(p)
   await capture(p,'合约反手-回执')
   stage='fills'
   for (const [side,id] of [['open',rec.openOrder],['close',rec.closeOrder]]){
      await click(p,'.rev-'+side+'-trades')
      await wait(p,'.scope-summary','指定委托')
      await p.waitForFunction(()=>document.querySelectorAll('.trade-record').length===2)
      if(side==='open')await capture(p,'合约反手-新仓成交')
      await click(p,'.open-order-receipt','原委托')
      await wait(p,'.order-reversal',side==='open'?'反手开仓':'反手平仓')
      await click(p,'.order-reversal')
      await wait(p,'.history-row','多转空')
      await click(p,'.history-row')
      await wait(p,'.reverse-detail',terms.id)
   }
   stage='new position'
   await click(p,'.rev-guard')
   await wait(p,'.guard','SOL')
   await wait(p,'.guard','5×')
   await capture(p,'合约反手-新仓保护')
   await p.goto(url('reverse'))
   await click(p,'.reversal-history .chip','BTC')
   await wait(p,'.reversal-history','暂无反手记录')
   await click(p,'.reversal-history .chip','SOL')
   await wait(p,'.history-row','多转空')
   await capture(p,'合约反手-记录')
   await click(p,'.history-row')
   await wait(p,'.reverse-detail',terms.id)
   stage='support case'
   await click(p,'.rev-support')
   await wait(p,'body','合约反手凭证')
   await field(p,'.support-note textarea,textarea.support-note','请核对反手成交与新仓保证金')
   const [t]=await Promise.all([commandReply(p,'ticket'),click(p,'.submit-support-case')])
   assert.equal(t.status(),200)
   await p.goto(origin+'/#/pages/support/index')
   await click(p,'.page-head .btn','新建会话')
   await click(p,'.pick-support-record')
   await click(p,'.support-groups .tab','交易')
   await click(p,'.support-types .chip','合约反手')
   await wait(p,'.support-record-option','SOL/USDT')
   await fit(p)
   await click(p,'.support-record-option')
   await click(p,'.resume-support')
   await wait(p,'body','请核对反手成交')
   const a=await client(1430)
   stage='agent login'
   await deskLogin(a,origin,q.support,q.mailbox)
   stage='agent proof'
   await click(a,'.thread','合约反手咨询')
   await click(a,'button','接入会话')
   await click(a,'.support-case-card summary','合约反手凭证')
   await wait(a,'.support-case-card',rec.openOrder)
   await wait(a,'.support-case-card',rec.closeOrder)
   assert.ok(!await a.$eval('.support-case-card',el=>el.innerText.includes('180.3604')))
   await field(a,'.composer textarea','已核对两笔成交，原多仓已平，反向开仓共 1 SOL，新仓保证金合计 19.84 USDT。')
   await click(a,'.composer button','发送')
   await wait(a,'.messages','已核对两笔成交')
   await p.bringToFront()
   await wait(p,'body','已核对两笔成交')
   await a.bringToFront()
   await capture(a,'合约反手-客服')
   const d=await client(1450)
   stage='admin login'
   await deskLogin(d,origin,q.admin,q.mailbox)
   stage='admin review'
   await click(d,'[data-section=trading]')
   await click(d,'button','合约反手')
   await wait(d,'.exit-records','99.2')
   await field(d,'.exit-filters [aria-label="顾客 UID"]',q.uid)
   await field(d,'.exit-filters [aria-label="业务编号"]',rec.closeOrder)
   await click(d,'.exit-filters button','查询')
   await wait(d,'.exit-records','100.4')
   await capture(d,'合约反手-管理列表')
   await click(d,'.exit-check')
   await wait(d,'.exit-facts',rec.closeOrder)
   await wait(d,'.exit-facts',rec.openOrder)
   await capture(d,'合约反手-管理回执')
   await click(d,'.exit-facts button','关闭')
   await click(d,'button','核对总账')
   await wait(d,'dialog','1 笔合约反手')
   await wait(d,'dialog','对账差异 0 项')
   assert.deepEqual(errors,[])
   for(const route of ['/positions/reversals','/positions/reversals/preview','/command'])assert.ok(signedRoutes.has(route),route)
   assert.equal(signedRoutes.has('/positions/reversals/resolve'),dropResponse)
   console.log('Chart entry and reversal checked across three clients.',dropResponse?'Recovered a dropped success.':'Direct success.')
 }catch(e){
   console.error('Reversal verification failed at',stage,errors)
   if(!stage.includes('login'))await capture(active,'reverse-debug')
   throw e
 }
}
