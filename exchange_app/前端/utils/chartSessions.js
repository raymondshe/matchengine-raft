import {dateInput,explicitChartZone,periodName,zoneName} from './chart.js'

export const sessionStorageKey='exchange.chart.daily-sessions.v1'
export const maxSessions=8
export function sessionPreset(from,to,zone,frame,fromFold='earlier',toFold='earlier'){
  if(!explicitChartZone(zone) || !(frame===null || (typeof frame==='string' && Object.prototype.hasOwnProperty.call(periodName,frame))))return null
  if(![from,to].every(v=>typeof v==='string' && Number.isFinite(dateInput('2024-01-01',zone,v))))return null
  if (![fromFold,toFold].every(v=>v==='earlier'||v==='later')) return null
  const clock=v=>v.length===5?v+':00':v
  return {from:clock(from),to:clock(to),zone,frame,...(fromFold==='later'?{fromFold}:{}),...(toFold==='later'?{toFold}:{})}
}
export const sessionKey=p=>[p.zone,p.from,p.to,p.frame || 'auto',p.fromFold || 'earlier',p.toFold || 'earlier'].join('/')
export function readSessions(raw){
  if(!Array.isArray(raw))return []
  const seen=new Set(),values=[]
  for(const item of raw){
    const p=item && sessionPreset(item.from,item.to,item.zone,item.frame,item.fromFold,item.toFold)
    if(!p || seen.has(sessionKey(p)))continue
    seen.add(sessionKey(p));values.push(p)
    if(values.length===maxSessions)break
  }
  return values
}
export function saveSession(raw,p){
  const clean=p && sessionPreset(p.from,p.to,p.zone,p.frame,p.fromFold,p.toFold)
  if(!clean)throw Error('请先填写有效的时段')
  const other=readSessions(raw).filter(v=>sessionKey(v)!==sessionKey(clean))
  if(other.length>=maxSessions)throw Error('已存 8 个常用时段，请先移除一个')
  return [clean,...other]
}
export function sessionClockLabel(p){
  const clock=v=>v.endsWith(':00')?v.slice(0,5):v
  const folded=p.fromFold || p.toFold
  return clock(p.from)+(p.fromFold?'（第二次）':'')+' 至 '+(!folded && p.to<=p.from?'次日 ':'')+clock(p.to)+(p.toFold?'（第二次）':'')
}
export const sessionRuleLabel=p=>zoneName(p.zone)+' · '+(p.frame?'固定 '+periodName[p.frame]:'自动选择周期')
