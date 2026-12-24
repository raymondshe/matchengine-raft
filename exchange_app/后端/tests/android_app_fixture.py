"""Connect the synchronized uni-app development build to a disposable LAN ledger on the selected handset."""
from contextlib import contextmanager
from pathlib import Path
import hashlib
import json
import subprocess
import time

FRONT=Path(__file__).resolve().parents[2]/'前端'

@contextmanager
def installed_app(serial,host,port):
    def adb(*args):
        return subprocess.check_output(['adb','-s',serial,*args],text=True,stderr=subprocess.DEVNULL).strip()
    model=adb('shell','getprop','ro.product.model')
    assert model.startswith('22') and 'adb-tls-connect' in serial and adb('shell','getprop','ro.kernel.qemu')!='1'
    config=FRONT/'config/debug-server.json'
    original=config.read_bytes(); normal=json.loads(original)
    assert host==normal['host'] and port not in (normal['port'],8080,9386,9387)
    remote='/sdcard/Android/data/io.dcloud.HBuilder/apps/HBuilder/www/app-service.js'
    bundle=FRONT/'unpackage/dist/dev/app-plus/app-service.js'
    def point(port):
        subprocess.run(['node','scripts/set-debug-ip.mjs',host,str(port)],cwd=FRONT,stdout=subprocess.DEVNULL,check=True)
    def sync(port):
        deadline=time.monotonic()+75
        while time.monotonic()<deadline:
            if bundle.exists():
                data=bundle.read_bytes()
                if f'const host = "{host}";'.encode() in data and f'const port = {port};'.encode() in data:
                    try:
                        if adb('shell','sha256sum',remote).split()[0]==hashlib.sha256(data).hexdigest():return
                    except (subprocess.CalledProcessError,IndexError): pass
            time.sleep(.4)
        raise RuntimeError('HBuilderX has not synchronized the development app to the requested wireless handset')
    def restart():
        adb('shell','am','force-stop','io.dcloud.HBuilder')
        adb('shell','am','start','-n','io.dcloud.HBuilder/io.dcloud.PandoraEntry')
        for _ in range(80):
            try:
                pid=adb('shell','pidof','io.dcloud.HBuilder')
                if pid and 'webview_devtools_remote_'+pid in adb('shell','cat','/proc/net/unix'):return pid
            except subprocess.CalledProcessError: pass
            time.sleep(.25)
        raise RuntimeError('HBuilderX development WebView did not start')
    try:
        point(port)
        sync(port)
        pid=restart()
        local=adb('forward','tcp:0','localabstract:webview_devtools_remote_'+pid)
        try:
            yield local,model,adb
        finally:
            adb('forward','--remove','tcp:'+local)
    finally:
        if json.loads(config.read_bytes())=={'host':host,'port':port}:
            point(normal['port'])
            sync(normal['port'])
            restart()
        assert config.read_bytes()==original,'Debug settings were changed outside this test'
