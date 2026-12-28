import geo = require("eviltransform-fast");
import bins = require("jenksbins");

const points: Float64Array = geo.transform([39.915, 116.404], "wgs2gcj");
const edges: number[] = bins.jenksBins(points, 2, true);
