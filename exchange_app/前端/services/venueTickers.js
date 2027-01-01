import { computed, shallowReactive, watch } from 'vue'
import { request } from './platform.js'
import { chartAppVisible, useChartVisibility } from '../components/chart/navigation.js'
import { emptyVenueTicker, isVenueTicker, readTickerBatch, venuePairs } from '../utils/marketTickers.js'

const batches=shallowReactive({}), errors=shallowReactive({}), pending=new Map()
export function refreshVenueTickers(source) {
  if (!isVenueTicker(source)) return Promise.resolve()
  if (pending.has(source)) return pending.get(source)
  const task=request('/markets/tickers?source='+source)
    .then(raw=>{
      const batch=readTickerBatch(raw,source,venuePairs(source))
      if(!batches[source] || batch.checkedAt>=batches[source].checkedAt)batches[source]=batch
      errors[source]=''
    }).catch(e=>{errors[source]=e?.message || '暂时无法读取站内行情'})
    .finally(()=>pending.delete(source))
  pending.set(source,task)
  return task
}
export function useVenueTickers(source, ownerPage) {
  const visible=ownerPage ? computed(()=>chartAppVisible.value && ownerPage.value) : useChartVisibility()
  watch([source,visible],([value,active],_,onCleanup)=>{
    if(!active || !isVenueTicker(value))return
    void refreshVenueTickers(value)
    const timer=setInterval(()=>refreshVenueTickers(value),5000)
    onCleanup(()=>clearInterval(timer))
  },{immediate:true})
  const batch=computed(()=>batches[source.value])
  const rows=computed(()=>isVenueTicker(source.value) ? venuePairs(source.value).map(s=>
    batch.value?.rows[s] || emptyVenueTicker(s,source.value)) : [])
  return {rows,batch,error:computed(()=>errors[source.value]||''),retry:()=>refreshVenueTickers(source.value)}
}
