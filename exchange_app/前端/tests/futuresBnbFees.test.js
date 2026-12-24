import test from 'node:test'
import assert from 'node:assert/strict'
import {validFillFee,validBnbDiscount,validFuturesFeeReceipt,bnbFeeNote} from '../utils/tradeFees.js'
import {validOrderFill} from '../utils/tradeActivity.js'

const order='eb7abb37-deed-451f-96c7-146726a8721f'
const discount={standardAsset:'USDT',standard:'0.02',quotedBnb:'0.000045',discountPercent:10,wallet:'futures',
  rateBasis:'USDT',assetRate:'1',bnbRate:'400',assetObservedMs:0,bnbObservedMs:1000,atMs:1001,settledMs:1001,
  preference:'2',state:'applied',reason:'',paymentMovement:'8',refundMovement:null,usdtPaid:'0',usdtWaived:'0'}
const charge={revision:'1',ratePpm:200,asset:'BNB',paid:'0.000045',waived:'0',bnbDiscount:discount}
const movement={seq:'8',kind:'BNB抵扣成交手续费',asset:'BNB',freeDelta:'-0.000045',heldDelta:'0',
  balance:{freeBefore:'1',freeAfter:'0.999955',heldBefore:'0',heldAfter:'0'}}

test('USD-M receipts verify the 10% discount and the futures BNB debit, including the balance change',()=>{
  const receipt={order,fill:'33',discount,movements:[movement]}
  assert.ok(validBnbDiscount(discount));assert.ok(validFillFee(charge))
  assert.ok(validFuturesFeeReceipt(receipt,order,'33'))
  assert.match(bnbFeeNote(discount),/合约实付 0.000045 BNB/)
  for(const changed of [{wallet:'spot'},{discountPercent:25},{quotedBnb:'0.00004'},{state:'pending'},{refundMovement:'9'},{usdtPaid:'0.02'}])
    assert.equal(validBnbDiscount({...discount,...changed}),false)
  for(const changed of [[],[movement,movement],[{...movement,seq:'9'}],[{...movement,asset:'USDT'}],[{...movement,freeDelta:'-0.00004'}],
    [{...movement,balance:{...movement.balance,freeAfter:'1'}}]])
    assert.equal(validFuturesFeeReceipt({...receipt,movements:changed},order,'33'),false)
})

test('native-currency fallback displays the partial USDT charge and the separate close waiver',()=>{
  const proof={...discount,state:'standard',reason:'balance',usdtPaid:'0.005',usdtWaived:'0.015',paymentMovement:null}
  const paid={...charge,bnbDiscount:proof,paid:'0.005',waived:'0.015',asset:'USDT'}
  assert.ok(validFillFee(paid))
  assert.equal(validBnbDiscount({...proof,usdtPaid:'0.02'}),false)
  assert.match(bnbFeeNote(proof),/合约可用 BNB 不足，实付 0.005 USDT，减免 0.015 USDT/)
  const native={...movement,kind:'成交手续费',asset:'USDT',freeDelta:'-0.005',
    balance:{freeBefore:'0.005',freeAfter:'0',heldBefore:'0',heldAfter:'0'}}
  assert.ok(validFuturesFeeReceipt({order,fill:'33',discount:proof,movements:[native]},order,'33'))
})

test('a charted close reconciles its USDT return and its BNB commission independently',()=>{
  const settlement={seq:'11',fill:'33',order,contract:order,settledContract:order,symbol:'SOL',side:'long',state:'settled',
    role:'maker',atMs:1001,quantity:'1',entry:'100',price:'100',margin:'10',realizedPnl:'0',insurance:'0',fee:'0',
    bnbFee:'0.000045',waived:'0',walletChange:'10',pnlMovement:null,returnMovement:'7'}
  const fill={seq:'33',atMs:1001,quantity:'1',amount:'100',price:'100',role:'maker',settlement,commission:charge}
  assert.ok(validOrderFill(fill))
  assert.equal(validOrderFill({...fill,settlement:{...settlement,bnbFee:'0.00004'}}),false)
})
