import csv
import io
from decimal import Decimal
from urllib.request import Request, urlopen


def decode_statement(contents):
    assert contents.startswith(b'\xef\xbb\xbf')
    return list(csv.DictReader(io.StringIO(contents.decode('utf-8-sig'), newline='')))


def read_statement(f, token, report):
    path='/statements/'+report+'/file'
    request=Request(f.base+'/api'+path,headers=f.request_headers(path,'GET',token=token))
    with urlopen(request,timeout=10) as result:
        return decode_statement(result.read())


def verify_trades(contents, uid, history):
    rows=decode_statement(contents)
    assert {r['账户UID'] for r in rows}=={uid}
    spot=[r for r in rows if r['委托编号']==history['partial']]
    assert [(r['成交数量'],r['成交额(USDT)'],r['实付手续费'],r['手续费资产'],r['成交角色']) for r in spot]==[
        ('0.003','6','0.003','USDT','挂单'),('0.007','14','0.007','USDT','挂单')]
    closing=[r for r in rows if r['委托编号']==history['settlement']]
    assert [(r['钱包'],r['用途'],r['成交数量'],r['已实现盈亏(USDT)']) for r in closing]==[('合约账户','平仓','0.5','1')]
    return len(rows)


def verify_balances(contents, uid):
    rows=decode_statement(contents)
    assert {r['账户UID'] for r in rows}=={uid}
    totals={}
    for r in rows:
        key=r['钱包'],r['资产']
        f,h=totals.get(key,(Decimal(0),Decimal(0)))
        totals[key]=f+Decimal(r['可用变动']),h+Decimal(r['冻结变动'])
        assert totals[key]==(Decimal(r['变动后可用']),Decimal(r['变动后冻结']))
    assert any(r['业务类型']=='撤回剩余委托' for r in rows) and any(r['业务类型']=='成交手续费' for r in rows)
    return len(rows)
