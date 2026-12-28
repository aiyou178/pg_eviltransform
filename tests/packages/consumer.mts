import { wgs2gcj, transformInPlace, type TransformKind, type Point } from "eviltransform-fast";
import { jenksBins } from "jenksbins";

const point: Point = wgs2gcj(39.915, 116.404);
const kind: TransformKind = "gcj2bd";
transformInPlace(new Float64Array(point), kind);
const edges: number[] = jenksBins([1, 2, 10, 11], 2);
