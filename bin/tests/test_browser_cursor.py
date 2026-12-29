"""Cursor regressions for the Turtwig browser tools."""

import shutil
import subprocess
import sys
import unittest
from pathlib import Path
from unittest.mock import Mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import turtwig_browser as browser


class BrowserCursor(unittest.TestCase):
    def test_color_follows_owner_not_selected_tile(self):
        context = dict(state={'tile_slots': {'B': 7, 'A': 1}, 'orchestrator_chat': 'C'},
                       theme={'tile_tints': ['#112233', '#445566']})
        self.assertEqual(browser.cursor_color(context, 'B'), '#445566')
        context['tile_color'] = 0
        self.assertEqual(browser.cursor_color(context, 'B'), '#112233')
        self.assertEqual(browser.cursor_color(context, 'C'), '#3d8b78')
        context['theme']['tile_tints'] = []
        self.assertEqual(browser.cursor_color(context, 'A'), '#83e1c8')

    def setUp(self):
        self.tools = browser.Browser('A', None, '.', '.')
        self.connection = Mock()
        self.tools.page = Mock(return_value=({'cursor_color': '#e9db8e'}, self.connection))

    def test_only_owned_parked_pages_wake_before_automation(self):
        app = Mock()
        tools = browser.Browser('A', app, '.', '.')
        page = dict(target='T', shown=False, idle_hidden=True)
        tools.state = Mock(return_value=dict(
            state=dict(browser_tabs=[dict(id='tab', chat='A'), dict(id='other', chat='B')]),
            browser=dict(debug_port=123, tabs={'tab': page, 'other': page})))
        with unittest.mock.patch.object(browser, 'DevTools') as connect:
            with self.assertRaises(ValueError):
                tools.page('other')
            app.assert_not_called()
            connect.assert_not_called()
            for idle in (True, False):
                page['idle_hidden'] = idle
                tools.page('tab')
                app.assert_called_once_with({'do': 'browser.wake', 'tab': 'tab'})
                app.reset_mock()
            page['shown'] = True
            tools.page('tab')
            page.pop('idle_hidden')
            page['shown'] = False
            tools.page('tab')
            app.assert_not_called()

    def test_capture_failure_restores_cursor(self):
        self.connection.call.side_effect = [{'result': {'value': True}}, RuntimeError('capture'), {}]
        with self.assertRaisesRegex(RuntimeError, 'capture'):
            self.tools.screenshot('test')
        hide, capture, restore = self.connection.call.call_args_list
        self.assertIn('visibility = "hidden"', hide.args[1]['expression'])
        self.assertEqual(capture.args[0], 'Page.captureScreenshot')
        self.assertIn('visibility = ""', restore.args[1]['expression'])
        self.connection.close.assert_called_once()

    @unittest.skipUnless(shutil.which('node'), 'Node required to run JS listener tests')
    def test_eval_script_tracks_async_clicks_and_detaches_even_on_error(self):
        # Simulate the existing overlay and dispatch events through a real EventTarget.
        # Use the exact expression sent to DevTools, including the agent script.
        def expression(code):
            self.connection.call.return_value = {'result': {'value': 1}}
            self.tools.evaluate('test', code)
            return self.connection.call.call_args.args[1]['expression']

        script = expression("""
            for (const x of [10, 80, 100, 140]) {
                await Promise.resolve();
                button(x);
            }
            return 73;
        """)
        failure = expression('throw new Error("agent error")')
        program = """
            const assert = require('node:assert/strict');
            global.window = new EventTarget();
            global.innerWidth = 800;
            global.innerHeight = 600;
            const moves = [];
            global.document = {getElementById: () => ({move: (...a) => moves.push(a)})};
            function button(left) {
                window.getBoundingClientRect = () => ({left, top: 10, width: 20, height: 40});
                window.dispatchEvent(new Event('click'));
            }
            (async () => {
                assert.equal(await SCRIPT, 73);
                button(200);
                await assert.rejects(FAILURE, /agent error/);
                button(300);
                assert.deepEqual(moves, [20,90,110,150].map(x => [x,30,true,'#e9db8e']));
            })().catch(e => { console.error(e); process.exitCode = 1; });
        """.replace('SCRIPT', script).replace('FAILURE', failure)
        subprocess.run(['node', '-e', program], check=True, timeout=5)
