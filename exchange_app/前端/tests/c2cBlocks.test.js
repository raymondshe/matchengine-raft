import test from 'node:test'
import assert from 'node:assert/strict'
import {blockRequest, matchesBlockChange, validBlockEntry, validMarketRestriction, validPeer} from '../utils/c2cBlocks.js'

const empty={peer:'legacy-shop.1',nick:'交易对手',blocked:false,revision:'0',reason:null,detail:'',changedMs:null}
test('屏蔽与解除提交本人看到的关系版本，原因和备注只用于屏蔽',()=>{
  assert.ok(validPeer(empty.peer))
  assert.ok(validMarketRestriction({}, ''))
  assert.ok(validMarketRestriction({tradeRestriction:'mine'}, 'buyer'))
  assert.equal(validMarketRestriction({tradeRestriction:'mine'}, ''), false)
  assert.equal(validMarketRestriction({tradeRestriction:'other-private-detail'}, 'buyer'), false)
  assert.equal(validPeer('person@example.test'),false)
  assert.equal(validBlockEntry({...empty,peer:'B'},'A'),false)
  const body=blockRequest(empty,'other',' 单据待核对 ')
  assert.deepEqual(body,{kind:'c2c_set_block',peer:empty.peer,blocked:true,expectedRevision:'0',reason:'other',detail:'单据待核对'})
  for(const [reason,note] of [['other',' '],['unknown','原因'],['terms','x\ny'],['terms','字'.repeat(161)]])
    assert.throws(()=>blockRequest(empty,reason,note))
  const saved={...empty,revision:'9007199254740993',blocked:true,reason:'other',detail:'说明',changedMs:2400}
  assert.deepEqual(blockRequest(saved),{kind:'c2c_set_block',peer:empty.peer,expectedRevision:saved.revision,blocked:false})
  assert.equal(validBlockEntry({...saved,blocked:false}),false)
})
test('重试只接受同一账号、交易对手、版本、备注和方向的回执',()=>{
  const body={kind:'c2c_set_block',peer:'shop',blocked:false,expectedRevision:'9007199254740993'}
  const r={owner:'buyer',peer:'shop',blocked:false,previousRevision:body.expectedRevision,revision:'9007199254740994',reason:null,detail:'',changedMs:2000}
  assert.ok(matchesBlockChange(r,'buyer',body))
  for(const invalid of [{owner:'other'},{peer:'other'},{detail:'private'},{blocked:true},{previousRevision:'0'},{revision:'9007199254740992'},{revision:'00'}])
    assert.equal(matchesBlockChange({...r,...invalid},'buyer',body),false)
})
