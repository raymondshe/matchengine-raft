import test from 'node:test'
import assert from 'node:assert/strict'
import {validLiquidation,liquidationPoint,validLiquidationPoint,validFund,validClearing,clearingPoint} from '../utils/liquidations.js'
import {validOrigin} from '../utils/orderTicket.js'
import {receiptFromRoute} from '../utils/support.js'
const at=Date.UTC(2026,1,12,11,59,59,999)
const row={id:'lot-1',origin:'opened',route:'book',side:'long',affectedSide:'short',symbol:'SOL',quantity:'0.5',
  mark:'114.00000003',entry:'100',exit:'112',gap:'1',covered:'0.7',uncovered:'0.3',margin:'5',
  markMs:at,atMs:at+3,fillMs:at+2,fillSeq:'9007199254740997',marginPnl:'5',myCredit:'0.7',realized:'5.7'}
test('liquidation receipts keep paid, uncovered, and my actual profit distinct in exact USDT units',()=>{
  assert.ok(validLiquidation(row))
  for(const changes of [{uncovered:'0'},{realized:'6'},{side:'short'},{route:'paired'},{fillMs:null},{markMs:null}])
    assert.equal(validLiquidation({...row,...changes}),false)
  assert.ok(validLiquidation({...row,route:'paired',fillMs:null,fillSeq:null}))
  const legacy={...row,route:'legacy',markMs:null,fillMs:null,fillSeq:null,covered:'0',uncovered:'1',myCredit:'0',realized:'5'}
  assert.ok(validLiquidation(legacy));assert.equal(liquidationPoint(legacy,'mark'),null)
})
test('the chart distinguishes exact mark samples from fills even across a minute boundary',()=>{
  const mark=liquidationPoint(row,'mark'),fill=liquidationPoint(row,'fill')
  assert.ok(validLiquidationPoint(mark,'SOLUSDT'))
  assert.ok(validLiquidationPoint(fill,'SOLUSDT'))
  assert.equal(validOrigin(mark,'SOL'),false)
  assert.equal(fill.openTime-mark.openTime,60000)
  assert.equal(mark.price,'114.00000003')
  assert.equal(fill.source,'venue-perp')
  for (const edit of [{source:'spot'},{interval:'1h'},{openTime:fill.openTime},{price:'1e-8'}])
    assert.equal(validLiquidationPoint({...mark,...edit},'SOLUSDT'),false)
})
test('pool membership and statement cash direction are bound to the viewed contract',()=>{
  const fund={symbol:'BTC',pool:'major',asset:'USDT',symbols:['BTC','ETH','BNB'],balance:'7',items:[
    {kind:'capital',atMs:at,amount:'10',balance:'10'},{kind:'cover',atMs:at+1,amount:'-3',balance:'7'}]}
  assert.ok(validFund(fund,'BTC'));assert.equal(validFund(fund,'SOL'),false)
  assert.equal(validFund({...fund,items:[{...fund.items[1],amount:'3'}]},'BTC'),false)
  assert.deepEqual(receiptFromRoute({receiptType:'liquidation',reference:row.id}),{type:'liquidation',id:row.id})
})

test('settlement progress and its replay link bind one public market, sample and batch',()=>{
  const run={symbol:'SOL',id:'12',stage:'positions',sampleMs:at,startedMs:at+4,finishedMs:null,
    slices:1,checkedLots:8,bookFills:7,waitingSamples:0,mark:'114.00000003'}
  assert.ok(validClearing(run,'SOL','12'))
  const point=clearingPoint(run)
  assert.ok(validLiquidationPoint(point,'SOLUSDT'))
  assert.equal(point.eventTime,at)
  assert.equal(validOrigin(point,'SOL'),false)
  for(const change of [{symbol:'BTC'},{id:'0'},{stage:'unknown'},{finishedMs:at},{checkedLots:-1},{mark:'0'}])
    assert.equal(validClearing({...run,...change},'SOL','12'),false)
  assert.ok(validClearing({...run,stage:'done',finishedMs:at+8},'SOL','12'))
  assert.equal(validClearing({...run,stage:'done'},'SOL','12'),false)
})

test('自动减仓区分标记采样、破产价和接续方，凭证金额逐项对齐',()=>{
  const proof={...row,route:'adl',adlRole:'reduced',affectedSide:'short',side:'long',exit:'110',gap:'1.5',
    covered:'0',uncovered:'0',myCredit:'0',adlAbsorbed:'1.5',profitDifference:'1.5',realized:'3.75',marginPnl:'3.75',fillMs:null,fillSeq:null}
  assert.ok(validLiquidation(proof))
  assert.equal(liquidationPoint(proof,'fill'),null)
  const point=liquidationPoint(proof,'adl')
  assert.equal(point.price,'110')
  assert.equal(point.eventKind,'adl-price')
  assert.equal(point.source,'venue-mark')
  assert.ok(validLiquidationPoint(point,'SOLUSDT'))
  assert.equal(validLiquidationPoint({...point,source:'venue-perp'},'SOLUSDT'),false)
  assert.equal(validLiquidation({...proof,adlAbsorbed:'1'}),false)
  assert.equal(validLiquidation({...proof,adlRole:'liquidated'}),false)
  assert.equal(validLiquidation({...proof,adlRole:'carried'}),false)
  assert.ok(validLiquidation({...proof,adlRole:'carried',carriedContract:'next-lot'}))
})
test('逐仓排名只接受所属仓位和同一方向的有效五档分位',async()=>{
  const {validAdlRank}=await import('../utils/liquidations.js')
  const sample={contract:'lot',symbol:'SOLUSDT',side:'long',mark:'105',markMs:at,eligible:true,rank:2,total:5,level:4}
  assert.ok(validAdlRank(sample,'lot','SOLUSDT'))
  for(const patch of [{contract:'other'},{symbol:'BTCUSDT'},{level:5},{total:1},{markMs:null}])
    assert.equal(validAdlRank({...sample,...patch},'lot','SOLUSDT'),false)
  assert.ok(validAdlRank({...sample,eligible:false,rank:null,total:null,level:0},'lot','SOLUSDT'))
})
