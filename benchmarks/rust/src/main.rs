use std::hint::black_box;
use std::time::Instant;

fn numbers() -> impl Iterator<Item = f64> {
    let mut state = 42u32;
    std::iter::from_fn(move || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        Some(f64::from(state) / 4294967296.0)
    })
}

fn measure<Result>(case: &str, name: &str, mut run: impl FnMut() -> Result) {
    for _ in 0..3 {
        black_box(run());
    }
    let mut times = [0.0; 11];
    for time in &mut times {
        let start = Instant::now();
        let result = black_box(run());
        *time = start.elapsed().as_secs_f64() * 1000.0;
        drop(result);
    }
    times.sort_unstable_by(f64::total_cmp);
    println!("{case}\t{name}\t{:.6}", times[times.len() / 2]);
}

fn coordinates() {
    let mut rng = numbers();
    let input: Vec<_> = (0..50_000)
        .map(|_| {
            [
                26.0 + rng.next().unwrap() * 13.0,
                102.0 + rng.next().unwrap() * 14.0,
            ]
        })
        .collect();
    let xy: Vec<_> = input.iter().map(|&[lat, lng]| (lng, lat)).collect();
    let batch = || {
        let mut output = input.clone();
        eviltransform::transform_in_place(&mut output, eviltransform::TransformKind::Wgs2Gcj);
        output
    };
    let other = || {
        let mut output = xy.clone();
        coordtransform::wgs84_to_gcj02_in_place(&mut output);
        output
    };
    let gcj = |[lat, lng]: [f64; 2]| {
        let point = gcj02::gcj02::wgs84_to_gcj02((lng, lat).into());
        (point.y, point.x)
    };
    for (([lat, lng], point), (other_lng, other_lat)) in
        batch().into_iter().zip(&input).zip(other())
    {
        let (ref_longitude, ref_latitude) = coordtransform::wgs84_to_gcj02(point[1], point[0]);
        let scalar = eviltransform::wgs2gcj(point[0], point[1]);
        assert!((lat - scalar.0).abs() < 1e-12 && (lng - scalar.1).abs() < 1e-12);
        for (ref_lat, ref_lng) in [
            (other_lat, other_lng),
            gcj(*point),
            (ref_latitude, ref_longitude),
        ] {
            assert!((lat - ref_lat).abs() < 2e-7 && (lng - ref_lng).abs() < 2e-7);
        }
    }
    measure("batch", "ours", batch);
    measure("batch", "coordtransform", other);
    measure("batch", "gcj02", || {
        input.iter().copied().map(gcj).collect::<Vec<_>>()
    });
    measure("scalar", "ours", || {
        input
            .iter()
            .map(|&[lat, lng]| eviltransform::wgs2gcj(lat, lng))
            .collect::<Vec<_>>()
    });
    measure("scalar", "coordtransform", || {
        xy.iter()
            .map(|&(lng, lat)| coordtransform::wgs84_to_gcj02(lng, lat))
            .collect::<Vec<_>>()
    });
    measure("scalar", "gcj02", || {
        input.iter().copied().map(gcj).collect::<Vec<_>>()
    });
}

fn classification() {
    for case in ["unique", "repeated", "fractional"] {
        let values: Vec<_> = numbers()
            .take(10_000)
            .map(|value| {
                let level = (value * 128.0).floor();
                match case {
                    "unique" => value * 1000.0,
                    "repeated" => level,
                    _ => level * level / 13.0,
                }
            })
            .collect();
        let ours = || jenksbins::jenks_bins(&values, 7, false).unwrap();
        let ckmeans = || ckmeans::ckmeans_indices(&values, 7).unwrap();
        let natural = || natural_breaks::classify_with_sort(values.clone(), 7).unwrap();
        let (sorted, ranges) = ckmeans();
        let maxima: Vec<_> = ranges.iter().map(|&(_, last)| sorted[last]).collect();
        assert_eq!(ours(), maxima);
        assert_eq!(
            ours(),
            natural()
                .iter()
                .map(|group| *group.last().unwrap())
                .collect::<Vec<_>>()
        );
        measure(case, "ours", ours);
        measure(case, "ckmeans", ckmeans);
        measure(case, "natural-breaks", natural);
    }
}

fn main() {
    coordinates();
    classification();
}
