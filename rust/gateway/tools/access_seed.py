"""Prepare owner-only inputs for an explicitly authorized, empty M1 NVS.

Run locally in a trusted, non-shared directory outside Git. The CSV and card
contain plaintext credentials. Never publish them or reuse an incomplete pair.
This tool neither inspects nor writes an NVS partition and never invokes IDF.
"""
import base64
import csv
import io
import os
from pathlib import Path
import secrets
import stat
import sys


def _render():
    name = "AtomFast-" + secrets.token_hex(4)
    ap = secrets.token_urlsafe(18)
    password = secrets.token_urlsafe(18)
    if ap == password:
        raise ValueError("independent credentials required")
    basic = base64.b64encode(("admin:" + password).encode("ascii")).decode("ascii")
    data = io.StringIO(newline="")
    csv.writer(data, lineterminator="\n").writerows([
        ("key", "type", "encoding", "value"),
        ("m1_access", "namespace", "", ""),
        ("ap_name", "data", "string", name),
        ("ap_pass", "data", "string", ap),
        ("basic", "data", "string", basic),
        ("install", "data", "string", "fresh-v1"),
    ])
    card = (
        "AtomFast M1 | Private owner access\n"
        f"Access point: {name}\nWi-Fi password: {ap}\n"
        f"Web login: admin\nWeb password: {password}\n"
    )
    return data.getvalue(), card


def _exists(path):
    # Include dangling links and fail closed on permission errors.
    try:
        path.lstat()
    except FileNotFoundError:
        return False
    return True


def _windows_volume(path):
    import ctypes
    from ctypes import wintypes

    if sys.version_info < (3, 13) or len(path.drive) != 2:
        return False
    kernel = ctypes.WinDLL("kernel32")
    flags = wintypes.DWORD()
    root = ctypes.c_wchar_p(path.anchor)
    return (
        kernel.GetDriveTypeW(root) == 3  # local fixed drive
        and kernel.GetVolumeInformationW(
            root, None, 0, None, None, ctypes.byref(flags), None, 0
        )
        and bool(flags.value & 8)  # FILE_PERSISTENT_ACLS
    )


def _check_path(path):
    if not path.is_absolute() or ".." in path.parts or not path.name:
        raise ValueError("new absolute directory required")
    if os.name == "nt":
        if any(os.path.isreserved(part) for part in path.parts[1:]) or not _windows_volume(path):
            raise ValueError("private local storage required")
    if _exists(path):
        raise FileExistsError("destination exists")
    for parent in reversed(path.parents):
        info = parent.lstat()
        if not stat.S_ISDIR(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError("unsafe parent")
        if _exists(parent / ".git") or (
            _exists(parent / "HEAD") and _exists(parent / "objects")
        ):
            raise ValueError("Git directory")
    # Also reject an exported source tree with no .git marker.
    root = Path(__file__).resolve().parents[3]
    if path.parent.resolve(strict=True).is_relative_to(root):
        raise ValueError("source directory")


def _create(path):
    _check_path(path)
    # On Windows Python 3.13+ restricts 0700 to the current user and admins.
    # Never accept an existing directory or repair permissions after creation.
    path.mkdir(mode=0o700)
    info = path.lstat()
    if not stat.S_ISDIR(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise ValueError("unsafe destination")
    if os.name != "nt" and (info.st_mode & 0o077 or info.st_uid != os.geteuid()):
        raise ValueError("private directory required")
    data, card = _render()
    for name, text in (("m1_access.csv", data), ("owner-card.txt", card)):
        with (path / name).open("xb") as stream:
            stream.write(text.encode("ascii"))
            stream.flush()
            os.fsync(stream.fileno())


def main():
    args = sys.argv[1:]
    if len(args) != 3 or args[0] != "--output-dir" or args[2] != "--confirm-fresh-nvs":
        print("Usage: access_seed.py --output-dir NEW_ABSOLUTE_DIRECTORY --confirm-fresh-nvs",
              file=sys.stderr)
        return 2
    try:
        _create(Path(args[1]))
    except (Exception, KeyboardInterrupt):
        # Never echo paths, OS diagnostics, file data or a partial credential.
        print("Creation failed. Do not use partial files.", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
