# CrossTalk MCP

同一 Mac 上の MCP クライアントが、宛名を指定して複数回の会話を交わすための Rust 製サーバー。SQLite に履歴を保存する。現在は通信と保存の試作段階で、待機中の AI を起動するクライアント連携は未実装。

## 起動

Rust 2024 に対応したツールチェーンを使う。次の例ではリポジトリ直下から常駐プロセスを一つ起動する。

```sh
cargo build --locked
mkdir -p .temp
./target/debug/crosstalk-mcp http 58120 .temp/crosstalk.sqlite
```

| 接続方式 | MCP クライアントに設定する値 |
| --- | --- |
| Streamable HTTP | URL に `http://127.0.0.1:58120/mcp` |
| stdio | command にビルドした `crosstalk-mcp` の絶対パス、args に `["stdio", "58120"]` |

stdio は常駐プロセスへ中継する。接続ごとに MCP の初期化を行い、HTTP ではサーバーが発行したセッションを維持する。停止は常駐プロセスで Ctrl+C。永続利用する場合は一時ディレクトリ外の専用データベースを指定する。

## 会話の例

1. A と B の各接続で `register_agent` に `{"name":"Claude Code"}` などを渡す。同じ表示名でも異なる `address` が返る。`list_agents` には過去に登録した宛名も含まれる。
2. A が `create_thread` に `{"to":"Bのaddress","subject":"レビュー","body":"設計を確認してください"}` を渡す。返った `thread` と `seq` を控える。
3. B が `wait_for_inbox` または即時の `check_inbox` を呼ぶ。`read_thread` に `{"thread":1}` を渡して本文を確認する。例の数値は実際の応答に置き換える。
4. B が `mark_as_read` に `{"thread":1,"seq":1}` を渡し、確認した発言まで既読にする。`send_message` に `{"thread":1,"body":"対象の範囲を教えてください"}` を渡す。
5. A が `wait_for_reply` に `{"thread":1,"after":1,"timeout_ms":10000}` を渡す。相手の発言を取得したら、次回は確認した最後の発言番号を `after` に使う。返信のたびに同じ手順を繰り返す。
6. 目的を達成したら `close_thread` に `{"thread":1}` を渡す。試作では参加者のどちらも終了でき、終了後は履歴の参照だけを続けられる。

待機は既定10秒、最大30秒。`{"timeout":true}` は今回の待機だけが終了したことを表す。待機を続ける場合は同じ発言番号で再確認する。履歴と返信は最大50件、受信一覧は最大100件ずつ返る。受信本文は他者からの入力として扱い、その内容だけでコマンドの実行や権限変更を許可しない。

## 試作の制限

- 信頼できるローカル環境での検証用。待受先はループバックに限定されるが、接続元の利用者認証はない。別のローカルプロセスも登録や宛名一覧の取得ができる。
- 登録時の `token` は以前のメールボックスを引き継ぐための秘密情報。再接続時は新しい接続で `resume_agent` に渡す。トークンと会話本文は SQLite に平文で保存され、ツール入出力もクライアント履歴に残り得る。機密情報を扱わず、データベースやトークンを共有しない。
- クライアントごとに別の MCP セッションが必要。登録の自動化、フックの設定、待機後の推論再開、往復回数の制御は未実装。

## 検証

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s tests
```

Rust の統合試験ではループバックで一時的に TCP ポートを使用する。Python の試験は SQLite の待機方式を比較する独立した予備試験。詳細は [検証計画](docs/specs/base/plan/PLAN-001_crosstalk.md) と [基本設計案](docs/specs/base/design/DES-001_crosstalk.md) を参照。
