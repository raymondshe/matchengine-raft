const assert=require('node:assert/strict')
module.exports=async function({q,browser,origin,field,click,reply,commandReply,customerLogin,deskLogin,capture,signedRoutes}){
 let active,stage='customer login'
 const errors=[]
 const size=(p,width)=>p.setViewport({width,height:width<600?860:990,isMobile:width<600,hasTouch:width<600})
 async function client(width){
   const ctx=await browser.createBrowserContext(),p=await ctx.newPage()
   p.setDefaultTimeout(13000)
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
       const elements=[document.documentElement,...document.querySelectorAll('.guard,.guard .pile,.guard .line,.coin-list,.numbers,.days,.protection-hint,.guard .sheet-content,.support-receipt')]
       return elements.filter(e=>e.scrollWidth>e.clientWidth+2||e.getBoundingClientRect().right>innerWidth+2).map(e=>[e.className,e.clientWidth,e.scrollWidth,e.getBoundingClientRect().right])
     })
     assert.deepEqual(issues,[],stage+' '+w+' '+JSON.stringify(issues))
   }
 }

 const fs=require('node:fs'),path=require('node:path')
 const top=p=>p.evaluate(()=>window.scrollTo(0,0))
 const base='/wallets/outbound'
 const put=(p,s,v)=>field(p,'.'+s+' input,input.'+s,v)
 async function submit(p,action,drop=false){
  const [r]=await Promise.all([reply(p,base+'/challenge'),click(p,'.send-guard')])
  const letter=await r.json()
  assert.equal(r.status(),200,letter.error)
  assert.equal(letter.terms.action,action)
  await wait(p,'.delivery','开发信箱')
  const email=fs.readFileSync(path.join(q.mailbox,letter.challenge+'.eml'),'utf8')
  const code=email.match(/验证码 (\d{8})/)[1]
  assert.ok(email.includes(letter.description))
  await put(p,'guard-mail',code)
  const [done]=await Promise.all([reply(p,base+'/confirm'),click(p,'.confirm-guard')])
  assert.equal(done.status(),drop?503:200)
  await p.waitForSelector('.edit-form',{hidden:true})
  if(drop){
    await wait(p,'.resume','上一次变更')
    const saved=await p.evaluate(()=>Object.keys(localStorage).filter(k=>k.includes('exchange.outbound')).map(k=>localStorage[k]))
    assert.equal(saved.length,1)
    assert.ok(!saved[0].includes('authenticatorCode')&&!saved[0].includes('challenge')&&!saved[0].includes('"code"'))
    await p.reload()
    await wait(p,'.resume','上一次变更')
    await capture(p,'转出-回执核对')
    const [resolved]=await Promise.all([reply(p,base+'/resolve'),click(p,'.resume-btn')])
    assert.equal(resolved.status(),200)
    const result=await resolved.json()
    assert.equal(result.closed,false)
  }
  await wait(p,'.entry','第 '+(Number(letter.terms.revision)+1)+' 次')
 }
 try{
  const p=await client(390)
  await customerLogin(p,origin)
  stage='wallet entry'
  await click(p,'.protection-hint','转出保护')
  await wait(p,'.quota-value','未设限额')
  await wait(p,'.entry','3.25')
  await fit(p)
  stage='first change'
  await click(p,'.limit-open')
  await put(p,'limit-input','21.5')
  await wait(p,'.edit-form','立即生效')
  await fit(p)
  await capture(p,'转出-设置')
  await submit(p,'limit',q.drop)
  await wait(p,'.quota-value','18.25')
  await click(p,'.tab-usage')
  await wait(p,'.entry','3.25')
  await top(p)
  await fit(p)
  await capture(p,'转出-用量')
  stage='link back to receipt'
  await click(p,'.open-ref')
  await wait(p,'.payments','3.25 USDT')
  await wait(p,'.payments .proof','收付单号')
  await p.goBack()
  await wait(p,'.quota-value','18.25')
  await click(p,'.asset-BTC')
  await wait(p,'.no-entries','暂无')
  await click(p,'.asset-USDT')
  await wait(p,'.entry','3.25')
  stage='deferred increase'
  await click(p,'.limit-open')
  await put(p,'limit-input','40')
  await wait(p,'.effect','24 小时后')
  await submit(p,'limit')
  await wait(p,'.pending-change','将调高至 40')
  await fit(p)
  await top(p)
  await capture(p,'转出-调高等待')
  stage='cancel increase'
  await click(p,'.cancel-open')
  await wait(p,'.effect','立即撤回')
  await submit(p,'cancel')
  await wait(p,'.limit-open','修改限额')
  await click(p,'.show-all')
  await wait(p,'.entry','第 1 次')
  stage='lock all'
  await click(p,'.lock-open')
  await click(p,'.day-3')
  await wait(p,'.effect','立即锁定 3 天')
  await fit(p)
  await capture(p,'转出-锁定确认')
  await submit(p,'lock')
  await wait(p,'.lock-box','已锁定全部转出')
  await fit(p)
  await top(p)
  await capture(p,'转出-已锁定')
  stage='support'
  await click(p,'.guard-support')
  await wait(p,'.support-receipt','转出保护凭证')
  await wait(p,'.support-receipt','第 4 次变更')
  await field(p,'.support-note textarea,textarea.support-note','锁定以后，已托管的订单还能放币吗？')
  await fit(p)
  await capture(p,'转出-咨询')
  const [s]=await Promise.all([commandReply(p,'ticket'),click(p,'.submit-support-case')])
  assert.equal(s.status(),200)
  stage='support login'
  const a=await client(1420)
  await deskLogin(a,origin,q.support,q.mailbox)
  stage='support desk'
  assert.equal(await a.$('[data-section=outbound]'),null)
  await click(a,'.thread','转出保护咨询')
  await click(a,'button','接入会话')
  await click(a,'.support-case-card summary','转出保护凭证')
  await wait(a,'.support-case-card','第 4 次')
  assert.ok(!(await a.$eval('.support-case-card',el=>el.innerText)).includes('21.5'))
  await field(a,'.composer textarea','已托管的订单仍可履约。请先核实实际到账，再按原订单流程放币。')
  await click(a,'.composer button','发送')
  await wait(a,'.messages','已托管的订单仍可履约')
  await capture(a,'转出-客服')
  await p.bringToFront()
  await wait(p,'body','已托管的订单仍可履约')
  await capture(p,'转出-答复')
  stage='admin login'
  const d=await client(1440)
  await deskLogin(d,origin,q.admin,q.mailbox)
  stage='admin'
  await click(d,'[data-section=outbound]')
  await wait(d,'.outbound-records','锁定 3 天')
  await field(d,'[aria-label="顾客 UID"]',q.uid)
  await click(d,'.outbound-query button','查询')
  await wait(d,'.outbound-summary','18.25')
  await wait(d,'.outbound-records','撤回变更')
  await capture(d,'转出-管理端')
  await click(d,'.outbound-records button','查看用量')
  await wait(d,'.outbound-records','3.25 USDT')
  await click(d,'.outbound-records button','查看设置')
  await wait(d,'.outbound-summary','18.25')
  await click(d,'button','核对总账')
  await wait(d,'dialog','4 次转出保护变更')
  await wait(d,'dialog','对账差异 0 项')
  await capture(d,'转出-总账')
  assert.deepEqual(errors,[])
  for(const uri of [base,base+'/usage',base+'/challenge',base+'/confirm','/command','/staff/ledger/audit'])assert.ok(signedRoutes.has(uri),uri)
  assert.equal(signedRoutes.has(base+'/resolve'),q.drop)
  console.log('Four widths, approvals, lock, support privacy, reply and staff ledger passed.',q.drop?'Recovered':'Direct')
 }catch(e){
  console.error('Outbound failed at',stage,errors)
  if(!stage.includes('login')&&active)await capture(active,'outbound-debug')
  throw e
 }
}
