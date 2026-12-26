const assert=require('node:assert/strict')
const fs=require('node:fs')
const path=require('node:path')
const {openApp}=require('./android_app_client.cjs')
const cfg=JSON.parse(fs.readFileSync(0,'utf8'))

async function main(){
  const app=await openApp(cfg)
  const {select,tap,input,wait,shot}=app
  let stage='登录'
  try {
    await app.login()
    await tap('.secondary-bar [aria-label="返回"]')
    await select('.bottomnav')
    await tap('.bottomitem','交易')
    await select('.primary-order-price')
    stage='填写限价和止损'
    await input('.primary-order-price input','2000')
    await input('.primary-order-quantity input','0.1')
    await tap('.follow-switch')
    await tap('.condition-legs .chip','单独止损')
    await input('.input-stopLoss-trigger input','1900')
    await input('.input-stopLoss-price input','1850')
    await tap('.condition-leg .chip','IOC')
    await wait(()=>[...document.querySelectorAll('.follow-editor .chip.on')].some(e=>e.innerText.includes('锁定成交所得')))
    await tap('.btn.buy','买入 ETH')
    await wait(()=>document.querySelector('.follow-review')?.innerText.includes('逐笔锁定买入所得'))
    await tap('.sheet .btn.primary','确认提交')
    stage='查看组合回执'
    await tap('.follow-status .chip','查看本组委托')
    await select('.order-lists')
    await wait(()=>document.querySelector('.order-lists .list-record')?.innerText.includes('锁定成交所得 · OPO'))
    fs.writeFileSync(path.join(cfg.scratch,'placed'),'')
    const visible=async(text)=>wait(t=>document.querySelector('.order-lists .list-record')?.innerText.includes(t),text)
    stage='核对部分成交'
    await visible('已为后续卖单锁定 0.039948 ETH')
    shot('2206123SC-OPO部分成交锁定')
    if(cfg.reduceWorking){
      stage='保留顺位调低主单余量'
      await tap('.list-resize-entry','调整组合数量');await select('.list-resize')
      await input('.list-size-input input','0.03');await tap('.list-size-review','核对减量')
      await wait(()=>document.querySelector('.list-resize').innerText.includes('解除冻结 60 USDT'))
      shot('2206123SC-组合主单保留顺位减量')
      await tap('.list-size-confirm','确认减量');await wait(()=>document.querySelector('.list-resize').innerText.includes('数量调整已受理'))
      await wait(()=>document.querySelector('.list-resize').innerText.includes('已锁定成交所得 0.039948 ETH'))
      shot('2206123SC-组合主单减量回执')
      await tap('.sheet[aria-label="组合委托数量"] > .sheet-head [aria-label="关闭"]')
    }
    fs.writeFileSync(path.join(cfg.scratch,'partial'),'')
    stage='核对后续委托和尾数'
    await visible(cfg.reduceWorking?'转入后续委托 0.0699 · 退回可用 0.000009 ETH':'转入后续委托 0.0998 · 退回可用 0.00007 ETH')
    shot(cfg.reduceWorking?'2206123SC-组合减量后止损结转':'2206123SC-OPO止损资金结转')
    fs.writeFileSync(path.join(cfg.scratch,'armed'),'')
    stage='核对止损实际成交'
    await visible(cfg.reduceWorking?'后续成交 0.0699 ETH':'后续成交 0.0998 ETH')
    assert((await app.page.$eval('.order-lists .list-record',el=>el.innerText)).includes('已触发止损'))
    if(cfg.reduceWorking){
      stage='钱包流水单笔减量回执'
      await tap('.history-tabs .tab','资金流水');await select('.journal-entry')
      await tap('.list-row','改单退回多余冻结','.journal-entry');await tap('.list-flow-proof','查看组合减量回执')
      await wait(()=>document.querySelector('.list-flow')?.innerText.includes('0.06 → 0.03 ETH') && document.querySelector('.list-flow')?.innerText.includes('60 USDT'))
      shot('2206123SC-钱包流水核对组合减量')
      await tap('.list-flow .text-btn','查看本组委托');await select('.order-lists');await visible('后续成交 0.0699 ETH')
    }
    console.log('Android verified owned OPO entry, each partial hold, step dust, IOC stop and final fill')
  } catch(e){
    console.error(stage,e.message)
    if(app.page)console.error(await app.page.evaluate(()=>({
      header:document.querySelector('.h2,.h1')?.innerText,
      account:!!document.querySelector('.auth-panel'), trade:document.querySelector('.btn.buy')?.innerText,
      choices:[...document.querySelectorAll('.follow-editor .chip.on')].map(e=>e.innerText),
      issue:document.querySelector('.warning-text,.order-lists [role=alert]')?.innerText,
      sheet:document.querySelector('.sheet-head')?.innerText,
      summary:document.querySelector('.proceeds')?.innerText
    })).catch(()=>({})))
    throw e
  } finally {await app.close()}
}
main().catch(()=>{process.exitCode=1})
