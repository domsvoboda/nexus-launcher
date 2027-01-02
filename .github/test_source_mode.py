import json
import unittest
from unittest.mock import Mock, call, patch
from urllib.error import HTTPError, URLError

import source_mode


class SourceMode(unittest.TestCase):
    def setUp(self):
        repo = 'example/project'
        self.base, self.head, self.merge, self.final, self.tree = [c * 40 for c in 'abcde']
        self.env = dict(GITHUB_REPOSITORY=repo, GITHUB_SHA=self.final, GITHUB_JOB='source',
                        GITHUB_WORKFLOW_REF=repo + '/.github/workflows/checks.yml@refs/heads/main',
                        GITHUB_EVENT_NAME='push', GITHUB_REF='refs/heads/main', GITHUB_EVENT_PATH='event')
        origin = dict(full_name=repo)
        ok = dict(status='completed', conclusion='success')
        self.pr = dict(number=7, merge_commit_sha=self.final, created_at='1', merged_at='4',
                       base=dict(repo=origin, ref='main', sha=self.base),
                       head=dict(repo=origin, ref='develop', sha=self.head))
        self.run = dict(ok, id=12, run_attempt=2, event='pull_request', path='.github/workflows/checks.yml',
                        repository=origin, head_repository=origin, head_branch='develop',
                        head_sha=self.head, created_at='2', updated_at='3')
        self.step = dict(ok, name='Full source refs/pull/7/merge main ' + self.merge)
        self.job = dict(ok, name='source', head_sha=self.head, run_id=12, run_attempt=2, steps=[self.step])
        self.tested = dict(sha=self.merge, tree=dict(sha=self.tree),
                           parents=[dict(sha=self.base), dict(sha=self.head)])
        self.responses = [[self.pr], dict(total_count=1, workflow_runs=[self.run]), dict(jobs=[self.job]), self.tested]
        sleeper = patch.object(source_mode.time, 'sleep')
        self.sleep = sleeper.start()
        self.addCleanup(sleeper.stop)

    def push(self, responses=None, *, raw=None):
        if raw is None:
            raw = f'tree {self.tree}\nparent {self.base}\nparent {self.head}\n\nmessage'.encode()
        self.request = Mock(side_effect=self.responses if responses is None else responses)
        with patch.object(source_mode.Path, 'read_bytes', return_value=json.dumps({'before': self.base}).encode()), \
             patch.object(source_mode.subprocess, 'check_output', return_value=raw), patch('builtins.print'):
            return source_mode.select(self.env, self.request)

    def test_only_development_pr_is_fast(self):
        for base, expected in [('develop', 'source-only'), ('main', 'full'), ('other', 'full')]:
            env = dict(self.env, GITHUB_EVENT_NAME='pull_request', GITHUB_BASE_REF=base)
            self.assertEqual(source_mode.select(env)[0], expected)

    def test_successful_full_step_on_identical_merge(self):
        mode, note = self.push()
        self.assertEqual(mode, 'source-only')
        self.assertIn('https://github.com/example/project/actions/runs/12/attempts/2', note)
        self.sleep.assert_not_called()

    def test_direct_main_commit_requires_full_checks_without_pr_reuse(self):
        raw = f'tree {self.tree}\nparent {self.base}\n\nmessage'.encode()
        self.assertEqual(self.push(raw=raw)[0], 'full')
        self.request.assert_not_called()

    def test_release_reuse_requires_exact_parent_and_inputs(self):
        digest = '247d6d37e76d09bb9052801aed82ea70a22e34a742e4ee0d6e87d426fdf3b92b'
        with patch.object(source_mode, 'source_inputs', return_value=digest) as inputs:
            raw = f'tree {self.tree}\nparent {self.base}\n\nmessage'.encode()
            self.assertEqual(self.push(raw=raw)[0], 'full')
            inputs.assert_not_called()
            self.base = 'b1acc72ee21f4ba65d606b9136d04cb06584c72d'
            raw = f'tree {self.tree}\nparent {self.base}\n\nmessage'.encode()
            mode, note = self.push(raw=raw)
            self.assertEqual(mode, 'source-only')
            self.assertIn('53213084714/attempts/1', note)
            inputs.assert_called_once_with(self.tree)
            inputs.return_value = '0' * 64
            self.assertEqual(self.push(raw=raw)[0], 'full')

    def test_source_inputs_bind_modes_and_paths_outside_exact_exclusions(self):
        def digest(entry):
            with patch.object(source_mode.subprocess, 'check_output', return_value=entry):
                return source_mode.source_inputs(self.tree)
        row = b'100644 blob ' + b'a' * 40 + b'\t'
        product = row + b'src/main.rs\0'
        self.assertEqual(digest(product), digest(product + row + b'.github/source_mode.py\0'))
        self.assertNotEqual(digest(product), digest(product + row + b'.github/source_mode.py.bak\0'))
        self.assertNotEqual(digest(product), digest(product.replace(b'100644', b'100755')))
        self.assertNotEqual(digest(product), digest(product.replace(b'a' * 40, b'b' * 40)))

    def test_direct_main_commit_requires_previous_tip_and_valid_tree(self):
        for parent, tree in [(self.head, self.tree), (self.base, 'malformed')]:
            raw = f'tree {tree}\nparent {parent}\n\nmessage'.encode()
            with self.subTest(parent=parent, tree=tree), self.assertRaisesRegex(SystemExit, 'without compilation'):
                self.push(raw=raw)
            self.request.assert_not_called()

    def test_only_a_proven_different_tree_recompiles_after_merge(self):
        self.tested['tree']['sha'] = 'f' * 40
        self.assertEqual(self.push()[0], 'full')
        self.tested['parents'].reverse()
        with self.assertRaisesRegex(SystemExit, 'without compilation'):
            self.push()

    def test_transient_errors_retry_only_the_failed_request_then_reuse(self):
        errors = [HTTPError('url', 503, 'unavailable', {}, None), URLError('temporary')]
        mode, _ = self.push(self.responses[:2] + errors + self.responses[2:])
        self.assertEqual(mode, 'source-only')
        self.assertEqual(self.sleep.call_args_list, [call(2), call(4)])
        jobs = call('example/project/actions/runs/12/attempts/2/jobs')
        self.assertEqual(self.request.call_args_list[2:5], [jobs] * 3)
        self.assertEqual(self.request.call_count, 6)

    def test_exhausted_or_permanent_errors_stop_without_a_mode(self):
        for code, headers, attempts in [(503, {}, 3), (429, {'Retry-After': '8'}, 3),
                                        (429, {'Retry-After': '60'}, 1), (403, {}, 1), (404, {}, 1)]:
            with self.subTest(code=code, headers=headers):
                self.sleep.reset_mock()
                error = HTTPError('url', code, 'unavailable', headers, None)
                with self.assertRaisesRegex(SystemExit, f'tested merge failed .*HTTP {code}.*without compilation'):
                    self.push(self.responses[:3] + [error] * 4)
                self.assertEqual(self.request.call_count, 3 + attempts)
                self.assertEqual(self.sleep.call_count, attempts - 1)
                if attempts == 3 and code == 429:
                    self.assertEqual(self.sleep.call_args_list, [call(8), call(8)])

    def test_unrelated_or_incomplete_evidence_is_not_reusable(self):
        for obj, key, wrong in [
            (self.pr, 'merge_commit_sha', self.head), (self.pr['base'], 'ref', 'develop'),
            (self.pr['head'], 'repo', dict(full_name='fork/project')), (self.run, 'event', 'push'),
            (self.run, 'path', 'other'), (self.run, 'updated_at', '5'), (self.run, 'conclusion', 'failure'),
            (self.run, 'head_sha', self.base), (self.job, 'run_attempt', 1), (self.job, 'conclusion', 'skipped'),
            (self.step, 'conclusion', 'skipped'), (self.step, 'name', 'Source contracts'),
            (self.job, 'steps', [self.step, self.step]), (self.tested['tree'], 'sha', 'malformed'),
            (self.responses[1], 'total_count', 2), (self.responses[1], 'workflow_runs', []),
            (self.tested['parents'][0], 'sha', self.head), (self.tested, 'sha', self.final),
        ]:
            with self.subTest(key=key, wrong=wrong), patch.dict(obj, {key: wrong}):
                with self.assertRaisesRegex(SystemExit, 'without compilation'):
                    self.push()
                self.sleep.assert_not_called()

    def test_missing_or_unreadable_event_stops_without_a_mode(self):
        for failure in [OSError(), ValueError(), KeyError()]:
            with patch.object(source_mode.Path, 'read_bytes', side_effect=failure), patch('builtins.print'):
                with self.assertRaisesRegex(SystemExit, 'without compilation'):
                    source_mode.select(self.env)
