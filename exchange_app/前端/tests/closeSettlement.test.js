import test from 'node:test'
import assert from 'node:assert/strict'
import { validCloseDepth, validCloseRow, validCloseTotals } from '../utils/closeSettlement.js'
import { validOrderFill } from '../utils/tradeActivity.js'

const depth = {outcome:'cancel_remainder',quantity:'0.7',unfilled:'0.3',averagePrice:'101.57142857',quoteAmount:'71.1',margin:'7',realizedPnl:'1.1',
  feeDue:'0.0711',netAtQuotedFee:'8.0289',feeSchedule:{makerPpm:500,takerPpm:1000,revision:'1'},atMs:100001,bookRevision:'7',scanLimit:4096,levelCount:2,
  levels:[{price:'102',quantity:'0.4'},{price:'101',quantity:'0.3'}]}
const oid='eb7abb37-deed-451f-96c7-146726a8721f'
const row = {seq:'11',fill:'33',order:oid,contract:oid,settledContract:oid,symbol:'SOL',side:'short',state:'settled',role:'maker',atMs:100001,
  quantity:'1',price:'102',entry:'100',margin:'2',realizedPnl:'-2',insurance:'0',fee:'0.1',waived:'0.25',walletChange:'-0.1',pnlMovement:'88',returnMovement:null}
test('盘口试算用十进制核对未成交量、吃单费和价格优先级',()=>{
  assert.ok(validCloseDepth(depth,'1','sell'))
  for(const data of [{feeDue:'0'},{unfilled:'0'},{levels:[...depth.levels].reverse()},{netAtQuotedFee:'8.1'},{levelCount:1},{outcome:'filled'}])
    assert.equal(validCloseDepth({...depth,...data},'1','sell'),false)
  assert.equal(validCloseDepth(depth,'1','buy'),false)
})
test('FOK 零成交没有均价；超过二十个价档只校验展示的数量',()=>{
  const none={...depth,outcome:'fok_expired',quantity:'0',unfilled:'1',averagePrice:null,levels:[],levelCount:0,quoteAmount:'0',margin:'0',realizedPnl:'0',feeDue:'0',netAtQuotedFee:'0'}
  assert.ok(validCloseDepth(none,'1','buy'))
  const many={...depth,levelCount:21,levels:Array.from({length:20},(_,i)=>({price:String(25-i),quantity:'0.001'}))}
  assert.ok(validCloseDepth(many,'1','sell'))
})
test('逐笔变动允许实扣为负、资金减免、零返还和保险基金到账',()=>{
  assert.ok(validCloseRow(row))
  assert.ok(validCloseRow({...row,insurance:'1',walletChange:'0.9'}))
  assert.equal(validCloseRow({...row,returnMovement:'20'}),false)
  assert.equal(validCloseRow({...row,walletChange:'-0.35'}),false)
  const s={...row,asset:'USDT',count:'1',unlinked:'0.2',averagePrice:'102',complete:false}
  assert.ok(validCloseTotals(s,'1.2'))
  assert.equal(validCloseTotals({...s,complete:true},'1.2'),false)
})
test('成交回报必须与结算编号、撮合毫秒、数量、方向角色和实际扣费相符',()=>{
  const fill={seq:'33',atMs:100001,quantity:'1',amount:'102',price:'102',role:'maker',settlement:row,
    commission:{asset:'USDT',ratePpm:1000,revision:'1',paid:'0.1',waived:'0.25'}}
  assert.ok(validOrderFill(fill))
  for(const fields of [{seq:'34'},{atMs:100002},{role:'taker'},{commission:null}]) assert.equal(validOrderFill({...fill,...fields}),false)
})
