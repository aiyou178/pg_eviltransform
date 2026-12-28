from array import array

from eviltransform_fast import in_china, transform, transform_in_place, wgs2bd
from jenksbins import jenks_bins

point: tuple[float, float] = wgs2bd(39.915, 116.404)
inside: bool = in_china(*point)
converted: list[tuple[float, float]] = transform([point], "bd2wgs")
buffer = array("d", point)
transform_in_place(buffer, "bd2gcj")
upper: list[float] = jenks_bins([1, 2, 10, 11], 2)
lower: list[float] = jenks_bins(buffer, 2, invert=True)
