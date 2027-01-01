import {computed,inject,provide,ref,shallowRef,watch,onScopeDispose} from 'vue'
import {validRisk,validPolicy,riskLifetime} from '../utils/isolatedRisk.js'
import {validLimits} from '../utils/marginLimits.js'
import {isolatedAccount} from '../utils/venueMarkets.js'
import {profile,refresh,request,syncedAt,token} from './platform.js'

const marginRiskContext=Symbol('margin-risk')
export function useMarginAccount(symbol,owner,visible,provideToChildren=false) {
  const parent=inject(marginRiskContext,null),sample=shallowRef(null),received=ref(0),error=ref(''),ownFresh=ref(false)
  const shared=computed(()=>!!parent && parent.symbol.value===symbol.value && parent.owner.value===owner.value)
  const own=computed(()=>token.value && owner.value===profile.value?.user?.id ? isolatedAccount(profile.value,symbol.value) : null)
  const current=computed(()=>sample.value && (sample.value.risk.asOfMs >= (own.value?.risk?.asOfMs || 0)) ? sample.value : own.value)
  const account=computed(()=>shared.value?parent.account.value:current.value)
  const fresh=computed(()=>shared.value?parent.fresh.value:ownFresh.value)
  let generation=0,timer,expiry
  const context=computed(()=>visible.value && !shared.value && token.value && owner.value && owner.value===profile.value?.user?.id && symbol.value ?
    JSON.stringify([token.value,owner.value,symbol.value]):'')
  function checkAge(){
    clearTimeout(expiry)
    const arrival=sample.value && current.value===sample.value ? received.value : syncedAt.value
    const left=riskLifetime(current.value)-Math.max(0,Date.now()-arrival)
    ownFresh.value=!!context.value && !error.value && arrival>0 && left>0
    if(ownFresh.value)expiry=setTimeout(checkAge,left+1)
  }
  async function read(){
    if(shared.value)return parent.read()
    if(!context.value)return
    clearTimeout(timer)
    const v=++generation, selected=symbol.value, customer=owner.value
    try{
      const r=await request('/margin/risk?symbol='+encodeURIComponent(selected))
      if(v!==generation)return
      if(r.owner!==customer || r.symbol!==selected || !validRisk(r.account,selected) || !validPolicy(r.account.autoTopUp) || (r.account.leverageLimit && !validLimits(r.account,selected)))throw Error('风险资料与所选逐仓不符')
      received.value=Date.now();sample.value=r.account;error.value=''
      const old=own.value
      if(old && (old.leverageLimit?.revision!==r.account.leverageLimit?.revision || [selected,'USDT'].some(coin=>old.assets[coin].free!==r.account.assets[coin].free || old.assets[coin].held!==r.account.assets[coin].held || old.assets[coin].principal!==r.account.assets[coin].principal))) refresh(false)
    }catch(e){if(v===generation)error.value=e.message}
    finally{if(v===generation){checkAge();timer=setTimeout(read,4000)}}
  }
  watch(context,()=>{
    ++generation;clearTimeout(timer);sample.value=null;received.value=0;error.value=''
    checkAge()
    if(context.value)read()
  },{immediate:true,flush:'sync'})
  watch([current,received,syncedAt,error],checkAge,{flush:'sync'})
  onScopeDispose(()=>{++generation;clearTimeout(timer);clearTimeout(expiry)})
  const live={symbol,owner,account,fresh,read,error:computed(()=>shared.value?parent.error.value:error.value)}
  if(provideToChildren)provide(marginRiskContext,live)
  return live
}
