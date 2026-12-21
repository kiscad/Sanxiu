"""Exercise check-ssh via real OpenSSH, ephemeral credentials and loopback only.

Run with python3 -B tests/sync/ssh_loopback.py /absolute/path/to/writer.
Pass the Rust test executable and --contract for the transport trial.
Add --zsh to run the raw OpenSSH command through zsh -f before POSIX sh.
The CLI trial requires Linux. The isolated Rust contract also supports macOS.
Requires Paramiko and the OpenSSH client. No sshd or user configuration needed.
"""

import logging
import os
from pathlib import Path
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import threading

import paramiko


class ProbeServer(paramiko.ServerInterface):
    def __init__(self, key, root):
        self.key = key
        self.root = root
        self.requested = threading.Event()

    def check_auth_publickey(self, username, key):
        if username == "fixture" and key == self.key:
            return paramiko.AUTH_SUCCESSFUL
        return paramiko.AUTH_FAILED

    def get_allowed_auths(self, username):
        return "publickey"

    def check_channel_request(self, kind, chanid):
        if kind == "session":
            return paramiko.OPEN_SUCCEEDED
        return paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED

    def check_channel_exec_request(self, channel, command):
        text = command.decode("ascii")
        # Only the ephemeral test client key is accepted. No interactive
        # shell, file service, forwarding or persistent daemon is provided.
        if not text.startswith("sh -c 'unset CDPATH;") or str(self.root) not in text:
            return False
        if not any(marker in text for marker in (
            "command -v find", ".sanxiu-check-", "mktemp -d ./.sanxiu-",
            "read -r namespace hash size", "command -v cat",
        )):
            return False
        self.command = text
        self.requested.set()
        return True


def serve(listener, home, server_key, client_key, stop, login_shell):
    while not stop.is_set():
        try:
            stream, _ = listener.accept()
        except socket.timeout:
            continue
        with stream, paramiko.Transport(stream) as transport:
            transport.add_server_key(server_key)
            server = ProbeServer(client_key, home)
            try:
                transport.start_server(server=server)
                channel = transport.accept(4)
                if not channel or not server.requested.wait(2):
                    continue
                channel.settimeout(6)
                payload = channel.makefile("rb").read(1 << 20)
                result = subprocess.run(
                    [*login_shell, "-c", server.command],
                    env={"PATH": "/usr/bin:/bin", "HOME": str(home), "ZDOTDIR": str(home)},
                    cwd=home,
                    input=payload,
                    capture_output=True,
                    timeout=5,
                    check=False,
                )
                channel.sendall(result.stdout)
                channel.send_exit_status(result.returncode)
                channel.shutdown_write()
                channel.close()
                # Give OpenSSH time to consume the final status before the
                # transport context closes the loopback socket.
                transport.join(timeout=1.0)
            except (EOFError, paramiko.SSHException, ConnectionResetError):
                # The client aborts before authentication on a host-key error.
                continue


def trial(writer, home, listener, login_shell):
    ssh = shutil.which("ssh", path="/usr/bin:/bin")
    if not ssh:
        raise SystemExit("OpenSSH is required")
    config = home / "config"
    alias = "sanxiu-isolated"
    port = listener.getsockname()[1]
    repo = home / "remote"
    repo.mkdir(0o700)
    (repo / "unrelated").write_bytes(b"retained")
    known = home / "known_hosts"
    identity = home / "id_test"
    keys = []
    for name in ("host", "id_test", "other"):
        path = home / name
        subprocess.run(
            ["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", path],
            env={"PATH": "/usr/bin:/bin", "HOME": str(home)},
            check=True,
        )
        keys.append(paramiko.Ed25519Key.from_private_key_file(str(path)))
    host_key, client, other = keys

    config.write_text(f"""Host {alias}
    HostName 127.0.0.1
    User fixture
    HostKeyAlias isolated-host
    Port {port}
    IdentitiesOnly yes
    IdentityAgent none
    IdentityFile "{identity}"
    UserKnownHostsFile "{known}"
    GlobalKnownHostsFile /dev/null
    CheckHostIP no
    PasswordAuthentication no
    KbdInteractiveAuthentication no
    HostKeyAlgorithms ssh-ed25519
""")
    wrapper = home / "ssh"
    wrapper.write_text(
        "#!/bin/sh\n"
        f"exec {shlex.quote(ssh)} -F {shlex.quote(str(config))} \"$@\"\n"
    )
    wrapper.chmod(0o700)
    stop = threading.Event()
    process = threading.Thread(
        target=serve, args=(listener, home, host_key, client, stop, login_shell), daemon=True
    )
    process.start()

    def run(label, status, expected):
        command = [writer, "check-ssh", f"{alias}:{repo}"]
        before = known.read_bytes()
        result = subprocess.run(
            command,
            cwd=home,
            env={
                "HOME": str(home),
                "PATH": f"{home}:/usr/bin:/bin",
                "WRITER_DATA_DIR": str(home / "never-open"),
            },
            capture_output=True,
            text=True,
            timeout=15,
            stdin=subprocess.DEVNULL,
            check=False,
        )
        output = result.stdout + result.stderr
        assert result.returncode == status and expected in output, (label, output)
        assert not any(secret in output for secret in (str(home), alias, client.get_base64()))
        assert known.read_bytes() == before
        assert not (home / "never-open").exists()
        assert sorted(p.name for p in repo.iterdir()) == ["unrelated"]
        assert (repo / "unrelated").read_bytes() == b"retained"
        if status == 0:
            assert "远端余量 · unknown" not in output
        print(f"PASS {label}")

    def trust(key):
        known.write_text(f"isolated-host ssh-ed25519 {key.get_base64()}\n")

    try:
        if "--contract" in sys.argv:
            trust(host_key)
            result = subprocess.run(
                # Older test binaries rely on PATH, which is unsafe on macOS.
                # Only match the test with an explicit path to our -F wrapper.
                [
                    writer,
                    "--exact",
                    "sync::protocol::tests::contract::isolated_openssh_loopback_contract",
                    "--ignored",
                    "--nocapture",
                ],
                cwd=home,
                env={
                    "HOME": str(home),
                    "PATH": f"{home}:/usr/bin:/bin",
                    "SANXIU_CONTRACT_HOME": str(home),
                    "WRITER_DATA_DIR": str(home / "never-open"),
                },
                capture_output=True,
                text=True,
                timeout=180,
                stdin=subprocess.DEVNULL,
                check=False,
            )
            assert result.returncode == 0 and "1 passed" in result.stdout, (
                result.stdout, result.stderr
            )
            print(result.stdout)
            return
        known.touch()
        run("untrusted host", 1, "请在终端核对")
        trust(other)
        run("changed host key", 1, "请在终端核对")
        trust(host_key)
        original = config.read_text()
        config.write_text(original.replace(str(identity), str(home / "other")))
        run("wrong client key", 1, "未接受 SSH 密钥")
        config.write_text(original)
        run("agentless key and disk capacity", 0, "0700")
        repo.chmod(0o750)
        run("group-access warning", 0, "请检查其他用户")
        repo.chmod(0o500)
        if not os.access(repo, os.W_OK):
            run("read-only directory", 1, "目录和访问权限")
        repo.chmod(0o700)
        test_encrypted_setup(writer, home, repo, alias)
        (home / "library.sqlite").write_bytes(b"vault marker")
        run("same-host alias inside vault", 1, "不能重合或相互嵌套")
    finally:
        repo.chmod(0o700)
        stop.set()
        process.join(5)


def test_encrypted_setup(writer, home, repo, alias):
    env = {
        "HOME": str(home),
        "PATH": f"{home}:/usr/bin:/bin",
        "SANXIU_PROFILE": "dev",
        "WRITER_DATA_DIR": str(home / "never-open"),
    }

    def invoke(*args, status=0):
        res = subprocess.run(
            [writer, *args],
            cwd=home,
            env=env,
            text=True,
            capture_output=True,
            stdin=subprocess.DEVNULL,
            timeout=25,
            check=False,
        )
        assert res.returncode == status, (res.returncode, res.stdout, res.stderr)
        assert "AGE-SECRET" not in res.stdout + res.stderr
        return res.stdout

    key = home / "fixture.agekey"
    prefix = invoke("generate-repository-key", key).split()[-1]
    assert prefix.startswith("age+") and prefix.endswith("+")
    assert key.stat().st_mode & 0o777 == 0o600
    init = ["init-encrypted-ssh", key, "main", f"{alias}:{repo}"]
    assert prefix in invoke(*init)
    markers = list(repo.glob("04-*.bundle"))
    assert len(markers) == 1 and markers[0].read_bytes().startswith(b"age-encryption.org/v1")
    assert key.read_bytes().strip() not in markers[0].read_bytes()
    invoke(*init, status=1)
    assert len(list(repo.glob("04-*.bundle"))) == 1
    assert not (home / "never-open").exists()
    env["XDG_CONFIG_HOME"] = str(home / "fresh-device")
    assert prefix in invoke("import-repository-key", key)
    local = home / "fresh-device/sanxiu-dev/repository-keys" / prefix.split("+")[1]
    assert local.read_bytes() == key.read_bytes()
    markers[0].unlink()
    print("PASS encrypted marker via real OpenSSH, no-overwrite, and clean profile key import")


if __name__ == "__main__":
    if sys.platform == "darwin" and "--contract" not in sys.argv:
        raise SystemExit("The Mac CLI uses system SSH. Use the Rust test binary with --contract.")
    shell = ["/bin/sh"]
    if "--zsh" in sys.argv:
        zsh = shutil.which("zsh")
        if not zsh:
            raise SystemExit("--zsh requires zsh on PATH")
        shell = [zsh, "-f"]
    logging.getLogger("paramiko.transport").setLevel(logging.CRITICAL)
    with tempfile.TemporaryDirectory(prefix="Sanxiu SSH ", dir="/tmp") as directory, socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.settimeout(0.25)
        listener.listen()
        trial(Path(sys.argv[1]).resolve(strict=True), Path(directory), listener, shell)
