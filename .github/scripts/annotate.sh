#!/usr/bin/env bash
# 命令を動かし、失敗したら出力の終わりを注釈（::error）にする。
# 注釈は実行のまとめに出て、API（check-runs の annotations）でもログインなしで読めるので、
# ログを開かなくても失敗の訳が分かる。使い方: bash .github/scripts/annotate.sh <命令> [引数…]
set -uo pipefail

# 注釈に載せる長さ。GitHub は長い注釈の後ろを切るので、終わりの方を短く載せる
KEEP=3000

log=$(mktemp)
"$@" 2>&1 | tee "$log"
status=${PIPESTATUS[0]}
if [ "$status" -ne 0 ]; then
  # 警告の行（リンカーの ld: warning など）と cargo の進み具合の行は数が多く、訳を押し出すので除く
  KEEP=$KEEP perl -0777 -ne '
    s/\e\[[0-9;]*[A-Za-z]//g;
    s/^.*\bwarning\b.*\n//mg;
    s/^\s*(Compiling|Checking|Downloaded|Downloading|Fresh|Updating|Locking|Adding|Blocking)\b.*\n//mg;
    $_ = substr($_, -$ENV{KEEP}) if length > $ENV{KEEP};
    s/%/%25/g; s/\r/%0D/g; s/\n/%0A/g;
    print "::error title=出力の終わり::$_\n"' "$log"
fi
rm -f "$log"
exit "$status"
