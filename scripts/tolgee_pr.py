"""Publish a translation-only diff without checking out or running the target branch."""
import json
from pathlib import Path
import subprocess
import sys

if __name__ == '__main__':
    sys.path.insert(0, str(Path(__file__).resolve().parent))
from tolgee_sync import Problem, TAGS, catalog, local, require

REPO = 'domsvoboda/nexus-launcher'
BRANCH = 'automation/tolgee-develop'
TITLE = 'Sync launcher translations from Tolgee'
MARKER = '<!-- nexus-tolgee-export -->'
BODY = MARKER + '''
Generated from current, non-outdated TRANSLATED and REVIEWED cells, not suggestions.
Review the diff, contributor credits and current English before merging into develop.
Do not edit this branch. Submit corrections at https://app.tolgee.io/projects/36162.
'''


def command(*args, body=None):
    return subprocess.run(args, input=body, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          check=True).stdout


def api(path, method='GET', **params):
    cmd = ['gh', 'api', '--method', method, '/repos/' + REPO + '/' + path]
    if params:
        return json.loads(command(*cmd, '--input', '-', body=json.dumps(params).encode()))
    return json.loads(command(*cmd))


def prepare(directory):
    # Only ordinary blobs with the exact native file names. No tar extraction,
    # symlinks, LFS, checkout hooks, worktree imports or PR-supplied scripts.
    command('git', 'fetch', '--no-tags', '--depth=1', 'origin', 'refs/heads/develop')
    base = command('git', 'rev-parse', 'FETCH_HEAD').decode().strip()
    files = command('git', 'ls-tree', '-z', base, '--', 'locales/').split(b'\0')[:-1]
    names = {('locales/' + tag + '.json').encode() for tag in TAGS}
    require(len(files) == len(names) and all(f.startswith(b'100644 blob ') and
            f.split(b'\t', 1)[1] in names for f in files), 'Unexpected develop catalogue tree.')
    directory.mkdir(mode=0o700)
    for tag in TAGS:
        (directory / (tag + '.json')).write_bytes(command('git', 'show', base + ':locales/' + tag + '.json'))
    local(directory)
    return base


def open_pr():
    prs = api('pulls?state=open&head=domsvoboda:' + BRANCH)
    require(len(prs) <= 1, 'Multiple sync pull requests.')
    if not prs:
        return None
    pr = prs[0]
    require(pr['head']['repo']['full_name'] == REPO and pr['head']['ref'] == BRANCH
            and pr['base']['ref'] == 'develop' and MARKER in (pr['body'] or ''), 'Unexpected pull request.')
    return pr


def previous_delta(base, previous, desired):
    # A scheduled run must not silently roll back a reviewed replacement,
    # an unavailable translation, or a concurrent edit on develop.
    command('git', 'fetch', '--depth=2', '--no-tags', 'origin', 'refs/heads/' + BRANCH)
    require(command('git', 'rev-parse', 'FETCH_HEAD').decode().strip() == previous, 'Branch moved.')
    paths = command('git', 'diff', '--name-only', '-z', previous + '^', previous).split(b'\0')[:-1]
    require(set(paths) <= {f'locales/{tag}.json'.encode() for tag in TAGS if tag != 'en'},
            'Unexpected files on the sync branch.')
    for path in paths:
        tag = Path(path.decode()).stem
        before, pending, develop = [catalog(command('git', 'show', ref + ':' + path.decode()))
                                    for ref in (previous + '^', previous, base)]
        require(before.keys() <= pending.keys(), 'Unexpected deletion in sync branch.')
        for key, value in pending.items():
            if before.get(key) != value and desired[tag].get(key) != value:
                require(develop.get(key) == before.get(key) and desired[tag].get(key) != develop.get(key),
                        'Prior proposal changed or disappeared. Reconcile before updating.')


def publish(base, directory):
    desired = local(directory)
    changes = []
    for tag in TAGS:
        path = 'locales/' + tag + '.json'
        new = (directory / (tag + '.json')).read_bytes()
        if command('git', 'show', base + ':' + path) != new:
            require(tag != 'en', 'Refusing English changes.')
            changes.append(dict(path=path, mode='100644', type='blob', content=new.decode()))
    pr = open_pr()
    if not changes:
        require(not pr, 'No current changes but an open sync PR remains. Reconcile it before merge.')
        print('No translation changes.')
        return
    refs = api('git/matching-refs/heads/' + BRANCH)
    previous = next((ref['object']['sha'] for ref in refs if ref['ref'] == 'refs/heads/' + BRANCH), None)
    require(not pr or pr['head']['sha'] == previous, 'Sync head moved.')
    parents = [base]
    if previous:
        # Never take over an unrelated branch, orphaned push or human edit.
        commit = api('commits/' + previous)
        require(commit['commit']['message'] == TITLE and commit['author']['login'] == 'domsvoboda'
                and commit['committer']['login'] == 'domsvoboda', 'Unexpected sync branch author or message.')
        if pr:
            previous_delta(base, previous, desired)
        else:
            closed = api('pulls?state=closed&base=develop&head=domsvoboda:' + BRANCH + '&per_page=1')
            require(closed and closed[0]['merged_at'] and closed[0]['head']['sha'] == previous
                    and MARKER in (closed[0]['body'] or ''), 'Unmerged branch without a sync PR. Reconcile manually.')
        parents.append(previous)
    require(api('git/ref/heads/develop')['object']['sha'] == base, 'Develop moved.')
    tree = api('git/trees', 'POST', base_tree=command('git', 'rev-parse', base + '^{tree}').decode().strip(),
               tree=changes)['sha']
    if pr and tree == commit['commit']['tree']['sha']:
        print('Sync PR already up to date.')
        return
    sha = api('git/commits', 'POST', message=TITLE, tree=tree, parents=parents)['sha']
    current = open_pr()
    require(api('git/ref/heads/develop')['object']['sha'] == base and
            ((not current and not pr) or (current and pr and current['number'] == pr['number']
                                         and current['head']['sha'] == previous)),
            'Develop or the sync PR moved. Re-plan.')
    if previous:
        api('git/refs/heads/' + BRANCH, 'PATCH', sha=sha, force=False)
    else:
        api('git/refs', 'POST', ref='refs/heads/' + BRANCH, sha=sha)
    if not pr:
        api('pulls', 'POST', title=TITLE, body=BODY, head=BRANCH, base='develop')
    current = open_pr()
    require(current and current['head']['sha'] == sha, 'Verify the sync branch and PR before retrying.')
    print('Translation PR:', int(current['number']))


if __name__ == '__main__':
    try:
        directory = Path(sys.argv[2])
        if sys.argv[1] == 'prepare':
            print(prepare(directory))
        else:
            require(sys.argv[1] == 'publish' and command('gh', 'api', 'user', '--jq', '.login').strip()
                    == b'domsvoboda', 'Unexpected sync identity.')
            publish(command('git', 'rev-parse', 'FETCH_HEAD').decode().strip(), directory)
    except Problem as exc:
        sys.exit(str(exc))
    except Exception:
        sys.exit('Unable to verify or publish the translation PR. Inspect the branch before retrying.')
