"""scripts/run-evals.py end to end, with a fake claw that applies each
task's reference solution (or does nothing)."""

from __future__ import annotations

import importlib.util
import io
import json
import os
import stat
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / 'scripts' / 'run-evals.py'
TASKS = REPO_ROOT / 'evals' / 'tasks'

FAKE_CLAW = """#!/bin/sh
# Lays the task's solution over the scratch dir (named claw-eval-<task>-*)
# unless FAKE_CLAW_LAZY is set, then prints claw's JSON report.
task=$(basename "$PWD" | sed -e 's/^claw-eval-//' -e 's/-[^-]*$//')
if [ -z "$FAKE_CLAW_LAZY" ] && [ -d "$FAKE_TASKS/$task/solution" ]; then
    cp -R "$FAKE_TASKS/$task/solution/." .
fi
if [ -n "$CLAW_HARNESS_LOG" ]; then
    printf '{"stage":"init_context"}\\n' >> "$CLAW_HARNESS_LOG"
fi
echo 'note: not JSON'
echo '{"message":"done","model":"fake/model","iterations":2,"tool_uses":[{}],"usage":{"input_tokens":10,"output_tokens":5}}'
"""


def load_runner():
    spec = importlib.util.spec_from_file_location('run_evals', SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class RunEvalsTest(unittest.TestCase):
    def setUp(self) -> None:
        self.runner = load_runner()
        self.tmp = tempfile.TemporaryDirectory()
        self.fake = Path(self.tmp.name) / 'fake-claw'
        self.fake.write_text(FAKE_CLAW)
        self.fake.chmod(self.fake.stat().st_mode | stat.S_IEXEC)
        self.out = Path(self.tmp.name) / 'results'
        os.environ['FAKE_TASKS'] = str(TASKS)
        os.environ.pop('FAKE_CLAW_LAZY', None)

    def tearDown(self) -> None:
        os.environ.pop('FAKE_CLAW_LAZY', None)
        self.tmp.cleanup()

    def run_main(self, *args: str) -> tuple[int, str]:
        buffer = io.StringIO()
        with redirect_stdout(buffer):
            code = self.runner.main(['--claw', str(self.fake), '--out', str(self.out), *args])
        return code, buffer.getvalue()

    def results(self) -> dict:
        files = sorted(self.out.glob('*.json'))
        self.assertTrue(files, 'a results file is written')
        return json.loads(files[-1].read_text())

    def test_the_suite_checks_its_checks(self) -> None:
        code, _ = self.run_main('--self-test')
        self.assertEqual(code, 0)

    def test_solutions_pass_and_the_report_is_parsed(self) -> None:
        code, output = self.run_main()
        self.assertEqual(code, 0)
        data = self.results()
        self.assertEqual(data['model'], 'fake/model')
        self.assertTrue(all(result['passed'] for result in data['results']), output)
        first = data['results'][0]
        self.assertEqual((first['iterations'], first['tool_calls'], first['output_tokens']), (2, 1, 5))
        self.assertIn('passed', output)

    def test_doing_nothing_fails_and_counts_as_a_regression(self) -> None:
        self.run_main('--only', 'fix-off-by-one')
        baseline = sorted(self.out.glob('*.json'))[-1]
        os.environ['FAKE_CLAW_LAZY'] = '1'
        code, output = self.run_main(
            '--only', 'fix-off-by-one', '--baseline', str(baseline), '--fail-on-regression',
        )
        self.assertEqual(code, 1)
        self.assertIn('WORSE', output)

    def test_a_harness_is_passed_on_and_its_calls_counted(self) -> None:
        harness = Path(self.tmp.name) / 'candidate'
        harness.mkdir()
        os.environ['CLAW_HARNESS_DIR'] = '/somewhere/else'
        try:
            code, _ = self.run_main('--only', 'csv-answer', '--harness', str(harness))
        finally:
            os.environ.pop('CLAW_HARNESS_DIR', None)
        self.assertEqual(code, 0)
        data = self.results()
        self.assertEqual(data['harness'], str(harness.resolve()))
        self.assertEqual(data['results'][0]['harness_calls'], {'init_context': 1})

    def test_without_harness_none_is_inherited(self) -> None:
        os.environ['CLAW_HARNESS_DIR'] = '/somewhere/else'
        try:
            self.run_main('--only', 'csv-answer')
        finally:
            os.environ.pop('CLAW_HARNESS_DIR', None)
        self.assertEqual(self.results()['results'][0]['harness_calls'], {})

    def test_last_json_object_skips_notes(self) -> None:
        text = 'warming up {not json}\n{"a": 1}\n{"b": {"c": 2}}\ntrailing'
        self.assertEqual(self.runner.last_json_object(text), {'b': {'c': 2}})


if __name__ == '__main__':
    unittest.main()
