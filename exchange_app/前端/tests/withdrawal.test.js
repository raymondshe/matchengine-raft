import test from 'node:test'
import assert from 'node:assert/strict'
import { withdrawalQuote, withdrawalMaximum, payoutAddress, initialWithdrawalRoute, matchesWithdrawalReceipt } from '../utils/withdrawal.js'
test('确认、撤销和刷新提币回执时逐项核对原收款地址、网络、费用和到账额',()=>{
  const original={id:'27a45364-65c3-4142-9ec9-000000000001',network:'ERC20',asset:'ETH',
    address:'0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed',amount:'0.125',fee:'0.001',total:'0.126'}
  const item={...original,address:original.address.toLowerCase(),owner:'me',state:'review'}
  assert.ok(matchesWithdrawalReceipt(item,'me',original))
  for(const patch of [{owner:'another'},{id:'27a45364-65c3-4142-9ec9-000000000002'},{fee:'0'},
    {total:'0.125'},{amount:'1'},{asset:'USDT'},{network:'BSC'},{address:'0x'+'1'.repeat(40)},{state:'unknown'}])
    assert.ok(!matchesWithdrawalReceipt({...item,...patch},'me',original))
  for(const network of ['TRC20','SOL','BTC']){
    const source={...original,network,address:'MiXeD'}
    assert.ok(!matchesWithdrawalReceipt({...item,network,address:'mixed'},'me',source))
  }
})
test('TRON 地址保留大小写并验证 Base58Check，双链地址不可混用', () => {
  const tron = 'TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t'
  const evm = '0x' + 'aB'.repeat(20)
  assert.equal(payoutAddress(' ' + tron, 'TRC20'), tron)
  assert.equal(payoutAddress(evm, 'ERC20'), evm)
  for (const value of [tron.toLowerCase(), tron.slice(0, -1) + 'x', evm, 'T9yD14Nj9j7xAB4dbGeiX9h8unkKHxuWwb'])
    assert.throws(() => payoutAddress(value, 'TRC20'))
  assert.throws(() => payoutAddress(tron, 'ERC20'))
  assert.throws(() => payoutAddress('0x' + '0'.repeat(40), 'BSC'))
})
const usdt = { asset: 'USDT', enabled: true, decimals: 6, fee: '0.5' }
test('提币预览精确区分到账额、手续费和总扣款', () => {
  assert.deepEqual(withdrawalQuote('12.345678', usdt, '12.845678'), {
    amount: '12.345678',
    fee: '0.5',
    total: '12.845678'
  })
  assert.throws(() => withdrawalQuote('12.345678', usdt, '12.84567799'))
  assert.throws(() => withdrawalQuote('1.00000001', usdt, '2'))
  assert.throws(() => withdrawalQuote('1', { ...usdt, enabled: false }, '15'))
  for (const raw of ['0', '1e-6', '-1', 'Infinity', 'NaN'])
    assert.throws(() => withdrawalQuote(raw, usdt, '12'))
})
test('全部提币按可用金额扣费并向下取整到链上精度', () => {
  assert.equal(withdrawalMaximum(usdt, '1.00000099'), '0.5')
  assert.equal(withdrawalMaximum(usdt, '0.5'), '')
  const native = { asset: 'ETH', enabled: true, decimals: 8, fee: '0.001' }
  assert.equal(withdrawalMaximum(native, '0.00100001'), '0.00000001')
  assert.equal(withdrawalQuote('.00000001', native, '0.00100001').total, '0.00100001')
})

test('Bitcoin 保留传统地址大小写，验证隔离见证校验和并区分主网和回归链', () => {
  const p2pkh = '1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa'
  const p2sh = '3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy'
  const v0 = 'bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4'
  const v1 = 'bc1p0xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqzk5jj0'
  const reg = 'bcrt1qr0lfjckmzhfcy8wrryhk67mrzj33uju5w09y5r'
  for (const value of [p2pkh,p2sh,v0,v1]) assert.equal(payoutAddress(value,'BTC'),value)
  assert.equal(payoutAddress(v1.toUpperCase(),'BTC'),v1)
  assert.equal(payoutAddress(reg.toUpperCase(),'BTC',true),reg)
  for (const value of [p2pkh.toLowerCase(),'1'+p2pkh,v0.slice(0,-1)+'p','B'+v1.slice(1),reg]) {
    assert.throws(() => payoutAddress(value,'BTC'))
  }
  assert.throws(() => payoutAddress(v1,'BTC',true))
})

test('Solana 收款公钥校验长度、大小写和前导零并按账本精度扣费',()=>{
  const address='9n4nbM75f5Ui33ZbPYXn59EwSgE8CGsHtAeTH5YFeJ9E'
  assert.equal(payoutAddress(address,'SOL'),address)
  assert.equal(payoutAddress('1'.repeat(31)+'2','SOL'),'1'.repeat(31)+'2')
  for(const v of ['1'.repeat(32),'1'.repeat(32)+'2',address+'x','0'+address.slice(1),'SysvarRecentB1ockHashes11111111111111111111']){
    assert.throws(()=>payoutAddress(v,'SOL'))
  }
  const route={network:'SOL',asset:'SOL',decimals:8,enabled:true,fee:'0.001'}
  assert.equal(withdrawalQuote('.12345678',route,'1').total,'0.12445678')
  assert.throws(()=>withdrawalQuote('.123456789',route,'1'))
  assert.equal(withdrawalMaximum(route,'0.501'),'0.5')
})
test('从指定资产打开提币，即使通道待配置也保留原币种和收款网络',()=>{
  const offline={asset:'SOL',network:'SOL',enabled:false},eth={asset:'USDT',network:'ERC20',enabled:true},tron={asset:'USDT',network:'TRC20',enabled:false}
  const list=[eth,tron,offline]
  assert.equal(initialWithdrawalRoute(list,'SOL','SOL'),offline)
  assert.equal(initialWithdrawalRoute(list,'USDT','TRC20'),tron)
  assert.equal(initialWithdrawalRoute(list,'USDT',''),eth)
  assert.equal(initialWithdrawalRoute(list,'',''),eth)
})
