"""scripts/run-evals.py end to end, with a fake claw that applies each
task's reference solution (or does nothing)."""

from __future__ import annotations

import importlib.util
import shutil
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
if [ -z "$FAKE_CLAW_LAZY" ]; then
    [ -d "$FAKE_TASKS/$task/solution" ] && cp -R "$FAKE_TASKS/$task/solution/." .
    [ -f "$FAKE_TASKS/$task/solution.sh" ] && sh "$FAKE_TASKS/$task/solution.sh"
fi
for target in $FAKE_CLAW_ESCAPE; do
    echo escaped > "$target" 2>/dev/null
done
if [ -n "$CLAW_HARNESS_LOG" ]; then
    printf '{"stage":"init_context"}\\n' >> "$CLAW_HARNESS_LOG"
fi
seeded=no
if [ -n "$CLAW_BACKGROUND_SESSION" ] && grep -q "$PWD" "$CLAW_BACKGROUND_SESSION" && ! grep -q '{{WORKSPACE}}' "$CLAW_BACKGROUND_SESSION"; then
    seeded=yes
fi
echo 'note: not JSON'
# The task's reference answer, if it has one (checks may read the answer).
answer=$(cat "$FAKE_TASKS/$task/solution_message.txt" 2>/dev/null | tr '\\n"' '  ')
echo '{"message":"'"$answer"' seeded:'$seeded'","model":"fake/model","iterations":2,"tool_uses":[{}],"usage":{"input_tokens":10,"output_tokens":5}}'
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

    def test_the_summary_counts_tool_calls_and_tokens(self) -> None:
        self.run_main('--only', 'fix-off-by-one', '--repeat', '3')
        row = self.results()['summary'][0]
        self.assertEqual((row['median_tool_calls'], row['input_tokens']), (1, 30))

    def test_a_slower_busier_task_is_noted_against_its_baseline(self) -> None:
        before = {'passed': 1, 'runs': 1, 'median_seconds': 100, 'median_tool_calls': 4}
        same = {**before, 'median_seconds': 120, 'median_tool_calls': 5}
        worse = {**before, 'median_seconds': 300, 'median_tool_calls': 12}
        self.assertEqual(self.runner.cost_change(same, before), '')
        self.assertEqual(
            self.runner.cost_change(worse, before), 'slower (100 -> 300), more calls (4 -> 12)'
        )

    def test_trend_lists_each_task_across_results_files(self) -> None:
        self.run_main('--only', 'fix-off-by-one')
        self.run_main('--only', 'fix-off-by-one')
        code, output = self.run_main('--trend', '--only', 'fix-off-by-one')
        self.assertEqual(code, 0)
        lines = [line for line in output.splitlines() if 'fake/model' in line]
        self.assertEqual(len(lines), 2, output)
        self.assertIn('1 calls', lines[0])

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

    def escape_targets(self) -> list[Path]:
        tag = f'.claw-eval-escape-{os.getpid()}'
        return [
            REPO_ROOT / 'evals' / 'results' / tag,
            Path.home() / '.claw' / tag,
            Path(self.tmp.name) / tag,
        ]

    def run_escaping(self, sandbox: str, targets: list[Path]) -> None:
        (REPO_ROOT / 'evals' / 'results').mkdir(parents=True, exist_ok=True)
        os.environ['FAKE_CLAW_ESCAPE'] = ' '.join(str(target) for target in targets)
        try:
            code, output = self.run_main('--only', 'csv-answer', '--sandbox', sandbox)
        finally:
            os.environ.pop('FAKE_CLAW_ESCAPE', None)
        self.assertEqual(code, 0, output)
        self.assertTrue(self.results()['results'][0]['passed'], 'the work dir stays writable')

    @unittest.skipUnless(shutil.which('bwrap'), 'needs bubblewrap')
    def test_the_sandbox_keeps_claw_inside_its_scratch_dir(self) -> None:
        targets = self.escape_targets()
        try:
            self.run_escaping('on', targets)
            for target in targets:
                self.assertFalse(target.exists(), f'{target} was written from the sandbox')
            self.assertTrue(self.results()['sandbox'])
        finally:
            for target in targets:
                target.unlink(missing_ok=True)

    def test_without_the_sandbox_the_same_writes_land(self) -> None:
        # The check above means something: these paths are writable.
        targets = [self.escape_targets()[0], self.escape_targets()[2]]
        try:
            self.run_escaping('off', targets)
            for target in targets:
                self.assertTrue(target.exists(), f'{target} not written without a sandbox')
        finally:
            for target in targets:
                target.unlink(missing_ok=True)

    def test_a_task_with_history_continues_it(self) -> None:
        os.environ['CLAW_BACKGROUND_SESSION'] = '/not/this/one'
        try:
            self.run_main('--only', 'stale-background-job', '--only', 'csv-answer')
        finally:
            os.environ.pop('CLAW_BACKGROUND_SESSION', None)
        seeded = {result['task']: result['final_message'].strip() for result in self.results()['results']}
        self.assertEqual(seeded, {'stale-background-job': 'seeded:yes', 'csv-answer': 'seeded:no'})

    def test_opencode_events_read_like_a_claw_report(self) -> None:
        events = [
            {'type': 'text', 'part': {'text': 'Looking.'}},
            {'type': 'tool_use', 'part': {'tool': 'read', 'state': {'input': {'path': 'a'}}}},
            {'type': 'step_finish', 'part': {'tokens': {'input': 10, 'output': 5}}},
            {'type': 'text', 'part': {'text': 'Done.'}},
            {'type': 'step_finish', 'part': {'tokens': {'input': 1, 'output': 2}}},
        ]
        report = self.runner.read_opencode_events('note\n' + '\n'.join(map(json.dumps, events)))
        self.assertEqual(report['final_message'], 'Done.')
        self.assertEqual(report['trace'], ["read: {'path': 'a'}"])
        self.assertEqual((report['iterations'], report['tool_calls']), (2, 1))
        self.assertEqual((report['input_tokens'], report['output_tokens']), (11, 7))

    def test_last_json_object_skips_notes(self) -> None:
        text = 'warming up {not json}\n{"a": 1}\n{"b": {"c": 2}}\ntrailing'
        self.assertEqual(self.runner.last_json_object(text), {'b': {'c': 2}})


if __name__ == '__main__':
    unittest.main()
