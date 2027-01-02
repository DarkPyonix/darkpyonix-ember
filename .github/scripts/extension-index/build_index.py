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
import time
import urllib.error
import urllib.request
import zipfile

HERE = pathlib.Path(__file__).parent
SEARCH_LIMIT = 1000
# The largest `.vsix` the main server keeps (`MAX_VSIX_BYTES`); a test compares the two.
VSIX_LIMIT = 64 * 1024 * 1024
# Repositories per GraphQL query: licence and recent releases of each (keeps the run inside the
# Actions token's hourly budget, where one REST call per repository would not).
BATCH = 50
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
    through = prev.get("archive_through")
    # After the first build only repositories pushed since the last one can have a new release.
    pushed = dt.date.fromisoformat(through) if through else None
    try:
        for a, b in date_splits(lambda a, b: net.search_count(a, b, pushed), TOPIC_START, yesterday):
            repos.update(net.search_repos(a, b, pushed))
    except SourceError as e:
        log(f"topic search skipped: {e}")
    day = dt.date.fromisoformat(through) + dt.timedelta(days=1) if through else today - dt.timedelta(days=backfill_days)
    while day <= yesterday:
        for hour in range(24):
            try:
                repos.update(archive_vsix_repos(net.archive_hour(day, hour)))
            except SourceError as e:
                log(f"GH Archive {day} {hour}h skipped: {e}")
        day += dt.timedelta(days=1)
    return repos, yesterday


def check_repo(net, repo, info, licences):
    """The index entry of `repo` from its `info` ({licence, releases}), or None."""
    spdx = info.get("licence")
    if spdx not in licences:
        return None
    found = latest_vsix_release(info.get("releases") or [])
    if not found:
        return None
    _, asset = found
    if asset.get("size", 0) > VSIX_LIMIT:
        return None
    url = asset["browser_download_url"]
    try:
        m = vsix_manifest(net.download(url, VSIX_LIMIT))
    except Gone:
        return None
    if not m:
        return None
    ext_id, version = m
    return {"id": ext_id, "repo": repo, "version": version, "vsix_url": url, "license": spdx}


def build(prev, net, today, backfill_days, licences, alternatives):
    repos, through = candidates(prev, net, today, backfill_days)
    by_id = {}
    last = {}
    for x in prev.get("extensions") or []:
        last.setdefault(x["repo"], []).append(x)
    ordered = sorted(repos)
    for i in range(0, len(ordered), BATCH):
        batch = ordered[i : i + BATCH]
        try:
            infos = net.repo_infos(batch)
        except SourceError as e:
            # Keep what the last index had for these repositories; one bad call empties nothing.
            log(f"batch from {batch[0]} skipped: {e}")
            for repo in batch:
                for entry in last.get(repo, []):
                    keep(by_id, entry)
            continue
        for repo in batch:
            if repo not in infos:
                continue  # gone
            try:
                entry = check_repo(net, repo, infos[repo], licences)
            except SourceError as e:
                log(f"{repo} skipped: {e}")
                for entry in last.get(repo, []):
                    keep(by_id, entry)
                continue
            if entry:
                keep(by_id, entry)
    return {
        "extensions": [by_id[k] for k in sorted(by_id)],
        "alternatives": dict(sorted(alternatives.items())),
        "archive_through": through.isoformat(),
    }


def keep(by_id, entry):
    """Adds `entry`, keeping the newest version of each id."""
    key = entry["id"].lower()
    old = by_id.get(key)
    if old is None or version_key(entry["version"]) > version_key(old["version"]):
        by_id[key] = entry


def rate_wait(headers, now):
    """Seconds to wait before the next call when GitHub says the budget is spent, else None."""
    h = {k.lower(): v for k, v in headers.items()}
    if "retry-after" in h:
        return min(int(h["retry-after"]), 3660)
    if h.get("x-ratelimit-remaining") == "0" and "x-ratelimit-reset" in h:
        return max(0, min(int(h["x-ratelimit-reset"]) - int(now) + 1, 3660))
    return None


# --- the network ------------------------------------------------------------------------------


class Net:
    def __init__(self, token=None):
        self.token = token

    def _open(self, req, limit=None):
        """The body of `req`; waits out a spent rate-limit budget (up to three times)."""
        for _ in range(4):
            try:
                with urllib.request.urlopen(req, timeout=120) as r:
                    data = r.read(limit + 1) if limit else r.read()
                    wait = rate_wait(dict(r.headers), time.time()) if b'"RATE_LIMITED"' in data[:2000] else None
            except urllib.error.HTTPError as e:
                if e.code == 404:
                    raise Gone(req.full_url) from e
                wait = rate_wait(dict(e.headers), time.time()) if e.code in (403, 429) else None
                if wait is None:
                    raise SourceError(f"{req.full_url}: HTTP {e.code}") from e
            except (urllib.error.URLError, TimeoutError, OSError) as e:
                raise SourceError(f"{req.full_url}: {e}") from e
            if wait is None:
                return data
            log(f"rate limit: waiting {wait} s")
            time.sleep(wait)
        raise SourceError(f"{req.full_url}: still rate limited")

    def _get(self, url, accept="application/vnd.github+json", limit=None):
        req = urllib.request.Request(url, headers={"User-Agent": "ember-extension-index", "Accept": accept})
        if self.token and url.startswith("https://api.github.com/"):
            req.add_header("Authorization", f"Bearer {self.token}")
        data = self._open(req, limit)
        if limit and len(data) > limit:
            raise SourceError(f"{url}: over {limit} bytes")
        return data

    def _api(self, path):
        return json.loads(self._get("https://api.github.com" + path))

    def _query(self, a, b, pushed):
        q = f"topic:vscode-extension+created:{a.isoformat()}..{b.isoformat()}"
        return q + (f"+pushed:>={pushed.isoformat()}" if pushed else "")

    def search_count(self, a, b, pushed):
        try:
            return self._api(f"/search/repositories?q={self._query(a, b, pushed)}&per_page=1")["total_count"]
        except Gone as e:
            raise SourceError(str(e)) from e

    def search_repos(self, a, b, pushed):
        out = []
        for page in range(1, 11):
            try:
                items = self._api(f"/search/repositories?q={self._query(a, b, pushed)}&per_page=100&page={page}")["items"]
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

    def repo_infos(self, repos):
        """{repo: {licence, releases}} for the repositories that exist, in one GraphQL query.
        Releases come newest first in the REST shape `latest_vsix_release` reads."""
        parts = []
        for n, repo in enumerate(repos):
            owner, name = repo.split("/", 1)
            parts.append(
                f"r{n}: repository(owner: {json.dumps(owner)}, name: {json.dumps(name)}) {{"
                " licenseInfo { spdxId }"
                " releases(first: 10, orderBy: {field: CREATED_AT, direction: DESC}) { nodes {"
                " tagName isDraft isPrerelease releaseAssets(first: 20) { nodes { name downloadUrl size } } } } }"
            )
        body = json.dumps({"query": "query {" + " ".join(parts) + "}"}).encode()
        req = urllib.request.Request(
            "https://api.github.com/graphql",
            data=body,
            headers={"User-Agent": "ember-extension-index", "Authorization": f"Bearer {self.token}", "Content-Type": "application/json"},
        )
        try:
            data = json.loads(self._open(req)).get("data") or {}
        except (Gone, ValueError) as e:
            raise SourceError(f"GraphQL batch: {e}") from e
        out = {}
        for n, repo in enumerate(repos):
            node = data.get(f"r{n}")
            if not node:
                continue  # not found or not readable: gone
            releases = [
                {
                    "tag_name": rel["tagName"],
                    "draft": rel["isDraft"],
                    "prerelease": rel["isPrerelease"],
                    "assets": [{"name": a["name"], "browser_download_url": a["downloadUrl"], "size": a["size"]} for a in rel["releaseAssets"]["nodes"]],
                }
                for rel in node["releases"]["nodes"]
            ]
            out[repo] = {"licence": (node.get("licenseInfo") or {}).get("spdxId"), "releases": releases}
        return out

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
    ap.add_argument("--backfill-days", type=int, default=7)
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
