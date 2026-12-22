import io
import json
import os
import unittest
import zipfile
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

import tolgee_compare as tc


ROOT = Path(__file__).resolve().parents[1]


def archive(entries):
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, 'w', compression=zipfile.ZIP_DEFLATED) as z:
        for name, value in entries.items():
            z.writestr(name if '/' in name else 'ns-/' + name, value)
    return stream.getvalue()


class Compare(unittest.TestCase):
    def test_native_integration(self):
        files = {f.name: f.read_bytes() for f in (ROOT / 'locales').glob('*.json')}
        report = tc.compare(archive(files), ROOT / 'locales')
        self.assertEqual(len(report['catalogues']), 16)
        self.assertIn('uk', tc.TAGS)
        self.assertEqual({row['language'] + '.json' for row in report['catalogues']}, set(files))
        for row in report['catalogues']:
            self.assertEqual(row['raw_text_equal'], len(json.loads(files[row['language'] + '.json'])))
            self.assertEqual(row['raw_text_different'] + row['native_only'] + row['export_only'], 0)
        en = json.loads(files['en.json'])
        cs = json.loads(files['cs.json'])
        stable, unstable = list(cs.keys() & en.keys())[:2]
        en[unstable] += '!'
        cs[stable] += '!'
        cs[unstable] += '!'
        diff = tc.compare(archive({'en.json': json.dumps(en), 'cs.json': json.dumps(cs)}), ROOT / 'locales')
        rows = {r['language']: r for r in diff['catalogues']}
        self.assertEqual(rows['cs']['raw_text_different'], 2)
        self.assertEqual(rows['cs']['new_or_raw_different_on_raw_equal_english'], 1)
        self.assertEqual(rows['de']['status'], 'not exported')

    def test_project_language_aliases_do_not_merge_conflicts(self):
        files = {f.name: f.read_bytes() for f in (ROOT / 'locales').glob('*.json')}
        files['fi-FI.json'] = files.pop('fi.json')
        files['zh-Hans.json'] = files.pop('zh-CN.json')
        report = tc.compare(archive(files), ROOT / 'locales')
        rows = {r['language']: r for r in report['catalogues']}
        for tag in ('fi', 'zh-CN', 'zh-Hant', 'uk'):
            self.assertGreater(rows[tag]['raw_text_equal'], 0)
        files['fi.json'] = files['fi-FI.json']
        with self.assertRaises(tc.Problem):
            tc.compare(archive(files), ROOT / 'locales')

    def test_plural_roundtrip_is_raw_difference_not_source_edit(self):
        en = json.loads((ROOT / 'locales/en.json').read_bytes())
        k = next(k for k in en if k.endswith('_one') and '{{count}}' in en[k])
        en[k] = en[k].replace('{{count}}', '{{count, number}}')
        report = tc.compare(archive({'en.json': json.dumps(en), 'cs.json': json.dumps({k: '...'})}), ROOT / 'locales')
        rows = {r['language']: r for r in report['catalogues']}
        self.assertEqual(rows['en']['raw_text_different'], 1)
        self.assertEqual(rows['cs']['new_or_raw_different_on_raw_equal_english'], 0)

    def test_named_namespaces_are_never_compared_as_default(self):
        en = (ROOT / 'locales/en.json').read_bytes()
        report = tc.compare(archive({'ns-community/en.json': '{"k":"v"}', 'en.json': en}), ROOT / 'locales')
        self.assertEqual(report['named_namespace_files_ignored'], 1)
        self.assertEqual(next(r for r in report['catalogues'] if r['language'] == 'en')['export_only'], 0)
        with self.assertRaises(tc.Problem):
            tc.compare(archive({'ns-community/en.json': en}), ROOT / 'locales')

    def test_invalid_export(self):
        for files in ({'../en.json': '{}'}, {'en.json': '{"x":"1","x":"2"}'},
                      {'en.json': '{"x":{}}'}, {'en.json': '{}'}, {'en.json': b'x' * (tc.MEMBER + 1)}):
            with self.subTest(), self.assertRaises(tc.Problem):
                tc.compare(archive(files), ROOT / 'locales')

    @patch.dict(os.environ, {'TOLGEE_REVIEW_API_KEY': 'fixture'})
    @patch.object(tc.http.client, 'HTTPSConnection')
    def test_fixed_request(self, connection):
        conn = connection.return_value
        response = conn.getresponse.return_value
        response.status = 200
        response.read.return_value = b'snapshot'
        self.assertEqual(tc.download(), b'snapshot')
        connection.assert_called_once_with('app.tolgee.io', timeout=40)
        method, path = conn.request.call_args.args
        self.assertEqual((method, urlsplit(path).path), ('GET', '/v2/projects/36162/export'))
        query = parse_qs(urlsplit(path).query, keep_blank_values=True)
        self.assertEqual(query['filterState'], ['TRANSLATED', 'REVIEWED'])
        self.assertEqual(query['languages'], 'cs de en es fi-FI fr it ja nl pl-PL pt-BR ru sv uk zh-Hans zh-Hant'.split())
        self.assertEqual(query['fileStructureTemplate'], ['ns-{namespace}/{languageTag}.{extension}'])
        self.assertEqual(query['structureDelimiter'], [''])
        self.assertNotIn('filterNamespace', query)
        self.assertEqual(conn.request.call_args.kwargs['headers']['X-API-Key'], 'fixture')
        self.assertNotIn('fixture', path)
        response.read.assert_called_once_with(tc.LIMIT + 1)
        conn.close.assert_called_once()

    def test_http_failure_does_not_follow_redirect_or_emit_body(self):
        for code in (302, 401, 403, 429):
            with self.subTest(code=code), patch.dict(os.environ, {'TOLGEE_REVIEW_API_KEY': 'fixture'}), \
                    patch.object(tc.http.client, 'HTTPSConnection') as connection, \
                    redirect_stderr(io.StringIO()) as err, redirect_stdout(io.StringIO()) as out:
                response = connection.return_value.getresponse.return_value
                response.status = code
                self.assertEqual(tc.main(), 1)
                self.assertEqual(connection.return_value.request.call_count, 1)
                response.read.assert_not_called()
                self.assertEqual(err.getvalue(), f'Tolgee export failed: HTTP {code}.\n')
                self.assertFalse(out.getvalue())

    @patch.dict(os.environ, {}, clear=True)
    @patch.object(tc.http.client, 'HTTPSConnection')
    def test_missing_secret(self, connection):
        with self.assertRaises(tc.Problem):
            tc.download()
        connection.assert_not_called()
