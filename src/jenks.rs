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
#[derive(Clone, Debug)]
pub struct JenksCounts {
    table: Vec<(u64, u64)>,
    mask: usize,
    distinct: usize,
    grow_at: usize,
    seed: u64,
    total_count: u64,
}

impl Default for JenksCounts {
    fn default() -> Self {
        Self {
            table: Vec::new(),
            mask: 0,
            distinct: 0,
            grow_at: 0,
            seed: 0,
            total_count: 0,
        }
    }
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
        radix_sort_pairs(&mut pairs);
        pairs
            .into_iter()
            .map(|(sortable, count)| (sortable_to_f64(sortable), count))
            .collect()
    }
}

fn radix_sort_u64(keys: &mut [u64]) {
    if keys.len() <= 256 {
        keys.sort_unstable();
        return;
    }
    let n = keys.len();
    let mut scratch = vec![0u64; n];
    let mut src_is_keys = true;

    for shift in (0..64).step_by(8) {
        let src: &[u64] = if src_is_keys { keys } else { &scratch };
        let mut counts = [0usize; 256];
        for &v in src {
            counts[((v >> shift) & 0xff) as usize] += 1;
        }
        let first_bucket = ((src[0] >> shift) & 0xff) as usize;
        if counts[first_bucket] == n {
            continue;
        }
        let mut sum = 0usize;
        for c in &mut counts {
            let cur = *c;
            *c = sum;
            sum += cur;
        }
        if src_is_keys {
            for &v in keys.iter() {
                let b = ((v >> shift) & 0xff) as usize;
                let pos = counts[b];
                counts[b] = pos + 1;
                scratch[pos] = v;
            }
        } else {
            for &v in scratch.iter() {
                let b = ((v >> shift) & 0xff) as usize;
                let pos = counts[b];
                counts[b] = pos + 1;
                keys[pos] = v;
            }
        }
        src_is_keys = !src_is_keys;
    }
    if !src_is_keys {
        keys.copy_from_slice(&scratch);
    }
}

fn radix_sort_pairs(pairs: &mut [(u64, u64)]) {
    if pairs.len() <= 256 {
        pairs.sort_unstable_by_key(|&(k, _)| k);
        return;
    }
    let n = pairs.len();
    let mut scratch = vec![(0u64, 0u64); n];
    let mut src_is_pairs = true;

    for shift in (0..64).step_by(8) {
        let src: &[(u64, u64)] = if src_is_pairs { pairs } else { &scratch };
        let mut counts = [0usize; 256];
        for &(k, _) in src {
            counts[((k >> shift) & 0xff) as usize] += 1;
        }
        let first_bucket = ((src[0].0 >> shift) & 0xff) as usize;
        if counts[first_bucket] == n {
            continue;
        }
        let mut sum = 0usize;
        for c in &mut counts {
            let cur = *c;
            *c = sum;
            sum += cur;
        }
        if src_is_pairs {
            for &item in pairs.iter() {
                let b = ((item.0 >> shift) & 0xff) as usize;
                let pos = counts[b];
                counts[b] = pos + 1;
                scratch[pos] = item;
            }
        } else {
            for &item in scratch.iter() {
                let b = ((item.0 >> shift) & 0xff) as usize;
                let pos = counts[b];
                counts[b] = pos + 1;
                pairs[pos] = item;
            }
        }
        src_is_pairs = !src_is_pairs;
    }
    if !src_is_pairs {
        pairs.copy_from_slice(&scratch);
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
                radix_sort_u64(&mut keys);
                let mut values = Vec::with_capacity(keys.len().min(4096));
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
    if values.len() <= DIRECT_SORT_THRESHOLD {
        let mut keys = Vec::with_capacity(values.len());
        for &v in values {
            keys.push(f64_bits_to_sortable(finite_f64_key(v)?));
        }
        radix_sort_u64(&mut keys);
        let mut pairs = Vec::with_capacity(keys.len().min(4096));
        let mut cur = keys[0];
        let mut cnt = 1u64;
        for &k in &keys[1..] {
            if k == cur {
                cnt += 1;
            } else {
                pairs.push((sortable_to_f64(cur), cnt));
                cur = k;
                cnt = 1;
            }
        }
        pairs.push((sortable_to_f64(cur), cnt));
        return breaks_from_sorted_values(&pairs, breaks, invert);
    }

    let mut counts = JenksCounts::with_capacity(values.len().min(4096));
    for &v in values {
        counts.push(v)?;
    }
    breaks_from_counts(&counts, breaks, invert)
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
    if class_count == 1 {
        let edge = if invert {
            values[0].0
        } else {
            values[distinct - 1].0
        };
        return Ok(Some(vec![edge]));
    }

    weighted_jenks_edges(values, class_count, invert).map(Some)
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

/// Exact power-of-two exponent scaling factor so `max(|min|, |max|) * pow2` sits
/// near `1.0` with zero mantissa rounding loss, preventing overflow/underflow
/// across the full IEEE-754 finite range.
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

    let split_entries = (class_count - 1).checked_mul(n + 1);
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

    let max_row1 = n - (class_count - 1);
    for i in 1..=max_row1 {
        dp_prev[i] = oracle.cost(0, i);
    }

    // Rows 2..class_count store splits; the final row (class_count) only needs mid = n.
    let stored_rows = class_count - 2;
    let stride = n + 1;
    let mut splits = vec![0u32; stored_rows * stride];
    let mut col_pool = Vec::with_capacity(n.saturating_mul(2).saturating_add(16));

    for class_idx in 2..class_count {
        let row_left = class_idx;
        let row_right = n - (class_count - class_idx);
        let row_offset = (class_idx - 2) * stride;
        compute_dp_row_smawk_u32(
            0,
            row_left,
            row_right,
            class_idx - 1,
            row_right - 1,
            &dp_prev,
            &mut dp_cur,
            &mut splits[row_offset..row_offset + stride],
            &mut col_pool,
            oracle,
        );
        std::mem::swap(&mut dp_prev, &mut dp_cur);
    }

    // Final row (class_idx == class_count): only evaluate mid == n in O(n).
    let mut best_cost = f64::INFINITY;
    let mut last_split = class_count - 1;
    for split in (class_count - 1)..n {
        let prev = dp_prev[split];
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
        let split = splits[(class_idx - 2) * stride + end] as usize;
        if split == 0 || split >= end {
            return Err(JenksError::Internal("failed to reconstruct Jenks classes"));
        }
        internal_splits[class_idx - 2] = split;
        end = split;
    }
    Ok(internal_splits)
}

#[allow(clippy::too_many_arguments)]
fn compute_dp_row_smawk_u32(
    base: usize,
    row_left: usize,
    row_right: usize,
    col_left: usize,
    col_right: usize,
    dp_prev: &[f64],
    dp_cur: &mut [f64],
    split_row: &mut [u32],
    col_pool: &mut Vec<usize>,
    oracle: &VarianceOracle<'_>,
) {
    if row_left > row_right || col_left > col_right {
        return;
    }
    col_pool.clear();
    col_pool.extend(col_left..=col_right);
    let col_end = col_pool.len();
    smawk_rec_u32(
        base,
        row_left,
        1,
        row_right - row_left + 1,
        0,
        col_end,
        col_pool,
        dp_prev,
        dp_cur,
        split_row,
        oracle,
    );
}

#[allow(clippy::too_many_arguments)]
fn smawk_rec_u32(
    base: usize,
    row_start: usize,
    row_stride: usize,
    row_count: usize,
    col_start: usize,
    col_end: usize,
    col_pool: &mut Vec<usize>,
    dp_prev: &[f64],
    dp_cur: &mut [f64],
    split_row: &mut [u32],
    oracle: &VarianceOracle<'_>,
) {
    if row_count == 0 {
        return;
    }
    if row_count == 1 {
        let r = row_start;
        let abs_r = base + r;
        let mut best_cost = f64::INFINITY;
        let mut best_c = col_pool[col_start];
        for ci in col_start..col_end {
            let c = unsafe { *col_pool.get_unchecked(ci) };
            if c >= r {
                break;
            }
            let prev = unsafe { *dp_prev.get_unchecked(c) };
            if prev >= best_cost {
                break;
            }
            let cost = prev + oracle.cost(base + c, abs_r);
            if cost < best_cost {
                best_cost = cost;
                best_c = c;
            }
        }
        dp_cur[r] = best_cost;
        split_row[r] = best_c as u32;
        return;
    }

    let pool_mark = col_pool.len();
    let (active_start, active_end) = if col_end - col_start > row_count {
        let red_start = pool_mark;
        let last_row = row_start + (row_count - 1) * row_stride;
        for ci in col_start..col_end {
            let c = unsafe { *col_pool.get_unchecked(ci) };
            if c >= last_row {
                break;
            }
            while col_pool.len() > red_start {
                let k = col_pool.len() - red_start;
                let r = row_start + (k - 1) * row_stride;
                if c >= r {
                    break;
                }
                let c_top = unsafe { *col_pool.get_unchecked(col_pool.len() - 1) };
                let abs_r = base + r;
                let v_new =
                    unsafe { *dp_prev.get_unchecked(c) } + oracle.cost(base + c, abs_r);
                let v_top =
                    unsafe { *dp_prev.get_unchecked(c_top) } + oracle.cost(base + c_top, abs_r);
                if v_new < v_top {
                    col_pool.pop();
                } else {
                    break;
                }
            }
            if col_pool.len() - red_start < row_count {
                col_pool.push(c);
            }
        }
        (red_start, col_pool.len())
    } else {
        (col_start, col_end)
    };

    let odd_count = row_count / 2;
    if odd_count > 0 {
        smawk_rec_u32(
            base,
            row_start + row_stride,
            row_stride * 2,
            odd_count,
            active_start,
            active_end,
            col_pool,
            dp_prev,
            dp_cur,
            split_row,
            oracle,
        );
    }

    let mut col_lo = active_start;
    let mut idx = 0usize;
    while idx < row_count {
        let r = row_start + idx * row_stride;
        let abs_r = base + r;
        let (search_lo, search_hi, next_lo) = if idx + 1 < row_count {
            let target = split_row[r + row_stride] as usize;
            let mut pos = col_lo;
            while pos + 1 < active_end && unsafe { *col_pool.get_unchecked(pos) } < target {
                pos += 1;
            }
            let found = if unsafe { *col_pool.get_unchecked(pos) } == target {
                pos
            } else {
                col_pool[active_start..active_end]
                    .binary_search(&target)
                    .map(|off| active_start + off)
                    .unwrap_or(active_end - 1)
            };
            (col_lo.min(found), col_lo.max(found), found)
        } else {
            (col_lo, active_end - 1, active_end - 1)
        };

        let mut best_cost = f64::INFINITY;
        let mut best_c = unsafe { *col_pool.get_unchecked(search_lo) };
        for pos in search_lo..=search_hi {
            let c = unsafe { *col_pool.get_unchecked(pos) };
            if c >= r {
                break;
            }
            let prev = unsafe { *dp_prev.get_unchecked(c) };
            if prev >= best_cost {
                break;
            }
            let cost = prev + oracle.cost(base + c, abs_r);
            if cost < best_cost {
                best_cost = cost;
                best_c = c;
            }
        }
        dp_cur[r] = best_cost;
        split_row[r] = best_c as u32;
        col_lo = next_lo;
        idx += 2;
    }

    col_pool.truncate(pool_mark);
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

/// Hirschberg-style `O(n)`-space recursive split reconstruction for very large
/// `(k - 1) * (n + 1)` problem sizes, supporting both weighted and unweighted data.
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
    for i in 1..=(m - (k - 1)) {
        fwd_prev[i] = oracle.cost(l, l + i);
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
    for i in (k - 1)..m {
        bwd_prev[i] = oracle.cost(l + i, r);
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
    fn outlier_catastrophic_cancellation_regression() {
        let outlier1 = [0.0, 1e9 + 1.0, 1e9 + 2.0, 1e9 + 3.0, 1e9 + 10.0, 1e9 + 11.0, 1e9 + 12.0];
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
        for i in 1..=n {
            dp_prev[i] = oracle.cost(0, i);
        }
        for ci in 2..=k {
            dp_cur.fill(f64::INFINITY);
            for j in ci..=n {
                let mut best = f64::INFINITY;
                for s in (ci - 1)..j {
                    let c = dp_prev[s] + oracle.cost(s, j);
                    if c < best {
                        best = c;
                    }
                }
                dp_cur[j] = best;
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

        let asymmetric_span = [
            -0.1e308, -0.09e308, -0.08e308, 1.73e308, 1.74e308, 1.75e308,
        ];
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
            (0..28).map(|i| (1e15 + (i as f64), 1 + (i as u64 % 5))).collect(),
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
                .map(|i| (1.0 + (i as f64) * 1e-13, if i % 4 == 0 { 10_000 } else { 1 }))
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
