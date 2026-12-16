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
