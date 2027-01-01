"""Nexus: export status-bearing Tolgee data and plan non-destructive changes."""
import argparse
import collections
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import unicodedata
from urllib.parse import urlencode

if __name__ == '__main__':  # python -I: trusted script directory, never the data checkout
    sys.path.insert(0, str(Path(__file__).resolve().parent))
from tolgee_compare import HOST, MEMBER, Problem, TAGS, TOLGEE_TAGS, catalog

ROOT = Path(__file__).resolve().parents[1]
PROJECT = '/v2/projects/36162/'
FINAL = {'TRANSLATED', 'REVIEWED'}
# Preserve the original translator history of the five renamed branding keys.
ALIASES = {old: old.replace('xodus_nexus', 'nexus') for old in (
    'ui.set_up_xodus_nexus_e3954fb', 'ui.loading_xodus_nexus_2e92cfd',
    'ui.start_using_xodus_nexus_0eef2be',
    'ui.welcome_to_xodus_nexus_install_a_game_from_the_s_0988d7d',
    'ui.xodus_nexus_is_built_on_xodus_but_it_is_551be13')}
ARG = re.compile(r'\{\{([^{}]+)\}\}')
ICU = re.compile(r'(?<!\{)\{([\w.-]+)\}(?!\})')
LITERAL = re.compile(r'https?://[^\s<>，。、；！]+|`[^`]+`|(?<!\w)--[a-z][a-z0-9-]*|</?[A-Za-z][^<>]*>|%command%')
UNSAFE = re.compile(r'[\x00-\x08\x0b-\x1f\x7f\u202a-\u202e\u2066-\u2069]')


def require(ok, message):
    if not ok:
        raise Problem(message)


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, ensure_ascii=False,
                                     separators=(',', ':')).encode()).hexdigest()


def native(raw):
    # Flat ICU arguments only. Never flatten nested ICU plurals or formatters.
    return ICU.sub(r'{{\1}}', raw.replace("''", "'"))


def wire(value):
    text = ARG.sub(r'{\1}', value.replace("'", "''"))
    require(native(text) == value, 'Cannot round-trip a source argument.')
    return text


def validate(text, source):
    def tokens(value):
        require(isinstance(value, str) and value.strip() and len(value) <= 16000
                and not UNSAFE.search(value) and not re.search('[{}]', ARG.sub('', value)),
                'Empty, unsafe or unsupported catalogue text.')
        return (sorted(ARG.findall(value)), sorted(t.rstrip('.,;!?') for t in LITERAL.findall(value)))
    require(tokens(text) == tokens(source), 'Placeholder, literal or markup mismatch.')


def english(en, key):
    # A target-only CLDR category (e.g. Czech library.count_few) inherits the
    # argument contract, not the text, of the English other form.
    if key not in en and key.endswith(('_few', '_many', '_zero', '_two')):
        stem = key.rsplit('_', 1)[0]
        if stem + '_one' in en:
            return en.get(stem + '_other')
    return en.get(key)


def local(directory):
    require(not directory.is_symlink() and {p.name for p in directory.glob('*.json')} ==
            {t + '.json' for t in TAGS}, 'Unexpected catalogue set.')
    data = {}
    for tag in TAGS:
        path = directory / (tag + '.json')
        require(not path.is_symlink() and path.is_file() and path.stat().st_size <= MEMBER,
                'Invalid catalogue file.')
        data[tag] = catalog(path.read_bytes())
    en = data['en']
    require(en, 'Empty English catalogue.')
    for values in data.values():
        for name, value in values.items():
            require(name.strip(), 'Empty key.')
            validate(value, english(en, name))
    return data


def check_sources(root, en):
    # Check unambiguous literal call sites. Dynamic messages and the meaning of
    # existing keys still require review; do not infer keys from arbitrary text.
    index = root / 'src/i18n.rs'
    aliases = {}
    if index.exists():
        ipc = index.read_text().partition('// Existing IPC')[2].partition('// Prefer')[0]
        aliases = dict(re.findall(r'\("([^"]+)", "([\w.]+)"\),', ipc))
        require(set(aliases.values()) <= en.keys(), 'Unknown English alias destination.')
    messages = set(en.values()) | aliases.keys()
    for path in (root / 'src').rglob('*.rs'):
        code = path.read_text()
        for key in re.findall(r'\.t(?:_values)?\(\s*"([^"\n]+)"', code):
            require(key in en, 'Missing English source for a literal lookup.')
        for stem in re.findall(r'\.t_count\(\s*"([^"\n]+)"', code):
            require(all(stem + suffix in en for suffix in ('_one', '_other')),
                    'Incomplete English plural family.')
        if path.name == 'snapshot.rs':
            locales = code.partition('const GAME_LOCALE_OVERRIDES:')[2].partition(';')[0]
            for language in re.findall(r'"([a-z]+)-[A-Z]+"', locales):
                require('language.name.' + language in en, 'Missing game language name.')
        if '_test' in path.stem:
            continue
        code = code.partition('\n#[cfg(test)]\nmod ')[0]
        for value in re.findall(r'\b(?:lang|t)(?:\(\))?\.text\(\s*"([^"\n]+)"', code):
            require(value in messages, 'Unmapped English UI message.')
        for value in re.findall(r'\bset_\w*(?:label|title|detail|message|subtitle|header|hint|note|error)'
                                r'\(\s*"([^"\n]+)"', code):
            require(value == 'Xbox' or not re.search('[a-zA-Z]{2}', value), 'Hardcoded Rust UI text.')
    for path in (root / 'ui').rglob('*.slint'):
        for expr in re.findall(r'(?<![\w-])(?:text|placeholder-text|title|accessible-label|accessible-description|'
                               r'label|hint|message|detail|subtitle|tooltip):\s*([^;]+);', path.read_text()):
            expr = re.sub(r'@image-url\("[^"\n]+"\)', '', expr)
            for text in re.findall(r'"([^"\n]*)"', expr):
                require(text == 'Nexus Launcher' or not re.search('[A-Za-z]{2}', text),
                        'Use a catalogue key for visible Slint text.')


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), 'Duplicate JSON member.')
    return obj


def request(route, additions=None):
    headers = {'Accept': 'application/json'}
    body = None
    if additions is not None:
        require(route == 'keys/import' and additions, 'Unexpected source request.')
        key = os.environ.pop('TOLGEE_SOURCE_API_KEY', '')
        require(key, 'Missing source credential.')
        headers.update({'X-API-Key': key, 'Content-Type': 'application/json'})
        body = json.dumps({'keys': [{'name': k, 'translations': {'en': wire(v)}}
                                    for k, v in sorted(additions.items())]}).encode()
    conn = http.client.HTTPSConnection(HOST, timeout=40)
    try:
        conn.request('POST' if body else 'GET', PROJECT + route, body=body, headers=headers)
        response = conn.getresponse()
        require(response.status == 200, f'Tolgee HTTP {response.status:d}. Recheck before retrying.')
        data = response.read(4 * MEMBER + 1)
        require(len(data) <= 4 * MEMBER, 'Oversized Tolgee response.')
        if body is None:
            return json.loads(data.decode(), object_pairs_hook=unique)
    finally:
        conn.close()


def pages(route, collection, **query):
    result = []
    for number in range(100):
        page = request(route + '?' + urlencode(dict(query, size=100, page=number), doseq=True))
        info = page['page']
        if not number:
            total = info['totalElements']
        batch = page['_embedded'][collection]
        require(info == dict(size=100, number=number, totalElements=total, totalPages=(total+99)//100)
                and len(batch) == min(100, total - len(result)), 'Incomplete or moving export.')
        result.extend(batch)
        if len(result) == total:
            return result
    raise Problem('Too many Tolgee pages.')


def fetch():
    # Public project. Unlike the i18next ZIP, this export carries source,
    # outdated flags and active suggestions alongside each stored translation.
    langs = pages('languages', 'languages')
    tags = {l['tag']: l['id'] for l in langs}
    require(len(tags) == len(langs) and [l['tag'] for l in langs if l['base']] == ['en']
            and {TOLGEE_TAGS.get(t, t) for t in TAGS} <= tags.keys()
            and not tags.keys() & TOLGEE_TAGS.keys(), 'Unexpected language mapping.')
    rows = {}
    last = 0
    for row in pages('translations', 'keys', languages=sorted(tags), sort='keyId,asc'):
        name = row['keyName']
        alias = ALIASES.get(name, name)
        require(row['keyId'] > last and alias not in rows and row['keyNamespace'] in (None, '')
                and row['branch'] == 'main' and row['keyIsPlural'] is False
                and row['translations'].keys() == tags.keys(), 'Ambiguous, missing or unsupported key.')
        last = row['keyId']
        cells = {}
        for tag, c in row['translations'].items():
            active = sorted((s['id'], s['translation']) for s in c['suggestions'] or [] if s['state'] == 'ACTIVE')
            require(c['state'] in FINAL | {'UNTRANSLATED'} and type(c['outdated']) is bool
                    and len(active) == c['activeSuggestionCount']
                    and (isinstance(c['text'], str) if c['state'] in FINAL else not c['text']),
                    'Incomplete translation or suggestion data.')
            cells[tag] = dict(id=c['id'], text=c['text'], state=c['state'], outdated=c['outdated'], active=active)
        rows[alias] = dict(name=name, id=last, cells=cells)
    require(rows, 'Empty export.')
    return dict(languages=tags, rows=rows)


def clean(cell):
    return cell['state'] in FINAL and not cell['outdated'] and bool(cell['text'])


def normalized(text, source):
    value = native(text)
    return value.strip() if source == source.strip() else value


def parity(data, snapshot):
    # This is an inventory, not permission to promote a cell. Keep even
    # unsupported languages, stale values and target-only plural forms visible.
    en, rows = data['en'], snapshot['rows']
    mapping = {TOLGEE_TAGS.get(tag, tag): tag for tag in TAGS}
    languages = {}
    for tag in snapshot['languages']:
        local_tag = mapping.get(tag)
        values = data.get(local_tag, {})
        cells = {key: r['cells'][tag] for key, r in rows.items()}
        stats = collections.Counter()
        for key in en.keys() | values.keys() | cells.keys():
            cell = cells.get(key)
            if cell:
                stats['suggestions'] += len(cell['active'])
                stats['outdated'] += cell['outdated']
                stats['shipped_outdated'] += cell['outdated'] and key in values
                stats[cell['state']] += 1
            remote = cell and cell['state'] in FINAL
            if key not in en and key not in values:
                stats['retired_or_unmapped'] += bool(remote)
            elif key not in values:
                stats['remote_only' if remote else 'missing_both'] += 1
            elif not remote:
                stats['local_only'] += 1
            elif values[key] == normalized(cell['text'], english(en, key)):
                stats['same'] += 1
            else:
                stats['different'] += 1
        languages[tag] = dict(native=local_tag, local=len(values),
                              fallback=len(en.keys() - values.keys()) if local_tag else None, **stats)
    return languages


def plan(data, snapshot):
    rows = snapshot['rows']
    en = data['en']
    missing = {k: en[k] for k in sorted(en.keys() - rows.keys())}
    by_text = collections.defaultdict(set)
    for k, value in [(k, native(r['cells']['en']['text'] or '')) for k, r in rows.items()] + list(en.items()):
        value = unicodedata.normalize('NFKC', value).casefold()
        by_text[re.sub(r'[\W_]+', '', ARG.sub('arg', value))].add(k)
    similar = [sorted(names) for names in by_text.values() if len(names) > 1 and names & missing.keys()]
    result = dict(missing=missing, similar=similar, drift={}, add={}, replace={}, invalid=[], outdated=[])
    for k in sorted(en.keys() & rows.keys()):
        cells = rows[k]['cells']
        source = cells['en']
        if not clean(source) or native(source['text']) != en[k]:
            result['drift'][k] = [source['text'], en[k]]
            continue
        for tag in TAGS:
            if tag == 'en':
                continue
            cell = cells[TOLGEE_TAGS.get(tag, tag)]
            if cell['state'] not in FINAL:
                continue
            if cell['outdated']:
                result['outdated'].append([tag, k])
                continue
            text = normalized(cell['text'], en[k])
            try:
                validate(text, en[k])
                require(not re.search(r'xodus[ _-]?nexus', text, re.I), 'Retired brand.')
            except Problem:
                result['invalid'].append([tag, k])
                continue
            old = data[tag].get(k)
            if old != text:
                bucket = 'add' if old is None else 'replace'
                result[bucket].setdefault(tag, {})[k] = text
    return result


def counts(report):
    return {k: sum(map(len, v.values())) if k in ('add', 'replace') else len(v) for k, v in report.items()}


def run(mode, directory, revision, review='', details=None):
    data = local(directory)
    if mode == 'check':
        check_sources(ROOT, data['en'])
        return
    snapshot = fetch()
    report = plan(data, snapshot)
    # A source review must never double as consent to replace translations.
    proofs = {op: digest([op, revision, data, snapshot]) for op in ('source', 'export', 'release')}
    print(json.dumps(dict(revision=revision, snapshot=digest(snapshot), catalogues=digest(data),
                          review=proofs, counts=counts(report))))
    if mode == 'plan':
        print(json.dumps(parity(data, snapshot), sort_keys=True))
    if details:
        with open(details, 'x', encoding='utf8', opener=lambda p, flags: os.open(p, flags, 0o600)) as f:
            json.dump(dict(plan=report, snapshot=snapshot, review=proofs), f, ensure_ascii=False, indent=2)
    if mode == 'source':
        require(review == proofs['source'], 'Review fresh English additions and possible duplicates first.')
        if report['missing']:
            if os.environ.get('GITHUB_ACTIONS') == 'true':
                tip = subprocess.check_output(['git', 'ls-remote', 'origin', 'refs/heads/develop'],
                    env={'PATH': os.environ['PATH']}, timeout=30).decode().split()
                require(tip == [revision, 'refs/heads/develop'], 'Develop moved. Review again.')
            request('keys/import', report['missing'])  # existing keys are ignored by this endpoint
            after = fetch()
            verified = plan(data, after)
            require(not verified['missing'] and not report['missing'].keys() & verified['drift'].keys()
                    and all(after['rows'].get(k) == row for k, row in snapshot['rows'].items()),
                    'Partial import or remote change. Plan again; do not retry.')
            print('Source additions verified. Run a fresh export before integration.')
    elif mode == 'release':
        check_sources(ROOT, data['en'])
        require(review == proofs['release'] and not any(report[k] for k in ('missing', 'drift', 'add', 'replace', 'invalid'))
                and all(not row.get('local_only') and not row.get('different') and not row.get('remote_only')
                        and not row.get('shipped_outdated')
                        for row in parity(data, snapshot).values() if row['native']),
                'Unreviewed snapshot, source drift, stale shipped cells, invalid or unintegrated translations.')
    elif mode == 'export':
        require(not review or review == proofs['export'], 'Re-review changed inputs before proposing replacements.')
        for tag in TAGS:
            values = data[tag].copy()
            values.update(report['add'].get(tag, {}))
            if review:
                values.update(report['replace'].get(tag, {}))
            if values != data[tag]:
                (directory / (tag + '.json')).write_text(json.dumps(values, ensure_ascii=False, indent=2) + '\n')
        local(directory)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('mode', choices=['check', 'plan', 'source', 'export', 'release'])
    parser.add_argument('revision', help='exact reviewed Git SHA')
    parser.add_argument('--locales', type=Path, default=ROOT / 'locales')
    parser.add_argument('--details', type=Path, help='private local review file, never upload')
    args = parser.parse_args()
    try:
        require(re.fullmatch('[0-9a-f]{40}', args.revision), 'Invalid revision.')
        run(args.mode, args.locales, args.revision, os.environ.get('REVIEW_SHA256', ''), args.details)
    except Problem as exc:
        sys.exit(str(exc))
    except Exception:
        sys.exit('Unable to verify Tolgee data. Re-fetch before any further changes.')
