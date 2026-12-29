<p align="center">
  <img src="assets/icon-256.png" width="128" height="128" alt="OneSH icon">
</p>

# OneSH

[![CI](https://github.com/souta-lab/onesh/actions/workflows/ci.yml/badge.svg)](https://github.com/souta-lab/onesh/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**すべてはCLI。ツールは1つ。プロンプトは固定。文脈は追記のみ。**

日本語 | [English](README.en.md)

OneSH は Rust で書かれた最小限のオープンソース・コーディングエージェントです。
モデルに渡すツールは永続 Bash シェル1つだけ。編集、検索、並列作業、検証、
長時間ゴールは Unix CLI と子 `onesh` プロセスに任せます。

モデルに見えるシステムプロンプトと `bash` ツール定義はリリースごとに固定です。
日付、cwd、git 状態、モデル名、子エージェントの深さなどの動的状態は注入されず、
過去の会話内容も書き換えられません。これによりプロバイダーのプロンプトキャッシュに
向けてリクエストプレフィックスを安定させます。

> ステータス: v0.1.0、Linux x86_64 検証済み。実測検証、既知のギャップ、
> 各サブシステムの正確な状態は [STATUS.md](STATUS.md) を参照してください。

## なぜ OneSH か

- **ツールは1つ、隠し機能なし。** モデルに渡すのは `bash(command, timeout_s?)` だけです。
  編集、検索、バッチ作業、テスト、委譲はすべて普通のコマンドで行います。
  ツール選択スキーマが揺れることも、固定ワークフローに逆らう必要もありません。
- **小さな固定契約。** プロンプトとツール定義はリリースごとに決定的です。
  日付、cwd、リポジトリ状態、子エージェント情報は注入しません。
- **追記のみの会話。** 履歴は不変の JSONL 追記ログです。過去メッセージは
  書き換えられないため、プロバイダーはキャッシュ済みプレフィックスを再利用できます。
- **すべては CLI。** `onesh` には `instructions`、`agent`、`search` が通常の
  コマンドラインプログラムとして同梱されています。モデルからもスクリプトからも
  同じコマンドを使えます。
- **本物のハーネス機能。** check ゲートと任意の Judge を備えた Goal モード、
  セッション再開、自動コンテキスト圧縮、並列サブエージェント、インライン TUI、
  スクリプト向けバッチ出力、JSON 統計。
- **主張ではなく実測。** 評価ハーネスと生ログは [`eval/`](eval/README.md) にあり、
  再現可能です。

## ベンチマーク速報

2026-12-29 に 4 つのオープンソースハーネスと、Terminal-Bench 風の 8 タスク
サブセット（[`pi-terminal-bench`](https://github.com/latent-variable/pi-terminal-bench)、
commit `3ed9d09` 固定）で比較しました。全システムが同じモデルとエンドポイント
（OpenCode Go 経由の `opencode-go/deepseek-v4.1-flash`）を使用し、1 タスクあたり
2 試行（合計 80 実行）、実行ごとに新しいワークスペースと隔離された HOME/XDG
状態、1 タスク 180 秒のタイムアウトです。

| ハーネス | 成功 | 成功あたりコスト | 成功あたりミス入力 | 出力トークン | キャッシュヒット率 | 中央値 | p90 | 30秒以内 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **OneSH** | 16/16 | **$0.001435** | **3,867** | **22,249** | 64.23% | **11.36 s** | **21.80 s** | **16/16** |
| Pi | 16/16 | $0.001986 | 5,611 | 29,410 | 71.27% | 12.32 s | 28.24 s | 15/16 |
| Pi-Freehand | 16/16 | $0.002516 | 6,016 | 41,594 | 74.92% | 17.35 s | 73.63 s | 13/16 |
| OMP 19.8.15 | 16/16 | $0.002201 | 5,544 | 31,835 | 91.33% | 16.31 s | 37.73 s | 11/16 |
| mini-swe-agent 3.1.0 | 16/16 | $0.005154 | 9,021 | 98,053 | 82.01% | 42.85 s | 104.92 s | 4/16 |

OneSH は成功あたりコスト、成功あたり未キャッシュ入力、出力トークン、中央値/p90
レイテンシ、30 秒以内の成功数で最良です。全システムが全タスクを解いた
（16/16）ため、このサブセットでは純粋な能力は同点です。30 秒というレイテンシ
制約を付けた見方で OneSH が抜けています。

**数字の読み方:**

- Docker 不要の 8 タスクサブセット、1 タスク 2 試行、1 モデル/エンドポイントでの
  意図的に小さな評価です。コストはトークン数と固定 `models.dev` 単価
  （input $0.15/M、output $0.60/M、cache read $0.003/M）からの推定であり、
  請求書の金額ではありません。
- OneSH のトークン加重キャッシュヒット率が低いのは、固定プレフィックスが小さく
  軌跡が短いためです。セッション内の中央値 hit/previous input は 94.9%。
  最初と最後のリクエストがミスの 16.0% と 16.8% を占め、後続ターンで
  再利用できません。OneSH はヒット率の比率を上げるためにプレフィックスを
  水増ししません。成功あたりの絶対ミス入力は最小です。
- OMP の高いヒット率は、はるかに大きな反復プレフィックスを反映していますが、
  総コストは OneSH より高くなります。

詳細な方法、注意点、生ログ: [eval/README.md](eval/README.md) と
[`eval/results/pi_terminal_bench_final.md`](eval/results/pi_terminal_bench_final.md)。

## ビルドとテスト

必要なもの:

- Linux x86_64（CachyOS で検証済み。このリリースでは Debian は未検証）
- Rust と Cargo（`rustc 1.100.1` で検証済み）
- GNU Bash と標準 Unix ユーティリティ

```bash
# フル CLI バンドル: vendor/bundles が空なら先に固定バイナリを取得
./scripts/fetch-bundles.sh

cargo build --release
./target/release/onesh --version

# 既定のテストスイート。live API テストは明示的に有効化しない限りスキップ
cargo test -- --test-threads=1
```

リリースバイナリには、固定 `models.dev` スナップショットと、`bundle.toml` に
記載した固定の上流 CLI（`rg`、`fd`、`jq`、`ast-grep`、`sd`）が埋め込まれます。
初回起動時に `$XDG_DATA_HOME/onesh/bundles/<bundle-id>/bin/` 配下へ、
`agent`、`instructions`、`search` と一緒にアトミックに展開されます。
同時初回起動はロックで直列化されます。取得したバイナリは `vendor/bundles/`
に置かれ git からは無視されます。フル CLI セットでビルドする前に
`scripts/fetch-bundles.sh` を実行してください。バイナリがなくても内部 CLI
だけでビルドは成功します。

GitHub Actions CI（`.github/workflows/ci.yml`）は Linux x86_64 上で、`main`
への push、pull request、手動実行時に以下を行います。固定バンドル取得、
`cargo fmt` チェック、`cargo clippy --all-targets -- -D warnings`、`tmux` を
入れた上での `cargo test -- --test-threads=1`、リリースバイナリのビルド、
`--version` / `search --help` のスモークテスト、バイナリの artifact
アップロード。live API テストは `OPENCODE_API_KEY` が必要なため CI では
実行しません。

任意の live スモークテスト（100 回の live API リクエストを行い
`OPENCODE_API_KEY` が必要）:

```bash
ONESH_P0_LIVE=1 ONESH_P0_STEPS=100 \
  cargo test --release --test p0_live_api -- --nocapture
```

## 使い方

```bash
# バッチ: 回答は stdout、進捗は stderr
onesh -p "落ちているテストを直して、検証したことを報告して"
onesh -C ./backend --model opencode-go/deepseek-v4.1-flash -p "入力バリデーションを追加して"
onesh --verbose -p "..."               # ツール出力の1行プレビューを含める

# 機械可読な出力
onesh -p "..." --json

# Goal モード: GOAL.md は最初のリクエストとして1回だけ注入
onesh --goal GOAL.md --check 'python3 -m unittest' --judge inherit
onesh --goal GOAL.md --judge opencode-go/deepseek-v4.1-flash

# セッション
onesh --resume                              # このワークスペースのセッション一覧
onesh --resume --all                        # 全ワークスペースのセッション一覧
onesh --resume <session-id-or-prefix> -p "続き"

# 対話型インライン TUI（TTY のみ。コマンドとキーは /help で表示）
onesh

# 補助 CLI（モデルのバンドル済み PATH にも入っている）
instructions src/main.py                   # 対象に適用される AGENTS.md 一覧
agent -C backend "API を調査して"           # 深さ制限付きの子セッション
search "rust borrow checker"               # 独立した検索 API 呼び出し
```

TUI ではアシスタントのテキストが入力欄の上にライブ表示され、ツールの
コマンドは終了状態と1行の出力プレビューを表示します。`/help` でスラッシュ
コマンドとキー割り当てを確認できます。シングルライン入力では `Up`/`Down`
で入力履歴を呼び出し、複数行入力では行移動になります。バッチモードでは
stdout は最終回答専用、`--verbose` でツール出力の1行プレビューを追加、
TTY 上ではアシスタントの生成を簡潔なライブ末尾表示（ログでは文字数
サマリー）で示します。`onesh --version` はバージョンのみを表示し、
`--verbose` を付けるとバンドルの詳細を表示します。

モデル向けツールは常に `bash(command, timeout_s?)` です。コマンドは1つの
永続シェルで実行され、cwd、変数、関数、バックグラウンドジョブが呼び出しを
またいで保持されます。`timeout_s` は省略可能で 1〜86,400 秒を受け付けます。
既定値は設定可能で 120 秒（`command_timeout_secs = 0` で無効化）です。

成功したツール結果は生の stdout/stderr にコンパクトなステータスメーターを
付けたものです。例:

```text
...command output...
[m] t4 ctx 1843 (hit 512 / miss 1331) tot 9.2k/1.1k (hit 61%) $0.00121 4.8s
```

メーターはターン、コンテキストサイズ、キャッシュ読み込み/未キャッシュ
トークン、累積入力/出力、推定コスト、経過時間を表示します。
`tools.status_meter = false` で無効化できます。失敗したコマンドには
exit code が追加され、タイムアウトや中断は明示されます。

## 設定と XDG パス

全キーは `config.example.toml` に記載しています。既定の OpenCode Go
プロバイダーは次のとおりです:

```toml
model = "opencode-go/deepseek-v4.1-flash"

[providers.opencode-go]
base_url = "https://opencode.ai/inference/go/openai/v1"
api = "openai"
api_key_env = "OPENCODE_API_KEY"
```

OpenCode Go の推論モデルでは、Pi/Freehand で検証したリクエスト形式を既定に
しています: `thinking = true`、`reasoning_effort = "high"`、
`max_tokens` はモデルの出力上限。必要に応じて `[providers.opencode-go]` の
設定で上書きしてください。独自またはローカルの OpenAI 互換エンドポイント
では `base_url` を設定し、`auth = "none"` か `auth_command` を指定します
（`auth_command` の stdout はトリムされ、ログには残しません）。認証情報は
環境変数から読み取り、API キー用の環境変数は永続シェルから除去されます。

パスは XDG に従います:

| 用途 | パス |
|---|---|
| 設定 | `$XDG_CONFIG_HOME/onesh/config.toml`（`~/.config/onesh/config.toml`） |
| データ（バンドル、bin） | `$XDG_DATA_HOME/onesh/` |
| 状態（セッション、履歴、ログ） | `$XDG_STATE_HOME/onesh/` |
| キャッシュ（モデル、一時成果物） | `$XDG_CACHE_HOME/onesh/` |

セッションは `$XDG_STATE_HOME/onesh/sessions/<workspace-sha>/<session-id>.jsonl`
配下の JSONL ファイルで、mode `0600` で書き込まれます。

モデル解決順序:

1. `[models.overrides]`
2. `[providers.<p>]`、続いて `[providers.<p>.models]`
3. キャッシュ済みまたは同梱の `models.dev` スナップショット

コンテキスト上限を手動で指定すれば未知のモデル ID も利用できます。
カタログ更新は `refresh_hours` ごとにバックグラウンドで実行され、失敗時は
現在のスナップショットを維持します。

## 構成

- `src/agent_loop.rs` — 1 ツールループを実行し、コンパクトなツール結果を生成
- `src/shell.rs` — 永続 Bash セッション、タイムアウト、キャンセル、シェル終了後の状態復旧
- `src/prompt.rs` — 固定システムプロンプトと `bash` ツール定義
- `src/session.rs` — 追記専用 JSONL セッションと resume
- `src/compact.rs` と `src/goal.rs` — コンテキスト圧縮と長時間 Goal のチェック
- `src/agent_cli.rs`、`src/instructions.rs`、`src/search.rs` — CLI ヘルパー
- `src/tui.rs` — 対話型 TUI

設計契約は [`OneSH-Development-Plan-v1.1.md`](OneSH-Development-Plan-v1.1.md)、
現在の検証状態は [`STATUS.md`](STATUS.md) にあります。

## 評価

ベンチマークハーネス、タスク定義、結果、生ログは [`eval/`](eval/README.md)
にあります。上流タスク定義はドキュメントのとおり固定の外部リポジトリから
取得します:

- **Aider Polyglot Python サブセット**: 12 個の Exercism 問題（テスト公開）。
  OneSH の A/B ベースラインとハーネス間比較。
- **Hard スイート**: 12 個の長めの複数ファイル修正、仕様実装、調査、
  Goal タスク。1 タスク 2 試行。
- **Terminal-Bench 風サブセット**: 上記の 8 タスク、2 試行、5 システム比較。
- **プロトコル・性能プローブ**: 100 回連続 live ツール呼び出し、起動レイテンシ、
  固定プロンプトのオーバーヘッド、推論の ablation、生 JSON ログ。

同梱のスイートはコンテナランタイムを必要としません。このリポジトリに
Docker/Podman の依存はありません。

## セキュリティモデル

OneSH は**設計上の YOLO**です。承認 UI もサンドボックスもありません。モデルは
起動した OS ユーザー権限でコマンドを実行します。隔離が必要なら専用ユーザー
かコンテナを使ってください。子エージェントの深さと並列スロットは誤った再帰や
暴走並列を制限しますが、セキュリティ境界ではありません。

OneSH は独自の OAuth フロー、サンドボックス、マルチツールプロトコルを
実装しません。OAuth は `auth_command` で外部コマンドに委譲できます。

## v0.1 の既知の制限

- Linux x86_64 は検証済みです。Debian は最初の配布ターゲットですが、
  検証環境に存在しなかったため未検証です。
- プロバイダー原生の compaction と画像入力は無効です。OneSH は自動要約
  compaction を使い、コンテキスト溢れ時は分割要約します。
- Freehand 風のモデル編集可能な transcript/context は未実装です。固定プロンプト、
  モデル指定の `timeout_s`、コンパクトなツール結果、`[m]` ステータスメーター、
  プロバイダーの推論既定値は実装済みです。
- 検索は Tavily と Brave に対応。未設定時は明確な理由を返します。
- shell completion と man page は v0.1 に含まれません。`onesh --help`、
  サブコマンドの `--help`、この README が CLI リファレンスです。
- 現在のベンチマークサブセットは全ハーネス 16/16 のため、より高難度での
  純粋な能力差は未検証です。

## プロジェクト構成

```text
.github/         CI ワークフロー（バンドル取得、fmt、clippy、テスト、リリースビルド）
src/             Rust 実装（1ツールループ、シェル、プロバイダー、セッション、TUI）
tests/           統合テスト（P0〜P6）と mock/live API スイート
eval/            ベンチマークハーネス、タスク定義、結果、生ログ
assets/          ビルド時に埋め込む固定 models.dev スナップショットとプロジェクトアイコン
licenses/        サードパーティライセンス本文
bundle.toml      固定 CLI バンドルマニフェスト
config.example.toml
scripts/         バンドル取得スクリプト
STATUS.md        実測検証状態と既知のギャップ
THIRD_PARTY_LICENSES.md
```

## ライセンス

OneSH は [MIT License](LICENSE) で公開されています。同梱のサードパーティ CLI
バイナリと `models.dev` スナップショットはそれぞれのライセンスに従います。
[`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md) と [`licenses/`](licenses/)
を参照してください。
