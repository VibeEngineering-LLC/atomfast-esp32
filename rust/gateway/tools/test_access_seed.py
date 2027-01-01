"""In-memory tests only. No command-line invocation or real output files."""
import base64
import csv
import io
from pathlib import Path
import stat
from types import SimpleNamespace
import unittest
from unittest.mock import call, patch

import access_seed as seed


class SeedTests(unittest.TestCase):
    def test_nvs_rows_and_matching_private_card(self):
        ap = "aB_-" * 6
        password = "5Y-_" * 6
        with patch.object(seed.secrets, "token_hex", return_value="0123abcd") as suffix, \
             patch.object(seed.secrets, "token_urlsafe", side_effect=[ap, password]) as tokens:
            data, card = seed._render()
        suffix.assert_called_once_with(4)
        self.assertEqual(tokens.call_args_list, [call(18), call(18)])
        rows = list(csv.reader(io.StringIO(data)))
        self.assertEqual(rows[:2], [
            ["key", "type", "encoding", "value"],
            ["m1_access", "namespace", "", ""],
        ])
        self.assertEqual([r[:3] for r in rows[2:]], [
            [name, "data", "string"] for name in ("ap_name", "ap_pass", "basic", "install")
        ])
        values = {r[0]: r[3] for r in rows[2:]}
        self.assertEqual(values["install"], "fresh-v1")
        self.assertRegex(values["ap_name"], r"^AtomFast-[0-9a-f]{8}$")
        fields = dict(line.split(": ", 1) for line in card.splitlines()[1:])
        self.assertEqual(fields["Access point"], values["ap_name"])
        self.assertEqual(fields["Wi-Fi password"], values["ap_pass"])
        self.assertEqual(fields["Web login"], "admin")
        self.assertNotEqual(fields["Web password"], fields["Wi-Fi password"])
        for key in ("Web password", "Wi-Fi password"):
            self.assertRegex(fields[key], r"^[a-zA-Z0-9_-]{20,}$")
        basic = base64.b64decode(values["basic"], validate=True).decode("ascii")
        self.assertEqual(basic, fields["Web login"] + ":" + fields["Web password"])
        self.assertNotIn(password, data)

    def test_collision_is_rejected_without_echo(self):
        synthetic = "z" * 24
        with patch.object(seed.secrets, "token_hex", return_value="00112233"), \
             patch.object(seed.secrets, "token_urlsafe", return_value=synthetic), \
             self.assertRaises(ValueError) as failure:
            seed._render()
        self.assertNotIn(synthetic, str(failure.exception))

    def test_exclusive_output_and_private_mode_in_memory(self):
        buffers = {}
        class Sink(io.BytesIO):
            def fileno(self):
                return 42

            def __exit__(self, *args):
                return False

        def capture(path, mode):
            self.assertEqual(mode, "xb")
            self.assertNotIn(path.name, buffers)
            buffers[path.name] = Sink()
            return buffers[path.name]

        info = SimpleNamespace(st_mode=stat.S_IFDIR | 0o700, st_uid=12)
        with patch.object(seed, "_check_path"), \
             patch.object(seed, "_render", return_value=("csv", "card")), \
             patch.object(Path, "mkdir", autospec=True) as mkdir, \
             patch.object(Path, "lstat", return_value=info), \
             patch.object(Path, "open", capture), \
             patch.object(seed.os, "geteuid", return_value=12, create=True), \
             patch.object(seed.os, "fsync"):
            target = Path("synthetic")
            seed._create(target)
        mkdir.assert_called_once_with(target, mode=0o700)
        self.assertEqual({n: f.getvalue() for n, f in buffers.items()},
                         {"m1_access.csv": b"csv", "owner-card.txt": b"card"})

    def test_reject_existing_git_and_linked_paths_before_generation(self):
        dest = Path(seed.__file__).anchor
        target = Path(dest) / "synthetic" / "new"
        for obstacle in ("existing", "worktree", "bare", "link", "junction"):
            def inspect(path):
                if path == target and obstacle == "existing":
                    return SimpleNamespace(st_mode=stat.S_IFDIR)
                if path in target.parents:
                    special = path == target.parent
                    return SimpleNamespace(
                        st_mode=stat.S_IFLNK if special and obstacle == "link" else stat.S_IFDIR,
                        st_file_attributes=1024 if special and obstacle == "junction" else 0,
                    )
                if (path.name == ".git" and obstacle == "worktree") or (
                    path.name in ("HEAD", "objects") and obstacle == "bare"
                ):
                    return SimpleNamespace(st_mode=stat.S_IFREG)
                raise FileNotFoundError

            with self.subTest(obstacle=obstacle), patch.object(seed, "_windows_volume", return_value=True), \
                 patch.object(Path, "lstat", inspect), patch.object(Path, "mkdir") as mkdir, \
                 patch.object(seed, "_render") as render:
                with self.assertRaises((ValueError, FileExistsError)):
                    seed._create(target)
                mkdir.assert_not_called()
                render.assert_not_called()


if __name__ == "__main__":
    unittest.main()
