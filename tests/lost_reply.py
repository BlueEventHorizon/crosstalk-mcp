"""試験用 HTTP 中継で送信応答を遮断し、再接続時の二重投稿を検出する。"""
from contextlib import ExitStack, closing
import fcntl
import json
import os
from pathlib import Path
import select
import shutil
import socket
from socketserver import BaseRequestHandler, ThreadingTCPServer
import sqlite3
import tempfile
from threading import Thread

from client_roundtrip import ROOT, start


class DropReply(BaseRequestHandler):
    def handle(self):
        with socket.create_connection(('127.0.0.1', self.server.port)) as upstream:
            tail = b''
            drop = False
            marker = b'send_message'
            while True:
                ready = select.select([self.request, upstream], [], [], 15)[0]
                if not ready:
                    return
                for src in ready:
                    buf = src.recv(65536)
                    if not buf:
                        return
                    if src is self.request:
                        # TCP の読み取り境界をまたぐツール名も検出する。
                        if marker in tail + buf:
                            self.server.posts += 1
                            drop = True
                        tail = (tail + buf)[1 - len(marker):]
                        upstream.sendall(buf)
                    elif drop:
                        return
                    else:
                        self.request.sendall(buf)


def run(home, stack):
    binary = ROOT / 'target/debug/crosstalk-mcp'
    db = home / 'test.sqlite'
    env = dict(os.environ, HOME=str(home))
    hub = start(stack, env, home, binary, 'http', '0', db)
    port = int(hub.stderr.readline().split(':')[2].split('/')[0])
    proxy = stack.enter_context(ThreadingTCPServer(('127.0.0.1', 0), DropReply))
    proxy.daemon_threads = True
    proxy.port, proxy.posts = port, 0
    proxy_port = proxy.server_address[1]
    # 試験用の中継ポートだけに同じ接続情報を用意する。
    record = home / '.crosstalk-mcp' / f'{port}.json'
    copy = record.with_name(f'{proxy_port}.json')
    shutil.copy(record, copy)
    lease = stack.enter_context(copy.open())
    fcntl.flock(lease, fcntl.LOCK_EX)
    Thread(target=proxy.serve_forever, daemon=True).start()
    stack.callback(proxy.shutdown)
    proc = start(stack, env, home, binary, 'stdio', str(proxy_port), db)

    def request(method, params, ident=None):
        msg = dict(jsonrpc='2.0', method=method, params=params)
        if ident:
            msg['id'] = ident
        print(json.dumps(msg), file=proc.stdin, flush=True)
        if ident:
            assert select.select([proc.stdout], [], [], 10)[0], method
            reply = json.loads(proc.stdout.readline())
            assert reply['id'] == ident
            return reply['result']

    def tool(name, args, ident):
        return request('tools/call', dict(name=name, arguments=args), ident)['structuredContent']

    request('initialize', dict(protocolVersion='2025-11-25', capabilities={},
                               clientInfo=dict(name='probe', version='1')), 1)
    request('notifications/initialized', {})
    me = tool('open_mailbox', dict(mode='register', name='test@codex#1'), 2)['address']
    conn = stack.enter_context(closing(sqlite3.connect(db)))
    with conn:
        conn.execute("INSERT INTO agents VALUES('b','other','placeholder')")
        conn.execute("INSERT INTO approvals(a,b,expires) VALUES(?,?,unixepoch()+600)", sorted((me, 'b')))
        thread = conn.execute("INSERT INTO threads(a,b,subject) VALUES(?,'b','test')",
                              [me]).lastrowid
    result = tool('send_message', dict(thread=thread, body='only once'), 3)
    assert '自動再送していません' in result['error']
    assert tool('whoami', {}, 4)['address'] == me
    history = tool('read_thread', dict(thread=thread), 5)
    assert [m['body'] for m in history['messages']] == ['only once']
    assert proxy.posts == 1
    print('OK: one request, one saved message, original mailbox restored')


if __name__ == '__main__':
    (ROOT / '.temp').mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT / '.temp') as tmp, ExitStack() as stack:
        run(Path(tmp), stack)
