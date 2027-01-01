#!/bin/sh
set -eu
cd "$(dirname "$0")/前端"
if command -v node >/dev/null 2>&1; then
  exec node scripts/set-debug-ip.mjs "$@"
fi
for runtime in /opt/homebrew/bin/node /usr/local/bin/node; do
  if [ -x "$runtime" ]; then exec "$runtime" scripts/set-debug-ip.mjs "$@"; fi
done
echo "请安装 Node.js 后重新运行。"
exit 1
