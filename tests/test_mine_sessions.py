"""scripts/mine-sessions.py on synthetic claw session files."""

from __future__ import annotations

import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / 'scripts' / 'mine-sessions.py'


def load():
    spec = importlib.util.spec_from_file_location('mine_sessions', SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def user(text):
    return {'type': 'message', 'message': {'role': 'user', 'blocks': [{'type': 'text', 'text': text}]}}


def call(name, command):
    return {'type': 'message', 'message': {'role': 'assistant', 'blocks': [
        {'type': 'tool_use', 'id': 'x', 'name': name, 'input': {'command': command}}]}}


def result(output, is_error):
    return {'type': 'message', 'message': {'role': 'tool', 'blocks': [
        {'type': 'tool_result', 'tool_use_id': 'x', 'tool_name': 'bash', 'output': output, 'is_error': is_error}]}}


def answer(text):
    return {'type': 'message', 'message': {'role': 'assistant', 'blocks': [{'type': 'text', 'text': text}]}}


class MineSessionsTest(unittest.TestCase):
    def setUp(self) -> None:
        self.miner = load()
        self.tmp = tempfile.TemporaryDirectory()

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def session(self, name, records):
        path = Path(self.tmp.name) / name
        meta = {'type': 'session_meta', 'workspace_root': '/w', 'model': 'm'}
        path.write_text('\n'.join(json.dumps(record) for record in [meta, *records]) + '\n')
        return path

    def test_a_failing_loop_outranks_a_clean_turn(self) -> None:
        loop = [user('<system-reminder>time</system-reminder>restart the service')]
        for _ in range(5):
            loop += [call('bash', 'svc restart'), result('Error: permission denied', True)]
        loop += [user('it still doesn\'t work')]
        clean = [user('list files'), call('bash', 'ls'), result('a b', False), answer('a and b')]
        path = self.session('s.jsonl', loop + clean)
        found = self.miner.mine([path], min_score=1)
        self.assertEqual(found[0]['prompt'], 'restart the service', 'reminders stripped')
        signals = found[0]['signals']
        for name in ('error_streak', 'repeated_call', 'no_final_answer', 'user_complained', 'permission_denied'):
            self.assertIn(name, signals)
        self.assertNotIn('list files', [turn['prompt'] for turn in found])

    def test_interrupts_count_and_rotated_copies_are_merged(self) -> None:
        records = [user('inspect the archive'), call('bash', 'tar tf a.tar'), result('x', False),
                   user('[Request interrupted by user]')]
        first = self.session('s.jsonl', records)
        rotated = self.session('s.rot-1.jsonl', records)
        found = self.miner.mine([first, rotated], min_score=1)
        self.assertEqual(len(found), 1)
        self.assertIn('user_interrupted', found[0]['signals'])

    def test_report_renders(self) -> None:
        path = self.session('s.jsonl', [user('do it'), call('bash', 'x'), result('boom', True),
                                        call('bash', 'x'), result('boom', True), call('bash', 'x'),
                                        result('boom', True)])
        found = self.miner.mine([path], min_score=1)
        text = self.miner.markdown(found, [path], 5)
        self.assertIn('## 1. score', text)
        self.assertIn('bash:', text)


if __name__ == '__main__':
    unittest.main()
