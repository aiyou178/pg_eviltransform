from statistics import median
from time import perf_counter_ns

import ckmeans
import eviltransform
import eviltransform_fast as geo
import jenkspy
import kmeans1d
import numpy as np
import xyconvert
from jenksbins import jenks_bins
from pybind11_coordtransform import wgs84_to_gcj02_Nx2, wgs84togcj02


def numbers(count):
    state = 42
    for _ in range(count):
        state = (1664525 * state + 1013904223) & 0xFFFFFFFF
        yield state / 4294967296


def measure(case, name, run):
    for _ in range(3):
        run()
    times = []
    for _ in range(11):
        start = perf_counter_ns()
        result = run()
        times.append((perf_counter_ns() - start) / 1e6)
        del result
    print(f"{case}\t{name}\t{median(times):.6f}", flush=True)


def coordinates():
    data = np.fromiter(numbers(100_000), dtype=np.float64).reshape(-1, 2)
    data = data * [13, 14] + [26, 102]
    xy = data[:, ::-1].copy()
    points = data.tolist()

    def batch():
        result = data.copy()
        geo.transform_in_place(result, "wgs2gcj")
        return result

    def native():
        return wgs84_to_gcj02_Nx2(xy)

    def scalar():
        return [geo.wgs2gcj(lat, lng) for lat, lng in points]

    def original():
        return [eviltransform.wgs2gcj(lat, lng) for lat, lng in points]

    def native_scalar():
        return [wgs84togcj02(lng, lat) for lat, lng in points]

    np.testing.assert_allclose(batch(), native()[:, ::-1], atol=2e-7, rtol=0)
    np.testing.assert_allclose(batch(), xyconvert.wgs2gcj(xy)[:, ::-1], atol=2e-7, rtol=0)
    np.testing.assert_allclose(scalar(), original(), atol=1e-12, rtol=0)
    np.testing.assert_allclose(scalar(), np.asarray(native_scalar())[:, ::-1], atol=2e-7, rtol=0)
    measure("batch", "ours", batch)
    measure("batch", "pybind11-coordtransform", native)
    measure("batch", "xyconvert", lambda: xyconvert.wgs2gcj(xy))
    measure("scalar", "ours", scalar)
    measure("scalar", "pybind11-coordtransform", native_scalar)
    measure("scalar", "eviltransform", original)


def classification():
    data = np.fromiter(numbers(10_000), dtype=np.float64)
    levels = np.floor(data * 128)
    for case, values in [
        ("unique", data * 1000),
        ("repeated", levels),
        ("fractional", levels * levels / 13.0),
    ]:
        sequence = values.tolist()
        edges = jenks_bins(values, 7)
        assert edges == list(jenkspy.jenks_breaks(values, 7)[1:])
        assert edges == [group[-1] for group in ckmeans.ckmeans(values, 7)]
        rounded = ckmeans.breaks(values, 7)
        assert edges[:-1] == [max(values[values < cut]) for cut in rounded]
        labels, _ = kmeans1d.cluster(sequence, 7)
        assert edges == [max(values[np.asarray(labels) == group]) for group in range(7)]
        measure(case, "ours", lambda: jenks_bins(values, 7))
        measure(case, "ckmeans", lambda: ckmeans.ckmeans(values, 7))
        measure(case, "ckmeans.breaks", lambda: ckmeans.breaks(values, 7))
        measure(case, "kmeans1d", lambda: kmeans1d.cluster(sequence, 7))
        measure(case, "jenkspy", lambda: jenkspy.jenks_breaks(values, 7))


if __name__ == "__main__":
    coordinates()
    classification()
