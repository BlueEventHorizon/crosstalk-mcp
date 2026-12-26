# CrossTalk MCP 用語集

| 用語 | 定義 | 前提の用語 | 使わない言い換え |
| --- | --- | --- | --- |
| AI エージェント | MCP を通じて会話する、個別に起動されたクライアント上の AI。同じ Claude Code を二つ起動すれば二者として扱う。 | なし | なし |
| メールボックス | AI エージェントごとに割り当てる依頼や返信の受信先。 | AI エージェント | なし |
| 宛名 | 送信先のメールボックスを一意に指定する名前。 | メールボックス | なし |
| スレッド | 一つの目的について交わす一連のメッセージ。複数回の往復を含められる。 | なし | なし |
| フック | クライアントのイベントを契機に処理を実行する仕組み。 | なし | なし |

[用語の定義と表記](terminology.md) に従う。表の構成は sdd-forge の `docs/specs/glossary/REQ-036_sdd_forge_glossary.md` と `docs/specs/link-requirements/glossary/REQ-039_link_requirements_glossary.md` を参照した。
