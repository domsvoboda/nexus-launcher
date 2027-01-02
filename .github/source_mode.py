"""Select fast contracts or full source validation. Never consume PR artifacts."""

import hashlib
import json
import os
import re
import subprocess
import time
import urllib.request
from pathlib import Path
from urllib.error import HTTPError, URLError


def get(path):
    # Public read-only metadata; no extra token scopes, including on forks.
    with urllib.request.urlopen('https://api.github.com/repos/' + path, timeout=10) as response:
        return json.load(response)


def metadata(request, stage, path):
    # Retry only the failed read, never the build. Do not log response bodies.
    for attempt in range(1, 4):
        delay = 2 ** attempt
        try:
            return request(path)
        except HTTPError as error:
            reason = f'HTTP {error.code}'
            retry_after = (error.headers or {}).get('Retry-After')
            error.close()
            if error.code not in (408, 429, 500, 502, 503, 504) and not (error.code == 403 and retry_after):
                break
            if retry_after is not None:
                if not re.fullmatch(r'[0-9]{1,2}', retry_after) or int(retry_after) > 10:
                    break  # Never retry sooner than requested or wait indefinitely.
                delay = max(delay, int(retry_after))
        except (URLError, TimeoutError, ConnectionError) as error:
            reason = type(error).__name__
        if attempt < 3:
            print(f'PR evidence: {stage} failed ({reason}); retrying in {delay}s.')
            time.sleep(delay)
    raise SystemExit(f'Cannot verify PR evidence: {stage} failed ({reason}, attempts: {attempt}). '
                     'Stopping without compilation.')


def passed(item):
    return item['status'] == 'completed' and item['conclusion'] == 'success'


def verified_run(env, before, parents, request=get):
    repo, sha = env['GITHUB_REPOSITORY'], env['GITHUB_SHA']
    ref = env['GITHUB_WORKFLOW_REF']
    workflow = ref.removeprefix(repo + '/').removesuffix('@refs/heads/main')
    if ref != f'{repo}/{workflow}@refs/heads/main' or not re.fullmatch(r'\.github/workflows/[a-z-]+\.yml', workflow):
        return None
    if len(parents) != 2 or before != parents[0]:
        return None
    head = parents[1]
    # Closed PRs can disappear from workflow_runs[].pull_requests. Bind the
    # merge commit itself, not just a branch name or a successful head SHA.
    pr, = metadata(request, 'merged PR', f'{repo}/commits/{sha}/pulls')
    if not (pr['merged_at'] and pr['merge_commit_sha'] == sha and
            pr['head']['repo']['full_name'] == pr['base']['repo']['full_name'] == repo and
            pr['head']['ref'] == 'develop' and pr['head']['sha'] == head and
            pr['base']['ref'] == 'main' and pr['base']['sha'] == before):
        return None
    runs = metadata(request, 'workflow runs', f'{repo}/actions/workflows/{Path(workflow).name}/runs?'
                    f'event=pull_request&branch=develop&head_sha={head}&per_page=1')
    if runs['total_count'] != 1:
        return None
    run, = runs['workflow_runs']
    if not (passed(run) and run['event'] == 'pull_request' and run['path'] == workflow and
            run['head_repository']['full_name'] == run['repository']['full_name'] == repo and
            run['head_branch'] == 'develop' and run['head_sha'] == head and
            pr['created_at'] <= run['created_at'] <= run['updated_at'] <= pr['merged_at']):
        return None
    rid, attempt = run['id'], run['run_attempt']
    jobs = metadata(request, 'attempt jobs', f'{repo}/actions/runs/{rid}/attempts/{attempt}/jobs')['jobs']
    job, = [j for j in jobs if j['name'] == env['GITHUB_JOB']]
    if not (passed(job) and job['head_sha'] == head and job['run_id'] == rid and
            job['run_attempt'] == attempt):
        return None
    # GitHub reports the PR *head* on the run. The full step is named with
    # the actual refs/pull/N/merge SHA, which may differ from both tips.
    prefix = f"Full source refs/pull/{pr['number']}/merge main "
    marker, = [s for s in job['steps'] if s['name'].startswith(prefix)]
    merge = marker['name'].removeprefix(prefix)
    if not passed(marker) or not re.fullmatch('[0-9a-f]{40}', merge):
        return None
    tested = metadata(request, 'tested merge', f'{repo}/git/commits/{merge}')
    if (tested['sha'] == merge and re.fullmatch('[0-9a-f]{40}', tested['tree']['sha']) and
            [p['sha'] for p in tested['parents']] == parents):
        return tested['tree']['sha'], f'https://github.com/{repo}/actions/runs/{rid}/attempts/{attempt}'
    return None


def source_inputs(tree):
    # Keep modes, object IDs and exact paths, even in a depth-one checkout.
    excluded = {b'.github/source_mode.py', b'.github/test_source_mode.py',
                b'.github/workflows/native-ci.yml', b'CONTRIBUTING.md'}
    entries = subprocess.check_output(['git', 'ls-tree', '-rz', '--full-tree', tree]).split(b'\0')
    inputs = (entry for entry in entries if entry and entry.split(b'\t', 1)[1] not in excluded)
    return hashlib.sha256(b'\0'.join(inputs)).hexdigest()


def select(env, request=get):
    if env['GITHUB_EVENT_NAME'] == 'pull_request':
        if env['GITHUB_BASE_REF'] == 'develop':
            return 'source-only', 'Development contracts only; native source tests not run.'
    elif env['GITHUB_EVENT_NAME'] == 'push' and env['GITHUB_REF'] == 'refs/heads/main':
        try:
            before = json.loads(Path(env['GITHUB_EVENT_PATH']).read_bytes())['before']
            # Read raw headers even with a depth-one checkout.
            raw = subprocess.check_output(['git', 'cat-file', 'commit', 'HEAD']).split(b'\n\n', 1)[0]
            parents = re.findall(r'^parent ([a-f0-9]{40})$', raw.decode(), re.M)
            tree = raw.splitlines()[0].decode().removeprefix('tree ')
            if parents == [before] and re.fullmatch('[0-9a-f]{40}', tree):
                # Only the CI/docs follow-up to 0.6.5. Pin PR #866's tested inputs.
                if (before == 'b1acc72ee21f4ba65d606b9136d04cb06584c72d' and
                        source_inputs(tree) == '247d6d37e76d09bb9052801aed82ea70a22e34a742e4ee0d6e87d426fdf3b92b'):
                    return 'source-only', ('Reusing full source checks for matching inputs from PR #866 '
                                           '(excluding four CI/docs files): '
                                           'https://github.com/domsvoboda/nexus-launcher/actions/runs/53213084714/attempts/1')
                return 'full', 'Direct main commit; full source validation required.'
            proof = verified_run(env, before, parents, request)
            if not proof or not re.fullmatch('[0-9a-f]{40}', tree):
                raise SystemExit('Missing or mismatched PR evidence. Stopping without compilation.')
            tested_tree, url = proof
            if tested_tree == tree:
                return 'source-only', f'Full source verified for tree `{tree}`: {url}'
            return 'full', f'PR validated `{tested_tree}`, not the pushed tree `{tree}`. Full checks required.'
        except Exception as error:
            raise SystemExit(f'Cannot verify PR evidence ({type(error).__name__}). Stopping without compilation.') from None
    return 'full', 'Full source validation required.'


if __name__ == '__main__':
    if subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip() != os.environ['GITHUB_SHA']:
        raise SystemExit('Source checkout differs from the event SHA')
    mode, note = select(os.environ)
    with open(os.environ['GITHUB_STEP_SUMMARY'], 'a') as summary:
        print(note, file=summary)
    with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
        print('mode=' + mode, file=output)
