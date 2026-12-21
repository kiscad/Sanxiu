#!/usr/bin/env python3
"""Inspect the lock graph anywhere. Build and test only on a native Mac."""

import argparse
import json
import os
import platform
import re
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
from candidate import ROOT, build, clean_commit, require, run

TARGETS = {"arm64": "aarch64-apple-darwin", "x86_64": "x86_64-apple-darwin"}
DEPS = (
    "gpui-pre-macos",
    "gpui-pre-apple",
    "rusqlite",
    "libsqlite3-sys",
    "dotlottie-rs",
    "bindgen",
    "objc2-metal",
)


def inspect(target, offline):
    cmd = ["cargo", "tree", "--locked", "--target", target, "-p", "writer"]
    if offline:
        cmd.append("--offline")
    lines = run(*cmd, "--prefix", "none").splitlines()
    graph = {}
    for name in DEPS:
        versions = {line.split()[1] for line in lines if line.startswith(name + " v")}
        require(len(versions) == 1, f"Missing or ambiguous locked dependency {name}")
        graph[name] = next(iter(versions))
    features = run(*cmd, "-e", "features")
    graph["runtime_shaders"] = 'gpui-pre-apple feature "runtime_shaders"' in features
    return graph


def native_target():
    require(
        platform.system() == "Darwin",
        "Native macOS required. Use inspect for dependency checks only.",
    )
    cpu = platform.machine()
    require(cpu in TARGETS, "Unknown Mac CPU")
    translated = subprocess.run(
        ["/usr/sbin/sysctl", "-in", "sysctl.proc_translated"],
        text=True,
        capture_output=True,
        check=False,
    )
    require(translated.stdout.strip() != "1", "Use a native terminal without Rosetta")
    return TARGETS[cpu]


def native_host():
    target = native_target()
    compiler = run("rustc", "-vV")
    require(
        f"host: {target}" in compiler.splitlines(),
        "Rust host does not match native CPU",
    )
    return target


def native_check(args):
    target = native_host()
    revision = clean_commit()
    graph = inspect(target, args.offline)
    sdk = run("xcrun", "--sdk", "macosx", "--show-sdk-version")
    clang = run("xcrun", "--sdk", "macosx", "clang++", "--version").splitlines()[0]
    if not graph["runtime_shaders"]:
        for tool in ("metal", "metallib"):
            run("xcrun", "--sdk", "macosx", "--find", tool)
    results = {
        "target": target,
        "commit": revision,
        "macOS": platform.mac_ver()[0],
        "sdk": sdk,
        "clang": clang,
        "rustc": run("rustc", "-V"),
        "cargo": run("cargo", "-V"),
        "dependencies": graph,
    }
    print(json.dumps(results, indent=2))
    flags = ["--locked", "-j", str(args.jobs)]
    if args.offline:
        flags.append("--offline")
    with tempfile.TemporaryDirectory(prefix="sanxiu-mac-") as name:
        env = os.environ.copy()
        env.setdefault("CARGO_HOME", str(Path.home() / ".cargo"))
        env.setdefault("RUSTUP_HOME", str(Path.home() / ".rustup"))
        env.update(
            {
                "HOME": name,
                "XDG_DATA_HOME": name + "/data",
                "XDG_CONFIG_HOME": name + "/config",
                "WRITER_DATA_DIR": name + "/scratch",
                "SANXIU_PROFILE": "daily",
            }
        )
        for key, tests in [
            ("core_store", ["-p", "writer-core", "-p", "writer-store"]),
            ("fonts", ["-p", "writer-ui", "--lib", "code_highlight::mac_fonts::"]),
            (
                "app",
                [
                    "-p",
                    "writer",
                    "--features",
                    "daily",
                    "--bin",
                    "writer",
                    "--test",
                    "cli",
                    "--test",
                    "profiles",
                    "--test",
                    "vault_lease",
                    "--test",
                    "recovery_cli",
                ],
            ),
        ]:
            passed = run("cargo", "test", *flags, *tests, env=env)
            counts = re.findall(r"test result: ok\. (\d+) passed", passed)
            require(counts and sum(map(int, counts)) > 0, "Tests did not run")
            results[key + "_tests_passed"] = sum(map(int, counts))
    require(clean_commit() == revision, "Source changed during verification")
    meta = build(args.output.absolute(), "daily", args.offline, args.jobs)
    require(meta["commit"] == revision, "Recheck the updated source")
    results["writer_sha256"] = meta["writer_sha256"]
    results["build"] = meta["build"]
    results["source"] = meta["source"]
    results["doctor"] = run(
        args.output.absolute() / "writer",
        "doctor",
        cwd=ROOT,
        env={k: v for k, v in os.environ.items() if k != "SANXIU_PROFILE"},
    )
    (args.output / "mac-check.json").write_text(
        json.dumps(results, indent=2, ensure_ascii=False) + "\n"
    )
    print(json.dumps(results, indent=2, ensure_ascii=False))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    actions.add_parser("inspect").add_argument("--offline", action="store_true")
    native = actions.add_parser("build")
    native.add_argument("output", type=Path)
    native.add_argument("--offline", action="store_true")
    native.add_argument("-j", "--jobs", type=int, default=3)
    args = parser.parse_args()
    if args.action == "inspect":
        print(
            json.dumps(
                {target: inspect(target, args.offline) for target in TARGETS.values()},
                indent=2,
            )
        )
    else:
        native_check(args)


if __name__ == "__main__":
    try:
        main()
    except (OSError, KeyError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"Mac verification failed · {error}")
