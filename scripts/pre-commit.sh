#!/bin/sh
# ertangle-commit-checks (setup-hooks.sh 以此標記辨識自己安裝的 hook)
#
# 安裝為 commit-msg hook：pre-commit hook 讀不到 commit 主旨，無法判斷 wip。
# 用法：pre-commit.sh [commit-message-file]
#
# - worker worktree (分支 ertangle/ses_* 或位於 .ertangle/wt/)：只檢查已 staged 的
#   Rust 檔案格式；主旨以 wip 開頭則全部略過。
# - 其他分支，或 ERTANGLE_FULL_HOOK=1：完整檢查。
set -e

MSG_FILE="${1:-}"

# `git merge` 自動產生的 merge commit 也會觸發 commit-msg；pre-commit 原本不檢查它。
case "$MSG_FILE" in
    *MERGE_MSG) exit 0 ;;
esac

is_worker_worktree() {
    case "$(git symbolic-ref --quiet --short HEAD || true)" in
        ertangle/ses_*) return 0 ;;
    esac
    [ -f .git ] || return 1
    case "$(pwd -P)" in
        */.ertangle/wt/*) return 0 ;;
    esac
    return 1
}

is_wip_commit() {
    [ -n "$MSG_FILE" ] || return 1
    subject="$(sed -e '/^#/d' -e '/^[[:space:]]*$/d' "$MSG_FILE" | head -n 1)"
    case "$subject" in
        [Ww][Ii][Pp] | [Ww][Ii][Pp][!A-Za-z]*) return 0 ;;
    esac
    return 1
}

# 逐檔以 stdin 檢查 index 內容：不受未 staged 的修改影響，也不會連帶檢查子模組。
check_staged_fmt() {
    git -c core.quotePath=false diff --cached --name-only --diff-filter=ACMR -- '*.rs' | {
        status=0
        while IFS= read -r file; do
            # stdin 模式的 `--check` 有差異時仍回傳 0，因此要同時檢查輸出。
            if ! diff="$(git show ":$file" | rustfmt --edition 2021 --check)" || [ -n "$diff" ]; then
                echo "❌ Not formatted: $file"
                status=1
            fi
        done
        exit "$status"
    }
}

if [ "${ERTANGLE_FULL_HOOK:-}" != "1" ] && is_worker_worktree; then
    if is_wip_commit; then
        echo "==> WIP commit on worker branch: skipping checks."
        exit 0
    fi
    echo "==> Worker branch: checking format of staged Rust files only..."
    if ! check_staged_fmt; then
        echo "    Please run 'cargo fmt' and stage the result before committing."
        exit 1
    fi
    echo "✅ Light checks passed. Run 'make pre-commit' before reporting done."
    exit 0
fi

echo "==> Running pre-commit checks..."

# 1. Formatting check
echo "--> Checking code formatting (cargo fmt --check)..."
if ! cargo fmt --check; then
    echo "❌ Error: Code formatting check failed."
    echo "    Please run 'cargo fmt' to format code before committing."
    exit 1
fi

# 2. Clippy check
echo "--> Checking clippy warnings (cargo clippy --all-targets -- -D warnings)..."
if ! cargo clippy --all-targets -- -D warnings; then
    echo "❌ Error: Clippy check failed with warnings/errors."
    echo "    Please fix the clippy issues above before committing."
    exit 1
fi

# 3. i18n catalog check
echo "--> Checking i18n catalogs (make i18n-check)..."
if ! make i18n-check; then
    echo "❌ Error: i18n check failed."
    echo "    Please run 'make i18n-extract' and fill in any missing translations in locales/en.po."
    exit 1
fi

# 4. Dependency advisory check (same command as the CI security job)
echo "--> Checking dependency advisories (cargo deny)..."
if ! sh scripts/deny-check.sh; then
    echo "❌ Error: cargo-deny check failed."
    echo "    Replace or update the flagged crate; see deny.toml for the policy."
    exit 1
fi

echo "✅ All pre-commit checks passed!"
