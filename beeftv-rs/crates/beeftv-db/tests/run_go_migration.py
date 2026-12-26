"""Exercise original Go history, the offline CLI, Rust restarts and Go re-opening."""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[4]
BACKEND = ROOT / "backend"
CACHE = ROOT / ".local/cache/p1-seven/tmp"
HISTORIES = ("product-v1", "agent-v6", "product-v7", "preview-v9", "go-v58", "go-v59")


def fingerprint(path):
    with path.open("rb") as stream:
        return hashlib.sha256(stream.read()).hexdigest()


def sql_read(path, sql):
    with contextlib.closing(sqlite3.connect(path.as_uri() + "?mode=ro&immutable=1", uri=True)) as db:
        return db.execute(sql).fetchall()


@contextlib.contextmanager
def go_temp(directory):
    # MinGW's assembler cannot reliably open paths outside the active code page.
    if os.name == "nt" and not str(directory).isascii():
        drive = next(d + ":" for d in "WZYXVUTSR" if not Path(d + ":/").exists())
        subprocess.run(["subst.exe", drive, directory], check=True)
        try:
            yield drive + "\\"
        finally:
            subprocess.run(["subst.exe", drive, "/D"], check=True)
    else:
        yield str(directory)


def go_samples(root, env, supplied_cli):
    sources = root / "sources"
    sources.mkdir()
    cli = supplied_cli or root / ("beeftv-schema-migrate.exe" if os.name == "nt" else "beeftv-schema-migrate")
    with go_temp(root) as temp:
        settings = dict(env, TEMP=temp, TMP=temp, TMPDIR=temp, GOTMPDIR=temp, CGO_ENABLED="1",
                        BEEFTV_SCHEMA_FIXTURE_DIR=str(sources))
        if not supplied_cli:
            subprocess.run(["go", "build", "-mod=readonly", "-o", cli, "./cmd/beeftv-schema-migrate"],
                           env=settings, cwd=BACKEND, check=True)
        subprocess.run(["go", "test", "-mod=readonly", "-count=1", "-run", "^TestExportMigrationFixtures$",
                        "./internal/database"], env=settings, cwd=BACKEND, check=True)
    return cli, sources


def verify(root, args):
    env = dict(os.environ, TEMP=str(root), TMP=str(root), TMPDIR=str(root))
    if args.offline:
        env.update(GOPROXY="off", GOTOOLCHAIN="local")
    cli, sources = go_samples(root, env, args.cli)
    migrated = root / "staged"

    def run(*options, fail=False):
        cmd = subprocess.run([cli, *options], env=env, stdout=subprocess.PIPE, check=False)
        result = json.loads(cmd.stdout)
        if fail != (cmd.returncode != 0) or result["tool"] != "beeftv-schema-migrate":
            raise RuntimeError(result.get("error", "CLI returned an unexpected status"))
        return result

    assert run("--version")["version"] == 59
    original = {f: fingerprint(f) for f in sources.iterdir()}
    for path in original:
        name = path.stem
        probe = run("--inspect", "--source", path)["before"]
        output = migrated / name / "open_ai_canvas.db"
        output.parent.mkdir(parents=True)
        if name not in HISTORIES:
            assert probe["kind"] == {"future": "future", "damaged": "incomplete"}[name]
            run("--source", path, "--output", output, fail=True)
            assert not output.exists()
            continue
        assert probe["kind"] == ("go_current" if name == "go-v59" else "go_legacy")
        report = run("--source", path, "--output", output)
        assert report["before"] == probe and report["after"]["ready"]
        previous = fingerprint(output)
        run("--source", path, "--output", output, fail=True)
        assert previous == fingerprint(output)
        print(name, "->", report["after"]["current"], "verified", flush=True)

    cargo = ["cargo", "test", "--locked", "-j", "2", "-p", "beeftv-db", "--test", "go_historical"]
    if args.offline:
        cargo.append("--offline")
    subprocess.run([*cargo, "--", "--ignored"], cwd=ROOT / "beeftv-rs", check=True,
                   env=dict(env, BEEFTV_TEST_GO_MIGRATED=str(migrated)))
    for name in HISTORIES:
        output = migrated / name / "open_ai_canvas.db"
        checked = run("--inspect", "--source", output)["before"]
        assert checked["kind"] == "go_current" and checked["ready"]
        reopened = migrated / name / "go-reopened.db"
        assert run("--source", output, "--output", reopened)["after"]["ready"]
        assert sql_read(reopened, "SELECT title FROM canvas_projects WHERE id='rust-canvas'") == [("新画布",)]
    assert {f: fingerprint(f) for f in sources.iterdir()} == original
    print("Go re-open, Rust writes, protected records and all cold source checks passed", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--cli", type=lambda name: Path(name).resolve(strict=True))
    CACHE.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="schema-", dir=CACHE) as directory:
        verify(Path(directory), parser.parse_args())
