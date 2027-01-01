import ast
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import textwrap
import unittest
from unittest.mock import patch

import tolgee_pr as pr
import tolgee_sync as sync


def cell(text=None, state=None, active=(), outdated=False):
    return dict(text=text, state=state or ('TRANSLATED' if text else 'UNTRANSLATED'),
                active=active, outdated=outdated, id=1)


def row(en='Hi {name}', **extra):
    cells = {sync.TOLGEE_TAGS.get(t, t): cell() for t in sync.TAGS}
    cells.update(en=cell(en), **extra)
    return dict(name='hi', cells=cells, id=1)


class Sync(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.d = Path(temp.name)
        self.data = {t: {} for t in sync.TAGS}
        self.data.update(en={'hi': 'Hi {{name}}'}, cs={'hi': 'Ahoj {{name}}'})
        self.save()
        self.snapshot = dict(rows={'hi': row()}, languages=list(row()['cells']))
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))

    def save(self):
        for t, values in self.data.items():
            (self.d / (t + '.json')).write_text(json.dumps(values))

    def test_native_validation_and_fallback_contract(self):
        data = sync.local(sync.ROOT / 'locales')
        sync.check_sources(sync.ROOT, data['en'])
        self.assertIn('library.count_few', data['cs'])
        self.assertEqual(sync.english(data['en'], 'library.count_few'), data['en']['library.count_other'])
        self.assertIsNone(sync.english(data['en'], 'unknown_few'))
        self.assertEqual(sync.local(self.d)['es'], {})
        (self.d / 'es.json').write_text('{"hi":"hola","hi":"hola {{name}}"}')
        with self.assertRaises(sync.Problem):
            sync.local(self.d)

    def test_source_reference_checks(self):
        (self.d / 'src').mkdir()
        (self.d / 'ui').mkdir()
        src = self.d / 'src/test.rs'
        src.write_text('t.t("absent")')
        with self.assertRaises(sync.Problem):
            sync.check_sources(self.d, {})
        src.write_text('t.t_count("n", 2, &[])')
        with self.assertRaises(sync.Problem):
            sync.check_sources(self.d, {'n_one': 'one'})
        for value in ('lang.text("Unmapped label")', 'ui.set_banner_title("Unmapped label".into())'):
            src.write_text(value)
            with self.assertRaises(sync.Problem):
                sync.check_sources(self.d, {})
        src.write_text('lang.text("Mapped")')
        sync.check_sources(self.d, {'title': 'Mapped'})
        src.write_text('')
        (self.d / 'ui/test.slint').write_text('Text { text: active ? "Hardcoded text" : root.title; }')
        with self.assertRaises(sync.Problem):
            sync.check_sources(self.d, {'n_one': 'one', 'n_other': 'other'})

    def test_inventory_includes_unshipped_locales_and_pending(self):
        self.snapshot['languages'].append('ar')
        self.snapshot['rows']['hi']['cells'].update(ar=cell('Hello {name}'), es=cell(active=[(1, 'Hola')]))
        inventory = sync.parity(self.data, self.snapshot)
        self.assertIsNone(inventory['ar']['native'])
        self.assertEqual(inventory['ar']['remote_only'], 1)
        self.assertEqual(inventory['cs']['local_only'], 1)
        self.assertEqual(inventory['es']['fallback'], 1)
        self.assertEqual(inventory['es']['suggestions'], 1)
        self.assertEqual(inventory['zh-Hans']['native'], 'zh-CN')
        self.assertEqual(inventory['fi-FI']['native'], 'fi')

    def test_parameters_are_counted_and_literal_commands_preserved(self):
        en = 'Run {{player-name}} {{player-name}} %command% https://example.org'
        sync.validate(sync.native(sync.wire(en)), en)
        for value in (en.replace('%command%', ''), en.replace('player-name', 'player_name'),
                      en.replace('{{player-name}}', '', 1), en + ' {count, plural, other {x}}',
                      en + '\u202e', en.replace('org', 'com'), en + '<b>', ' '):
            with self.subTest(value=value), self.assertRaises(sync.Problem):
                sync.validate(value, en)

    def test_status_export_and_locale_mapping(self):
        self.snapshot['rows']['hi'] = row(**{
            'zh-Hans': cell('你好 {name}', 'REVIEWED'), 'zh-Hant': cell('您好 {name}'),
            'fi-FI': cell('Hei {name}', active=[(1, 'other')]), 'cs': cell('Čau {name}'),
            'es': cell(active=[(1, 'Hola {name}')]), 'fr': cell('Salut {name}', outdated=True),
            'nl': cell('Hallo')})
        plan = sync.plan(self.data, self.snapshot)
        self.assertEqual(set(plan['add']), {'fi', 'zh-CN', 'zh-Hant'})
        self.assertEqual(plan['outdated'], [['fr', 'hi']])
        self.assertEqual(plan['invalid'], [['nl', 'hi']])
        with patch.object(sync, 'fetch', return_value=self.snapshot):
            sync.run('export', self.d, 'base')
            current = sync.local(self.d)
            self.assertEqual(current['cs'], self.data['cs'])
            self.assertEqual(current['fi']['hi'], 'Hei {{name}}')
            self.assertNotIn('hi', current['es'])
            self.assertNotIn('hi', current['fr'])
            self.assertNotIn('hi', current['nl'])
            proof = sync.digest(['export', 'base', current, self.snapshot])
            with self.assertRaises(sync.Problem):
                sync.run('export', self.d, 'different', proof)
            with self.assertRaises(sync.Problem):
                sync.run('export', self.d, 'base', sync.digest(['source', 'base', current, self.snapshot]))
            sync.run('export', self.d, 'base', proof)
            self.assertEqual(sync.local(self.d)['cs']['hi'], 'Čau {{name}}')
            self.assertFalse(sync.plan(sync.local(self.d), self.snapshot)['replace'])

    @patch.object(sync, 'check_sources')  # fixture catalogues do not implement launcher UI
    def test_release_checks_shipped_status_not_just_identical_text(self, check):
        self.snapshot['languages'].append('ar')
        self.snapshot['rows']['hi'] = row(cs=cell('Ahoj {name}', active=[(1, 'Čau {name}')]),
                                          ar=cell('Hi {name}', outdated=True))
        with patch.object(sync, 'fetch', return_value=self.snapshot):
            for stale in (False, True):
                self.snapshot['rows']['hi']['cells']['cs']['outdated'] = stale
                proof = sync.digest(['release', 'base', self.data, self.snapshot])
                stats = sync.parity(self.data, self.snapshot)['cs']
                self.assertEqual(stats['same'], 1)
                self.assertEqual(stats['shipped_outdated'], int(stale))
                with self.subTest(stale=stale), (self.assertRaises(sync.Problem) if stale else contextlib.nullcontext()):
                    sync.run('release', self.d, 'base', proof)

    @patch.object(sync, 'check_sources')  # fixture catalogues do not implement launcher UI
    def test_release_requires_fresh_complete_match(self, check):
        with patch.object(sync, 'fetch', return_value=self.snapshot):
            with self.assertRaises(sync.Problem):
                sync.run('release', self.d, 'base', sync.digest(['release', 'base', self.data, self.snapshot]))
            self.snapshot['rows']['hi']['cells']['cs'] = cell('Ahoj {name}')
            proof = sync.digest(['release', 'base', self.data, self.snapshot])
            sync.run('release', self.d, 'base', proof)
            check.assert_called_with(sync.ROOT, self.data['en'])
            self.snapshot['rows']['hi']['cells']['es']['active'] = [(1, 'Hola {name}')]
            with self.assertRaises(sync.Problem):
                sync.run('release', self.d, 'base', proof)
            self.snapshot['rows']['hi'] = row('Old {name}', cs=cell('Čau {name}'))
            self.assertFalse(sync.plan(self.data, self.snapshot)['replace'])
            with self.assertRaises(sync.Problem):
                sync.run('release', self.d, 'base', sync.digest(['release', 'base', self.data, self.snapshot]))

    @patch.dict(os.environ, GITHUB_ACTIONS='true')
    @patch.object(subprocess, 'check_output', return_value=b'base\trefs/heads/develop\n')
    def test_missing_source_only_after_review_and_verified_afterwards(self, command):
        self.data['en']['new'] = 'Hi {{who}}!'
        self.save()
        report = sync.plan(self.data, self.snapshot)
        self.assertEqual(report['similar'], [['hi', 'new']])
        proof = sync.digest(['source', 'base', self.data, self.snapshot])
        with patch.object(sync, 'fetch', return_value=self.snapshot), patch.object(sync, 'request') as request:
            with self.assertRaises(sync.Problem):
                sync.run('source', self.d, 'base', 'wrong')
            request.assert_not_called()
            with self.assertRaises(sync.Problem):  # server accepted request but new key is absent
                sync.run('source', self.d, 'base', proof)
            request.assert_called_once_with('keys/import', {'new': 'Hi {{who}}!'})
            command.return_value = b'changed\trefs/heads/develop\n'
            with self.assertRaises(sync.Problem):
                sync.run('source', self.d, 'base', proof)
            self.assertEqual(request.call_count, 1)
            command.return_value = b'base\trefs/heads/develop\n'
        after = dict(rows=dict(self.snapshot['rows'], new=row('Hi {who}!')))
        with patch.object(sync, 'fetch', side_effect=[self.snapshot, after]), patch.object(sync, 'request'):
            sync.run('source', self.d, 'base', proof)

    @patch.dict(os.environ, {'TOLGEE_SOURCE_API_KEY': 'fixture'})
    @patch.object(sync.http.client, 'HTTPSConnection')
    def test_non_destructive_endpoint_and_no_redirects(self, https):
        conn = https.return_value
        response = conn.getresponse.return_value
        response.status = 302
        with self.assertRaises(sync.Problem):
            sync.request('translations')
        self.assertNotIn('X-API-Key', conn.request.call_args.kwargs['headers'])
        self.assertEqual(conn.request.call_count, 1)
        response.status = 200
        response.read.return_value = b''
        sync.request('keys/import', {'new': 'Hi {{who}}'})
        self.assertEqual(conn.request.call_args.args, ('POST', '/v2/projects/36162/keys/import'))
        self.assertEqual(json.loads(conn.request.call_args.kwargs['body']),
                         {'keys': [{'name': 'new', 'translations': {'en': 'Hi {who}'}}]})
        with self.assertRaises(sync.Problem):
            sync.request('translations', {'new': 'Hi'})

    def test_pages_and_alias_collision_fail_closed(self):
        with patch.object(sync, 'request', return_value=dict(page=dict(number=0, size=100,
                totalElements=2, totalPages=1), _embedded={'keys': [{}]})), self.assertRaises(sync.Problem):
            sync.pages('translations', 'keys')
        langs = [dict(tag=sync.TOLGEE_TAGS.get(t, t), base=t == 'en', id=i) for i, t in enumerate(sync.TAGS)]
        remote = dict(keyIsPlural=False, keyNamespace=None, branch='main', keyId=1,
                      keyName=next(iter(sync.ALIASES)), translations={})
        for tag, c in row()['cells'].items():
            remote['translations'][tag] = dict(c, activeSuggestionCount=0, suggestions=[])
        second = dict(remote, keyId=2, keyName=sync.ALIASES[remote['keyName']])
        with patch.object(sync, 'pages', side_effect=[langs, [remote, second]]), self.assertRaises(sync.Problem):
            sync.fetch()
        remote['translations']['en']['activeSuggestionCount'] = 1
        with patch.object(sync, 'pages', side_effect=[langs, [remote]]), self.assertRaises(sync.Problem):
            sync.fetch()

    def test_publish_and_update_never_force_or_duplicate(self):
        self.data['es']['hi'] = 'Hola {{name}}'
        self.save()
        for previous in (None, 'old'):
            with self.subTest(previous=previous):
                self.mock_publish(previous)
        self.mock_publish('old', merged=True)

    def mock_publish(self, previous, moved=False, merged=False):
        writes = []
        state = {'sha': previous, 'open': bool(previous) and not merged}
        def api(path, method='GET', **params):
            if method != 'GET':
                writes.append((method, path))
            if path.startswith('pulls?state=open'):
                return [] if not state['open'] else [dict(number=1, head=dict(repo=dict(full_name=pr.REPO),
                    ref=pr.BRANCH, sha=state['sha']), base=dict(ref='develop'), body=pr.MARKER)]
            if path.startswith('git/matching'):
                return [dict(ref='refs/heads/' + pr.BRANCH, object=dict(sha=previous))] if previous else []
            if path.startswith('pulls?state=closed'):
                return [dict(merged_at='today', head=dict(sha=previous), body=pr.MARKER)]
            if path.startswith('commits/'):
                return dict(commit=dict(message=pr.TITLE, tree=dict(sha='oldtree')),
                            author=dict(login='domsvoboda'), committer=dict(login='domsvoboda'))
            if path == 'git/ref/heads/develop':
                return dict(object=dict(sha='moved' if moved else 'base'))
            if path == 'git/trees':
                self.assertEqual([x['path'] for x in params['tree']], ['locales/es.json'])
                return dict(sha='newtree')
            if path == 'git/commits':
                self.assertEqual(params['parents'], ['base', previous] if previous else ['base'])
                return dict(sha='new')
            if path.startswith('git/refs'):
                self.assertFalse(params.get('force'))
                state['sha'] = params['sha']
            elif path == 'pulls':
                self.assertEqual(params['base'], 'develop')
                state['open'] = True
            else:
                self.fail(path)
        def git(*args):
            if args[1] == 'show':
                if 'es.json' in args[2]:
                    return b'{}'
                return (self.d / Path(args[2]).name).read_bytes()
            return b'base'
        with patch.object(pr, 'api', api), patch.object(pr, 'command', git), patch.object(pr, 'previous_delta'):
            if moved:
                with self.assertRaises(sync.Problem):
                    pr.publish('base', self.d)
                self.assertFalse(writes)
            else:
                pr.publish('base', self.d)
                self.assertEqual(writes.count(('POST', 'pulls')), 0 if previous and not merged else 1)
                self.assertEqual(writes.count(('PATCH', 'git/refs/heads/' + pr.BRANCH)), int(bool(previous)))

    def test_moving_base_and_pending_edit_guard(self):
        self.data['es']['hi'] = 'Hola {{name}}'
        self.save()
        self.mock_publish(None, moved=True)
        self.data['es'].clear()
        with patch.object(pr, 'command', side_effect=[b'', b'old', b'locales/es.json\0', b'{}',
                b'{"hi":"Hola {{name}}"}', b'{}']), self.assertRaises(sync.Problem):
            pr.previous_delta('base', 'old', self.data)

    def test_no_changes_no_writes(self):
        with patch.object(pr, 'api', return_value=[]) as api, patch.object(pr, 'command',
                side_effect=lambda *a: (self.d / Path(a[-1]).name).read_bytes()):
            pr.publish('base', self.d)
            api.assert_called_once()
            self.assertEqual(len(api.call_args.args), 1)


class WorkflowGates(unittest.TestCase):
    def setUp(self):
        workflows = sync.ROOT / '.github/workflows'
        sync_jobs = (workflows / 'translation-sync.yml').read_text().split('jobs:\n')[1]
        self.plan, self.writer = sync_jobs.split('  sync:\n')
        self.guide = (workflows / 'translation-guidance.yml').read_text().split('jobs:\n')[1]

    def allowed(self, job, mode='', event='workflow_dispatch', enabled='', branch='main', repo=pr.REPO, draft=False):
        # Interpret only the comparisons and boolean operators used in these job guards.
        values = {'github.repository': repo, 'github.ref': 'refs/heads/' + branch,
                  'github.event_name': event, 'inputs.mode': mode, 'vars.TOLGEE_SYNC_ENABLED': enabled,
                  'github.event.pull_request.draft': draft}
        guard = ' '.join(job.split('    if: >-\n')[1].split('\n    runs-on:')[0].split('\n    environment:')[0].split())
        def matches(node):
            if isinstance(node, ast.BoolOp):
                return (all if isinstance(node.op, ast.And) else any)(matches(x) for x in node.values)
            if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.Not):
                return not values[ast.unparse(node.operand)]
            self.assertIsInstance(node, ast.Compare)
            self.assertEqual(len(node.ops), 1)
            self.assertIsInstance(node.ops[0], ast.Eq)
            return values[ast.unparse(node.left)] == ast.literal_eval(node.comparators[0])
        return matches(ast.parse(guard.replace('&&', 'and').replace('||', 'or').replace('!', 'not '), mode='eval').body)

    def test_writes_require_main_and_explicit_opt_in(self):
        for mode, event in [('source', 'workflow_dispatch'), ('export', 'workflow_dispatch'), ('', 'schedule')]:
            with self.subTest(mode=mode, event=event):
                for disabled in ('', 'false'):
                    self.assertFalse(self.allowed(self.writer, mode, event, disabled))
                self.assertTrue(self.allowed(self.writer, mode, event, 'true'))
                self.assertFalse(self.allowed(self.writer, mode, event, 'true', branch='develop'))
                self.assertFalse(self.allowed(self.writer, mode, event, 'true', repo='fork/launcher'))
        self.assertFalse(self.allowed(self.writer, 'plan', enabled='true'))
        self.assertFalse(self.allowed(self.writer, 'source', 'pull_request', 'true'))
        self.assertTrue(self.allowed(self.plan, 'plan'))
        self.assertFalse(self.allowed(self.plan, 'plan', branch='develop'))
        self.assertNotIn('secrets.', self.plan)
        self.assertNotIn('environment:', self.plan)
        self.assertIn("environment: ${{ inputs.mode == 'source' && 'tolgee-source' || 'tolgee-export' }}", self.writer)
        self.assertEqual(self.writer.count('secrets.'), 2)

    def test_guidance_requires_opt_in_even_on_develop(self):
        for enabled, draft, expected in [('', False, False), ('false', False, False),
                                         ('true', False, True), ('true', True, False)]:
            self.assertEqual(self.allowed(self.guide, event='pull_request_target', enabled=enabled,
                                          branch='develop', draft=draft), expected)


class Guidance(unittest.TestCase):
    def test_metadata_only_advice(self):
        workflow = (sync.ROOT / '.github/workflows/translation-guidance.yml').read_text()
        self.assertNotIn('checkout@', workflow)
        self.assertNotIn('secrets.', workflow)
        code = textwrap.dedent(workflow.split("<<'PY'\n")[1]).rsplit('\nPY', 1)[0]
        for files, comments, expected in [([{'filename': 'locales/pl-PL.json'}], [], True),
                ([{'filename': 'locales/zh-Hant.json'}], [{'user': {'login': 'github-actions[bot]'},
                  'body': '<!-- nexus-translation-guide -->'}], False),
                ([{'filename': 'locales/cs.json'}, {'filename': 'src/code.rs'}], [], False),
                ([{'filename': 'locales/en.json'}], [], False),
                ([{'filename': 'locales/de.json', 'previous_filename': 'src/code.rs'}], [], False)]:
            info = dict(state='open', draft=False, changed_files=len(files),
                        head=dict(repo=None, ref='arbitrary', sha='fixture'))
            with self.subTest(files=files), patch.dict(os.environ, NUMBER='123'), patch.object(
                    subprocess, 'check_output', side_effect=[json.dumps(x) for x in
                    [info, [files], [[], comments], info, {}]]) as run:
                with contextlib.suppress(SystemExit):
                    exec(code, {})
                self.assertEqual(any('-f' in c.args[0] for c in run.call_args_list), expected)
