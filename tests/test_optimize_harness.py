"""scripts/optimize-harness.py end to end with a fake claw: the engineer
turn writes a candidate harness, task runs succeed only when the harness
has a `recover` hook."""

from __future__ import annotations

import importlib.util
import io
import json
import os
import shutil
import stat
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / 'scripts' / 'optimize-harness.py'

FAKE_CLAW = r"""#!/bin/sh
case "$*" in
*HARNESS-ENGINEER*)
    mkdir -p candidate
    if grep -q '.eval_check' FAILURES.md; then echo 'hidden check path leaked' >&2; exit 9; fi
    case "$FAKE_ENGINEER" in
    good)
        printf '#!/bin/sh\ncat >/dev/null\necho %s\n' "'{\"note\":\"read the error first\"}'" > candidate/recover ;;
    overfit)
        printf '#!/bin/sh\ncat >/dev/null\n# special case for csv-answer\n' > candidate/hint ;;
    broken)
        printf '#!/bin/sh\ncat >/dev/null\necho not json\n' > candidate/hint ;;
    slow)
        printf '#!/bin/sh\ncat >/dev/null\necho %s\n' "'{\"note\":\"read the error first\"}'" > candidate/recover
        chmod +x candidate/recover
        sleep 30 ;;
    esac
    chmod +x candidate/* 2>/dev/null
    echo '{"message":"changed the harness","model":"fake/model","iterations":1,"tool_uses":[],"usage":{}}'
    exit 0 ;;
esac
task=$(basename "$PWD" | sed -e 's/^claw-eval-//' -e 's/-[^-]*$//')
if [ -n "$CLAW_HARNESS_DIR" ] && [ -x "$CLAW_HARNESS_DIR/recover" ]; then
    [ -d "$FAKE_TASKS/$task/solution" ] && cp -R "$FAKE_TASKS/$task/solution/." .
    [ -f "$FAKE_TASKS/$task/solution.sh" ] && sh "$FAKE_TASKS/$task/solution.sh"
fi
echo '{"message":"done","model":"fake/model","iterations":1,"tool_uses":[{"name":"bash","input":"{}"}],"usage":{"input_tokens":1,"output_tokens":1}}'
"""


def load():
    spec = importlib.util.spec_from_file_location('optimize_harness', SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class OptimizeHarnessTest(unittest.TestCase):
    def setUp(self) -> None:
        self.optimizer = load()
        self.tmp = tempfile.TemporaryDirectory()
        self.fake = Path(self.tmp.name) / 'fake-claw'
        self.fake.write_text(FAKE_CLAW)
        self.fake.chmod(self.fake.stat().st_mode | stat.S_IEXEC)
        os.environ['FAKE_TASKS'] = str(REPO_ROOT / 'evals' / 'tasks')

    def tearDown(self) -> None:
        os.environ.pop('FAKE_ENGINEER', None)
        self.tmp.cleanup()

    def optimize(self, engineer: str, *extra: str) -> dict:
        os.environ['FAKE_ENGINEER'] = engineer
        out = Path(self.tmp.name) / f'out-{engineer}'
        sandbox = 'on' if shutil.which('bwrap') else 'off'
        with redirect_stdout(io.StringIO()):
            code = self.optimizer.main([
                '--claw', str(self.fake), '--rounds', '1', '--repeat', '1',
                '--only', 'fix-off-by-one', '--only', 'csv-answer',
                '--out', str(out), '--sandbox', sandbox, *extra,
            ])
        self.assertEqual(code, 0)
        report = json.loads((out / 'report.json').read_text())
        report['out'] = out
        return report

    def test_a_better_candidate_becomes_the_best_harness(self) -> None:
        report = self.optimize('good')
        self.assertEqual(report['baseline']['passes'], 0)
        self.assertEqual(report['best']['passes'], 2)
        self.assertEqual(report['rounds'][0]['verdict'], 'accepted')
        self.assertTrue((report['out'] / 'best' / 'recover').is_file())
        failures = (report['out'] / 'round-1' / 'engineer' / 'FAILURES.md').read_text()
        self.assertIn('fix-off-by-one', failures)
        self.assertIn('What the check reported', failures)

    def test_holdout_failures_are_hidden_from_the_engineer(self) -> None:
        report = self.optimize('good', '--holdout', 'csv-answer')
        failures = (report['out'] / 'round-1' / 'engineer' / 'FAILURES.md').read_text()
        self.assertNotIn('csv-answer', failures)
        self.assertEqual(report['best']['holdout_passes'], 1)

    def test_a_candidate_naming_a_task_is_rejected(self) -> None:
        report = self.optimize('overfit')
        self.assertEqual(report['rounds'][0]['verdict'], 'rejected')
        self.assertIn('csv-answer', report['rounds'][0]['reason'])
        self.assertIsNone(report['best_harness'])

    def test_a_hook_printing_non_json_is_rejected(self) -> None:
        report = self.optimize('broken')
        self.assertEqual(report['rounds'][0]['verdict'], 'rejected')
        self.assertIn('other than JSON', report['rounds'][0]['reason'])

    def test_relative_out_and_a_reused_baseline(self) -> None:
        first = self.optimize('good')
        os.environ['FAKE_ENGINEER'] = 'good'
        cwd = os.getcwd()
        os.chdir(self.tmp.name)
        try:
            with redirect_stdout(io.StringIO()):
                code = self.optimizer.main([
                    '--claw', str(self.fake), '--rounds', '1', '--repeat', '1',
                    '--only', 'fix-off-by-one', '--only', 'csv-answer',
                    '--out', 'relative-out', '--baseline', str(first['out'] / 'baseline.json'),
                    '--sandbox', 'on' if shutil.which('bwrap') else 'off',
                ])
        finally:
            os.chdir(cwd)
        self.assertEqual(code, 0)
        report = json.loads((Path(self.tmp.name) / 'relative-out' / 'report.json').read_text())
        self.assertEqual(report['baseline']['passes'], 0)
        self.assertEqual(report['rounds'][0]['verdict'], 'accepted')

    def test_a_timed_out_engineers_candidate_is_still_judged(self) -> None:
        report = self.optimize('slow', '--engineer-timeout', '3')
        entry = report['rounds'][0]
        self.assertIn('timed out', entry['note'])
        self.assertEqual(entry['verdict'], 'accepted')

    def smoke(self, hook: str, body: str) -> str | None:
        candidate = Path(self.tmp.name) / 'smoke' / hook
        shutil.rmtree(candidate, ignore_errors=True)
        candidate.mkdir(parents=True)
        (candidate / hook).write_text('#!/usr/bin/env python3\nimport json, sys\nevent = json.load(sys.stdin)\n' + body)
        return self.optimizer.validate(candidate, [{'name': 'fix-off-by-one'}], sandbox=False)

    def test_smoke_runs_hooks_on_the_first_request_of_a_turn_too(self) -> None:
        # Fine on the old single sample (request 2), fails with no calls yet.
        problem = self.smoke('hint', 'print(json.dumps({"hint": event["last_calls"][0]["name"]}))\n')
        self.assertIsNotNone(problem)
        self.assertIn('hint exited', problem)

    def test_smoke_checks_what_hooks_answer(self) -> None:
        self.assertIn("not text", self.smoke('hint', 'print(json.dumps({"hint": 3}))\n'))
        self.assertIn(
            'without an input object',
            self.smoke('check_action', 'print(json.dumps({"decision": "rewrite"}))\n'),
        )
        self.assertIsNone(self.smoke('hint', 'print(json.dumps({"hint": "read errors first"}))\n'))
        self.assertIsNone(self.smoke('recover', 'print("")\n'))

    def test_acceptance_rule(self) -> None:
        better = self.optimizer.better
        best = {'passes': 3, 'holdout_passes': 1, 'seconds': 100}
        self.assertTrue(better({'passes': 4, 'holdout_passes': 1, 'seconds': 200}, best))
        self.assertFalse(better({'passes': 5, 'holdout_passes': 0, 'seconds': 50}, best))
        self.assertTrue(better({'passes': 3, 'holdout_passes': 1, 'seconds': 80}, best))
        self.assertFalse(better({'passes': 3, 'holdout_passes': 1, 'seconds': 95}, best))


if __name__ == '__main__':
    unittest.main()
