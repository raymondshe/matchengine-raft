import test from 'node:test'
import { walletRouteParam } from '../utils/venueMarkets.js'
import assert from 'node:assert/strict'
import {beforeMovement,validJournalPage,repaymentAnchor,matchesRepayment} from '../utils/walletJournal.js'
const line={seq:'9223372036854775807',ref:'deposit-receipt',wallet:'funding',asset:'USDT',free_delta:'0.00000001',held_delta:'-0.00000001',free_after:'92233720368.54775807',held_after:'0',created:100,reason:'确认'}
const page={owner:'mine',wallet:'funding',asset:'USDT',items:[line],next:line.seq,pockets:[{wallet:'funding',asset:'USDT',free:'1',held:'0'}]}
const valid=(p)=>validJournalPage(p,'mine','funding','USDT')
test('资金流水核对账户、钱包、金额精度和 64 位分页位置',()=>{
  assert.ok(valid(page))
  assert.equal(valid({...page,owner:'another'}),false)
  assert.equal(valid({...page,items:[{...line,wallet:'spot'}]}),false)
  assert.equal(valid({...page,items:[{...line,free_after:-1}]}),false)
  assert.equal(valid({...page,items:[{...line,free_delta:'0.000000001'}]}),false)
  assert.equal(valid({...page,next:'1'}),false)
})
test('资金流水跨十进制位数倒序，拒绝重复和乱序行',()=>{
  const rows=['100','99','9'].map(seq=>({...line,seq}))
  assert.ok(valid({...page,items:rows,next:null}))
  assert.equal(valid({...page,items:rows.slice().reverse(),next:null}),false)
  assert.equal(valid({...page,items:[line,line],next:null}),false)
})
test('流水明细用十进制还原变动前的可用及冻结余额',()=>{
  assert.equal(beforeMovement('92233720368.54775807','0.00000001'),'92233720368.54775806')
  assert.equal(beforeMovement('0','-0.00000001'),'0.00000001')
})
test('还款回执按 64 位流水号精确定位，不能用同一钱包上一笔交易代替',()=>{
  const batch='78ce406a-9f79-473c-915c-146eadf33936'
  const debit={...line,seq:'9007199254740993',reason:'多账户还款划出',repayment_batch:batch}
  const target=repaymentAnchor(debit.seq,batch,'funding','USDT')
  assert.equal(target.before,'9007199254740994')
  assert.ok(matchesRepayment({items:[debit]},target))
  for (const change of [{seq:'9007199254740992'},{wallet:'spot'},{asset:'BTC'},{reason:'逐仓还款'},{repayment_batch:'other'}])
    assert.equal(matchesRepayment({items:[{...debit,...change}]},target),false)
  assert.equal(matchesRepayment({items:[]},target),false)
  assert.equal(matchesRepayment({items:[debit,line]},target),false)
  assert.equal(repaymentAnchor(line.seq,batch,'margin:ETH','ETH').before,'')
  for (const s of ['9223372036854775808','01','1&before=1',0,'-1']) assert.equal(repaymentAnchor(s,batch,'spot','ETH'),null)
  assert.equal(repaymentAnchor('1',batch,'futures','USDT'),null)
})
test('H5 逐仓钱包参数保留交易对，只还原平台已支持的逐仓账户',()=>{
  for (const name of ['margin:ETH','margin%3AETH','margin%3aETH']) assert.equal(walletRouteParam(name),'margin:ETH')
  for (const raw of ['margin%3AOTHER','margin%3AETH%26asset','margin%3AETH&x','funding','spot','%']) assert.equal(walletRouteParam(raw), raw)
  assert.equal(walletRouteParam(null),'')
})
