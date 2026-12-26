#!/usr/bin/env bash
# scripts/verify.sh を、偽の git・cargo・docker の下で端から端まで回す。
# macOS の既定の bash 3.2 でも動くことを確かめるため、このテストを起こした bash で verify.sh を回す。
#   docker run --rm -v "$PWD":/w -w /w bash:3.2.57 bash scripts/verify.test.sh
set -uo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
tmp=$(mktemp -d) || exit 1
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin" "$tmp/repo/apps/backend"

cat >"$tmp/bin/git" <<EOF
#!/bin/sh
case \$1 in
  rev-parse) echo "$tmp/repo" ;;
  merge-base) echo abc ;;
  diff) if [ "\$3" = HEAD ] && [ -n "\${STUB_DIFF:-}" ]; then echo "\$STUB_DIFF"; fi ;;
esac
EOF
cat >"$tmp/bin/cargo" <<'EOF'
#!/bin/sh
exit 0
EOF
cat >"$tmp/bin/docker" <<'EOF'
#!/bin/sh
case $1 in
  port) echo 127.0.0.1:5555 ;;
  rm) exit "${STUB_RM:-0}" ;;
  run) exit "${STUB_RUN:-0}" ;;
esac
EOF
chmod +x "$tmp/bin/git" "$tmp/bin/cargo" "$tmp/bin/docker"

export PATH="$tmp/bin:$PATH" VERIFY_LOG_DIR="$tmp/logs"
unset TEST_DATABASE_URL TEST_REDIS_URL VERIFY_BASE VERIFY_TEST_THREADS STUB_DIFF STUB_RM STUB_RUN

failures=0
label=""
output=""

fail() {
  printf 'FAIL  %s: %s\n%s\n' "$label" "$1" "$output" >&2
  failures=$((failures + 1))
}

# run_case <名前> <期待する終了コード> <verify.sh の引数...>
run_case() {
  local want=$2 status
  label=$1
  shift 2
  output=$("$BASH" "$script_dir/verify.sh" "$@" 2>&1)
  status=$?
  echo "case  $label"
  [ "$status" -eq "$want" ] || fail "終了コードが $status（期待は $want）"
  case $output in
    *"unbound variable"* | *"command not found"*) fail "bash のエラーが出た" ;;
  esac
}

expect_text() {
  case $output in
    *"$1"*) ;;
    *) fail "出力に「$1」が無い" ;;
  esac
}

# expect_ok <段の名前...>
expect_ok() {
  local name
  for name in "$@"; do
    grep -q "^ok  *$name " <<<"$output" || fail "$name の ok が無い"
  done
}

backend_steps="backend-fmt hakari clippy backend-test doc-test"

run_case 'backend' 0 backend
expect_ok $backend_steps

STUB_DIFF=apps/backend/x run_case 'changed（backend の差分）' 0 changed
expect_ok $backend_steps

run_case 'changed（差分なし）' 0 changed
expect_text '回す区分が無い'

run_case '引数なし（差分なし）' 0
expect_text '回す区分が無い'

run_case 'cli' 0 cli
expect_ok cli-test

STUB_RM=1 run_case 'backend（コンテナを消せない）' 1 backend
expect_ok doc-test
expect_text 'FAIL  test-services'
expect_text 'コンテナを消せなかった: task-verify-pg-'

STUB_RUN=1 run_case 'backend（コンテナを起こせない）' 0 backend
expect_ok $backend_steps
expect_text '統合テスト用の共有コンテナを起こせなかった'

if [ "$failures" -gt 0 ]; then
  echo "verify.sh self-test: $failures 件の失敗（bash $BASH_VERSION）" >&2
  exit 1
fi
echo "verify.sh self-test passed（bash $BASH_VERSION）"
