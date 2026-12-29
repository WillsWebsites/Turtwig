"""The DevTools transport can change loopback family on an app restart."""

import sys
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import turtwig_browser as browser


class BrowserTransport(unittest.TestCase):
    def setUp(self):
        state = patch.dict(browser.DevTools._preferred, clear=True)
        state.start()
        self.addCleanup(state.stop)

    @patch.object(browser.socket, 'create_connection')
    def test_remembers_live_address_and_switches_back_after_relaunch(self, connect):
        live = Mock()
        live.recv.return_value = b'HTTP/1.1 101 Switching Protocols\r\n\r\n'
        connect.side_effect = [ConnectionRefusedError(), live, live, ConnectionResetError(), live]
        for _ in range(3):
            browser.DevTools(19333, 'page-id').close()
        self.assertEqual([c.args[0][0] for c in connect.call_args_list],
                         ['127.0.0.1', '::1', '::1', '::1', '127.0.0.1'])

    @patch.object(browser.socket, 'create_connection')
    def test_ipv4_avoids_stale_localhost_ipv6(self, connect):
        live = connect.return_value
        live.recv.return_value = b'HTTP/1.1 101 Switching Protocols\r\n\r\nfirst'
        client = browser.DevTools(19333, 'page-id')
        self.assertEqual(connect.call_args.args[0], ('127.0.0.1', 19333))
        self.assertEqual(client.buf, b'first')
        self.assertEqual(connect.call_count, 1)
        client.close()

    @patch.object(browser.socket, 'create_connection')
    def test_stale_ipv4_on_relaunch(self, connect):
        for error in [TimeoutError(), ConnectionResetError(), BrokenPipeError(), b'', b'HTTP/1.1 404 Not Found\r\n\r\n']:
            with self.subTest(error=error):
                browser.DevTools._preferred.clear()
                dead, live = Mock(), Mock()
                dead.recv.side_effect = [error]
                live.recv.return_value = b'HTTP/1.1 101 Switching Protocols\r\n\r\n'
                connect.side_effect = [dead, live]
                client = browser.DevTools(19333, 'page-id')
                dead.close.assert_called_once()
                self.assertEqual(connect.call_args.args[0], ('::1', 19333))
                for sock in [dead, live]:
                    self.assertTrue(sock.sendall.call_args.args[0].startswith(b'GET /devtools/page/page-id '))
                client.close()

    @patch.object(browser.socket, 'create_connection')
    def test_never_replays_a_command_on_disconnect(self, connect):
        sock = connect.return_value
        sock.recv.side_effect = [b'HTTP/1.1 101 Switching Protocols\r\n\r\n', ConnectionResetError()]
        client = browser.DevTools(19333, 'page-id')
        with self.assertRaises(ConnectionResetError):
            client.call('Input.dispatchMouseEvent')
        self.assertEqual(connect.call_count, 1)
        self.assertEqual(sock.sendall.call_count, 2)
        client.close()

    @patch.object(browser.socket, 'create_connection')
    def test_both_listeners_unavailable(self, connect):
        connect.side_effect = [ConnectionRefusedError(), ConnectionResetError()]
        with self.assertRaisesRegex(ConnectionError, '127.0.0.1.*::1'):
            browser.DevTools(19333, 'page-id')

