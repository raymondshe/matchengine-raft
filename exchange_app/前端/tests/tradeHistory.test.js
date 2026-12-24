import test from 'node:test'
import assert from 'node:assert/strict'
import { datePreset, historyDefaults, historyPath, historyTerms, orderStatusText, restoreTradeView, validHistoryPage } from '../utils/tradeHistory.js'

const fill = {seq:'9007199254740993',order:'buy-order',account:'spot',wallet:'spot',side:'buy',intent:'open',venue:'spot',
  symbol:'ETH',price:'2000',quantity:'0.03',amount:'60',atMs:Date.UTC(2026,0,31,16,0,0,234),
  precision:'ms',role:'taker',realizedPnl:null,commission:{asset:'ETH',paid:'0.00003',waived:'0',ratePpm:1000,revision:'1'}}
const page = (items,next=null) => ({owner:'alice',items,next})

test('钱包入口和北京时间自然日转换成半开区间，包含结束日最后一秒',()=>{
  const f=historyDefaults('margin:ETH','ETH')
  assert.equal(f.account,'margin')
  assert.deepEqual(datePreset(7,fill.atMs),{startDay:'2026-01-26',endDay:'2026-02-01'})
  Object.assign(f,{...datePreset(1,fill.atMs),side:'sell',status:'partial',role:'maker',order:' order/id '})
  const orders=historyTerms(f,false),fills=historyTerms(f,true)
  assert.equal(orders.startSec,Date.UTC(2026,0,31,16)/1000)
  assert.equal(orders.endSec,Date.UTC(2026,1,1,16)/1000)
  assert.equal(orders.status,'partial')
  assert.equal(orders.role,undefined)
  assert.equal(fills.role,'maker')
  assert.equal(fills.status,undefined)
  assert.match(historyPath(true,fills),/order=order%2Fid/)
  assert.equal(historyPath(false,historyTerms(historyDefaults(),false)),'/orders/history')
  for(const changes of [{endDay:'2026-02-30'},{startDay:'2026-02-02'}]) assert.throws(()=>historyTerms({...f,...changes},true))
})

test('成交分页绑定已选账户、原委托、实际费用、成交方向和毫秒，保留老数据的两侧',()=>{
  const scope=historyTerms({...historyDefaults('spot','ETH'),order:'buy-order',role:'taker',...datePreset(1,fill.atMs)},true)
  assert.ok(validHistoryPage(page([fill],fill.seq+':buy'),'alice',scope,true))
  for(const field of [{owner:'other'}, {next:fill.seq},{items:[{...fill,order:'else'}]},
    {items:[{...fill,role:'maker'}]},{items:[{...fill,wallet:'margin:ETH'}]},
    {items:[{...fill,atMs:scope.endSec*1000}]},{items:[{...fill,realizedPnl:'0'}]},
    {items:[{...fill,commission:{...fill.commission,asset:'USDT'}}]},{items:[{...fill,precision:'s'}]}])
    assert.equal(validHistoryPage({...page([fill]),...field},'alice',scope,true),false)
  const sell={...fill,side:'sell',order:'old',commission:null,role:null,atMs:Math.floor(fill.atMs/1000)*1000,precision:'s'}
  const older={...fill,seq:'9007199254740992'}
  assert.ok(validHistoryPage(page([fill,sell,older]),'alice',{},true))
  assert.equal(validHistoryPage(page([sell,fill]),'alice',{},true),false)
  assert.equal(validHistoryPage(page([older,fill]),'alice',{},true),false)
  const close={...sell,wallet:'futures',venue:'perp',intent:'close',realizedPnl:'-1.23'}
  assert.ok(validHistoryPage(page([close]),'alice',{account:'futures'},true))
})

test('已部分成交的撤单与到期状态保留最后处理结果',()=>{
  const order={filled:'0.01',remaining:'0.02'}
  assert.equal(orderStatusText({...order,state:'open'}),'部分成交')
  assert.equal(orderStatusText({...order,state:'cancelled'}),'部分成交后撤单')
  assert.equal(orderStatusText({...order,state:'expired'}),'部分成交后到期')
  assert.equal(orderStatusText({...order,state:'expired_in_match',filled:'0'}),'自成交保护到期')
})

test('同一账号可在原浏览器记录恢复筛选，跨账号、其他页面及损坏的日期均不恢复',()=>{
  const filters={...historyDefaults('spot','ETH'),...datePreset(7,fill.atMs),order:'own-order'}
  const path='#/pages/platform/index?screen=orders'
  const saved={owner:'alice',path,tab:'executions',filters}
  assert.deepEqual(restoreTradeView(saved,'alice',path),{tab:'executions',filters})
  assert.equal(restoreTradeView(saved,'bob',path),null)
  assert.equal(restoreTradeView(saved,'alice',path+'&mode=futures'),null)
  for (const change of [{startDay:'2026-04-31'},{order:9},{account:'funding'},{role:'other'}])
    assert.equal(restoreTradeView({...saved,filters:{...filters,...change}},'alice',path),null)
})
