import test from 'node:test'
import assert from 'node:assert/strict'
import { expressRequest, readExpressQuote, expressPayment, readProtectedExpressQuote, publicExpressReceiving,
  expressReceivingLabel } from '../utils/c2cExpress.js'
import { operationTerms } from '../services/c2cOperations.js'

const input = expressRequest('buy', 'CNY', '71.30', 'bank')
const quote = { id: 'q', ad: 'ad', proof: 'opaque-quote', merchant: 'shop', nick: 'U 商', asset: 'USDT',
  fiatAsset: 'CNY', ...input, price: '7.13', fiat: '71.3', quantity: '10', bond: '100', expires: 61000 }
const response = { owner: 'buyer', serverTime: 1000, quote }
const saved = {id:'efa1abd6-1201-4c7d-9277-762515cff391',revision:3}
const protection = {stage:'quote',kind:'saved',revision:3,listing:'listing-1',edition:'2'}
const firm = {...quote,id:'77f0be39-bbad-4c5b-b114-c211f83867a6',receiving:protection}

test('快捷买入在展示前核对商家收款凭证，完整资料留在订单中', () => {
  assert.deepEqual(expressPayment('buy', false, saved, 'private'), {})
  assert.equal(readProtectedExpressQuote({...response,quote:firm},'buyer',input,false), firm)
  for (const change of [{stage:'confirmation'}, {kind:'sandbox',revision:null}, {revision:0}, {edition:2}, {listing:''}]) {
    assert.throws(()=>readProtectedExpressQuote({...response,quote:{...firm,receiving:{...protection,...change}}},'buyer',input,false))
  }
  assert.throws(()=>readProtectedExpressQuote(response,'buyer',input,false))
  const publicValue=publicExpressReceiving({...protection,quoteId:firm.id,account:'test-private',qr:'wxp://private'})
  assert.deepEqual(publicValue,{quoteId:firm.id,...protection})
  assert.equal(expressReceivingLabel(publicValue),'报价时已核对 · 常用收款方式第 3 版')
})
test('快捷卖出先选择常用收款版本或填写本单说明，联调走本单通道', () => {
  const req={...input,side:'sell',...expressPayment('sell',false,saved,'')}
  const q={...firm,side:'sell'}
  assert.deepEqual(req.payee,saved)
  assert.equal(readProtectedExpressQuote({...response,quote:q},'buyer',req,false),q)
  assert.throws(()=>readProtectedExpressQuote({...response,quote:q},'buyer',{...req,payee:{...saved,revision:2}},false))
  assert.throws(()=>expressPayment('sell',false,null,''))
  assert.deepEqual(expressPayment('sell',false,null,' 转账说明 '),{payment:'转账说明'})
  assert.deepEqual(expressPayment('sell',true,saved,'private'),{})
  const lab={...q,receiving:{...protection,kind:'sandbox',revision:null}}
  assert.equal(readProtectedExpressQuote({...response,quote:lab},'buyer',{...input,side:'sell'},true),lab)
  assert.equal(expressReceivingLabel({stage:'confirmation',kind:'manual'}),'下单时选定 · 本单收款说明')
})

test('快捷买卖输入按原币精度和资金范围校验', () => {
  assert.equal(input.amount, '71.3')
  assert.equal(expressRequest('sell', 'USDT', '.000001', 'wechat').amount, '0.000001')
  assert.equal(expressRequest('buy', 'CNY', '999999999.99', 'bank').amount, '999999999.99')
  for (const raw of ['0', '1.001', '1e2', '-1', '1000000000.01', 'not-a-number']) {
    assert.throws(() => expressRequest('buy','CNY',raw,'bank'))
  }
  for (const rail of ['wire','toString','__proto__']) assert.throws(() => expressRequest('buy','USDT','1',rail))
})
test('确认页校验账户、方向、支付方式、过期时间与分币金额', () => {
  assert.equal(readExpressQuote(response,'buyer',input),quote)
  assert.throws(() => readExpressQuote(response,'other',input))
  assert.throws(() => readExpressQuote({...response,quote:null,message:'暂无整单'},'buyer',input),/暂无整单/)
  for (const changes of [{quantity:'10.01'}, {fiat:'71.31'},{bond:'0'},{price:'7.131'},{proof:''},
    {unit:'USDT'}, {side:'sell'}, {channel:'alipay'}, {merchant:'buyer'}, {amount:'71.31'}, {expires:1000}]) {
    assert.throws(() => readExpressQuote({...response,quote:{...quote,...changes}},'buyer',input))
  }
  const exact=expressRequest('sell','CNY','0.03','wechat')
  assert.equal(readExpressQuote({...response,quote:{...quote,...exact,price:'15000',quantity:'0.000002',fiat:'0.03'}},'buyer',exact).quantity,'0.000002')
})
test('快捷下单按广告和原报价恢复，持久化标记不含报价签名和收款内容', () => {
  const body={kind:'p2p_order',ad:'ad-id',quantity:'10',expectedPrice:'7.13',channel:'bank',expressQuote:'signed-token',payment:'private-payee'}
  const a=operationTerms(body)
  assert.equal(a.action,'create')
  assert.equal(a.target,body.ad)
  assert.notEqual(a.signature,operationTerms({...body,expressQuote:'different'}).signature)
  assert.doesNotMatch(JSON.stringify(a),/signed-token|private-payee/)
})
test('小米调试基座缺少 Object.hasOwn 时仍可选择三种付款方式', (t) => {
  t.mock.method(Object, 'hasOwn', () => { throw Error('unavailable in this WebView') })
  for (const rail of ['bank', 'wechat', 'alipay']) assert.equal(expressRequest('buy', 'CNY', '1', rail).channel, rail)
})
