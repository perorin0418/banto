# banto

Claude Code の複数のセッションを、番頭（manager）と金庫番（管理アプリ）の体制で動かすデスクトップアプリ。
各セッションは koya の隔離コンテナで動き、見てよいディレクトリだけが渡される。

- 設計: [docs/design.md](docs/design.md)
- 構成図: [claude-hub-architecture.html](claude-hub-architecture.html)

## 構成

| 場所 | 中身 |
|---|---|
| `crates/banto-core` | 共通の型（メッセージ・規則・状態）と受け取り箱の読み書き |
| `crates/banto-agent` | コンテナの中で動く banto の代理（Linux 用のバイナリ）。受け取り箱 MCP（番頭とワーカーの道具）・hook の処理・Claude Code の初回の設定を受け持つ。v0.4.1 までの名前は banto-mailbox |
| `app/src-tauri` | 管理アプリの裏側（配達係・起動・かんばん・ターミナル） |
| `app/src` | 管理アプリの画面（React） |
| `profiles` | banto 用の koya プロファイル（管理アプリが起動時に koya の置き場所へ書く） |

## 開発（WSL2 の koya コンテナの中）

前提: koya（`go install github.com/perorin0418/koya/cmd/koya@latest`）、Rust、Node、Tauri の依存パッケージ（docs/design.md の 5 章）。
開発用のコンテナの中では、D ドライブを `/mnt/d` から使う（`sudo ln -s /d /mnt/d`。理由は docs/design.md の 5 章）。

```bash
export CARGO_TARGET_DIR=/var/tmp/banto-target
dohyo cargo test --workspace                       # テスト
dohyo cargo build -p banto-agent -p banto        # ビルド

# 画面の開発サーバー（別の端末で）
cd app && node node_modules/vite/bin/vite.js --port 1420 --strictPort

# 管理アプリ（データディレクトリと作業ディレクトリは、コンテナのランタイムから見える場所に置く）
BANTO_DATA_DIR=<試験用のデータディレクトリ> \
BANTO_AGENT_BIN=$CARGO_TARGET_DIR/debug/banto-agent \
BANTO_KOYA=$(command -v koya) \
$CARGO_TARGET_DIR/debug/banto
```

試験用のデータディレクトリ・作業ディレクトリ・ビルドの出力は、ワークツリーを並べるフォルダー（リポジトリの親）には置かず、一時フォルダーに置く（Windows なら `%TEMP%` の下）。

D: ドライブ（`/d`・`/mnt/d`）の上では、開発サーバーがファイルの変更に気づかず、古い画面を配り続けることがある。画面のコードを変えたら、開発サーバーを起動し直す。

アイコンは `app/src-tauri/icons/icon.svg` が元。変えたら `cd app && node_modules/.bin/tauri icon src-tauri/icons/icon.svg` で各サイズを作り直す（作られる `android/`・`ios/` は使わないので消す）。

| 環境変数 | 意味 |
|---|---|
| `BANTO_DATA_DIR` | データディレクトリ（規則ファイル・かんばん・受け取り箱）。省略するとアプリのデータディレクトリ |
| `BANTO_AGENT_BIN` | コンテナに渡す banto-agent の場所 |
| `BANTO_CHROME` | ブラウザーの中継に使う Chrome（または Edge）の場所。無ければ決まった場所から探す（設計書 4.12） |
| `BANTO_NAISEN` | ワーカーに開くホストの内線に使う naisen の場所。無ければ PATH の `naisen`（設計書 4.14） |
| `BANTO_VOICEVOX_URL` | 番頭の読み上げに使う VOICEVOX のエンジンの URL（例: `http://127.0.0.1:50021`）。無ければ、banto がエンジンをコンテナ（`banto-voicevox`）で起動する（設計書 4.16） |
| `BANTO_KOYA` / `BANTO_DOCKER` | koya と docker のコマンド |
| `BANTO_KOYA_PROFILES` | koya のユーザー定義プロファイルの置き場所 |
| `BANTO_CLAUDE_TOKEN` | Claude Code のトークン。`<データ>/claude-token` が無いときだけ使う |

## Claude Code のトークン

各セッションは、`claude setup-token` で作ったトークンで動く。手元で次を実行し、表示されたトークンをデータディレクトリの `claude-token` に1行で書く。

```sh
claude setup-token
```

トークンはリポジトリや rules.yaml には入れない。初回の確認（テーマ・フォルダーの信頼）は、管理アプリがセッションを作る前に済ませておく（docs/design.md 4.6）。

## Windows 用の exe

画面（`app/dist`）と、コンテナの中で動く `banto-agent`（Linux 用）は WSL で作り、exe は Windows で作る。

```sh
# WSL（または koya の中）で
(cd app && npm run build)
cargo build --release -p banto-agent
```

```bat
rem Windows で（リポジトリの直下から）
set "CARGO_TARGET_DIR=%TEMP%\banto-target-win"
cargo build --release -p banto --features tauri/custom-protocol
```

exe は `%TEMP%\banto-target-win\release\banto.exe` にできる。`banto.exe` と同じフォルダーに Linux 用の `banto-agent` を置く。banto は、環境変数 `BANTO_AGENT_BIN` → exe と同じフォルダー → 同梱のリソース、の順に探す。
データディレクトリは既定で `%APPDATA%\banto`。トークンが無いと、起動したときに「設定」の画面が開く。作業種別（名前・koya のプロファイル・作業ディレクトリ・確認なしで動かすか）と、Claude Code のトークンを入れて保存する（規則ファイルの `workers` と、データディレクトリの `claude-token` に書かれる）。後から変えるときは、右上の「設定」から開く。作業種別のプロファイルが koya に無ければ、banto が作る。プロファイルは既定で全作業種別に共通の `banto-worker`（永続ホーム `~/.claude` が1つなので、そこに入れたスキルや設定が全ワーカーに効く）。特別なソフトが要る作業種別だけ、専用のプロファイルを選ぶ。manager の作業ディレクトリは、データディレクトリの `manager-workdir`（空のフォルダー）を自動で使う。

## 自動アップデートとリリース

banto.exe は、起動時と6時間ごとに GitHub の最新リリースを確かめる。新しい版があれば `banto-windows-x64.zip` をダウンロードし、`SHA256SUMS` と照らしてから exe の隣の `.update` に準備する。画面の上の「再起動して更新」か、次に起動したときに入れ替わる（docs/design.md の 4.11）。

リリースには、次の2つを添える（どちらが欠けても自動アップデートは動かない）。

- `banto-windows-x64.zip`: `banto-windows-x64/banto.exe` と `banto-windows-x64/banto-agent` を入れる。v0.4.1 までの自動アップデートは `banto-mailbox` の名前でしか取り出さないので、同じ中身を `banto-windows-x64/banto-mailbox` としても入れる（古い版から上がってくる人がいなくなるまで）
- `SHA256SUMS`: `sha256sum banto-windows-x64.zip` の出力（`<ハッシュ>  banto-windows-x64.zip`）

版は `Cargo.toml`（workspace）・`app/src-tauri/tauri.conf.json`・`app/package.json` の3か所をそろえて上げ、タグは `v<版>` にする。試験では、環境変数 `BANTO_UPDATE_FEED` に、GitHub の API と同じ形の JSON の場所（`file://` も可）を渡す。

