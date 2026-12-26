"""返信待ちの設計検証。MCP や実際の AI クライアントは使用しない。"""
import asyncio
import sqlite3
import statistics
import tempfile
import unittest
from pathlib import Path


class WaitProbe(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        root = Path(__file__).resolve().parents[1] / ".temp"
        root.mkdir(exist_ok=True)
        self.tmp = tempfile.TemporaryDirectory(dir=root)
        self.addCleanup(self.tmp.cleanup)
        self.path = Path(self.tmp.name) / "probe.sqlite"
        self.db = sqlite3.connect(self.path, isolation_level=None)
        self.addCleanup(lambda: self.db.close())
        self.db.executescript("""
            CREATE TABLE threads(id INTEGER PRIMARY KEY, a TEXT, b TEXT, closed INTEGER DEFAULT 0);
            CREATE TABLE messages(seq INTEGER PRIMARY KEY, thread INTEGER, sender TEXT, body TEXT);
            INSERT INTO threads(id,a,b) VALUES (1,'codex','claude-1'), (2,'codex','claude-2');
        """)
        self.changed = asyncio.Event()

    def post(self, thread, sender, body):
        row = self.db.execute("""
            INSERT INTO messages(thread,sender,body)
            SELECT id,?,? FROM threads WHERE id=? AND ? IN (a,b) AND closed=0
            RETURNING seq
        """, (sender, body, thread, sender)).fetchone()
        if row:
            self.changed.set()
            return row[0]

    def read(self, thread, me, after):
        return self.db.execute("""
            SELECT seq,body FROM messages JOIN threads ON thread=id
            WHERE thread=? AND ? IN (a,b) AND sender<>? AND seq>? ORDER BY seq
        """, (thread, me, me, after)).fetchall()

    async def wait(self, thread, after, mode, timeout=1.0):
        loop = asyncio.get_running_loop()
        deadline = loop.time() + timeout
        while True:
            # 同じイベントループ上で購読準備と再確認の間には制御を渡さない。
            self.changed.clear()
            rows = self.read(thread, "codex", after)
            if rows:
                return rows
            if self.db.execute("SELECT closed FROM threads WHERE id=?", (thread,)).fetchone()[0]:
                return "closed"
            left = deadline - loop.time()
            if left <= 0:
                return "timeout"
            if mode == "timer":
                await asyncio.sleep(min(0.05, left))
            else:
                try:
                    async with asyncio.timeout(left):
                        await self.changed.wait()
                except TimeoutError:
                    pass

    async def test_conversation(self):
        self.post(1, "codex", "依頼")
        self.assertFalse(self.read(1, "claude-2", 0))
        self.assertIsNone(self.post(1, "claude-2", "対象外"))
        self.post(1, "claude-1", "質問")
        self.post(1, "codex", "補足")
        self.post(1, "claude-1", "結果")
        self.db.close()
        self.db = sqlite3.connect(self.path, isolation_level=None)
        self.assertEqual(self.read(1, "codex", 0), [(2, "質問"), (4, "結果")])

    async def test_boundaries(self):
        for mode in ("timer", "event"):
            cursor = self.post(1, "codex", "開始")
            self.post(2, "claude-2", "別件")
            self.post(1, "codex", "自分")
            self.assertEqual(await self.wait(1, cursor, mode, 0.02), "timeout")
            seq = self.post(1, "claude-1", "期限後")
            self.assertEqual(await self.wait(1, cursor, mode), [(seq, "期限後")])
            left = asyncio.create_task(self.wait(1, seq, mode))
            right = asyncio.create_task(self.wait(2, seq, mode))
            await asyncio.sleep(0)
            seq = self.post(1, "claude-1", "返信")
            self.assertEqual(await left, [(seq, "返信")])
            self.assertFalse(right.done())
            right.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await right
            new = self.post(2, "claude-2", "再確認")
            self.assertEqual(await self.wait(2, seq, mode), [(new, "再確認")])

    async def test_close(self):
        tasks = [asyncio.create_task(self.wait(1, 0, mode)) for mode in ("timer", "event")]
        await asyncio.sleep(0)
        self.db.execute("UPDATE threads SET closed=1 WHERE id=1")
        self.changed.set()
        self.assertEqual(await asyncio.gather(*tasks), ["closed", "closed"])

    async def test_latency(self):
        loop = asyncio.get_running_loop()
        cursor = 0
        for mode in ("timer", "event"):
            samples = []
            for _ in range(10):
                task = asyncio.create_task(self.wait(1, cursor, mode))
                await asyncio.sleep(0.012)
                cursor = self.post(1, "claude-1", "返信")
                start = loop.time()
                rows = await task
                samples.append((loop.time() - start) * 1000)
                self.assertEqual(rows, [(cursor, "返信")])
            print(f"{mode} 検知時間の中央値 {statistics.median(samples):.2f} ms")


if __name__ == "__main__":
    unittest.main()
