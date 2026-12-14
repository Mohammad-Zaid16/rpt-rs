#!/usr/bin/env python3
"""Render a Crystal Reports (.rpt) file to PDF from a live PostgreSQL database.

A thin wrapper around the already-built Rust renderer. It picks the renderer for the operating
system it runs on (target/release/rpt-render.exe on Windows, target/release/rpt-render on macOS
and other Unix systems), checks its inputs, runs the renderer with --db, and exits with the
renderer's own exit code.

The database connection comes from the RPT_DB_URL environment variable, which the renderer reads
itself. This script never reads, prints or logs its value.

Standard library only. Experimental: rpt-rs does not claim full Crystal Reports compatibility.
"""

from __future__ import annotations

import argparse
import os
import platform
import shlex
import subprocess
import sys
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
RELEASE_DIR = SCRIPT_DIR / "target" / "release"
DB_URL_VAR = "RPT_DB_URL"


def detect_os() -> str:
    """'windows', 'macos' or 'other' (Linux and other Unix systems use the macOS layout)."""
    system = platform.system()
    if system == "Windows":
        return "windows"
    if system == "Darwin":
        return "macos"
    return "other"


HOST_OS = detect_os()
RENDERER_NAME = "rpt-render.exe" if HOST_OS == "windows" else "rpt-render"
RENDERER = RELEASE_DIR / RENDERER_NAME

# Exit code for problems this script detects before the renderer runs (argparse uses 2 as well).
EXIT_USAGE = 2


def param_arg(text: str) -> str:
    """argparse type for -p: require `Name=Value` with a non-empty name (the value may be empty)."""
    name, sep, _value = text.partition("=")
    if not sep or not name.strip():
        raise argparse.ArgumentTypeError(f"expected Name=Value, got {text!r}")
    return text


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="render_report.py",
        description=(
            "Render a Crystal Reports .rpt file to PDF with rpt-render, fetching rows live from "
            f"the database in the {DB_URL_VAR} environment variable."
        ),
        epilog=(
            "examples:\n"
            "  python render_report.py report.rpt\n"
            "  python render_report.py report.rpt -o out/report.pdf -p pCoID=1 -p pFromDate=2026-07-01\n"
            "\n"
            f"The connection URL is read by the renderer from {DB_URL_VAR}; it is never printed.\n"
            f"Renderer on this system ({describe_host()}): {RENDERER}\n"
            "Use `rpt inputs <file.rpt>` to list a report's parameters and their types."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("report", type=Path, help="path to the .rpt file to render")
    parser.add_argument(
        "-o",
        "--output",
        type=Path,
        help=(
            "output path: a .xlsx path writes an Excel workbook, any other path a PDF "
            "(default: the report's path with a .pdf extension)"
        ),
    )
    parser.add_argument(
        "-p",
        "--param",
        dest="params",
        action="append",
        default=[],
        type=param_arg,
        metavar="Name=Value",
        help="report parameter; repeat for several parameters (or for a multi-value parameter)",
    )
    parser.add_argument(
        "-v", "--verbose", action="store_true", help="pass -v to the renderer (shows the SQL sent)"
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="validate the inputs and print the renderer command without running it",
    )
    return parser


def error(message: str) -> None:
    print(f"ERROR: {message}", file=sys.stderr)


def describe_host() -> str:
    """A short label for messages, e.g. 'macOS (arm64)'. Never includes anything secret."""
    label = {"windows": "Windows", "macos": "macOS"}.get(HOST_OS, platform.system() or "unknown OS")
    machine = platform.machine()
    return f"{label} ({machine})" if machine else label


def renderer_problem() -> str | None:
    """Why the renderer cannot be run, or None if it looks usable."""
    if RENDERER.is_file():
        if HOST_OS != "windows" and not os.access(RENDERER, os.X_OK):
            return (
                f"renderer is not executable: {RENDERER}\n"
                f"       Fix it with:  chmod +x {shlex.quote(str(RENDERER))}"
            )
        return None
    message = (
        f"renderer not found for {describe_host()}: {RENDERER}\n"
        f"       Build it first, from {SCRIPT_DIR}:\n"
        "         cargo build --release -p rpt-render-cli"
    )
    # A renderer built for the other platform does not run here: say so rather than just "missing".
    other = RELEASE_DIR / ("rpt-render" if HOST_OS == "windows" else "rpt-render.exe")
    if other.is_file():
        message += (
            f"\n       Found {other.name}, which was built for a different operating system; "
            "rebuild on this machine."
        )
    if HOST_OS != "windows":
        message += "\n       If `cargo` is not found, install Rust first: https://rustup.rs"
    return message


def db_url_hint() -> str:
    """How to set RPT_DB_URL in this platform's usual shell (placeholders only)."""
    url = "postgres://<user>:<password>@localhost:5432/<database>"
    if HOST_OS == "windows":
        return f"In PowerShell:\n       $env:{DB_URL_VAR} = '{url}'"
    return f"In Terminal (zsh/bash):\n       export {DB_URL_VAR}='{url}'"


def format_command(cmd: list) -> str:
    """The command as this platform's shell would spell it (it never contains the URL)."""
    if HOST_OS == "windows":
        return subprocess.list2cmdline(cmd)
    return shlex.join(cmd)


def build_command(renderer: Path, report: Path, output: Path, params: list, verbose: bool) -> list:
    """The renderer's argument list. It never contains the connection URL.

    rpt-render's -o always writes PDF (and refuses a .xlsx path); a workbook is requested with
    --xlsx, so the flag is chosen from the output path's extension.
    """
    flag = "--xlsx" if output.suffix.lower() == ".xlsx" else "-o"
    cmd = [str(renderer), str(report), "--db", flag, str(output)]
    for p in params:
        cmd += ["-p", p]
    if verbose:
        cmd.append("-v")
    return cmd


def output_problem(output: Path) -> str | None:
    """Why a written file does not match the format its extension promises, or None.

    An .xlsx is a ZIP package (PK\\x03\\x04); a .pdf starts with %PDF. This catches an outdated
    renderer writing the wrong format into the file.
    """
    magic = {".xlsx": b"PK\x03\x04", ".pdf": b"%PDF"}.get(output.suffix.lower())
    if magic is None or not output.is_file():
        return None
    with output.open("rb") as f:
        head = f.read(len(magic))
    if head == magic:
        return None
    return (
        f"{output} is not a valid {output.suffix.lower()} file (signature {head.hex(' ')}); "
        "rebuild the renderer: cargo build --release -p rpt-render-cli"
    )


def main(argv: list | None = None) -> int:
    args = build_parser().parse_args(argv)

    report = args.report.expanduser().resolve()
    output = (args.output or args.report.with_suffix(".pdf")).expanduser().resolve()

    # Validate everything before starting the renderer, so a mistake is reported clearly rather
    # than as a renderer failure.
    problems = []
    if not report.is_file():
        problems.append(f"report file not found: {report}")
    elif report.suffix.lower() != ".rpt":
        problems.append(f"not an .rpt file: {report}")
    renderer_issue = renderer_problem()
    if renderer_issue:
        problems.append(renderer_issue)
    if output == report:
        problems.append("the output path must not be the report file itself")
    elif not output.parent.is_dir():
        problems.append(f"output folder does not exist: {output.parent}")
    db_url_set = bool(os.environ.get(DB_URL_VAR, "").strip())
    if not db_url_set and not args.dry_run:
        problems.append(f"{DB_URL_VAR} is not set. {db_url_hint()}")
    if problems:
        for p in problems:
            error(p)
        return EXIT_USAGE

    cmd = build_command(RENDERER, report, output, args.params, args.verbose)

    if args.dry_run:
        print(f"Dry run (nothing executed) on {describe_host()}. Renderer command:")
        print("  " + format_command(cmd))
        print(f"{DB_URL_VAR}: {'set' if db_url_set else 'NOT set'} (value not shown)")
        return 0

    print(f"Rendering {report.name} -> {output}")
    if args.params:
        print(f"Parameters: {', '.join(args.params)}")
    # Flush so these lines appear before the renderer's own output even when stdout is redirected.
    sys.stdout.flush()
    try:
        # The renderer inherits this process's environment (including RPT_DB_URL) and writes its
        # own progress/errors straight to the console.
        result = subprocess.run(cmd, check=False)
    except KeyboardInterrupt:
        error("interrupted")
        return 130
    except OSError as exc:
        error(f"could not start the renderer: {exc}")
        return 1

    if result.returncode == 0:
        problem = output_problem(output)
        if problem:
            error(problem)
            return 1
        if output.is_file():
            print(f"SUCCESS: wrote {output} ({output.stat().st_size:,} bytes)")
        else:
            print(f"WARNING: the renderer reported success but {output} was not found", file=sys.stderr)
    else:
        error(f"rpt-render failed with exit code {result.returncode} (see its messages above)")
    return result.returncode


if __name__ == "__main__":
    sys.exit(main())
