"""Staged native app installation and recovery, owned outside the UI process."""

import ctypes
import fcntl
import hashlib
import json
import os
import runpy
import signal
import subprocess
import sys
import time
import uuid
from contextlib import contextmanager
from pathlib import Path

import agent_runtime as runtime


def source_fingerprint(root):
    digest = hashlib.sha256()
    result = subprocess.run(['git', '-C', str(root), 'ls-files', '-co', '--exclude-standard', '-z',
                             '--', 'rust', 'bin', 'user-settings'], capture_output=True, check=True)
    for relative in sorted(set(result.stdout.split(b'\0')) - {b''}):
        path = root / os.fsdecode(relative)
        digest.update(relative)
        if path.is_file():
            digest.update(path.read_bytes())
        else:
            digest.update(b'<missing>')
    return digest.hexdigest()


def publish(staged, destination):
    staged, destination = Path(staged), Path(destination)
    if not (staged / 'Contents/MacOS/Turtwig').is_file():
        raise ValueError('The staged bundle has no Turtwig executable')
    if staged.resolve() == destination.resolve():
        raise ValueError('The staged and installed bundles must be separate')
    destination.parent.mkdir(parents=True, exist_ok=True)
    # Finder-hidden .app copies still compete for the bundle ID in Launch Services.
    # Keep the intact signed bundle, but outside Applications without an app suffix.
    archive = (runtime.agent_home() / 'updates/rollbacks'
               if destination == Path.home() / 'Applications/Turtwig.app'
               else destination.parent / '.turtwig-rollbacks')
    backup = archive / (uuid.uuid4().hex + '.backup')
    if not destination.exists():
        os.replace(staged, destination)
        return None
    archive.mkdir(mode=0o700, parents=True, exist_ok=True)
    # macOS can track a renamed app by file ID. Leave the installed directory
    # in place and atomically exchange its signed Contents with the new build.
    os.replace(staged, backup)
    try:
        if sys.platform == 'darwin':
            swap = ctypes.CDLL(None, use_errno=True).renamex_np
            swap.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
            if swap(os.fsencode(backup / 'Contents'), os.fsencode(destination / 'Contents'), 2):  # RENAME_SWAP
                error = ctypes.get_errno()
                raise OSError(error, os.strerror(error))
        else:  # Portable recovery tests on non-Mac development hosts.
            old = backup / 'previous'
            os.replace(destination / 'Contents', old)
            try:
                os.replace(backup / 'Contents', destination / 'Contents')
            except BaseException:
                os.replace(old, destination / 'Contents')
                raise
            os.replace(old, backup / 'Contents')
    except BaseException:
        os.replace(backup, staged)
        raise
    return backup


class LaunchedApp:
    """Launch Services owns the process. Only signal the exact installed executable."""
    def __init__(self, pid, executable):
        self.pid = pid
        self.executable = executable

    def poll(self):
        result = subprocess.run(['/bin/ps', '-p', str(self.pid), '-o', 'comm='],
                                capture_output=True, text=True)
        return None if result.stdout.strip() == self.executable else 'exited'

    def terminate(self):
        if self.poll() is None:
            os.kill(self.pid, signal.SIGTERM)

    def kill(self):
        if self.poll() is None:
            os.kill(self.pid, signal.SIGKILL)

    def wait(self, timeout):
        deadline = time.monotonic() + timeout
        while self.poll() is None:
            if time.monotonic() >= deadline:
                raise subprocess.TimeoutExpired(self.executable, timeout)
            time.sleep(0.1)


class Updater:
    def __init__(self):
        self.directory = Path(os.environ.get('TURTWIG_UPDATE_DIR', runtime.agent_home() / 'updates'))
        self.destination = Path(os.environ.get('TURTWIG_APP_PATH', Path.home() / 'Applications/Turtwig.app'))
        self.directory.mkdir(parents=True, exist_ok=True)
        self.state_path = self.directory / 'current.json'

    @contextmanager
    def lock(self, wait=False):
        with (self.directory / 'update.lock').open('a') as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | (0 if wait else fcntl.LOCK_NB))
            except BlockingIOError:
                raise RuntimeError('Another Turtwig installer owns the update lock')
            yield

    def state(self):
        return json.loads(self.state_path.read_text()) if self.state_path.exists() else {'status': 'none'}

    def save(self, state):
        runtime.atomic_json(self.state_path, state)

    def status(self):
        state = self.state()
        if state.get('status') in ('building', 'activating') and state.get('worker_pid') and not self.alive(state['worker_pid']):
            with self.lock():
                state = self.state()
                if state.get('status') in ('building', 'activating') and not self.alive(state['worker_pid']):
                    state.update(status='failed', error='The installer worker exited before completing. Inspect the log and recorded bundle paths before retrying.')
                    self.save(state)
        return state

    def start(self, operation):
        self.status()
        with self.lock():
            state = self.state()
            if state['status'] in ('building', 'activating'):
                raise RuntimeError('A Turtwig build or activation is already in progress; inspect status first')
            if operation == 'stage':
                identifier = uuid.uuid4().hex
                folder = self.directory / identifier
                folder.mkdir()
                state = {'id': identifier, 'status': 'building', 'folder': str(folder),
                         'source': str(runtime.ROOT), 'build_id': identifier, 'created_at': time.time(),
                         'rollback_scope': 'Native app bundle only; conversations and settings are preserved, not reverted.'}
            else:
                if operation == 'activate' and state['status'] != 'ready':
                    raise RuntimeError('Stage a successful build before activating')
                if operation == 'rollback' and not state.get('backup'):
                    raise RuntimeError('No previous installed bundle is available')
                state.update(status='activating', operation=operation)
            self.save(state)
            log = Path(state['folder']) / ('build.log' if operation == 'stage' else 'activation.log')
            with log.open('a') as output:
                child = subprocess.Popen([sys.executable, str(runtime.ROOT / 'bin/app-update'), '_worker',
                                          '--operation', operation, '--job', state['id']],
                                         stdin=subprocess.DEVNULL, stdout=output, stderr=output, start_new_session=True)
            state.update(worker_pid=child.pid, log=str(log))
            self.save(state)
            return state

    def stage(self, state):
        signature = source_fingerprint(runtime.ROOT)
        bundle = Path(state['folder']) / 'Turtwig.app'
        environment = {**os.environ, 'TURTWIG_BUILD_ID': state['build_id']}
        subprocess.run(['bash', str(runtime.ROOT / 'rust/app/bundle.sh'), '--output', str(bundle)],
                       env=environment, check=True)
        subprocess.run([str(bundle / 'Contents/MacOS/Turtwig'), '--check-settings'], check=True)
        if source_fingerprint(runtime.ROOT) != signature:
            raise RuntimeError('Source changed while building; stage again from the finished source')
        state.update(status='ready', bundle=str(bundle), source_fingerprint=signature)
        self.save(state)

    def app(self, action, read=None, timeout=5):
        api = runpy.run_path(str(runtime.ROOT / 'bin/abx'))
        result = api['run'](action, wait=True, read=read, timeout=timeout, pickup=1, quiet=True)
        if not result or not result.get('ok'):
            raise RuntimeError('The app did not answer its health check')
        return result.get('value')

    def quit_current(self):
        try:
            health = self.app({'do': 'inspect.refresh'}, '{pid:.app.pid,build_id:.app.build_id}')
        except RuntimeError:
            health = {}
        process_id = health.get('pid')
        if process_id is None:
            process_id = self.installed_pid()
        if process_id is not None:
            api = runpy.run_path(str(runtime.ROOT / 'bin/abx'))
            # A busy UI can take longer than abx's default pickup window.
            picked_up = api['run']({'do': 'app.quit'}, wait=False, quiet=True, pickup=25)
            if not picked_up and self.alive(process_id):
                raise RuntimeError('Turtwig did not pick up the quit request; the installed bundle was left intact')
            deadline = time.monotonic() + 20
            while self.alive(process_id):
                if time.monotonic() >= deadline:
                    raise RuntimeError('Turtwig did not quit; the installed bundle was left intact')
                time.sleep(0.1)
            self.wait_for_helpers()
        return health.get('build_id')

    def helpers_running(self):
        """The installed bundle's own helper processes (the browser's Chromium runs several)."""
        listing = subprocess.run(['/bin/ps', '-axo', 'comm='], capture_output=True, text=True, check=True)
        inside = str(self.destination / 'Contents/Frameworks') + '/'
        return any(line.strip().startswith(inside) for line in listing.stdout.splitlines())

    def wait_for_helpers(self, timeout=10):
        # They outlive the app by a moment. Launch Services refuses to start the bundle while they
        # are still going down (open fails with -600), and replacing the bundle under them is unsafe.
        deadline = time.monotonic() + timeout
        while self.helpers_running() and time.monotonic() < deadline:
            time.sleep(0.2)

    @staticmethod
    def alive(process_id):
        try:
            os.kill(process_id, 0)
            return True
        except ProcessLookupError:
            return False

    def installed_pid(self):
        listing = subprocess.run(['/bin/ps', '-axo', 'pid=,comm='], capture_output=True, text=True, check=True)
        executable = str(self.destination / 'Contents/MacOS/Turtwig')
        matches = [int(line.strip().split(None, 1)[0]) for line in listing.stdout.splitlines()
                   if len(line.strip().split(None, 1)) == 2 and line.strip().split(None, 1)[1] == executable]
        if len(matches) > 1:
            raise RuntimeError('Multiple installed Turtwig processes are running; activation needs one owner')
        return matches[0] if matches else None

    def launch(self):
        # A direct exec from the detached installer can inherit the old app's
        # privacy attribution. Launch the exact bundle through Launch Services.
        # Launch Services can still be letting go of the app that just quit (open fails with -600):
        # asked again for a few seconds before giving up.
        for attempt in range(8):
            try:
                subprocess.run(['/usr/bin/open', str(self.destination)], check=True)
                break
            except subprocess.CalledProcessError:
                if attempt == 7:
                    raise
                time.sleep(1.5)
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            pid = self.installed_pid()
            if pid is not None:
                return LaunchedApp(pid, str(self.destination / 'Contents/MacOS/Turtwig'))
            time.sleep(0.1)
        raise RuntimeError('Launch Services did not start the installed Turtwig')

    def verify_bundle(self, target):
        subprocess.run(['/usr/bin/codesign', '--verify', '--strict', str(target)], check=True)

    def ready(self, child, build_id, timeout=45):
        deadline = time.monotonic() + timeout
        api = runpy.run_path(str(runtime.ROOT / 'bin/abx'))
        api['run']({'do': 'app.activate'}, wait=False, quiet=True, pickup=1)
        while time.monotonic() < deadline:
            if child.poll() is not None:
                raise RuntimeError(f'Turtwig exited during trial startup ({child.pid})')
            try:
                health = self.app({'do': 'inspect.refresh'}, '{pid:.app.pid,build_id:.app.build_id,error:.app.settings_error}', timeout=2)
                same_process = health.get('pid') == child.pid or (health.get('pid') is None and not build_id)
                if same_process and (not build_id or health.get('build_id') == build_id):
                    if health.get('error'):
                        raise ValueError('The replacement has a settings error: ' + str(health['error']))
                    return
            except RuntimeError:
                pass
            time.sleep(0.2)
        raise RuntimeError('The replacement did not answer a fresh readiness check')

    def activate(self, state, rollback=False):
        target_build = state.get('previous_build_id')
        target = Path(state['backup'] if rollback else state['bundle'])
        if not rollback and source_fingerprint(runtime.ROOT) != state['source_fingerprint']:
            raise RuntimeError('Source changed after this build; stage the current source before activating')
        self.verify_bundle(target)
        previous_build = self.quit_current()
        previous = publish(target, self.destination)
        state.update(phase='trial', backup=str(previous) if previous else None,
                     previous_build_id=previous_build)
        self.save(state)
        child = None
        try:
            child = self.launch()
            state['trial_pid'] = child.pid
            self.save(state)
            self.ready(child, target_build if rollback else state['build_id'])
        except BaseException as error:
            if child is not None:
                child.terminate()
                try:
                    child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
            if previous is None:
                raise RuntimeError(f'New app failed and no previous bundle exists: {error}')
            failed = publish(previous, self.destination)
            recovered = self.launch()
            self.ready(recovered, previous_build)
            state.update(status='rolled_back', error=str(error), failed_bundle=str(failed), backup=None,
                         live_pid=recovered.pid)
            self.save(state)
            return
        state.update(status='rolled_back' if rollback else 'committed', live_pid=child.pid, error=None)
        self.save(state)

    def worker(self, operation, identifier):
        with self.lock(wait=True):
            state = self.state()
            if state.get('id') != identifier:
                raise RuntimeError('This update job was superseded')
            try:
                if operation == 'stage':
                    self.stage(state)
                else:
                    self.activate(state, rollback=operation == 'rollback')
            except BaseException as error:
                state.update(status='failed', error=str(error))
                self.save(state)
                raise


def main():
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('operation', choices=['stage', 'status', 'activate', 'rollback', 'install', '_worker'])
    parser.add_argument('--bundle')
    parser.add_argument('--operation', dest='worker_operation')
    parser.add_argument('--job')
    arguments = parser.parse_args()
    updater = Updater()
    if arguments.operation == 'status':
        result = updater.status()
    elif arguments.operation == 'install':
        if not arguments.bundle:
            raise ValueError('install requires --bundle')
        with updater.lock():
            backup = publish(arguments.bundle, updater.destination)
            result = {'installed': str(updater.destination), 'backup': str(backup) if backup else None}
    elif arguments.operation == '_worker':
        updater.worker(arguments.worker_operation, arguments.job)
        result = updater.state()
    else:
        result = updater.start(arguments.operation)
    print(json.dumps(result))


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        print(str(error), file=sys.stderr)
        sys.exit(1)
