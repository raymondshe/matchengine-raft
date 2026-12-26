import test from 'node:test'
import assert from 'node:assert/strict'
import {mergeProfile,profileLevels} from '../utils/volumeProfile.js'
import {executionOrigin,priceOriginLabel,validOrigin,makeOrderTicket,referenceForFrame} from '../utils/orderTicket.js'

const from=Date.UTC(2024,1,29,23,59), query={source:'venue-spot',symbol:'ETHUSDT',from,to:from+130000,rows:12}
function band(floor,base,quote,seq='1',ms=1) {
  return {floor,low:floor,high:floor,base,quote,trades:1,last:{seq,atMs:from+ms,precision:'ms',price:floor}}
}
function part(bands,extra={}) {
  return {...query,width:'0.01',watermark:'9007199254740995',cursor:null,next:null,bands,trades:bands.length,...extra}
}

test('跨页扩大价档后精确合并三方向的数量及逐笔截尾的成交额',()=>{
  const first=band('2000.01',['1.10000001','0','0'],['2200.03102000','0','0'],'9007199254740993',999)
  const second=band('2000.02',['0','0.5','0'],['0','1000.01','0'],'9007199254740994',999)
  const far=band('2002',['0','0','0.7'],['0','0','1401.4'],'9',0)
  const initial=mergeProfile(null,part([first,second],{next:'signed'}),query)
  const all=mergeProfile(initial,part([far],{cursor:'signed'}),query)
  const reversed=mergeProfile(mergeProfile(null,part([far],{next:'x'}),query),part([first,second],{cursor:'x'}),query)
  for(const profile of [all,reversed]){
    assert.equal(profile.trades,3); assert.equal(profile.bands.length,2)
    assert.equal(profile.bands[0].last.seq,second.last.seq)
    assert.deepEqual(profile.bands[0].base.map(n=>n.toFixed()),['1.10000001','0.5','0'])
    assert.equal(profileLevels(profile,'quote').total.toFixed(),'4601.44102')
    assert.ok(profileLevels(profile).rows.length<=12)
  }
  assert.equal(initial.bands.length,2)
})
test('控制价档和价值区使用所选计量单位、相邻档位与精确目标',()=>{
  const bands=[
    band('2',['4','0','0'],['8','0','0']),
    band('2.01',['0','5','0'],['0','10.05','0']),
    band('2.02',['0','0','1'],['0','0','2.02'])
  ]
  const d=mergeProfile(null,part(bands),query)
  const a=profileLevels(d,'base',70),b=profileLevels(d,'base',90)
  assert.equal(a.poc.price,'2.01');assert.equal(a.area.percent,'50.00')
  assert.deepEqual(b.area,{low:'2',high:'2.02',percent:'90.00'})
  assert.equal(profileLevels(d,'quote').total.toFixed(),'20.07')
  assert.deepEqual(a.poc.widths,[0,100,0]);assert.equal(mergeProfile(null,part([]),query).trades,0)
})
test('快照、页序、真实成交时间与价档不符时拒绝合并',()=>{
  const valid=band('1',['1','0','0'],['1','0','0'])
  const d=mergeProfile(null,part([valid],{next:'p'}),query)
  for(const page of [part([valid]),part([valid],{cursor:'p',watermark:'8'}),part([valid],{cursor:'p',next:'p'}),
      part([{...valid,last:{...valid.last,atMs:from-1}}],{cursor:'p'}),part([valid],{cursor:'p',width:'0.03'})])
    assert.throws(()=>mergeProfile(d,page,query))
})
test('来源成交保留毫秒、原始编号和实际成交价，修改报价需重新取价',()=>{
  const last={seq:'9007199254740994',atMs:from+65432,precision:'ms',price:'2000.01'}
  const origin=executionOrigin(last,'ETHUSDT','venue-spot','1m')
  assert.equal(origin.openTime,Date.UTC(2024,2,1,0,0));assert.ok(validOrigin(origin,'ETH'))
  assert.match(priceOriginLabel(origin,'UTC'),/00:00:05\.432.*来源成交 #9007199254740994/)
  assert.equal(executionOrigin({...last,precision:'s'},'ETHUSDT','venue-spot','1m'),null)
  assert.equal(executionOrigin(last,'ETHUSDT','mark','1m'),null)
  assert.equal(executionOrigin({...last,seq:'9223372036854775808'},'ETHUSDT','venue-spot','1m'),null)
  assert.equal(executionOrigin({...last,price:'1000000001'},'ETHUSDT','venue-spot','1m'),null)
  assert.equal(validOrigin({...origin,field:'cursor'},'ETH'),false)
  const ticket={symbol:'ETH',venue:'spot',wallet:'spot',side:'buy',type:'limit',policy:'GTC',price:origin.price,quantity:'0.01',origin}
  assert.deepEqual(makeOrderTicket(ticket).chartPrice,origin)
  assert.throws(()=>makeOrderTicket({...ticket,price:'2000.02'}),/确认价格/)
  assert.equal(referenceForFrame({...origin,eventTime:last.atMs},'venue-spot','1h').openTime,Date.UTC(2024,2,1))
})
