#!/usr/bin/env python3
"""Offline peer for the actual plugin executable. Only talks to localhost."""
import http.client
import json
import os
from pathlib import Path
import socket
import sys
from urllib.parse import urlparse
import uuid

home = Path.home()
account = home / 'account'
for key in ('GEMINI_API_KEY', 'GOOGLE_API_KEY', 'GOOGLE_GEMINI_BASE_URL',
            'POLARIS_CREDENTIALS_DIR', 'POLARIS_PLUGIN_DATA'):
    assert key not in os.environ

args = sys.argv[1:]
if args == ['login', '--status']:
    count_file = home / 'status_calls'
    with count_file.open('a') as out:
        out.write('1\n')
    delay_file = home / 'status_delay'
    if delay_file.exists():
        import time
        time.sleep(float(delay_file.read_text().strip()))
    net_err_file = home / 'status_network_error'
    if net_err_file.exists():
        sys.exit(net_err_file.read_text().strip())
    if not account.exists():
        sys.exit("Error: not signed in; run 'agy login' to sign in")
    print(f'Signed in as {account.read_text()} (Google OAuth).')
    sys.exit()
if args == ['login']:
    account.write_text('fixture@example.invalid')
    sys.exit()
if args == ['login', '--no-browser']:
    print('Open this URL in your browser:', flush=True)
    print('https://accounts.google.com/o/oauth2/auth?client_id=fixture&response_type=code&scope=openid+email', flush=True)
    print('Paste the authorization code (or full callback URL) and press Enter: ', end='', flush=True)
    code = sys.stdin.readline()
    if not code:
        sys.exit('Error: cancelled')
    code = code.strip()
    if not code or code == 'bad':
        sys.exit('Error: invalid authorization code')
    account.write_text('switched@example.invalid')
    sys.exit()
if args == ['usage', '--json']:
    usage_err_file = home / 'usage_network_error'
    if usage_err_file.exists():
        sys.exit(usage_err_file.read_text().strip())
    print(json.dumps({'command': {'data': {'groups': [
        {
            'name': 'Gemini Models',
            'description': 'Models within this group: Gemini 3 Pro, Gemini 3 Flash',
            'buckets': [
                {'window': 'weekly', 'remaining_fraction': 0.9, 'reset_time': '2026-12-23T00:00:00Z'},
                {'window': '5h', 'remaining_fraction': 0.7, 'reset_time': '2026-12-16T07:00:00Z'},
            ],
        }
    ]}}}))
    sys.exit()

assert args[0] == 'acp'
assert '--dangerously-skip-permissions' not in args and '--sandbox' in args
assert '--include-default-customizations=false' in args
assert args[args.index('--agent') + 1] == 'polaris-agent'
profile = Path(args[args.index('--gemini-dir') + 1])
settings = json.loads((profile / 'antigravity-cli/settings.json').read_text())
assert settings['useG1Credits'] is False and settings['toolPermission'] == 'strict'
assert profile.parent.stat().st_mode & 0o077 == 0
role = Path('.agents/agents/polaris-agent.md').read_text()
assert 'tools:\n  - manage_task\nmainAgent: true' in role

sid = str(uuid.uuid4())
levels = {'active': ['normal', 'deep'], 'other': ['light'], 'fixed': []}
model = 'other' if 'switch-model' in role or 'refuse-model' in role else 'active'
effort = 'deep' if 'already-bound' in role else levels[model][0]
pending = None


def send(**body):
    print(json.dumps({'jsonrpc': '2.0', **body}), flush=True)


def update(kind, text, target=None):
    send(method='session/update', params={
        'sessionId': sid if target is None else target, 'update': {
            'sessionUpdate': kind, 'content': {'type': 'text', 'text': text}
        }
    })


def option(key, current, values):
    return {'id': key, 'currentValue': current, 'options': [
        {'name': value.title(), 'value': value} for value in values
    ]}


def config():
    mode = option('mode', 'auto' if 'wrong-mode' in role else 'default', ['default'])
    if (home / 'offline_catalog').exists() or 'offline-catalog' in role:
        return {'configOptions': [mode]}
    if 'empty-catalog' in role:
        return {'configOptions': [option('model', '', []), mode]}
    models = ['fixed', 'other', 'active'] if 'missing-model' not in role else ['other']
    options = [option('model', model, models), mode]
    if levels[model]:
        values = ['normal'] if 'missing-effort' in role else levels[model]
        options.append(option('thought_level', effort, values))
    return {'configOptions': options}


def permission(name, tool, allowed, session=sid):
    send(method='session/request_permission', id='approval', params={
        'sessionId': session,
        'toolCall': {'name': name, 'rawInput': {'ServerName': 'polaris', 'ToolName': tool}},
        'options': [{'kind': 'allow_always', 'optionId': 'all'},
                    {'kind': 'allow_once', 'optionId': 'once'},
                    {'kind': 'reject_once', 'optionId': 'reject'}],
    })
    response = json.loads(sys.stdin.readline())
    assert response['id'] == 'approval'
    assert response['result']['outcome']['optionId'] == ('once' if allowed else 'reject')


def mcp(method, params=None, authorized=True):
    assert server.hostname == '127.0.0.1'
    conn = http.client.HTTPConnection(server.hostname, server.port, timeout=5)
    data = json.dumps({'jsonrpc': '2.0', 'method': method, 'id': 2, 'params': params or {}})
    conn.request('POST', server.path if authorized else '/mcp/other', data,
                 {'Content-Type': 'application/json'})
    res = conn.getresponse()
    assert res.status == (200 if authorized else 404)
    body = res.read()
    conn.close()
    return json.loads(body) if authorized else None


def receipt(request_id):
    send(id=request_id, result={'stopReason': 'end_turn', 'usage': {
        'inputTokens': 87, 'cachedReadTokens': 33, 'outputTokens': 22,
        'thoughtTokens': 12, 'totalTokens': 142
    }})


for line in sys.stdin:
    frame = json.loads(line)
    method, params = frame['method'], frame['params']
    if method == 'initialize':
        result = {'protocolVersion': 1, 'agentCapabilities': {
            'mcpCapabilities': {'http': True},
            'promptCapabilities': {'image': True},
            'sessionCapabilities': {'resume': {}, 'close': {}, **({} if 'no-fork' in role else {'fork': {}})},
        }}
    elif method == 'session/new':
        assert params['cwd'] == os.getcwd()
        if params['mcpServers']:
            server = urlparse(params['mcpServers'][0]['url'])
            mcp('tools/list', authorized=False)
            mcp('initialize', {'protocolVersion': '2025-03-26'})
            tools = mcp('tools/list')['result']['tools']
            assert [t['inputSchema']['required'] for t in tools if t['name'] == 'read_tool_result'] == [['result_id']]
            tools = [t for t in tools if t['name'] != 'read_tool_result']
            assert len(tools) == 1 and tools[0]['inputSchema']['required'] == ['file', 'intent']
            tool = tools[0]['name']
            assert 'role-' + tool in role and '"required":["file","intent"]' in role
            assert role.count('call_mcp_tool') == 1
            assert 'ServerName `polaris`' in role and 'read_tool_result' in role
            assert ("file's own next_offset" in role) == (tool == 'read')
        elif 'role-' in role:
            assert 'call_mcp_tool' not in role and 'No tools are assigned.' in role
        conv_dir = profile / 'antigravity-cli/conversations'
        conv_dir.mkdir(parents=True, exist_ok=True)
        (conv_dir / f'{sid}.db').write_text('[]')
        result = dict(config(), sessionId=sid)
    elif method in ('session/resume', 'session/fork'):
        assert params['cwd'] == os.getcwd()
        sid = params['sessionId']
        conv_file = profile / 'antigravity-cli/conversations' / f'{sid}.db'
        assert conv_file.is_file(), f'missing native conversation file {conv_file}'
        if method == 'session/fork':
            assert 'no-fork' not in role
            sid = str(uuid.uuid4())
            (conv_file.parent / f'{sid}.db').write_bytes(conv_file.read_bytes())
        # Match real agy behavior: session/resume resets model/effort to defaults
        # until the host explicitly rebinds them with session/set_config_option.
        model = 'other'
        effort = levels[model][0]
        if params['mcpServers']:
            server = urlparse(params['mcpServers'][0]['url'])
            mcp('initialize', {'protocolVersion': '2025-03-26'})
            tools = mcp('tools/list')['result']['tools']
            tools = [t for t in tools if t['name'] != 'read_tool_result']
            if tools:
                tool = tools[0]['name']
        result = dict(config(), sessionId=sid)
    elif method == 'session/close':
        assert params['sessionId'] == sid
        (home / 'closed').write_text(sid)
        result = {}
    elif method == 'session/set_config_option':
        assert params['sessionId'] == sid
        if 'reject-config' in role:
            send(id=frame['id'], error={'code': -32602, 'message': 'private-diagnostic'})
            continue
        if params['configId'] == 'model':
            assert params['value'] != model
            if 'refuse-model' not in role:
                model = params['value']
            effort = levels[model][0] if levels[model] else None
        else:
            assert params['configId'] == 'thought_level' and params['value'] in levels[model]
            assert effort != params['value']
            if 'refuse-effort' not in role:
                effort = params['value']
        send(id=frame['id'], result=config())
        send(method='session/update', params={'sessionId': sid, 'update': {
            'sessionUpdate': 'config_option_update', **config()
        }})
        continue
    elif method == 'session/prompt':
        assert params['sessionId'] == sid
        assert model == 'active' and effort == 'deep'
        prompt = params['prompt']
        goal = prompt[0]['text']
        with (home / 'prompts').open('a') as out:
            out.write(goal + '\n')
        if goal == 'reject-input':
            send(id=frame['id'], error={'code': -32602, 'message': 'private-diagnostic'})
            continue
        if goal == 'drift':
            effort = 'normal'
            send(method='session/update', params={'sessionId': sid, 'update': {
                'sessionUpdate': 'config_option_update', **config()
            }})
            continue
        if goal == 'hold':
            pending = frame['id']
            update('agent_message_chunk', 'ready')
            continue
        if pending:
            receipt(pending)
            pending = None
        if goal == 'tool':
            assert prompt[1] == {'type': 'image', 'mimeType': 'image/png', 'data': 'ZGF0YQ=='}
            update('agent_thought_chunk', 'never publish')
            update('agent_message_chunk', 'wrong assignment', 'other')
            update('tool_call', 'not a callback')
            permission('run_command', tool, False)
            permission('call_mcp_tool', tool, False, 'foreign')
            permission('call_mcp_tool', 'unavailable', False)
            permission('call_mcp_tool', tool, True)
            call = {'name': tool, 'arguments': {'file': 'project.txt', 'intent': 'check'},
                    '_meta': {'antigravity.google/conversation_id': sid}}
            assert 'error' in mcp('tools/call', dict(call, _meta={}))
            assert 'error' in mcp('tools/call', dict(call, name='unavailable'))
            answer = mcp('tools/call', call)['result']
            text = answer['content'][0]['text']
            if tool == 'inline':
                assert len(text.encode()) > 512 and text.endswith('last-marker')
                assert 'result_id=' not in text
            elif tool in ('large', 'small-page'):
                inline = 512 if tool == 'small-page' else 10240
                assert len(text.encode()) <= inline and 'last-marker' not in text
                result_id = text.split('result_id=')[1].split(',')[0]
                permission('call_mcp_tool', 'read_tool_result', True)
                page = dict(call, name='read_tool_result',
                            arguments={'result_id': result_id, 'pattern': 'last-marker'})
                assert 'error' in mcp('tools/call', dict(page, _meta={}))
                assert 'last-marker' in mcp('tools/call', page)['result']['content'][0]['text']
                page['arguments']['result_id'] = str(uuid.uuid4())
                assert mcp('tools/call', page)['result']['isError']
            else:
                assert text == 'answer-' + tool
            assert answer['isError'] == (tool == 'inspect')
        if goal == 'tool-timeout':
            conv_file = profile / 'antigravity-cli/conversations' / f'{sid}.db'
            prior = json.loads(conv_file.read_text()) if conv_file.is_file() else []
            prior.append(goal)
            conv_file.write_text(json.dumps(prior))
            permission('call_mcp_tool', tool, True)
            conn = http.client.HTTPConnection(server.hostname, server.port, timeout=0.2)
            payload = json.dumps({
                'jsonrpc': '2.0',
                'method': 'tools/call',
                'id': 2,
                'params': {
                    'name': tool,
                    'arguments': {'file': 'project.txt', 'intent': 'long-build'},
                    '_meta': {'antigravity.google/conversation_id': sid},
                },
            })
            conn.request('POST', server.path, payload, {'Content-Type': 'application/json'})
            try:
                conn.getresponse()
            except (TimeoutError, socket.timeout):
                pass
            finally:
                conn.close()
            pending = frame['id']
            continue
        if goal == 'disconnect':
            sys.exit(1)
        if goal == 'warning':
            update('agent_message_chunk', '\n⚠ agent executor error: Error 429, Status: RESOURCE_EXHAUSTED, Details: private-diagnostic\n')
            send(id=frame['id'], result={'stopReason': 'end_turn'})
            continue
        if goal == 'net-warning':
            update('agent_message_chunk', '\n⚠ agent executor error: Post "https://example.invalid": dial tcp: lookup example.invalid: no such host (private-diagnostic)\n')
            send(id=frame['id'], result={'stopReason': 'end_turn'})
            continue
        if goal == 'config':
            update('agent_message_chunk', '⚠ invalid agent configuration: private-diagnostic')
            send(id=frame['id'], result={'stopReason': 'end_turn'})
            continue
        if goal == 'caution':
            update('agent_message_chunk', '⚠ Note')
            update('agent_message_chunk', ' for the user')
            receipt(frame['id'])
            continue
        conv_file = profile / 'antigravity-cli/conversations' / f'{sid}.db'
        prior = json.loads(conv_file.read_text()) if conv_file.is_file() else []
        prior.append(goal)
        conv_file.write_text(json.dumps(prior))
        if goal == 'echo-history':
            update('agent_message_chunk', 'history:' + '|'.join(prior))
            receipt(frame['id'])
            continue
        update('agent_message_chunk', 'received-' + goal)
        receipt(frame['id'])
        continue
    elif method == 'session/cancel':
        if pending:
            (home / 'cancelled').write_text(sid)
        continue
    elif method == 'session/close':
        send(id=frame['id'], result={})
        sys.exit()
    else:
        raise ValueError(method)
    send(id=frame['id'], result=result)
