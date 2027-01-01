import Decimal from 'decimal.js'

const Amount = Decimal.clone({precision:96})
const tick = new Amount('.01')
export const profileRows = [12,24,48,96]
export const areaTargets = [70,80,90]
const numeric = /^(?:0|[1-9]\d{0,47})(?:\.\d{1,8})?$/
const sequence = /^(?:0|[1-9]\d{0,18})$/
const zeroes = () => [new Amount(0),new Amount(0),new Amount(0)]
function check(ok) { if (!ok) throw Error('成交分布与所选行情不符，请重新读取') }
function amount(value) {
  check(typeof value === 'string' && numeric.test(value))
  return new Amount(value)
}
function numberOfRows(low,high,width) {
  return high.divToInt(width).minus(low.divToInt(width)).plus(1)
}
function directionTotals(values) {
  check(Array.isArray(values) && values.length === 3)
  return values.map(amount)
}
function parsedBand(raw,width,page) {
  const floor=amount(raw.floor), low=amount(raw.low), high=amount(raw.high)
  const base=directionTotals(raw.base), quote=directionTotals(raw.quote)
  const last=raw.last
  check(floor.mod(width).isZero() && low.gt(0) && low.gte(floor) && high.gte(low) && high.lt(floor.plus(width)))
  check(Number.isSafeInteger(raw.trades) && raw.trades>0 && base.some(n=>n.gt(0)))
  check(last && typeof last.seq==='string' && sequence.test(last.seq) && last.seq!=='0' &&
    new Amount(last.seq).lte(page.watermark) && Number.isSafeInteger(last.atMs) &&
    last.atMs>=page.from && last.atMs<=page.to && ['s','ms'].includes(last.precision) &&
    (last.precision==='ms' || last.atMs%1000===0) && amount(last.price).gte(low) && amount(last.price).lte(high))
  return {floor,low,high,base,quote,last,trades:raw.trades}
}
function moreRecent(a,b) {
  if (a.atMs!==b.atMs) return a.atMs>b.atMs?a:b
  return new Amount(a.seq).gt(b.seq)?a:b
}

// Every server band is aligned to zero and has a dyadic width in quote ticks.
// Coarsening such bands combines whole trades without interpolating between prices.
export function mergeProfile(previous,page,query) {
  check(page && ['source','symbol','from','to','rows'].every(k=>page[k]===query[k]) &&
    profileRows.includes(page.rows) && typeof page.watermark==='string' && sequence.test(page.watermark))
  check((page.cursor??null)===(previous?.next??null) && (!previous || (previous.next && previous.watermark===page.watermark)))
  check(page.next===null || (typeof page.next==='string' && page.next.length>0 && page.next.length<=224 && page.next!==page.cursor))
  check(Number.isSafeInteger(page.trades) && page.trades>=0 && Array.isArray(page.bands) && page.bands.length<=page.rows)
  const partWidth=amount(page.width)
  let ticks=partWidth.div(tick)
  check(ticks.isInteger() && ticks.gte(1))
  while (ticks.gt(1)) { check(ticks.mod(2).isZero()); ticks=ticks.div(2) }
  const part=page.bands.map(b=>parsedBand(b,partWidth,page))
  check(part.reduce((n,b)=>n+b.trades,0)===page.trades && (!page.next || page.trades>0) &&
    part.every((b,i)=>!i || b.floor.gt(part[i-1].floor)))
  const bands=[...(previous?.bands || []),...part]
  let width=Amount.max(partWidth,previous?.width || tick)
  if (bands.length) {
    const low=Amount.min(...bands.map(b=>b.low)), high=Amount.max(...bands.map(b=>b.high))
    while (numberOfRows(low,high,width).gt(page.rows)) width=width.times(2)
  }
  const merged=new Map()
  for (const b of bands) {
    const floor=b.floor.divToInt(width).times(width), key=floor.toFixed()
    let dest=merged.get(key)
    if (!dest) {
      dest={floor,low:b.low,high:b.high,base:zeroes(),quote:zeroes(),last:b.last,trades:0}
      merged.set(key,dest)
    }
    dest.low=Amount.min(dest.low,b.low); dest.high=Amount.max(dest.high,b.high)
    dest.last=moreRecent(dest.last,b.last); dest.trades+=b.trades
    for (let i=0;i<3;i++) {
      dest.base[i]=dest.base[i].plus(b.base[i])
      dest.quote[i]=dest.quote[i].plus(b.quote[i])
    }
  }
  const trades=(previous?.trades||0)+page.trades
  check(Number.isSafeInteger(trades))
  return {watermark:page.watermark,next:page.next,width,trades,bands:[...merged.values()].sort((a,b)=>a.floor.cmp(b.floor))}
}

export function profileLevels(profile,metric='base',target=70) {
  if (!profile?.bands.length) return null
  check(['base','quote'].includes(metric) && areaTargets.includes(target))
  const {bands,width}=profile
  const byFloor=new Map(bands.map(b=>[b.floor.toFixed(),b]))
  const rows=[]
  let total=new Amount(0)
  for (let price=bands[0].floor;price.lte(bands[bands.length-1].floor);price=price.plus(width)) {
    const band=byFloor.get(price.toFixed())
    const sides=band?.[metric] || zeroes()
    const sum=sides.reduce((a,n)=>a.plus(n),new Amount(0))
    total=total.plus(sum)
    rows.push({band,price:price.toFixed(),end:price.plus(width).toFixed(),sides,sum})
  }
  if (total.isZero()) return {rows,total,poc:null,area:null}
  const center=(rows.length-1)/2
  let poc=0
  for (let i=1;i<rows.length;i++) {
    const comparison=rows[i].sum.cmp(rows[poc].sum)
    if (comparison>0 || (comparison===0 && Math.abs(i-center)<Math.abs(poc-center))) poc=i
  }
  const peak=rows[poc].sum, threshold=total.times(target).div(100)
  let left=poc,right=poc,covered=peak
  while (covered.lt(threshold) && (left>0 || right<rows.length-1)) {
    const below=rows[left-1],above=rows[right+1]
    const comparison=below && above?above.sum.cmp(below.sum):0
    const up=!!above && (!below || comparison>0 || (comparison===0 && right-poc<=poc-left))
    const candidate=up?above:below
    if (covered.plus(candidate.sum).gt(threshold)) break
    covered=covered.plus(candidate.sum)
    if (up) right++
    else left--
  }
  rows.forEach((r,i)=>{
    r.poc=i===poc
    r.inArea=i>=left && i<=right
    r.widths=r.sides.map(n=>n.times(100).div(peak).toNumber())
  })
  return {rows,total,poc:rows[poc],area:{low:rows[left].price,high:rows[right].end,percent:covered.times(100).div(total).toFixed(2)}}
}
