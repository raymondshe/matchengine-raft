"""Upgrade a funded isolated wallet and deliver its offline warnings to a private TLS SMTP relay."""
from argparse import ArgumentParser
from contextlib import ExitStack,closing
from decimal import Decimal
from email import policy
from email.parser import BytesParser
from pathlib import Path
import json
import socket
import socketserver
import sqlite3
import threading
import time
import uuid

import fixture
from run_insurance_settlements import FundedExchange
from run_margin_topups import funded_long, records
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_mail_transport import Relay, certificate


def main(previous=None):
    current=fixture.BIN
    try:
        if previous:fixture.BIN=previous
        with ExitStack() as stack:
            exchange=FundedExchange(stack)
            f,case=exchange.f,exchange.case
            token,uid,creds,_=funded_long(exchange,base_in_spot=False)
            maker,_,_=case.user('风险接盘')
            exchange.deposit(maker,1100);case.move(maker,'spot',1100)
            case.order(maker,'buy',1,1050)
            before=records(f.db)
            if previous:
                f.stop();fixture.BIN=current;f.start()
                assert records(f.db)==before
            assert f.api('/margin/calls',token)['items']==[]
            context=certificate(f.path)
            with socket.socket() as held:held.bind(('127.0.0.1',0));port=held.getsockname()[1]
            f.stop();f.env.update(EXCHANGE_SMTP_HOST='localhost',EXCHANGE_SMTP_TLS='implicit',
                EXCHANGE_SMTP_PORT=str(port),EXCHANGE_MAIL_FROM='exchange@integration.test',EXCHANGE_SMTP_CA_FILE=str(f.path/'root.crt'))
            f.start()
            rule=dict(symbol='ETH',thresholdPercent=155,repeatHours=4,expectedRevision='0',nonce=uuid.uuid4().hex)
            with second_service(f) as peer:
                assert f.cmd(token,'margin_call_settings',**rule)==peer.cmd(token,'margin_call_settings',**rule)
                f.prices['ETH']=1450
                events=lambda:f.api('/margin/calls?symbol=ETH',token)['items']
                case.wait_for(lambda:len(events())==1 and events()[0]['mail']['state']=='queued' and events()[0]['mail']['attempts']>=1)
                initial=events()[0]
                assert initial['severity']=='call' and initial['thresholdPercent']==155
                assert case.wallet(token,'spot')==100
                f.stop();f.start()
                relay=stack.enter_context(socketserver.ThreadingTCPServer(('127.0.0.1',port),Relay))
                relay.daemon_threads=True;relay.context=context;relay.mode='implicit';relay.smtp_utf8=True;relay.messages=[];relay.received_plaintext=False
                thread=threading.Thread(target=relay.serve_forever,daemon=True);thread.start();stack.callback(relay.shutdown)
                try:case.wait_for(lambda:events()[0]['mail']['state']=='sent',75)
                except AssertionError:raise AssertionError((events()[0]['mail'],len(relay.messages))) from None
                first=events()[0];assert first['mail']['attempts']>=2 and first['mail']['transport']=='smtp'
                relay.temporarily_unavailable=True
                f.prices['ETH']=1050
                case.wait_for(lambda:len(events())==2 and events()[0]['outcome']=='repaid' and events()[0]['mail']['state']=='queued' and events()[0]['mail']['attempts']>=1,50)
                assert len(relay.messages)==1 and f.api('/margin/risk?symbol=ETH',token)['account']['status']=='clear'
                relay.temporarily_unavailable=False
                case.wait_for(lambda:events()[0]['mail']['state']=='sent',55)
                final=events()[0]
                assert final['severity']=='liquidation' and final['cycle']==first['cycle']
                assert case.wallet(maker,'spot','ETH')==1
                assert case.wallet(token,'spot')==100
                assert f.api('/margin/risk?symbol=ETH',token)['account']['status']=='clear'
                messages=[BytesParser(policy=policy.default).parsebytes(v) for v in relay.messages]
                assert len(messages)==2 and not relay.received_plaintext
                for message,notice in zip(messages,[first,final]):
                    assert message['To']==creds['email'] and notice['id'] in str(message['Message-ID'])
                    assert 'ETH/USDT' in message.get_content() and str(notice['seq']) in message.get_content()
                    assert token not in message.get_content() and uid not in message.get_content()
                ack=f.cmd(token,'read_margin_call',id=final['id'],through=True)
                assert ack['owner']==uid and not f.api('/margin/calls',token)['unread']
                ticket=f.cmd(token,'ticket',receipt={'type':'margin_call','id':final['id']},body='请核对本轮触线记录与还款')['id']
                facts=f.api('/tickets/'+ticket+'/messages',exchange.admin)['caseReceipt']['initial']['marginCall']
                assert facts['markTime']==final['markTime'] and facts['markPrice']=='1050'
            report=command(f,'audit-margin-calls')
            assert (report['events'],report['cycles'],report['rules'],report['mismatches'])==(2,1,1,0)
            priv=f.path/'recover.agekey';recipient=command(f,'ledger-recovery-key',priv)['recipient'];pin=command(f,'ledger-backup-authority')['authority']
            command(f,'backup-ledger',recipient,f.path/'archive')
            command(f,'restore-ledger',f.path/'archive',pin,priv,f.path/'review')
            assert command(f,'audit-margin-calls',db=f.path/'review/exchange.sqlite3')==report
            f.cli('audit-wallets');f.cli('audit-support');case.tearDown()
            print(json.dumps({'confirmedFunding':True,'fundedSpotETHBought':'1','states':['call','liquidation'],'actualRepayment':True,'repaidDuringMailOutage':True,
                'tlsMessages':len(messages),'uniqueMessageIDs':len(set(str(m['Message-ID']) for m in messages)),
                'firstAttempts':first['mail']['attempts'],'upgraded':bool(previous),'encryptedRestore':True,'mismatches':0}))
    finally:fixture.BIN=current


if __name__=='__main__':
    args=ArgumentParser();args.add_argument('--upgrade-from',type=Path)
    main(args.parse_args().upgrade_from)
