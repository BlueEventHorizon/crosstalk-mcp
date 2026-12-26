# CrossTalk MCP の文書管理

配置と索引範囲は [.doc_structure.yaml](../../.doc_structure.yaml) に従う。仕様は機能ごとにまとめ、複数の文書で同じ内容を扱う場合は、定義を一か所に置き、そこへリンクする。

## 何をどこに書くか

| 場所 | 記載する内容 | CrossTalk MCP での例 |
| --- | --- | --- |
| `docs/rules/` | 機能をまたぐ規則や共通の定義 | [用語表記](terminology.md)、[用語集](glossary.md)、[レビュー](review.md)、[エラー処理](errors.md) |
| `docs/specs/<機能>/requirement/` | 利用者が必要とする結果、制約、受け入れ条件 | [基本要件](../specs/base/requirement/APP-001_crosstalk.md) の REQ-06 でユーザーの追加入力なしに応答できることを求める |
| `docs/specs/<機能>/design/` | 実現手段、データの流れ、失敗時の動作、代替案とその制約 | [基本設計案](../specs/base/design/DES-001_crosstalk.md) で待機中のクライアントの再開方法を比較する |
| `docs/specs/<機能>/adr/` | 決定に至った背景、比較した案、選択理由、代償、見直す条件 | 実装言語を選定した時点で選定理由を残す |
| `docs/specs/<機能>/plan/` | 作業順序、依存関係、合否を判断できる検証項目 | [検証計画案](../specs/base/plan/PLAN-001_crosstalk.md) で無操作時の応答を試す |

計画は索引対象外。計画の中で判明した恒久的な制約や決定は、該当する要件・設計・ADR に反映する。未決の候補は設計案に残し、採用済みと読める書き方を避ける。

具体的な書き方は [要件・設計・検証の書き方](specification.md) と [ADR の書式](adr_format.md) を参照する。

## 変更を追跡する

1. 変更する要件番号から、該当する設計の節と検証項目を探す。既存の決定に関わる場合は、その前提が今も成り立つかを確かめる。
2. 振る舞いを変更する場合は受け入れ条件を見直す。実現手段だけを変更する場合は、同じ条件を満たすことを検証する。
3. 設計と検証計画の該当箇所に要件番号を記し、本文から参照先へ相対リンクで移動できるようにする。移動や改名の際は参照元も更新する。
4. [レビュー手順](review.md) で逆方向にもたどり、根拠のない追加や検証漏れを調べる。

## 原典と適用範囲

このディレクトリの原典は sdd-forge のコミット `c08f66a2e8db46c1532ec6c63201428b04f7b166`。各文書の原典パスは同リポジトリのルートを基準とする。

- `docs/rules/forge_document_type_roles.md` から規範と手順の分離、定義の一元化を採用。
- `docs/specs/forge/requirements/REQ-028_document_system.md` から配置と参照の考え方を採用。
- `plugins/forge/docs/spec_design_boundary_spec.md`、`plugins/forge/docs/adr_usage_spec.md`、`plugins/forge/docs/plan_principles_spec.md` から要件・設計の境界、決定の前提確認、計画の追跡方法を採用。

既存の文書番号と Markdown の検証計画を維持する。Forge 固有の採番、リンク識別子の生成、JSON 実装計画の生成はこの規則の対象外とする。
