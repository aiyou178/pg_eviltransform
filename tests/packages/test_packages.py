import ctypes
import json
import math
import sys
import unittest
from array import array
from importlib.resources import files
from pathlib import Path

import eviltransform_fast as geo
from jenksbins import jenks_bins

FIXTURES = json.loads(Path(__file__).with_name("fixtures.json").read_text())


class DistributionTests(unittest.TestCase):
    def test_installed_typing_files(self):
        for package in ("eviltransform_fast", "jenksbins"):
            with self.subTest(package=package):
                root = files(package)
                self.assertTrue((root / "py.typed").is_file())
                self.assertTrue((root / "__init__.pyi").read_bytes())


class CoordinateTests(unittest.TestCase):
    def test_scalar_bulk_and_buffer(self):
        points = FIXTURES["points"]
        for kind, expected in FIXTURES["expected"].items():
            with self.subTest(kind=kind):
                scalar = getattr(geo, kind)
                converted = geo.transform(points, kind)
                flat = array("d", (value for pair in points for value in pair))
                matrix = memoryview(flat).cast("B").cast("d", (len(points), 2))
                geo.transform_in_place(matrix, kind)
                self.assertEqual(len(converted), len(points))
                for index, (point, pair) in enumerate(zip(points, expected)):
                    for actual in [scalar(*point), converted[index], flat[2 * index:2 * index + 2]]:
                        self.assertAlmostEqual(actual[0], pair[0], delta=1e-12)
                        self.assertAlmostEqual(actual[1], pair[1], delta=1e-12)
                self.assertEqual(geo.transform([], kind), [])
                geo.transform_in_place(array("d"), kind)

    def test_mask_and_nonfinite(self):
        for point in FIXTURES["points"][:4]:
            self.assertTrue(geo.in_china(*point))
        self.assertFalse(geo.in_china(37.5665, 126.978))
        for kind in FIXTURES["expected"]:
            data = array("d", [math.nan, 115, 25, math.inf, 35, 105])
            geo.transform_in_place(data, kind)
            self.assertTrue(math.isnan(data[0]))
            self.assertEqual(data[1:4].tolist(), [115, 25, math.inf])
            self.assertNotEqual(data[4:].tolist(), [35, 105])

    def test_invalid_inputs_are_not_modified(self):
        data = array("d", [20, 110, 40])
        with self.assertRaises(ValueError):
            geo.transform_in_place(data, "wgs2gcj")
        with self.assertRaises(ValueError):
            geo.transform([], "bad")
        with self.assertRaises((TypeError, ValueError)):
            geo.transform([(10,)], "wgs2gcj")
        with self.assertRaises(BufferError):
            geo.transform_in_place(memoryview(data)[:2].toreadonly(), "wgs2gcj")
        with self.assertRaises(BufferError):
            geo.transform_in_place(memoryview(data)[::2], "wgs2gcj")
        with self.assertRaises(BufferError):
            geo.transform_in_place(array("f", [35, 105]), "wgs2gcj")
        self.assertEqual(data.tolist(), [20, 110, 40])

    def test_explicit_native_and_foreign_byte_orders(self):
        pair = (35.0, 105.0)
        native = (ctypes.c_double * 2)(*pair)
        geo.transform_in_place(native, "wgs2gcj")
        self.assertEqual(tuple(native), geo.wgs2gcj(*pair))
        opposite = ctypes.c_double.__ctype_be__ if sys.byteorder == "little" else ctypes.c_double.__ctype_le__
        foreign = (opposite * 2)(*pair)
        with self.assertRaises(BufferError):
            geo.transform_in_place(foreign, "wgs2gcj")
        self.assertEqual(tuple(foreign), pair)


class JenksTests(unittest.TestCase):
    def test_edges(self):
        for case in FIXTURES["bins"]:
            for values in [case["values"], array("d", case["values"])]:
                self.assertEqual(jenks_bins(values, case["classes"]), case["upper"])
                self.assertEqual(jenks_bins(values, case["classes"], invert=True), case["lower"])
                self.assertEqual(list(values), case["values"])

    def test_noncontiguous_and_large_buffers(self):
        values = array("d", [1, 0, 2, 0, 10, 0, 11, 0] * 20000)
        self.assertEqual(jenks_bins(memoryview(values)[::2], 2), [2.0, 11.0])

    def test_explicit_float64_byte_order_and_negative_stride(self):
        for double in (ctypes.c_double.__ctype_be__, ctypes.c_double.__ctype_le__):
            values = (double * 4)(1.0, 2.0, 10.0, 11.0)
            self.assertEqual(jenks_bins(values, 2), [2.0, 11.0])
            self.assertEqual(jenks_bins(memoryview(values)[::-1], 2, invert=True), [1.0, 10.0])

    def test_invalid_inputs(self):
        for value in [math.nan, math.inf, -math.inf]:
            with self.assertRaises(ValueError):
                jenks_bins([0, value], 2)
        with self.assertRaises(ValueError):
            jenks_bins([], 0)
        with self.assertRaises(TypeError):
            jenks_bins([1, 2], 1.5)
        with self.assertRaises(ValueError):
            jenks_bins(memoryview(array("d", [1, 2])).cast("B").cast("d", (1, 2)), 1)


if __name__ == "__main__":
    unittest.main()
