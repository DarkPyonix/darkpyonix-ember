"""Builds the extension index (SPEC FR-L31.14b (4), #1484): open-source VS Code extensions
published as `.vsix` on GitHub releases, with the alternatives map.

usage: build_index.py --previous <url or file> --out <file> [--backfill-days N]

Python standard library only. GITHUB_TOKEN, when set, authenticates the GitHub API calls.
The server reads only `extensions` and `alternatives`; `archive_through` is this script's own
state: the last GH Archive day read.
"""

import argparse
import datetime as dt
import gzip
import io
import json
import os
import pathlib
import re
import sys
import urllib.error
import urllib.request
import zipfile

HERE = pathlib.Path(__file__).parent
SEARCH_LIMIT = 1000
VSIX_LIMIT = 256 * 1024 * 1024
TOPIC_START = dt.date(2015, 11, 1)


class SourceError(Exception):
    """A source that failed this run (rate limit, missing hour); the run goes on without it."""


class Gone(Exception):
    """A repository that no longer exists or cannot be read."""


class Shrunk(Exception):
    """The new index has fewer than half the entries of the last one."""


def log(msg):
    print(msg, file=sys.stderr, flush=True)


# --- pure parts -------------------------------------------------------------------------------


def vsix_manifest(data):
    """(`publisher.name`, version) from a `.vsix`, or None when it is not a VS Code extension."""
    try:
        with zipfile.ZipFile(io.BytesIO(data)) as z:
            m = json.loads(z.read("extension/package.json"))
    except (zipfile.BadZipFile, KeyError, ValueError):
        return None
    pub, name, ver = m.get("publisher"), m.get("name"), m.get("version")
    engines = m.get("engines")
    if not (isinstance(pub, str) and isinstance(name, str) and isinstance(ver, str) and pub and name and ver):
        return None
    if not (isinstance(engines, dict) and isinstance(engines.get("vscode"), str)):
        return None
    return f"{pub}.{name}", ver


def archive_vsix_repos(lines):
    """Repositories with a `ReleaseEvent` carrying a `.vsix` asset."""
    repos = set()
    for line in lines:
        if '"ReleaseEvent"' not in line:
            continue
        try:
            ev = json.loads(line)
        except ValueError:
            continue
        if ev.get("type") != "ReleaseEvent":
            continue
        assets = ((ev.get("payload") or {}).get("release") or {}).get("assets") or []
        if any(str(a.get("name", "")).lower().endswith(".vsix") for a in assets):
            repos.add(ev["repo"]["name"])
    return repos


def latest_vsix_release(releases):
    """(tag, asset) of the newest non-draft, non-prerelease release with a `.vsix`, or None."""
    for rel in releases:
        if rel.get("draft") or rel.get("prerelease"):
            continue
        for a in rel.get("assets") or []:
            if str(a.get("name", "")).lower().endswith(".vsix"):
                return rel.get("tag_name"), a
    return None


def date_splits(count, start, end, limit=SEARCH_LIMIT):
    """Contiguous [from, to] date ranges covering start..end, each with fewer than `limit`
    results by `count(from, to)`. A single day at the limit is kept as is."""
    if start > end:
        return []
    if start == end or count(start, end) < limit:
        return [(start, end)]
    mid = start + (end - start) // 2
    return date_splits(count, start, mid, limit) + date_splits(count, mid + dt.timedelta(days=1), end, limit)


def version_key(v):
    parts = re.split(r"[.+-]", v)
    return [(0, int(p), "") if p.isdigit() else (1, 0, p) for p in parts]


def dumps(index):
    return json.dumps(index, indent=1, sort_keys=True, ensure_ascii=False) + "\n"


def check_shrink(prev, new):
    before = len(prev.get("extensions") or [])
    after = len(new.get("extensions") or [])
    if before and after * 2 < before:
        raise Shrunk(f"{after} entries against {before} in the last index")


def load_alternatives(path):
    data = json.loads(pathlib.Path(path).read_text())
    return {k: v["id"] for k, v in data.items()}


def load_licences(path):
    return set(json.loads(pathlib.Path(path).read_text()))


# --- the build --------------------------------------------------------------------------------


def candidates(prev, net, today, backfill_days):
    repos = {e["repo"] for e in prev.get("extensions") or []}
    yesterday = today - dt.timedelta(days=1)
    try:
        for a, b in date_splits(net.search_count, TOPIC_START, yesterday):
            repos.update(net.search_repos(a, b))
    except SourceError as e:
        log(f"topic search skipped: {e}")
    through = prev.get("archive_through")
    day = dt.date.fromisoformat(through) + dt.timedelta(days=1) if through else today - dt.timedelta(days=backfill_days)
    while day <= yesterday:
        for hour in range(24):
            try:
                repos.update(archive_vsix_repos(net.archive_hour(day, hour)))
            except SourceError as e:
                log(f"GH Archive {day} {hour}h skipped: {e}")
        day += dt.timedelta(days=1)
    return repos, yesterday


def check_repo(net, repo, licences):
    try:
        return _check_repo(net, repo, licences)
    except Gone:
        return None


def _check_repo(net, repo, licences):
    spdx = net.licence(repo)
    if spdx not in licences:
        return None
    found = latest_vsix_release(net.repo_releases(repo))
    if not found:
        return None
    _, asset = found
    if asset.get("size", 0) > VSIX_LIMIT:
        return None
    url = asset["browser_download_url"]
    m = vsix_manifest(net.download(url, VSIX_LIMIT))
    if not m:
        return None
    ext_id, version = m
    return {"id": ext_id, "repo": repo, "version": version, "vsix_url": url, "license": spdx}


def build(prev, net, today, backfill_days, licences, alternatives):
    repos, through = candidates(prev, net, today, backfill_days)
    by_id = {}
    for repo in sorted(repos):
        try:
            entry = check_repo(net, repo, licences)
        except SourceError as e:
            log(f"{repo} skipped: {e}")
            entry = next((x for x in prev.get("extensions") or [] if x["repo"] == repo), None)
        if not entry:
            continue
        key = entry["id"].lower()
        old = by_id.get(key)
        if old is None or version_key(entry["version"]) > version_key(old["version"]):
            by_id[key] = entry
    return {
        "extensions": [by_id[k] for k in sorted(by_id)],
        "alternatives": dict(sorted(alternatives.items())),
        "archive_through": through.isoformat(),
    }


# --- the network ------------------------------------------------------------------------------


class Net:
    def __init__(self, token=None):
        self.token = token

    def _get(self, url, accept="application/vnd.github+json", limit=None):
        req = urllib.request.Request(url, headers={"User-Agent": "ember-extension-index", "Accept": accept})
        if self.token and url.startswith("https://api.github.com/"):
            req.add_header("Authorization", f"Bearer {self.token}")
        try:
            with urllib.request.urlopen(req, timeout=120) as r:
                data = r.read(limit + 1) if limit else r.read()
        except urllib.error.HTTPError as e:
            if e.code == 404:
                raise Gone(url) from e
            raise SourceError(f"{url}: HTTP {e.code}") from e
        except (urllib.error.URLError, TimeoutError, OSError) as e:
            raise SourceError(f"{url}: {e}") from e
        if limit and len(data) > limit:
            raise SourceError(f"{url}: over {limit} bytes")
        return data

    def _api(self, path):
        return json.loads(self._get("https://api.github.com" + path))

    def _query(self, a, b):
        return f"topic:vscode-extension+created:{a.isoformat()}..{b.isoformat()}"

    def search_count(self, a, b):
        try:
            return self._api(f"/search/repositories?q={self._query(a, b)}&per_page=1")["total_count"]
        except Gone as e:
            raise SourceError(str(e)) from e

    def search_repos(self, a, b):
        out = []
        for page in range(1, 11):
            try:
                items = self._api(f"/search/repositories?q={self._query(a, b)}&per_page=100&page={page}")["items"]
            except Gone as e:
                raise SourceError(str(e)) from e
            out += [i["full_name"] for i in items]
            if len(items) < 100:
                break
        return out

    def archive_hour(self, day, hour):
        try:
            raw = self._get(f"https://data.gharchive.org/{day.isoformat()}-{hour}.json.gz", accept="*/*")
        except Gone as e:
            raise SourceError(str(e)) from e
        return gzip.decompress(raw).decode("utf-8", "replace").splitlines()

    def licence(self, repo):
        lic = self._api(f"/repos/{repo}").get("license") or {}
        return lic.get("spdx_id")

    def repo_releases(self, repo):
        return self._api(f"/repos/{repo}/releases?per_page=30")

    def download(self, url, limit):
        return self._get(url, accept="application/octet-stream", limit=limit)


def read_previous(src):
    try:
        if src.startswith("https://"):
            req = urllib.request.Request(src, headers={"User-Agent": "ember-extension-index"})
            with urllib.request.urlopen(req, timeout=60) as r:
                return json.loads(r.read())
        return json.loads(pathlib.Path(src).read_text())
    except (OSError, ValueError, urllib.error.URLError) as e:
        log(f"no previous index ({e}); starting empty")
        return {}


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--previous", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--backfill-days", type=int, default=30)
    ap.add_argument("--today", help="UTC date to build for, default today")
    args = ap.parse_args(argv)
    prev = read_previous(args.previous)
    today = dt.date.fromisoformat(args.today) if args.today else dt.datetime.now(dt.timezone.utc).date()
    index = build(prev, Net(os.environ.get("GITHUB_TOKEN")), today, args.backfill_days, load_licences(HERE / "licences.json"), load_alternatives(HERE / "alternatives.json"))
    check_shrink(prev, index)
    pathlib.Path(args.out).write_text(dumps(index))
    log(f"{len(index['extensions'])} extensions, archive through {index['archive_through']}")


if __name__ == "__main__":
    main()
