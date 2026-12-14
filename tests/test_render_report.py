"""Regression tests for render_report.py's output-format selection.

Run from the repository root:  python -m unittest discover -s tests -p "test_render_report.py"
"""

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
_spec = importlib.util.spec_from_file_location("render_report", ROOT / "render_report.py")
rr = importlib.util.module_from_spec(_spec)
sys.modules["render_report"] = rr
_spec.loader.exec_module(rr)

RENDERER = Path("rpt-render")
REPORT = Path("r.rpt")


def flag_for(output: str) -> list:
    cmd = rr.build_command(RENDERER, REPORT, Path(output), ["pCoID=1"], False)
    i = cmd.index(output)
    return cmd[i - 1 : i + 1]


class FormatSelection(unittest.TestCase):
    def test_pdf_uses_output_flag(self):
        self.assertEqual(flag_for("out.pdf"), ["-o", "out.pdf"])

    def test_xlsx_uses_xlsx_flag(self):
        self.assertEqual(flag_for("out.xlsx"), ["--xlsx", "out.xlsx"])

    def test_xlsx_extension_is_case_insensitive(self):
        self.assertEqual(flag_for("OUT.XLSX"), ["--xlsx", "OUT.XLSX"])

    def test_xlsx_never_passed_to_o(self):
        cmd = rr.build_command(RENDERER, REPORT, Path("out.xlsx"), [], False)
        self.assertNotIn("-o", cmd)

    def test_db_and_params_preserved(self):
        cmd = rr.build_command(RENDERER, REPORT, Path("out.xlsx"), ["A=1", "B=2"], True)
        self.assertEqual(cmd[:3], [str(RENDERER), str(REPORT), "--db"])
        self.assertEqual(cmd[5:], ["-p", "A=1", "-p", "B=2", "-v"])


class OutputValidation(unittest.TestCase):
    def write(self, name: str, data: bytes) -> Path:
        d = Path(tempfile.mkdtemp())
        p = d / name
        p.write_bytes(data)
        return p

    def test_pdf_bytes_in_xlsx_are_rejected(self):
        # The original bug: a %PDF-1.7 file written to sir_demo.xlsx.
        p = self.write("sir_demo.xlsx", b"%PDF-1.7\n...")
        self.assertIsNotNone(rr.output_problem(p))

    def test_zip_package_xlsx_is_accepted(self):
        self.assertIsNone(rr.output_problem(self.write("ok.xlsx", b"PK\x03\x04rest")))

    def test_pdf_is_accepted(self):
        self.assertIsNone(rr.output_problem(self.write("ok.pdf", b"%PDF-1.7\n")))

    def test_zip_bytes_in_pdf_are_rejected(self):
        self.assertIsNotNone(rr.output_problem(self.write("bad.pdf", b"PK\x03\x04")))


if __name__ == "__main__":
    unittest.main()
