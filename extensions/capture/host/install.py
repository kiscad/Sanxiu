"""Register one browser for one Sanxiu profile without touching its vault or binding."""

import argparse
import base64
import hashlib
import json
import os
import shlex
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BROWSERS = {
    "chromium": ("chromium", "Chromium"),
    "chrome": ("google-chrome", "Google/Chrome"),
    "testing": ("google-chrome-for-testing", "Google/Chrome for Testing"),
}


def locations(profile, browser):
    home = Path.home()
    xdg = Path(os.environ.get("XDG_CONFIG_HOME", ""))
    base = xdg if xdg.is_absolute() else home / ".config"
    namespace = "sanxiu-dev" if profile == "dev" else "ulysses-rust"
    app = base / namespace
    browser_dir = base / BROWSERS[browser][0]
    if sys.platform == "darwin":
        support = home / "Library/Application Support"
        browser_dir = support / BROWSERS[browser][1]
        native = support / ("Sanxiu Dev" if profile == "dev" else "Sanxiu") / "Settings"
        if not xdg.is_absolute() and (native.exists() or not app.exists()):
            app = native
    return app / "capture-v1", browser_dir / "NativeMessagingHosts"


def atomic(path, content, mode):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as f:
        try:
            os.fchmod(f.fileno(), mode)
            f.write(content)
            f.flush()
            os.fsync(f.fileno())
            os.replace(f.name, path)
        finally:
            Path(f.name).unlink(missing_ok=True)


def register(profile, browser, uninstall=False):
    root, registration = locations(profile, browser)
    host_name = "org.sanxiu.capture." + profile
    manifest = registration / (host_name + ".json")
    directory = root / ("host-" + browser)
    launcher = directory / "launch"
    script = directory / "bridge.py"
    if manifest.is_symlink() or (
        manifest.exists()
        and json.loads(manifest.read_bytes()).get("path") != str(launcher)
    ):
        raise SystemExit(
            "Existing registration has a different owner. Remove it with its original installer."
        )
    for path in (root, directory):
        if path.is_symlink() or (
            path.exists()
            and (path.stat().st_uid != os.getuid() or path.stat().st_mode & 0o077)
        ):
            raise SystemExit(
                "Host requires a private capture-v1 directory owned by this user."
            )
    if uninstall:
        manifest.unlink(missing_ok=True)
        launcher.unlink(missing_ok=True)
        script.unlink(missing_ok=True)
        if directory.is_dir() and not any(directory.iterdir()):
            directory.rmdir()
        return
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    key = json.loads((ROOT / "public-keys.json").read_bytes())[profile]
    digest = hashlib.sha256(base64.b64decode(key, validate=True)).hexdigest()[:32]
    extension_id = "".join(chr(97 + int(h, 16)) for h in digest)
    origin = "chrome-extension://" + extension_id + "/"
    registration_data = {
        "name": host_name,
        "description": "Sanxiu local capture queue · " + profile,
        "path": str(launcher),
        "type": "stdio",
        "allowed_origins": [origin],
    }
    # Bake in paths and the sole permitted extension origin. Ignore the browser's
    # configuration environment and never use the browser's arguments as a command.
    command = shlex.join([sys.executable, "-IB", str(script), origin])
    atomic(script, Path(__file__).with_name("bridge.py").read_bytes(), 0o600)
    atomic(launcher, ("#!/bin/sh\nexec " + command + ' "$@"\n').encode(), 0o700)
    atomic(
        manifest,
        json.dumps(registration_data, ensure_ascii=False, indent=2).encode(),
        0o600,
    )
    print(f"Registered {host_name} for {browser} ({extension_id}).")
    print("Load unpacked:", ROOT / "build" / profile)


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", choices=("dev", "daily"), default="dev")
    parser.add_argument("--browser", choices=BROWSERS, required=True)
    parser.add_argument("--uninstall", action="store_true")
    register(**vars(parser.parse_args()))
