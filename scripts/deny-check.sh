#!/bin/sh
# 相依性安全檢查：與 CI 的 security 工作執行相同的 cargo-deny 指令 (設定見 deny.toml)。
# 未安裝 cargo-deny 時只提示並略過，不擋 commit；CI 仍會檢查。
set -e

if ! cargo deny --version >/dev/null 2>&1; then
    echo "⚠️  cargo-deny not installed: skipping the dependency advisory check (CI still runs it)."
    echo "    Install it with 'cargo install cargo-deny'."
    exit 0
fi

cargo deny check advisories sources
