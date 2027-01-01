"""実際の CLI とローカル模擬応答による通信試験。実モデルや既存の設定は使わない。"""
import argparse
from contextlib import ExitStack
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import signal
from pathlib import Path
from queue import Queue
import subprocess as sp
import tempfile
from threading import Thread
import time

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / 'target/release/crosstalk-mcp'
PREFIX = 'mcp__crosstalk__'


def start(stack, env, cwd, *args):
    proc = sp.Popen(args, cwd=cwd, env=env, stdin=sp.PIPE, stdout=sp.PIPE,
                    stderr=sp.PIPE, text=True)

    def stop():
        if proc.poll() is None:
            proc.terminate()
        proc.wait(timeout=5)

    stack.callback(stop)
    return proc


def codex(stack, env, cwd, delay=0):
    proc = start(stack, env, cwd, 'codex', 'app-server')
    replies = Queue()

    def receive():
        for line in proc.stdout:
            msg = json.loads(line)
            if 'id' in msg:
                replies.put(msg)

    Thread(target=receive, daemon=True).start()
    ids = iter(range(100))

    def rpc(method, params):
        ident = next(ids)
        print(json.dumps(dict(id=ident, method=method, params=params)), file=proc.stdin, flush=True)
        reply = replies.get(timeout=25 + delay if params.get('tool') == 'read_thread' else 25)
        if params.get('tool') == 'send_message' and params['arguments'].get('subject') == 'local-test':
            assert reply.get('method') == 'mcpServer/elicitation/request', list(reply)
            form = reply['params']
            assert form['serverName'] == 'crosstalk'
            args = params['arguments']
            assert form['message'].endswith(
                f"宛先：project@claude#1（{args['to']}）\n件名：{args['subject']}\n本文：\n{args['body']}")
            result = dict(action='accept', content=dict(decision='送信'))
            print(json.dumps(dict(id=reply['id'], result=result)), file=proc.stdin, flush=True)
            reply = replies.get(timeout=25)
        assert reply['id'] == ident and 'result' in reply, method
        return reply['result']

    rpc('initialize', dict(clientInfo=dict(name='local_test', version='1'),
                           capabilities={'experimentalApi': True}))
    print(json.dumps(dict(method='initialized')), file=proc.stdin, flush=True)
    skills = rpc('skills/list', {'cwds': [str(cwd)]})
    assert any(s['name'] == 'crosstalk' and s['enabled']
               for item in skills['data'] for s in item['skills'])
    def conversation():
        tid = rpc('thread/start', dict(ephemeral=True, cwd=str(cwd)))['thread']['id']
        status = rpc('mcpServerStatus/list', dict(serverName='crosstalk', threadId=tid))
        tools = status['data'][0]['tools']
        assert len(tools) == 10 and 'open_mailbox' in tools and 'send_message' in tools

        def call(tool, *, expect_error=False, **args):
            reply = rpc('mcpServer/tool/call', dict(server='crosstalk', threadId=tid,
                                                   tool=tool, arguments=args))
            assert bool(reply.get('isError')) == expect_error, tool
            return reply['structuredContent']
        return call
    return conversation


def tool_result(messages, call_id):
    # ツール応答の後にシステムメッセージが付く場合もある。
    matches = [block for message in messages for block in message['content']
               if isinstance(block, dict) and block.get('type') == 'tool_result'
               and block.get('tool_use_id') == call_id]
    assert len(matches) == 1, (call_id, len(matches))
    block = matches[0]
    assert not block.get('is_error'), call_id
    return json.loads(block['content'])


class LocalResponses(BaseHTTPRequestHandler):
    """Claude Code が呼ぶローカル API。事前に決めたツール呼び出しだけを返す。"""
    def log_message(self, *args):
        pass

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        if 'messages' not in data:
            self.send_error(404)
            return
        index = self.server.index
        self.server.index += 1
        if index:
            self.server.results.append(data['messages'])
        else:
            messages = json.dumps(data['messages'], ensure_ascii=False)
            self.server.loaded = all(text in messages for text in (
                '接続認証は中継が行う', '### 送信の手順', 'This field is required',
                '送信内容の承認は MCP の確認フォームで一度だけ受ける'))
        events = []

        def add(kind, **fields):
            payload = json.dumps(dict(type=kind, **fields))
            events.append(f'event: {kind}\ndata: {payload}\n\n')

        add('message_start', message=dict(id=f'msg_local{index}', type='message',
            model=data['model'], role='assistant', content=[], stop_reason=None,
            stop_sequence=None, usage=dict(input_tokens=100, output_tokens=1)))
        if index < len(self.server.steps):
            if self.server.before_step:
                self.server.before_step(index)
            name, args = self.server.steps[index]
            add('content_block_start', index=0, content_block=dict(type='tool_use',
                name=PREFIX + name, id=f'toolu_local{index}', input={}))
            add('content_block_delta', index=0, delta=dict(type='input_json_delta',
                partial_json=json.dumps(args)))
            reason = 'tool_use'
        else:
            add('content_block_start', index=0, content_block=dict(type='text', text=''))
            add('content_block_delta', index=0, delta=dict(type='text_delta', text='ok'))
            reason = 'end_turn'
        add('content_block_stop', index=0)
        add('message_delta', delta=dict(stop_reason=reason, stop_sequence=None),
            usage=dict(output_tokens=8))
        add('message_stop')
        payload = ''.join(events).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.send_header('Content-Length', str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


def claude(env, cwd, config, steps, before_step=None):
    with ThreadingHTTPServer(('127.0.0.1', 0), LocalResponses) as mock:
        mock.before_step = before_step
        mock.steps, mock.results, mock.index, mock.loaded = steps, [], 0, False
        Thread(target=mock.serve_forever, daemon=True).start()
        try:
            result = sp.run(['claude', '-p', '--no-session-persistence',
                '--setting-sources', 'user', '--strict-mcp-config', '--mcp-config', config,
                '--allowedTools', *sorted({PREFIX + name for name, _ in steps}),
                '--', '/crosstalk local test'], cwd=cwd, text=True, capture_output=True,
                env=dict(env, ANTHROPIC_BASE_URL=f'http://127.0.0.1:{mock.server_port}'),
                timeout=45)
            assert result.returncode == 0 and mock.loaded
            assert len(mock.results) == len(steps)
            return [tool_result(messages, f'toolu_local{i}')
                    for i, messages in enumerate(mock.results)]
        finally:
            mock.shutdown()


def run(home, stack, delay=0):
    cwd = home / 'project'
    cwd.mkdir()
    codex_home = home / '.codex'
    codex_home.mkdir()
    env = dict(PATH=os.environ['PATH'], HOME=str(home), CODEX_HOME=str(codex_home),
               GIT_ALLOW_PROTOCOL='file',
               CLAUDE_CONFIG_DIR=str(home / '.claude'), CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC='1',
               ANTHROPIC_API_KEY='local-placeholder', CLAUDE_CODE_MAX_RETRIES='0',
               OPENAI_BASE_URL='http://127.0.0.1:1', OPENAI_API_KEY='local-placeholder')
    sp.run([BIN, 'skill', 'install'], env=env, cwd=cwd, check=True, capture_output=True)
    db = home / 'test.sqlite'
    hub = start(stack, env, cwd, BIN, 'http', '0', db)
    url = hub.stderr.readline().strip()
    assert url.startswith('http://127.0.0.1:')
    args = ['stdio', url.split(':')[-1].split('/')[0], str(db)]
    config = json.dumps({'mcpServers': {'crosstalk': dict(command=str(BIN), args=args)}})
    (codex_home / 'config.toml').write_text(
        f'[mcp_servers.crosstalk]\ncommand = {json.dumps(str(BIN))}\nargs = {json.dumps(args)}\n'
        + ('tool_timeout_sec = 86500\n' if delay else ''))
    conversation = codex(stack, env, cwd, delay)
    call = conversation()
    assert not call('whoami')['registered']
    sender = call('open_mailbox', mode='register', name='project@codex#1')['address']
    # 同じ App Server・同じ作業場所で新しい会話を開始する。
    second = conversation()
    assert second('whoami') == {'registered': False}, '先の会話の登録が引き継がれています'
    second_address = second('open_mailbox', mode='register', name='project@codex#2')['address']
    assert second_address != sender
    assert call('whoami')['address'] == sender
    reviewer = 'project@claude#1'
    observer = 'project@claude#2'
    for name in (reviewer, observer):
        replies = claude(env, cwd, config, [('open_mailbox', dict(mode='register', name=name))])
        assert 'address' in replies[0]
    agents = call('list_agents', project='project', agent='claude')['agents']
    assert len(agents) == 2
    target = next(a['address'] for a in agents if a['name'] == reviewer)
    sent = call('send_message', to=target, subject='local-test', body='review-request')
    assert [a['address'] for a in call('list_agents', approved_only=True)['agents']] == [target]
    assert second('list_agents', approved_only=True)['agents'] == []
    thread = sent['thread']
    assert second('list_threads')['threads'] == []
    assert 'error' in second('read_thread', thread=thread, expect_error=True)
    assert 'error' in second('send_message', thread=thread, body='forbidden', expect_error=True)
    # 別の起動から同じ宛名へ復帰し、ユーザーによる新着確認の指示を模擬する。
    for after, expected, answer in [(sent['seq'], 'review-request', 'question'),
                                    (None, 'clarification', 'review-result')]:
        if after is None:
            after = call('send_message', thread=thread, body=expected)['seq']
        steps = [('open_mailbox', dict(mode='resume', name=reviewer)), ('check_inbox', {}),
                 ('read_thread', dict(thread=thread)), ('mark_as_read', dict(thread=thread, seq=after)),
                 ('check_inbox', {}), ('send_message', dict(thread=thread, body=answer))]
        with ThreadPoolExecutor(1) as pool:
            start_wait = time.monotonic()
            job = pool.submit(call, 'read_thread', thread=thread, after=after,
                              wait_seconds=86400 if delay else 3600)
            if delay and answer == 'question':
                time.sleep(delay)
                assert not job.done(), '返信前に待機が終了しました'
            replies = claude(env, cwd, config, steps)
            response = job.result()
            print(f'返信待ち {time.monotonic() - start_wait:.1f} 秒')
        assert replies[0]['address'] == target
        assert replies[1]['items'] == [dict(thread=thread, seq=after, sender=sender,
                                            subject='local-test', closed=False)]
        assert replies[2]['messages'][-1]['body'] == expected
        assert replies[3]['ok'] is True
        assert replies[4]['items'] == []
        assert replies[5]['seq'] == response['messages'][0]['seq']
        assert response['messages'][0]['body'] == answer
        print('Codex -> Claude Code -> Codex:', expected, answer)
    other = claude(env, cwd, config, [('open_mailbox', dict(mode='resume', name=observer)), ('check_inbox', {})])
    assert other[0]['address'] == next(a['address'] for a in agents if a['name'] == observer)
    assert other[1]['items'] == []
    assert call('close_thread', thread=thread)['closed']
    history = call('read_thread', thread=thread)
    assert history['closed']
    assert [m['sender'] for m in history['messages']] == [sender, target, sender, target]
    assert [m['body'] for m in history['messages']] == [
        'review-request', 'question', 'clarification', 'review-result']
    another = call('send_message', to=target, subject='separate', body='new-request')
    assert another['thread'] != thread
    assert call('read_thread', thread=thread) == history
    assert call('close_thread', thread=another['thread'])['closed']
    # 同じ Claude Code の復帰と次の呼び出しの間に、試験用の常駐サーバーだけを停止する。
    record = home / '.crosstalk-mcp' / f'{args[1]}.json'

    def stop_original(index):
        if index == 1:
            hub.terminate()
            hub.wait(timeout=5)

    def stop_replacement():
        data = json.loads(record.read_text())
        pid = data['pid']
        if pid != hub.pid and pid > 1 and data['database'] == str(db.resolve()):
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass

    stack.callback(stop_replacement)
    restored = claude(env, cwd, config, [
        ('open_mailbox', dict(mode='resume', name=reviewer)), ('whoami', {}),
        ('read_thread', dict(thread=thread))], before_step=stop_original)
    assert hub.poll() is not None and json.loads(record.read_text())['pid'] != hub.pid
    assert restored[0]['address'] == restored[1]['address'] == target
    assert restored[2]['messages'] == history['messages']
    assert call('whoami')['address'] == sender
    assert call('read_thread', thread=thread) == history
    assert [a['address'] for a in call('list_agents', approved_only=True)['agents']] == [target]
    assert second('whoami')['address'] == second_address
    assert 'error' in second('read_thread', thread=thread, expect_error=True)
    print('OK: Claude Code and Codex recovered their own mailboxes and history')
    print('OK: 4 messages, read receipts, isolated second mailbox, closed and separate threads')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--slow-reply', action='store_true', help='最初の返信を65秒遅らせる')
    args = parser.parse_args()
    (ROOT / '.temp').mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT / '.temp') as tmp, ExitStack() as stack:
        run(Path(tmp), stack, 65 if args.slow_reply else 0)
