"""An independent RFC 6238 client for temporary test accounts."""
import base64
import hashlib
import hmac
import struct
import time


def otp(key, offset=0):
    counter = int(time.time()) // 30 + offset
    mac = hmac.new(base64.b32decode(key), struct.pack('>Q', counter), hashlib.sha1).digest()
    value = struct.unpack_from('>I', mac, mac[-1] & 15)[0] & 0x7fffffff
    return f'{value % 1000000:06}'


def setup(f, token, account):
    proof = f.email_proof('authenticator_enable', account, token=token)
    return f.api('/auth/authenticator/setup', token, {**account, **proof})


def enable(f, token, settings, offset=-1):
    return f.api('/auth/authenticator/enable',token,{
        'enrollment':settings['enrollment'], 'authenticatorCode':otp(settings['setupKey'],offset),
    })
