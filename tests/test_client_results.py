"""外部 CLI を起動せずに Claude Code の応答と呼び出しの対応を検証する。"""
import unittest

from client_roundtrip import tool_result


class ClientResults(unittest.TestCase):
    def test_system_message_after_receipt(self):
        messages = [
            {'role': 'user', 'content': [
                {'type': 'tool_result', 'tool_use_id': 'before', 'content': '{"items":[1]}'}
            ]},
            {'role': 'user', 'content': [
                {'type': 'tool_result', 'tool_use_id': 'after', 'content': '{"items":[]}'}
            ]},
            {'role': 'system', 'content': [{'type': 'text', 'text': 'context'}]},
        ]
        self.assertEqual(tool_result(messages, 'after'), {'items': []})
        self.assertEqual(tool_result(messages, 'before'), {'items': [1]})

    def test_missing_duplicate_or_failed_call_is_not_empty_inbox(self):
        entry = {'type': 'tool_result', 'tool_use_id': 'id', 'content': '{"items":[]}'}
        for blocks in ([], [entry, entry], [dict(entry, is_error=True)]):
            with self.subTest(blocks=blocks), self.assertRaises(AssertionError):
                tool_result([{'role': 'user', 'content': blocks}], 'id')
