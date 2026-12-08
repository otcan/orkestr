"""Run from a clean checkout: python3 -B v2/tests/test_first_turn_timer_discovery.py.

Needs rustc, a Linux shell and Python's standard library. The fixture runs
the real prompt renderer and timer CLI against a disposable loopback endpoint.
"""

import http.server
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import tempfile
import threading
import unittest


V2 = Path(__file__).resolve().parents[1]
CONVERSATION = '00000000-0000-4000-8000-00000000000a'
INPUT = 'Can you schedule a regular check in this conversation?'
DRIVER = '''
mod house_rules;

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    house_rules::set(house_rules::DeepHouseRules {
        reply_attach_tool: "/synthetic/reply_attach.py".into(),
        agent_timer_tool: args[0].clone(),
        grant_dir: args[1].clone(),
        v2_url: args[2].clone(),
        local_files_tool: None,
        ledger_tool: None,
    });
    print!("{}", house_rules::deep_text(house_rules::configured(), &args[3], &args[4], false));
}
'''


class FirstTurnTimerDiscovery(unittest.TestCase):
    def test_first_turn_can_discover_schedules_and_check_readiness(self):
        requests = []
        grant = secrets.token_hex(32)
        revoked = False

        class Fixture(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_GET(self):
                authenticated = self.headers.get('X-Orkestr-Agent-Timer-Grant') == grant
                requests.append((self.path, authenticated))
                allowed = authenticated and not revoked
                self.send_response(200 if allowed else 401)
                self.send_header('Content-Type', 'application/json')
                self.end_headers()
                data = {'timers': []} if allowed else {'code': 'unauthorized'}
                self.wfile.write(json.dumps(data).encode())

            def do_POST(self):
                requests.append(('unexpected write', False))
                self.send_error(405)

        with tempfile.TemporaryDirectory(prefix='first-turn-timer-') as name, \
                http.server.ThreadingHTTPServer(('127.0.0.1', 0), Fixture) as server:
            root = Path(name)
            shutil.copyfile(V2 / 'crates/orkestr-runtime/src/execution/house_rules.rs',
                            root / 'house_rules.rs')
            cli = root / 'agent_timer.py'
            shutil.copyfile(V2 / 'tools/agent_timer.py', cli)
            (root / 'first_turn.rs').write_text(DRIVER)
            entry = root / 'first_turn'
            subprocess.run(['rustc', '--edition=2021', 'first_turn.rs', '-o', entry],
                           cwd=root, check=True, timeout=30)

            url = f'http://127.0.0.1:{server.server_port}'
            env = {'PATH': os.defpath}
            prompt = subprocess.check_output([entry, cli, root, url, CONVERSATION, INPUT],
                                             cwd=root, env=env, text=True, timeout=5)
            note, message = prompt.split('\n\n', 1)
            self.assertEqual(message, INPUT)
            commands = [line.strip() for line in note.splitlines()
                        if line.strip().endswith(' instructions')]
            self.assertEqual(len(commands), 1)
            instructions = commands[0]
            check_access = instructions.removesuffix(' instructions') + ' list'

            def run(command):
                result = subprocess.run(['sh', '-c', command], cwd=root, env=env,
                                        capture_output=True, text=True, timeout=5)
                self.assertNotIn(grant, result.stdout + result.stderr)
                return result

            worker = threading.Thread(target=server.serve_forever, daemon=True)
            worker.start()
            try:
                guide = run(instructions)
                self.assertEqual(guide.returncode, 0, guide.stderr)
                self.assertIn('--every 10', guide.stdout)
                missing = run(check_access)
                self.assertEqual(missing.returncode, 2)
                self.assertEqual(json.loads(missing.stderr)['code'], 'grant_file_missing')
                self.assertEqual(requests, [])

                file = root / f'{CONVERSATION}.grant'
                file.touch(mode=0o600)
                file.write_text(grant)
                available = run(check_access)
                self.assertEqual(available.returncode, 0, available.stderr)
                self.assertEqual(json.loads(available.stdout), {'ok': True, 'timers': []})

                revoked = True
                denied = run(check_access)
                self.assertEqual(denied.returncode, 2)
                self.assertEqual(json.loads(denied.stderr)['code'], 'unauthorized')
                self.assertEqual(requests, [(f'/api/v2/conversations/{CONVERSATION}/agent-timers',
                                            True)] * 2)
            finally:
                server.shutdown()
                worker.join(timeout=5)


if __name__ == '__main__':
    unittest.main()
