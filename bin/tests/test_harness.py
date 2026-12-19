"""Harness boundaries, native protocol mapping, and real-filesystem update recovery."""

import argparse
import importlib.machinery
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

BIN = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(BIN))
import agent_runtime
import app_update


def load(name):
    loader = importlib.machinery.SourceFileLoader(name.replace('-', '_'), str(BIN / name))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


mcp = load('turtwig-mcp')
codex = load('codex-sdk')


class ContextAndTools(unittest.TestCase):
    def test_browser_tools_see_only_their_own_chats_tabs(self):
        import turtwig_browser as tb
        context = {'state': {'browser_tabs': [{'id': 'b1', 'chat': 'A', 'url': 'http://x'}, {'id': 'b2', 'chat': 'B'}, {'id': 'b3'}]},
                   'browser': {'tabs': {'b1': {'title': 'One', 'url': 'http://x/', 'target': 'T1', 'loading': False, 'shown': False}}}}
        self.assertEqual([t['tab'] for t in tb.Browser.tabs_in(context, 'A')], ['b1'])
        self.assertEqual(tb.Browser.tabs_in(context, 'A')[0]['target'], 'T1')
        self.assertEqual(tb.Browser.tabs_in(context, 'C'), [])

    def test_websocket_frames_round_trip(self):
        import turtwig_browser as tb
        for size in (5, 300, 70000):
            text = 'x' * size
            frame = tb.encode_frame(text)
            data = iter([frame[i:i + 1] for i in range(len(frame))])
            fin, opcode, payload = tb.read_frame(lambda n: b''.join(next(data) for _ in range(n)))
            self.assertEqual((fin, opcode, payload.decode()), (True, 1, text))

    def test_computer_use_approval_is_answered_in_full_access_modes_only(self):
        self.assertTrue(codex.auto_approves_mcp('cua_repl', 'auto'))
        self.assertTrue(codex.auto_approves_mcp('CUA_REPL', 'bypassPermissions'))
        self.assertFalse(codex.auto_approves_mcp('cua_repl', 'default'))
        self.assertFalse(codex.auto_approves_mcp('cua_repl', 'manual'))
        self.assertTrue(codex.auto_approves_mcp('turtwig', 'auto'))
        self.assertFalse(codex.auto_approves_mcp('github', 'auto'))
        self.assertFalse(codex.auto_approves_mcp(None, 'auto'))
        custom = {'modes': ['default'], 'servers': ['github']}
        self.assertTrue(codex.auto_approves_mcp('github', 'default', custom))
        self.assertFalse(codex.auto_approves_mcp('cua_repl', 'default', custom))
        self.assertFalse(codex.auto_approves_mcp('cua_repl', 'auto', {'modes': [], 'servers': ['cua_repl']}))

    def test_role_and_tools_follow_the_workspace_and_preserve_existing_instructions(self):
        with tempfile.TemporaryDirectory() as temporary, patch.dict(os.environ, {'AGENT_BOX_HOME': temporary, 'AGENT_BOX_SETTINGS_DIR': temporary + '/settings'}):
            folder = Path(temporary) / 'state/registry/chats'
            folder.mkdir(parents=True)
            (folder / 'ordinary.json').write_text(json.dumps({'dir': temporary + '/project', 'agent': 'codex', 'model': 'current-model',
                                                             'selection': {'agent': 'claude', 'model': 'next-model'}}))
            (folder / 'designer.json').write_text(json.dumps({'dir': temporary + '/settings', 'agent': 'claude'}))
            self.assertEqual(agent_runtime.runtime('ordinary')['role'], 'coding')
            self.assertEqual(agent_runtime.runtime('ordinary')['provider'], 'codex')
            self.assertEqual(agent_runtime.runtime('ordinary')['model'], 'current-model')
            self.assertEqual(agent_runtime.runtime('ordinary')['pending_selection']['model'], 'next-model')
            self.assertIn('turtwig_build', agent_runtime.runtime('designer')['tools'])
            arguments = agent_runtime.attach_claude(['claude', '--append-system-prompt', 'Keep the user rules'], 'ordinary', temporary + '/project')
            self.assertEqual(arguments.count('--append-system-prompt'), 1)
            self.assertIn('Keep the user rules', arguments[arguments.index('--append-system-prompt') + 1])
            self.assertEqual(arguments[arguments.index('--system-prompt-snapshot') + 1], 'off')
            server = mcp.Server('ordinary')
            self.assertNotIn('turtwig_settings_set', [entry['name'] for entry in server.tools])
            with self.assertRaises(ValueError):
                server.call('turtwig_settings_set', {'key': 'theme.accent', 'value': 'red'})
            with self.assertRaises(ValueError):
                agent_runtime.chat_record('../another-chat')

    def test_companion_updates_scoped_deduplicated_and_manual(self):
        with tempfile.TemporaryDirectory() as home, patch.dict(os.environ, {'AGENT_BOX_HOME': home}):
            server = mcp.Server('mine')
            other = mcp.Server('other')
            d = Path(home) / 'cache/companion-updates'
            d.mkdir(parents=True)
            board = {'peers':[{'name':'peer','state':'idle','task':'test','progress':'done','edits':['file']}],
                     'published_at':mcp.time.time()}
            path = d / 'mine.json'
            path.write_text(json.dumps(board))
            self.assertEqual(other.call('turtwig_companions',{}), {'peers':[]})
            with self.assertRaises(ValueError):
                server.call('turtwig_companions',{'chat_id':'other'})
            self.assertEqual(server.companions(True)[0]['update'],'done')
            server.peer_next = server.peer_last = 0
            self.assertIsNone(server.companions(True))
            board.update(manual=True, published_at=mcp.time.time()+1)
            path.write_text(json.dumps(board))
            server.peer_next = 0
            server.peer_last = mcp.time.monotonic()
            self.assertEqual(server.companions(True)[0]['update'],'done')
            self.assertEqual(server.call('turtwig_companions',{}),board)
            path.unlink()
            self.assertEqual(server.call('turtwig_companions',{}),{'peers':[]})

    def test_stdio_mcp_lists_real_schemas_and_rejects_cross_conversation_arguments(self):
        with tempfile.TemporaryDirectory() as temporary:
            environment = {**os.environ, 'AGENT_BOX_HOME': temporary}
            frames = [{'jsonrpc': '2.0', 'id': 1, 'method': 'initialize'},
                      {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/list'},
                      {'jsonrpc': '2.0', 'id': 3, 'method': 'tools/call',
                       'params': {'name': 'turtwig_history', 'arguments': {'chat_id': 'other'}}}]
            result = subprocess.run([sys.executable, str(BIN / 'turtwig-mcp'), '--chat', 'ordinary'],
                                    input=''.join(json.dumps(frame) + '\n' for frame in frames),
                                    env=environment, text=True, capture_output=True, check=True)
            replies = [json.loads(line) for line in result.stdout.splitlines()]
            self.assertEqual(len(replies), 3)
            self.assertTrue(replies[2]['result']['isError'])
            names = [tool['name'] for tool in replies[1]['result']['tools']]
            self.assertIn('turtwig_runtime', names)
            self.assertNotIn('turtwig_build', names)


class CodexProtocol(unittest.TestCase):
    def adapter(self):
        output = []
        adapter = codex.Adapter(argparse.Namespace(chat='example', model='test-model', effort='low', mode='default'), emit=output.append)
        adapter.thread_id = 'parent-thread'
        adapter.catalog = [{'model': 'test-model', 'supportedReasoningEfforts': [{'reasoningEffort': 'low'}]}]
        return adapter, output

    def test_child_completion_does_not_end_the_parent_and_denial_preserves_native_request_id(self):
        adapter, output = self.adapter()
        adapter.on_event('turn/started', {'threadId': 'parent-thread', 'turn': {'id': 'parent-turn'}})
        adapter.on_event('turn/completed', {'threadId': 'child-thread', 'turn': {'id': 'child-turn', 'status': 'completed'}})
        self.assertEqual(adapter.turn_id, 'parent-turn')
        request = {'id': 73, 'method': 'item/commandExecution/requestApproval',
                   'params': {'threadId': 'parent-thread', 'itemId': 'command', 'availableDecisions': ['accept', 'decline'], 'command': 'echo example'}}
        adapter.on_request(request)
        self.assertEqual(output[-1]['request_id'], 'codex:73')
        sent = []
        adapter.write = sent.append
        adapter.answer({'request_id': 'codex:73', 'response': {'behavior': 'deny'}})
        self.assertEqual(sent, [{'id': 73, 'result': {'decision': 'decline'}}])
        self.assertFalse(adapter.approvals)
        with self.assertRaises(ValueError):
            codex.permission_settings('plan')

    def test_a_failed_turn_is_recorded_in_the_session_file_with_a_login_hint(self):
        adapter, output = self.adapter()
        with tempfile.TemporaryDirectory() as temporary:
            adapter.transcript = os.path.join(temporary, 'rollout.jsonl')
            Path(adapter.transcript).write_text('{"type":"session_meta"}\n')
            adapter.on_event('turn/started', {'threadId': 'parent-thread', 'turn': {'id': 'turn-1'}})
            adapter.on_event('error', {'threadId': 'parent-thread', 'willRetry': True, 'error': {'message': 'reconnecting'}})
            adapter.on_event('error', {'threadId': 'parent-thread', 'willRetry': False,
                                       'error': {'message': 'unexpected status 401 Unauthorized: invalidated oauth token'}})
            adapter.on_event('turn/completed', {'threadId': 'parent-thread', 'turn': {'id': 'turn-1', 'status': 'completed'}})
            lines = Path(adapter.transcript).read_text().splitlines()
            self.assertEqual(len(lines), 2)
            recorded = json.loads(lines[1])
            self.assertEqual(recorded['payload']['type'], 'error')
            self.assertIn('codex login', recorded['payload']['message'])
            self.assertTrue(output[-1]['is_error'])
            adapter.on_event('turn/started', {'threadId': 'parent-thread', 'turn': {'id': 'turn-2'}})
            adapter.on_event('turn/completed', {'threadId': 'parent-thread', 'turn': {'id': 'turn-2', 'status': 'completed'}})
            self.assertEqual(len(Path(adapter.transcript).read_text().splitlines()), 2)
            self.assertFalse(output[-1]['is_error'])

    def test_retries_past_the_budget_stop_the_turn_and_record_why(self):
        adapter, output = self.adapter()
        calls = []
        adapter.rpc = lambda method, params, timeout=45: calls.append(method) or {}
        with patch.object(codex, 'RETRY_BUDGET', 0), patch.object(codex.time, 'sleep', lambda _: None):
            adapter.on_event('turn/started', {'threadId': 'parent-thread', 'turn': {'id': 'turn-1'}})
            adapter.retry_started = codex.time.monotonic() - 1
            adapter.turn_error = 'stream disconnected'
            adapter.watch_retry('turn-1')
        self.assertEqual(calls, ['turn/interrupt'])
        self.assertIn('kept retrying', adapter.turn_error)

    def test_failures_get_advice_and_compact_is_a_native_command(self):
        self.assertTrue(codex.describe_failure('boom', {'contextWindowExceeded': None}).startswith('Codex ran out of context'))
        self.assertTrue(codex.describe_failure('x', {'unauthorized': {'httpStatusCode': 401}}).startswith(codex.SIGNED_OUT))
        self.assertEqual(codex.describe_failure('plain', None), 'plain')
        adapter, output = self.adapter()
        calls = []
        adapter.rpc = lambda method, params, timeout=45: calls.append(method) or {}
        adapter.send('/compact')
        self.assertEqual(calls, ['thread/compact/start'])
        adapter.turn_id = 'busy'
        with self.assertRaises(ValueError):
            adapter.send('/compact')

    def test_a_signed_out_send_rechecks_the_account_and_refuses(self):
        adapter, output = self.adapter()
        adapter.signed_in = False
        adapter.rpc = lambda method, params, timeout=45: {'requiresOpenaiAuth': True, 'account': None}
        with self.assertRaises(RuntimeError) as raised:
            adapter.send('hello')
        self.assertTrue(str(raised.exception).startswith(codex.SIGNED_OUT))

    def test_steer_correlates_delivery_and_never_retries_a_different_turn(self):
        adapter, output = self.adapter()
        adapter.turn_id = 'active'
        adapter.on_event('turn/completed', {'turn': {'id': 'previous'}})
        self.assertEqual(output, [])
        calls = []
        def rpc(method, params):
            calls.append((method, params))
            return {'turnId': 'active' if len(calls) == 1 else 'wrong'}
        adapter.rpc = rpc
        self.assertEqual(adapter.send('adjust', 'delivery1')['status'], 'accepted')
        self.assertEqual(calls[0], ('turn/steer', {'expectedTurnId': 'active', 'threadId': 'parent-thread',
                         'input': [{'type': 'text', 'text': 'adjust'}], 'clientUserMessageId': 'delivery1'}))
        with self.assertRaises(RuntimeError):
            adapter.send('again', 'delivery2')
        self.assertEqual([m for m, _ in calls], ['turn/steer', 'turn/steer'])

    def test_computer_use_consent_round_trip(self):
        adapter, output = self.adapter()
        sent = []
        adapter.write = sent.append
        params = {'serverName': 'cua_repl', 'mode': 'form',
                  'message': 'Allow Computer Use to use "Google Chrome"?',
                  'requestedSchema': {'type': 'object', 'properties': {}},
                  '_meta': {'codex_approval_kind': 'mcp_tool_call', 'tool_name': 'get_app_state',
                            'persist': ['session', 'always']}}
        for i, decision in enumerate(['allow', 'deny']):
            adapter.on_request({'id': i, 'method': 'mcpServer/elicitation/request', 'params': params})
            card = output[-1]
            self.assertEqual(card['request']['description'], params['message'])
            self.assertEqual(card['request']['permission_suggestions'], [])
            self.assertEqual(len(sent), i)
            adapter.answer({'request_id': card['request_id'], 'response': {'behavior': decision}})
            self.assertEqual(sent[-1], {'id': i, 'result': {
                'action': 'accept' if i == 0 else 'decline', 'content': {} if i == 0 else None, '_meta': None}})
        params['requestedSchema']['properties']['secret'] = {'type': 'string'}
        adapter.on_request({'id': 3, 'method': 'mcpServer/elicitation/request', 'params': params})
        self.assertIn('error', sent[-1])
        self.assertFalse(adapter.approvals)

    def test_model_and_effort_changes_validate_before_the_next_real_turn(self):
        adapter, _ = self.adapter()
        adapter.catalog.append({'model': 'second-model', 'supportedReasoningEfforts': [{'reasoningEffort': 'medium'}]})
        adapter.control({'subtype': 'set_model', 'model': 'second-model'})
        with self.assertRaises(ValueError):
            adapter.validate_selection(adapter.model, adapter.effort)
        adapter.control({'subtype': 'apply_flag_settings', 'settings': {'effortLevel': 'medium'}})
        adapter.validate_selection(adapter.model, adapter.effort)
        with self.assertRaises(ValueError):
            adapter.control({'subtype': 'set_model', 'model': 'not-advertised'})


class UpdateRecovery(unittest.TestCase):
    def test_launch_uses_installed_path_and_tracks_app_instead_of_open(self):
        with tempfile.TemporaryDirectory() as folder, patch.dict(os.environ, {'TURTWIG_UPDATE_DIR': folder}):
            updater = app_update.Updater()
            with patch.object(updater, 'installed_pid', return_value=123), patch.object(subprocess, 'run') as run:
                app = updater.launch()
                run.assert_called_once_with(['/usr/bin/open', str(updater.destination)], check=True)
                self.assertEqual(app.pid, 123)
                run.return_value.stdout = '/some/other/app'
                with patch.object(os, 'kill') as kill:
                    app.terminate()
                    kill.assert_not_called()

    def test_status_detects_an_interrupted_worker_and_retains_recovery_paths(self):
        with tempfile.TemporaryDirectory() as temporary, patch.dict(os.environ, {'TURTWIG_UPDATE_DIR': temporary}):
            updater = app_update.Updater()
            updater.save({'status': 'activating', 'worker_pid': 99999999, 'backup': '/saved/working.app'})
            state = updater.status()
            self.assertEqual(state['status'], 'failed')
            self.assertEqual(state['backup'], '/saved/working.app')

    def bundle(self, folder, name, content):
        bundle = folder / (name + '.app')
        executable = bundle / 'Contents/MacOS/Turtwig'
        executable.parent.mkdir(parents=True)
        executable.write_text(content)
        return bundle

    def test_publish_retains_previous_and_rejects_an_invalid_bundle(self):
        with tempfile.TemporaryDirectory() as temporary:
            folder = Path(temporary)
            installed = self.bundle(folder, 'installed', 'old')
            staged = self.bundle(folder, 'staged', 'new')
            with self.assertRaises(ValueError):
                app_update.publish(folder / 'missing.app', installed)
            self.assertEqual((installed / 'Contents/MacOS/Turtwig').read_text(), 'old')
            identity = installed.stat().st_ino
            previous = app_update.publish(staged, installed)
            self.assertEqual(installed.stat().st_ino, identity)
            self.assertEqual(previous.suffix, '.backup')
            self.assertEqual(list(folder.rglob('*.app')), [installed])
            self.assertEqual((previous / 'Contents/MacOS/Turtwig').read_text(), 'old')
            self.assertEqual((installed / 'Contents/MacOS/Turtwig').read_text(), 'new')

    def test_failed_trial_restores_the_working_bundle_without_touching_state(self):
        with tempfile.TemporaryDirectory() as temporary, patch.dict(os.environ, {'TURTWIG_UPDATE_DIR': temporary + '/updates', 'TURTWIG_APP_PATH': temporary + '/installed.app'}):
            folder = Path(temporary)
            installed = self.bundle(folder, 'installed', 'old')
            staged = self.bundle(folder, 'staged', 'broken')
            preserved = folder / 'conversation.json'
            preserved.write_text('keep this history')
            children = []
            class TrialUpdater(app_update.Updater):
                def verify_bundle(self, target):
                    self.assert_bundle = target
                def quit_current(self):
                    return 'old-build'
                def launch(self):
                    broken = (self.destination / 'Contents/MacOS/Turtwig').read_text() == 'broken'
                    child = subprocess.Popen([sys.executable, '-c', 'raise SystemExit(1)' if broken else 'import time; time.sleep(30)'])
                    children.append(child)
                    return child
                def ready(self, child, build_id, timeout=45):
                    if (self.destination / 'Contents/MacOS/Turtwig').read_text() == 'broken':
                        child.wait(timeout=3)
                        raise RuntimeError('trial failed')
            updater = TrialUpdater()
            state = {'status': 'activating', 'bundle': str(staged), 'build_id': 'new-build'}
            try:
                state['source_fingerprint'] = app_update.source_fingerprint(agent_runtime.ROOT)
                updater.activate(state)
                self.assertEqual(state['status'], 'rolled_back')
                self.assertEqual((installed / 'Contents/MacOS/Turtwig').read_text(), 'old')
                self.assertEqual(preserved.read_text(), 'keep this history')
            finally:
                for child in children:
                    if child.poll() is None:
                        child.terminate()
                    child.wait(timeout=3)


if __name__ == '__main__':
    unittest.main()
