#![doc = include_str!("../README.md")]

use std::cell::OnceCell;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hasher};

const MAX_SPLIT_ENTRIES: usize = 64 * 1024 * 1024;
const DIRECT_SORT_THRESHOLD: usize = 65_536;

/// `-0.0_f64` bit pattern; never occurs as a key because `finite_f64_key`
/// normalizes `-0.0` to `+0.0`.
const EMPTY_KEY: u64 = 0x8000_0000_0000_0000;

#[derive(Debug, Clone, PartialEq)]
pub enum JenksError {
    InvalidBreaks,
    NonFiniteValue(f64),
    CountOverflow,
    Internal(&'static str),
}

impl fmt::Display for JenksError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBreaks => write!(f, "breaks must be greater than or equal to 1"),
            Self::NonFiniteValue(value) => write!(f, "Jenks input must be finite f64, got {value}"),
            Self::CountOverflow => write!(f, "too many Jenks input values"),
            Self::Internal(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for JenksError {}

pub type JenksResult<T> = Result<T, JenksError>;

pub fn jenks_bins(values: &[f64], classes: i32, invert: bool) -> JenksResult<Vec<f64>> {
    Ok(breaks_from_f64_slice(values, classes, invert)?.unwrap_or_default())
}

#[inline(always)]
fn random_seed() -> u64 {
    let state = RandomState::new();
    let mut hasher = state.build_hasher();
    hasher.write_u64(0x9e37_79b9_7f4a_7c15);
    hasher.finish() | 1
}

#[inline(always)]
fn hash_u64(key: u64, seed: u64) -> usize {
    let mut x = key ^ seed;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (x ^ (x >> 31)) as usize
}

#[inline(always)]
fn finite_f64_key(value: f64) -> JenksResult<u64> {
    if !value.is_finite() {
        return Err(JenksError::NonFiniteValue(value));
    }
    let normalized = if value == 0.0 { 0.0 } else { value };
    Ok(normalized.to_bits())
}

#[inline(always)]
fn f64_bits_to_sortable(bits: u64) -> u64 {
    if (bits as i64) < 0 {
        !bits
    } else {
        bits ^ 0x8000_0000_0000_0000
    }
}

#[inline(always)]
fn sortable_to_f64(sortable: u64) -> f64 {
    let bits = if (sortable & 0x8000_0000_0000_0000) != 0 {
        sortable ^ 0x8000_0000_0000_0000
    } else {
        !sortable
    };
    f64::from_bits(bits)
}

/// Compact, cache-friendly open-addressing frequency table for finite `f64` values.
#[derive(Clone, Debug, Default)]
pub struct JenksCounts {
    table: Vec<(u64, u64)>,
    mask: usize,
    distinct: usize,
    grow_at: usize,
    seed: u64,
    total_count: u64,
}

impl JenksCounts {
    pub fn with_capacity(expected_distinct: usize) -> Self {
        if expected_distinct == 0 {
            return Self::default();
        }
        let cap = ((expected_distinct.saturating_mul(10)) / 6)
            .max(64)
            .next_power_of_two();
        Self {
            table: vec![(EMPTY_KEY, 0); cap],
            mask: cap - 1,
            distinct: 0,
            grow_at: (cap * 5) / 8,
            seed: random_seed(),
            total_count: 0,
        }
    }

    #[cold]
    fn grow(&mut self) {
        if self.table.is_empty() {
            let cap = 64usize;
            self.table = vec![(EMPTY_KEY, 0); cap];
            self.mask = cap - 1;
            self.grow_at = (cap * 5) / 8;
            self.seed = random_seed();
            return;
        }
        let new_cap = self.table.len() * 2;
        let new_mask = new_cap - 1;
        let seed = self.seed;
        let mut new_table = vec![(EMPTY_KEY, 0); new_cap];
        for &(key, count) in &self.table {
            if key != EMPTY_KEY {
                let mut idx = hash_u64(key, seed) & new_mask;
                while new_table[idx].0 != EMPTY_KEY {
                    idx = (idx + 1) & new_mask;
                }
                new_table[idx] = (key, count);
            }
        }
        self.table = new_table;
        self.mask = new_mask;
        self.grow_at = (new_cap * 5) / 8;
    }

    #[inline(always)]
    pub fn push(&mut self, value: f64) -> JenksResult<()> {
        let key = finite_f64_key(value)?;
        self.push_key(key)
    }

    /// Panic-free, allocation-free fast insert used on the streaming aggregate hot
    /// path. Returns `false` if the value is non-finite, the table needs to grow,
    /// or a counter would overflow (caller falls back to guarded `push`).
    #[inline(always)]
    pub fn push_no_grow(&mut self, value: f64) -> bool {
        if !value.is_finite() || self.distinct >= self.grow_at {
            return false;
        }
        let normalized = if value == 0.0 { 0.0 } else { value };
        let key = normalized.to_bits();
        let mask = self.mask;
        let mut idx = hash_u64(key, self.seed) & mask;
        loop {
            let entry = unsafe { self.table.get_unchecked_mut(idx) };
            if entry.0 == key {
                let Some(next_entry) = entry.1.checked_add(1) else {
                    return false;
                };
                let Some(next_total) = self.total_count.checked_add(1) else {
                    return false;
                };
                entry.1 = next_entry;
                self.total_count = next_total;
                return true;
            }
            if entry.0 == EMPTY_KEY {
                let Some(next_total) = self.total_count.checked_add(1) else {
                    return false;
                };
                entry.0 = key;
                entry.1 = 1;
                self.distinct += 1;
                self.total_count = next_total;
                return true;
            }
            idx = (idx + 1) & mask;
        }
    }

    #[inline(always)]
    fn push_key(&mut self, key: u64) -> JenksResult<()> {
        if self.distinct >= self.grow_at {
            self.grow();
        }
        let mask = self.mask;
        let mut idx = hash_u64(key, self.seed) & mask;
        loop {
            let entry = unsafe { self.table.get_unchecked_mut(idx) };
            if entry.0 == key {
                entry.1 = entry.1.checked_add(1).ok_or(JenksError::CountOverflow)?;
                self.total_count = self
                    .total_count
                    .checked_add(1)
                    .ok_or(JenksError::CountOverflow)?;
                return Ok(());
            }
            if entry.0 == EMPTY_KEY {
                entry.0 = key;
                entry.1 = 1;
                self.distinct += 1;
                self.total_count = self
                    .total_count
                    .checked_add(1)
                    .ok_or(JenksError::CountOverflow)?;
                return Ok(());
            }
            idx = (idx + 1) & mask;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.total_count == 0
    }

    pub fn distinct_len(&self) -> usize {
        self.distinct
    }

    fn sorted_values(&self) -> Vec<(f64, u64)> {
        let mut pairs = Vec::with_capacity(self.distinct);
        for &(key, count) in &self.table {
            if key != EMPTY_KEY {
                pairs.push((f64_bits_to_sortable(key), count));
            }
        }
        radix_sort_by_key(&mut pairs, |pair| pair.0);
        pairs
            .into_iter()
            .map(|(sortable, count)| (sortable_to_f64(sortable), count))
            .collect()
    }
}

fn radix_sort_by_key<Item: Copy + Default>(keys: &mut [Item], key: impl Fn(&Item) -> u64) {
    if keys.len() <= 256 {
        keys.sort_unstable_by_key(key);
        return;
    }
    if keys.is_sorted_by_key(&key) {
        return;
    }

    let mut offsets = [[0usize; 256]; 8];
    for item in keys.iter() {
        for (pass, byte) in offsets.iter_mut().zip(key(item).to_le_bytes()) {
            pass[byte as usize] += 1;
        }
    }
    let mut scratch = vec![Item::default(); keys.len()];
    let mut original = true;
    for (pass, buckets) in offsets.iter_mut().enumerate() {
        let shift = 8 * pass;
        if buckets[((key(&keys[0]) >> shift) & 255) as usize] == keys.len() {
            continue;
        }
        let mut next = 0;
        for bucket in buckets.iter_mut() {
            let count = *bucket;
            *bucket = next;
            next += count;
        }
        let (source, target) = if original {
            (&keys[..], &mut scratch[..])
        } else {
            (&scratch[..], &mut keys[..])
        };
        for &value in source {
            let bucket = &mut buckets[((key(&value) >> shift) & 255) as usize];
            target[*bucket] = value;
            *bucket += 1;
        }
        original = !original;
    }
    if !original {
        keys.copy_from_slice(&scratch);
    }
}

/// Non-generic collector for scalar array inputs so the Jenks algorithm is never
/// monomorphized across element types.
pub enum JenksCollector {
    Direct(Vec<u64>),
    Hashed(JenksCounts),
}

impl JenksCollector {
    pub fn with_hint(hint: usize) -> Self {
        if hint <= DIRECT_SORT_THRESHOLD {
            Self::Direct(Vec::with_capacity(hint))
        } else {
            Self::Hashed(JenksCounts::with_capacity(hint.min(4096)))
        }
    }

    #[inline(always)]
    pub fn push(&mut self, value: f64) -> JenksResult<()> {
        let key = finite_f64_key(value)?;
        match self {
            Self::Direct(vec) => {
                if vec.len() < DIRECT_SORT_THRESHOLD {
                    vec.push(f64_bits_to_sortable(key));
                    Ok(())
                } else {
                    let mut counts = JenksCounts::with_capacity(4096);
                    for &sortable in vec.iter() {
                        let bits = if (sortable & 0x8000_0000_0000_0000) != 0 {
                            sortable ^ 0x8000_0000_0000_0000
                        } else {
                            !sortable
                        };
                        counts.push_key(bits)?;
                    }
                    counts.push_key(key)?;
                    *self = Self::Hashed(counts);
                    Ok(())
                }
            }
            Self::Hashed(counts) => counts.push_key(key),
        }
    }

    pub fn into_breaks(self, breaks: i32, invert: bool) -> JenksResult<Option<Vec<f64>>> {
        if breaks < 1 {
            return Err(JenksError::InvalidBreaks);
        }
        match self {
            Self::Direct(mut keys) => {
                if keys.is_empty() {
                    return Ok(None);
                }
                radix_sort_by_key(&mut keys, |&value| value);
                let mut values = Vec::with_capacity(keys.len().min(DIRECT_SORT_THRESHOLD));
                let mut cur = keys[0];
                let mut cnt = 1u64;
                for &k in &keys[1..] {
                    if k == cur {
                        cnt += 1;
                    } else {
                        values.push((sortable_to_f64(cur), cnt));
                        cur = k;
                        cnt = 1;
                    }
                }
                values.push((sortable_to_f64(cur), cnt));
                breaks_from_sorted_values(&values, breaks, invert)
            }
            Self::Hashed(counts) => breaks_from_counts(&counts, breaks, invert),
        }
    }
}

fn small_integer_counts(values: &[f64]) -> Option<Vec<(f64, u64)>> {
    if values.len() < 1024 || f64::from(values[0] as i32) != values[0] {
        return None;
    }
    let radius = (values.len() / 8).min(2048);
    let start = i64::from(values[0] as i32) - radius as i64;
    let mut counts = vec![0u64; radius * 2 + 1];
    for &value in values {
        let integer = value as i32;
        if f64::from(integer) != value {
            return None;
        }
        let bucket = usize::try_from(i64::from(integer) - start).ok()?;
        *counts.get_mut(bucket)? += 1;
    }
    Some(
        counts
            .into_iter()
            .enumerate()
            .filter(|&(_, weight)| weight != 0)
            .map(|(index, weight)| ((start + index as i64) as f64, weight))
            .collect(),
    )
}

pub fn breaks_from_f64_slice(
    values: &[f64],
    breaks: i32,
    invert: bool,
) -> JenksResult<Option<Vec<f64>>> {
    if breaks < 1 {
        return Err(JenksError::InvalidBreaks);
    }
    if values.is_empty() {
        return Ok(None);
    }
    if breaks == 1 {
        let mut edge = values[0];
        for &value in values {
            if !value.is_finite() {
                return Err(JenksError::NonFiniteValue(value));
            }
            edge = if invert {
                edge.min(value)
            } else {
                edge.max(value)
            };
        }
        return Ok(Some(vec![if edge == 0.0 { 0.0 } else { edge }]));
    }
    if let Some(pairs) = small_integer_counts(values) {
        return breaks_from_sorted_values(&pairs, breaks, invert);
    }
    if values.len() >= 4096 {
        let sample_size = (values.len() / 16).min(4096);
        let (sample, rest) = values.split_at(sample_size);
        let mut counts = JenksCounts::with_capacity(sample.len());
        for &value in sample {
            counts.push(value)?;
        }
        if counts.distinct_len() <= sample.len() * 3 / 4 {
            for &value in rest {
                counts.push(value)?;
            }
            return breaks_from_counts(&counts, breaks, invert);
        }
    }

    let mut keys = Vec::with_capacity(values.len());
    for &value in values {
        keys.push(f64_bits_to_sortable(finite_f64_key(value)?));
    }
    JenksCollector::Direct(keys).into_breaks(breaks, invert)
}

pub fn breaks_from_values<I>(values: I, breaks: i32, invert: bool) -> JenksResult<Option<Vec<f64>>>
where
    I: IntoIterator<Item = f64>,
{
    if breaks < 1 {
        return Err(JenksError::InvalidBreaks);
    }
    let iter = values.into_iter();
    let (lower, _) = iter.size_hint();
    let mut collector = JenksCollector::with_hint(lower);
    for value in iter {
        collector.push(value)?;
    }
    collector.into_breaks(breaks, invert)
}

pub fn breaks_from_counts(
    counts: &JenksCounts,
    breaks: i32,
    invert: bool,
) -> JenksResult<Option<Vec<f64>>> {
    if breaks < 1 {
        return Err(JenksError::InvalidBreaks);
    }
    if counts.is_empty() {
        return Ok(None);
    }
    let values = counts.sorted_values();
    breaks_from_sorted_values(&values, breaks, invert)
}

fn breaks_from_sorted_values(
    values: &[(f64, u64)],
    breaks: i32,
    invert: bool,
) -> JenksResult<Option<Vec<f64>>> {
    let distinct = values.len();
    if distinct == 0 {
        return Ok(None);
    }
    let class_count = breaks as usize;
    if distinct <= class_count {
        return Ok(Some(values.iter().map(|&(value, _)| value).collect()));
    }
    let active = if class_count > 2 {
        working_range(values, class_count)
    } else {
        0..distinct
    };
    let singletons = distinct - active.len();
    let inner = weighted_jenks_edges(&values[active.clone()], class_count - singletons, invert)?;
    if singletons == 0 {
        return Ok(Some(inner));
    }
    let mut edges = Vec::with_capacity(class_count);
    edges.extend(values[..active.start].iter().map(|point| point.0));
    edges.extend(inner);
    edges.extend(values[active.end..].iter().map(|point| point.0));
    Ok(Some(edges))
}

fn working_range(values: &[(f64, u64)], classes: usize) -> std::ops::Range<usize> {
    const SINGLETON_RATIO: f64 = (1u128 << 96) as f64;
    let mut start = 0;
    let mut end = values.len();
    for _ in 1..classes {
        if values[start].0.abs() > values[end - 1].0.abs() {
            start += 1;
        } else {
            end -= 1;
        }
    }
    let radius = values[start].0.abs().max(values[end - 1].0.abs());
    let limit = radius * SINGLETON_RATIO;
    while start > 0 && values[start - 1].0.abs() <= limit {
        start -= 1;
    }
    while end < values.len() && values[end].0.abs() <= limit {
        end += 1;
    }
    start..end
}

#[derive(Clone, Copy, Default)]
struct ChanNode {
    weight: f64,
    mean: f64,
    m2: f64,
}

impl ChanNode {
    #[inline(always)]
    fn merge(a: Self, b: Self) -> Self {
        if a.weight == 0.0 {
            return b;
        }
        if b.weight == 0.0 {
            return a;
        }
        let w = a.weight + b.weight;
        let delta = b.mean - a.mean;
        let frac = b.weight / w;
        let mean = a.mean + delta * frac;
        let m2 = a.m2 + b.m2 + delta * delta * (a.weight * frac);
        Self {
            weight: w,
            mean,
            m2,
        }
    }
}

struct ChanSegTree {
    size: usize,
    nodes: Vec<ChanNode>,
}

impl ChanSegTree {
    fn build(values: &[(f64, u64)], pow2: f64) -> Self {
        let n = values.len();
        let size = n.next_power_of_two();
        let mut nodes = vec![ChanNode::default(); size * 2];
        for (i, &(val, count)) in values.iter().enumerate() {
            nodes[size + i] = ChanNode {
                weight: count as f64,
                mean: val * pow2,
                m2: 0.0,
            };
        }
        for i in (1..size).rev() {
            nodes[i] = ChanNode::merge(nodes[i * 2], nodes[i * 2 + 1]);
        }
        Self { size, nodes }
    }

    #[inline]
    fn query_m2(&self, mut l: usize, mut r: usize) -> f64 {
        l += self.size;
        r += self.size;
        let mut left_acc = ChanNode::default();
        let mut right_acc = ChanNode::default();
        while l < r {
            if (l & 1) != 0 {
                left_acc = ChanNode::merge(left_acc, self.nodes[l]);
                l += 1;
            }
            if (r & 1) != 0 {
                r -= 1;
                right_acc = ChanNode::merge(self.nodes[r], right_acc);
            }
            l >>= 1;
            r >>= 1;
        }
        ChanNode::merge(left_acc, right_acc).m2
    }
}

fn power_of_two_scale(min: f64, max: f64) -> f64 {
    let max_abs = min.abs().max(max.abs());
    if max_abs == 0.0 {
        return 1.0;
    }
    let bits = max_abs.to_bits();
    let raw_exp = ((bits >> 52) & 0x7ff) as i32;
    let shift = if raw_exp == 0 {
        1022
    } else {
        let unbiased = raw_exp - 1023;
        (-unbiased).clamp(-1022, 1022)
    };
    f64::from_bits(((1023 + shift) as u64) << 52)
}

#[derive(Clone, Copy, Default)]
struct Prefix {
    weight: f64,
    sum: f64,
    sum_sq: f64,
}

struct VarianceOracle<'a> {
    prefix: Vec<Prefix>,
    values: &'a [(f64, u64)],
    pow2: f64,
    inv_span_sq: f64,
    err_tol: f64,
    chan: OnceCell<ChanSegTree>,
}

impl<'a> VarianceOracle<'a> {
    fn new(values: &'a [(f64, u64)]) -> Self {
        let n = values.len();
        let pow2 = power_of_two_scale(values[0].0, values[n - 1].0);
        let min_p = values[0].0 * pow2;
        let max_p = values[n - 1].0 * pow2;
        let span_p = max_p - min_p;
        let inv_span = 1.0 / span_p;
        let inv_span_sq = inv_span * inv_span;

        let mut prefix = Vec::with_capacity(n + 1);
        prefix.push(Prefix::default());

        let mut acc_w = 0.0;
        let mut acc_s = 0.0;
        let mut acc_s2 = 0.0;

        for &(v, c) in values {
            let sv = v * pow2;
            let norm = (sv - min_p) * inv_span;
            let w = c as f64;
            let ws = norm * w;
            acc_w += w;
            acc_s += ws;
            acc_s2 += norm * ws;
            prefix.push(Prefix {
                weight: acc_w,
                sum: acc_s,
                sum_sq: acc_s2,
            });
        }

        let err_tol = ((n as f64) * 1e-14).clamp(1e-11, 1e-9);
        Self {
            prefix,
            values,
            pow2,
            inv_span_sq,
            err_tol,
            chan: OnceCell::new(),
        }
    }

    #[inline(always)]
    fn cost(&self, l: usize, r: usize) -> f64 {
        if r - l <= 1 {
            return 0.0;
        }
        let pl = unsafe { *self.prefix.get_unchecked(l) };
        let pr = unsafe { *self.prefix.get_unchecked(r) };
        let w = pr.weight - pl.weight;
        let s = pr.sum - pl.sum;
        let s2 = pr.sum_sq - pl.sum_sq;
        let raw = s2 - (s * s) / w;
        if raw > pr.sum_sq * self.err_tol {
            raw
        } else {
            self.cost_exact_chan(l, r)
        }
    }

    #[cold]
    fn cost_exact_chan(&self, l: usize, r: usize) -> f64 {
        let m2 = if r - l <= 8 {
            let (v0, c0) = self.values[l];
            let mut node = ChanNode {
                weight: c0 as f64,
                mean: v0 * self.pow2,
                m2: 0.0,
            };
            for &(v, c) in &self.values[(l + 1)..r] {
                let w = c as f64;
                let x = v * self.pow2;
                let new_w = node.weight + w;
                let delta = x - node.mean;
                let frac = w / new_w;
                node.mean += delta * frac;
                node.m2 += delta * delta * (node.weight * frac);
                node.weight = new_w;
            }
            node.m2
        } else {
            let tree = self
                .chan
                .get_or_init(|| ChanSegTree::build(self.values, self.pow2));
            tree.query_m2(l, r)
        };
        (m2 * self.inv_span_sq).max(0.0)
    }
}

fn weighted_jenks_edges(
    values: &[(f64, u64)],
    class_count: usize,
    invert: bool,
) -> JenksResult<Vec<f64>> {
    let n = values.len();
    if class_count == 0 || class_count > n {
        return Err(JenksError::Internal("invalid Jenks class count"));
    }
    if class_count == 1 {
        return Ok(edges_from_splits(values, &[], invert));
    }

    let oracle = VarianceOracle::new(values);

    // Fast O(n) path for k == 2 (no DP table needed).
    if class_count == 2 {
        let mut best_cost = f64::INFINITY;
        let mut best_split = 1usize;
        for split in 1..n {
            let left_cost = oracle.cost(0, split);
            if left_cost >= best_cost {
                break;
            }
            let cost = left_cost + oracle.cost(split, n);
            if cost < best_cost {
                best_cost = cost;
                best_split = split;
            }
        }
        return Ok(edges_from_splits(values, &[best_split], invert));
    }

    let split_entries = (class_count - 2).checked_mul(n - class_count + 1);
    let internal_splits = if n > u32::MAX as usize
        || split_entries.is_none_or(|entries| entries > MAX_SPLIT_ENTRIES)
    {
        let mut out = Vec::with_capacity(class_count - 1);
        hirschberg_splits(&oracle, 0, n, class_count, &mut out);
        out
    } else {
        matrix_dp_splits(&oracle, n, class_count)?
    };

    Ok(edges_from_splits(values, &internal_splits, invert))
}

fn edges_from_splits(values: &[(f64, u64)], internal_splits: &[usize], invert: bool) -> Vec<f64> {
    let mut edges = Vec::with_capacity(internal_splits.len() + 1);
    let mut start = 0usize;
    for &split in internal_splits {
        edges.push(values[if invert { start } else { split - 1 }].0);
        start = split;
    }
    edges.push(values[if invert { start } else { values.len() - 1 }].0);
    edges
}

fn matrix_dp_splits(
    oracle: &VarianceOracle<'_>,
    n: usize,
    class_count: usize,
) -> JenksResult<Vec<usize>> {
    let mut dp_prev = vec![f64::INFINITY; n + 1];
    let mut dp_cur = vec![f64::INFINITY; n + 1];

    let width = n - class_count + 1;
    for (end, cell) in dp_prev.iter_mut().enumerate().take(width + 1).skip(1) {
        *cell = oracle.cost(0, end);
    }

    // Rows 2..class_count store splits; the final row (class_count) only needs mid = n.
    let stored_rows = class_count - 2;
    let mut splits = vec![0u32; stored_rows * width];
    let mut columns = vec![0usize; 2 * (width / ANCHOR_STRIDE)];

    for class_idx in 2..class_count {
        let row_offset = (class_idx - 2) * width;
        DpRow {
            first: class_idx,
            previous: &dp_prev,
            costs: &mut dp_cur,
            splits: &mut splits[row_offset..row_offset + width],
            oracle,
        }
        .solve(&mut columns);
        std::mem::swap(&mut dp_prev, &mut dp_cur);
    }

    // Final row (class_idx == class_count): only evaluate mid == n in O(n).
    let mut best_cost = f64::INFINITY;
    let mut last_split = class_count - 1;
    for (split, &prev) in dp_prev.iter().enumerate().take(n).skip(class_count - 1) {
        if prev >= best_cost {
            break;
        }
        let cost = prev + oracle.cost(split, n);
        if cost < best_cost {
            best_cost = cost;
            last_split = split;
        }
    }

    let mut internal_splits = vec![0usize; class_count - 1];
    internal_splits[class_count - 2] = last_split;
    let mut end = last_split;
    for class_idx in (2..class_count).rev() {
        let split = splits[(class_idx - 2) * width + (end - class_idx)] as usize;
        if split < class_idx - 1 || split >= end {
            return Err(JenksError::Internal("failed to reconstruct Jenks classes"));
        }
        internal_splits[class_idx - 2] = split;
        end = split;
    }
    Ok(internal_splits)
}

const ANCHOR_STRIDE: usize = 8;

struct DpRow<'row, 'values> {
    first: usize,
    previous: &'row [f64],
    costs: &'row mut [f64],
    splits: &'row mut [u32],
    oracle: &'row VarianceOracle<'values>,
}

impl DpRow<'_, '_> {
    fn solve(&mut self, columns: &mut [usize]) {
        let last = self.first + self.splits.len() - 1;
        let anchors = self.splits.len() / ANCHOR_STRIDE;
        if anchors > 0 {
            self.smawk(
                self.first + ANCHOR_STRIDE - 1,
                ANCHOR_STRIDE,
                anchors,
                self.first - 1..last,
                columns,
            );
        }

        let mut stride = ANCHOR_STRIDE;
        while stride > 1 {
            let half = stride / 2;
            let mut lower = self.first - 1;
            let mut row = self.first + half - 1;
            while row <= last {
                let next = if row + half <= last {
                    self.splits[row + half - self.first] as usize
                } else {
                    last - 1
                };
                let upper = next.min(row - 1);
                let mut best = lower;
                let mut minimum = self.previous[lower] + self.oracle.cost(lower, row);
                for (split, &previous) in self
                    .previous
                    .iter()
                    .enumerate()
                    .take(upper + 1)
                    .skip(lower + 1)
                {
                    let cost = previous + self.oracle.cost(split, row);
                    if cost < minimum {
                        minimum = cost;
                        best = split;
                    }
                }
                self.costs[row] = minimum;
                self.splits[row - self.first] = best as u32;
                lower = next;
                row += stride;
            }
            stride = half;
        }
    }

    fn smawk(
        &mut self,
        row_start: usize,
        row_stride: usize,
        row_count: usize,
        candidates: impl Iterator<Item = usize>,
        scratch: &mut [usize],
    ) {
        let (columns, rest) = scratch.split_at_mut(row_count);
        let scores = &mut self.costs[..row_count];
        let last_row = row_start + (row_count - 1) * row_stride;
        let mut count = 0;
        for column in candidates {
            if column >= last_row {
                break;
            }
            let mut pending = None;
            while count > 0 {
                let row = row_start + (count - 1) * row_stride;
                if column >= row {
                    break;
                }
                let candidate = self.previous[column] + self.oracle.cost(column, row);
                if candidate >= scores[count - 1] {
                    break;
                }
                pending = Some(candidate);
                count -= 1;
            }
            if count < row_count {
                let row = row_start + count * row_stride;
                scores[count] = pending.unwrap_or_else(|| {
                    if column < row {
                        self.previous[column] + self.oracle.cost(column, row)
                    } else {
                        f64::INFINITY
                    }
                });
                columns[count] = column;
                count += 1;
            }
        }

        let columns = &columns[..count];
        if row_count > 1 {
            self.smawk(
                row_start + row_stride,
                row_stride * 2,
                row_count / 2,
                columns.iter().copied(),
                rest,
            );
        }

        let mut lower = 0;
        for index in (0..row_count).step_by(2) {
            let row = row_start + index * row_stride;
            let mut upper = count - 1;
            if index + 1 < row_count {
                let next = self.splits[row + row_stride - self.first] as usize;
                upper = lower;
                while columns[upper] < next {
                    upper += 1;
                }
            }
            let mut best_cost = f64::INFINITY;
            let mut best = columns[lower];
            for &column in &columns[lower..=upper] {
                if column >= row || self.previous[column] >= best_cost {
                    break;
                }
                let cost = self.previous[column] + self.oracle.cost(column, row);
                if cost < best_cost {
                    best_cost = cost;
                    best = column;
                }
            }
            self.costs[row] = best_cost;
            self.splits[row - self.first] = best as u32;
            lower = upper;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_dp_row_cost_only(
    base: usize,
    class_idx: usize,
    left: usize,
    right: usize,
    opt_left: usize,
    opt_right: usize,
    dp_prev: &[f64],
    dp_cur: &mut [f64],
    oracle: &VarianceOracle<'_>,
) {
    if left > right {
        return;
    }

    let mid = left + (right - left) / 2;
    let min_split = opt_left.max(class_idx - 1);
    let max_split = opt_right.min(mid - 1);
    let mut best_cost = f64::INFINITY;
    let mut best_split = min_split;

    let abs_mid = base + mid;
    for split in min_split..=max_split {
        let prev = unsafe { *dp_prev.get_unchecked(split) };
        if prev >= best_cost {
            break;
        }
        let cost = prev + oracle.cost(base + split, abs_mid);
        if cost < best_cost {
            best_cost = cost;
            best_split = split;
        }
    }

    dp_cur[mid] = best_cost;

    if left < mid {
        compute_dp_row_cost_only(
            base,
            class_idx,
            left,
            mid - 1,
            opt_left,
            best_split,
            dp_prev,
            dp_cur,
            oracle,
        );
    }
    if mid < right {
        compute_dp_row_cost_only(
            base,
            class_idx,
            mid + 1,
            right,
            best_split,
            opt_right,
            dp_prev,
            dp_cur,
            oracle,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_dp_row_bwd_cost_only(
    base: usize,
    m: usize,
    class_idx: usize,
    left: usize,
    right: usize,
    opt_left: usize,
    opt_right: usize,
    dp_prev: &[f64],
    dp_cur: &mut [f64],
    oracle: &VarianceOracle<'_>,
) {
    if left > right {
        return;
    }

    let mid = left + (right - left) / 2;
    let min_split = opt_left.max(mid + 1);
    let max_split = opt_right.min(m - (class_idx - 1));
    let mut best_cost = f64::INFINITY;
    let mut best_split = min_split;

    let abs_mid = base + mid;
    // Scan descending: suffix cost dp_prev[split] increases as split decreases,
    // so once dp_prev[split] > best_cost no smaller split can improve best_cost.
    let mut split = max_split;
    loop {
        let prev = unsafe { *dp_prev.get_unchecked(split) };
        if prev > best_cost {
            break;
        }
        let cost = oracle.cost(abs_mid, base + split) + prev;
        if cost <= best_cost {
            best_cost = cost;
            best_split = split;
        }
        if split == min_split {
            break;
        }
        split -= 1;
    }

    dp_cur[mid] = best_cost;

    if left < mid {
        compute_dp_row_bwd_cost_only(
            base,
            m,
            class_idx,
            left,
            mid - 1,
            opt_left,
            best_split,
            dp_prev,
            dp_cur,
            oracle,
        );
    }
    if mid < right {
        compute_dp_row_bwd_cost_only(
            base,
            m,
            class_idx,
            mid + 1,
            right,
            best_split,
            opt_right,
            dp_prev,
            dp_cur,
            oracle,
        );
    }
}

fn hirschberg_splits(
    oracle: &VarianceOracle<'_>,
    l: usize,
    r: usize,
    k: usize,
    out: &mut Vec<usize>,
) {
    if k <= 1 {
        return;
    }
    let m = r - l;
    if k == 2 {
        let mut best_cost = f64::INFINITY;
        let mut best_split = l + 1;
        for s in (l + 1)..r {
            let lc = oracle.cost(l, s);
            if lc >= best_cost {
                break;
            }
            let c = lc + oracle.cost(s, r);
            if c < best_cost {
                best_cost = c;
                best_split = s;
            }
        }
        out.push(best_split);
        return;
    }

    let k_left = k / 2;
    let k_right = k - k_left;

    // Forward DP on [l, r) for k_left classes.
    let mut fwd_prev = vec![f64::INFINITY; m + 1];
    let mut fwd_cur = vec![f64::INFINITY; m + 1];
    for (end, cell) in fwd_prev.iter_mut().enumerate().take(m - k + 2).skip(1) {
        *cell = oracle.cost(l, l + end);
    }
    for ci in 2..=k_left {
        let row_right = m - (k - ci);
        compute_dp_row_cost_only(
            l,
            ci,
            ci,
            row_right,
            ci - 1,
            row_right - 1,
            &fwd_prev,
            &mut fwd_cur,
            oracle,
        );
        std::mem::swap(&mut fwd_prev, &mut fwd_cur);
    }

    // Backward DP on [l, r) for k_right classes.
    let mut bwd_prev = vec![f64::INFINITY; m + 1];
    let mut bwd_cur = vec![f64::INFINITY; m + 1];
    for (start, cell) in bwd_prev.iter_mut().enumerate().take(m).skip(k - 1) {
        *cell = oracle.cost(l + start, r);
    }
    for ci in 2..=k_right {
        let row_left = k - ci;
        let row_right = m - ci;
        compute_dp_row_bwd_cost_only(
            l,
            m,
            ci,
            row_left,
            row_right,
            row_left + 1,
            m - (ci - 1),
            &bwd_prev,
            &mut bwd_cur,
            oracle,
        );
        std::mem::swap(&mut bwd_prev, &mut bwd_cur);
    }

    let mut best_cost = f64::INFINITY;
    let mut best_i = k_left;
    for i in k_left..=(m - k_right) {
        let c = fwd_prev[i] + bwd_prev[i];
        if c < best_cost {
            best_cost = c;
            best_i = i;
        }
    }

    let split = l + best_i;
    hirschberg_splits(oracle, l, split, k_left, out);
    out.push(split);
    hirschberg_splits(oracle, split, r, k_right, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_edges_follow_sql_conventions() {
        let values = [11.0, 1.0, 2.0, 10.0, 2.0];
        assert_eq!(jenks_bins(&values, 2, false).unwrap(), [2.0, 11.0]);
        assert_eq!(jenks_bins(&values, 2, true).unwrap(), [1.0, 10.0]);
        assert_eq!(
            jenks_bins(&values, 5, true).unwrap(),
            [1.0, 2.0, 10.0, 11.0]
        );
        assert_eq!(jenks_bins(&[], 1, false).unwrap(), Vec::<f64>::new());
        assert_eq!(jenks_bins(&[], 0, false), Err(JenksError::InvalidBreaks));
    }

    #[test]
    fn direct_histogram_and_hash_paths_agree_with_counts() {
        let mixed = [f64::from(i32::MIN), f64::from(i32::MAX), -1.0, 5.0];
        let mut wide = (0..70_000)
            .map(|index| index as f64 / 11.0)
            .collect::<Vec<_>>();
        wide.reverse();
        for data in [
            [-25.0, -1.0, -0.0, 0.0, 8.0, 22.0].repeat(20_000),
            [-2.5, -0.1, 0.0, 14.8, 22.3, 60.0].repeat(20_000),
            mixed.repeat(1024),
            wide,
        ] {
            let mut counts = JenksCounts::default();
            for &value in &data {
                counts.push(value).unwrap();
            }
            for invert in [true, false] {
                assert_eq!(
                    breaks_from_f64_slice(&data, 3, invert).unwrap(),
                    breaks_from_counts(&counts, 3, invert).unwrap()
                );
            }
        }
        let mut invalid = vec![17.0; 100_000];
        invalid.push(f64::INFINITY);
        assert_eq!(
            jenks_bins(&invalid, 4, false),
            Err(JenksError::NonFiniteValue(f64::INFINITY))
        );
    }

    #[test]
    fn radix_order_matches_unstable_sort_with_constant_bytes() {
        for length in [257, 1_000, 16_385] {
            for mask in [u64::MAX, 0xFF00, 0x00FF_FF00_0000_FF00, 0] {
                let mut values = (0..length)
                    .map(|index| hash_u64(index, 42) as u64 & mask)
                    .collect::<Vec<_>>();
                let mut expected = values.clone();
                expected.sort_unstable();
                radix_sort_by_key(&mut values, |&value| value);
                assert_eq!(values, expected);
            }
        }
    }

    #[test]
    fn single_class_validates_the_whole_input_and_normalizes_zero() {
        for invert in [false, true] {
            let edge = jenks_bins(&[-0.0], 1, invert).unwrap()[0];
            assert_eq!(edge.to_bits(), 0);
            for invalid in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
                assert!(matches!(
                    jenks_bins(&[1.0, -2.0, invalid, 12.0], 1, invert),
                    Err(JenksError::NonFiniteValue(_))
                ));
            }
        }
    }

    #[test]
    fn hybrid_smawk_covers_short_rows_and_partial_anchor_blocks() {
        for length in [
            3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 257,
        ] {
            let data = (0..length)
                .map(|index| {
                    let position = (index * index + index) as f64 / 17.0;
                    (position, 1 + index as u64 * 93 % 7)
                })
                .collect::<Vec<_>>();
            let oracle = VarianceOracle::new(&data);
            for classes in [3, 4, 7, 10, length - 1] {
                if classes > length {
                    continue;
                }
                let splits = matrix_dp_splits(&oracle, length, classes).unwrap();
                assert_eq!(splits.len(), classes - 1);
                assert!(splits.windows(2).all(|pair| pair[0] < pair[1]));
                let actual = total_split_cost(&oracle, &splits, length);
                let expected = brute_force_dp_cost(&oracle, length, classes);
                assert!(
                    (actual - expected).abs() < 1e-11 * expected.max(1.0),
                    "length={length}, classes={classes}: {actual} vs {expected}"
                );
            }
        }
    }

    #[test]
    fn many_classes_only_need_a_narrow_split_table() {
        let mut values: Vec<_> = (0..20_000).map(|index| f64::from(index * 2)).collect();
        values[4710] = values[4709] + 0.25;
        let mut upper = values.clone();
        upper.remove(4709);
        let mut lower = values.clone();
        lower.remove(4710);
        assert_eq!(jenks_bins(&values, 19_999, false).unwrap(), upper);
        assert_eq!(jenks_bins(&values, 19_999, true).unwrap(), lower);
    }

    #[test]
    fn distribution_changes_after_sampling_do_not_change_results() {
        for length in [4095, 4096, 10_000, 65_537] {
            let mut data: Vec<_> = (0..length)
                .map(|index| {
                    if index < length / 2 {
                        0.125
                    } else {
                        index as f64 / 17.0
                    }
                })
                .collect();
            let expected = jenks_bins(&data, 7, false).unwrap();
            data.reverse();
            assert_eq!(jenks_bins(&data, 7, false).unwrap(), expected);
            data.reverse();
            data.push(f64::NEG_INFINITY);
            assert_eq!(
                jenks_bins(&data, 7, false),
                Err(JenksError::NonFiniteValue(f64::NEG_INFINITY))
            );
        }
    }

    fn unwrap_breaks(values: &[f64], breaks: i32, invert: bool) -> Vec<f64> {
        breaks_from_values(values.iter().copied(), breaks, invert)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn exact_edges_match_known_clusters() {
        let values = [1.0, 2.0, 3.0, 10.0, 11.0, 12.0];
        assert_eq!(unwrap_breaks(&values, 2, false), vec![3.0, 12.0]);
        assert_eq!(
            breaks_from_f64_slice(&values, 2, false).unwrap().unwrap(),
            vec![3.0, 12.0]
        );
    }

    #[test]
    fn lower_edges_are_returned_when_inverted() {
        let values = [1.0, 2.0, 3.0, 10.0, 11.0, 12.0];
        assert_eq!(unwrap_breaks(&values, 2, true), vec![1.0, 10.0]);
    }

    #[test]
    fn duplicate_heavy_inputs_are_weighted() {
        let values = [1.0, 1.0, 1.0, 1.0, 2.0, 2.0, 50.0, 50.0, 51.0, 51.0, 51.0];
        assert_eq!(unwrap_breaks(&values, 2, false), vec![2.0, 51.0]);
        assert_eq!(unwrap_breaks(&values, 2, true), vec![1.0, 50.0]);
        assert_eq!(unwrap_breaks(&values, 1, false), vec![51.0]);
        assert_eq!(unwrap_breaks(&values, 3, true), vec![1.0, 2.0, 50.0]);
    }

    #[test]
    fn distinct_count_shortcut_returns_sorted_unique_values() {
        let values = [3.0, 1.0, 3.0, 2.0, 1.0];
        assert_eq!(unwrap_breaks(&values, 4, false), vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn empty_input_returns_none() {
        assert_eq!(
            breaks_from_values(std::iter::empty::<f64>(), 3, false).unwrap(),
            None
        );
        assert_eq!(breaks_from_f64_slice(&[], 3, false).unwrap(), None);
    }

    #[test]
    fn invalid_breaks_error() {
        assert!(matches!(
            breaks_from_values([1.0, 2.0], 0, false),
            Err(JenksError::InvalidBreaks)
        ));
    }

    #[test]
    fn non_finite_values_error() {
        assert!(matches!(
            breaks_from_values([1.0, f64::NAN], 2, false),
            Err(JenksError::NonFiniteValue(_))
        ));
        assert!(matches!(
            breaks_from_values([1.0, f64::INFINITY], 2, false),
            Err(JenksError::NonFiniteValue(_))
        ));
    }

    #[test]
    fn isolated_extremes_do_not_underflow_the_remaining_costs() {
        for unit in [f64::from_bits(1), 1e-200, 1.0, 1e100] {
            let data = [
                -f64::MAX,
                unit,
                2.0 * unit,
                3.0 * unit,
                100.0 * unit,
                101.0 * unit,
                102.0 * unit,
                f64::MAX.next_down(),
                f64::MAX,
            ];
            assert_eq!(
                jenks_bins(&data, 5, false).unwrap(),
                [data[0], data[3], data[6], data[7], data[8]]
            );
            assert_eq!(
                unwrap_breaks(&data, 5, true),
                [data[0], data[1], data[4], data[7], data[8]]
            );
            assert_eq!(
                unwrap_breaks(&data, 4, false),
                [data[0], data[6], data[7], data[8]]
            );
            assert_eq!(unwrap_breaks(&data, 3, false), [data[0], data[6], data[8]]);
        }
    }

    #[test]
    fn outlier_catastrophic_cancellation_regression() {
        let outlier1 = [
            0.0,
            1e9 + 1.0,
            1e9 + 2.0,
            1e9 + 3.0,
            1e9 + 10.0,
            1e9 + 11.0,
            1e9 + 12.0,
        ];
        assert_eq!(
            unwrap_breaks(&outlier1, 3, false),
            vec![0.0, 1e9 + 3.0, 1e9 + 12.0]
        );

        let outlier2 = [-1e9, 0.0, 1.0, 2.0, 10.0, 11.0, 12.0, 1e9];
        assert_eq!(
            unwrap_breaks(&outlier2, 4, false),
            vec![-1e9, 2.0, 12.0, 1e9]
        );

        let extreme_outlier = [-1e16, 1.0, 2.0, 3.0, 10.0, 11.0, 12.0, 1e16];
        assert_eq!(
            unwrap_breaks(&extreme_outlier, 4, false),
            vec![-1e16, 3.0, 12.0, 1e16]
        );

        let heavy_prefix = vec![
            (0.0, 1),
            (0.4, 1_000_000_000),
            (0.500_001, 1),
            (0.500_002, 1),
            (0.500_003, 1),
            (0.500_010, 1),
            (0.500_011, 1),
            (0.500_012, 1),
            (1.0, 1),
        ];
        assert_eq!(
            breaks_from_sorted_values(&heavy_prefix, 5, false)
                .unwrap()
                .unwrap(),
            vec![0.0, 0.4, 0.500_003, 0.500_012, 1.0]
        );

        // When the heavy prefix sits at 0.5 (1e-6 from 0.500001), absorbing 0.500001
        // into the 0.5 class yields strictly lower total SSD (3.5e-12 vs 4.0e-12).
        let adjacent_heavy = vec![
            (0.0, 1),
            (0.5, 1_000_000_000),
            (0.500_001, 1),
            (0.500_002, 1),
            (0.500_003, 1),
            (0.500_010, 1),
            (0.500_011, 1),
            (0.500_012, 1),
            (1.0, 1),
        ];
        assert_eq!(
            breaks_from_sorted_values(&adjacent_heavy, 5, false)
                .unwrap()
                .unwrap(),
            vec![0.0, 0.500_001, 0.500_003, 0.500_012, 1.0]
        );
    }

    #[test]
    fn hirschberg_matches_matrix_dp_on_weighted_and_unweighted() {
        let mut state = 0xdead_beef_cafe_babe_u64;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (((state >> 16) % 10000) as f64 / 100.0, (state % 7) + 1)
        };
        let mut pairs = Vec::new();
        for i in 0..80 {
            let (offset, weight) = next();
            pairs.push((i as f64 + offset * 0.01, weight));
        }
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let oracle = VarianceOracle::new(&pairs);
        for k in [2, 3, 4, 5, 7, 11] {
            let mat = matrix_dp_splits(&oracle, pairs.len(), k).unwrap();
            let mut hir = Vec::new();
            hirschberg_splits(&oracle, 0, pairs.len(), k, &mut hir);
            let mat_cost = total_split_cost(&oracle, &mat, pairs.len());
            let hir_cost = total_split_cost(&oracle, &hir, pairs.len());
            assert!(
                (mat_cost - hir_cost).abs() <= 1e-11 * mat_cost.max(1.0),
                "k={k}: mat={mat:?} ({mat_cost}) vs hir={hir:?} ({hir_cost})"
            );
        }
    }

    fn total_split_cost(oracle: &VarianceOracle<'_>, splits: &[usize], n: usize) -> f64 {
        let mut total = 0.0;
        let mut start = 0usize;
        for &s in splits {
            total += oracle.cost(start, s);
            start = s;
        }
        total + oracle.cost(start, n)
    }

    fn brute_force_dp_cost(oracle: &VarianceOracle<'_>, n: usize, k: usize) -> f64 {
        let mut dp_prev = vec![f64::INFINITY; n + 1];
        let mut dp_cur = vec![f64::INFINITY; n + 1];
        for (end, cost) in dp_prev.iter_mut().enumerate().skip(1) {
            *cost = oracle.cost(0, end);
        }
        for ci in 2..=k {
            dp_cur.fill(f64::INFINITY);
            for (end, cost) in dp_cur.iter_mut().enumerate().skip(ci) {
                *cost = dp_prev
                    .iter()
                    .enumerate()
                    .take(end)
                    .skip(ci - 1)
                    .map(|(split, previous)| previous + oracle.cost(split, end))
                    .fold(f64::INFINITY, f64::min);
            }
            std::mem::swap(&mut dp_prev, &mut dp_cur);
        }
        dp_prev[n]
    }

    #[test]
    fn smawk_matches_bruteforce_across_random_and_tied_inputs() {
        let mut state = 0x1234_5678_9abc_def0_u64;
        let mut next_u64 = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            state
        };

        // Uniformly spaced (heavy exact ties)
        let uniform: Vec<(f64, u64)> = (0..40).map(|i| (i as f64, 1)).collect();
        let u_oracle = VarianceOracle::new(&uniform);
        for k in 2..=10 {
            let splits = matrix_dp_splits(&u_oracle, uniform.len(), k).unwrap();
            let smawk_cost = total_split_cost(&u_oracle, &splits, uniform.len());
            let bf_cost = brute_force_dp_cost(&u_oracle, uniform.len(), k);
            assert!(
                (smawk_cost - bf_cost).abs() <= 1e-11 * bf_cost.max(1.0),
                "uniform k={k}: smawk={smawk_cost} vs bf={bf_cost}"
            );
        }

        // Random weighted and clustered distributions
        for trial in 0..30 {
            let n = 12 + (next_u64() as usize % 55);
            let mut vals = Vec::with_capacity(n);
            let mut cur = 0.0;
            for _ in 0..n {
                let step = match next_u64() % 4 {
                    0 => ((next_u64() % 10) + 1) as f64 * 1e-3,
                    1 => ((next_u64() % 50) + 1) as f64,
                    _ => ((next_u64() % 500) + 1) as f64 * 0.1,
                };
                cur += step;
                let weight = 1 + (next_u64() % 25);
                vals.push((cur, weight));
            }
            let oracle = VarianceOracle::new(&vals);
            for k in [2, 3, 4, 5, 7, 9] {
                if k >= n {
                    continue;
                }
                let splits = matrix_dp_splits(&oracle, n, k).unwrap();
                let smawk_cost = total_split_cost(&oracle, &splits, n);
                let bf_cost = brute_force_dp_cost(&oracle, n, k);
                assert!(
                    (smawk_cost - bf_cost).abs() <= 1e-11 * bf_cost.max(1.0),
                    "trial={trial} n={n} k={k}: smawk={smawk_cost} vs bf={bf_cost}"
                );
            }
        }
    }

    #[test]
    fn shifted_and_extreme_ranges_preserve_exact_clusters() {
        let shifted_weighted = [
            1_000_000_001.0,
            1_000_000_001.0,
            1_000_000_002.0,
            1_000_000_003.0,
            1_000_000_010.0,
            1_000_000_011.0,
            1_000_000_012.0,
        ];
        assert_eq!(
            unwrap_breaks(&shifted_weighted, 2, false),
            vec![1_000_000_003.0, 1_000_000_012.0]
        );
        assert_eq!(
            unwrap_breaks(&shifted_weighted[1..], 2, false),
            vec![1_000_000_003.0, 1_000_000_012.0]
        );

        let huge = [1e200, 1e200, 2e200, 3e200, 1e201, 1.1e201, 1.2e201];
        assert_eq!(unwrap_breaks(&huge, 2, false), vec![3e200, 1.2e201]);

        let tiny = [1e-200, 1e-200, 2e-200, 3e-200, 1e-199, 1.1e-199, 1.2e-199];
        assert_eq!(unwrap_breaks(&tiny, 2, false), vec![3e-200, 1.2e-199]);

        let full_span = [-1e308, -0.99e308, -0.98e308, 0.98e308, 0.99e308, 1e308];
        assert_eq!(unwrap_breaks(&full_span, 2, false), vec![-0.98e308, 1e308]);

        let asymmetric_span = [-0.1e308, -0.09e308, -0.08e308, 1.73e308, 1.74e308, 1.75e308];
        assert_eq!(
            unwrap_breaks(&asymmetric_span, 2, false),
            vec![-0.08e308, 1.75e308]
        );
    }

    #[test]
    fn negative_zero_normalized_and_large_table_grows() {
        let mut values = Vec::with_capacity(20_000);
        values.push(-0.0);
        values.push(0.0);
        for i in 1..20_000 {
            values.push((i % 500) as f64 - 250.0);
        }
        let via_slice = breaks_from_f64_slice(&values, 5, false).unwrap().unwrap();
        let mut counts = JenksCounts::default();
        for &v in &values {
            counts.push(v).unwrap();
        }
        let via_counts = breaks_from_counts(&counts, 5, false).unwrap().unwrap();
        assert_eq!(via_slice, via_counts);
        assert_eq!(counts.distinct_len(), 500);
    }

    #[test]
    fn smawk_matches_bruteforce_on_adversarial_float_inputs() {
        let cases: Vec<Vec<(f64, u64)>> = vec![
            // Large offset with unit spacing (triggers Chan fallback).
            (0..28)
                .map(|i| (1e15 + (i as f64), 1 + (i as u64 % 5)))
                .collect(),
            // Tight clusters plus extreme positive/negative outliers.
            {
                let mut vals = vec![(-1e12, 1)];
                for i in 0..10 {
                    vals.push((i as f64 * 1e-6, 100));
                }
                for i in 0..10 {
                    vals.push((10.0 + i as f64 * 1e-6, 100));
                }
                vals.push((1e12, 1));
                vals
            },
            // Tiny ULP-level increments around 1.0.
            (0..24)
                .map(|i| {
                    (
                        1.0 + (i as f64) * 1e-13,
                        if i % 4 == 0 { 10_000 } else { 1 },
                    )
                })
                .collect(),
            // Subnormal / tiny exponent values.
            (1..=20).map(|i| ((i as f64) * 1e-305, i as u64)).collect(),
        ];

        for (idx, values) in cases.iter().enumerate() {
            let n = values.len();
            let oracle = VarianceOracle::new(values);
            for k in [2usize, 3, 4, 7, 11] {
                if k >= n {
                    continue;
                }
                let splits = matrix_dp_splits(&oracle, n, k).unwrap();
                let mut smawk_cost = 0.0;
                let mut start = 0usize;
                for &split in &splits {
                    smawk_cost += oracle.cost(start, split);
                    start = split;
                }
                smawk_cost += oracle.cost(start, n);
                let bf_cost = brute_force_dp_cost(&oracle, n, k);
                assert!(
                    (smawk_cost - bf_cost).abs() <= 1e-10 * bf_cost.max(1.0),
                    "case={idx} k={k}: smawk={smawk_cost} vs bf={bf_cost}"
                );
            }
        }
    }
}
