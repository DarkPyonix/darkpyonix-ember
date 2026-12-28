"""Tests of build_index.py (SPEC FR-L31.14b (4), #1484). No network: a fake stands in for
GitHub and GH Archive. Run: python3 -m unittest discover -s .github/scripts/extension-index"""

import datetime as dt
import io
import json
import math
import pathlib
import re
import unittest
import zipfile

import build_index as bi


def vsix(publisher="acme", name="tool", version="1.2.0", engines=True):
    manifest = {"publisher": publisher, "name": name, "version": version}
    if engines:
        manifest["engines"] = {"vscode": "^1.80.0"}
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("extension/package.json", json.dumps(manifest))
    return buf.getvalue()


def release(tag, assets, draft=False, prerelease=False, repo="x"):
    return {
        "tag_name": tag,
        "draft": draft,
        "prerelease": prerelease,
        "assets": [{"name": n, "browser_download_url": f"https://github.com/{repo}/releases/download/{tag}/{n}", "size": 10} for n in assets],
    }


def archive_line(repo, assets, kind="ReleaseEvent"):
    return json.dumps({"type": kind, "repo": {"name": repo}, "payload": {"release": {"assets": [{"name": a} for a in assets]}}})


class FakeNet:
    def __init__(self):
        self.topic = {}  # repo -> created date
        self.archive = {}  # (date, hour) -> lines
        self.missing_hours = set()
        self.licences = {}
        self.releases = {}
        self.files = {}
        self.downloads = []
        self.search_fails = False

        self.pushed_since = []
        self.batches = []

    def search_count(self, created_from, created_to, pushed_since):
        if self.search_fails:
            raise bi.SourceError("rate limited")
        self.pushed_since.append(pushed_since)
        return sum(1 for d in self.topic.values() if created_from <= d <= created_to)

    def search_repos(self, created_from, created_to, pushed_since):
        return sorted(r for r, d in self.topic.items() if created_from <= d <= created_to)

    def archive_hour(self, day, hour):
        if (day, hour) in self.missing_hours:
            raise bi.SourceError("missing hour")
        return self.archive.get((day, hour), [])

    def repo_infos(self, repos):
        self.batches.append(list(repos))
        return {r: {"licence": self.licences[r], "releases": self.releases.get(r, [])} for r in repos if r in self.licences}

    def download(self, url, limit):
        self.downloads.append(url)
        return self.files[url]


def server_limit():
    """The largest `.vsix` the main server keeps: its `MAX_VSIX_BYTES` is the largest file one work item carries."""
    root = pathlib.Path(__file__).resolve().parents[3]
    server = (root / "ember-units/ember-server/src/vscode_extensions.rs").read_text()
    assert "MAX_VSIX_BYTES: usize = ember_network::work::MAX_WRITE as usize;" in server
    work = (root / "drivers/ember-network/src/work/mod.rs").read_text()
    factors = re.search(r"pub const MAX_WRITE: u64 = ([\d* ]+);", work)[1]
    return math.prod(int(f) for f in factors.split("*"))


LICENCES = {"MIT", "Apache-2.0", "GPL-3.0"}
TODAY = dt.date(2026, 12, 20)


def add_repo(net, repo, licence="MIT", tag="v1.2.0", manifest=None, created=dt.date(2025, 1, 1)):
    net.topic[repo] = created
    net.licences[repo] = licence
    rel = release(tag, ["tool.vsix"], repo=repo)
    net.releases[repo] = [rel]
    net.files[rel["assets"][0]["browser_download_url"]] = manifest if manifest is not None else vsix()


class Manifest(unittest.TestCase):
    def test_reads_id_and_version_and_needs_engines(self):
        self.assertEqual(bi.vsix_manifest(vsix("Acme", "Tool", "2.0.1")), ("Acme.Tool", "2.0.1"))
        self.assertIsNone(bi.vsix_manifest(vsix(engines=False)))
        self.assertIsNone(bi.vsix_manifest(b"not a zip"))


class Archive(unittest.TestCase):
    def test_finds_release_events_with_a_vsix(self):
        lines = [
            archive_line("a/one", ["one-1.0.vsix"]),
            archive_line("b/two", ["two.zip"]),
            archive_line("c/three", ["three.vsix"], kind="PushEvent"),
            "not json",
        ]
        self.assertEqual(bi.archive_vsix_repos(lines), {"a/one"})


class Releases(unittest.TestCase):
    def test_latest_stable_release_with_a_vsix(self):
        rels = [
            release("v3", ["x.vsix"], prerelease=True),
            release("v2", ["notes.txt"]),
            release("v1", ["x.vsix"]),
        ]
        tag, asset = bi.latest_vsix_release(rels)
        self.assertEqual(tag, "v1")
        self.assertTrue(asset["name"].endswith(".vsix"))
        self.assertIsNone(bi.latest_vsix_release([release("v1", ["a.zip"])]))


class Search(unittest.TestCase):
    def test_splits_date_ranges_under_the_result_limit(self):
        counts = {}

        def count(a, b):
            counts[(a, b)] = (b - a).days + 1
            return counts[(a, b)]

        ranges = bi.date_splits(count, dt.date(2020, 1, 1), dt.date(2026, 12, 19), limit=100)
        self.assertEqual(ranges[0][0], dt.date(2020, 1, 1))
        self.assertEqual(ranges[-1][1], dt.date(2026, 12, 19))
        for (a, b), (c, _) in zip(ranges, ranges[1:]):
            self.assertEqual(b + dt.timedelta(days=1), c)
        self.assertTrue(all(counts[r] < 100 for r in ranges))


class Build(unittest.TestCase):
    def build(self, net, prev=None, backfill=2):
        return bi.build(prev or {}, net, TODAY, backfill, LICENCES, {"ms-python.vscode-pylance": "detachhead.basedpyright"})

    def test_a_licensed_extension_is_indexed(self):
        net = FakeNet()
        add_repo(net, "acme/tool")
        out = self.build(net)
        self.assertEqual(
            out["extensions"],
            [{"id": "acme.tool", "repo": "acme/tool", "version": "1.2.0", "vsix_url": "https://github.com/acme/tool/releases/download/v1.2.0/tool.vsix", "license": "MIT"}],
        )
        self.assertEqual(out["alternatives"], {"ms-python.vscode-pylance": "detachhead.basedpyright"})
        self.assertEqual(out["archive_through"], "2026-12-19")

    def test_unlicensed_or_not_an_extension_is_left_out(self):
        net = FakeNet()
        add_repo(net, "a/none", licence=None)
        add_repo(net, "b/noassert", licence="NOASSERTION")
        add_repo(net, "c/noengines", manifest=vsix(engines=False))
        self.assertEqual(self.build(net)["extensions"], [])
        # Not licensed: never downloaded.
        self.assertEqual(len(net.downloads), 1)

    def test_a_vsix_the_server_would_refuse_is_left_out(self):
        net = FakeNet()
        info = {"licence": "MIT", "releases": [release("v1", ["a.vsix"], repo="acme/tool")]}
        asset = info["releases"][0]["assets"][0]
        net.files[asset["browser_download_url"]] = vsix()
        asset["size"] = server_limit()
        self.assertEqual(bi.check_repo(net, "acme/tool", info, LICENCES)["id"], "acme.tool")
        asset["size"] += 1
        self.assertIsNone(bi.check_repo(net, "acme/tool", info, LICENCES))

    def test_archive_days_after_the_last_build_find_new_repos(self):
        net = FakeNet()
        add_repo(net, "acme/tool")
        del net.topic["acme/tool"]
        net.archive[(dt.date(2026, 12, 19), 5)] = [archive_line("acme/tool", ["tool.vsix"])]
        out = self.build(net, prev={"extensions": [], "archive_through": "2026-12-18"})
        self.assertEqual([e["id"] for e in out["extensions"]], ["acme.tool"])

    def test_first_build_backfills_set_days(self):
        net = FakeNet()
        add_repo(net, "acme/tool")
        del net.topic["acme/tool"]
        net.archive[(dt.date(2026, 12, 18), 0)] = [archive_line("acme/tool", ["tool.vsix"])]
        self.assertEqual(len(self.build(net, backfill=2)["extensions"]), 1)
        self.assertEqual(len(self.build(net, backfill=1)["extensions"]), 0)

    def test_known_repos_are_rechecked_for_newer_releases(self):
        net = FakeNet()
        add_repo(net, "acme/tool", tag="v2.0.0", manifest=vsix(version="2.0.0"))
        del net.topic["acme/tool"]
        prev = {"extensions": [{"id": "acme.tool", "repo": "acme/tool", "version": "1.0.0", "vsix_url": "u", "license": "MIT"}], "archive_through": "2026-12-19"}
        self.assertEqual(self.build(net, prev)["extensions"][0]["version"], "2.0.0")

    def test_a_gone_repo_drops_its_entries(self):
        net = FakeNet()
        for i in range(3):
            add_repo(net, f"k/keep{i}", manifest=vsix(name=f"keep{i}"))
        prev = {"extensions": [{"id": "gone.x", "repo": "gone/x", "version": "1", "vsix_url": "u", "license": "MIT"}], "archive_through": "2026-12-19"}
        self.assertNotIn("gone.x", [e["id"] for e in self.build(net, prev)["extensions"]])

    def test_one_id_keeps_the_newest_version(self):
        net = FakeNet()
        add_repo(net, "a/fork", manifest=vsix(version="1.10.0"))
        add_repo(net, "b/orig", manifest=vsix(version="1.9.0"))
        out = self.build(net)["extensions"]
        self.assertEqual([(e["repo"], e["version"]) for e in out], [("a/fork", "1.10.0")])

    def test_a_failing_source_is_skipped_not_fatal(self):
        net = FakeNet()
        add_repo(net, "acme/tool")
        net.search_fails = True
        net.missing_hours.add((dt.date(2026, 12, 19), 3))
        prev = {"extensions": [{"id": "acme.tool", "repo": "acme/tool", "version": "1.2.0", "vsix_url": "u", "license": "MIT"}], "archive_through": "2026-12-18"}
        self.assertEqual([e["id"] for e in self.build(net, prev)["extensions"]], ["acme.tool"])

    def test_output_is_sorted_and_stable(self):
        net = FakeNet()
        add_repo(net, "z/zed", manifest=vsix(publisher="z", name="zed"))
        add_repo(net, "a/aa", manifest=vsix(publisher="a", name="aa"))
        out = self.build(net)
        self.assertEqual([e["id"] for e in out["extensions"]], ["a.aa", "z.zed"])
        self.assertEqual(bi.dumps(out), bi.dumps(json.loads(bi.dumps(out))))


    def test_repos_are_read_in_batches(self):
        net = FakeNet()
        for i in range(bi.BATCH + 1):
            add_repo(net, f"r/r{i}", manifest=vsix(name=f"r{i}"))
        self.build(net)
        self.assertEqual([len(b) for b in net.batches], [bi.BATCH, 1])

    def test_daily_topic_search_reads_repos_pushed_since_the_last_build(self):
        net = FakeNet()
        add_repo(net, "acme/tool")
        self.build(net)
        self.assertEqual(set(net.pushed_since), {None})
        net.pushed_since.clear()
        self.build(net, prev={"extensions": [], "archive_through": "2026-12-18"})
        self.assertEqual(set(net.pushed_since), {dt.date(2026, 12, 18)})


class RateLimit(unittest.TestCase):
    def test_waits_until_the_reset_when_the_budget_is_spent(self):
        self.assertEqual(bi.rate_wait({"x-ratelimit-remaining": "0", "x-ratelimit-reset": "1100"}, now=1000), 101)
        self.assertEqual(bi.rate_wait({"retry-after": "30"}, now=1000), 30)
        self.assertIsNone(bi.rate_wait({"x-ratelimit-remaining": "12"}, now=1000))
        # Never longer than an hour and a minute, the length of one budget window.
        self.assertEqual(bi.rate_wait({"x-ratelimit-remaining": "0", "x-ratelimit-reset": "999999"}, now=0), 3660)


class Guard(unittest.TestCase):
    def test_refuses_an_index_under_half_the_last(self):
        prev = {"extensions": [{"id": str(i)} for i in range(10)]}
        bi.check_shrink(prev, {"extensions": [{"id": str(i)} for i in range(5)]})
        with self.assertRaises(bi.Shrunk):
            bi.check_shrink(prev, {"extensions": [{"id": str(i)} for i in range(4)]})
        bi.check_shrink({}, {"extensions": []})


class Files(unittest.TestCase):
    def test_checked_in_lists_parse(self):
        import pathlib

        here = pathlib.Path(bi.__file__).parent
        alts = bi.load_alternatives(here / "alternatives.json")
        self.assertEqual(alts["ms-python.vscode-pylance"], "detachhead.basedpyright")
        lic = bi.load_licences(here / "licences.json")
        self.assertIn("MIT", lic)
        self.assertNotIn("NOASSERTION", lic)


if __name__ == "__main__":
    unittest.main()
