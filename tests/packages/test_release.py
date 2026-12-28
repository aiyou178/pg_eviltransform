import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def invoke(script, *args, **settings):
    return subprocess.run(
        [sys.executable, script, *args],
        cwd=ROOT,
        env={**os.environ, **settings},
        capture_output=True,
        text=True,
        encoding="utf-8",
    )


class ReleaseTests(unittest.TestCase):
    def test_release_requires_exact_library_registry_and_version(self):
        import tomllib

        for family in ("eviltransform", "jenksbins"):
            manifest = ROOT / "packages" / family / "rust/Cargo.toml"
            version = tomllib.loads(manifest.read_text())["package"]["version"]
            for registry in ("crates.io", "pypi", "npm"):
                settings = dict(LIBRARY=family, REGISTRY=registry, RELEASE_VERSION=version)
                result = invoke("scripts/check-library-versions.py", **settings)
                self.assertEqual(result.returncode, 0, result.stderr)
                for invalid in [
                    {"LIBRARY": ""},
                    {"LIBRARY": "unknown"},
                    {"REGISTRY": "unknown"},
                    {"RELEASE_VERSION": ""},
                    {"RELEASE_VERSION": "v" + version},
                ]:
                    result = invoke("scripts/check-library-versions.py", **(settings | invalid))
                    self.assertNotEqual(result.returncode, 0)

    def test_speed_gate_requires_majority_against_fastest(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "data.tsv"

            def check(family, times):
                path.write_text("".join(
                    f"{case}\tours\t{elapsed}\n{case}\tslow\t4\n{case}\tfast\t1\n"
                    for case, elapsed in times
                ))
                return invoke("benchmarks/report.py", path, "--require-win", family)

            coordinates = [("batch", 0.89), ("scalar", 0.90)]
            bins = [("unique", 1.02), ("repeated", 0.11), ("fractional", 0.57)]
            for family, times in [("eviltransform", coordinates), ("jenksbins", bins)]:
                result = check(family, times)
                self.assertEqual(result.returncode, 0, result.stderr)
                for invalid in [
                    times[:-1],
                    times + [times[0]],
                    *[times[:-1] + [(times[-1][0], bad)] for bad in [0.91, 0, -1, "nan", "inf"]],
                ]:
                    self.assertNotEqual(check(family, invalid).returncode, 0)
                path.write_text("".join(f"{case}\tours\t0.1\n{case}\tslow\t4\n" for case, _ in times))
                result = invoke("benchmarks/report.py", path, "--require-win", family)
                self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
