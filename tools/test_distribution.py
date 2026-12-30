"""Run with python -B -m unittest discover -s tools -p test_distribution.py."""

from io import BytesIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from fontTools.pens.pointInsidePen import PointInsidePen
from fontTools.ttLib import TTFont

import distribution


class MarkerFontTest(unittest.TestCase):
    def test_deterministic_font_has_visible_oriented_markers(self):
        data = distribution.marker_font()
        self.assertEqual(data, distribution.marker_font())
        font = TTFont(BytesIO(data), checkChecksums=2)
        self.assertEqual(font["name"].getDebugName(1), "Bullet")
        cmap = font.getBestCmap()
        self.assertEqual(set(cmap), set(map(ord, " •▪▸▾◂◦")))
        glyphs = font.getGlyphSet()

        def inside(char, x, y):
            pen = PointInsidePen(glyphs, (x, y))
            glyphs[cmap[ord(char)]].draw(pen)
            return pen.getResult()

        self.assertGreater(font["hmtx"][cmap[32]][0], 0)
        self.assertFalse(inside(" ", 150, 280))
        self.assertTrue(inside("•", 320, 280))
        self.assertTrue(inside("▪", 450, 410))
        self.assertFalse(inside("◦", 320, 280))
        self.assertTrue(inside("◦", 450, 280))
        for char, base, tip in (
            ("▸", (190, 400), (450, 400)),
            ("◂", (450, 400), (190, 400)),
            ("▾", (450, 400), (450, 160)),
        ):
            self.assertTrue(inside(char, *base))
            self.assertFalse(inside(char, *tip))

    def test_override_reuses_only_verified_files(self):
        with TemporaryDirectory() as directory:
            target = Path(directory)
            data = distribution.marker_font()
            archive = distribution.locked_archive()
            folder, upstream = distribution.prepare(target, archive, data)
            font = folder / distribution.FONT
            self.assertEqual(font.read_bytes(), data)
            self.assertNotEqual(data, upstream)
            self.assertTrue((folder / "src/lib.rs").is_file())
            font.write_bytes(b"unexpected bytes")
            with self.assertRaisesRegex(ValueError, "Modified override"):
                distribution.prepare(target, archive, data)

    def test_engine_binary_must_contain_only_replacement(self):
        with TemporaryDirectory() as directory:
            binary = Path(directory) / "app.exe"
            binary.write_bytes(b"prefix.new.suffix")
            distribution.check_binary(binary, b"old", b"new", True)
            binary.write_bytes(b"new.old")
            with self.assertRaisesRegex(ValueError, "upstream"):
                distribution.check_binary(binary, b"old", b"new", True)
            binary.write_bytes(b"neither")
            with self.assertRaisesRegex(ValueError, "replacement"):
                distribution.check_binary(binary, b"old", b"new", True)
            distribution.check_binary(binary, b"old", b"new", False)
