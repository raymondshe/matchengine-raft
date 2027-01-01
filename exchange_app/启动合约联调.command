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
export EXCHANGE_SANDBOX_DB="$PWD/var/perp-sandbox/exchange.sqlite3"
export EXCHANGE_SANDBOX_BIND="0.0.0.0:9392"
unset EXCHANGE_PERP_REFERENCE
export EXCHANGE_SANDBOX_PERP_PROVIDER="bitget"
export EXCHANGE_MAIL_PICKUP="$PWD/var/perp-sandbox/开发信箱"
unset EXCHANGE_SMTP_HOST
print '独立合约联调库只使用测试余额，标记价和指数价来自 Bitget 公开行情。'
print '顾客端 http://127.0.0.1:9392/'
print '工作台 http://127.0.0.1:9392/staff/'
exec "$executable" serve-c2c-sandbox
