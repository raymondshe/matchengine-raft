import assert from 'node:assert/strict'
import test from 'node:test'
import { validDepositPage } from '../utils/depositReceipts.js'
const owner='receiver', txid='0x'+'a'.repeat(64)
const item={seq:'9007199254740993',txid,index:-1,height:24,created:1772000000,blockTime:1771999990,blockHash:'0x'+'1'.repeat(64),
  native:'0.000000000000000001',amount:'0',remainder:'0.000000000000000001',carried:'0'}
const page=(asset='ETH',network='ERC20',items=[item])=>({asset,network,owner,items,next:null})
test('固化状态只接受可核对的 TRC20 凭证，保留历史待查记录',()=>{
  const row={...item,index:0,blockHash:'b'.repeat(64),native:'12',amount:'12',remainder:null,solidStatus:'verified'}
  const valid=change=>validDepositPage(page('USDT','TRC20',[{...row,...change}]),owner,'USDT','TRC20')
  assert.ok(valid({}))
  assert.equal(valid({blockHash:null}), false)
  assert.equal(valid({blockTime:null}), false)
  assert.equal(valid({solidStatus:'unknown'}), false)
  assert.ok(valid({solidStatus:'pending',blockHash:null,blockTime:null}))
  assert.ok(valid({solidStatus:'review'}))
  assert.ok(valid({solidStatus:undefined,blockHash:null}))
})
test('保留十八位 wei 尾数和原有 ETH 入账金额',()=>{
  assert.ok(validDepositPage(page(),owner,'ETH','ERC20'))
  assert.ok(validDepositPage(page('ETH','ERC20',[{...item,amount:'0.01',native:null,blockHash:null,blockTime:null,remainder:null}]),owner,'ETH','ERC20'))
})
test('同一收款地址分别核对 ERC20 ETH、USDT 和 TRC20 USDT',()=>{
  for(const network of ['ERC20','TRC20']){
    const row={...item,index:3,native:'12.000003',amount:'12.000003',remainder:null}
    assert.ok(validDepositPage(page('USDT',network,[row]),owner,'USDT',network))
    assert.equal(validDepositPage(page('USDT',network,[row]),owner,'ETH',network),false)
    assert.equal(validDepositPage(page('USDT',network,[row]),'another','USDT',network),false)
  }
})
test('游标保留精确顺序并拒绝来源、金额和精度错误的凭证',()=>{
  const second={...item,seq:'9007199254740992'},data={...page(),items:[item,second],next:second.seq}
  assert.ok(validDepositPage(data,owner,'ETH','ERC20'))
  for(const invalid of [{...data,next:item.seq},{...data,items:[second,item]}, {...page(),network:'TRC20'},
    page('ETH','ERC20',[{...item,amount:'0.000000001'}]),page('ETH','ERC20',[{...item,seq:'9223372036854775808'}]),
    page('ETH','ERC20',[{...item,index:0}]),page('ETH','ERC20',[{...item,native:null}])])
    assert.equal(validDepositPage(invalid,owner,'ETH','ERC20'),false)
})
