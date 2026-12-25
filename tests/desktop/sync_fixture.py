"""Synthetic attachment inside a private desktop test profile."""

import hashlib
import sqlite3


def attach(case):
    data = bytes(range(256)) * 1024
    sha = hashlib.sha256(data).hexdigest()
    relative = "assets/" + sha[:12] + "/fixture.bin"
    blob = case.vault / relative
    blob.parent.mkdir(exist_ok=True, parents=True)
    blob.write_bytes(data)
    with sqlite3.connect(case.db) as db:
        db.execute(
            "INSERT INTO assets(sha256,mime,byte_len,original_name,created_at) "
            "VALUES(?,'application/octet-stream',?,'fixture.bin',123)",
            (sha, len(data)),
        )
        db.execute(
            "INSERT INTO asset_refs(sha256,owner_kind,owner_id,role) "
            "SELECT ?,'sheet',id,'attachment' FROM sheets LIMIT 1",
            (sha,),
        )
    return relative, data
