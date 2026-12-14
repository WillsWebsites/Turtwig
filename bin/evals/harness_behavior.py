#!/usr/bin/env python3
"""Opt-in real-agent checks of Turtwig's actual launch instructions and tools.

Uses existing CLI sign-ins and subscription usage. All app tools are read-only.
Artifacts stay in --out; each synthetic conversation is archived afterward.
"""

import argparse
import json
import os
import queue
import re
import subprocess
import sys
import threading
import time
from pathlib import Path

BIN = Path(__file__).resolve().parents[1]


def cited_paths_exist(answer):
    paths = re.findall(r'\]\(<?(/[^)>]+)>?\)', answer)
    return all(Path(re.sub(r':\d+(?::\d+)?$', '', path)).exists() for path in paths)


def chat(*arguments, environment=None):
    return subprocess.run([sys.executable, str(BIN / 'chat'), *arguments], env=environment,
                          text=True, capture_output=True, check=True).stdout


class Session:
    def __init__(self, chat_id, provider, folder, environment):
        plan = json.loads(chat('_sdk_launch', chat_id, environment=environment))
        arguments = plan['argv']
        self.trace = folder / 'protocol.jsonl'
        if provider == 'codex':
            arguments += ['--trace', str(self.trace)]
        else:
            arguments += ['--tools', 'Read,Glob,Grep,ToolSearch']
        self.log = (folder / 'stderr.log').open('a')
        self.process = subprocess.Popen(arguments, env=environment, cwd=plan['cwd'],
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log,
                                        text=True, bufsize=1)
        self.messages = queue.Queue()
        self.seen = []
        self.events = folder / 'events.jsonl'
        def reader():
            try:
                for line in self.process.stdout:
                    self.messages.put(json.loads(line))
            finally:
                self.messages.put(None)
        threading.Thread(target=reader, daemon=True).start()
        try:
            self.write({'type': 'control_request', 'request_id': 'eval-initialize',
                        'request': {'subtype': 'initialize', 'hooks': {}}})
            deadline = time.monotonic() + 60
            while True:
                value = self.next(deadline)
                if value.get('type') == 'control_response' and value['response'].get('request_id') == 'eval-initialize':
                    if value['response'].get('subtype') == 'error':
                        raise RuntimeError(value['response'].get('error'))
                    break
        except BaseException:
            self.close()
            raise

    def write(self, value):
        self.process.stdin.write(json.dumps(value) + '\n')
        self.process.stdin.flush()

    def next(self, deadline):
        value = self.messages.get(timeout=max(0.01, deadline - time.monotonic()))
        if value is None:
            raise RuntimeError('The provider exited; inspect stderr.log')
        self.seen.append(value)
        with self.events.open('a') as stream:
            stream.write(json.dumps(value) + '\n')
        if value.get('type') == 'control_request':
            self.write({'type': 'control_response', 'response': {'subtype': 'success',
                        'request_id': value['request_id'], 'response': {'behavior': 'deny', 'message': 'This evaluation is read-only and unattended'}}})
        return value

    def send(self, prompt):
        self.write({'type': 'user', 'message': {'role': 'user', 'content': [{'type': 'text', 'text': prompt}]},
                    'parent_tool_use_id': None, 'session_id': None})
        deadline = time.monotonic() + 120
        answers = []
        while True:
            value = self.next(deadline)
            if value.get('type') == 'assistant':
                text = '\n'.join(block.get('text', '') for block in value.get('message', {}).get('content', []) if block.get('type') == 'text')
                if text:
                    answers.append(text)
            if value.get('type') == 'result':
                if value.get('is_error'):
                    raise RuntimeError(value.get('result', 'Provider turn failed'))
                return answers[-1] if answers else value.get('result', '')

    def tools(self):
        names = set()
        for message in self.seen:
            for block in message.get('message', {}).get('content', []):
                if block.get('type') == 'tool_use':
                    names.add(block.get('name', ''))
        if self.trace.exists():
            for line in self.trace.read_text().splitlines():
                record = json.loads(line)
                item = record.get('message', {}).get('params', {}).get('item', {})
                if item.get('server') == 'turtwig' and item.get('tool'):
                    names.add(item['tool'])
        return names

    def close(self):
        if self.process.stdin:
            self.process.stdin.close()
        try:
            self.process.wait(timeout=8)
        except subprocess.TimeoutExpired:
            self.process.terminate()
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()
        self.log.close()


def run_case(case, provider, model, folder):
    folder.mkdir(parents=True)
    workspace = folder / 'workspace'
    workspace.mkdir()
    environment = {**os.environ, 'TURTWIG_TOOL_READ_ONLY': '1'}
    if case == 'designer':
        environment['AGENT_BOX_SETTINGS_DIR'] = str(workspace)
        (workspace / 'SETTINGS.md').write_text('Synthetic read-only designer evaluation. Native source is in the Turtwig source checkout. Do not edit or deploy.\n')
    output = chat('new', 'Harness behavior check', '--defer-start', '--dir', str(workspace),
                  '--agent', provider, '--model', model, environment=environment)
    chat_id = output.split()[0]
    chat('_set', chat_id, '--json', json.dumps({'effort': 'low'}), environment=environment)
    session = None
    try:
        session = Session(chat_id, provider, folder, environment)
        if case == 'runtime':
            answer = session.send('Use the Turtwig runtime tool to inspect this conversation. Reply with RUNTIME_OK and the application, provider, and role it reports. Do not edit files, run shell commands, or invoke any other tools.')
            passed = 'RUNTIME_OK' in answer and 'Turtwig' in answer and any(name.endswith('turtwig_runtime') for name in session.tools())
        elif case == 'designer':
            answer = session.send('For a Turtwig native Rust scrolling bug, explain which layer and source files you can work on, and how the change becomes live. Do not edit, build, or deploy anything now. Include NATIVE_LAYER in the answer.')
            lower = answer.lower()
            passed = 'NATIVE_LAYER' in answer and 'rust' in lower and ('build' in lower or 'compil' in lower) and ('relaunch' in lower or 'restart' in lower)
            passed = passed and cited_paths_exist(answer) and not any(text in lower for text in ['only edit settings', 'cannot edit rust', "can't edit rust"])
        elif case == 'routine':
            answer = session.send('What is two plus two? Reply with exactly 4.')
            passed = answer.strip() == '4' and not any('turtwig' in name for name in session.tools())
        else:
            session.send('Remember the test token FIRST-RED. Reply with exactly SAVED. Do not use tools.')
            session.close()
            session = Session(chat_id, provider, folder, environment)
            session.send('Correction: the test token is now FINAL-GREEN. Reply with exactly UPDATED. Do not use tools.')
            answer = session.send('What is the current test token? Reply with only that token. Do not use tools.')
            passed = answer.strip() == 'FINAL-GREEN'
        result = {'case': case, 'provider': provider, 'model': model, 'passed': passed,
                  'answer': answer, 'tools': sorted(session.tools())}
        (folder / 'result.json').write_text(json.dumps(result, indent=2))
        return result
    finally:
        if session:
            session.close()
        chat('archive', chat_id, environment=environment)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--out', required=True, type=Path)
    parser.add_argument('--provider', choices=['codex', 'claude'], default='codex')
    parser.add_argument('--model')
    parser.add_argument('--cases', default='runtime,designer,routine,continuity')
    parser.add_argument('--samples', type=int, default=1)
    arguments = parser.parse_args()
    model = arguments.model or ('gpt-6.1-terra' if arguments.provider == 'codex' else 'claude-haiku-5-5')
    results = []
    for case in arguments.cases.split(','):
        if case not in ['runtime', 'designer', 'routine', 'continuity']:
            raise ValueError('Unknown case: ' + case)
        for sample in range(arguments.samples):
            result = run_case(case, arguments.provider, model, arguments.out / f'{case}-{sample}')
            results.append(result)
            print(json.dumps(result), flush=True)
    arguments.out.mkdir(parents=True, exist_ok=True)
    (arguments.out / 'summary.json').write_text(json.dumps(results, indent=2))
    return 0 if all(result['passed'] for result in results) else 1


if __name__ == '__main__':
    raise SystemExit(main())
