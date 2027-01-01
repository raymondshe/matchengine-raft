"""Use a C2C buyer's funds for a separate customer's trades, then recover the final ledger."""
import json
from contextlib import ExitStack
from decimal import Decimal as D

from run_evm_withdrawals import PayoutLab, TOKEN
from run_spot_order_lists import buy_from_merchant, fund_from_chain, withdraw_remainder
from run_ledger_recovery import handoff, keys
from test_c2c_express import ExpressCase
from test_wallet_pay import BASE, authorization, op
from test_pay_refunds import BASE as REFUND, Refunds
from test_position_leverage import plan, action
from test_earn import terms as earn_terms, deposit as earn_deposit


def main():
    case = ExpressCase()
    case.setUp()
    with ExitStack() as stack:
        stack.callback(case.doCleanups)
        f = case.f
        lab = PayoutLab(f)
        stack.callback(lab.close)
        shop, shop_id, _ = case.user("wallet-merchant")
        buyer, buyer_id, _ = case.user("wallet-buyer")
        trader, uid, _ = case.user("wallet-trader")
        maker, _, _ = case.user("wallet-seller")
        fund_from_chain(case, lab.eth, shop, "USDT", 1000)
        fund_from_chain(case, lab.eth, maker, "ETH", 1)
        fund_from_chain(case, lab.eth, case.admin, "USDT", 500)
        buy_from_merchant(case, shop, shop_id, buyer)
        assert case.wallet(buyer)==300 and case.wallet(trader)==0
        q=f.cmd(trader,"pay_request",asset="USDT",amount="280")
        key=op()
        proof=authorization(f,buyer,q,key)
        sent=f.api(BASE+"/confirm",buyer,proof,key)
        assert sent["recipient"]==uid and case.wallet(buyer)==20 and case.wallet(trader)==280
        ref={"id":q["id"],"type":"wallet_pay"}
        ticket=f.cmd(trader,"ticket",receipt=ref,body="请核对 280 USDT 到账及后续划转")["id"]
        f.cmd(case.support,"claim_ticket",id=ticket)
        f.cmd(case.support,"message",id=ticket,body="已入账，划转记录可在资金流水中查看。")
        # The administrator's budget came through the private chain. Subscription
        # principal is returned before trading, and the reward stays in spot.
        product=f.cmd(case.admin,"earn_publish",**earn_terms(cap="1000",personal="500",bps=500))["product"]
        invested=f.cmd(trader,"earn_subscribe",**earn_deposit(product,"280"))
        assert case.wallet(trader)==0 and case.wallet(trader,"earn")==280
        case.wait_for(lambda:f.api('/earn',trader)['products'][0]['position']['pending']!='0')
        redeemed=f.cmd(trader,"earn_redeem",account="funding",amount="280",product=product)
        earned=D(redeemed["reward"])
        assert earned>0 and case.wallet(trader,"spot")==earned and case.wallet(trader)==280
        assert case.wallet(trader,"earn")==0
        saved=f.cmd(buyer,"earn_subscribe",**earn_deposit(product,"20"))
        earn_ticket=f.cmd(trader,"ticket",receipt=dict(type="earn",id=redeemed["id"]),body="核对申购本金赎回和奖励")["id"]
        for wallet,qty in [("spot",90),("margin:ETH",100),("futures",90)]:
            case.move(trader,wallet,qty)
        assert case.wallet(trader)==0
        # Top up the disposable Anvil sender. This fixture starts with 2,000
        # test tokens and has already sent 1,500 to the shop and administrator.
        lab.eth.send(TOKEN,data='0x40c10f19'+lab.eth.payer[2:].rjust(64,'0')+format(1_200_000_000,'064x'))
        fund_from_chain(case,lab.eth,trader,"USDT",1200)
        case.move(trader,"spot",1200)
        f.cmd(case.admin,"set_vip_program",active=True,expected="0",version=1)
        case.move(maker,"spot",1,"ETH")
        case.move(shop,"futures",200)
        f.cmd(case.admin,"fund_pool",asset="USDT",quantity="400")
        for venue,symbol in [("spot","ETH"),("perp","SOL")]:
            f.cmd(case.admin,"set_trade_fees",venue=venue,symbol=symbol,makerPpm=500,takerPpm=1000,expected="0")
        def elect(mode):
            rev=f.api("/fees/xlan",trader)["revision"]
            f.cmd(trader,"set_xlan_mode",mode=mode,expected=rev)
        elect("earn")
        case.order(maker,"sell",".03",2000)
        assert case.order(trader,"buy",".03",2000)["filled"]=="0.03"
        assert case.wallet(trader,"spot","ETH")==D(".02997")
        assert case.wallet(trader,asset="XLAN")==D(".003")
        withdraw_remainder(case,lab,trader)
        assert case.wallet(trader,"spot","ETH")==D(".00997")
        f.cmd(trader,"borrow",symbol="ETH",asset="USDT",quantity="50")
        case.order(maker,"sell",".06",2000)
        assert case.order(trader,"buy",".06",2000,wallet="margin")["filled"]=="0.06"
        assert case.wallet(trader,"margin:ETH","USDT")==30
        # Sell back to an independent counterparty and repay the outstanding USDT debt from proceeds.
        case.move(shop,"spot",100)
        case.order(shop,"buy",".04",2000)
        assert case.order(trader,"sell",".04",2000,wallet="margin",sideEffectType="AUTO_REPAY")["filled"]=="0.04"
        assert case.me(trader)["debt"]=="0"
        elect("auto")
        def perp(who,side,price,**kw):
            return case.order(who,side,"1",price,venue="perp",sym="SOL",leverage=5,**kw)
        perp(shop,"sell",100)
        assert perp(trader,"buy",100)["filled"]=="1"
        contract=f.api("/positions/risk?symbol=SOLUSDT",trader)["selected"]["id"]
        guard_path='/positions/guard?contract='+contract
        before=f.api(guard_path,trader)
        auth=f.cmd(trader,'position_guard',contract=contract,mode='auto',cap='10',keepFree='30',
                   stamp=before['policy']['stamp'])
        low=plan(f,trader,contract,2)
        adjusted=f.cmd(trader,"position_leverage",**action(low))
        assert (adjusted["marginBefore"],adjusted["marginAfter"])==("20","50")
        assert case.wallet(trader,"futures",field="held")==50
        up=plan(f,trader,contract,5,True)
        raised=f.cmd(trader,"position_leverage",**action(up))
        assert raised["amount"]=="30" and case.wallet(trader,"futures",field="held")==20
        assert f.api(guard_path,trader)['policy']['spent']=='0'
        f.cmd(trader,"ticket",receipt={"id":raised["id"],"type":"position_leverage"},body="核对杠杆回执")
        # Both customers close their original positions. No artificial counter-order or residual risk.
        perp(shop,"buy",102,contract=contract,intent="close")
        assert perp(trader,"sell",102,contract=contract,intent="close")["filled"]=="1"
        assert f.api("/positions/risk?symbol=SOLUSDT",trader)["count"]==0
        assert case.wallet(trader,"futures")==D("91.798")
        trail=f.api('/positions/guard/settings',trader)['items']
        assert len(trail)==1 and trail[0]['id']==auth['id'] and not trail[0]['active']
        credits=f.api("/fees/xlan",trader)
        assert len(credits["items"])==5 and credits["spent"]=="0.013"
        assert case.wallet(trader)==D("0.013")
        assert case.wallet(trader,asset="XLAN")==D("0.0051")
        # Snapshot the balances from the trades above, including the prior burn.
        drops='/xlan/drops'
        spot_before=case.wallet(trader,'spot')
        preview=f.api(drops+'/preview',case.admin,dict(asset='USDT',hours=24,cap='1',budget='1.25'))
        published=f.cmd(case.admin,'xlan_drop_publish',terms=preview['terms'],stamp=preview['stamp'])
        case.wait_for(lambda:f.api(drops,trader)['items'][0]['state']=='completed')
        share=f.api(drops+'/receipts',trader)['items'][0]
        assert share['campaign']==published['id'] and share['amount']=='1.25'
        assert case.wallet(trader,'spot')==spot_before+D('1.25') and case.wallet(trader,asset="XLAN")==D("0.0051")
        segments=f.api(drops+'/basis?id='+share['id'],trader)
        assert sum(int(x['weight']) for x in segments['items'])==int(share['weight'])
        drop_case=f.cmd(trader,'ticket',receipt={'type':'xlan_drop','id':share['id']},body='核对持有时间与空投到账')['id']
        # Close the remaining isolated position with fresh debt, protect the
        # actual sale price and move both currencies to spot in the same commit.
        f.cmd(trader,'borrow',symbol='ETH',asset='USDT',quantity='12')
        exit_maker=case.order(maker,'buy','.03',2000)['id']
        quote=f.api('/margin/exits/preview',trader,dict(symbol='ETH',mode='close',settle='USDT',sweep=True,bandBps=100))
        op_key=op()
        close_body=dict(terms=quote['terms'],stamp=quote['stamp'])
        closed=f.cmd(trader,'margin_exit',nonce=op_key,**close_body)
        assert closed['trade']['quantity']=='0.0199' and closed['trade']['cash']=='39.8'
        assert closed['legs'][0]['principal']=='12' and closed['legs'][1]['transferred']=='0.00004'
        assert case.me(trader)['debt']=='0' and case.wallet(trader,'margin:ETH')==0
        final_spot=spot_before+D('1.25')+D(closed['legs'][0]['transferred'])
        assert case.wallet(trader,'spot')==final_spot and case.wallet(trader,'spot','ETH')==D('0.01001')
        exit_ticket=f.cmd(trader,'ticket',receipt={'type':'margin_exit','id':closed['id']},body='核对逐仓结算中的两币划转')['id']
        settled_credits=f.api('/fees/xlan',trader)
        assert settled_credits['items'][1:]==credits['items'] and settled_credits['items'][0]['order']==closed['trade']['order']
        # Qualify from the trader's actual spot and isolated fees. The other
        # two earlier fills must count in futures only. Consume the added
        # private-chain funding in one customer order split across two resting lots.
        f.cmd(maker,'cancel_order',id=exit_maker)
        elect('earn')
        for qty in ['.5','.1']:case.order(maker,'sell',qty,2000)
        new_order=case.order(trader,'buy','.6',2000)['id']
        vip=f.api('/fees/vip',trader)
        credit=vip['items'][0]
        assert credit['order']==new_order and credit['amount']=='0.000005' and credit['level']==1
        assert credit['spot']=='1299.8' and credit['perp']=='202'
        assert case.wallet(trader,asset='ETH')==D('0.000005')
        vip_ticket=f.cmd(trader,'ticket',receipt=dict(type='vip',id=credit['id']),body='核对会员等级和 ETH 返费')['id']
        final_spot-=1200
        assert case.wallet(trader,'spot')==final_spot and case.wallet(trader,'spot','ETH')==D('0.60941')
        settled_credits=f.api('/fees/xlan',trader)
        report=f.api("/staff/ledger/audit",case.admin)
        assert report['vipCredits']==1
        # Reuse only these two customers' balances. Keep the new short open
        # during handoff, with an existing ticket for its linked reversal.
        perp(shop,'sell',100)
        perp(trader,'buy',100)
        risk='/positions/risk?symbol=SOLUSDT'
        original=f.api(risk,trader)['selected']['id']
        perp(shop,'buy',100,contract=original,intent='close')
        perp(shop,'buy',100)
        rev='/positions/reversals'
        checked=f.api(rev+'/preview',trader,dict(contract=original,leverage=3,bandBps=100))
        rev_key=op()
        reverse_body=dict(contract=original,terms=checked['terms'],stamp=checked['stamp'])
        rev_receipt=f.cmd(trader,'position_reverse',nonce=rev_key,**reverse_body)
        assert rev_receipt['direction']=='short' and len(rev_receipt['lots'])==1
        opposite=rev_receipt['lots'][0]['id']
        assert f.api(risk,trader)['selected']['id']==opposite
        assert f.api('/positions/margin?contract='+opposite,trader)['leverage']==3
        rev_case=f.cmd(trader,'ticket',receipt=dict(type='position_reverse',id=rev_receipt['id']),body='请核对反手成交原委托')['id']
        vip_after=f.api('/fees/vip',trader)
        assert vip_after['items'][3:]==vip['items']
        assert [v['amount'] for v in vip_after['items'][:3]]==['0.005']*3
        xlan_after=f.api('/fees/xlan',trader)
        assert xlan_after['items'][3:]==settled_credits['items']
        report=f.api('/staff/ledger/audit',case.admin)
        assert report['positionReversals']==1 and report['vipCredits']==4
        # A short position survives handoff. The user opts out of new exposure
        # while keeping the right to settle it against another customer's bid/ask.
        path='/trading/cooling'
        pause=f.api(path+'/preview',trader,dict(market='futures',days=3))
        assert pause['items']==[]
        limit=f.cmd(trader,'trade_cooling',terms=pause['terms'],stamp=pause['stamp'])
        assert f.api('/staff/ledger/audit',case.admin)['coolingPeriods']==1
        assert report['dropReceipts']==1 and report['marginExits']==1
        assert report["earnEvents"]==4 and report["mismatches"]==0 and report["walletPayments"]==1 and report["leverageAdjustments"]==2
        for domain in ("audit-c2c","audit-support","audit-wallets","audit-withdrawals","audit-trade-fees",
                       "audit-spot-settlements","audit-isolated-margin","audit-perp-closes","audit-funding"):
            f.cli(domain)
        recovery=keys(f)
        f.stop()
        handoff(f,*recovery)
        assert f.api(drops+'/receipts',trader)['items']==[share]
        assert f.api(drops+'/basis?id='+share['id'],trader)==segments
        assert f.api('/tickets/'+drop_case+'/messages',trader)['caseReceipt']['current']['id']==share['id']
        assert case.wallet(trader,'spot')==final_spot and case.wallet(trader,'spot','ETH')==D('0.60941')
        assert case.wallet(trader,asset='ETH')==D('0.000005')
        assert f.api('/fees/vip',trader)['items']==vip_after['items']
        assert f.api(rev+'?reference='+opposite,trader)['items'][0]['id']==rev_receipt['id']
        assert f.cmd(trader,'position_reverse',nonce=rev_key,**reverse_body)==rev_receipt
        assert f.api('/tickets/'+rev_case+'/messages',trader)['caseReceipt']['current']['openOrder']==rev_receipt['openOrder']
        assert f.api(risk,trader)['selected']['id']==opposite
        assert f.api(path,trader)['active']['futures']['id']==limit['id']
        case.order(trader,'buy','1',100,venue='perp',sym='SOL',leverage=5,want=403)
        assert f.api('/tickets/'+vip_ticket+'/messages',trader)['caseReceipt']['current']['movement']==credit['movement']
        assert f.cmd(trader,'margin_exit',nonce=op_key,**close_body)==closed
        restored_exit=f.api('/margin/exits?reference='+closed['legs'][0]['repayment'],trader)['items'][0]
        assert restored_exit['id']==closed['id'] and restored_exit['trade']==closed['trade']
        assert f.api('/tickets/'+exit_ticket+'/messages',trader)['caseReceipt']['current']['legs'][1]['credit']==closed['legs'][1]['credit']
        assert f.api(BASE+"/receipt",buyer,q,key)["item"]==sent
        assert f.api(BASE+"/confirm",buyer,proof,key)==sent
        assert case.wallet(buyer,"earn")==20 and f.api("/fees/xlan",trader)["items"]==xlan_after["items"]
        assert f.api("/earn/history",trader)["items"]==[redeemed,invested]
        assert f.api("/earn/history",buyer)["items"]==[saved]
        assert f.api("/tickets/"+earn_ticket+"/messages",trader)["caseReceipt"]["current"]["reward"]==redeemed["reward"]
        final=f.cmd(buyer,"earn_redeem",account="funding",amount="20",product=product)
        assert case.wallet(buyer)==20 and case.wallet(buyer,"earn")==0 and D(final["reward"])>0
        assert f.api("/tickets/"+ticket+"/messages",trader)["caseReceipt"]["current"]["id"]==q["id"]
        assert f.api("/positions/leverage/history",trader)["items"]==[raised,adjusted]
        assert f.api('/positions/guard/settings',trader)['items']==trail
        perp(shop,'sell',100,contract=opposite,intent='close')
        perp(trader,'buy',100,contract=opposite,intent='close')
        assert case.wallet(trader,'futures')==D('91.398') and case.wallet(trader,'futures',field='held')==0
        pnl=f.api('/positions/pnl?period=30d',trader)['totals']
        assert (pnl['netTransfer'],pnl['settled'],pnl['commission'],pnl['pnl'],pnl['closing'])==('90','2','0.602','1.398','91.398')
        assert all(f.api(risk,t)['count']==0 for t in [shop,trader])
        # Return some of the original payment from realized, released margin.
        # Keep the pre-handoff support receipt intact and transfer the refund to spot.
        case.move(trader,"funding","10.00000001",source="futures")
        before=case.wallet(trader)
        helper=Refunds()
        helper.f,helper.aid,helper.b=f,buyer_id,trader
        refund=helper.preview(sent,"10.00000001")["terms"]
        rk,rp=helper.proof(refund)
        returned=helper.post(rk,rp)
        assert returned["refund"]["remaining"]=="269.99999999"
        assert f.api(REFUND+"/resolve",trader,refund,rk)["item"]==returned
        assert case.wallet(trader)==before-D("10.00000001")
        assert case.wallet(trader,"futures")==D("81.39799999")
        assert case.wallet(buyer)==D("30.00000001")
        assert case.wallet(buyer,"spot")==D(final["reward"])
        case.move(buyer,"spot","10.00000001")
        assert case.wallet(buyer,"spot")==D(final["reward"])+D("10.00000001") and case.wallet(buyer)==20
        assert f.api(BASE+"/receipt",buyer,q,key)["item"]==sent
        assert f.api(BASE+"?original="+q["id"],buyer)["items"][0]["id"]==returned["id"]
        report=f.api('/staff/ledger/audit',case.admin)
        assert report['mismatches']==0 and report['walletRefunds']==1
        for cmd in ('audit-wallets','audit-support','audit-perp-closes','audit-trade-fees'):
            f.cli(cmd)
        print(json.dumps(dict(c2c=300,paid=280,spotETH="0.02997",externalETH="0.019",debtAfter="0",futuresBeforeReturn="91.398",refundToSpot="10.00000001",futures="81.39799999",reversedSOL=1,
                              marginExitUSDT=closed['trade']['cash'],vipETH=credit['amount'],xlanBurn=settled_credits["spent"],xlanReward=share['amount'],redeemed=280,earned=str(earned),restoredPrincipal=20,mismatches=0,restored=True)))


if __name__ == "__main__":
    main()
