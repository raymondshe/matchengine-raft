const fs=require('node:fs')
const path=require('node:path')
const assert=require('node:assert/strict')
module.exports=async function({q,browser,origin,field,click,commandReply,customerLogin,deskLogin,capture,signedRoutes}){
  const errors=[]
  async function client(width,height) {
    const ctx=await browser.createBrowserContext()
    const p=await ctx.newPage()
    p.on('pageerror',e=>errors.push(e.message.slice(0,110)))
    p.setDefaultTimeout(13000)
    await p.setViewport({width,height,isMobile:width<600,hasTouch:width<600})
    return p
  }
  const customer=await client(390,844)
  const waitText=(p,s,t)=>p.waitForFunction((s,t)=>document.querySelector(s)?.innerText.includes(t),{},s,t)
  const value=q.holding?'0.01':q.limits?'0.002':'0.005'
  const shot=(page,title)=>capture(page,(q.holding?'持币保护-':q.limits?'抵扣规则-':'XLAN-')+title)
  let stage='customer'
  try{
    await customerLogin(customer,origin)
    await customer.goto(origin+'/#/pages/platform/index?screen=account')
    await customer.waitForSelector('.list-row')
    const enter=await customer.waitForFunction(()=>Array.from(document.querySelectorAll('.list-row')).find(el=>el.innerText.includes('星澜币'))?.querySelector('.text-btn'))
    await enter.asElement().click()
    await customer.waitForSelector('.xlan-off.selected')
    await click(customer,'.xlan-rates')
    await waitText(customer,'.sheet','0.05%')
    await waitText(customer,'.sheet','0.1%')
    await click(customer,'.sheet [aria-label="关闭"]')
    for(const mode of ['earn','auto']){
      stage=mode
      if(q.holding && mode==='auto'){
        stage='holding rule'
        await click(customer,'.limits-edit')
        await click(customer,'.limits-spot-auto')
        await click(customer,'.holding-fixed')
        await click(customer,'.holding-vip2')
        await waitText(customer,'.holding-plan','门槛 0.5')
        await waitText(customer,'.editor .preview','0 XLAN')
        for(const width of [320,360,430,390]){
          await customer.setViewport({width,height:844,isMobile:true,hasTouch:true})
          assert.equal(await customer.evaluate(()=>[...document.querySelectorAll('.sheet,.editor,.choices,.scope-row,.pill,.amount,.holding-plan')].every(x=>x.scrollWidth<=x.clientWidth+1)),true)
        }
        assert.ok(await customer.$eval('.limits-review',el=>el.getBoundingClientRect().bottom<=innerHeight))
        await shot(customer,'固定门槛')
        await field(customer,'.limits-reserve input','0.08')
        await click(customer,'.limits-review')
        await waitText(customer,'.holding-review','固定 0.5 XLAN')
        await click(customer,'.limits-save')
        await waitText(customer,'.limits-success','设置已保存')
        await waitText(customer,'.holding-summary','0.5 XLAN')
        await customer.reload()
        await waitText(customer,'.holding-summary','0.5 XLAN')
        await click(customer,'.limits-edit')
        await customer.waitForSelector('.holding-vip2.selected')
        await field(customer,'.limits-reserve input','0')
        await click(customer,'.holding-follow')
        await waitText(customer,'.editor .preview','0.01 XLAN')
        await waitText(customer,'.holding-plan','门槛 0.05')
        await shot(customer,'设置')
        await click(customer,'.limits-review')
        await waitText(customer,'.holding-review','自动跟随')
        await shot(customer,'确认')
        q.dropNextLimits=true
        const [saved]=await Promise.all([commandReply(customer,'set_xlan_rules'),click(customer,'.limits-save')])
        assert.equal(saved.status(),503)
        await waitText(customer,'.limits-success','已从设置记录核实')
        await waitText(customer,'.holding-summary','0.05 XLAN')
        await click(customer,'.limits-history')
        await waitText(customer,'.change','持币保护 · 自动跟随')
        await shot(customer,'设置记录')
        await click(customer,'.limits-reuse')
        await customer.waitForSelector('.holding-vip2.selected')
        await waitText(customer,'.editor .preview','0 XLAN')
        await click(customer,'.limits-reset')
        await customer.waitForSelector('.holding-off.selected')
        await click(customer,'.sheet [aria-label="关闭"]')
        await waitText(customer,'.holding-summary','0.05 XLAN')
        stage='holding preview'
        await customer.goto(origin+'/#/pages/main/main')
        await click(customer,'.bottomitem','交易')
        await field(customer,'.primary-order-price input','2000')
        await field(customer,'.primary-order-quantity input','0.1')
        await click(customer,'.btn.buy','买入 ETH')
        await waitText(customer,'.holding-hint','持币门槛 0.05')
        await waitText(customer,'.xlan-hint','0.000005 ETH')
        await waitText(customer,'.xlan-hint','持币保护')
        await customer.$eval('.xlan-hint',el=>el.scrollIntoView({block:'center'}))
        await shot(customer,'下单试算')
        await customer.goto(origin+'/#/pages/platform/index?screen=xlan')
        await customer.waitForSelector('.holding-summary')
        stage='held second fill'
      }else if(q.limits && mode==='auto'){
        await click(customer,'.limits-edit')
        await click(customer,'.limits-spot-auto')
        await click(customer,'.limits-perp-off')
        await field(customer,'.limits-reserve input','0.001')
        await field(customer,'.limits-day input','0.002')
        await waitText(customer,'.editor .preview','0.002 XLAN')
        for(const width of [320,360,430,390]){
          await customer.setViewport({width,height:844,isMobile:true,hasTouch:true})
          assert.equal(await customer.evaluate(()=>[...document.querySelectorAll('.sheet,.editor,.choices,.scope-row,.pill,.amount')].every(x=>x.scrollWidth<=x.clientWidth+1)),true)
        }
        await shot(customer,'分市场设置')
        await click(customer,'.limits-review')
        await waitText(customer,'.sheet','下一笔成交')
        await shot(customer,'确认')
        q.dropNextLimits=true
        const [r]=await Promise.all([commandReply(customer,'set_xlan_rules'),click(customer,'.limits-save')])
        assert.equal(r.status(),503)
        await waitText(customer,'.limits-success','已从设置记录核实')
        await click(customer,'.limits-history')
        await customer.waitForFunction(()=>document.querySelectorAll('.change').length===2)
        await shot(customer,'设置记录')
        await click(customer,'.limits-reuse')
        await waitText(customer,'.sheet','三个市场')
        await click(customer,'.sheet [aria-label="关闭"]')
        stage='order preview'
        await customer.goto(origin+'/#/pages/main/main')
        await click(customer,'.bottomitem','交易')
        await field(customer,'.primary-order-price input','2000')
        await field(customer,'.primary-order-quantity input','0.05')
        await click(customer,'.btn.buy','买入 ETH')
        await waitText(customer,'.xlan-hint','0.002 XLAN')
        await waitText(customer,'.xlan-hint','0.000001 ETH')
        await waitText(customer,'.xlan-hint','每日抵扣上限')
        await customer.$eval('.xlan-hint',el=>el.scrollIntoView({block:'center'}))
        await shot(customer,'下单试算')
        stage='margin preview'
        await customer.goto(origin+'/#/pages/platform/index?screen=margin&symbol=ETH')
        await field(customer,'.primary-order-price input','2000')
        await field(customer,'.primary-order-quantity input','0.05')
        await click(customer,'.btn.buy','买入 ETH')
        await waitText(customer,'.xlan-hint','逐仓 · XLAN 只累积')
        await waitText(customer,'.xlan-hint','+0.005 XLAN')
        await customer.$eval('.xlan-hint',el=>el.scrollIntoView({block:'center'}))
        await shot(customer,'逐仓试算')
        stage='futures opt out'
        const perp=origin+'/#/pages/main/main?tab=futures&symbol=SOLUSDT'
        const futuresReview=async()=>{
          await customer.goto(perp)
          await field(customer,'.primary-order-price input','100')
          await field(customer,'.primary-order-quantity input','1')
          await click(customer,'.btn.buy','买入 / 多 SOL')
          await waitText(customer,'.fee-preview','0.05%')
        }
        await futuresReview()
        assert.equal(await customer.$('.xlan-hint'),null)
        stage='futures enable'
        await customer.goto(origin+'/#/pages/platform/index?screen=xlan')
        await click(customer,'.limits-edit')
        await click(customer,'.limits-perp-auto')
        await click(customer,'.limits-review')
        await click(customer,'.limits-save')
        await waitText(customer,'.limits-success','设置已保存')
        await futuresReview()
        await waitText(customer,'.xlan-hint','永续 · XLAN 自动抵扣')
        await waitText(customer,'.xlan-hint','返 0.002 USDT')
        await customer.$eval('.xlan-hint',el=>el.scrollIntoView({block:'center'}))
        await shot(customer,'永续试算')
        await customer.goto(origin+'/#/pages/platform/index?screen=xlan')
        await customer.waitForSelector('.limits-history')
        stage='other partial fill'
      }else{
      await click(customer,'.xlan-'+mode)
      const [r]=await Promise.all([commandReply(customer,'set_xlan_mode'),click(customer,'.xlan-confirm')])
      assert.equal(r.status(),200)
      await customer.waitForSelector('.xlan-'+mode+'.selected')
      }
      fs.writeFileSync(path.join(q.flags,mode),'')
      for(let n=0;n<120 && !fs.existsSync(path.join(q.flags,mode+'.ready'));n++)await new Promise(done=>setTimeout(done,100))
      await click(customer,'.xlan-page .text-btn','刷新')
      await waitText(customer,'.xlan-entry',mode==='earn'?(q.holding?'+0.06 XLAN':'+0.005 XLAN'):'-'+value+' XLAN')
    }
    stage='balance'
    await waitText(customer,'.xlan-entry','+'+value+' USDT')
    await click(customer,'.xlan-detail')
    await waitText(customer,'.proof','凭证编号')
    if(q.holding){
      await waitText(customer,'.holding-proof','自动跟随')
      await waitText(customer,'.proof','持有合计 0.05 XLAN')
      await customer.$eval('.limit-proof',el=>el.scrollIntoView({block:'center'}))
    }
    if(q.limits){
      await waitText(customer,'.limit-proof','每日抵扣上限')
      await customer.$eval('.limit-proof', el=>el.scrollIntoView({block:'center'}))
    }
    await shot(customer,'顾客权益')
    for(const width of [320,360,390,430]){
      await customer.setViewport({width,height:844,isMobile:true,hasTouch:true})
      assert.equal(await customer.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1 && Array.from(document.querySelectorAll('.xlan-page .panel')).every(p=>p.scrollWidth<=p.clientWidth+1)),true)
    }
    stage='source'
    await click(customer,'.xlan-trade')
    await waitText(customer,'.trade-record','返还 '+value+' USDT')
    await click(customer,'.trade-record .xlan-link')
    await waitText(customer,'.xlan-entry','+'+value+' USDT')
    assert.equal(await customer.$$eval('.xlan-entry',e=>e.length),1)
    stage='ticket'
    await click(customer,'.xlan-help')
    await field(customer,'.support-note textarea,textarea.support-note','请帮我核对星澜币返还')
    const [sent]=await Promise.all([commandReply(customer,'ticket'),click(customer,'.submit-support-case')])
    assert.equal(sent.status(),200)
    stage='support'
    const agent=await client(1370,920)
    await deskLogin(agent,origin,q.support,q.mailbox)
    assert.equal(await agent.$('[data-section="xlan"]'),null)
    await click(agent,'.thread','星澜币')
    await click(agent,'button','接入会话')
    await click(agent,'.support-case-card summary','星澜币')
    await waitText(agent,'.support-case-card',q.order)
    await waitText(agent,'.support-case-card',value+' USDT')
    if(q.limits){
      await waitText(agent,'.support-case-card','每日抵扣上限')
      assert.doesNotMatch(await agent.$eval('.support-case-card',el=>el.innerText),/0\.001 XLAN|当日累计|抵扣前可用/)
    }
    if(q.holding){
      await waitText(agent,'.support-case-card','持币保护')
      assert.doesNotMatch(await agent.$eval('.support-case-card',el=>el.innerText),/自动跟随|门槛|锁仓|实际保留|抵扣前可用/)
    }
    await shot(agent,'客服核对')
    await field(agent,'.composer textarea','已核对本单，'+value+' USDT 已返还到资金账户。')
    const [answer]=await Promise.all([commandReply(agent,'message'),click(agent,'.composer button','发送')])
    assert.equal(answer.status(),200)
    await customer.bringToFront()
    await waitText(customer,'body','已核对本单')
    stage='admin'
    const admin=await client(1450,930)
    await deskLogin(admin,origin,q.admin,q.mailbox)
    await click(admin,'[data-section="xlan"]')
    await field(admin,'input[aria-label="账户 UID"]',q.uid)
    await field(admin,'input[aria-label="凭证或委托编号"]',q.order)
    await click(admin,'.xlan-filters button','查询')
    await admin.waitForFunction(()=>document.querySelectorAll('.xlan-records tbody tr').length===2)
    await click(admin,'button','核对发行和手续费')
    await waitText(admin,'.xlan-result','核对通过')
    assert.doesNotMatch(await admin.$eval('body',el=>el.innerText),/\b(null|undefined)\b/)
    if(q.limits) {
      await click(admin,'.xlan-settings summary')
      await waitText(admin,'.xlan-settings','0.001')
    }
    if(q.holding){
      await click(admin,'.xlan-settings summary')
      await waitText(admin,'.xlan-settings','自动跟随')
    }
    await shot(admin,'管理对账')
    await click(admin,'.xlan-records button','查看凭证')
    await waitText(admin,'dialog.xlan-detail',q.uid)
    if(q.limits){
      await waitText(admin,'dialog.xlan-detail','每日抵扣上限')
      await shot(admin,'管理凭证')
    }
    if(q.holding){
      await waitText(admin,'dialog.xlan-detail','自动跟随')
      await waitText(admin,'dialog.xlan-detail','当笔门槛')
      await shot(admin,'管理凭证')
    }
    assert.ok(signedRoutes.has('/fees/xlan') && signedRoutes.has('/fees/xlan/admin'))
    assert.deepEqual(errors,[])
    console.log('Signed UI passed for two partial fills, mobile layouts, support reply and administrator reconciliation')
  }catch(e){
    console.error('XLAN stage',stage,errors)
    await capture(customer,'XLAN-debug')
    throw e
  }
}
