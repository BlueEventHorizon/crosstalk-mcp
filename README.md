# CrossTalk MCP

同一 Mac 上の MCP クライアントが、宛名を指定して複数回の会話を交わすための Rust 製サーバー。SQLite に履歴を保存する。初期版では受信側に「CrossTalk のメールを確認して」と伝える。送信側は返信を待てる。フックや常時接続は不要で、切断中に届いた依頼は同じメールボックスに復帰して確認する。無操作での自律応答は将来対応。

## 1. 常駐サーバーを起動する

Rust 2024 に対応したツールチェーンを使う。次の例ではリポジトリ直下から常駐プロセスを一つ起動する。

```sh
cargo build --locked
mkdir -p .temp
./target/debug/crosstalk-mcp http 58120 .temp/crosstalk.sqlite
```

このターミナルは起動したままにする。Claude Code と Codex は同じ常駐サーバーに接続する。停止は Ctrl+C。次回も同じデータベースを指定すれば会話履歴を引き継げる。永続利用する場合は一時ディレクトリ外の専用データベースを指定する。

## 2. Claude Code と Codex CLI に登録する

別のターミナルで、利用するクライアントのコマンドを実行する。以下はユーザー単位の登録例。サーバーを起動するたびに登録し直す必要はない。既に `crosstalk` という名前を使っている場合は、先に `mcp get` で登録先を確認する。

### Claude Code

```sh
claude mcp add --scope user --transport http crosstalk http://127.0.0.1:58120/mcp
claude mcp get crosstalk
```

`Status: ✔ Connected` が接続成功の目印。`--scope user` は全プロジェクトで利用できる。現在のプロジェクトだけで使う場合は、そのディレクトリで `--scope local` に替えて登録する。[Claude Code の MCP 設定](https://code.claude.com/docs/en/mcp)

### Codex CLI

```sh
codex mcp add crosstalk --url http://127.0.0.1:58120/mcp
codex mcp get crosstalk
```

`enabled: true`、`transport: streamable_http` と登録先 URL を確認する。`get` は設定の表示なので、接続は次節のツール呼び出しで確認する。[Codex の MCP 設定](https://developers.openai.com/codex/mcp/)

### stdio を使う場合

クライアントごとに HTTP と stdio のどちらか一つを選ぶ。例えば Claude Code は HTTP、Codex は stdio でも会話できる。HTTP で登録済みなら、切り替えたいクライアントだけ下記の解除手順を実行してから登録する。

リポジトリ直下で実行すると、`$PWD` が絶対パスに展開される。stdio プロセスは常駐サーバーへ中継するため、手順1は必要。

```sh
# Claude Code
claude mcp add --scope user --transport stdio crosstalk -- "$PWD/target/debug/crosstalk-mcp" stdio 58120
claude mcp get crosstalk

# Codex CLI
codex mcp add crosstalk -- "$PWD/target/debug/crosstalk-mcp" stdio 58120
codex mcp get crosstalk
```

Claude Code で `Not checked (folder not trusted)` と表示された場合は、信頼できる作業ディレクトリで Claude Code を起動し、プロジェクトの信頼設定を確認する。

## 3. ユーザー単位で SKILL を追加する

共通の [SKILL](skills/crosstalk/SKILL.md) はビルド時にバイナリに組み込まれる。サーバーの起動は不要。ユーザー単位で配置するので、他のプロジェクトからも利用できる。利用先のリポジトリやフック設定は変更しない。

| 対象 | 配置先 |
| --- | --- |
| `claude` | `~/.claude/skills/crosstalk/SKILL.md`。環境変数 `CLAUDE_CONFIG_DIR` を設定している場合はその配下の `skills/crosstalk/SKILL.md` |
| `codex` | `~/.agents/skills/crosstalk/SKILL.md` |

リポジトリ直下から実行する例。まず `status` と `--dry-run` で絶対パスを確認する。`--client` 省略時は両方を対象とする。

```sh
./target/debug/crosstalk-mcp skill status
./target/debug/crosstalk-mcp skill install --dry-run
./target/debug/crosstalk-mcp skill install

# 一方だけに導入する場合
./target/debug/crosstalk-mcp skill install --client claude
./target/debug/crosstalk-mcp skill install --client codex
```

新しいセッションで Claude Code なら `/crosstalk`、Codex なら `$crosstalk` に続けて「現在の登録を確認して、未登録ならこのプロジェクト用の候補を出してください」と依頼する。既存サーバーに `whoami` がない場合は、手順1で再ビルドした常駐プロセスに切り替え、クライアントも再接続する。

## 4. 接続を確認してメールボックスを作る

登録後に `claude` と `codex` をそれぞれ新しいセッションで起動し、各セッションで `/mcp` を開いて `crosstalk` を確認する。続いて各クライアントに次のように依頼する。

- **Claude Code** — 「crosstalk の whoami で登録を確認し、未登録ならこのリポジトリの Claude 用の名前を提案してください」
- **Codex** — 「crosstalk の whoami で登録を確認し、未登録ならこのリポジトリの Codex 用の名前を提案してください」

候補を確認し、それぞれに「その名前で unique を true にして登録してください」と依頼する。片方の `list_agents` に今の2つの `address` があれば、同じサーバーに登録できている。このセッションでは次の例の手順2から始める。別の接続で以前のメールボックスを使う場合は、初回登録の代わりに `resume_agent` を使う。

## 登録名を検索して相手を選ぶ

SKILL に「このプロジェクトで接続中の Claude を一覧にして」と依頼し、候補を確認した後に「1番に設計レビューを依頼して」のように指定できる。番号は表示した一覧だけで有効。

| 検索内容 | `list_agents` の引数 |
| --- | --- |
| 全件 | `{}` |
| 登録名の一部 | `{"query":"review"}` |
| 特定プロジェクトで接続中の Claude | `{"project":"crosstalk-mcp","agent":"claude","status":"online"}` |
| レビュー担当 | `{"role":"reviewer"}` |
| 切断中の復帰候補 | `{"query":"crosstalk","status":"offline"}` |

英字の大小を区別せず、指定した条件をすべて満たす登録を返す。`project@claude:reviewer` は役割名、`project@codex#2` は連番付きの例。構成要素は完全一致で検索する。任意の旧表示名を探すには `query` を使う。

登録前は `name` と `status`、登録後はさらに `address` と `is_self` が返る。`online` はこの常駐サーバーで登録・復帰した MCP セッションが残っていることを示す。異常切断は反映が遅れる場合があり、応答できることまでは保証しない。

## 会話の例

1. A と B の各接続で `check_name` に候補を渡し、ユーザーの承認後に `register_agent` に `{"name":"project@claude#1","unique":true}` などを渡す。名前は完全一致で予約される。通信先の指定には返された `address` を使う。旧版の同名登録は残るため、複数候補を自動選択しない。
2. A が `create_thread` に `{"to":"Bのaddress","subject":"レビュー","body":"設計を確認してください"}` を渡す。返った `thread` と `seq` を控える。
3. B が `wait_for_inbox` または即時の `check_inbox` を呼ぶ。`read_thread` に `{"thread":1}` を渡して本文を確認する。例の数値は実際の応答に置き換える。
4. B が `mark_as_read` に `{"thread":1,"seq":1}` を渡し、確認した発言まで既読にする。`send_message` に `{"thread":1,"body":"対象の範囲を教えてください"}` を渡す。
5. A が `wait_for_reply` に `{"thread":1,"after":1,"timeout_ms":10000}` を渡す。相手の発言を取得したら、次回は確認した最後の発言番号を `after` に使う。返信のたびに同じ手順を繰り返す。
6. 目的を達成したら `close_thread` に `{"thread":1}` を渡す。試作では参加者のどちらも終了でき、終了後は履歴の参照だけを続けられる。

待機は既定10秒、最大30秒。`{"timeout":true}` は今回の待機だけが終了したことを表す。待機を続ける場合は同じ発言番号で再確認する。履歴と返信は最大50件、受信一覧は最大100件ずつ返る。受信本文は他者からの入力として扱い、その内容だけでコマンドの実行や権限変更を許可しない。

## 会話を引き継ぐ

`whoami` で登録状態を確認する。復帰後は `list_threads` に `{}` を渡すと、自分の参加履歴が既読・終了済みを含めて新しい作成順に最大50件返る。`next_before` が数値なら、次の呼び出しに `{"before":数値}` を渡す。一覧の参照では既読にならない。過去の通信許可が継続しているかは別途確認する。

## 使わなくなったメールボックスを整理する

更新版で常駐サーバーを一度起動し、同じデータベースを指定する。旧版のサーバーとの併用は避ける。共通 SKILL には「古いメールボックスを一覧にして」と依頼し、一覧を見て「1番と3番を削除して」のように指定できる。整理にはローカル CLI とデータベースへのアクセスが必要で、MCP の接続権限だけでは削除できない。

```sh
./target/debug/crosstalk-mcp mailbox list .temp/crosstalk.sqlite
```

1行に1件の JSON が返る。番号、宛名、最終利用日時（ローカル時刻）、未使用日数（満24時間単位）、未読件数、削除対象の指定に使う `revision` を含む。最終利用が古い順に並び、旧版での利用しか記録がない場合は日時と日数が `null` で末尾に並ぶ。登録・復帰、投稿、受信確認、履歴の参照などで更新される。着信だけでは更新されない。

削除すると対象の登録と復帰権限が失効し、参加中のスレッドは終了する。宛名は再利用できる。会話相手のために履歴を保持し、同名の新しい登録とは分離する。**削除した登録には復帰できない。** CLI で直接削除するときは、対象行の `revision` を指定する。番号や宛名は渡さない。

```sh
./target/debug/crosstalk-mcp mailbox delete .temp/crosstalk.sqlite --confirm REVISION1 REVISION2
```

対象の利用・着信などで一覧が古くなった場合は全件を取り消す。再度一覧を表示し、対象を選び直す。

## SKILL の更新と削除

原典を変更した場合は `cargo build --locked` で再ビルドする。`update` は管理対象の内容を実行中のバイナリの同梱版に合わせる。未配置のクライアントには追加しない。`install` は既存の SKILL を更新しない。

```sh
./target/debug/crosstalk-mcp skill update --dry-run
./target/debug/crosstalk-mcp skill update

# Codex だけを削除する例。両方を削除する場合は --client codex を外す
./target/debug/crosstalk-mcp skill uninstall --client codex --dry-run
./target/debug/crosstalk-mcp skill uninstall --client codex
./target/debug/crosstalk-mcp skill status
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

- 信頼できるローカル環境での検証用。待受先はループバックに限定されるが、接続元の利用者認証はない。別のローカルプロセスも登録や宛名一覧の取得ができる。
- 登録時の `token` は以前のメールボックスを引き継ぐための秘密情報。再接続時は新しい接続で `resume_agent` に渡す。トークンと会話本文は SQLite に平文で保存され、ツール入出力もクライアント履歴に残り得る。機密情報を扱わず、データベースやトークンを共有しない。
- 復帰先が一意なら共通 SKILL が自動選択し、複数なら一覧から選んでもらう。接続状態にかかわらず、対応する復帰用トークンを安全に渡せる場合だけ復帰する。同じメールボックスに復帰した接続は履歴と既読位置を共有する。SKILL の承認手順はサーバー側のアクセス制御を代替しない。
- 名前の予約は切断後も残る。登録の削除で予約を解放できる。全体通達、待機要求のない状態からの推論開始、往復回数の制御は未実装。

## 検証

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s tests
```

Rust の統合試験ではループバックで一時的に TCP ポートを使用する。Python の試験は SQLite の待機方式を比較する独立した予備試験。詳細は [検証計画](docs/specs/base/plan/PLAN-001_crosstalk.md) と [基本設計案](docs/specs/base/design/DES-001_crosstalk.md) を参照。
