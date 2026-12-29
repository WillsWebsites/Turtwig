"""Browser tools for agents: pages in the agent's own tab group of Turtwig's browser tile.

An agent opens, reads, clicks in and types into pages that show as tabs in its group (the user sees them when
its tile is selected), without touching the user's mouse, keyboard or Chrome. The pages are Chromium's, driven
over the Chrome DevTools Protocol on the browser's local debug port (settings `browser.debug_port`).

A tab belongs to an agent when the app's `browser_tabs` names its chat. An agent can only see and drive its own.
"""

import base64
import hashlib
import json
import os
import re
import socket
import struct
import time
from pathlib import Path


# ---- A minimal WebSocket client (the standard library has none): text frames to and from DevTools ----

def encode_frame(payload, opcode=0x1):
    """A masked client frame."""
    data = payload.encode() if isinstance(payload, str) else payload
    header = bytes([0x80 | opcode])
    n = len(data)
    if n < 126:
        header += bytes([0x80 | n])
    elif n < 65536:
        header += bytes([0x80 | 126]) + struct.pack('>H', n)
    else:
        header += bytes([0x80 | 127]) + struct.pack('>Q', n)
    mask = os.urandom(4)
    return header + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data))


def read_frame(read):
    """(fin, opcode, payload) of the next frame; `read(n)` returns exactly n bytes."""
    first, second = read(2)
    n = second & 0x7F
    if n == 126:
        n = struct.unpack('>H', read(2))[0]
    elif n == 127:
        n = struct.unpack('>Q', read(8))[0]
    mask = read(4) if second & 0x80 else None
    data = read(n)
    if mask:
        data = bytes(b ^ mask[i % 4] for i, b in enumerate(data))
    return bool(first & 0x80), first & 0x0F, data


class DevTools:
    """One page's DevTools connection."""

    # One preference per local app port. Always revalidate the exact tab on connect.
    _preferred = {}

    def __init__(self, port, target, timeout=20):
        # After a relaunch, an older helper can still hold one loopback listener.
        # A TCP connect alone doesn't prove it serves this page. Retry only the
        # WebSocket upgrade, never a CDP command (which could already have run).
        self.n = 0
        deadline = time.monotonic() + timeout
        failures = []
        first = self._preferred.get(port, '127.0.0.1')
        for address in (first, '::1' if first == '127.0.0.1' else '127.0.0.1'):
            left = deadline - time.monotonic()
            if left <= 0:
                break
            try:
                self.sock, self.buf = self._connect(address, port, target, min(left / 2, 1.0) if not failures else left)
                self.sock.settimeout(timeout)
                self._preferred[port] = address
                return
            except OSError as error:
                failures.append(f'{address}: {error}')
        raise ConnectionError('Turtwig could not connect to this browser tab (' + '; '.join(failures) + ').')

    @staticmethod
    def _connect(address, port, target, timeout):
        sock = socket.create_connection((address, port), timeout=timeout)
        try:
            key = base64.b64encode(os.urandom(16)).decode()
            sock.sendall((f'GET /devtools/page/{target} HTTP/1.1\r\nHost: localhost:{port}\r\nUpgrade: websocket\r\n'
                          f'Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n').encode())
            head = b''
            while b'\r\n\r\n' not in head:
                chunk = sock.recv(4096)
                if not chunk:
                    raise ConnectionError('the browser closed the connection')
                head += chunk
                if len(head) > 65536:
                    raise ConnectionError('invalid browser handshake')
            head, buf = head.split(b'\r\n\r\n', 1)
            if head.split(b'\r\n')[0].split()[1:2] != [b'101']:
                raise ConnectionError('the page is not available to DevTools (it may have closed)')
            return sock, buf
        except BaseException:
            sock.close()
            raise

    def read(self, n, deadline):
        while len(self.buf) < n:
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError('the page did not answer in time')
            self.sock.settimeout(left)
            chunk = self.sock.recv(65536)
            if not chunk:
                raise ConnectionError('the page went away')
            self.buf += chunk
        out, self.buf = self.buf[:n], self.buf[n:]
        return out

    def call(self, method, params=None, timeout=20):
        self.n += 1
        ident = self.n
        self.sock.sendall(encode_frame(json.dumps({'id': ident, 'method': method, 'params': params or {}})))
        deadline = time.monotonic() + timeout
        message = b''
        while True:
            fin, opcode, data = read_frame(lambda n: self.read(n, deadline))
            if opcode == 0x9:
                self.sock.sendall(encode_frame(data, 0xA))
                continue
            if opcode == 0x8:
                raise ConnectionError('the page closed')
            message += data
            if not fin:
                continue
            value = json.loads(message)
            message = b''
            if value.get('id') == ident:
                if 'error' in value:
                    raise RuntimeError(value['error'].get('message', 'DevTools error'))
                return value.get('result', {})

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


# ---- The agent's tabs ----

CLICKABLE = 'a,button,[role=button],[role=link],[role=tab],[role=menuitem],input[type=submit],input[type=button],summary,label'

FIND = '''
const find = (sel, text) => {
  if (sel) return document.querySelector(sel);
  const t = String(text || '').trim().toLowerCase();
  const all = [...document.querySelectorAll(%s)].filter(e => e.offsetParent !== null || e.getClientRects().length);
  return all.find(e => (e.innerText || e.value || e.getAttribute('aria-label') || '').trim().toLowerCase() === t)
      || all.find(e => (e.innerText || e.value || e.getAttribute('aria-label') || '').trim().toLowerCase().includes(t));
};
''' % json.dumps(CLICKABLE)


def cursor_color(context, chat_id):
    """Match the agent tile header, including a chosen tint, companions and grid-order fallback."""
    state = context.get('state') or {}
    if chat_id == state.get('orchestrator_chat'):
        return '#3d8b78'
    tints = (context.get('theme') or {}).get('tile_tints')
    if isinstance(tints, list) and tints:
        index = context.get('tile_color')
        if not isinstance(index, int):
            slots = state.get('tile_slots') or {}
            index = sorted(slots, key=slots.get).index(chat_id) if chat_id in slots else 0
        color = tints[index % len(tints)]
        if isinstance(color, str) and re.fullmatch(r'#[0-9a-fA-F]{6}', color):
            return color
    return '#83e1c8'


# A single pointer per document. Click ripples stay at their targets even when several
# buttons are activated in one script. Nothing waits for an animation before acting.
CURSOR = r"""
(color, spot, clicked, run) => {
    const id = '__turtwig_agent_cursor__';
    function create() {
        const host = document.createElement('turtwig-agent-cursor');
        host.id = id;
        host.setAttribute('aria-hidden', 'true');
        host.style.cssText = 'all:initial;position:fixed;inset:0;pointer-events:none!important;z-index:2147483647;contain:strict;transition:opacity .25s';
        const root = host.attachShadow({mode:'closed'});
        const pointer = document.createElement('div');
        const motion = !matchMedia('(prefers-reduced-motion: reduce)').matches;
        pointer.style.cssText = 'position:absolute;top:0;left:0;pointer-events:none';
        if (motion) pointer.style.transition = 'transform 140ms cubic-bezier(.2,.75,.28,1)';
        const glow = document.createElement('div');
        glow.style.cssText = 'position:absolute;inset:-27px auto auto -27px;width:54px;height:54px;border-radius:50%;background:currentColor;filter:blur(10px);opacity:.36';
        const svg = document.createElementNS('http://www.w3.org/2000/svg','svg');
        svg.setAttribute('viewBox','0 0 24 28');
        svg.style.cssText = 'position:absolute;left:-2px;top:-2px;width:24px;height:28px;filter:drop-shadow(0 1px 2px #0009)';
        for (const [stroke, width] of [['white', 4], ['#171622', 1.6]]) {
            const path = document.createElementNS(svg.namespaceURI,'path');
            path.setAttribute('d','M2 2v20l5.5-5 4 8 4-2-4-8H20Z');
            path.setAttribute('fill','currentColor');
            path.setAttribute('stroke',stroke);
            path.setAttribute('stroke-width',width);
            path.setAttribute('stroke-linejoin','round');
            svg.append(path);
        }
        pointer.append(glow, svg);
        root.append(pointer);
        let fade, remove;
        host.move = (x, y, click, tint) => {
            clearTimeout(fade);
            clearTimeout(remove);
            host.style.opacity = '1';
            host.style.visibility = '';
            host.style.color = tint;
            pointer.style.transform = 'translate(' + x + 'px,' + y + 'px)';
            fade = setTimeout(() => { host.style.opacity = '0'; }, 9750);
            remove = setTimeout(() => host.remove(), 10000);
            if (!click) return;
            const ring = document.createElement('div');
            ring.style.cssText = 'position:absolute;width:38px;height:38px;border:3px solid currentColor;border-radius:50%;box-shadow:0 0 0 1px #fff9,0 0 7px currentColor;pointer-events:none';
            ring.style.left = (x - 22) + 'px';
            ring.style.top = (y - 22) + 'px';
            if (root.childElementCount > 8) root.firstElementChild.remove();
            root.insertBefore(ring, pointer);
            ring.animate([{opacity:1,transform:motion?'scale(.35)':'none'},
                          {opacity:0,transform:motion?'scale(1.6)':'none'}],
                         {duration:560,easing:'ease-out'}).onfinish = () => ring.remove();
        };
        document.documentElement.append(host);
        return host;
    }

    function show(x, y, click) {
        if (!Number.isFinite(x) || !Number.isFinite(y)) return;
        const host = document.getElementById(id) || create();
        host.move(Math.max(0, Math.min(innerWidth-23, x)), Math.max(0, Math.min(innerHeight-27, y)), click, color);
    }

    if (spot) return show(spot.x, spot.y, clicked);

    // Only watch while this tool's JS is running, including its awaits. Ignore real
    // mouse/keyboard events. focus() itself emits a trusted focusin even from JS.
    let controller, deadline;
    let human = false;
    function observe(event) {
        if (event.type === 'pointerdown' || event.type === 'keydown') {
            if (!event.isTrusted) return;
            human = true;
            setTimeout(() => { human = false; }, 0);
            return;
        }
        if (human || (event.isTrusted && event.type !== 'focusin')) return;
        const el = event.composedPath()[0];
        if (!el?.getBoundingClientRect) return;
        if (event.type === 'focusin' && !el.matches('input,textarea,select,[contenteditable]')) return;
        const r = el.getBoundingClientRect();
        if (!r.width || !r.height) return;
        const click = event.type === 'click';
        const point = click && (event.clientX || event.clientY);
        show(point ? event.clientX : r.left + r.width/2, point ? event.clientY : r.top + r.height/2, click);
    }
    try {
        controller = new AbortController();
        const options = {capture:true, passive:true, signal:controller.signal};
        deadline = setTimeout(() => controller.abort(), 30000);
        for (const type of ['click','input','change','focusin','pointerdown','keydown'])
            window.addEventListener(type, observe, options);
    } catch {
        controller?.abort();
        return run();
    }
    return run().finally(() => { clearTimeout(deadline); controller.abort(); });
}
"""


class Browser:
    def __init__(self, chat_id, app, settings_dir, agent_home):
        self.chat_id = chat_id
        self.app = app
        self.settings_dir = Path(settings_dir)
        self.agent_home = Path(agent_home)

    def state(self):
        # Read ownership and color together from this action. The on-disk inspection
        # snapshot can still describe the previous frame right after a tint change.
        query = ('{browser: .browser, state: {browser_tabs: .state.browser_tabs, '
                 'tile_slots: .state.tile_slots, orchestrator_chat: .state.orchestrator_chat}, '
                 'theme: {tile_tints: .theme.tile_tints}, tile_color: .state['
                 + json.dumps('tile_color:' + self.chat_id) + ']}')
        return self.app({'do': 'inspect.refresh'}, read=query)['value']

    @staticmethod
    def tabs_in(context, chat_id):
        """This chat's tabs: [{tab, title, url, loading, target, shown}]."""
        pages = (context.get('browser') or {}).get('tabs') or {}
        out = []
        for t in (context.get('state') or {}).get('browser_tabs') or []:
            if t.get('chat') != chat_id:
                continue
            p = pages.get(t['id']) or {}
            out.append({'tab': t['id'], 'title': p.get('title', ''), 'url': p.get('url') or t.get('last') or t.get('url') or '',
                        'loading': bool(p.get('loading')), 'target': p.get('target') or '', 'shown': bool(p.get('shown'))})
        return out

    def mine(self, context=None):
        return self.tabs_in(context or self.state(), self.chat_id)

    def one(self, tab):
        context = self.state()
        for t in self.tabs_in(context, self.chat_id):
            if t['tab'] == tab:
                if not t['target']:
                    raise RuntimeError('That tab has no page yet; it loads when it is shown. Open the tab again with turtwig_browser_open.')
                t['cursor_color'] = cursor_color(context, self.chat_id)
                page = ((context.get('browser') or {}).get('tabs') or {}).get(tab) or {}
                t['_parked'] = 'idle_hidden' in page and not t['shown']
                return t, (context.get('browser') or {}).get('debug_port')
        mine = self.tabs_in(context, self.chat_id)
        if not mine:
            raise ValueError('You have no browser tabs yet: open one with turtwig_browser_open.')
        raise ValueError(f'{tab!r} is not one of your tabs. Yours: ' + ', '.join(t['tab'] for t in mine))

    def page(self, tab):
        t, port = self.one(tab)
        if not port:
            raise RuntimeError("Turtwig's browser has no DevTools port (settings browser.debug_port is 0, or the browser engine isn't Chromium).")
        # Ownership was checked by one(). Keep this view drawable for CDP without
        # selecting its group. Older apps have no idle_hidden flag or wake action.
        if t.get('_parked'):
            self.app({'do': 'browser.wake', 'tab': tab})
        return t, DevTools(port, t['target'])

    def settle(self, tab, seconds=15):
        """Waits until the tab has stopped loading (best effort)."""
        end = time.monotonic() + seconds
        last = None
        while time.monotonic() < end:
            last = next((t for t in self.mine() if t['tab'] == tab), None)
            if last and last['target'] and not last['loading']:
                return last
            time.sleep(0.4)
        return last

    # -- tools --

    def tabs(self):
        return {'tabs': self.mine()}

    def open(self, url):
        before = {t['tab'] for t in self.mine()}
        # Not selected: the user's own view stays where it is; its tile shows the new tab when it is selected.
        self.app({'do': 'browser.new_tab', 'url': url, 'chat': self.chat_id, 'select': False})
        end = time.monotonic() + 8
        while time.monotonic() < end:
            fresh = [t for t in self.mine() if t['tab'] not in before]
            if fresh:
                return self.settle(fresh[0]['tab']) or fresh[0]
            time.sleep(0.4)
        raise RuntimeError('The tab did not open. Is Turtwig showing a window and are you in a chat the app has open?')

    def navigate(self, tab, url):
        self.one(tab)
        self.app({'do': 'browser.navigate', 'tab': tab, 'url': url})
        time.sleep(0.6)
        return self.settle(tab)

    def close(self, tab):
        self.one(tab)
        self.app({'do': 'browser.close_tab', 'id': tab})
        return {'closed': tab}

    @staticmethod
    def cursor_visibility(connection, visibility):
        expression = """(() => {
            const host = document.querySelector('turtwig-agent-cursor#__turtwig_agent_cursor__');
            if (!host) return false;
            host.style.visibility = %s;
            return true;
        })()""" % json.dumps(visibility)
        try:
            return connection.call('Runtime.evaluate', {'expression': expression}, timeout=3)['result'].get('value')
        except Exception:
            return False

    def screenshot(self, tab, full_page=False):
        t, c = self.page(tab)
        try:
            params = {'format': 'png'}
            if full_page:
                metrics = c.call('Page.getLayoutMetrics')
                size = metrics.get('cssContentSize') or metrics.get('contentSize') or {}
                params.update(captureBeyondViewport=True, clip={'x': 0, 'y': 0, 'width': size.get('width', 1280), 'height': min(size.get('height', 800), 16000), 'scale': 1})
            # Keep visual evidence clean. Don't reset the pointer's idle deadline.
            hidden = self.cursor_visibility(c, 'hidden')
            try:
                png = c.call('Page.captureScreenshot', params, timeout=30)['data']
            finally:
                if hidden:
                    self.cursor_visibility(c, '')
        finally:
            c.close()
        folder = self.agent_home / 'browser-shots'
        folder.mkdir(parents=True, exist_ok=True)
        path = folder / f'{tab}-{int(time.time())}.png'
        path.write_bytes(base64.b64decode(png))
        return {'path': str(path), 'url': t['url'], '_image': png}

    def evaluate(self, tab, js, *, watch=True):
        t, c = self.page(tab)
        try:
            run = f'async () => {{\n{js}\n}}'
            expression = (f'({CURSOR})({json.dumps(t["cursor_color"])}, null, false, {run})'
                          if watch else f'({run})()')
            result = c.call('Runtime.evaluate', {'expression': expression, 'awaitPromise': True,
                                                 'returnByValue': True, 'userGesture': True}, timeout=30)
        finally:
            c.close()
        if 'exceptionDetails' in result:
            e = result['exceptionDetails']
            raise RuntimeError((e.get('exception') or {}).get('description') or e.get('text') or 'the script threw')
        return {'value': (result.get('result') or {}).get('value')}

    def read(self, tab):
        out = self.evaluate(tab, 'return {title: document.title, url: location.href, text: (document.body ? document.body.innerText : "").slice(0, 30000)}', watch=False)
        return out['value']

    @staticmethod
    def show_cursor(connection, spot, color, click=False):
        try:
            point = json.dumps({'x': spot['x'], 'y': spot['y']})
            expression = f'({CURSOR})({json.dumps(color)}, {point}, {json.dumps(click)})'
            connection.call('Runtime.evaluate', {'expression': expression}, timeout=3)
        except Exception:
            pass  # Never block an interaction on a visual cue.

    def click(self, tab, selector=None, text=None):
        if not selector and not text:
            raise ValueError('Give a selector or the text of what to click')
        t, c = self.page(tab)
        try:
            found = c.call('Runtime.evaluate', {'expression': '(() => {' + FIND + f'''
              const el = find({json.dumps(selector)}, {json.dumps(text)});
              if (!el) return null;
              el.scrollIntoView({{block: 'center', inline: 'center'}});
              const r = el.getBoundingClientRect();
              return {{x: r.left + r.width / 2, y: r.top + r.height / 2, tag: el.tagName.toLowerCase(), label: (el.innerText || el.value || '').trim().slice(0, 80)}};
            }})()''', 'returnByValue': True})
            spot = (found.get('result') or {}).get('value')
            if not spot:
                raise LookupError('Nothing on the page matches that' + ('' if selector else ' text'))
            self.show_cursor(c, spot, t['cursor_color'], click=True)
            for kind in ('mouseMoved', 'mousePressed', 'mouseReleased'):
                c.call('Input.dispatchMouseEvent', {'type': kind, 'x': spot['x'], 'y': spot['y'], 'button': 'left', 'buttons': 1 if kind == 'mousePressed' else 0, 'clickCount': 0 if kind == 'mouseMoved' else 1})
        finally:
            c.close()
        time.sleep(0.5)
        return {'clicked': spot['label'] or spot['tag']}

    def type(self, tab, selector, text, submit=False, clear=True):
        t, c = self.page(tab)
        try:
            ok = c.call('Runtime.evaluate', {'expression': '(() => {' + FIND + f'''
              const el = find({json.dumps(selector)}, null);
              if (!el) return false;
              el.scrollIntoView({{block: 'center'}});
              el.focus();
              if ({json.dumps(bool(clear))} && el.select) el.select();
              const r = el.getBoundingClientRect();
              return {{x: r.left + r.width / 2, y: r.top + r.height / 2}};
            }})()''', 'returnByValue': True})
            spot = (ok.get('result') or {}).get('value')
            if not spot:
                raise LookupError('Nothing on the page matches that selector')
            self.show_cursor(c, spot, t['cursor_color'])
            if clear:
                # A selected field's text is replaced by what is typed; an empty string clears it.
                if text == '':
                    c.call('Input.dispatchKeyEvent', {'type': 'keyDown', 'key': 'Backspace', 'code': 'Backspace', 'windowsVirtualKeyCode': 8})
                    c.call('Input.dispatchKeyEvent', {'type': 'keyUp', 'key': 'Backspace', 'code': 'Backspace', 'windowsVirtualKeyCode': 8})
            if text:
                c.call('Input.insertText', {'text': text})
            if submit:
                for kind in ('keyDown', 'keyUp'):
                    c.call('Input.dispatchKeyEvent', {'type': kind, 'key': 'Enter', 'code': 'Enter', 'windowsVirtualKeyCode': 13, 'text': '\r' if kind == 'keyDown' else ''})
        finally:
            c.close()
        time.sleep(0.4)
        return {'typed': len(text), 'submitted': bool(submit)}
