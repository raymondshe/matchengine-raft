#!/bin/zsh
# Reveal recent login emails in Finder without reading their contents.
set -eu
root="${0:A:h}/后端/var"
typeset -a mailboxes folders recent
mailboxes=("$root/开发信箱" "$root/c2c-sandbox/开发信箱" "$root/perp-sandbox/开发信箱" "$root/dual-sandbox/开发信箱")
for box in "${mailboxes[@]}"; do
  [[ -d "$box" && ! -L "$box" ]] || continue
  folders+=("$box")
  # Login challenges have UUID names and expire after 600 seconds.
  recent+=("$box"/????????-????-????-????-????????????.eml(N.ms-600om))
done
if (( ${#recent} )); then
  print '已在 Finder 中选中最近十分钟的邮件。请核对登录页提示的文件名前八位，按空格预览。'
  /usr/bin/open -R "${recent[@]}"
elif (( ${#folders} )); then
  print '最近十分钟没有新验证邮件。请在登录页发送验证码后再打开。'
  /usr/bin/open "${folders[@]}"
else
  print '当前没有开发信箱。请先在内网调试服务的登录页发送验证码。'
  exit 1
fi
