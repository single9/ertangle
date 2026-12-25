#!/bin/sh
set -e

if ! REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null)"; then
    echo "❌ Error: not inside a git repository."
    exit 1
fi
cd "$REPO_ROOT"

# worktree 內的 .git 是檔案，hooks 目錄需向 git 查詢 (所有 worktree 共用)。
HOOKS_DIR="$(git rev-parse --git-path hooks)"
mkdir -p "$HOOKS_DIR"
HOOK="$HOOKS_DIR/commit-msg"

if [ -e "$HOOK" ] && ! grep -q 'ertangle-commit-checks' "$HOOK"; then
    echo "❌ Error: $HOOK already exists and was not installed by this script."
    exit 1
fi

cp scripts/pre-commit.sh "$HOOK"
chmod +x "$HOOK"

# 移除舊版安裝的 pre-commit hook，否則仍會在每次 commit 執行完整檢查。
if grep -q 'Running pre-commit checks' "$HOOKS_DIR/pre-commit" 2>/dev/null; then
    rm "$HOOKS_DIR/pre-commit"
fi

echo "✅ Successfully installed commit-msg hook into $HOOK."
echo "   'git commit' now verifies formatting, clippy, i18n catalogs and dependency advisories"
echo "   (worker worktree branches: staged format only; 'wip' commits: skipped)."
