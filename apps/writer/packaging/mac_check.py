#!/usr/bin/env python3
"""Inspect the lock graph anywhere. Build and test only on a native Mac."""

import argparse
import ctypes
import errno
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


# Each combined Cargo invocation contains several test binaries. Require named
# successes, including the macOS-only checks, not just a nonzero total.
REQUIRED_TESTS = {
    "core_store": (
        "shortcuts::tests::platform_bindings_have_one_action_per_chord_and_ctrl_s_always_saves",
        "profile::tests::mac_installations_preserve_legacy_pointers_and_do_not_move_vaults",
        "t05_durability_fault_injection_and_idempotent_replay",
    ),
    "fonts": (
        "code_highlight::mac_fonts::tests::core_text_enumerates_code_latin_and_chinese_families",
    ),
    "app": (
        "mac::tests::dock_reopen_coalesces_launches_and_reads_the_last_saved_note",
        "tests::vault::bootstrap_pointer_failure_must_be_visible",
        "information_and_bad_arguments_never_open_or_migrate_a_vault",
        "finder_and_cli_use_native_paths_without_xdg_and_keep_old_daily_vaults",
        "duplicate_writer_is_stopped_before_sqlite_and_readers_still_work",
        "verify_recover_verify_preserves_newer_local_notes_and_is_idempotent",
    ),
}


def passed_tests(group, output):
    passed = re.findall(r"^test (.+?) \.\.\. ok$", output, re.MULTILINE)
    summaries = re.findall(
        r"^test result: ok\. (\d+) passed; 0 failed; \d+ ignored; "
        r"\d+ measured; \d+ filtered out;.*$",
        output,
        re.MULTILINE,
    )
    require(
        passed
        and len(summaries) == len(re.findall(r"^test result:", output, re.MULTILINE))
        and len(passed) == sum(map(int, summaries)),
        f"Incomplete Cargo test results for {group}",
    )
    missing = sorted(set(REQUIRED_TESTS[group]) - set(passed))
    require(not missing, f"Missing successful {group} tests: {', '.join(missing)}")
    return len(passed)


def translated_process():
    # Query the Python process itself. A subprocess may select another slice
    # of a universal binary. Apple documents ENOENT as the native fallback.
    try:
        sysctl = ctypes.CDLL(None, use_errno=True).sysctlbyname
    except AttributeError as error:
        raise ValueError("Rosetta status is unavailable") from error
    sysctl.argtypes = [
        ctypes.c_char_p,
        ctypes.c_void_p,
        ctypes.POINTER(ctypes.c_size_t),
        ctypes.c_void_p,
        ctypes.c_size_t,
    ]
    sysctl.restype = ctypes.c_int
    value = ctypes.c_int(-1)
    size = ctypes.c_size_t(ctypes.sizeof(value))
    result = sysctl(
        b"sysctl.proc_translated", ctypes.byref(value), ctypes.byref(size), None, 0
    )
    if result == -1:
        code = ctypes.get_errno()
        if code == errno.ENOENT:
            return False
        raise OSError(code, "Could not check this process for Rosetta translation")
    require(
        result == 0 and size.value == ctypes.sizeof(value) and value.value in (0, 1),
        "Unknown Rosetta translation state",
    )
    return value.value == 1


def native_target():
    require(
        platform.system() == "Darwin",
        "Native macOS required. Use inspect for dependency checks only.",
    )
    cpu = platform.machine()
    require(cpu in TARGETS, "Unknown Mac CPU")
    require(
        not translated_process(), "Use a native terminal and Python without Rosetta"
    )
    return TARGETS[cpu]


def native_host():
    target = native_target()
    for tool in ("rustc", "cargo"):
        require(
            f"host: {target}" in run(tool, "-vV").splitlines(),
            f"{tool} host does not match native CPU",
        )
    require(
        os.environ.get("CARGO_BUILD_TARGET", target) == target,
        "CARGO_BUILD_TARGET does not match native CPU",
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
    flags = ["--locked", "--target", target, "-j", str(args.jobs)]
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
            try:
                output = run(
                    "cargo",
                    "test",
                    *flags,
                    *tests,
                    "--",
                    "--format=pretty",
                    "--color=never",
                    env=env,
                )
            except subprocess.CalledProcessError as error:
                # Cargo emits failed assertions on the captured test stdout.
                if error.stdout:
                    sys.stderr.write(error.stdout)
                raise
            results[key + "_tests_passed"] = passed_tests(key, output)
    results["required_tests_passed"] = REQUIRED_TESTS
    require(clean_commit() == revision, "Source changed during verification")
    meta = build(args.output.absolute(), "daily", args.offline, args.jobs)
    require(meta["commit"] == revision, "Recheck the updated source")
    require(
        meta["target"] == target, "Candidate architecture differs from native tests"
    )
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
