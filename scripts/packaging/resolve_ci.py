"""Select successful branch-push CI at the exact release SHA, never PR merge builds."""
from datetime import datetime, timezone
import json
import os
import subprocess
import time

PLATFORMS = ('linux-x64', 'windows-x64', 'macos-arm64')


def api(path):
    pages = json.loads(subprocess.check_output(['gh', 'api', '--paginate', '--slurp', path], text=True))
    return pages


def select_run(pages, repo, sha):
    runs = [run for page in pages for run in page['workflow_runs']
            if run['head_sha'] == sha and run['event'] == 'push' and run['head_branch'] == 'main'
            and run['head_repository']['full_name'] == repo]
    return max(runs, key=lambda run: run['id'], default=None)


def artifact_state(pages, now, updated):
    artifacts = [item for page in pages for item in page['artifacts']]
    expected = {f'installer-{platform}' for platform in PLATFORMS}
    selected = [item for item in artifacts if item['name'] in expected]
    if any(item['expired'] for item in selected):
        return 'rebuild'
    if {item['name'] for item in selected} != expected:
        if (now - datetime.fromisoformat(updated.replace('Z', '+00:00'))).total_seconds() >= 7 * 86400:
            return 'rebuild'
        raise ValueError('Successful package run has missing platform artifacts')
    if len(selected) != len(expected):
        raise ValueError('Duplicate platform artifacts')
    return 'reuse'


def resolve(repo, sha, timeout=5700, missing_timeout=300):
    started = time.monotonic()
    while True:
        runs = api(f'repos/{repo}/actions/workflows/ci.yml/runs?head_sha={sha}&event=push&branch=main&per_page=100')
        run = select_run(runs, repo, sha)
        if run is None:
            if time.monotonic() - started >= missing_timeout:
                raise ValueError(f'No main CI run for {sha}, merge the commit into main and tag the resulting main SHA')
            print(f'Waiting for main CI at {sha}', flush=True)
        elif run['status'] != 'completed':
            print(f'Waiting for CI at {run["html_url"]}', flush=True)
        elif run['conclusion'] != 'success':
            raise ValueError(f'CI did not succeed ({run["conclusion"]}) at {run["html_url"]}')
        else:
            artifacts = api(f'repos/{repo}/actions/runs/{run["id"]}/artifacts?per_page=100')
            state = artifact_state(artifacts, datetime.now(timezone.utc), run['updated_at'])
            return str(run['id']), state == 'rebuild'
        if time.monotonic() - started >= timeout:
            raise TimeoutError('Timed out waiting for release commit CI')
        time.sleep(30)


def main():
    run_id, rebuild = resolve(os.environ['GH_REPO'], os.environ['RELEASE_SHA'])
    with open(os.environ['GITHUB_OUTPUT'], 'a', encoding='utf-8') as output:
        output.write(f'package_run_id={run_id}\nrebuild={str(rebuild).lower()}\n')
    print(f'Package run {run_id}: {"rebuild expired artifacts" if rebuild else "reuse verified artifacts"}')


if __name__ == '__main__':
    main()
