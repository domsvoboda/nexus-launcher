"""Report aggregate Tolgee drift, never remote texts, filenames, headers or keys."""
import hashlib
import http.client
import io
import json
import os
import sys
import zipfile
from pathlib import Path
from urllib.parse import urlencode


TAGS = 'cs de en es fi fr it ja nl pl-PL pt-BR ru sv uk zh-CN zh-Hant'.split()
TOLGEE_TAGS = {'fi': 'fi-FI', 'zh-CN': 'zh-Hans'}
NATIVE_FILES = {remote + '.json': local + '.json' for local, remote in TOLGEE_TAGS.items()}
HOST = 'app.tolgee.io'
ROUTE = '/v2/projects/36162/export?' + urlencode(dict(
    format='JSON_I18NEXT', messageFormat='I18NEXT', structureDelimiter='',
    fileStructureTemplate='ns-{namespace}/{languageTag}.{extension}',
    languages=[TOLGEE_TAGS.get(tag, tag) for tag in TAGS], supportArrays='false', zip='true',
    filterState=['TRANSLATED', 'REVIEWED']), doseq=True)
LIMIT = 12 * 1024 * 1024
MEMBER = 2 * 1024 * 1024


class Problem(Exception):
    """Only constant diagnostic messages and numeric HTTP statuses."""


def download():
    key = os.environ.pop('TOLGEE_REVIEW_API_KEY', '')
    if not key:
        raise Problem('Repository review secret is unavailable.')
    # Direct TLS connection. No proxy lookup, redirects, retries or alternate hosts.
    conn = http.client.HTTPSConnection(HOST, timeout=40)
    try:
        conn.request('GET', ROUTE, headers={'X-API-Key': key, 'Accept': '*/*'})
        response = conn.getresponse()
        if response.status != 200:
            raise Problem(f'Tolgee export failed: HTTP {response.status:d}.')
        blob = response.read(LIMIT + 1)
        if len(blob) > LIMIT:
            raise Problem('Export exceeds size limit.')
        return blob
    finally:
        conn.close()


def catalog(data):
    def object_pairs(pairs):
        value = dict(pairs)
        if len(value) != len(pairs):
            raise Problem('Duplicate JSON key.')
        return value
    value = json.loads(data.decode('utf-8'), object_pairs_hook=object_pairs)
    if not isinstance(value, dict) or not all(isinstance(s, str) for s in value.values()):
        raise Problem('Expected a flat string catalogue.')
    return value


def compare(blob, directory):
    expected = {tag + '.json' for tag in TAGS}
    if {p.name for p in directory.glob('*.json')} != expected:
        raise Problem('Native catalogue language list changed; update comparison.')
    with zipfile.ZipFile(io.BytesIO(blob)) as archive:
        files = archive.infolist()
        if (len(files) > 4096 or sum(f.file_size for f in files) > 16 * 1024 * 1024
                or len({f.filename for f in files}) != len(files)):
            raise Problem('Unexpected archive layout or size.')
        remote = {}
        named = 0
        for f in files:
            parts = f.filename.split('/')
            name = NATIVE_FILES.get(parts[-1], parts[-1])
            if (f.orig_filename != f.filename or len(parts) < 2 or not parts[0].startswith('ns-')
                    or any(p in ('', '.', '..') or '\\' in p for p in parts) or name not in expected
                    or f.file_size > MEMBER
                    or f.compress_type not in (zipfile.ZIP_DEFLATED, zipfile.ZIP_STORED)):
                raise Problem('Unexpected archive member.')
            if parts[:-1] != ['ns-']:
                named += 1
                continue  # never parse or merge named namespace files
            if name in remote:
                raise Problem('Conflicting export language aliases.')
            remote[name] = catalog(archive.read(f))  # never extract to disk
    if not remote.get('en.json'):
        raise Problem('Export did not include nonempty English source.')
    native = {name: catalog((directory / name).read_bytes()) for name in expected}
    source = native['en.json']
    stable = {k for k in source if remote['en.json'].get(k) == source[k]}
    rows = []
    for tag in TAGS:
        name = tag + '.json'
        if name not in remote:
            rows.append({'language': tag, 'status': 'not exported'})
            continue
        a, b = native[name], remote[name]
        changed = {k for k in a.keys() & b if a[k] != b[k]}
        rows.append(dict(language=tag, raw_text_equal=len(a.keys() & b) - len(changed),
                         native_only=len(a.keys() - b), export_only=len(b.keys() - a),
                         raw_text_different=len(changed), **({} if tag == 'en' else {
                             'new_or_raw_different_on_raw_equal_english': len(((b.keys() - a) | changed) & stable)})))
    return {'comparison': 'Default namespace only; exact decoded JSON strings. Export formatting (e.g. plural placeholders) can differ without a source edit. Counts do not establish staleness, approval or import eligibility.',
            'named_namespace_files_ignored': named,
            'export_sha256': hashlib.sha256(blob).hexdigest(), 'catalogues': rows}


def main():
    try:
        report = compare(download(), Path(__file__).resolve().parents[1] / 'locales')
        print(json.dumps(report, indent=2))
        return 0
    except Problem as exc:
        print(str(exc), file=sys.stderr)
    except Exception:
        # Exception messages can contain response data; do not log them.
        print('Unable to fetch or validate the export or native catalogues.', file=sys.stderr)
    return 1


if __name__ == '__main__':
    sys.exit(main())
