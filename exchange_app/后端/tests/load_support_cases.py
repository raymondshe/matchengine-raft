"""Concurrent authenticated support and matching with a dense, disposable chat archive."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Barrier
from urllib.parse import quote
import json
import sqlite3
import time
import uuid

from fixture import Instance
from load_market import stats
from test_platform import PlatformCase


def main():
    case = PlatformCase()
    case.sandbox = True
    with Instance(sandbox=True) as f:
        case.f = f
        agent = f.api('/login', data=f.staff['客服坐席'])['token']
        customers = []
        total_customers, archive, rounds = 24, 20000, 16
        for i in range(total_customers):
            user, uid, _ = case.user('support-load-' + str(i))
            f.cmd(user, 'sandbox_fund')
            transfer = case.move(user, 'spot', 100)['id']
            case.move(user, 'futures', 200)
            case_id = f.cmd(
                user, 'ticket', receipt={'type': 'transfer', 'id': transfer}, body='核对账户划转'
            )['id']
            f.cmd(agent, 'claim_ticket', id=case_id)
            customers.append((user, uid, case_id))
        maker, _, _ = case.user('support-liquidity')
        f.cmd(maker, 'sandbox_fund')
        case.move(maker, 'futures', 500)
        case.order(maker, 'sell', '6.4', 100, sym='SOL', venue='perp', leverage=5)
        with closing(sqlite3.connect(f.db, timeout=10)) as db, db:
            entries = [(str(uuid.uuid4()), customers[n % total_customers][1]) for n in range(archive)]
            db.executemany(
                "INSERT INTO tickets(id,uid,subject,state,created,updated) VALUES(?,?,'历史咨询','closed',1,1)",
                entries,
            )
            db.executemany(
                "INSERT INTO messages(ticket,sender,body,created) VALUES(?,?,'已核对',1)", entries
            )
            db.executemany(
                'INSERT INTO reads(uid,ticket,seq) SELECT ?,?,MAX(seq) FROM messages WHERE ticket=?',
                [(uid, t, t) for t, uid in entries],
            )
            seat = db.execute("SELECT id FROM users WHERE role='support' LIMIT 1").fetchone()[0]
            backlog = 8192
            db.executemany(
                "INSERT INTO messages(ticket,sender,body,created) VALUES(?,?,'历史接待消息',1)",
                [(customers[0][2], seat)] * backlog,
            )
        actual = f.api('/tickets/inbox?scope=mine&limit=1&include=' + customers[0][2], customers[0][0])
        assert actual['selected']['unread'] == backlog
        barrier = Barrier(33)

        def worker(i):
            barrier.wait(timeout=12)
            lat = []
            token, uid, tid = customers[i % total_customers]
            cursor = ''
            for j in range(rounds):
                start = time.perf_counter()
                if i < 8:
                    reply = f.cmd(token, 'message', id=tid, body='消息 ' + str(j))
                    assert reply['seq'] > 0
                    kind = 'reply'
                elif i < 16:
                    r = f.api('/tickets/' + tid + '/messages', agent)
                    assert r['caseReceipt']['current']['amount'] == '100'
                    f.api('/tickets/' + tid + '/read', agent, {'seq': r['messages'][-1]['cursor']})
                    kind = 'room_and_read'
                elif i < 24:
                    r = case.order(token, 'buy', '.05', 100, sym='SOL', venue='perp', leverage=5)
                    assert r['filled'] == '0.05'
                    kind = 'execution'
                else:
                    path = '/tickets/inbox?scope=mine&lane=closed&limit=20' + (
                        '&before=' + quote(cursor, safe='') if cursor else ''
                    )
                    page = f.api(path, token)
                    assert len(page['items']) == 20 and all(t['uid'] == uid for t in page['items'])
                    cursor = page['next']
                    kind = 'archive'
                lat.append((time.perf_counter() - start) * 1000)
            return kind, lat

        with ThreadPoolExecutor(32) as pool:
            jobs = [pool.submit(worker, i) for i in range(32)]
            start = time.perf_counter()
            barrier.wait(timeout=12)
            result = [t.result() for t in jobs]
            elapsed = time.perf_counter() - start
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute('SELECT count(*) FROM support_cases').fetchone() == (total_customers,)
            assert db.execute('SELECT count(*) FROM messages').fetchone() == (
                archive + backlog + total_customers + 8 * rounds,
            )
            assert db.execute('SELECT count(*),sum(quantity) FROM fills').fetchone() == (128, 640000000)
            for sql, index in [
                (
                    "SELECT seq FROM support_inbox WHERE owner='x' AND state='closed' AND seq<123 ORDER BY seq DESC LIMIT 20",
                    'support_owner_state',
                ),
                (
                    "SELECT seq FROM support_inbox WHERE agent='x' AND state='open' AND seq<123 ORDER BY seq DESC LIMIT 20",
                    'support_agent_page',
                ),
                (
                    "SELECT position FROM support_message_positions WHERE ticket='x' AND seq<321 ORDER BY seq DESC LIMIT 1",
                    'support_position',
                ),
                (
                    "SELECT seq FROM movements WHERE uid='x' AND reason='账户划出' AND reason IN ('账户划出','账户划入') AND ref='r' AND seq<123 ORDER BY seq DESC LIMIT 20",
                    'support_transfer_reference',
                ),
                ("SELECT through_seq FROM support_owner_unread WHERE owner='x'", 'support_unread_owner'),
            ]:
                assert index in str(db.execute('EXPLAIN QUERY PLAN ' + sql).fetchall())
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
        f.cli('audit-support')
        case.tearDown()
        print(
            json.dumps(
                dict(
                    clients=32,
                    customers=total_customers,
                    archive=archive,
                    thread_backlog=backlog,
                    cases=total_customers,
                    messages=8 * rounds,
                    receipt_reads=8 * rounds,
                    page_reads=8 * rounds,
                    perp_fills=8 * rounds,
                    elapsed_s=round(elapsed, 3),
                    latency={
                        kind: stats([t for name, times in result if name == kind for t in times])
                        for kind in ('reply', 'room_and_read', 'execution', 'archive')
                    },
                    mismatches=0,
                )
            )
        )


if __name__ == '__main__':
    main()
