"""Exercise encrypted backup and restore using disposable main and personal data."""
import hashlib
import os
from pathlib import Path
import secrets
import sqlite3
import subprocess
import tempfile
from contextlib import closing

HERE = Path(__file__).resolve().parent


def populate(root, label):
    root.mkdir(parents=True)
    with closing(sqlite3.connect(root / "open_ai_canvas.db")) as db:
        db.execute("CREATE TABLE workspace(id text primary key)")
        db.execute("INSERT INTO workspace VALUES (?)", (label,))
        db.commit()
    for path, data in {
        ".settings-key": secrets.token_bytes(32),
        "plugins/example/client/start.js": b"export const plugin = 1",
        "plugins/example/test/open_ai_canvas.db": b"example asset, not a database",
        "plugins/example/skills/shot/SKILL.md": b"# Shot",
        "plugin-packages/example.tgz": b"package",
        "skill-packages/shot/version.zip": b"skill",
        "resources/local.dat": b"asset",
    }.items():
        (root / path).parent.mkdir(parents=True, exist_ok=True)
        (root / path).write_bytes(data)


def check(db_path, label):
    with closing(sqlite3.connect(db_path)) as db:
        assert db.execute("SELECT id FROM workspace").fetchall() == [(label,)]


def run(root):
    data = root / "workspaces"
    restored = root / "recovered"
    backups = root / "archives"
    passfile = root / "passphrase"
    passfile.write_text(secrets.token_hex(32))
    passfile.chmod(0o600)
    populate(data, "main")
    person = Path("personal-workspaces") / "alice"
    populate(data / person, "individual")
    env = dict(os.environ, CANVAS_BACKEND_DATA_DIR=str(data), CANVAS_BACKUP_DIR=str(backups),
               CANVAS_BACKUP_PASSPHRASE_FILE=str(passfile), CANVAS_BACKUP_INCLUDE_RESOURCES="true")
    backup = ["bash", HERE / "backup-sqlite.sh"]
    subprocess.run(backup, env=env, check=True, stdout=subprocess.DEVNULL)
    archive, = backups.glob("*.tar.gz.enc")
    assert not list(backups.glob("*.tar.gz"))
    assert hashlib.sha256(archive.read_bytes()).hexdigest() == Path(str(archive) + ".sha256").read_text().split()[0]
    invoke = ["bash", HERE / "restore-backup.sh", archive, restored]
    subprocess.run(invoke, env=env, check=True, stdout=subprocess.DEVNULL)
    check(restored / "open_ai_canvas.db", "main")
    check(restored / person / "open_ai_canvas.db", "individual")
    for source in data.rglob("*"):
        if source.is_file() and (source.parent not in (data, data / person) or source.name == ".settings-key"):
            assert source.read_bytes() == (restored / source.relative_to(data)).read_bytes()
    assert subprocess.run(invoke, env=env, capture_output=True).returncode != 0
    link = data / "plugins" / "example" / "external"
    link.symlink_to(passfile)
    blocked = subprocess.run(backup, env=env, capture_output=True)
    assert blocked.returncode != 0 and b"contain links" in blocked.stderr
    assert list(backups.glob("*.tar.gz.enc")) == [archive]
    print("PASS encrypted main and personal backups, exact package trees, database scope and link rejection")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="beeftv-backup-") as folder:
        run(Path(folder))
