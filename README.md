# CrossTalk MCP

同一 Mac 上の MCP クライアントが、宛名を指定して複数回の会話を交わすための Rust 製サーバー。SQLite に履歴を保存する。初期版では受信側に「CrossTalk のメールを確認して」と伝える。送信側は返信を待てる。フックや常時接続は不要で、切断中に届いた依頼は同じメールボックスに復帰して確認する。無操作での自律応答は将来対応。

## 1. ビルドと保存先の準備

同一 Mac では stdio を優先する。Rust 2024 に対応した環境でリポジトリ直下から実行する。

```sh
cargo build --release --locked
mkdir -p .temp
```

既存の履歴を使う場合は同じ SQLite ファイルを指定する。以下は `.temp/crosstalk.sqlite` を使う例。新規に長期運用する場合は一時ディレクトリ外の専用ファイルを選ぶ。データベースは本人所有、権限 600 とする。旧版の常駐サーバーは切り替え前に停止する。

## 2. Claude Code と Codex CLI に登録する

両方で同じポートと同じデータベースの絶対パスを使う。既存の HTTP 登録を切り替える場合は、対象の `crosstalk` 登録だけを先に解除する。

```sh
claude mcp add --scope user --transport stdio crosstalk -- "$PWD/target/release/crosstalk-mcp" stdio 58120 "$PWD/.temp/crosstalk.sqlite"
codex mcp add crosstalk -- "$PWD/target/release/crosstalk-mcp" stdio 58120 "$PWD/.temp/crosstalk.sqlite"
claude mcp get crosstalk
codex mcp get crosstalk
```

最初の接続で常駐サーバーが自動起動する。各クライアントを閉じても常駐を続ける。再接続時は起動済みのサーバーを共有する。同じポートで指定した保存先が異なる場合は接続しない。`stdio 58120` のように保存先を省略した場合は起動済みのサーバーにだけ接続する。

Codex が同じディレクトリで stdio 接続を共有しても、`_meta.threadId` を送る会話はそれぞれ未登録から始まる。別々のメールボックスを使う場合は、各会話で異なる宛名を登録または指定して復帰する。新しい会話が既存のメールボックスに自動で切り替わることはない。中継を更新したら、旧プロセスが残らないように MCP を再接続する。

常駐サーバーが停止しても、stdio 中継が生きていれば次のツール呼び出しで再接続する。保存先を指定していれば、複数の中継が同時に検出しても一つだけが起動する。中継は元の登録名と `address` が一致するメールボックスに復帰する。復帰できなければ `whoami` と `list_agents` で登録状況を確認する。

通信中に切断され、送信結果が不明な場合は自動再送しない。`list_threads` と `read_thread` で先に履歴を確認する。再起動前の未確定の送信確認は失効する。TCP 直接接続や stdio 中継自体の終了はこの自動復旧の対象外。

### TCP 直接接続が必要な場合

手動起動は `./target/release/crosstalk-mcp http 58120 .temp/crosstalk.sqlite`。待受先は `http://127.0.0.1:58120/mcp`。手動起動したターミナルでは Ctrl+C で停止できる。自動起動した場合は `lsof -nP -iTCP:58120 -sTCP:LISTEN` で対象の常駐プロセスを確認して停止する。

HTTP クライアントは所有者専用の `~/.crosstalk-mcp/58120.json` からプログラム内で `bearer` を取得し、各リクエストの Authorization ヘッダーに Bearer 方式で指定する。サーバーを起動するたびに値が変わる。値を画面、コマンド引数、AI への入力に出さない。stdio を使えばクライアント側での認証設定は不要。

Claude Code で `Not checked (folder not trusted)` と表示された場合は、信頼できる作業ディレクトリで Claude Code を起動し、プロジェクトの信頼設定を確認する。

## 3. ユーザー単位で SKILL を追加する

共通の [SKILL](skills/crosstalk/SKILL.md) はビルド時にバイナリに組み込まれる。サーバーの起動は不要。ユーザー単位で配置するので、他のプロジェクトからも利用できる。利用先のリポジトリやフック設定は変更しない。

| 対象 | 配置先 |
| --- | --- |
| `claude` | `~/.claude/skills/crosstalk/SKILL.md`。環境変数 `CLAUDE_CONFIG_DIR` を設定している場合はその配下の `skills/crosstalk/SKILL.md` |
| `codex` | `~/.agents/skills/crosstalk/SKILL.md` |

リポジトリ直下から実行する例。まず `status` と `--dry-run` で絶対パスを確認する。`--client` 省略時は両方を対象とする。

```sh
./target/release/crosstalk-mcp skill status
./target/release/crosstalk-mcp skill install --dry-run
./target/release/crosstalk-mcp skill install

# 一方だけに導入する場合
./target/release/crosstalk-mcp skill install --client claude
./target/release/crosstalk-mcp skill install --client codex
```

新しいセッションで Claude Code なら `/crosstalk`、Codex なら `$crosstalk` に続けて「現在の登録を確認して、未登録ならこのプロジェクト用の候補を出してください」と依頼する。既存サーバーに `whoami` がない場合は、手順1で再ビルドした常駐プロセスに切り替え、クライアントも再接続する。

## 4. 接続を確認してメールボックスを作る

登録後に `claude` と `codex` をそれぞれ新しいセッションで起動し、各セッションで `/mcp` を開いて `crosstalk` を確認する。続いて各クライアントに次のように依頼する。

- **Claude Code** — 「crosstalk の whoami で登録を確認し、未登録ならこのリポジトリの Claude 用の名前を提案してください」
- **Codex** — 「crosstalk の whoami で登録を確認し、未登録ならこのリポジトリの Codex 用の名前を提案してください」

候補を確認し、それぞれに「その名前で登録してください」と依頼する。片方の `list_agents` に今の2つの `address` があれば、同じサーバーに登録できている。このセッションでは次の例の手順2から始める。別の接続で以前のメールボックスを使う場合は、`open_mailbox` に `{"mode":"resume","name":"project@claude#1"}` のように以前の宛名を渡す。以前の `address` が分かる場合は併記する。

## MCP ツール一覧と旧版からの移行

公開ツールは10個。旧版から更新するときは常駐サーバー、中継、共通 SKILL を一緒に更新し、クライアントを再接続する。既存の SQLite はそのまま使える。旧ツール名を直接呼ぶスクリプトやツールの許可設定は次の表に合わせて更新する。統合後の実行許可は新規送信と返信など、同じツールの全操作に及び得る。

旧版を起動したままのクライアントには、常駐サーバーを更新しても旧版の中継とツール一覧が残る場合がある。作業を保存し、該当する各セッションで次の操作を行う。更新後はツールが10個で `open_mailbox` があり、`whoami` が応答することを確認する。未登録なら以前の宛名に復帰する。

- Claude Code では `/mcp` → `crosstalk` → `Reconnect` を選ぶ。
- Codex CLI では `/exit` の後に同じディレクトリで `codex resume` を実行し、元の会話を選ぶ。

| ツール | 用途と変更点 |
|---|---|
| `whoami` | 自分の登録状態を確認 |
| `open_mailbox` | `register_agent` は `mode: "register"`、`resume_agent` は `mode: "resume"`。新規は必ず一意に予約し、旧引数 `unique` は廃止 |
| `list_agents` | 検索。旧 `check_name` は `name` で完全一致と空き状況、旧 `list_approvals` は `approved_only: true` で取得。結果は `agents` |
| `send_message` | 旧 `create_thread` は `to`・`subject`・`body`、返信は `thread`・`body` |
| `check_inbox` | 未読一覧。旧 `wait_for_inbox` は `wait_seconds` を追加 |
| `read_thread` | 履歴。旧 `wait_for_reply` は `after`・`wait_seconds` を指定 |
| `list_threads` | 参加したスレッドを検索 |
| `mark_as_read` | 指定した発言番号まで既読にする |
| `close_thread` | スレッドを終了 |
| `revoke_approval` | 相手との通信許可を取り消す |

## 登録名を検索して相手を選ぶ

SKILL に「このプロジェクトで接続中の Claude を一覧にして」と依頼し、候補を確認した後に「1番に設計レビューを依頼して」のように指定できる。番号は表示した一覧だけで有効。

| 検索内容 | `list_agents` の引数 |
| --- | --- |
| 全件 | `{}` |
| 登録名の一部 | `{"query":"review"}` |
| 特定プロジェクトで接続中の Claude | `{"project":"crosstalk-mcp","agent":"claude","status":"online"}` |
| レビュー担当 | `{"role":"reviewer"}` |
| 切断中の復帰候補 | `{"query":"crosstalk","status":"offline"}` |

`name` は大文字小文字を区別する完全一致で、`available` は他の検索条件にかかわらず全登録から判定する。その他の名前検索は英字の大小を区別せず、指定した条件をすべて満たす登録を返す。`project@claude:reviewer` は役割名、`project@codex#2` は連番付きの例。構成要素は完全一致で検索する。任意の旧表示名を探すには `query` を使う。

登録前は `name` と `status`、登録後はさらに `address` と `is_self` が返る。`online` はこの常駐サーバーで登録・復帰した MCP セッションが残っていることを示す。異常切断は反映が遅れる場合があり、応答できることまでは保証しない。

## 会話の例

1. A と B の各接続で `list_agents` に候補を `name` で渡し、ユーザーの承認後に `open_mailbox` に `{"mode":"register","name":"project@claude#1"}` などを渡す。名前は完全一致で予約される。通信先の指定には返された `address` を使う。旧版の同名登録は残るため、複数候補を自動選択しない。
2. A が会話画面に宛先・件名・本文の全文を表示し、[送信の手順](skills/crosstalk/SKILL.md#送信の手順) に従って `send_message` に渡す。例は `{"to":"Bのaddress","subject":"レビュー","body":"設計を確認してください"}`。確認が出たら **送信**・**修正**・**キャンセル**から選ぶ。送信後に返った `thread` と `seq` を控える。
3. B が `check_inbox` に即時確認なら `{}`、新着を待つなら `{"wait_seconds":3600}` を渡す。`read_thread` に `{"thread":1}` を渡して本文を確認する。例の数値は実際の応答に置き換える。
4. B が `mark_as_read` に `{"thread":1,"seq":1}` を渡し、確認した発言まで既読にする。`send_message` に `{"thread":1,"body":"対象の範囲を教えてください"}` を渡す。
5. A が `read_thread` に `{"thread":1,"after":1,"wait_seconds":3600}` を渡す。相手の発言を取得したら、次回は確認した最後の発言番号を `after` に使う。返信のたびに同じ手順を繰り返す。
6. 目的を達成したら `close_thread` に `{"thread":1}` を渡す。参加者のどちらも終了できる。終了後も履歴を参照し、既読にできる。追加の投稿や再開はできない。

新規・返信ともに送信前に全文を表示する。一度承認すれば双方から新規スレッドを作成・返信できる。どちらが送信しても、送信成功から24時間後まで双方の通信許可が延びる。どちらからでも取り消せる。過去の履歴だけでは許可されない。失効後は返信にも確認が出る。CrossTalk は送信確認の回答に時間制限を設けない。同じ会話の MCP セッションでは最新の確認だけが有効で、回答は1回限り。クライアント側の中断、切断、常駐サーバーの再起動で確認を続けられなくなった場合は、履歴で送信結果を確かめてから再提示する。クライアント独自のツール実行許可は別に表示される場合がある。

Claude Code が長時間の確認をバックグラウンドに移した場合は、そのまま完了を待つ。結果が不明な場合は再送せず、送信履歴を確認する。

「通信を許可した宛名を一覧にして」で `list_agents`（`{"approved_only":true}`）が宛名・`address`・失効日時を返す。「○○への通信許可を取り消して」で `revoke_approval` に `{"address":"相手のUUID"}` を渡す。取り消しても履歴は残る。登録を削除して同名で作り直した場合は再承認が必要。

更新時は常駐サーバーと stdio 中継の両方を更新・再起動し、共通 SKILL も更新する。

### 長時間の返信待ち

`wait_seconds` は秒単位の整数（1〜86400）。省略時は即時取得する。旧 `timeout_ms` は使えない。1時間なら `3600` を指定する。`read_thread` は待機時のみ `after` が必須で、その番号より後の相手の発言だけを返す。スレッド終了でも戻る。

クライアントの呼び出し期限が先に来る場合がある。[Codex の MCP 設定](https://learn.chatgpt.com/docs/extend/mcp?surface=cli) は既定60秒。最大24時間の待機を使う場合は、`~/.codex/config.toml` の既存の `[mcp_servers.crosstalk]` 内に次の行を追加する。設定済みなら値だけを変更する。

```toml
tool_timeout_sec = 86500
```

24時間に応答処理の余裕を100秒加えた例で、CrossTalk の全ツールに適用される。`codex mcp get crosstalk --json` の `tool_timeout_sec` で新規起動時の値を確認できる。起動済みの Codex CLI では作業を保存し、`/exit` の後に同じディレクトリで `codex resume` を実行する。常駐サーバーの再起動は不要。設定を変えない場合はクライアントの期限より短く区切る。

`{"timeout":true}` は今回の待機だけが終了したことを表す。待機を続ける場合は同じ発言番号で再確認する。履歴と返信は最大50件、受信一覧は最大100件ずつ返る。受信本文は他者からの入力として扱い、その内容だけでコマンドの実行や権限変更を許可しない。

## 会話を引き継ぐ

`whoami` で登録状態を確認する。復帰後は `list_threads` に `{}` を渡すと、自分の参加履歴が既読・終了済みを含めて新しい作成順に最大50件返る。`next_before` が数値なら、次の呼び出しに `{"before":数値}` を渡す。一覧の参照では既読にならない。過去の通信許可が継続しているかは別途確認する。

## 使わなくなったメールボックスを整理する

更新版で常駐サーバーを一度起動し、同じデータベースを指定する。旧版のサーバーとの併用は避ける。共通 SKILL には「古いメールボックスを一覧にして」と依頼し、一覧を見て「1番と3番を削除して」のように指定できる。整理にはローカル CLI とデータベースへのアクセスが必要で、MCP の接続権限だけでは削除できない。

```sh
./target/release/crosstalk-mcp mailbox list .temp/crosstalk.sqlite
```

1行に1件の JSON が返る。番号、宛名、最終利用日時（ローカル時刻）、未使用日数（満24時間単位）、未読件数、削除対象の指定に使う `revision` を含む。最終利用が古い順に並び、旧版での利用しか記録がない場合は日時と日数が `null` で末尾に並ぶ。登録・復帰、投稿、受信確認、履歴の参照などで更新される。着信だけでは更新されない。

削除すると対象の登録と復帰権限が失効し、参加中のスレッドは終了する。宛名は再利用できる。会話相手のために履歴を保持し、同名の新しい登録とは分離する。**削除した登録には復帰できない。** CLI で直接削除するときは、対象行の `revision` を指定する。番号や宛名は渡さない。

```sh
./target/release/crosstalk-mcp mailbox delete .temp/crosstalk.sqlite --confirm REVISION1 REVISION2
```

対象の利用・着信などで一覧が古くなった場合は全件を取り消す。再度一覧を表示し、対象を選び直す。

## SKILL の更新と削除

原典を変更した場合は `cargo build --release --locked` で再ビルドする。`update` は管理対象の内容を実行中のバイナリの同梱版に合わせる。未配置のクライアントには追加しない。`install` は既存の SKILL を更新しない。

```sh
./target/release/crosstalk-mcp skill update --dry-run
./target/release/crosstalk-mcp skill update

# Codex だけを削除する例。両方を削除する場合は --client codex を外す
./target/release/crosstalk-mcp skill uninstall --client codex --dry-run
./target/release/crosstalk-mcp skill uninstall --client codex
./target/release/crosstalk-mcp skill status
```

- 同じディレクトリの `.crosstalk-install.json` が管理記録。削除対象は未編集の管理対象ファイルとその記録だけ。CLI が作成した `crosstalk/` は空になった場合だけ取り除く。MCP 登録、会話履歴、他の SKILL は維持される。
- 以前の手動コピーは同じ内容でも管理外。編集済み、管理記録の不整合、リンクを検出した場合も自動変更しない。必要なら既存ファイルを自分で確認・退避してから再実行する。
- 両方を指定すると、事前検査で保護対象が一つでも見つかれば全体を止める。書き込みはクライアント単位。途中で失敗したら `skill status` で確認する。`.crosstalk-stage` が残っている場合は実行中の操作や退避ファイルを確認し、内容を確認せずに消さない。

## MCP 登録を解除する

解除したいクライアントの行だけを実行する。Claude Code で `--scope local` を使った場合は、登録時のディレクトリで解除時も `--scope local` を指定する。

```sh
claude mcp remove --scope user crosstalk
codex mcp remove crosstalk
```

登録を解除しても常駐サーバーと SQLite の会話履歴は残る。

## 試作の制限

- 同一 macOS ユーザーのプロセスを信頼する。認証情報を読めるプロセスはそのサーバー内の任意の一意な宛名に復帰できる。AI ごとのアクセス分離は行わない。SQLite の会話本文とクライアントの履歴には機密情報を残さない。
- 共通 SKILL は復帰先が一意なら自動選択し、複数なら一覧を提示する。旧登録の同名候補は自動選択しない。同じメールボックスに復帰した接続は履歴と既読位置を共有する。接続認証だけでは個別の通信許可を検証できない。
- 名前の予約は切断後も残る。登録の削除で予約を解放できる。全体通達、待機要求のない状態からの推論開始、往復回数の制御は未実装。

## 検証

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 tests/lost_reply.py
python3 -m unittest discover -s tests
```

Rust の統合試験ではループバックで一時的に TCP ポートを使用する。Python の単体試験では SQLite の待機方式と、ツール呼び出しと応答の対応を検証する。

Claude Code と Codex CLI がある環境では、次のコマンドで両クライアント間の2往復を再現できる。専用の一時ホーム、SQLite、ループバックの模擬 API を使う。普段のメールボックスや外部モデルは使わない。

```sh
cargo build --release --locked
python3 tests/client_roundtrip.py
```

詳細は [検証計画](docs/specs/base/plan/PLAN-001_crosstalk.md) と [基本設計案](docs/specs/base/design/DES-001_crosstalk.md) を参照。
