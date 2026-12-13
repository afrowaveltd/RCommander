"""Format, compile and test RCommander before pushing (Linux or Windows)."""

import argparse
import os
from pathlib import Path
import subprocess
import tempfile


def run(*command, env=None):
    print(subprocess.list2cmdline(command), flush=True)
    subprocess.run(command, cwd=Path(__file__).resolve().parents[2], env=env, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "-p", "--package", action="append", default=[],
        help="Affected Cargo package (repeatable). Defaults to the workspace.",
    )
    parser.add_argument(
        "-t", "--test-filter", action="append", default=[],
        help="Focused test name or substring (repeatable). Defaults to all tests in scope.",
    )
    parser.add_argument(
        "--workspace-tests", action="store_true",
        help="Run all workspace targets after the focused checks.",
    )
    args = parser.parse_args()
    scope = [item for name in args.package for item in ("-p", name)] or ["--workspace"]

    run("cargo", "fmt", "--all")
    run("cargo", "fmt", "--all", "--check")
    run("cargo", "check", "--locked", *scope, "--all-targets")
    with tempfile.TemporaryDirectory(prefix="rcommander-check-") as profile:
        env = dict(os.environ, RCOMMANDER_CONFIG_DIR=profile)
        for test_filter in args.test_filter or [None]:
            filter_args = [] if test_filter is None else [test_filter]
            run("cargo", "test", "--locked", *scope, "--all-targets", *filter_args, env=env)
        if args.workspace_tests and (args.package or args.test_filter):
            run("cargo", "test", "--locked", "--workspace", "--all-targets", env=env)
    run("git", "diff", "--check", "HEAD")
    run("git", "--no-pager", "diff", "HEAD")


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        raise SystemExit(error.returncode)
