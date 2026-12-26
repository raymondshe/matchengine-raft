#!/bin/zsh
# Isolate test balances, verification emails and the reference price history.
set -eu
cd "${0:A:h}/后端"
umask 077
executable="$PWD/target/release/exchange-server"
if [[ ! -x "$executable" || -n "$(find src *.sql Cargo.toml Cargo.lock -type f -newer "$executable" -print -quit)" ]]; then
  export PATH="$HOME/.cargo/bin:$PATH"
  cargo build --release --locked --bin exchange-server
fi
export EXCHANGE_SANDBOX_DB="$PWD/var/dual-sandbox/exchange.sqlite3"
export EXCHANGE_SANDBOX_BIND="0.0.0.0:9393"
unset EXCHANGE_SANDBOX_PERP_PROVIDER
export EXCHANGE_PERP_REFERENCE="dual-v1"
export EXCHANGE_MAIL_PICKUP="$PWD/var/dual-sandbox/开发信箱"
unset EXCHANGE_SMTP_HOST
print '双源合约联调使用独立测试账本。标记价和指数价取 Bitget 与 MEXC 公开报价的等权均值。'
print '顾客端 http://127.0.0.1:9393/'
print '工作台 http://127.0.0.1:9393/staff/'
exec "$executable" serve-c2c-sandbox
