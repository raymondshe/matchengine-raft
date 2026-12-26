"""Personally scoped statement files through the normal signed funding and trading APIs."""
import csv
import io
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from datetime import UTC, datetime, timedelta, timezone
from decimal import Decimal
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service


class AccountStatements(ExpressCase):
    def setUp(self):
        super().setUp()
        self.user1, self.uid, _ = self.user('statement-owner')
        self.other, self.peer, _ = self.user('statement-peer')
        self.today = datetime.now(timezone(timedelta(hours=8))).date().isoformat()

    def form(self, kind='ledger', **extra):
        return dict(kind=kind, startDate=self.today, endDate=self.today, **extra)

    def start(self, terms, key=None, want=200, service=None):
        return (service or self.f).api('/statements', self.user1, terms, key or uuid.uuid4().hex, want=want)

    def ready(self, report):
        def get():
            return next((r for r in self.f.api('/statements?limit=50', self.user1)['items'] if r['id']==report), None)
        self.wait_for(lambda: get()['state']=='ready')
        return get()

    def raw(self, report, token=None, want=200):
        user = self.user1 if token is None else token
        path = '/statements/'+report+'/file'
        req = Request(self.f.base+'/api'+path, headers=self.f.request_headers(path,'GET',token=user))
        try:
            response = urlopen(req,timeout=8)
        except HTTPError as error:
            response = error
        with response:
            self.assertEqual(response.status,want)
            body = response.read()
            if want == 200:
                self.assertEqual(response.headers.get_content_type(),'text/csv')
                self.assertEqual(int(response.headers['Content-Length']),len(body))
                self.assertIn('no-store',response.headers['Cache-Control'])
                self.assertIn(report,response.headers['Content-Disposition'])
                self.assertTrue(body.startswith(b'\xef\xbb\xbf'))
            return body

    def records(self, item):
        return list(csv.DictReader(io.StringIO(self.raw(item['id']).decode('utf-8-sig'), newline='')))

    def test_real_partial_fill_fee_cancel_assets_owner_and_ready_notice(self):
        self.credit(self.user1, 1, native=True)
        self.move(self.user1,'spot',1,'ETH')
        self.credit(self.other, 200)
        self.move(self.other,'spot',200)
        self.f.cmd(self.admin,'set_trade_fees',venue='spot',symbol='ETH',makerPpm=500,takerPpm=1000,expected='0')
        order=self.order(self.user1,'sell','.09',2000)['id']
        self.order(self.other,'buy','.02',2000)
        self.order(self.other,'buy','.03',2000)
        self.f.cmd(self.user1,'cancel_order',id=order)
        report=self.start(self.form('trades',account='spot',asset='ETH',notifyEmail=True))['item']
        done=self.ready(report['id'])
        rows=self.records(done)
        self.assertEqual([(r['钱包'],r['成交数量'],r['成交额(USDT)'],r['实付手续费'],r['手续费资产'],r['成交角色']) for r in rows],
                         [('现货账户','0.02','40','0.02','USDT','挂单'),('现货账户','0.03','60','0.03','USDT','挂单')])
        self.assertEqual({(r['委托编号'],r['账户UID']) for r in rows},{(order,self.uid)})
        self.assertEqual(len(self.raw(done['id'])),int(done['bytes']))
        ref={'type':'statement','id':done['id']}
        self.f.api('/tickets/receipt',self.other,ref,want=422)
        case=self.f.cmd(self.user1,'ticket',receipt=ref,body='请核对这份导出账单')['id']
        self.assertTrue(self.f.api('/tickets/'+case+'/messages',self.support)['needsClaim'])
        self.f.cmd(self.support,'claim_ticket',id=case)
        card=self.f.api('/tickets/'+case+'/messages',self.support)['caseReceipt']
        self.assertEqual((card['key'],card['current']['statement']['rows']),(ref,'2'))
        self.assertNotIn('filename',card['current'])
        staff='/staff/accounts/'+self.uid+'/statements'
        self.assertEqual(self.f.api(staff,self.admin)['items'][0]['id'],done['id'])
        for token in (self.user1,self.support): self.f.api(staff,token,want=403)
        self.f.cmd(self.support,'message',id=case,body='已核对该账单的生成时间和两条成交记录')
        self.assertIn('两条成交记录',self.f.api('/tickets/'+case+'/messages',self.user1)['messages'][-1]['body'])
        self.f.cli('audit-support')
        for token in (self.other,self.admin,self.support): self.raw(done['id'],token,404)
        self.raw(done['id'],'',401)
        self.assertEqual(self.f.api('/statements',self.other)['items'],[])
        path='/statements?owner='+self.uid
        with self.assertRaises(HTTPError) as failure:
            urlopen(Request(self.f.base+'/api'+path,headers=self.f.request_headers(path,'GET',token=self.other)),timeout=5)
        self.assertEqual(failure.exception.code,400)
        failure.exception.close()
        def notified():
            return any('Subject: Account statement ready' in p.read_text() and done['id'] in p.read_text() for p in (self.f.path/'mailbox').glob('*.eml'))
        self.wait_for(notified)
        book=self.ready(self.start(self.form())['item']['id'])
        ledger=self.records(book)
        self.assertIn('撤回剩余委托',{r['业务类型'] for r in ledger})
        self.assertEqual({r['账户UID'] for r in ledger},{self.uid})
        totals={}
        for r in ledger:
            k=r['钱包'],r['资产']
            f,h=totals.get(k,(Decimal(0),Decimal(0)))
            totals[k]=(f+Decimal(r['可用变动']),h+Decimal(r['冻结变动']))
            self.assertEqual(totals[k],(Decimal(r['变动后可用']),Decimal(r['变动后冻结'])))
        self.assertEqual(totals['现货账户','USDT'],(Decimal('99.95'),Decimal(0)))
        self.assertEqual(totals['现货账户','ETH'],(Decimal('.95'),Decimal(0)))
        self.f.cli('audit-wallets')

    def test_restart_cas_snapshot_racing_workers_and_later_deposits(self):
        self.credit(self.user1, 10)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            # Archived imported rows with a harmless literal formula and CSV punctuation.
            statement="""INSERT INTO movements(ref,uid,wallet,asset,free_delta,held_delta,free_after,held_after,reason,created)
                SELECT ?,uid,wallet,asset,0,0,free_after,held_after,?,created FROM movements WHERE uid=? ORDER BY seq DESC LIMIT 1"""
            db.executemany(statement,[(f'old-{n}','=1+1' if n==257 else '历史,"调账"\n复核',self.uid) for n in range(520)])
            db.execute("""CREATE TRIGGER statement_fixture_outage BEFORE INSERT ON statement_csv_parts WHEN NEW.part=1
                        BEGIN SELECT RAISE(ABORT,'fixture storage interruption'); END""")
        body=self.form(account='funding',asset='USDT')
        key=uuid.uuid4().hex
        one=self.start(body,key)['item']['id']
        def parts():
            with closing(sqlite3.connect(self.f.db)) as db:
                return db.execute('SELECT parts FROM account_statements WHERE id=?',(one,)).fetchone()[0]
        self.wait_for(lambda:parts()==1)
        self.raw(one,want=409)
        self.credit(self.user1,5)
        self.f.stop(); self.f.start()
        with closing(sqlite3.connect(self.f.db)) as db,db:
            db.execute('DROP TRIGGER statement_fixture_outage')
            db.execute("UPDATE account_statements SET next_ms=0 WHERE id=?",(one,))
        with second_service(self.f) as replica, ThreadPoolExecutor(6) as pool:
            ids=list(pool.map(lambda n:self.start(body,key,service=self.f if n%2 else replica)['item']['id'],range(12)))
            self.assertEqual(set(ids),{one})
            done=self.ready(one)
        rows=self.records(done)
        self.assertEqual(len(rows),521)
        self.assertEqual(len({r['流水编号'] for r in rows}),521)
        self.assertEqual(rows[-1]['变动后可用'],'10')
        self.assertIn("'=1+1",{r['业务类型'] for r in rows})
        self.assertIn('历史,"调账"\n复核',{r['业务类型'] for r in rows})
        self.assertEqual(self.wallet(self.user1),15)
        self.start(self.form('trades'),key,want=422)
        self.assertEqual(self.f.api('/statements',self.user1)['used'],1)
        self.f.cli('audit-wallets')

    def test_limits_empty_csv_ownership_expiration_and_history(self):
        valid = self.form()
        for override in (
            {"startDate": "2026-02-30"},
            {"endDate": "2099-01-01"},
            {"startDate": "1999-01-01"},
            {"kind": "trades", "asset": "USDT"},
            {"kind": "trades", "account": "funding"},
            {"account": "other"},
        ):
            self.start({**valid, **override}, want=422)
        self.f.api("/statements", self.support, valid, uuid.uuid4().hex, want=422)
        first = self.start(valid)["item"]
        done = self.ready(first["id"])
        self.assertEqual(self.records(done), [])
        self.assertEqual(done["expiresMs"] - done["readyMs"], 7 * 86400000)
        self.assertEqual(
            next(
                iter(csv.reader(io.StringIO(self.raw(done["id"]).decode("utf-8-sig"))))
            )[0],
            "账户UID",
        )
        for _ in range(14):
            self.start(valid)
        self.start(valid, want=429)
        firstpage = self.f.api("/statements?limit=8", self.user1)
        rest = self.f.api("/statements?limit=8&before=" + firstpage["next"], self.user1)
        self.assertIsNone(rest["next"])
        self.assertEqual(
            (
                len({r["id"] for r in firstpage["items"] + rest["items"]}),
                firstpage["used"],
            ),
            (15, 15),
        )
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE account_statements SET expires_ms=? WHERE id=?",
                (int(time.time() * 1000), done["id"]),
            )
        self.raw(done["id"], want=410)

        def cleared():
            with closing(sqlite3.connect(self.f.db)) as db:
                return db.execute(
                    "SELECT s.state,COUNT(p.part) FROM account_statements s LEFT JOIN statement_csv_parts p ON p.statement=s.seq WHERE s.id=? GROUP BY s.seq",
                    (done["id"],),
                ).fetchone() == ("expired", 0)

        self.wait_for(cleared)

    # Both export zones share the existing signed statement and support workflow.
    def test_utc_ledger_midnight_matches_balance_days_and_preserves_legacy_retry(self):
        self.credit(self.user1, 50)
        self.move(self.user1, "spot", 20)
        with closing(sqlite3.connect(self.f.db)) as db, db:
            db.execute(
                "UPDATE movements SET created=strftime('%s','2024-02-29 16:00:00')-CASE WHEN wallet='funding' AND free_delta>0 THEN 1 ELSE 0 END WHERE uid=?",
                (self.uid,),
            )
        base = {
            "kind": "ledger",
            "asset": "USDT",
            "account": None,
            "notifyEmail": False,
            "startDate": "2024-02-29",
            "endDate": "2024-02-29",
        }
        nonce = uuid.uuid4().hex
        legacy = self.start(base, nonce)["item"]
        self.assertNotIn("zone", legacy["terms"])
        self.assertEqual(
            legacy["id"], self.start(dict(base, zone="UTC+8"), nonce)["item"]["id"]
        )
        self.start(dict(base, zone="UTC"), nonce, want=422)
        utc = self.start(dict(base, zone="UTC"))["item"]
        local = self.records(self.ready(legacy["id"]))
        self.assertEqual([x["时间(UTC+8)"] for x in local], ["2024-02-29 23:59:59"])
        report = self.ready(utc["id"])
        rows = self.records(report)
        self.assertEqual(
            [x["时间(UTC)"] for x in rows],
            ["2024-02-29 15:59:59", "2024-02-29 16:00:00", "2024-02-29 16:00:00"],
        )
        day = self.f.api(
            "/wallets/balance-days?asset=USDT&zone=UTC&start=2024-02-29&end=2024-02-29",
            self.user1,
        )["items"][0]
        self.assertEqual(day["count"], len(rows))
        self.assertEqual(
            Decimal(day["delta"]["total"]),
            sum(Decimal(x["可用变动"]) + Decimal(x["冻结变动"]) for x in rows),
        )
        key = {"type": "statement", "id": report["id"]}
        case = self.f.cmd(self.user1, "ticket", receipt=key, body="请核对 UTC 日期")[
            "id"
        ]
        self.f.cmd(self.support, "claim_ticket", id=case)
        data = self.f.api("/tickets/" + case + "/messages", self.support)["caseReceipt"]
        self.assertEqual(data["initial"]["statement"]["zone"], "UTC")
        self.assertEqual(data["current"]["statement"]["zone"], "UTC")
        history = self.f.api("/staff/accounts/" + self.uid + "/statements", self.admin)
        self.assertEqual(
            (history["used"], history["items"][0]["terms"]["zone"]), (2, "UTC")
        )
        self.f.cli("audit-support")

    def test_utc_spot_trades_preserve_millisecond_precision_and_amounts(self):
        self.credit(self.user1, 1, native=True)
        self.move(self.user1, "spot", 1, "ETH")
        self.credit(self.other, 200)
        self.move(self.other, "spot", 200)
        self.order(self.user1, "sell", ".01", 2000)
        self.order(self.other, "buy", ".01", 2000)

        def sample(zone):
            today = datetime.now(
                UTC if zone == "UTC" else timezone(timedelta(hours=8))
            ).date()
            q = {
                "kind": "trades",
                "zone": zone,
                "startDate": (today - timedelta(days=1)).isoformat(),
                "endDate": today.isoformat(),
            }
            r = self.ready(self.start(q)["item"]["id"])
            rows = self.records(r)
            self.assertEqual(len(rows), 1)
            return rows[0]

        local, utc = sample("UTC+8"), sample("UTC")
        hour = local.pop("成交时间(UTC+8)")
        universal = utc.pop("成交时间(UTC)")
        self.assertEqual(local, utc)
        self.assertEqual(
            datetime.fromisoformat(hour) - datetime.fromisoformat(universal),
            timedelta(hours=8),
        )
        self.assertRegex(universal, r"\.\d{3}$")
        self.f.cli("audit-wallets")
