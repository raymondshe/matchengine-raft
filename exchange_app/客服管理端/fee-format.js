export function paidFeeText(fee) {
  return fee.paidByAsset?.length ? fee.paidByAsset.map(row=>row.amount+' '+row.asset).join(' + ') : fee.paid+' '+fee.asset
}
export function bnbFeeFields(d) {
  if(!d)return []
  const reasons={balance:d.wallet==='futures'?'合约可用 BNB 不足':'现货可用 BNB 不足',price:'折算行情未更新',precision:'超出折算精度',chain:'资产正在核对',capacity:'记账上限',restricted:'账户资金受限',expired:'超过结算期限'}
  const status=d.state==='applied'?'已抵扣':d.state==='pending'?'逐仓待结算':'原币支付 · '+(reasons[d.reason]||d.reason)
  return [['BNB 抵扣',status],['原手续费',d.standard+' '+d.standardAsset],...(d.state!=='standard'?[[d.state==='applied'?(d.wallet==='futures'?'合约实付':'现货实付'):'待付',d.quotedBnb+' BNB']]:[]),
    ...(d.rateBasis==='USDT' && d.bnbRate!=='0' && d.assetRate!=='0'?[['折算参考',(d.standardAsset==='USDT'?'':'1 '+d.standardAsset+' = '+d.assetRate+' USDT · ')+'1 BNB = '+d.bnbRate+' USDT']]:[]),
    ...(d.wallet==='futures' && d.state==='standard'?[['实付 USDT',d.usdtPaid],['减免 USDT',d.usdtWaived]]:[]),
    ...(d.paymentMovement?[['支付流水','#'+d.paymentMovement]]:[]),...(d.refundMovement?[['逐仓返还',d.standard+' '+d.standardAsset+' · 流水 #'+d.refundMovement]]:[])]
}
