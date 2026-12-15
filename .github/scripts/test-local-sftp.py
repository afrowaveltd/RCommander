"""Run the ignored SFTP integration tests against disposable, loopback-only OpenSSH servers.

One `sshd` per scenario, all bound to 127.0.0.1 and speaking the inetd-style `-i` mode
that the invoking user is allowed to run without root. Every server authenticates the
invoking user with a freshly generated key, so nothing touches real accounts, real
`authorized_keys` files or a real `known_hosts`.

Scenarios:

    main           ed25519 + ecdsa + rsa host keys, all authentication methods the
                   fixture can offer (public key). The default negotiation target.
    ed25519        only an Ed25519 host key.
    ecdsa          only an ECDSA host key.
    rsa            only an RSA host key.
    mismatch       a server offering only `sntrup761x25519-sha512@openssh.com`, so
                   key exchange with the bundled libssh2 fails.

What this cannot cover: password and keyboard-interactive authentication both need
root (PAM or `/etc/shadow`), so those two paths stay at unit-test level.
"""

import getpass
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import threading
import time

# The ignored tests in crates/rc-remote/tests/sftp_local.rs.
TESTS = [
    "sftp_round_trips_files_against_a_real_server",
    "a_trusted_host_connects_without_a_new_question_and_without_a_duplicate_entry",
    "a_key_exchange_mismatch_is_reported_as_negotiation_not_as_a_rejected_password",
    "the_interactive_policy_asks_once_and_cancelling_stores_nothing",
    "an_additional_host_key_type_is_added_and_never_replaces_the_trusted_one",
    "each_single_host_key_type_the_fixture_offers_can_complete_a_session",
]

# Keep the vendor spelling supported by Ubuntu 24.04's OpenSSH 9.6. OpenSSH 9.9
# introduced the unqualified name for the same key-exchange method.
UNSUPPORTED_KEX = "sntrup761x25519-sha512@openssh.com"


def generate_key(path, kind, *, bits=None):
    command = ["ssh-keygen", "-q", "-t", kind, "-N", "", "-f", str(path)]
    if bits:
        command[4:4] = ["-b", str(bits)]
    subprocess.run(command, check=True)
    return path


def sshd_config(base, host_keys, extra="", authorized_keys=None):
    """Write an sshd configuration and return its path."""
    lines = [
        f'HostKey "{key}"' for key in host_keys
    ] + [
        f'AuthorizedKeysFile "{authorized_keys}"',
        f"AllowUsers {base['user']}",
        "StrictModes no",
        "PermitRootLogin no",
        "PasswordAuthentication no",
        "KbdInteractiveAuthentication no",
        "AuthenticationMethods publickey",
        "DisableForwarding yes",
        "PermitTTY no",
        "Subsystem sftp internal-sftp",
        "ForceCommand internal-sftp",
        "LogLevel VERBOSE",
    ]
    if extra:
        lines.append(extra)
    path = base["dir"] / f"sshd_config_{base['name']}"
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    # A configuration error must be caught here rather than looking like a failed test.
    subprocess.run(["/usr/sbin/sshd", "-t", "-f", str(path)], check=True)
    return path


def serve(listener, config, base):
    """Accept one connection and hand it to sshd in inetd mode."""
    listener.settimeout(1.0)
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline and not base["done"]:
        try:
            connection, _ = listener.accept()
        except TimeoutError:
            continue
        with connection:
            subprocess.run(
                ["/usr/sbin/sshd", "-i", "-e", "-f", str(config)],
                stdin=connection,
                stdout=connection,
                stderr=subprocess.DEVNULL,
                timeout=60,
                check=False,
            )
        base["served"] = base.get("served", 0) + 1


def main():
    user = getpass.getuser()
    with tempfile.TemporaryDirectory(prefix="rcommander-sftp-live-") as temporary:
        root = Path(temporary)
        remote = root / "remote"
        remote.mkdir()
        client_key = generate_key(root / "client", "ed25519")
        public = Path(str(client_key) + ".pub")

        # Host keys: the three types an OpenSSH server normally ships.
        ed25519 = generate_key(root / "host_ed25519", "ed25519")
        ecdsa = generate_key(root / "host_ecdsa", "ecdsa")
        rsa = generate_key(root / "host_rsa", "rsa", bits=3072)

        # Scenario name -> the environment variable the Rust test reads for its port.
        port_var = {
            "main": "RC_SFTP_TEST_PORT",
            "ed25519": "RC_SFTP_TEST_ED25519_PORT",
            "ecdsa": "RC_SFTP_TEST_ECDSA_PORT",
            "rsa": "RC_SFTP_TEST_RSA_PORT",
            "mismatch": "RC_SFTP_TEST_MISMATCH_PORT",
        }
        scenarios = {
            "main": {"keys": [ed25519, ecdsa, rsa], "extra": ""},
            "ed25519": {"keys": [ed25519], "extra": ""},
            "ecdsa": {"keys": [ecdsa], "extra": ""},
            "rsa": {"keys": [rsa], "extra": ""},
            "mismatch": {
                "keys": [ed25519, ecdsa, rsa],
                "extra": f"KexAlgorithms {UNSUPPORTED_KEX}",
            },
        }

        listeners = {}
        threads = []
        env = {
            **os.environ,
            "RCOMMANDER_CONFIG_DIR": str(root / "profile"),
            "RC_SFTP_TEST_HOST": "127.0.0.1",
            "RC_SFTP_TEST_USER": user,
            "RC_SFTP_TEST_KEY": str(client_key),
            "RC_SFTP_TEST_DIR": str(remote),
            "RC_SFTP_TEST_HOST_KEYS": ";".join(
                str(Path(str(key) + ".pub")) for key in (ed25519, ecdsa, rsa)
            ),
        }

        for name, scenario in scenarios.items():
            state = {
                "name": name,
                "dir": root,
                "user": user,
                "done": False,
            }
            config = sshd_config(
                state, scenario["keys"], scenario["extra"], authorized_keys=public
            )
            listener = socket.create_server(("127.0.0.1", 0))
            listeners[name] = listener
            env[port_var[name]] = str(listener.getsockname()[1])
            thread = threading.Thread(
                target=serve, args=(listener, config, state), daemon=True
            )
            thread.start()
            threads.append((thread, state))

        command = [
            "cargo",
            "test",
            "--locked",
            "-p",
            "rc-remote",
            "--features",
            "sftp",
            "--test",
            "sftp_local",
            "--",
            "--ignored",
            "--nocapture",
            "--test-threads",
            "1",
        ]
        status = subprocess.run(command, env=env, check=False).returncode

        for _, state in threads:
            state["done"] = True
        for thread, _ in threads:
            thread.join(timeout=5)
        for listener in listeners.values():
            listener.close()

        if status == 0 and any(remote.iterdir()):
            print("the SFTP tests left files in the remote scratch directory")
            return 1
        return status


if __name__ == "__main__":
    raise SystemExit(main())
