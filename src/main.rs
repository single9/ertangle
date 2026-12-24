//! `ertangle` — single binary, multiple modes.
//!
//! * `ertangle` / `ertangle tui`: ensure the daemon is running, then attach the TUI.
//! * `ertangle daemon [--listen host:port] [--token secret]`: run the daemon in the foreground (supports M5 remote connections).
//! * `ertangle mcp`: stdio MCP server (for agent child processes to call collaboration primitives).
//! * M2 collaboration: `whoami`, `peers`/`sessions`, `spawn`, `prompt`, `send`, `inbox`, `wait`, `ask`, `tasks`, `task`, `task-update`, `status`, `artifact`
//! * M3 workspace & review: `worktrees`, `diff`, `review`, `merge`, `pr`, `gc`
//! * M4 polish: `sleep`, `wake`, `cost`, `replay`, `export`, `playbook`
//! * Shell completions: `completions <bash|zsh|fish>` (hidden `__complete sessions` for completion scripts to query sessions)

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

mod cmd;
use cmd::{
    autostart::cmd_autostart, bus::*, check::*, clean::*, completions::*, cost::*, daemon::*,
    dev::*, export::*, hosts::*, outline::*, session::*, skill::*, stats::*, task::*, update::*,
    web::*, worktree::*,
};

#[derive(Parser)]
#[command(
    name = "ertangle",
    version = ertangle_core::VERSION_WITH_HASH,
    about = "ertangle — 終端機原生的多 agent 開發環境"
)]
struct Cli {
    /// 連線遠端 daemon 位址 (例如 127.0.0.1:7420；亦可透過環境變數 ERTANGLE_REMOTE 設定)
    #[arg(long, global = true)]
    remote: Option<String>,
    /// 遠端認證 token (亦可透過環境變數 ERTANGLE_TOKEN 設定)
    #[arg(long, global = true)]
    token: Option<String>,
    /// Project directory (TUI default and session spawn cwd)
    #[arg(long)]
    project: Option<std::path::PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
#[expect(
    clippy::large_enum_variant,
    reason = "clap Subcommand enum 僅在啟動時解析一次"
)]
enum Cmd {
    /// 啟動 TUI (預設行為)
    Tui {
        /// Project directory (TUI default and session spawn cwd)
        #[arg(long)]
        project: Option<std::path::PathBuf>,
    },
    /// 以前景方式執行 daemon
    Daemon {
        /// 同時綁定 TCP 位址供遠端連線 (例如 127.0.0.1:7420，建議搭配 SSH 轉發；需 token)
        #[arg(long)]
        listen: Option<String>,
        /// 啟動 Web 版 HTTP/WebSocket 介面 (例如 tailscale、127.0.0.1:7421 或 8080)
        #[arg(long)]
        web: Option<String>,
        /// Web 版自訂連接埠 (預設 7421)
        #[arg(long)]
        web_port: Option<u16>,
        /// 遠端連線認證用的 token (未指定則讀環境變數 ERTANGLE_TOKEN；為安全建議搭配 SSH 轉發)
        #[arg(long)]
        token: Option<String>,
        /// 從檔案讀取 token (權限需為 0600 或 0400；避免 token 出現在 process list)
        #[arg(long)]
        token_file: Option<std::path::PathBuf>,
        /// 允許在未走 SSH 轉發下綁定非 loopback 位址 (危險：傳輸為明文，僅供專用私有網路)
        #[arg(long)]
        insecure_listen_public: bool,
        /// daemon 執行期間阻止系統閒置休眠 (覆寫設定檔 [power] keep_awake)
        #[arg(long, overrides_with = "no_keep_awake")]
        keep_awake: bool,
        /// 不阻止系統休眠 (覆寫設定檔 [power] keep_awake)
        #[arg(long, overrides_with = "keep_awake")]
        no_keep_awake: bool,
    },
    /// 顯示遠端連線資訊 (Tailscale 位址、Token 路徑與連線指令)
    RemoteInfo {
        #[arg(long)]
        json: bool,
    },
    /// stdio MCP server 模式 (供 agent 子處理程序設定為 MCP 工具)
    Mcp {
        /// 此 MCP server 代表的 session id (預設讀 ERTANGLE_SESSION 環境變數)
        #[arg(long)]
        session: Option<String>,
        /// daemon socket 路徑 (預設讀取 ERTANGLE_SOCKET 環境變數或標準 runtime 路徑)
        #[arg(long)]
        socket: Option<PathBuf>,
        // Set by adapters that already deliver the collaboration instructions themselves.
        #[arg(long, hide = true)]
        no_instructions: bool,
    },
    /// 顯示目前環境變數指定的 session 資訊
    Whoami {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 列出所有 session
    #[command(alias = "peers")]
    Sessions {
        #[arg(long)]
        json: bool,
    },
    /// 建立新的 agent session
    Spawn {
        /// Agent 種類：opencode / claude / codex / antigravity / copilot；可加 `:model` (例如 claude:opus)
        #[arg(long, value_parser = KindParser)]
        kind: Option<String>,
        /// 啟動後立刻送出的 prompt
        #[arg(long)]
        prompt: Option<String>,
        /// 工作目錄 (預設為目前目錄)
        #[arg(long)]
        cwd: Option<String>,
        /// 易讀標籤 (例如 worker/backend；未指定時自動產生)
        #[arg(long)]
        label: Option<String>,
        /// 角色：coordinator / worker / reviewer / tester (省略時無 parent 依 [defaults] role，有 parent 則 worker)
        #[arg(long)]
        role: Option<String>,
        /// 在獨立的 git worktree 中執行 (M3)
        #[arg(long)]
        worktree: bool,
        /// 傳輸通道：auto (預設)/ structured / pty
        #[arg(long, default_value = "auto", value_parser = transport_values())]
        transport: String,
        /// 權限政策：ask / auto / bypass (省略則依 config.toml，預設 auto)
        #[arg(long, value_parser = permission_values(), ignore_case = true)]
        permission: Option<String>,
        /// 父 session id 或標籤 (未指定時若有 ERTANGLE_SESSION 則自動繼承)
        #[arg(long)]
        parent: Option<String>,
        /// 明確指定 model (優先於 kind 的 `:model` 與設定檔)
        #[arg(long)]
        model: Option<String>,
        /// 推理強度：low / medium / high / xhigh / max (省略則依 config.toml)
        #[arg(long, value_parser = EFFORT_VALUES)]
        effort: Option<String>,
        /// 此 session 的成本上限 (美元，例如 2.50)
        #[arg(long)]
        budget: Option<f64>,
        /// 訂閱的匯流排頻道 (可重複)
        #[arg(long = "channel")]
        channels: Vec<String>,
        /// 目標專案或跨主機位址 project@host (例如 api@gpu)
        #[arg(long)]
        project: Option<String>,
        /// 在拋棄式目錄執行，不使用任何專案 (可用 --project scratch@host)
        #[arg(
            long,
            conflicts_with = "worktree",
            help = ertangle_core::tr_noop!("在拋棄式目錄執行，不使用任何專案 (可用 --project scratch@host)")
        )]
        scratch: bool,
        /// 附加檔案或圖片到初始 prompt (可重複)
        #[arg(short = 'a', long = "attach")]
        attach: Vec<String>,
        /// 附加給底層 agent 的命令列參數
        #[arg(last = true)]
        extra: Vec<String>,
    },
    /// 送出 prompt 給指定 session
    Prompt {
        session: String,
        /// 附加檔案或圖片 (可重複)
        #[arg(short = 'a', long = "attach")]
        attach: Vec<String>,
        /// 若 session 忙碌，先排入待送佇列，等閒下來再自動送出
        #[arg(short = 'q', long = "queue", conflicts_with = "now")]
        queue: bool,
        /// 若 session 忙碌，中斷目前回合併立即送出等待中的提示詞
        #[arg(long = "now", conflicts_with = "queue")]
        now: bool,
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// 在指定 session 的工作目錄執行 shell 命令 (不經過 agent)
    #[command(alias = "sh")]
    Exec {
        session: String,
        /// 要執行的命令 (可含空格，例如 `ertangle exec ses_x -- ls -la`)
        #[arg(required = true, trailing_var_arg = true)]
        command: Vec<String>,
    },
    /// 查看或清空指定 session 的待送 prompt 佇列
    Queue {
        session: String,
        /// 清空待送佇列
        #[arg(long)]
        clear: bool,
    },
    /// 中斷正在執行的 turn
    Cancel { session: String },
    /// 強制結束 agent 子處理程序
    Kill { session: String },
    /// 檢視指定 session 或所有 session 的背景子處理程序與執行中工具
    Ps {
        /// 指定 session id 或標籤 (未指定則列出所有 session)
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 終止指定 session 的背景子處理程序 (不影響 agent 本體)
    BgKill {
        /// 目標 session id 或標籤
        session: String,
        /// 要終止的背景處理程序 PID (未指定且有 --all 則終止全部)
        #[arg(long)]
        pid: Option<u32>,
        /// 終止該 session 底下所有背景子處理程序
        #[arg(long)]
        all: bool,
        /// 強制終止 (SIGKILL)
        #[arg(long)]
        force: bool,
    },
    /// 接續已結束或已移除的歷史 session：用原本的對話繼續 (session id 不變)；搭配 --list 列出可接續的歷史 session
    Resume {
        /// 要接續的 session id、label 或原生對話 id；搭配 --list 可省略
        session: Option<String>,
        /// 列出所有可接續的已結束與歷史封存 session
        #[arg(long, short = 'l')]
        list: bool,
        /// Scope: here (this project only) / all (all projects, default)
        #[arg(long, default_value = "all")]
        scope: String,
        /// 接續後立刻送出的 prompt (可省略)
        text: Vec<String>,
    },
    /// 讓 session 休眠 (停止處理程序但保留對話紀錄，可隨時喚醒)
    Sleep { session: String },
    /// 喚醒已休眠的 session
    Wake { session: String },
    /// 執行期切換 session 的 model 與／或 effort (下一個回合起生效)
    Model {
        session: String,
        /// 新的 model；省略則不變
        model: Option<String>,
        /// 新的推理強度 (low|medium|high|xhigh|max)
        #[arg(long)]
        effort: Option<String>,
    },
    /// 把 session 的工作交接給另一個 agent (額度用完時)：沿用同一個工作目錄，附上交接簡報與 diff
    Handoff {
        session: String,
        /// 接手的 agent，可加 `:model`，例如 codex、claude:sonnet
        #[arg(long, value_parser = KindParser)]
        to: String,
        #[arg(long, value_parser = EFFORT_VALUES)]
        effort: Option<String>,
        /// 補充給接手者的說明
        #[arg(long)]
        note: Option<String>,
        /// 變更角色：coordinator / worker / reviewer
        #[arg(long)]
        role: Option<String>,
        /// 變更父 session：<session_id|none|keep>
        #[arg(long)]
        parent: Option<String>,
        /// 強制執行 (例如在仍有執行中子 session 時降級 coordinator)
        #[arg(long)]
        force: bool,
    },
    /// 從清單移除已結束的 session (有 worktree 分支時需已合併，或加 --force)
    Rm {
        session: String,
        #[arg(long)]
        force: bool,
    },
    /// 透過匯流排傳送訊息給其他 session
    Send {
        /// 收件者：session id、標籤 (例如 worker/b)、或 @id / @label
        #[arg(long, conflicts_with_all = ["channel", "broadcast"])]
        to: Option<String>,
        /// 頻道名稱 (例如 backend；會廣播給所有同角色或訂閱者)
        #[arg(long, conflicts_with_all = ["to", "broadcast"])]
        channel: Option<String>,
        /// 廣播給所有 session
        #[arg(long, conflicts_with_all = ["to", "channel"])]
        broadcast: bool,
        /// 寄件者 session id (預設讀 ERTANGLE_SESSION 環境變數)
        #[arg(long)]
        from: Option<String>,
        /// 訊息種類：chat (預設)/ handoff / question / answer / status / artifact
        #[arg(long, default_value = "chat")]
        kind: String,
        /// 回覆的訊息 id (形成對話串)
        #[arg(long)]
        reply_to: Option<String>,
        #[arg(required = true)]
        body: Vec<String>,
    },
    /// 查看目前 session 的收件匣
    Inbox {
        #[arg(long)]
        session: Option<String>,
        /// 包含已讀訊息 (預設只顯示新進未讀)
        #[arg(long)]
        all: bool,
        /// 只顯示特定頻道的訊息
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 阻塞等待下一則發給自己的訊息
    Wait {
        #[arg(long)]
        session: Option<String>,
        /// 只等待來自特定寄件者的訊息
        #[arg(long)]
        from: Option<String>,
        /// 只等待特定頻道的訊息
        #[arg(long)]
        channel: Option<String>,
        /// 逾時毫秒數 (預設 60000 = 60 秒)
        #[arg(long, default_value = "60000")]
        timeout_ms: u64,
        #[arg(long)]
        json: bool,
    },
    /// 訂閱匯流排頻道
    Subscribe {
        #[arg(long)]
        session: Option<String>,
        #[arg(required = true)]
        channels: Vec<String>,
    },
    /// 取消訂閱匯流排頻道
    Unsubscribe {
        #[arg(long)]
        session: Option<String>,
        #[arg(required = true)]
        channels: Vec<String>,
    },
    /// 同步問答：送出 question 訊息並阻塞等待對方回覆 answer
    Ask {
        /// 對象 session id 或標籤
        peer: String,
        #[arg(long)]
        session: Option<String>,
        /// 逾時毫秒數 (預設 120000 = 2 分鐘)
        #[arg(long, default_value = "120000")]
        timeout_ms: u64,
        #[arg(long)]
        json: bool,
        #[arg(required = true)]
        question: Vec<String>,
    },
    /// 列出所有協作任務
    Tasks {
        #[arg(long)]
        json: bool,
    },
    /// 建立新任務 (M2 看板)
    Task {
        title: String,
        #[arg(long)]
        detail: Option<String>,
        #[arg(long)]
        assignee: Option<String>,
        #[arg(long)]
        depends_on: Vec<String>,
    },
    /// 更新任務狀態或指派對象
    TaskUpdate {
        id: String,
        /// 新狀態：todo / doing / done / blocked
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        assignee: Option<String>,
        #[arg(long)]
        detail: Option<String>,
    },
    /// 廣播自己的最新狀態摘要
    Status {
        #[arg(long)]
        session: Option<String>,
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// 分享重要產出物 (檔案、PR 連結、測試報告等)
    Artifact {
        path: String,
        /// 種類：code / pr / doc / test / run (預設 code)
        #[arg(long, default_value = "code")]
        kind: String,
        /// 說明備註
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        session: Option<String>,
    },
    /// 列出所有由 ertangle 管理的 git worktree (M3)
    Worktrees {
        #[arg(long)]
        json: bool,
    },
    /// 檢視指定 session 的 worktree git diff (M3)
    Diff {
        session: String,
        /// 只顯示變更檔案清單與行數統計 (+N -M)
        #[arg(long)]
        stat: bool,
        /// 最多顯示幾行 diff (0 代表不限制)
        #[arg(long)]
        max_lines: Option<usize>,
        /// 只檢視指定的檔案或目錄路徑
        #[arg(trailing_var_arg = true)]
        paths: Vec<String>,
    },
    /// 對指定 session 的程式碼留下審查註解並送回該 agent (M3)
    Review {
        session: String,
        /// 檔案與行號位置 (例如 `src/lib.rs:42`)
        #[arg(long)]
        location: String,
        #[arg(required = true)]
        comment: Vec<String>,
    },
    /// 將指定 session 的 worktree 合併回主分支 (M3)
    Merge {
        session: String,
        /// 僅乾跑：不改動 repo，回報會 commit 的檔案與是否可快轉
        #[arg(long)]
        dry_run: bool,
        /// 若發生衝突，自動保留標記於 worktree 並委派 agent 解衝突
        #[arg(long)]
        resolve: bool,
        /// 合併策略：merge | squash | rebase
        #[arg(long, value_parser = ["merge", "squash", "rebase"])]
        strategy: Option<String>,
    },
    /// 為指定 session 的 worktree 建立 GitHub PR (M3)
    Pr {
        session: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        body: String,
    },
    /// Archive ended sessions that are merged or have no worktree
    Prune {
        /// Only sessions of this project root (default: all projects)
        #[arg(long)]
        project: Option<String>,
    },
    /// 清理目前專案共用的 cargo target 目錄 (.ertangle/target)
    Clean {
        /// 專案目錄 (預設為目前目錄)
        #[arg(long)]
        project: Option<std::path::PathBuf>,
        /// 不詢問確認直接刪除
        #[arg(long)]
        yes: bool,
    },
    /// 清理已結束或指定的 worktree (M3)
    Gc {
        /// 只清理特定 session 的 worktree；未指定則清理所有已結束者
        #[arg(long)]
        session: Option<String>,
        /// 強制刪除 (即使有未 commit 變更或未合併分支)
        #[arg(long)]
        force: bool,
    },
    /// 顯示各 agent 帳號的額度 (5 小時／7 天視窗與重置時間)
    Quota {
        #[arg(long)]
        json: bool,
    },
    /// 查看各 session 與整體 token / USD 成本統計
    Cost {
        #[arg(long)]
        json: bool,
        /// 依專案分組顯示成本統計
        #[arg(long)]
        by_project: bool,
    },
    /// 從事件紀錄檔統計 token、快取命中率與 USD 使用量摘要
    Stats {
        /// 只統計最近這段時間內的活動 (例如 24h、7d、30d)
        #[arg(long)]
        since: Option<String>,
        /// 分組方式：agent、role、model 或 session
        #[arg(long, value_enum, default_value_t = StatsGroupBy::Agent)]
        by: StatsGroupBy,
        /// 最多顯示幾筆資料 (依 --by session 時預設為 20)
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        json: bool,
        /// 指定 events.jsonl 路徑 (預設為 ertangle 自己的 log)
        #[arg(long)]
        log: Option<PathBuf>,
    },
    /// 設定或調高指定 session 的用量上限 (美元，或以 --tokens 指定 token 數)
    Budget {
        session: String,
        /// 新的成本上限 (美元，例如 10)
        #[arg(required_unless_present = "tokens", conflicts_with = "tokens")]
        amount: Option<f64>,
        /// 新的 token 上限 (例如 30M；0 表示不限制)，用於不回報成本的 agent
        #[arg(long)]
        tokens: Option<String>,
    },
    /// 重播 event log 並印出歷史事件
    Replay {
        /// 只重播序號大於此值的事件
        #[arg(long, default_value = "0")]
        since: u64,
        /// 指定 events.jsonl 路徑 (預設為 ertangle 自己的 log)
        #[arg(long)]
        file: Option<PathBuf>,
        /// 包含已輪替的舊紀錄檔 (events.jsonl.1 等；預設只讀目前活躍檔)
        #[arg(long)]
        all: bool,
        /// 只列出跨主機稽核事件 (訊息收發、傳輸、被拒絕的請求)
        #[arg(long)]
        xhost: bool,
        /// 只列出指定主機的跨主機稽核事件 (隱含 --xhost)
        #[arg(long)]
        host: Option<String>,
        /// 只列出指定專案的跨主機稽核事件 (隱含 --xhost)
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 依照內建或自訂的團隊範本一次啟動多 Agent 協作團隊
    Playbook {
        /// 範本名稱：coord-review / tdd-pair / dual-review，或 config.toml 自訂的名稱
        name: String,
        /// 寫入各成員 prompt 中 `{{goal}}` 的目標需求
        goal: Vec<String>,
    },
    /// 把 session (與其子 Session 樹)匯出為 Markdown 協作報告
    Export {
        /// Session id 或標籤
        session: String,
        /// 包含整個子 Session 階層
        #[arg(long)]
        tree: bool,
        /// 在報告末尾附上該 session worktree 的 git diff
        #[arg(long)]
        diff: bool,
        /// 輸出檔案路徑 (省略則印到 stdout)
        #[arg(short = 'o', long)]
        output: Option<PathBuf>,
    },
    /// 安裝／移除／顯示內嵌的 ertangle-ade skill
    Skill {
        #[command(subcommand)]
        cmd: SkillCmd,
    },
    /// Web／手機裝置的一次性配對與撤銷 (T176)
    Web {
        #[command(subcommand)]
        action: WebAction,
    },
    /// 配對與管理其他主機 (預設列出已配對的主機)
    Hosts {
        #[command(subcommand)]
        action: Option<HostsAction>,
        /// 以 JSON 輸出已配對的主機
        #[arg(long)]
        json: bool,
    },
    /// 執行跨語言低雜訊建置、型別與測試檢查 (Rust / Node / Vite / .NET Core / Python / Godot)
    Check {
        /// 目標專案目錄 (預設為目前目錄)
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// 指定技術堆疊：auto | rust | node | dotnet | python | godot (預設 auto)
        #[arg(long)]
        stack: Option<String>,
        /// 快速檢查模式 (僅執行編譯／型別檢查，略過單元測試)
        #[arg(long)]
        quick: bool,
        /// 錯誤輸出行數上限 (預設 60)
        #[arg(long, default_value = "60")]
        max_lines: usize,
        #[arg(long)]
        json: bool,
    },
    /// 列出原始碼檔案或目錄的符號骨架與起訖行號 (Rust / TS / JS / Vue / C# / Python / Godot)
    Outline {
        /// 要分析的檔案或目錄路徑 (預設為目前目錄)
        paths: Vec<PathBuf>,
        /// 目錄遞迴深度上限 (預設 3)
        #[arg(long)]
        max_depth: Option<usize>,
        #[arg(long)]
        json: bool,
    },
    /// 管理非阻塞背景開發伺服器並自動分配獨立連接埠 (Vite / Node / ASP.NET Core / Rust)
    Dev {
        #[command(subcommand)]
        cmd: DevCmd,
    },
    /// 關閉常駐的 daemon 與所有受管 agent 子處理程序
    Shutdown,
    /// 重啟常駐的 daemon (換上新執行檔)，執行中的 session 自動接續
    Restart {
        /// 會中斷 session 時不詢問，直接重啟
        #[arg(short, long)]
        yes: bool,
    },
    /// 依安裝方式把 ertangle 更新到最新版本 (不會重啟 daemon)
    Update,
    /// 開機時自動啟動本機的 daemon (不會啟動或停止目前的 daemon)
    Autostart {
        #[command(subcommand)]
        cmd: AutostartCmd,
    },
    /// 產生 shell 自動完成腳本並印到 stdout (bash / zsh / fish)
    Completions { shell: clap_complete::Shell },
    /// 印出所有說明文字 (供翻譯抽取用，不會啟動 daemon)
    #[command(name = "__help-strings", hide = true)]
    HelpStrings,
    /// 自動完成腳本用的查詢 (不會啟動 daemon)
    #[command(name = "__complete", hide = true)]
    Complete {
        #[arg(value_parser = ["sessions"])]
        what: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum AutostartCmd {
    /// 啟用自動執行 (再次執行會更新設定檔)
    On,
    /// 停用自動執行 (執行中的 daemon 不受影響)
    Off,
    /// 顯示是否啟用、啟動時機與設定檔路徑
    Status,
}

#[derive(Subcommand)]
pub(crate) enum WebAction {
    /// 產生一次性配對連結並顯示 QR Code (5 分鐘內有效)
    Qr,
    /// 列出已配對的 Web 裝置
    Devices,
    /// 撤銷 Web 裝置並立即中斷它的連線
    Revoke {
        /// 裝置名稱或 id
        target: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum HostsAction {
    /// 列出已配對的主機
    List,
    /// 顯示本機公鑰與已連線的 Web 裝置
    Status,
    /// 與另一台主機配對 (在對端畫面讀取 6 位數配對碼)
    Pair {
        /// 主機名稱
        host: String,
        /// 對端位址 host:port (重新配對已知主機時可省略)
        addr: Option<String>,
    },
    /// 停用已配對主機：中斷連線並拒絕它，保留紀錄
    Disable {
        /// 主機名稱
        host: String,
    },
    /// 重新啟用已停用的主機
    Enable {
        /// 主機名稱
        host: String,
    },
    /// 刪除已配對主機與其金鑰 (之後需重新配對)
    Forget {
        /// 主機名稱
        host: String,
    },
    /// 變更已配對主機在本機的名稱 (配對維持有效)
    Rename {
        /// 目前的名稱
        host: String,
        /// 新名稱
        new_name: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum SkillCmd {
    /// 把 ertangle-ade skill 安裝到 agent 的 skills 目錄
    Install {
        /// 目標 agent (可重複或逗號分隔)：claude、agents、codex、opencode，或 all
        #[arg(
            long = "target",
            visible_alias = "targets",
            short = 't',
            value_delimiter = ',',
            value_parser = ["claude", "agents", "codex", "opencode", "all"],
            help = ertangle_core::tr_noop!("目標 agent (可重複或逗號分隔)：claude、agents、codex、opencode，或 all")
        )]
        targets: Vec<String>,
        /// 安裝到所有偵測到的目標 (若未偵測到則安裝到全部)
        #[arg(
            long,
            conflicts_with = "targets",
            help = ertangle_core::tr_noop!("安裝到所有偵測到的目標 (若未偵測到則安裝到全部)")
        )]
        all: bool,
        /// 安裝到家目錄 (所有專案共用)
        #[arg(
            long,
            conflicts_with = "project",
            help = ertangle_core::tr_noop!("安裝到家目錄 (所有專案共用)")
        )]
        global: bool,
        /// 安裝到目前專案 (預設)
        #[arg(long, help = ertangle_core::tr_noop!("安裝到目前專案 (預設)"))]
        project: bool,
    },
    /// 移除已安裝的 ertangle-ade skill
    Uninstall {
        /// 目標 agent (可重複或逗號分隔)：claude、agents、codex、opencode，或 all
        #[arg(
            long = "target",
            visible_alias = "targets",
            short = 't',
            value_delimiter = ',',
            value_parser = ["claude", "agents", "codex", "opencode", "all"],
            help = ertangle_core::tr_noop!("目標 agent (可重複或逗號分隔)：claude、agents、codex、opencode，或 all")
        )]
        targets: Vec<String>,
        /// 從所有偵測到的目標移除 (若未偵測到則從全部移除)
        #[arg(
            long,
            conflicts_with = "targets",
            help = ertangle_core::tr_noop!("從所有偵測到的目標移除 (若未偵測到則從全部移除)")
        )]
        all: bool,
        /// 從家目錄移除
        #[arg(
            long,
            conflicts_with = "project",
            help = ertangle_core::tr_noop!("從家目錄移除")
        )]
        global: bool,
        /// 從目前專案移除 (預設)
        #[arg(long, help = ertangle_core::tr_noop!("從目前專案移除 (預設)"))]
        project: bool,
    },
    /// 印出內嵌的 SKILL.md
    Show,
}

/// Determine UI language from global `[tui] language` config and environment variables.
/// The daemon also uses this, so messages sent back to users match the daemon's startup language.
fn init_language() {
    let path = ertangle_daemon::config_dir().join("config.toml");
    let cfg = ertangle_daemon::config::Config::load_file(&path);
    let lang = ertangle_core::i18n::resolve(cfg.tui.language.as_deref());
    if let Err(e) = ertangle_core::i18n::set_language(lang) {
        tracing::warn!("載入翻譯失敗，改用繁體中文：{e}");
    }
}

/// Convert `--keep-awake` / `--no-keep-awake` into an override; leaves to config file when neither is given.
fn keep_awake_flag(on: bool, off: bool) -> Option<bool> {
    match (on, off) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    }
}

fn main() -> Result<()> {
    init_tracing();
    init_language();
    let cli = {
        use clap::{CommandFactory, FromArgMatches};
        let cmd = if ertangle_core::i18n::current() == ertangle_core::i18n::Language::ZhTw {
            Cli::command()
        } else {
            cmd::helptext::localize(Cli::command())
        };
        Cli::from_arg_matches(&cmd.get_matches()).unwrap_or_else(|e| e.exit())
    };
    if let Some(r) = &cli.remote {
        std::env::set_var("ERTANGLE_REMOTE", r);
    }
    // daemon subcommand handles --token itself (including deprecation warning) to avoid confusion with global --token.
    if let Some(t) = &cli.token {
        if !matches!(cli.cmd, Some(Cmd::Daemon { .. })) {
            std::env::set_var("ERTANGLE_TOKEN", t);
        }
    }

    match cli.cmd.unwrap_or(Cmd::Tui { project: None }) {
        Cmd::Tui { project } => {
            log_to_file();
            ertangle_tui::run(project.or(cli.project))
        }
        Cmd::Daemon {
            listen,
            web,
            web_port,
            token,
            token_file,
            insecure_listen_public,
            keep_awake,
            no_keep_awake,
        } => cmd_daemon(
            listen,
            web,
            web_port,
            token,
            token_file,
            insecure_listen_public,
            keep_awake_flag(keep_awake, no_keep_awake),
        ),
        Cmd::RemoteInfo { json } => cmd_remote_info(json),
        Cmd::Mcp {
            session,
            socket,
            no_instructions,
        } => ertangle_daemon::mcp::run_with_socket(session, socket, !no_instructions),
        Cmd::Whoami { session, json } => cmd_whoami(session, json),
        Cmd::Sessions { json } => cmd_sessions(json),
        Cmd::Spawn {
            kind,
            prompt,
            cwd,
            label,
            role,
            worktree,
            transport,
            permission,
            parent,
            model,
            effort,
            budget,
            channels,
            project,
            scratch,
            attach,
            extra,
        } => cmd_spawn(
            kind, prompt, cwd, label, role, worktree, transport, permission, parent, model, effort,
            budget, channels, project, scratch, attach, extra,
        ),
        Cmd::Prompt {
            session,
            attach,
            queue,
            now,
            text,
        } => cmd_prompt(session, text, attach, queue, now),
        Cmd::Exec { session, command } => cmd_exec(session, command),
        Cmd::Queue { session, clear } => cmd_queue(session, clear),
        Cmd::Cancel { session } => cmd_cancel(session),
        Cmd::Kill { session } => cmd_kill(session),
        Cmd::Ps { session, json } => cmd_ps(session, json),
        Cmd::BgKill {
            session,
            pid,
            all,
            force,
        } => cmd_bg_kill(session, pid, all, force),
        Cmd::Resume {
            session,
            list,
            scope,
            text,
        } => cmd_resume(session, list, scope, text),
        Cmd::Sleep { session } => cmd_sleep(session),
        Cmd::Wake { session } => cmd_wake(session),
        Cmd::Model {
            session,
            model,
            effort,
        } => cmd_model(session, model, effort),
        Cmd::Rm { session, force } => cmd_rm(session, force),
        Cmd::Handoff {
            session,
            to,
            effort,
            note,
            role,
            parent,
            force,
        } => cmd_handoff(session, to, effort, note, role, parent, force),
        Cmd::Send {
            to,
            channel,
            broadcast,
            from,
            kind,
            reply_to,
            body,
        } => cmd_send(to, channel, broadcast, from, kind, reply_to, body),
        Cmd::Inbox {
            session,
            all,
            channel,
            json,
        } => cmd_inbox(session, !all, channel, json),
        Cmd::Wait {
            session,
            from,
            channel,
            timeout_ms,
            json,
        } => cmd_wait(session, from, channel, timeout_ms, json),
        Cmd::Subscribe { session, channels } => cmd_subscribe(session, channels, Vec::new()),
        Cmd::Unsubscribe { session, channels } => cmd_subscribe(session, Vec::new(), channels),
        Cmd::Ask {
            peer,
            session,
            timeout_ms,
            json,
            question,
        } => cmd_ask(peer, session, timeout_ms, json, question),
        Cmd::Tasks { json } => cmd_tasks(json),
        Cmd::Task {
            title,
            detail,
            assignee,
            depends_on,
        } => cmd_task_create(title, detail, assignee, depends_on),
        Cmd::TaskUpdate {
            id,
            status,
            assignee,
            detail,
        } => cmd_task_update(id, status, assignee, detail),
        Cmd::Status { session, text } => cmd_status(session, text),
        Cmd::Artifact {
            path,
            kind,
            note,
            session,
        } => cmd_artifact(path, kind, note, session),
        Cmd::Worktrees { json } => cmd_worktrees(json),
        Cmd::Diff {
            session,
            stat,
            max_lines,
            paths,
        } => cmd_diff(session, stat, max_lines, paths),
        Cmd::Review {
            session,
            location,
            comment,
        } => cmd_review(session, location, comment),
        Cmd::Merge {
            session,
            dry_run,
            resolve,
            strategy,
        } => {
            let strategy = strategy
                .map(|s| s.parse::<ertangle_protocol::MergeStrategy>())
                .transpose()
                .map_err(anyhow::Error::msg)?;
            cmd_merge(session, dry_run, resolve, strategy)
        }
        Cmd::Pr {
            session,
            title,
            body,
        } => cmd_pr(session, title, body),
        Cmd::Gc { session, force } => cmd_gc(session, force),
        Cmd::Prune { project } => cmd_prune(project),
        Cmd::Clean { project, yes } => cmd_clean(project, yes),
        Cmd::Cost { json, by_project } => cmd_cost(json, by_project),
        Cmd::Stats {
            since,
            by,
            limit,
            json,
            log,
        } => cmd_stats(since, by, limit, json, log),
        Cmd::Budget {
            session,
            amount,
            tokens,
        } => cmd_budget(session, amount, tokens),
        Cmd::Quota { json } => cmd_quota(json),
        Cmd::Replay {
            since,
            file,
            all,
            xhost,
            host,
            project,
            json,
        } => cmd_replay(
            since,
            file,
            all,
            json,
            XhostFilter::new(xhost, host, project),
        ),
        Cmd::Playbook { name, goal } => cmd_playbook(name, goal),
        Cmd::Export {
            session,
            tree,
            diff,
            output,
        } => cmd_export(session, tree, diff, output),
        Cmd::Skill { cmd } => cmd_skill(cmd),
        Cmd::Web { action } => cmd_web(action),
        Cmd::Hosts { action, json } => cmd_hosts(action, json),
        Cmd::Check {
            cwd,
            stack,
            quick,
            max_lines,
            json,
        } => cmd_check(cwd, stack, quick, max_lines, json),
        Cmd::Outline {
            paths,
            max_depth,
            json,
        } => cmd_outline(paths, max_depth, json),
        Cmd::Dev { cmd } => cmd_dev(cmd),
        Cmd::Shutdown => cmd_shutdown(),
        Cmd::Restart { yes } => cmd_restart(yes),
        Cmd::Update => cmd_update(),
        Cmd::Autostart { cmd } => cmd_autostart(cmd),
        Cmd::Completions { shell } => cmd_completions(shell),
        Cmd::Complete { .. } => cmd_complete_sessions(),
        Cmd::HelpStrings => {
            use clap::CommandFactory;
            cmd::helptext::dump(&Cli::command());
            Ok(())
        }
    }
}

/// Where a TUI process logs, set by [`log_to_file`]. `None` inside when the file cannot be opened.
static TUI_LOG: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();

/// Sends log lines to `tui.log` in the state directory from now on: on stderr they would be
/// drawn over the TUI.
fn log_to_file() {
    let dir = ertangle_daemon::state_dir();
    let file = std::fs::create_dir_all(&dir).and_then(|()| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("tui.log"))
    });
    TUI_LOG.get_or_init(|| file.ok());
}

fn log_writer() -> Box<dyn std::io::Write> {
    match TUI_LOG.get() {
        None => Box::new(std::io::stderr()),
        Some(Some(file)) => Box::new(file),
        Some(None) => Box::new(std::io::sink()),
    }
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_env("ERTANGLE_LOG").unwrap_or_else(|_| EnvFilter::new("warn"));
    // Initialize global tracing subscriber; ignore if already initialized by another module.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(log_writer)
        .try_init();
}

#[cfg(test)]
mod keep_awake_cli_tests {
    use super::*;

    fn parse(args: &[&str]) -> Option<bool> {
        let cli = Cli::try_parse_from(args);
        match cli.ok().and_then(|c| c.cmd) {
            Some(Cmd::Daemon {
                keep_awake,
                no_keep_awake,
                ..
            }) => keep_awake_flag(keep_awake, no_keep_awake),
            _ => Some(false),
        }
    }

    #[test]
    fn keep_awake_flags_override_config() {
        assert_eq!(parse(&["ertangle", "daemon"]), None);
        assert_eq!(parse(&["ertangle", "daemon", "--keep-awake"]), Some(true));
        assert_eq!(
            parse(&["ertangle", "daemon", "--no-keep-awake"]),
            Some(false)
        );
        assert_eq!(
            parse(&["ertangle", "daemon", "--no-keep-awake", "--keep-awake"]),
            Some(true)
        );
    }

    #[test]
    fn cli_project_flags_do_not_collide_across_subcommands() {
        use clap::CommandFactory;
        Cli::command().debug_assert();

        // Top-level and `tui` accept `--project <DIR>`.
        let top = Cli::try_parse_from(["ertangle", "--project", "/tmp/a"]).unwrap();
        assert_eq!(top.project, Some(PathBuf::from("/tmp/a")));
        let tui = Cli::try_parse_from(["ertangle", "tui", "--project", "/tmp/b"]).unwrap();
        assert!(matches!(
            tui.cmd,
            Some(Cmd::Tui { project: Some(ref p) }) if p == std::path::Path::new("/tmp/b")
        ));

        // Subcommands with their own `--project` (bool or String) must not panic in clap.
        let install = Cli::try_parse_from(["ertangle", "skill", "install"]).unwrap();
        assert!(matches!(
            install.cmd,
            Some(Cmd::Skill {
                cmd: SkillCmd::Install { project: false, .. }
            })
        ));
        let install_proj =
            Cli::try_parse_from(["ertangle", "skill", "install", "--project"]).unwrap();
        assert!(matches!(
            install_proj.cmd,
            Some(Cmd::Skill {
                cmd: SkillCmd::Install { project: true, .. }
            })
        ));
        let uninstall =
            Cli::try_parse_from(["ertangle", "skill", "uninstall", "--project"]).unwrap();
        assert!(matches!(
            uninstall.cmd,
            Some(Cmd::Skill {
                cmd: SkillCmd::Uninstall { project: true, .. }
            })
        ));
        let prune = Cli::try_parse_from(["ertangle", "prune", "--project", "/tmp/c"]).unwrap();
        assert!(matches!(
            prune.cmd,
            Some(Cmd::Prune { project: Some(ref p) }) if p == "/tmp/c"
        ));
        let clean =
            Cli::try_parse_from(["ertangle", "clean", "--project", "/tmp/d", "--yes"]).unwrap();
        assert!(matches!(
            clean.cmd,
            Some(Cmd::Clean { project: Some(ref p), yes: true }) if p == std::path::Path::new("/tmp/d")
        ));
    }

    #[test]
    fn skill_targets_accept_repeat_comma_and_all() {
        let multi = Cli::try_parse_from([
            "ertangle",
            "skill",
            "install",
            "-t",
            "claude,codex",
            "--target",
            "agents",
        ])
        .unwrap();
        assert!(matches!(
            multi.cmd,
            Some(Cmd::Skill {
                cmd: SkillCmd::Install { ref targets, all: false, .. }
            }) if targets == &["claude", "codex", "agents"]
        ));

        let aliased =
            Cli::try_parse_from(["ertangle", "skill", "uninstall", "--targets", "opencode"])
                .unwrap();
        assert!(matches!(
            aliased.cmd,
            Some(Cmd::Skill {
                cmd: SkillCmd::Uninstall { ref targets, .. }
            }) if targets == &["opencode"]
        ));

        let all = Cli::try_parse_from(["ertangle", "skill", "install", "--all"]).unwrap();
        assert!(matches!(
            all.cmd,
            Some(Cmd::Skill {
                cmd: SkillCmd::Install {
                    all: true,
                    ref targets,
                    ..
                }
            }) if targets.is_empty()
        ));

        let default = Cli::try_parse_from(["ertangle", "skill", "install"]).unwrap();
        assert!(matches!(
            default.cmd,
            Some(Cmd::Skill {
                cmd: SkillCmd::Install {
                    all: false,
                    ref targets,
                    ..
                }
            }) if targets.is_empty()
        ));

        assert!(
            Cli::try_parse_from(["ertangle", "skill", "install", "--all", "-t", "claude"]).is_err()
        );
        assert!(Cli::try_parse_from(["ertangle", "skill", "install", "-t", "bogus"]).is_err());
    }
}

#[cfg(test)]
mod hosts_cli_tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Option<HostsAction>, clap::Error> {
        let argv = ["ertangle", "hosts"].iter().chain(args);
        match Cli::try_parse_from(argv)?.cmd {
            Some(Cmd::Hosts { action, .. }) => Ok(action),
            _ => Err(clap::Error::new(clap::error::ErrorKind::InvalidSubcommand)),
        }
    }

    #[test]
    fn parses_hosts_subcommands() {
        assert!(matches!(parse(&[]), Ok(None)));
        assert!(matches!(parse(&["list"]), Ok(Some(HostsAction::List))));
        assert!(matches!(parse(&["status"]), Ok(Some(HostsAction::Status))));
        assert!(matches!(
            parse(&["pair", "gpu"]),
            Ok(Some(HostsAction::Pair { host, addr: None })) if host == "gpu"
        ));
        assert!(matches!(
            parse(&["pair", "gpu", "10.0.0.9:7420"]),
            Ok(Some(HostsAction::Pair { addr: Some(a), .. })) if a == "10.0.0.9:7420"
        ));
        assert!(matches!(
            parse(&["disable", "gpu"]),
            Ok(Some(HostsAction::Disable { host })) if host == "gpu"
        ));
        assert!(matches!(
            parse(&["enable", "gpu"]),
            Ok(Some(HostsAction::Enable { .. }))
        ));
        assert!(matches!(
            parse(&["rename", "gpu", "render"]),
            Ok(Some(HostsAction::Rename { new_name, .. })) if new_name == "render"
        ));
        assert!(matches!(
            parse(&["forget", "gpu"]),
            Ok(Some(HostsAction::Forget { .. }))
        ));
        assert!(parse(&["pair"]).is_err());
        assert!(parse(&["revoke", "gpu"]).is_err());
    }

    #[test]
    fn legacy_commands_are_gone() {
        for old in ["xhost", "remotes"] {
            assert!(Cli::try_parse_from(["ertangle", old]).is_err(), "{old}");
        }
    }

    #[test]
    fn prompt_now_flag_parses_and_conflicts_with_queue() {
        let ok = Cli::try_parse_from(["ertangle", "prompt", "--now", "s1", "hello"]);
        assert!(matches!(
            ok,
            Ok(Cli {
                cmd: Some(Cmd::Prompt {
                    now: true,
                    queue: false,
                    ..
                }),
                ..
            })
        ));
        assert!(
            Cli::try_parse_from(["ertangle", "prompt", "--now", "--queue", "s1", "hello"]).is_err()
        );
    }
}
