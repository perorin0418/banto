# banto 設計書

## 1. 結論

banto は、Claude Code の複数のセッションを、秘書や執事のように人の作業を支える一つの体制として動かすデスクトップアプリである。

- 各セッションは、作業の種類ごとに別々の koya のコンテナで動かす。コンテナには、そのセッションが見てよいディレクトリだけを渡す。ワーカーが暴走しても、壊せるのは渡した範囲までになる。
- manager（番頭）が作業を判断し、ワーカーの起動・停止を管理アプリに依頼する。管理アプリ（金庫番）は規則ファイルに照らして、範囲内の依頼だけを実行する。人（主人）は規則を決め、例外だけを判断する。
- 作業はかんばんで管理する。人の判断が要るものは「あなた待ち」の列に集まる。
- セッション同士は直接やり取りしない。各セッションは自分の受け取り箱に書くだけで、管理アプリが宛先へ配る。

構成図は [claude-hub-architecture.html](../claude-hub-architecture.html) を参照。

## 2. 用語

| 用語 | 意味 |
|---|---|
| koya | カレントディレクトリだけをマウントした隔離コンテナを、コマンド1つで起動するツール（perorin0418/koya） |
| プロファイル | koya のコンテナの種類（イメージ）。永続ホーム（`~/.claude` など）はプロファイルごとに分かれる |
| セッション | コンテナの中の tmux で動く Claude Code 1つ |
| 管理アプリ | banto 本体。Tauri のデスクトップアプリ。AI ではなく、規則どおりに動く |
| manager | 判断・手配・報告を受け持つ Claude Code のセッション |
| worker | 作業を受け持つ Claude Code のセッション。manager の依頼で増減する |
| 受け取り箱 | セッションごとにホストに置くディレクトリ。`inbox`（届いたもの）・`outbox`（出すもの）・`status.json`（状態）を持つ |
| 受け取り箱 MCP | 各コンテナに入れる MCP サーバー（Claude Code に道具を足す仕組み）。`banto-mailbox` という1つのバイナリで、hook の処理も兼ねる |
| メッセージ | セッションからセッションへの連絡 |
| 依頼 | manager から管理アプリへの頼みごと（起動・停止・片付け・カードの起票と更新） |
| 配達係 | 管理アプリの一部。outbox を読み、規則に照らして配る・実行する |
| 規則ファイル | 配ってよい宛先と、依頼で実行してよいことを書いた YAML。人だけが書き換え、どのコンテナにも渡さない |
| 見回り | 管理アプリが決まった間隔で manager に入れる「新着と各ワーカーの状況を確認して」というメッセージ |

## 3. 決定事項

| 項目 | 決定 |
|---|---|
| 本番の環境 | Windows（Windows 版の koya と、Docker Desktop または Rancher Desktop） |
| 開発の環境 | WSL2 の上の koya のコンテナ（mycc プロファイル）。Docker は DooD（ホストの Docker を操作する設定）で Rancher Desktop を使う |
| 管理アプリ | Tauri のデスクトップアプリ。裏側は Rust、画面は TypeScript＋React |
| ターミナル画面 | xterm.js（ブラウザの中に端末を再現する部品）。裏側で `koya attach` を疑似端末で動かす（Windows では ConPTY） |
| 最初に作る範囲 | collector（Teams・メールの収集）を除く全部 |
| ワーカーの権限 | 確認なしで動かす（`--dangerously-skip-permissions`） |
| リポジトリの構成 | Rust のワークスペース（下の 4.1） |
| かんばんのデータ | アプリのデータディレクトリの SQLite |
| 規則ファイル | YAML |
| 見回りの間隔 | 既定は15分。規則ファイルで変えられる |

## 4. 設計

### 4.1 リポジトリの構成

```
banto/main/
  Cargo.toml                 ワークスペース
  crates/
    banto-core/              共通の型（メッセージ・規則・カード・状態）と受け取り箱の読み書き
    banto-mailbox/           受け取り箱 MCP と hook の処理（Linux 用の単一バイナリ）
  app/
    src-tauri/               Tauri の裏側（配達係・起動・状態の監視・かんばん・疑似端末）
    src/                     画面（React）
  profiles/
    banto-manager/Dockerfile koya のプロファイル（FROM localhost/koya/claude。管理アプリが起動時に koya の置き場所へ書く）
    banto-dev/Dockerfile
  docs/
```

### 4.2 ホスト側のディレクトリ

アプリのデータディレクトリ（Windows は `%APPDATA%\banto`、Linux は `~/.local/share/banto`。アプリの識別子 `banto` の名前のフォルダー。環境変数 `BANTO_DATA_DIR` で変えられる）に置く。

```
<データ>/
  rules.yaml                 規則ファイル
  board.sqlite               かんばん
  claude-token               Claude Code のトークン（人が置く。4.6）。どのコンテナにもファイルとしては渡さない
  bin/banto-mailbox          受け取り箱 MCP（Linux 用）。全コンテナの /banto-bin に読み取りだけで渡す
  mailbox/
    <コンテナの鍵>/           コンテナに -v で渡すのはこの1つだけ（コンテナ内では /banto）。鍵は manager なら manager、ワーカーなら <プロファイル>-<作業ディレクトリのハッシュ>
      <セッション名>/
      inbox/<番号>.json
      outbox/<番号>.json
      status.json
      board.json             manager にだけ置く、かんばんの写し（読むだけ）。カード・動いているワーカーと、起動を依頼してよい組み合わせと上限（allowed）
      mcp.json               受け取り箱 MCP の設定
      settings.json          hook の設定
      prompt.md              manager にだけ置く、役割の指示文
  archive/                   配り終えたメッセージ（どのコンテナにも渡さない）
```

同じプロファイル・同じ作業ディレクトリのワーカーは、koya では1つのコンテナに並ぶ。マウントはコンテナを作るときだけ効くので、そのコンテナには `mailbox/` の下のワーカー用ディレクトリをまとめて渡す必要がある。そこで、受け取り箱は `mailbox/<コンテナの鍵>/<セッション名>/` とし、コンテナには `mailbox/<コンテナの鍵>/` を渡す。同じコンテナのワーカー同士は互いの受け取り箱が見えるが、同じ作業ディレクトリを共有している以上、隔離の強さは変わらない。

### 4.3 メッセージの形式

1件を1つの JSON ファイルにする。書き手は一時ファイル（`.tmp` で終わる名前）に書いてから名前を変え、読み手は `.json` だけを読む。番号は ULID（時刻順に並ぶ一意の番号）。同じミリ秒の中でも順序が保たれるよう、プロセスの中では単調に増やす。読めないファイルは拡張子を `.bad` に変えて残す。

```json
{
  "id": "01JF3Z8K6Q9X2T7V5N4M1B0C8D",
  "from": "manager",
  "to": "worker-1",
  "kind": "message",
  "card": 12,
  "body": "README の誤字を直して、終わったら報告して",
  "created_at": "2026-12-04T10:15:00+09:00"
}
```

| kind | 宛先 | 中身 |
|---|---|---|
| `message` | セッション | 本文だけ |
| `request` | `banto`（管理アプリ） | `body` の代わりに `request`（下の 4.5） |
| `notice` | セッション | 管理アプリからの知らせ（見回り、ワーカーの状態の変化、依頼の結果） |

### 4.4 受け取り箱 MCP（banto-mailbox）

起動時の環境変数 `BANTO_NAME`（自分の名前）・`BANTO_ROLE`（manager か worker）・`BANTO_BOX`（自分の受け取り箱のパス）を読む。

| 道具 | 使える役割 | 動き |
|---|---|---|
| `send_message(to, body, card?)` | 全員 | outbox に `message` を書く |
| `read_inbox()` | 全員 | inbox を読み、読んだものを `inbox/read/` へ移す |
| `request_start_worker(profile, workdir, name, card, instruction)` | manager | outbox に起動の依頼を書く |
| `request_stop_worker(name)` | manager | 停止の依頼 |
| `request_cleanup(profile, workdir)` | manager | コンテナ削除の依頼 |
| `card_create(title, source, column?)` | manager | カードの起票の依頼 |
| `card_update(card, column?, assignee?, note?)` | manager | カードの更新の依頼（「完了」へは動かせない） |
| `read_board()` | manager | `board.json` を読む |
| `request_work_type(name, profile, workdirs, skip_permissions?, reason?)` | manager | 作業種別の登録の依頼。いつも人の承認を経る（チャットに承認・却下のボタンが出る） |

道具を役割で絞るのは使い勝手のためで、守りは配達係の規則で行う。worker が依頼を書いても配らない。

同じバイナリの `banto-mailbox hook` を hook から呼び、`status.json` を書く。イベントは、Claude Code が標準入力に渡す JSON の `hook_event_name` から読む。

| hook | status |
|---|---|
| SessionStart | `idle`（入力待ち） |
| UserPromptSubmit・PostToolUse | `working`（作業中。PostToolUse は承認された後に作業中へ戻すため） |
| Stop | `idle` |
| Notification | `waiting`（あなた待ち）。ただし `idle_prompt`（入力待ちが続いているという知らせ）は `idle` |
| SessionEnd | `ended`（終了） |

### 4.4.1 チャット（人と manager のやり取り）

人は、管理アプリの右側の「番頭」の欄で manager と話す。「頼みごと」のボタンは無い。

- 人の発言は、管理アプリが manager の inbox に `from: master` の `message` として置く。manager が動いていなければ、先に起動する。
- manager は `send_message` で `to: master` を指定して返事をする。配達係はこれを inbox に置かず、チャットの記録（`board.sqlite` の `chat`）に書き、デスクトップに通知する。manager からはいつでも届く。ワーカーからは、規則の `routes` で許したときだけ。
- 作業を頼まれた manager は、`card_create` でカードを起票し、以降はかんばんで管理する。
- 作業種別の登録（`request_work_type`）は、カードを作らずに承認待ちにし、チャットに承認・却下のボタンを出す。承認すると規則ファイルの `workers` に足し、koya のプロファイルが無ければ作る。規則ファイルを変えられるのは人だけ、という決まりは変えない（承認は人の操作）。

### 4.5 配達係

1秒ごとに全セッションの outbox を見る（共有ディスクの上では変更の通知が届かないことがあるので、見張りは定期的な確認で行う）。

1. outbox の `.json` を読み、送り手と宛先を規則ファイルの `routes` に照らす。送り手は受け取り箱の場所で決め、中身の `from` は信用しない（なりすましを防ぐ）。
2. `message` で許可されていれば、宛先の inbox に移す。
3. 未読があり、宛先の `status.json` が `idle` なら、`docker exec <コンテナ> tmux -f /etc/koya/tmux.conf send-keys -t <セッション> -l '受け取り箱を確認して'` のあと Enter を送って知らせる。知らせた後は、もう一度入力待ちに戻るまで知らせない。同じ未読に知らせるのは3回まで（読まずに入力待ちに戻るのを繰り返したときに止めるため）。起動したばかりのセッションには、起動の引数で渡した「受け取り箱を確認して」を処理し始める（入力待ちでなくなる）まで、最長60秒は知らせない。
4. `request` なら、規則の `limits` に照らして実行する。範囲外なら実行せず、カードを「あなた待ち」に置いて人に通知する。結果は送り手の inbox に `notice` で返す。
   - manager のカードの列の変更は、その依頼が書かれた後に管理アプリか人が列を動かしていたら、古いので反映しない（状況の一言と担当は反映する）。反映しなかったことは manager に `notice` で知らせる。
5. 処理したファイルは `archive/<日付>/` へ移す。許可されないものも移し、記録に残し、送り手に理由を `notice` で返す。

状態の監視も同じ周期で行う。15秒ごとに tmux のセッションが残っているかも確かめ、消えていれば終了とみなす。`status.json` の変化でカードを動かし（作業中 → あなた待ちなど）、ワーカーの変化は manager に `notice` で知らせる。見回りは、manager が `idle` のときにだけ入れる。

### 4.6 セッションの起動

1. 受け取り箱のディレクトリ・`mcp.json`・`settings.json`（manager は `prompt.md` も）を作る。
2. コンテナを用意する（作業ディレクトリで実行する。あれば動かすだけ）。
   `koya run <プロファイル> --no-session -v <受け取り箱>:/banto -v <データ>/bin:/banto-bin:ro [--ro] -- true`
   - 環境変数 `PWD` に作業ディレクトリを入れて呼ぶ。koya は `PWD` が無いと、リンクを解決したパスを作業ディレクトリにする（開発環境の `/mnt/d` → `/d` のリンクで、別の場所をマウントしてしまった。2026-12-04）。
   - コンテナは koya のラベル（`koya.profile`・`koya.workdir`）で探す。`/banto` がマウントされていないコンテナ（banto の外で作られたもの）なら止めて、作り直すよう伝える。
3. 初回の確認を済ませておく。`docker exec <コンテナ> /banto-bin/banto-mailbox prepare` が、今のディレクトリ（作業ディレクトリ）について、永続ホームの `~/.claude.json` に次を書く。ほかの項目は残し、変える必要が無いときは書かない。
   - `hasCompletedOnboarding: true`：テーマの選択などの初回の案内を出さない。
   - `theme`：未設定のときだけ `dark`。
   - `projects[<作業ディレクトリ>].hasTrustDialogAccepted: true`：「このフォルダーを信頼するか」の確認を出さない。
   - 確認なしのワーカーは、受け取り箱の `settings.json` に `skipDangerousModePermissionPrompt: true` を書く。最初に出る警告を出さないためで、永続ホームの設定は変えない。
   - これらが無いと、新しいホームの Claude Code は各確認の画面で止まる。`--dangerously-skip-permissions` を付けても、信頼の確認は出る（2026-12-05、Claude Code 2.1.332 で確認）。
4. コンテナの中に、切り離した tmux のセッションを作る。コンテナの既定のユーザーで動くので `-u` は要らない。
   `docker exec <コンテナ> tmux -f /etc/koya/tmux.conf new-session -d -s <名前> -x 200 -y 50 -- sh -c 'set -a; . "$0"; set +a; rm -f "$0"; exec "$@"' /banto/<名前>/.secrets env BANTO_NAME=<名前> BANTO_ROLE=<役割> BANTO_BOX=/banto/<名前> claude --mcp-config /banto/<名前>/mcp.json --settings /banto/<名前>/settings.json [--dangerously-skip-permissions] [--append-system-prompt-file /banto/<名前>/prompt.md] 受け取り箱を確認して`
   - `[--model <モデル>]` も付く。manager は規則ファイルの `manager.model`、ワーカーは依頼の `model`（無ければ作業種別の `model`）。無ければ付けず、Claude Code の既定になる。
   - トークンは `<データ>/claude-token`（無ければ環境変数 `BANTO_CLAUDE_TOKEN`）から読み、受け取り箱の `.secrets`（unix では本人だけ読める）に `CLAUDE_CODE_OAUTH_TOKEN='…'` として書く。セッションのコマンドは、これを読んで環境変数にし、すぐ消してから Claude Code を起動する。トークンはどのコマンドラインにも出ず、Claude Code の環境変数にだけ残る（2026-12-05、偽のトークンで確認）。トークンが無いときは渡さずに記録に残す（Claude Code はログインの画面で止まる）。
   - 前の版は tmux の `-e` で渡していたが、tmux のサーバーは最初に起動したときの引数をコマンドラインに持ち続けるので、コンテナの中のプロセス一覧にトークンが出た。コマンドの引数に秘密の値を入れてはいけない。
   - トークンは人が `claude setup-token` で作る（Claude のサブスクリプションで使える）。1つのトークンを、すべてのプロファイルで使う。
   - コンテナの中では、セッションの Claude Code がトークンを読める。画面からログインした場合も認証情報はホームに保存されるので、ワーカーから見えることは変わらない。
5. 最初の指示は inbox に `message` で置く。

人が画面を開くときは `koya attach <プロファイル> <名前>` を疑似端末で動かす（これも `PWD` を渡す）。停止は `tmux kill-session`、片付けは `koya rm -f`。


### 4.6.1 追加のフォルダーを見せる

人がチャットで「フォルダーを見せる」で添えたフォルダーは、ワーカーに読むだけで見せてよいものとして記録する（`board.sqlite` の `grants`。manager には `board.json` の `shared_dirs` で見える）。

- manager は `request_start_worker` の `extra_dirs` にフォルダーを書く。記録にあるものだけならそのまま起動し、無いものがあれば人の判断（あなた待ち）に回す。
- 無いフォルダー、データディレクトリ（トークン・規則ファイル）に重なるフォルダーは、添えることも、作業種別に登録することもできない。
- koya のマウントはコンテナを作るときにしか足せず、コンテナは「プロファイル × カレントディレクトリ」ごとに1つなので、追加のフォルダーがあるワーカーは専用のコンテナで動かす。データディレクトリの `spaces/<名前>-<ハッシュ>`（空のフォルダー）をカレントディレクトリにして koya run し、作業ディレクトリ（読み書き）と追加のフォルダー（`:ro`）を `-v` で渡す。Claude Code は tmux の `-c` で作業ディレクトリから起動する。
- コンテナの中のパスは koya の決まりに合わせる（Windows の `D:\a\b` は `/d/a/b`、ほかはそのまま）。ワーカーへの最初の指示に、見られるフォルダーのパスを書き足す。
- ワーカーが終わる（止める・終了する）と、専用のコンテナと `spaces` のフォルダーを片付ける。
- 確認: 2026-12-05、開発環境・実際のトークン。添えたフォルダーの NOTE.md の合言葉を、ワーカーが作業ディレクトリの README.md に書き足した。追加のフォルダーは読み取り専用でマウントされ、止めるとコンテナが消えた。

### 4.6.2 共通の指示と、作業種別の覚え書き（自己改善）

- **共通の指示**: 全作業種別のワーカーに当てはまる指示（CLAUDE.md にあたるもの）。設定の「共通の指示」で書き、データディレクトリの `common.md` に置く。manager には渡さない。
- **覚え書き**: 作業種別ごとに1つ。`memory/<作業種別の名前のハッシュ>.md` に置き、設定の作業種別の欄で見られ・直せる。
- ワーカーを起動するとき、役割・共通の指示・覚え書きをまとめた `prompt.md` を受け取り箱に書き、`--append-system-prompt-file` で渡す（作業ディレクトリの CLAUDE.md は変えない）。覚え書きは `memory.md` としても受け取り箱に置く。
- ワーカーは、報告の前に `memory.md` を書き足し・整理する（次の同じ種別の作業に役立つこと。結果そのもの・一度きりの事情・秘密は書かない）。
- ワーカーが終わる（止める・終了する）と、管理アプリが `memory.md` を取り込む。変わっていれば、前の版を `memory/history/` に残し、チャットに差分を出す。
  - 同じ種別のほかのワーカーが先に取り込んでいたら、上書きせず、このワーカーが足した行だけを後ろに足す。
  - 32KB を超えていたら取り込まず、チャットで知らせる。
- 確認: 2026-12-05、開発環境・実際のトークン。共通の指示（行末に「 (by banto)」を付ける）がワーカーの作業に効いた。ワーカーは手順・リポジトリの癖・確かめ方を覚え書きに書き、止めたときに取り込まれた。

### 4.7 規則ファイル

```yaml
patrol_minutes: 15            # 見回りの間隔
routes:                       # 配ってよい宛先（送り手 → 宛先）
  - { from: manager, to: "worker-*" }
  - { from: "worker-*", to: manager }
  - { from: manager, to: banto }   # 依頼
limits:
  max_workers: 4              # 同時に動かすワーカーの上限
  max_starts_per_day: 30      # 1日に起動してよい回数
manager:                      # manager
  profile: banto-manager
  # workdir を書かなければ、データディレクトリの manager-workdir（空のフォルダー）を使う
workers:                      # 作業種別。起動してよい組み合わせ
  - name: 開発                # 作業種別の名前。manager が頼みごとに合う種別を選ぶ
    profile: banto-dev        # koya のプロファイル（永続ホームが分かれる）
    workdirs:                 # ワーカーに渡してよい作業ディレクトリ
      - D:\workspace\git\myproject
    skip_permissions: true
```

作業種別（`workers`）とトークンは、管理アプリの「設定」の画面で編集できる。保存すると規則ファイルは決まった形で書き直され、人が書き足したコメントは消える。作業種別のプロファイルが koya に無ければ、管理アプリが `FROM localhost/koya/claude` の Dockerfile を置いて作る。
manager の作業ディレクトリにデータディレクトリそのものを渡さないのは、規則ファイルとトークンが manager から見えないようにするため。

### 4.8 かんばん

| 列 | 入るカード | 誰が動かすか |
|---|---|---|
| 受付 | 人の頼みごと、manager が拾った作業 | manager・人 |
| 手配中 | manager が作業を分け、起動を依頼したもの | manager |
| 作業中 | ワーカーが動いているもの | 管理アプリ |
| あなた待ち | 承認待ち、規則の範囲外の依頼、manager からの相談 | 管理アプリ |
| 確認 | ワーカーが終わり、manager がまとめた結果 | manager |
| 完了 | 人が確認して閉じたもの | 人だけ |

テーブルは `cards`（番号・題名・依頼元・列・担当・状況の一言・日時）と `card_events`（カードごとの履歴）。ほかに、セッション（`sessions`）・起動の回数（`starts`）・承認待ちの依頼（`approvals`）・記録（`log`）を同じ SQLite に持つ。人が画面から起票したカードは、manager の inbox にも `notice` で届ける。作業ディレクトリとブランチの欄は、まだ作っていない。

人の操作: 頼みごと（起票）、カードのドラッグでの移動、承認・却下、完了にする・差し戻す（「確認」の列）、画面を開く、セッションを止める。

### 4.9 manager

- 役割の指示文（`prompt.md`）を `--append-system-prompt-file` で渡す。書く内容: 自分は番頭であること、受け取り箱の使い方、依頼の出し方、かんばんの列の意味、人に聞くべきこと。
- 作業ディレクトリは読み取りだけで渡す（`--ro`）。
- 確認ありで動かす（manager は依頼を出すだけなので、止まる場面は少ない）。

### 4.10 アプリの起動と、異常終了したとき

アプリを起動すると、manager が動いていなければ自動で起動する（トークンが無ければ起動しない）。記録の上では動いていても tmux のセッションが無ければ、終了として扱ってから起動し直す。

アプリ（管理アプリ）が異常終了しても、作業は止まらない。

| もの | アプリが落ちている間 | 起動し直したとき |
|---|---|---|
| manager・ワーカー（コンテナと tmux） | docker の上で動き続ける。作業も続く | そのまま使う。manager は二重に起動しない |
| 送ったメッセージ・依頼（outbox） | ファイルとして溜まる。配られない | 溜まった順に配る |
| かんばん・セッション・承認待ち・チャット・記録（board.sqlite） | 書いた時点で保存済み | そのまま読む |
| 状態（status.json） | hook が書き続ける | 今の状態を読み直す |
| 規則ファイル・トークン | ファイルのまま | そのまま読む |
| 画面（ターミナル） | 閉じる。tmux のセッションは残る | 開き直せる |
| 配達係の覚え（呼びかけの回数・列を動かした時刻・見回りの時刻） | 失われる | 一から数え直す |

起動し直したときに起きうること:
- 覚えている状態が空になるので、「あなた待ち」のセッションは、もう一度通知され、manager にもう一度知らせが届く。
- 呼びかけの回数が0に戻るので、読まれていない未読に、さらに最大3回呼びかける。
- 見回りの時刻は、起動した時刻から数え直す。
- メッセージを inbox に置いた直後、archive へ移す前に落ちると、起動し直したときに同じメッセージをもう一度配る。
- 落ちている間にワーカーが終わっていれば、15秒ごとの確かめで終了として扱い、manager に知らせる。

### 4.11 自動アップデート

インストーラーを使わない exe の配布なので、Tauri の updater（インストーラーと署名の鍵が前提）は使わず、自前で入れ替える（`app/src-tauri/src/updater.rs`）。

1. 起動から20秒後と、その後6時間ごとに、`https://api.github.com/repos/<リポジトリ>/releases/latest` を見る（下書き・プレリリースは見ない）。
2. 今の版より新しければ、リリースの `SHA256SUMS` と `banto-windows-x64.zip` を取り（https だけ）、ハッシュを照らす。合わなければ使わない。
3. zip から `banto.exe` と `banto-mailbox` だけを取り出し、exe の隣の `.update/` に置き、最後に版を書く（これが準備できた印）。画面の上に「再起動して更新」を出す。
4. 押すか、次にアプリを起動したとき、動いている exe を `banto.exe.old` に名前を変え（Windows でも、動いている exe の名前は変えられる）、新しい exe と banto-mailbox を置き、新しい exe を起動して自分は終わる。新しい exe は起動時に `banto.exe.old` を消す。
5. 番頭とワーカーはコンテナで動き続けるので、入れ替えで作業は止まらない（4.10）。

入れ替えるのは、Windows で `banto.exe` という名前で動いているときだけ。ほかの環境では、新しい版があることだけを設定の「情報」に出す。

確認: 2026-12-05、Windows。0.2.0 の exe に、0.2.1 のリリースの情報（ローカルのファイル）を見せた。準備して帯を出し、起動し直すと 0.2.1 の exe に入れ替わった（ハッシュで確認）。

## 5. 開発環境と本番の違い

| 項目 | 開発（WSL2 の koya コンテナの中） | 本番（Windows） |
|---|---|---|
| 管理アプリ | Linux 版の Tauri。画面の確認は AI が仮想の画面で動かして撮る | Windows 版の Tauri |
| koya | Linux 版。DooD でホストの Docker を使う | Windows 版 |
| パス | `/mnt/d/workspace/...`（下の注意） | `D:\workspace\...`（koya が `/d/workspace/...` に変換してマウントする） |
| 疑似端末 | Linux の pty | ConPTY |

開発環境のパスの注意（2026-12-04 に確かめた）: 開発用のコンテナの中では D ドライブが `/d` に見えるが、Rancher Desktop の側では `/mnt/d` に見える。`/d/...` で koya を呼ぶと、Rancher Desktop の側の空のディレクトリがマウントされる。開発用のコンテナに `/mnt/d` → `/d` のリンクを作り（`sudo ln -s /d /mnt/d`）、`/mnt/d/...` から koya を呼ぶと同じ場所を指した。作業ディレクトリと、アプリのデータディレクトリ（受け取り箱）は、開発中は `/mnt/d/...` に置く。

## 6. 確かめたこと・未確認のこと

| 内容 | 結果 |
|---|---|
| 外から `docker exec … tmux -f /etc/koya/tmux.conf new-session -d` で作ったセッションに、`koya attach` でつなげるか | つながった。`koya ls` の SESSIONS にも出た（2026-12-04、開発環境、base プロファイル） |
| `docker exec … tmux send-keys` でセッションに打ち込めるか | 打ち込めた（同上） |
| 開発環境で koya を呼んだとき、渡したパスが同じ場所を指すか | `/d/...` では指さない。`/mnt/d/...` なら指す（上の注意） |
| 開発環境で koya を呼んだとき、渡したパスが同じ場所を指すか（アプリから） | `PWD` を渡さないと `/d/...` になる。渡せば `/mnt/d/...` を指した（4.6） |
| 管理アプリの「manager を起動」で、koya のコンテナと tmux のセッションができ、Claude Code が起動するか | 起動した。`/banto`・`/banto-bin`（読み取りだけ）・作業ディレクトリ（読み取りだけ）がマウントされた（2026-12-04、開発環境） |
| 管理アプリのターミナル画面に Claude Code の画面が出て、キー入力が届くか | 出た。下矢印で選択が動いた（同上） |
| コンテナの中で banto-mailbox の MCP と hook が動くか | 動いた（initialize・read_inbox の応答、Stop で status.json に idle）（同上） |
| 新しいプロファイルの永続ホームで、初回の確認を出さずに起動できるか | 起動した。prepare の後、テーマ・信頼の確認は出ず、入力欄まで進んだ。確認なしでは、受け取り箱の settings.json の `skipDangerousModePermissionPrompt` で警告も出なかった（2026-12-05、開発環境、無効なトークンで確認） |
| トークンがセッションに届くか | 届いた。無効なトークンで 401 になり、コンテナの中の claude の環境変数に入っていた（同上） |
| 有効なトークンでの通しの流れ（頼みごと → manager → ワーカーの起動 → 報告 → 確認） | 動いた。頼みごと「README.md に1行追加」→ manager が worker-1 の起動を依頼 → worker-1 が追記して報告 → manager がカードを確認へ動かし worker-1 を止めた → 人が完了にした。約40秒（2026-12-05、開発環境） |
| manager が、起動してよいプロファイルと作業ディレクトリを知る方法 | かんばんの写し（board.json）の `allowed` に、規則ファイルの `workers` と上限・今の数を載せた。manager は read_board で確かめてから依頼した（2026-12-05、開発環境。直す前は推測で依頼していた） |
| 起動直後のワーカーに「受け取り箱を確認して」が2回入る | 直した。起動してから、起動の引数の指示を処理し始めるまで（最長60秒）は呼びかけない。直した後は1回だけ入った（同上） |
| manager の列の変更が、管理アプリの変更より後に届く（起動を依頼してすぐ「手配中」にしたが、先に起動が済んで「作業中」になっていた） | 直した。管理アプリか人が列を動かした後に届いた、それより前に書かれた manager の列の変更は反映せず、manager に知らせる（状況の一言は反映する）。直した後は「作業中」のままになり、manager も知らせを読んで了解した（同上） |
| hook の Notification が、確認なしのワーカーでどの場面で出るか | 未確認。上と一緒に試す |
| Windows で `docker exec`・`koya attach`・ConPTY が同じように動くか | 未確認。本番の環境で試す |
| Windows 向けの配布物に、Linux 用の banto-mailbox を同梱する方法 | 未実装。今は環境変数 `BANTO_MAILBOX_BIN` で場所を渡す |
