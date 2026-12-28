import json
import os
import tomllib
from pathlib import Path

requested = os.getenv("LIBRARY")
version = os.getenv("RELEASE_VERSION")
registry = os.getenv("REGISTRY", "check")
publishing = registry != "check"
libraries = {"eviltransform": "eviltransform-fast", "jenksbins": "jenksbins"}
license_text = Path("LICENSE").read_bytes()
workspace = json.loads(Path("package-lock.json").read_text())["packages"]

if registry not in {"check", "crates.io", "pypi", "npm"}:
    raise SystemExit("Unknown registry")
if requested and requested not in libraries:
    raise SystemExit("Unknown library")
if publishing and (requested not in libraries or not version):
    raise SystemExit("Select a library and enter its exact version to publish")

for library, distribution in libraries.items():
    root = Path("packages", library)
    cargo = {}
    for language in ["rust", "python", "typescript"]:
        manifest = root / language / "Cargo.toml"
        cargo[language] = tomllib.loads(manifest.read_text())["package"]
        if language != "typescript" and (manifest.parent / "LICENSE").read_bytes() != license_text:
            raise SystemExit(f"{manifest.parent}: LICENSE does not match repository")
    npm = json.loads((root / "typescript/package.json").read_text())
    pypi = tomllib.loads((root / "python/pyproject.toml").read_text())["project"]
    locked = workspace[(root / "typescript").as_posix()]
    if any(npm[field] != locked[field] for field in ("name", "version")):
        raise SystemExit(f"{library}: stale package-lock.json")
    if cargo["rust"]["name"] != library or not npm["name"] == pypi["name"] == distribution:
        raise SystemExit(f"{library}: inconsistent package names")
    versions = {manifest["version"] for manifest in [*cargo.values(), npm]}
    if len(versions) != 1 or pypi["dynamic"] != ["version"]:
        raise SystemExit(f"{library}: inconsistent versions")
    if library == requested and version and version not in versions:
        raise SystemExit(f"{library}: requested version does not match source")
    print(library, distribution, npm["version"])
