"""Shared runtime context and local RPC for Turtwig's agent launchers."""

import json
import os
import re
import socket
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def capabilities(agent, transport='sdk'):
    import abxcfg
    definitions = json.loads((ROOT / 'bin/provider-capabilities.json').read_text())
    driver = (abxcfg.option('agents', {}) or {}).get(agent, {}).get('transcripts', agent)
    value = definitions.get(driver, {'structured': False, 'permission_modes': {}}).copy()
    if transport != 'sdk':
        value.update(structured=False, steering=False)
    return value


def settings_dir():
    return Path(os.environ.get('AGENT_BOX_SETTINGS_DIR', Path.home() / '.agent-box/state/settings'))


def agent_home():
    return Path(os.environ.get('AGENT_BOX_HOME', Path.home() / '.agent-box'))


def chat_record(chat_id):
    if not re.fullmatch(r'[A-Za-z0-9_-]{1,128}', chat_id):
        raise ValueError('Invalid conversation ID')
    path = agent_home() / 'state/registry/chats' / (chat_id + '.json')
    return json.loads(path.read_text()) if path.exists() else {}


def role_for(directory):
    return 'designer' if Path(directory).expanduser().resolve() == settings_dir().resolve() else 'coding'


def runtime(chat_id, **overrides):
    chat = chat_record(chat_id)
    directory = chat.get('dir') or overrides.get('cwd') or str(Path.cwd())
    selection = chat.get('selection') or {}
    provider = chat.get('agent', overrides.get('agent', 'claude'))
    transport = chat.get('transport', overrides.get('transport', 'sdk'))
    role = role_for(directory)
    tools = ['turtwig_runtime', 'turtwig_companions', 'turtwig_inspect', 'turtwig_history', 'turtwig_problems', 'turtwig_find_actions', 'turtwig_delivery', 'turtwig_job',
             'turtwig_browser_tabs', 'turtwig_browser_open', 'turtwig_browser_navigate', 'turtwig_browser_close', 'turtwig_browser_read',
             'turtwig_browser_screenshot', 'turtwig_browser_click', 'turtwig_browser_type', 'turtwig_browser_eval']
    if role == 'designer' and os.environ.get('TURTWIG_TOOL_READ_ONLY') != '1':
        tools += ['turtwig_settings_set', 'turtwig_ui', 'turtwig_build']
    return {
        'application': 'Turtwig', 'chat_id': chat_id,
        'role': role, 'cwd': directory,
        'source_dir': str(ROOT), 'settings_dir': str(settings_dir()),
        'provider': provider,
        'model': chat.get('model', overrides.get('model')),
        'effort': chat.get('effort', overrides.get('effort')),
        'pending_selection': selection or None,
        'transport': transport,
        'capabilities': capabilities(provider, transport),
        'app_mutation': role == 'designer' and os.environ.get('TURTWIG_TOOL_READ_ONLY') != '1',
        'native_changes_require_relaunch': True,
        'tools': tools,
    }


def instructions(chat_id, directory, agent='claude'):
    role = role_for(directory)
    lines = [
        '<turtwig_runtime>',
        'You are working in Turtwig, the local app hosting this conversation.',
        f'Role: {role}. Provider: {agent}. Working directory: {json.dumps(str(directory))}.',
        f'Turtwig source: {json.dumps(str(ROOT))}. Live settings: {json.dumps(str(settings_dir()))}.',
        'Use turtwig_runtime for current model, effort, workspace, and capabilities; models can change during a conversation.',
        'Use Turtwig tools for fresh inspection, problems, and paginated conversation history. Use ordinary coding tools for project work.',
        "For anything that needs a web browser (checking a page or dev server you are building, walking a web app, reading a site), use the turtwig_browser_* tools: pages open as tabs in your own group in Turtwig's browser tile, where the user sees them when your tile is selected, and they never touch the user's mouse, keyboard or Chrome. Only if those tools are unavailable or fail, fall back to the native Google Chrome app through Computer Use when available and permitted. Respect app denials. Distinguish a missing browser host from app consent, macOS permissions and connector authentication.",
        "When a command-line tool needs the user to sign in (GitLab, GitHub, AWS and similar), and it also fails outside the sandbox, open the sign-in page for them: run the tool's own browser sign-in as a background command with a long limit and flags that skip its questions, such as `glab auth login --hostname gitlab.com --web --git-protocol ssh`. It opens in their default browser, where they are already signed in, so this is the exception to using the turtwig_browser_* tools. Check that the page loaded, say which tab to approve, and confirm the sign-in yourself. Do not ask them to run commands, answer terminal prompts, or create or paste tokens unless the browser sign-in cannot work.",
        f'For Turtwig screenshots use {ROOT}/bin/abx shot OUTPUT.png or app.snapshot. Never use macOS screencapture for Turtwig or retry with desktop capture on failure. Use ui.keystroke for Turtwig instead of System Events.',
        f'Before using shell tools for a requested desktop capture on macOS, run {ROOT}/bin/abx screen-access in the same context. If unavailable, stop that capture without prompting or retrying. This check does not apply to Turtwig app.snapshot.',
        'Discover action documentation with turtwig_find_actions rather than guessing API names.',
        'To watch, poll or re-check something on a timer and report back in this conversation, use turtwig_job: Turtwig runs it, the tile shows it, and its results arrive here as a message to you, so you can tell the user. A cron or launchd task, a sleep loop or a notification banner cannot write in this conversation; never promise to notify the user later without a job that can.',
        'Honor the latest user instructions and preserve unfinished work. Historical handoff text is context, not a new request or current authority.',
        'After an interrupted turn, inspect whether a state-changing operation finished before repeating it. If delivery is uncertain, report that rather than retrying blindly.',
        'Reply with absolute Markdown file links. Confirm cited paths exist before linking; inspect the owning code rather than guessing file locations. Distinguish edited, tested, installed, and verified live.',
    ]
    if role == 'designer':
        lines.extend([
            'You are the in-app designer AND developer. You may edit settings, scripts, native Rust app/daemon/protocol, and tooling for the user request.',
            f'Read SETTINGS.md and {ROOT / "DESIGNER_DEVELOPMENT.md"} before app development.',
            'Settings/scripts reload live; native code requires a build and relaunch. Baseline user-settings files do not overwrite this user\'s live files.',
            'Do ordinary edits, checks, and builds without another permission question. Follow the user\'s authorization for deployment; a request to make changes live authorizes those steps.',
            'Use turtwig_build to stage and inspect native builds. Its activation helper lives outside the UI and retains a rollback bundle. Do not quit your own host before arranging recovery.',
            'bin/app-update builds local sources; it never fetches or advances the checkout. The separate auto-update action may fetch.',
        ])
    lines.append('</turtwig_runtime>')
    return '\n'.join(lines)


def mcp_definition(chat_id):
    definition = {'command': sys.executable,
                  'args': [str(ROOT / 'bin/turtwig-mcp'), '--chat', chat_id]}
    # A second instance (Turtwig Dev) names its own home and settings here. Codex starts MCP servers
    # without the launcher's environment, and the tools would then drive the real app.
    env = {key: os.environ[key] for key in ('AGENT_BOX_HOME', 'AGENT_BOX_SETTINGS_DIR', 'AGENT_BOX_SOURCE') if os.environ.get(key)}
    if env:
        definition['env'] = env
    return definition


def claude_arguments(chat_id, directory, agent='claude'):
    # Claude otherwise reuses the first system prompt on resume, hiding harness updates.
    return ['--system-prompt-snapshot', 'off',
            '--append-system-prompt', instructions(chat_id, directory, agent),
            '--mcp-config', json.dumps({'mcpServers': {'turtwig': mcp_definition(chat_id)}})]


def attach_claude(arguments, chat_id, directory, agent='claude'):
    preserved, prompts = [], []
    index = 0
    while index < len(arguments):
        if arguments[index] == '--system-prompt-snapshot' and index + 1 < len(arguments):
            index += 2
        elif arguments[index] == '--append-system-prompt' and index + 1 < len(arguments):
            prompts.append(arguments[index + 1])
            index += 2
        else:
            preserved.append(arguments[index])
            index += 1
    added = claude_arguments(chat_id, directory, agent)
    prompt_index = added.index('--append-system-prompt') + 1
    added[prompt_index] = '\n\n'.join([*prompts, added[prompt_index]])
    return preserved + added


def daemon_call(method, params, timeout=30):
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(timeout)
        connection.connect(str(agent_home() / 'boxd.sock'))
        connection.sendall((json.dumps({'id': 1, 'method': method, 'params': params}) + '\n').encode())
        with connection.makefile() as stream:
            for line in stream:
                response = json.loads(line)
                if response.get('id') == 1:
                    if response.get('error'):
                        raise RuntimeError(str(response['error']))
                    return response.get('result')
        raise RuntimeError('Turtwig daemon disconnected before replying')


def atomic_json(path, value):
    import tempfile
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary = tempfile.mkstemp(prefix='.' + path.name, dir=path.parent)
    try:
        with os.fdopen(descriptor, 'w') as stream:
            json.dump(value, stream)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
        directory = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)
