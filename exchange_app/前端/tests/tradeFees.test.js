import test from 'node:test'
import assert from 'node:assert/strict'
import {feeEstimate,validFeeRates,feePercent,validFillFee} from '../utils/tradeFees.js'
import {validOrderFill} from '../utils/tradeActivity.js'
const rates={revision:'2',makerPpm:200,takerPpm:500}
test('按挂单和吃单费率试算到账币种与合约预留',()=>{
  const order={symbol:'SOL',side:'buy',venue:'perp',quantity:'0.1234'}
  const quote=feeEstimate(rates,order,'114.01')
  assert.equal(quote.asset,'USDT')
  assert.equal(quote.maker,'0.00281376')
  assert.equal(quote.taker,'0.00703441')
  assert.equal(quote.reserve,'0.00704614')
  assert.equal(feeEstimate(rates,{...order,intent:'close'},'114.01').reserve,'0')
  assert.equal(feeEstimate(rates,{...order,venue:'spot'},'114.01').asset,'SOL')
  assert.equal(feeEstimate(rates,{...order,venue:'spot',side:'sell'},'114.01').asset,'USDT')
  assert.equal(feePercent(17),'0.0017%')
})
test('仅展示版本、币种、精度和费率有效的手续费凭据',()=>{
  assert.ok(validFeeRates({makerPpm:0,takerPpm:0,revision:'0'}))
  assert.equal(validFeeRates({...rates,revision:'0'}),false)
  const fee={revision:'9',paid:'0.00000001',waived:'0',asset:'ETH',ratePpm:1}
  assert.ok(validFillFee(fee))
  assert.equal(validFillFee({...fee,ratePpm:0.5}),false)
  assert.equal(validFillFee({...fee,paid:'-0.1'}),false)
  assert.equal(validFillFee({...fee,asset:'OTHER'}),false)
  const fill={seq:'1',price:'2000',amount:'200',quantity:'0.1',role:'maker',atMs:1,commission:fee}
  assert.ok(validOrderFill(fill))
  assert.equal(validOrderFill({...fill,commission:{...fee,revision:'0'}}),false)
})
